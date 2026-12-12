//! TP-Link Smart Home, P110M subset. HA 2026.6.1's tplink integration
//! with tapo for local TPAP devices newer than python-kasa 0.10.2.
//! The entry task alone owns the session, including service requests.
pub(crate) mod config_flow;
use crate::{
    components::Components,
    config_entries::{ConfigEntries, EntryState, Status},
    light::BoxFuture,
    switch::Switch,
};
use ha_core::{EntityId, Hass, ServiceError};
use ha_registry::{DeviceInfo, EntityPatch};
use serde_json::{Map, Value, json};
use std::{io::Write, net::Ipv4Addr, path::PathBuf, sync::Arc, time::Duration};
use tapo::{
    ApiClient, PlugEnergyMonitoringHandler as Plug,
    responses::DeviceInfoPlugEnergyMonitoringResult as Info,
};
use tokio::sync::{mpsc, oneshot};

pub const DOMAIN: &str = "tplink";
pub const COMPONENTS: &[&str] = &[DOMAIN, "switch", "sensor"];
const POLL: Duration = Duration::from_secs(5);

#[derive(serde::Serialize, serde::Deserialize)]
struct Credentials {
    username: String,
    password: String,
}

fn secret_path(entries: &ConfigEntries, key: &str) -> Option<PathBuf> {
    if key.len() != 32 || !key.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(entries.secret_dir.as_ref()?.join(format!("tplink.{key}")))
}

// Only the manager admitting the unique entry commits this write. The
// original worker removes the file on cancellation, even during shutdown
// when the runtime would reject a newly spawned cleanup job.
pub(crate) struct Pending(oneshot::Sender<()>);
impl Pending {
    pub(crate) fn commit(self) {
        let _ = self.0.send(());
    }
}

// The TPAP client needs the original credentials on reconnect. Never put
// either value in flow results, registry rows, diagnostics or log messages.
async fn save(entries: &ConfigEntries, credentials: Credentials) -> Option<(String, Pending)> {
    let key = format!("{:032x}", rand::random::<u128>());
    let path = secret_path(entries, &key)?;
    let (written, ready) = oneshot::channel();
    tokio::task::spawn_blocking(move || {
        let bytes = serde_json::to_vec(&credentials).ok()?;
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&path).ok()?;
        let (commit, committed) = oneshot::channel();
        if file
            .write_all(&bytes)
            .and_then(|()| file.sync_all())
            .is_err()
            || written.send(Pending(commit)).is_err()
            || committed.blocking_recv().is_err()
        {
            drop(file);
            let _ = std::fs::remove_file(path);
        }
        Some(())
    });
    Some((key, ready.await.ok()?))
}

pub(crate) async fn forget(entries: &ConfigEntries, entry: &Map<String, Value>) {
    if let Some(path) = entry
        .get("data")
        .and_then(|d| d["credential_id"].as_str())
        .and_then(|k| secret_path(entries, k))
    {
        let _ = tokio::task::spawn_blocking(move || std::fs::remove_file(path)).await;
    }
}

fn mac(raw: &str) -> Option<String> {
    let id = raw.replace('-', ":").to_ascii_lowercase();
    (id.len() == 17
        && id.bytes().enumerate().all(|(i, b)| {
            if i % 3 == 2 {
                b == b':'
            } else {
                b.is_ascii_hexdigit()
            }
        }))
    .then_some(id)
}

async fn login(
    host: Ipv4Addr,
    id: &str,
    credentials: &Credentials,
) -> Result<(Plug, Info), &'static str> {
    if !host.is_private() {
        return Err("cannot_connect");
    }
    let plug = ApiClient::new(&credentials.username, &credentials.password)
        .with_timeout(POLL)
        .p110(host.to_string())
        .await
        .map_err(|e| match e {
            tapo::Error::Tapo(tapo::TapoResponseError::Unauthorized { .. }) => "invalid_auth",
            _ => "cannot_connect",
        })?;
    let info = plug.get_device_info().await.map_err(|_| "cannot_connect")?;
    if info.model != "P110M" || mac(&info.mac).as_deref() != Some(id) {
        return Err("cannot_connect");
    }
    Ok((plug, info))
}

struct Command {
    on: bool,
    reply: oneshot::Sender<bool>,
}
struct Relay {
    hass: Hass,
    id: EntityId,
    tx: mpsc::Sender<Command>,
}
impl Switch for Relay {
    fn entity_id(&self) -> &EntityId {
        &self.id
    }
    fn available(&self) -> bool {
        !self.tx.is_closed()
            && self
                .hass
                .states()
                .get(&self.id)
                .is_some_and(|s| matches!(s.state.as_str(), "on" | "off"))
    }
    fn is_on(&self) -> bool {
        self.hass
            .states()
            .get(&self.id)
            .is_some_and(|s| s.state == "on")
    }
    fn turn(&self, on: bool) -> BoxFuture<'_> {
        Box::pin(async move {
            let (reply, result) = oneshot::channel();
            let failed = || ServiceError::Failed("TP-Link plug unavailable".into());
            self.tx
                .try_send(Command { on, reply })
                .map_err(|_| failed())?;
            if result.await == Ok(true) {
                Ok(())
            } else {
                Err(failed())
            }
        })
    }
}

struct Row {
    id: EntityId,
    attrs: Map<String, Value>,
}
struct Entities {
    components: Arc<Components>,
    rows: [Option<Row>; 4],
}
impl Drop for Entities {
    fn drop(&mut self) {
        if let Some(row) = &self.rows[0] {
            self.components.switches().remove(&row.id)
        }
    }
}

const FEATURES: [(&str, &str, &str); 4] = [
    ("", "", ""),
    (
        "current_power_w",
        "current_consumption",
        "Current consumption",
    ),
    (
        "today_energy_kwh",
        "consumption_today",
        "Today's consumption",
    ),
    (
        "consumption_this_month",
        "consumption_this_month",
        "This month's consumption",
    ),
];
fn unique_id(device: &str, suffix: &str) -> String {
    let id = device.split('_').nth(1).unwrap_or(device);
    if suffix.is_empty() {
        id.into()
    } else {
        format!("{id}_{suffix}")
    }
}

impl Entities {
    fn register(
        c: &Arc<Components>,
        entry: &Map<String, Value>,
        info: &Info,
        tx: mpsc::Sender<Command>,
    ) -> Option<Self> {
        let registry = c.registry()?;
        if registry.read_only().is_some() {
            return None;
        }
        let entry_id = entry.get("entry_id")?.as_str()?;
        let _guard = crate::switchbot_cloud::SETUP.lock();
        let device = registry.get_or_create_device(DeviceInfo {
            config_entry_id: entry_id.into(),
            identifiers: vec![json!([DOMAIN, info.device_id])],
            connections: vec![json!(["mac", mac(&info.mac)?])],
            manufacturer: Some("TP-Link".into()),
            model: Some(info.model.clone()),
            name: Some(info.nickname.clone()),
            sw_version: Some(info.fw_ver.clone()),
            hw_version: Some(info.hw_ver.clone()),
            ..Default::default()
        });
        let name = device.name_by_user.as_deref().unwrap_or(&info.nickname);
        let rows = std::array::from_fn(|i| {
            let (suffix, key, label) = FEATURES[i];
            let sensor = i != 0;
            let domain = if sensor { "sensor" } else { "switch" };
            let class = if i == 1 { "power" } else { "energy" };
            let unit = if i == 1 { "W" } else { "kWh" };
            let state_class = if i == 1 {
                "measurement"
            } else {
                "total_increasing"
            };
            let unique = unique_id(&info.device_id, suffix);
            let row = registry.get_or_create_entity(
                domain,
                DOMAIN,
                &unique,
                device.disabled_by.as_ref().map(|_| "device".into()),
                EntityPatch {
                    config_entry_id: Some(Some(entry_id.into())),
                    device_id: Some(Some(device.id.clone())),
                    has_entity_name: Some(true),
                    original_name: Some(sensor.then(|| label.into())),
                    object_id_base: Some(sensor.then(|| label.into())),
                    translation_key: Some(sensor.then(|| key.into())),
                    original_device_class: Some(sensor.then(|| class.into())),
                    unit_of_measurement: Some(sensor.then(|| unit.into())),
                    capabilities: Some(sensor.then(|| json!({"state_class":state_class}))),
                    pref_disable_new: entry.get("pref_disable_new_entities")
                        == Some(&Value::Bool(true)),
                    ..Default::default()
                },
            );
            if row.disabled_by.is_some() || device.disabled_by.is_some() {
                return None;
            }
            let mut attrs = Map::new();
            if sensor {
                attrs.insert("device_class".into(), json!(class));
                attrs.insert("unit_of_measurement".into(), json!(unit));
                attrs.insert("state_class".into(), json!(state_class));
            }
            let friendly = if sensor {
                format!("{name} {label}")
            } else {
                name.to_owned()
            };
            attrs.insert(
                "friendly_name".into(),
                json!(row.name.as_deref().unwrap_or(&friendly)),
            );
            Some(Row {
                id: EntityId::parse(&row.entity_id).ok()?,
                attrs,
            })
        });
        if let Some(row) = &rows[0] {
            c.switches().add(Arc::new(Relay {
                hass: c.hass().clone(),
                id: row.id.clone(),
                tx,
            }))
        }
        Some(Self {
            components: c.clone(),
            rows,
        })
    }
    fn write(&self, i: usize, value: &str) {
        if let Some(row) = &self.rows[i] {
            let hass = self.components.hass();
            if hass
                .states()
                .get(&row.id)
                .is_none_or(|s| s.state != value || s.attributes != row.attrs)
            {
                hass.set_state(row.id.clone(), value, row.attrs.clone());
            }
        }
    }
    fn relay(&self, on: bool) {
        self.write(0, if on { "on" } else { "off" })
    }
    async fn energy(&self, plug: &Plug) {
        if self.rows[1..].iter().all(Option::is_none) {
            return;
        }
        let values = poll_energy(
            self.rows[1].is_some(),
            plug.get_energy_usage(),
            plug.get_energy_meter_data(),
            plug.get_current_power(),
        )
        .await;
        for (i, value) in values.into_iter().enumerate() {
            self.write(i + 1, value.as_deref().unwrap_or("unavailable"));
        }
    }
}

// Futures are lazy. A device with power in its usage reply needs one RPC.
async fn poll_energy(
    want_power: bool,
    usage: impl Future<Output = Result<tapo::responses::EnergyUsageResult, tapo::Error>>,
    meter: impl Future<Output = Result<tapo::responses::EnergyMeterDataResult, tapo::Error>>,
    current: impl Future<Output = Result<tapo::responses::CurrentPowerResult, tapo::Error>>,
) -> [Option<smol_str::SmolStr>; 3] {
    let usage = usage.await.ok();
    let mut power = usage.as_ref().and_then(|e| e.current_power);
    if power.is_none() && want_power {
        power = match meter.await {
            Ok(meter) => Some(meter.power_mw),
            Err(_) => current
                .await
                .ok()
                .and_then(|p| p.current_power.checked_mul(1000)),
        };
    }
    let totals = usage.map(|e| (e.today_energy, e.month_energy));
    [power, totals.map(|p| p.0), totals.map(|p| p.1)]
        .map(|n| n.map(|n| smol_str::format_smolstr!("{:?}", n as f64 / 1000.0)))
}
fn moved(found: &[(String, Ipv4Addr)], id: &str, host: Ipv4Addr) -> Option<Ipv4Addr> {
    found
        .iter()
        .find(|(mac, ip)| mac == id && *ip != host)
        .map(|(_, ip)| *ip)
}

pub fn spawn(
    c: &Arc<Components>,
    entry: Map<String, Value>,
    status: Status,
) -> tokio::task::JoinHandle<()> {
    let _ = c.switches();
    tokio::spawn(run(c.clone(), entry, status, c.hass().setup_guard()))
}

async fn run(
    c: Arc<Components>,
    entry: Map<String, Value>,
    status: Status,
    ready: ha_core::SetupGuard,
) {
    let mut ready = Some(ready);
    let data = entry.get("data").unwrap_or(&Value::Null);
    let key = data["credential_id"].as_str().unwrap_or_default();
    let path = status.entry().and_then(|(e, _)| secret_path(e, key));
    let credentials = tokio::task::spawn_blocking(move || {
        serde_json::from_slice::<Credentials>(&std::fs::read(path?).ok()?).ok()
    })
    .await
    .ok()
    .flatten();
    let host = data["host"]
        .as_str()
        .and_then(|h| h.parse::<Ipv4Addr>().ok())
        .filter(Ipv4Addr::is_private);
    let id = entry.get("unique_id").and_then(Value::as_str).and_then(mac);
    let (Some(credentials), Some(mut host), Some(id)) = (credentials, host, id) else {
        status.set(
            EntryState::SetupError,
            Some("Add this P110M again to authenticate".into()),
        );
        return;
    };
    let polling = entry.get("pref_disable_polling") != Some(&Value::Bool(true));
    let mut tries = 0u32;
    let mut tried_alternate = false;
    let mut entities: Option<Entities> = None;
    let mut revision = status
        .entry()
        .and_then(|(e, k)| e.data_value(k, "host"))
        .map_or(0, |(_, rev)| rev);
    loop {
        let (plug, info) = match login(host, &id, &credentials).await {
            Ok(ok) => ok,
            Err("invalid_auth") => {
                // A new tenant of the old lease may reject this account.
                // Never retry the same rejected login in a loop.
                if !tried_alternate
                    && let Some(ip) = moved(&config_flow::discover(None).await, &id, host)
                {
                    host = ip;
                    tried_alternate = true;
                    continue;
                }
                status.set(
                    EntryState::SetupError,
                    Some("Check TP-Link credentials".into()),
                );
                return;
            }
            Err(_) => {
                status.set(
                    EntryState::SetupRetry,
                    Some("Cannot connect to P110M".into()),
                );
                drop(ready.take());
                c.hass()
                    .setup_retry_wait(Duration::from_secs((5u64 << tries.min(7)).min(600)))
                    .await;
                tries = tries.saturating_add(1);
                if let Some((_, ip)) = config_flow::discover(None)
                    .await
                    .into_iter()
                    .find(|(m, _)| m == &id)
                {
                    host = ip
                }
                continue;
            }
        };
        if let Some((entries, key)) = status.entry()
            && let Some((saved, rev)) = entries.data_value(key, "host")
            && rev == revision
            && saved != host.to_string()
            && entries.replace_data_value(key, "host", rev, &host.to_string())
        {
            revision = entries.data_value(key, "host").map_or(rev, |(_, r)| r);
        }
        tries = 0;
        tried_alternate = false;
        drop(entities.take());
        let (tx, mut rx) = mpsc::channel(8);
        let Some(rows) = Entities::register(&c, &entry, &info, tx.clone()) else {
            status.set(EntryState::SetupError, None);
            return;
        };
        rows.relay(info.device_on);
        rows.energy(&plug).await;
        status.set(EntryState::Loaded, None);
        drop(ready.take());
        let mut next = c.hass().clock().instant() + POLL;
        loop {
            tokio::select! {
                Some(cmd) = rx.recv() => {
                    let sent = if cmd.on { plug.on().await } else { plug.off().await };
                    if sent.is_ok() { rows.relay(cmd.on) }
                    let _ = cmd.reply.send(sent.is_ok());
                    if sent.is_err() { break }
                }
                () = tokio::time::sleep_until(next), if polling => {
                    let Ok(updated) = plug.get_device_info().await else { break };
                    rows.relay(updated.device_on);
                    rows.energy(&plug).await;
                    next = c.hass().clock().instant() + POLL;
                }
            }
        }
        for i in 0..4 {
            rows.write(i, "unavailable")
        }
        entities = Some(rows);
    }
}

#[cfg(test)]
mod tests;
