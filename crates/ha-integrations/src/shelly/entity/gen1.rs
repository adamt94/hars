//! Online single-relay Gen1 imports. HA's components/shelly/{coordinator,
//! switch,button,sensor,binary_sensor}.py on aioshelly BlockDevice.
//! Reuse the existing command queue, registration, restore and unload paths.
use super::*;
use crate::config_entries::{EntryState, Status};
use crate::shelly::{
    Config,
    block::{self, DescriptionSource, Device},
    coap::Subscription,
    coiot::reading,
    rpc::{self, RpcError},
};
use ha_registry::DeviceInfo;
use std::time::Duration;
use tokio::time::{Instant, timeout, timeout_at};

fn model_name(model: &str) -> Option<&'static str> {
    Some(match model {
        "SHSW-1" => "Shelly 1",
        "SHSW-L" => "Shelly 1L",
        "SHSW-PM" => "Shelly 1PM",
        "SHPLG-1" => "Shelly Plug",
        "SHPLG2-1" => "Shelly Plug E",
        "SHPLG-S" => "Shelly Plug S",
        "SHPLG-U1" => "Shelly Plug US",
        _ => return None,
    })
}

pub(in crate::shelly) fn supported(cfg: &Config, entry: &Map<String, Value>) -> bool {
    cfg.generation == 1
        && cfg.sleep_period == 0
        && cfg.port == 80
        && cfg
            .unique_id
            .as_deref()
            .is_some_and(|m| m.len() == 12 && m.bytes().all(|b| b.is_ascii_hexdigit()))
        && entry["data"]["model"]
            .as_str()
            .and_then(model_name)
            .is_some()
}

fn error() -> RpcError {
    RpcError::Connect("invalid Gen1 relay or missing CoIoT data".into())
}

pub(in crate::shelly) struct Session {
    device: Device,
    subscription: Subscription,
    period: Duration,
    relay: block::Block,
    settings: Value,
    status: Value,
    initial: Arc<Value>,
    model: String,
    firmware: String,
}

async fn connect(components: &Components, cfg: &Config) -> Result<Session, RpcError> {
    let mac = cfg.unique_id.as_deref().ok_or_else(error)?;
    let ip = tokio::net::lookup_host((cfg.host.as_str(), 80))
        .await
        .map_err(|_| error())?
        .find_map(|addr| match addr.ip() {
            std::net::IpAddr::V4(ip) => Some(ip),
            _ => None,
        })
        .ok_or_else(error)?;
    let info = rpc::get_info(&ip.to_string(), 80, Some(mac)).await?;
    if rpc::info_gen(&info) != 1 || !info.get("auth").is_some_and(Value::is_boolean) {
        return Err(error());
    }
    let credentials = cfg.username.as_deref().zip(cfg.password.as_deref());
    if rpc::info_auth(&info) && credentials.is_none() {
        return Err(RpcError::InvalidAuth);
    }
    let device = Device::new(ip, credentials)?;
    let subscription = components.shelly_coap.subscribe(ip, mac)?;
    initialize(device, subscription, &info).await
}

pub(in crate::shelly) async fn initialize(
    device: Device,
    mut subscription: Subscription,
    info: &Map<String, Value>,
) -> Result<Session, RpcError> {
    let model = info.get("type").and_then(Value::as_str).ok_or_else(error)?;
    model_name(model).ok_or_else(error)?;
    let firmware = info.get("fw").and_then(Value::as_str).ok_or_else(error)?;
    let source = block::description_source(model, firmware).ok_or_else(error)?;
    let settings = device.settings().await?;
    let period = settings["coiot"]["update_period"]
        .as_u64()
        .filter(|s| (1..=86400).contains(s))
        .ok_or_else(error)?;
    if settings["mode"] == "roller"
        || settings["sleep_mode"]["period"].as_u64().unwrap_or(0) > 0
        || settings["relays"][0]["appliance_type"]
            .as_str()
            .is_some_and(|a| a.to_ascii_lowercase().starts_with("light"))
    {
        return Err(error());
    }
    let status = device.status().await?;
    let layout = match source {
        DescriptionSource::Http => device.description().await?,
        DescriptionSource::Coiot => {
            block::blocks(subscription.request(true, true).await?.as_ref())?
        }
    };
    let relay = layout
        .into_iter()
        .find(|b| b.description == "relay_0" && b.sensors.iter().any(|(k, _)| k == "output"))
        .ok_or_else(error)?;
    let initial = subscription.request(false, true).await?;
    Ok(Session {
        device,
        subscription,
        relay,
        settings,
        status,
        initial,
        model: model.into(),
        firmware: firmware.into(),
        period: Duration::from_millis(period * 2200),
    })
}

struct Reading {
    key: &'static str,
    id: EntityId,
    sensor: Option<u64>,
    attributes: Attributes,
}

impl Reading {
    fn write(&self, hass: &Hass, value: Option<&Value>, available: bool) {
        let state = if !available {
            None
        } else {
            value.and_then(|v| match self.key {
                "cloud" => v
                    .as_bool()
                    .map(|v| if v { "on".into() } else { "off".into() }),
                "uptime" => v
                    .as_i64()
                    .filter(|&n| n >= 0 && n <= u32::MAX as i64)
                    .and_then(|n| {
                        hass.clock()
                            .now()
                            .checked_sub(jiff::SignedDuration::from_secs(n))
                            .ok()
                    })
                    .map(ha_core::isoformat),
                "energy" => v.as_f64().map(|n| {
                    crate::num::py_format(
                        convert_energy_from_wh(
                            n / 60.,
                            self.attributes["unit_of_measurement"]
                                .as_str()
                                .unwrap_or("kWh"),
                        ),
                        15,
                    )
                }),
                _ if v.is_i64() || v.is_u64() => Some(v.to_string()),
                _ => v.as_f64().map(|n| crate::num::py_format(n, 15)),
            })
        };
        hass.set_state(
            self.id.clone(),
            state
                .as_deref()
                .unwrap_or(if available { "unknown" } else { "unavailable" }),
            self.attributes.clone(),
        );
    }
}

struct Relay {
    entities: DeviceEntities,
    output: u64,
    readings: Vec<Reading>,
}

impl Relay {
    fn register(components: Arc<Components>, cfg: &Config, s: &Session) -> Result<Self, RpcError> {
        let hass = components.hass();
        let registry = components.registry().ok_or_else(error)?;
        let mac = cfg.unique_id.as_deref().ok_or_else(error)?;
        let name = s.settings["name"]
            .as_str()
            .filter(|n| !n.is_empty())
            .or_else(|| s.settings["device"]["hostname"].as_str())
            .unwrap_or(&cfg.title);
        let dev = registry.get_or_create_device(DeviceInfo {
            config_entry_id: cfg.entry_id.clone(),
            identifiers: vec![json!([DOMAIN, mac])],
            connections: vec![json!(["mac", ha_registry::format_mac(mac)])],
            name: Some(name.into()),
            manufacturer: Some("Shelly".into()),
            model: model_name(&s.model).map(str::to_owned),
            model_id: Some(s.model.clone()),
            sw_version: Some(s.firmware.clone()),
            hw_version: Some("gen1".into()),
            configuration_url: Some(format!("http://{}:80", cfg.host)),
            ..Default::default()
        });
        let mut entities = DeviceEntities::new(
            components.clone(),
            cfg.entry_id.clone(),
            name.into(),
            cfg.pref_disable_new,
        );
        let mut readings = Vec::new();
        let sensor = |key: &str| {
            s.relay
                .sensors
                .iter()
                .find(|(k, _)| k == key)
                .map(|(_, id)| *id)
        };
        for (key, domain, label, class, unit, precision) in [
            ("output", "switch", None, None, None, None),
            (
                "reboot",
                "button",
                Some("Restart"),
                Some("restart"),
                None,
                None,
            ),
            (
                "power",
                "sensor",
                Some("Power"),
                Some("power"),
                Some("W"),
                Some(1),
            ),
            (
                "energy",
                "sensor",
                Some("Energy"),
                Some("energy"),
                Some("Wh"),
                Some(2),
            ),
            (
                "cloud",
                "binary_sensor",
                Some("Cloud"),
                Some("connectivity"),
                None,
                None,
            ),
            (
                "rssi",
                "sensor",
                Some("Signal strength"),
                Some("signal_strength"),
                Some("dBm"),
                None,
            ),
            (
                "uptime",
                "sensor",
                Some("Uptime"),
                Some("uptime"),
                None,
                None,
            ),
        ] {
            let diagnostic = matches!(key, "cloud" | "rssi" | "uptime");
            let source = if matches!(key, "output" | "power" | "energy") {
                let Some(id) = sensor(key) else { continue };
                Some(id)
            } else {
                None
            };
            let suffix = match key {
                "output" => "relay_0",
                "power" => "relay_0-power",
                "energy" => "relay_0-energy",
                _ => key,
            };
            let row = register_entity(
                hass,
                registry,
                &cfg.entry_id,
                cfg.pref_disable_new,
                EntitySpec {
                    domain,
                    unique_id: format!("{mac}-{suffix}"),
                    device: dev.clone(),
                    original_name: label.map(str::to_owned),
                    device_class: class,
                    entity_category: if diagnostic {
                        Some("diagnostic")
                    } else {
                        (key == "reboot").then_some("config")
                    },
                    unit,
                    suggested_unit: (key == "energy").then_some("kWh"),
                    precision,
                    disabled_by_default: diagnostic,
                    translation_key: (key == "cloud").then(|| "cloud".into()),
                    capabilities: None,
                },
            );
            if row.disabled_by.is_some() {
                continue;
            }
            let id = EntityId::parse(&row.entity_id).map_err(|_| error())?;
            let friendly_name = friendly_name(&dev, &row);
            entities.all_ids.push(id.clone());
            match key {
                "output" => {
                    let switch = Arc::new(SwitchEntity {
                        entity_id: id,
                        key: String::new(),
                        id: 0,
                        friendly_name,
                        link: entities.link.clone(),
                        is_on: AtomicBool::new(false),
                        present: AtomicBool::new(false),
                        last_written: AtomicU8::new(WRITTEN_UNSET),
                    });
                    components.switches().add(switch.clone());
                    entities.switches.push(switch);
                }
                "reboot" => {
                    let button = Arc::new(RebootButton {
                        last_press: Mutex::new(button::restore(hass, &id)),
                        entity_id: id,
                        friendly_name,
                        hass: hass.clone(),
                        link: entities.link.clone(),
                    });
                    components.buttons().add(button.clone());
                    entities.reboot = Some(button);
                }
                _ => {
                    let mut attributes = Attributes::new();
                    attributes.insert("friendly_name".into(), json!(friendly_name));
                    attributes.insert("device_class".into(), json!(class));
                    if let Some(unit) = row.unit_of_measurement.as_deref() {
                        attributes.insert("unit_of_measurement".into(), json!(unit));
                        attributes.insert(
                            "state_class".into(),
                            json!(if key == "energy" {
                                "total_increasing"
                            } else {
                                "measurement"
                            }),
                        );
                    }
                    readings.push(Reading {
                        key,
                        id,
                        sensor: source,
                        attributes,
                    });
                }
            }
        }
        Ok(Self {
            entities,
            output: sensor("output").ok_or_else(error)?,
            readings,
        })
    }

    fn output(&self, on: Option<bool>, available: bool) {
        if let Some(s) = self.entities.switches.first() {
            s.write_output(self.entities.components.hass(), on, available);
        }
    }

    fn publish(&self, payload: &Value) {
        if !self.entities.link.is_available() {
            self.entities.link.set_available(true);
            if let Some(button) = &self.entities.reboot {
                button.write(true, None);
            }
        }
        let on = reading(payload, self.output)
            .and_then(|v| v.as_bool().or_else(|| v.as_i64().map(|n| n != 0)));
        self.output(on, true);
        for r in &self.readings {
            if let Some(id) = r.sensor {
                r.write(self.entities.components.hass(), reading(payload, id), true)
            }
        }
    }

    fn unavailable(&self, diagnostics: bool) {
        if !diagnostics {
            self.entities.link.set_available(false);
            self.output(None, false);
            if let Some(button) = &self.entities.reboot {
                button.write(false, None);
            }
        }
        for r in &self.readings {
            if r.sensor.is_none() == diagnostics {
                r.write(self.entities.components.hass(), None, false);
            }
        }
    }

    fn diagnostics(&self, status: &Value) {
        for r in &self.readings {
            let v = match r.key {
                "cloud" => &status["cloud"]["connected"],
                "uptime" => &status["uptime"],
                "rssi" => &status["wifi_sta"]["rssi"],
                _ => continue,
            };
            r.write(self.entities.components.hass(), Some(v), true);
        }
    }

    async fn command(&self, device: &Device, cmd: &RpcCommand) -> Result<(), RpcError> {
        match cmd.method.as_str() {
            "Switch.Set" => {
                let on = cmd
                    .params
                    .as_ref()
                    .and_then(|p| p["on"].as_bool())
                    .ok_or_else(error)?;
                self.output(Some(device.relay(0, on).await?), true);
                Ok(())
            }
            "Shelly.Reboot" => device.reboot().await,
            _ => Err(error()),
        }
    }
}

pub(in crate::shelly) async fn serve(
    components: Arc<Components>,
    cfg: &Config,
    mut session: Session,
    ready: &mut Option<ha_core::SetupGuard>,
    status: &Status,
) -> Result<(), RpcError> {
    let relay = Relay::register(components, cfg, &session)?;
    let (tx, mut commands) = mpsc::channel(super::super::COMMAND_QUEUE);
    relay.entities.link.set_connected(tx);
    relay.publish(&session.initial);
    relay.diagnostics(&session.status);
    if let Some(b) = &relay.entities.reboot {
        b.write(true, None)
    }
    let poll = !cfg.pref_disable_polling && relay.readings.iter().any(|r| r.sensor.is_none());
    drop(session.settings);
    drop(session.status);
    drop(session.initial);
    drop(session.relay);
    status.set(EntryState::Loaded, None);
    drop(ready.take());
    let mut deadline = Instant::now() + session.period;
    let mut diagnostic = Instant::now() + Duration::from_secs(60);
    loop {
        tokio::select! {
            data = session.subscription.next(false) => {
                relay.publish(data?.as_ref());
                deadline = Instant::now() + session.period;
            }
            _ = tokio::time::sleep_until(deadline), if !cfg.pref_disable_polling => {
                // Keep listening after a missed poll. A periodic report can
                // recover the switch without re-registering its entities.
                match session.subscription.request(false, false).await {
                    Ok(data) => relay.publish(&data),
                    Err(_) => relay.unavailable(false),
                }
                deadline = Instant::now() + session.period;
            }
            _ = tokio::time::sleep_until(diagnostic), if poll => {
                match session.device.status().await {
                    Ok(data) => relay.diagnostics(&data),
                    Err(_) => relay.unavailable(true),
                }
                diagnostic = Instant::now() + Duration::from_secs(60);
            }
            Some(cmd) = commands.recv() => {
                if cmd.reply.is_closed() || Instant::now() >= cmd.deadline { continue }
                let result = timeout_at(cmd.deadline, relay.command(&session.device, &cmd)).await;
                let _ = cmd.reply.send(if matches!(result, Ok(Ok(()))) {
                    Ok(())
                } else {
                    Err(RpcCmdError::Communication)
                });
            }
        }
    }
}

pub(in crate::shelly) async fn run(
    components: Arc<Components>,
    cfg: Config,
    ready: ha_core::SetupGuard,
    status: Status,
) {
    let mut ready = Some(ready);
    let mut delay = 5;
    loop {
        let result = match timeout(rpc::DEVICE_INIT_TIMEOUT, connect(&components, &cfg)).await {
            Ok(Ok(session)) => {
                delay = 5;
                serve(components.clone(), &cfg, session, &mut ready, &status).await
            }
            Ok(Err(e)) => Err(e),
            Err(_) => Err(error()),
        };
        if matches!(result, Err(RpcError::InvalidAuth)) {
            status.set(
                EntryState::SetupError,
                Some("Invalid authentication".into()),
            );
            return;
        }
        status.set(
            EntryState::SetupRetry,
            Some(format!(
                "Device communication error occurred for {}",
                cfg.title
            )),
        );
        drop(ready.take());
        components
            .hass()
            .setup_retry_wait(Duration::from_secs(delay))
            .await;
        delay = (delay * 2).min(600);
    }
}
