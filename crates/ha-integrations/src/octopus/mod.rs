//! Native UK electricity monitoring. HA 2026.6.1 has no built-in Octopus
//! Energy UK component. Use a distinct domain so an imported HACS entry
//! cannot be mistaken for our credentials or registry rows.
mod api;
pub mod config_flow;
mod readings;
#[cfg(test)]
mod tests;

use crate::{
    Endpoints,
    components::Components,
    config_entries::{EntryState, Status},
    naming::Names,
};
use api::{Api, Meter};
use ha_registry::{DeviceInfo, EntityPatch};
use readings::{HALF, Period, Readings};
use serde_json::{Map, Value, json};
use std::{sync::Arc, time::Duration};

pub const DOMAIN: &str = "octopus_energy_uk";
pub const COMPONENTS: &[&str] = &[DOMAIN, "sensor"];

struct Sensor(&'static str, &'static str, Option<&'static str>);
const SENSORS: [Sensor; 7] = [
    Sensor("Current unit rate", "GBP/kWh", None),
    Sensor("Standing charge", "GBP/day", None),
    Sensor("Latest consumption", "kWh", Some("energy")),
    Sensor("Latest estimated cost", "GBP", Some("monetary")),
    Sensor("Daily consumption", "kWh", Some("energy")),
    Sensor("Daily estimated cost", "GBP", Some("monetary")),
    Sensor("Live demand", "W", Some("power")),
];

/// Blocking sink for timestamped consumption and cost deltas.
pub type Import = std::sync::Arc<dyn Fn(&str, &str, &str, &[(i64, f64)]) + Send + Sync>;
struct Device {
    statistics_id: Option<String>,
    id: String,
    name: String,
    live: bool,
}
impl Device {
    fn register(c: &Components, entry: &str, m: &Meter, live: bool, disable: bool) -> Self {
        let id = format!("{entry}_{}_{}", m.mpan, m.serial);
        let name = format!("Octopus {}", m.serial);
        let live = live && m.device.is_some();
        let mut statistics_id = None;
        let _lock = crate::switchbot_cloud::SETUP.lock();
        if let Some(reg) = c.registry().filter(|r| r.read_only().is_none()) {
            let device = reg.get_or_create_device(DeviceInfo {
                config_entry_id: entry.into(),
                identifiers: vec![json!([DOMAIN, id])],
                manufacturer: Some("Octopus Energy".into()),
                name: Some(name.clone()),
                ..Default::default()
            });
            statistics_id = Some(device.id.clone());
            for Sensor(label, unit, class) in &SENSORS[..if live { 7 } else { 6 }] {
                reg.get_or_create_entity(
                    "sensor",
                    DOMAIN,
                    &format!("{id}_{label}"),
                    None,
                    EntityPatch {
                        config_entry_id: Some(Some(entry.into())),
                        device_id: Some(Some(device.id.clone())),
                        has_entity_name: Some(true),
                        original_name: Some(Some((*label).into())),
                        object_id_base: Some(Some((*label).into())),
                        unit_of_measurement: Some(Some((*unit).into())),
                        original_device_class: Some(class.map(String::from)),
                        pref_disable_new: disable,
                        ..Default::default()
                    },
                );
            }
        }
        Self {
            id,
            name,
            live,
            statistics_id,
        }
    }

    fn write(&self, c: &Components, index: usize, value: Option<f64>, period: Option<&Period>) {
        let _lock = crate::switchbot_cloud::SETUP.lock();
        let Sensor(label, unit, class) = SENSORS[index];
        let reg = c.registries();
        let names = Names::new(c.hass(), &reg, DOMAIN);
        if names
            .registry_device(&self.id)
            .is_some_and(|d| d.disabled_by.is_some())
        {
            return;
        }
        let Some((eid, friendly)) = names.entity(
            "sensor",
            &format!("{}_{label}", self.id),
            &self.id,
            &self.name,
            Some(label),
        ) else {
            return;
        };
        let mut attrs = Map::new();
        attrs.insert("friendly_name".into(), friendly.into());
        attrs.insert("unit_of_measurement".into(), unit.into());
        if let Some(class) = class {
            attrs.insert("device_class".into(), class.into());
        }
        if class == Some("power") {
            attrs.insert("state_class".into(), "measurement".into());
        }
        if let Some(p) = period {
            attrs.insert("period_start".into(), json!(p.start));
            attrs.insert("period_end".into(), json!(p.end));
        }
        let state = value
            .map(|v| {
                format!("{v:.6}")
                    .trim_end_matches('0')
                    .trim_end_matches('.')
                    .to_owned()
            })
            .unwrap_or_else(|| "unavailable".into());
        c.hass().set_state(eid, state, attrs);
    }

    fn publish(&self, c: &Components, r: &Readings) {
        self.write(c, 0, r.rate, None);
        self.write(c, 1, r.standing, None);
        for (index, p) in [(2, r.latest.as_ref()), (4, r.daily.as_ref())] {
            self.write(c, index, p.map(|p| p.energy), p);
            self.write(c, index + 1, p.and_then(|p| p.cost), p);
        }
    }
    fn unavailable(&self, c: &Components) {
        self.publish(c, &Readings::default());
        if self.live {
            self.write(c, 6, None, None)
        }
    }
}

pub(crate) fn spawn(
    c: &Arc<Components>,
    entry: Map<String, Value>,
    endpoints: &Endpoints,
    status: Status,
) -> tokio::task::JoinHandle<()> {
    let c = c.clone();
    let base = endpoints.octopus.clone();
    let import = endpoints.octopus_statistics.clone();
    let mut ready = Some(c.hass().setup_guard());
    tokio::spawn(async move {
        status.set(EntryState::SetupInProgress, None);
        let Some(data) = entry.get("data") else {
            status.set(EntryState::SetupError, None);
            return;
        };
        let (Some(key), Some(account), Some(id)) = (
            data["api_key"].as_str(),
            data["account"].as_str(),
            entry.get("entry_id").and_then(Value::as_str),
        ) else {
            status.set(EntryState::SetupError, None);
            return;
        };
        let Ok(api) = Api::new(&base, key) else {
            status.set(EntryState::SetupError, None);
            return;
        };
        let mini = data["home_mini"] == true;
        let disable = entry.get("pref_disable_new_entities") == Some(&Value::Bool(true));
        let polling = entry.get("pref_disable_polling") != Some(&Value::Bool(true));
        let clock = c.hass().clock();
        let mut devices = Vec::<(Device, Meter)>::new();
        loop {
            let now = clock.now();
            // Re-read agreements and prices at the next settlement boundary.
            let until = clock.instant()
                + Duration::from_secs(
                    (HALF.as_secs() as i64 - now.as_second().rem_euclid(1800)) as u64,
                );

            let Ok((token, meters)) = api.discover(account, now).await else {
                for (d, _) in &devices {
                    d.unavailable(&c)
                }
                status.set(EntryState::SetupRetry, None);
                drop(ready.take());
                tokio::time::sleep(Duration::from_secs(300)).await;
                continue;
            };
            let mut next = Vec::new();
            for m in meters {
                let live = mini && m.device.is_some();
                let d = if let Some(i) = devices.iter().position(|(d, old)| {
                    old.mpan == m.mpan && old.serial == m.serial && d.live == live
                }) {
                    devices.swap_remove(i).0
                } else {
                    Device::register(&c, id, &m, mini, disable)
                };
                next.push((d, m));
            }
            for (d, _) in devices {
                d.unavailable(&c)
            }
            devices = next;
            for (d, m) in &devices {
                let readings = api.readings(m, clock.now()).await;
                d.publish(&c, &readings);
                if let (Some(sink), Some(key)) = (&import, &d.statistics_id)
                    && !readings.intervals.is_empty()
                {
                    let sink = sink.clone();
                    let prefix = format!("{DOMAIN}:{key}");
                    let name = d.name.clone();
                    let _ = tokio::task::spawn_blocking(move || {
                        let usage: Vec<_> =
                            readings.intervals.iter().map(|&(t, v, _)| (t, v)).collect();
                        let costs: Vec<_> = readings
                            .intervals
                            .iter()
                            .filter_map(|&(t, _, c)| c.map(|v| (t, v)))
                            .collect();
                        sink(
                            &format!("{prefix}_consumption"),
                            &format!("{name} Consumption"),
                            "kWh",
                            &usage,
                        );
                        sink(
                            &format!("{prefix}_cost"),
                            &format!("{name} Cost"),
                            "GBP",
                            &costs,
                        );
                    })
                    .await;
                }
            }
            let mut first = true;
            loop {
                for (d, m) in &devices {
                    if let Some(device) = m.device.as_deref().filter(|_| d.live) {
                        let watts = api
                            .demand(&token, device, clock.now())
                            .await
                            .map(|(_, w)| w);
                        d.write(&c, 6, watts, None);
                    }
                }
                if first {
                    status.set(EntryState::Loaded, None);
                    drop(ready.take());
                    first = false;
                }
                if !polling {
                    return;
                }
                if !devices.iter().any(|(d, _)| d.live) {
                    tokio::time::sleep_until(until).await;
                    break;
                }
                tokio::select! {
                    _ = tokio::time::sleep_until(until) => break,
                    _ = tokio::time::sleep(Duration::from_secs(60)) => {}
                }
            }
        }
    })
}
