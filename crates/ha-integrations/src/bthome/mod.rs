//! The `bthome` integration (`components/bthome` at HA 2026.6.1, on
//! `bthome-ble` 3.23.2): sensors, buttons and the like that advertise in the
//! BTHome format, plain or encrypted, heard by the ESPHome Bluetooth proxies
//! ([`crate::bluetooth`]). `parser` reads the advertisements;
//! `descriptions.txt` has HA's entity descriptions.
//!
//! Not there: the `bthome` device triggers and logbook lines (the event
//! entities and the `bthome_ble_event` event are), and the repair issue about
//! a device that stopped encrypting: `hars` ignores what it sends, as HA
//! does, and logs it. Unlike `bthome-ble` 3.23.2, replay protection stays
//! active after authentication failures clear `verified` (see [`parser`]).

pub(crate) mod config_flow;
pub(crate) mod parser;
#[cfg(test)]
mod tests;

use crate::bluetooth::passive::{DeviceNames, Entities, EventClass, Keeps, Platform, Reading};
use crate::bluetooth::{Bluetooth, Following, Inbox, Info, Listener, parse_address};
use crate::components::{Components, Follower};
use crate::config_entries::{ConfigEntries, EntryState, Status};
use ha_core::{Context, Event, EventKind, SetupGuard};
use parking_lot::Mutex;
use parser::Parser;
use serde_json::{Map, Value, json};
use smol_str::SmolStr;
use std::sync::{Arc, Weak};
use tokio::sync::Notify;

pub const DOMAIN: &str = "bthome";

/// What a running `bthome` entry adds to `get_config`'s `components`.
pub const COMPONENTS: &[&str] = &["bthome", "binary_sensor", "event", "sensor"];

const BUTTON: &[&str] = &[
    "press",
    "double_press",
    "triple_press",
    "long_press",
    "long_double_press",
    "long_triple_press",
    "hold_press",
];
const DIMMER: &[&str] = &["rotate_left", "rotate_right"];
const COMMAND: &[&str] = &["off", "on", "toggle", "step_up", "step_down"];

static PLATFORM: Platform = Platform {
    domain: DOMAIN,
    descriptions: include_str!("descriptions.txt"),
    events: &[
        EventClass {
            class: "button",
            name: "Button",
            device_class: Some("button"),
            types: BUTTON,
        },
        EventClass {
            class: "dimmer",
            name: "Dimmer",
            device_class: None,
            types: DIMMER,
        },
        EventClass {
            class: "command",
            name: "Command",
            device_class: None,
            types: COMMAND,
        },
    ],
};

/// A running entry.
struct Sensor {
    hass: ha_core::Hass,
    components: Weak<Components>,
    bluetooth: Arc<Bluetooth>,
    store: Option<Arc<ConfigEntries>>,
    entry_id: String,
    title: String,
    address: SmolStr,
    has_key: bool,
    state: Mutex<State>,
    /// The device is back.
    back: Notify,
}

struct State {
    parser: Parser,
    entities: Entities,
    /// `CONF_DISCOVERED_EVENT_CLASSES`.
    known_events: Vec<SmolStr>,
    /// `encryption_downgrade_logged`.
    downgrade_logged: bool,
}

impl Listener for Sensor {
    fn heard(&self, inbox: &Inbox) {
        if crate::esphome::is_stopping(&self.hass) {
            while inbox.take().is_some() {}
            return;
        }
        let waits = {
            let mut state = self.state.lock();
            while let Some(info) = inbox.take() {
                if state.entities.alive && !crate::esphome::is_stopping(&self.hass) {
                    self.process(&mut state, &info);
                }
            }
            !crate::esphome::is_stopping(&self.hass) && state.entities.waits()
        };
        if waits
            && !crate::esphome::is_stopping(&self.hass)
            && let Some(components) = self.components.upgrade()
        {
            self.make(&components);
        }
    }
}

impl Keeps for Sensor {
    fn stored(&self) -> Value {
        self.state.lock().entities.stored()
    }
}

impl Sensor {
    fn make(&self, components: &Components) {
        // No other entry is set up, or removed, meanwhile.
        let _one = crate::switchbot_cloud::SETUP.lock();
        self.state.lock().entities.make(components);
    }

    /// Change the entry's data.
    fn update_entry(&self, key: &str, value: Value) {
        if let Some(store) = &self.store {
            store.update(&self.entry_id, |entry| {
                let Some(data) = entry.get_mut("data").and_then(Value::as_object_mut) else {
                    return false;
                };
                let changed = data.get(key) != Some(&value);
                data.insert(key.to_owned(), value);
                changed
            });
        }
    }

    /// `process_service_info`.
    fn process(&self, state: &mut State, info: &Arc<Info>) {
        let mut update = state.parser.update(info);
        let came_back = !state.entities.available;
        let State {
            parser,
            entities,
            known_events,
            ..
        } = state;
        if parser.downgrade {
            // Perhaps somebody else's: nothing of it is taken.
            if !std::mem::replace(&mut state.downgrade_logged, true) {
                tracing::warn!(
                    "BTHome device {} was previously encrypted but is now sending unencrypted \
                     data. This could be a spoofing attempt. Data will be ignored until resolved",
                    self.title
                );
            }
            entities.heard(None, Vec::new());
            if came_back {
                self.back.notify_one();
            }
            return;
        }
        if parser.verified && std::mem::take(&mut state.downgrade_logged) {
            tracing::info!(
                "BTHome device {} is now sending encrypted data again. Resuming normal operation",
                self.title
            );
        }
        if entities.sleepy != parser.sleepy && parser.device.is_some() {
            entities.sleepy = parser.sleepy;
            self.update_entry("sleepy_device", parser.sleepy.into());
        }
        let names = parser.device.as_ref().and_then(|d| {
            (!entities.has_device_names(Some(&d.name), Some(d.model), d.manufacturer)).then(|| {
                DeviceNames {
                    name: Some(d.name.clone()),
                    model: Some(d.model.to_owned()),
                    manufacturer: d.manufacturer.map(str::to_owned),
                }
            })
        });
        if parser.device.is_some() {
            update.readings.push(Reading {
                key: SmolStr::new_static("signal_strength"),
                binary: false,
                class: "signal_strength",
                unit: "dBm",
                value: info.rssi.into(),
            });
        }
        if entities.heard(names, update.readings) {
            self.bluetooth.restore.changed();
        }
        let hass = |c: &Arc<Components>| c.hass().clone();
        if !update.events.is_empty()
            && let Some(components) = self.components.upgrade()
        {
            let hass = hass(&components);
            let version = parser.device.as_ref().map(|d| d.sw_version);
            let device = components
                .registry()
                .and_then(|r| entities.device_row(r, version));
            for event in update.events {
                if !known_events.contains(&event.key) {
                    known_events.push(event.key.clone());
                    self.update_entry("known_events", json!(known_events));
                }
                let now = hass.clock().now();
                let kind = EventKind::Custom {
                    name: "bthome_ble_event".into(),
                    data: json!({
                        "device_id": device,
                        "address": self.address,
                        "event_class": event.key,
                        "event_type": event.kind,
                        "event_properties": event.properties,
                    }),
                };
                hass.bus().fire(Event::new(kind, now, Context::at(now)));
                entities.event(event);
            }
        }
        // `async_start_reauth`: deduplicated against pending and active flows,
        // so dismissing or evicting a prompt allows a later failed packet to
        // request reauthentication again.
        let refused = parser.encrypted && !parser.verified;
        if refused
            && let Some(store) = &self.store
            && store.request_reauth(&self.entry_id)
        {
            let with = if self.has_key { "another" } else { "a" };
            tracing::warn!("{} needs {with} encryption key", self.title);
        }
        if came_back {
            self.back.notify_one();
        }
    }
}

/// What `Components` holds for the entry: not the entry's, which goes with
/// its task.
struct Follow(Weak<Sensor>);

impl Follower for Follow {
    fn registry_changed(&self, components: &Components) {
        if let Some(sensor) = self.0.upgrade() {
            sensor.state.lock().entities.renamed(components);
        }
    }
}

/// The entry's end: nothing of it is written after.
struct Stopped(Arc<Sensor>);

impl Drop for Stopped {
    fn drop(&mut self) {
        let data = {
            let mut state = self.0.state.lock();
            state.entities.alive = false;
            state.entities.stored()
        };
        if let Some(components) = self.0.components.upgrade() {
            let restore = &self.0.bluetooth.restore;
            restore.stopped(components.hass(), &self.0.entry_id, data);
        }
    }
}

/// Set up an entry and keep its entities current.
pub async fn run(
    components: Arc<Components>,
    entry: Map<String, Value>,
    ready: SetupGuard,
    status: Status,
) {
    let hass = components.hass().clone();
    let text = |v: Option<&Value>| v.and_then(Value::as_str).unwrap_or_default().to_owned();
    let data = entry.get("data").cloned().unwrap_or_default();
    let title = text(entry.get("title"));
    let bindkey = data["bindkey"].as_str().filter(|k| !k.is_empty());
    let key = bindkey.map(parser::parse_key);
    let unique_id = text(entry.get("unique_id"));
    let (Some(address), false) = (parse_address(&unique_id), key == Some(None)) else {
        tracing::error!("bthome: {title}: the entry's address or key isn't one");
        status.set(EntryState::SetupError, None);
        return;
    };
    let entry_id = text(entry.get("entry_id"));
    let store = status.entry().map(|(store, _)| store.clone());
    let dir = store.as_ref().and_then(|s| s.config_dir());
    let bluetooth = components.bluetooth.clone();
    let restored = bluetooth.restore.take(&hass, dir, &entry_id).await;
    let disable_new = entry.get("pref_disable_new_entities") == Some(&Value::Bool(true));
    let mut entities = Entities::new(&hass, &PLATFORM, address, &entry_id, disable_new);
    entities.sleepy = data["sleepy_device"] == true;
    entities.available = bluetooth.last(address).is_some();
    if let Some(restored) = &restored {
        entities.restore(restored);
    }
    let known = data["known_events"].as_array();
    let known = known.into_iter().flatten().filter_map(Value::as_str);
    let sensor = Arc::new(Sensor {
        hass: hass.clone(),
        components: Arc::downgrade(&components),
        bluetooth: bluetooth.clone(),
        store,
        entry_id: entry_id.clone(),
        title,
        address: unique_id.into(),
        has_key: key.is_some(),
        state: Mutex::new(State {
            parser: Parser::new(key.flatten().as_ref()),
            entities,
            known_events: known.map(SmolStr::new).collect(),
            downgrade_logged: false,
        }),
        back: Notify::new(),
    });
    let _stopped = Stopped(sensor.clone());
    {
        let _one = crate::switchbot_cloud::SETUP.lock();
        components.follow(&entry_id, Arc::new(Follow(Arc::downgrade(&sensor))));
        let mut state = sensor.state.lock();
        state.entities.make(&components);
        state.entities.known_events(&components);
    }
    let keeps: Weak<dyn Keeps> = Arc::<_>::downgrade(&(sensor.clone() as _));
    bluetooth.restore.add(&entry_id, keeps);
    let following = bluetooth.follow(address, &sensor);
    status.set(EntryState::Loaded, None);
    drop(ready);
    watch(&sensor, &following).await
}

/// Mark the entities unavailable when the device is gone. Sleeps until it
/// may be, and with no timer while it is.
async fn watch(sensor: &Sensor, following: &Following) {
    loop {
        let gone_at = {
            // Under this lock, what is heard now comes after.
            let mut state = sensor.state.lock();
            let at = following.gone_at();
            if at.is_none() {
                state.entities.gone();
            }
            at
        };
        match gone_at {
            Some(at) => {
                tokio::select! {
                    () = tokio::time::sleep_until(at) => {}
                    () = following.inbox.moved.notified() => {}
                }
            }
            None => sensor.back.notified().await,
        }
    }
}
