//! A bridge at work (`HomeKit`, `HomeBridge` and HAP-python's
//! `AccessoryDriver`): its accessories, whom it is paired with, and the
//! controllers that are connected.

use super::about;
use super::ids::{Aids, Iids, aid_store, iid_store};
use super::kinds::{Call, Config, Desk, Later, Thing, choose, text};
use crate::hap::host::{Host, Uuid};
use crate::hap::served::{Accessory, At, News};
use crate::homekit_controller::Names;
use ha_core::entityfilter::{EntityFilter, FilterLists};
use ha_core::py::str_json;
use ha_core::storage::{Store, write_atomic};
use ha_core::{Context, EntityId, Event, EventKind, Hass, State};
use ha_registry::Registries;
use parking_lot::Mutex;
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::sync::Notify;
use tokio::time::Instant;

/// `MAX_DEVICES`, the bridge among them.
const MOST: usize = 150;
/// `RELOAD_ON_CHANGE_ATTRS`.
const SHAPE: [&str; 3] = ["supported_features", "device_class", "unit_of_measurement"];
/// Those of lights.
const LIGHT_SHAPE: [&str; 3] = [
    "supported_color_modes",
    "max_color_temp_kelvin",
    "min_color_temp_kelvin",
];

/// `EVENT_HOMEKIT_CHANGED`.
const CHANGED: &str = "homekit_state_change";

/// `HAP_SERVER_STATUS`.
mod status {
    pub const FAILED: i64 = -70402;
    pub const READ_ONLY: i64 = -70404;
    pub const GONE: i64 = -70409;
    pub const INVALID: i64 = -70410;
}

/// What the entry says is to be served.
pub(super) struct Wanted {
    /// The bridge's name.
    pub name: String,
    pub title: String,
    pub filter: EntityFilter,
    /// Only the first entity, without a bridge.
    alone: bool,
    /// Locks and the like get an entry of their own.
    without_alone: bool,
    entities: HashMap<String, Config>,
}

fn list(of: &Value, key: &str) -> Vec<String> {
    let all = of.get(key).and_then(Value::as_array);
    let texts = all.into_iter().flatten().filter_map(Value::as_str);
    texts.map(str::to_owned).collect()
}

impl Wanted {
    pub fn parse(entry: &Map<String, Value>) -> Self {
        let empty = Map::new();
        let part = |key: &str| entry.get(key).and_then(Value::as_object).unwrap_or(&empty);
        let (data, options) = (part("data"), part("options"));
        // Options of an entry from YAML are in its data until it is set up.
        let option = |key: &str| options.get(key).or_else(|| data.get(key));
        let filter = option("filter").cloned().unwrap_or_default();
        let side = |side: &str| FilterLists {
            domains: list(&filter, &format!("{side}_domains")),
            entities: list(&filter, &format!("{side}_entities")),
            entity_globs: list(&filter, &format!("{side}_entity_globs")),
        };
        let entities = option("entity_config").and_then(Value::as_object);
        let entities = entities
            .into_iter()
            .flatten()
            .filter_map(|(id, config)| Some((id.clone(), config.as_object()?.clone())));
        Self {
            name: text(data, "name")
                .unwrap_or("Home Assistant Bridge")
                .to_owned(),
            title: text(entry, "title").unwrap_or_default().to_owned(),
            filter: EntityFilter::new(side("include"), side("exclude")),
            alone: option("mode").is_some_and(|mode| mode == "accessory"),
            without_alone: data.get("exclude_accessory_mode") == Some(&true.into()),
            entities: entities.collect(),
        }
    }
}

/// What one request sent to a service of an accessory.
type Together = (u64, u16, Vec<(At, Value)>);

/// What an entity is to an accessory.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Role {
    Main,
    Battery,
    Charging,
}

/// The battery of what an entity is part of.
struct Battery {
    level: At,
    charging: At,
    low: At,
    threshold: f64,
    /// The entities that say so, instead of the accessory's own.
    sensor: Option<EntityId>,
    charger: Option<EntityId>,
}

struct Part {
    entity: EntityId,
    accessory: Accessory,
    thing: Box<dyn Thing>,
    /// Its class in Home Assistant.
    class: &'static str,
    battery: Option<Battery>,
    available: bool,
    due: Vec<Instant>,
}

#[derive(Default)]
struct Parts {
    /// The bridge itself, unless an accessory is served alone.
    bridge: Option<Accessory>,
    all: Vec<Part>,
    /// Whom a change of an entity concerns, by number.
    by_entity: HashMap<EntityId, Vec<(u64, Role)>>,
    aids: Aids,
    iids: Iids,
}

/// A controller with a session.
pub(super) struct Visitor {
    pub who: Uuid,
    subscribed: HashSet<(u64, u64)>,
    /// What it is to be told, one value for each characteristic.
    news: Vec<News>,
    pub wake: Arc<Notify>,
    /// The timed writes it announced: when they end.
    prepared: HashMap<u64, Instant>,
}

pub(super) struct Bridge {
    pub hass: Hass,
    pub wanted: Wanted,
    pub entry_id: String,
    config_dir: PathBuf,
    /// One accessory's integration, by its domain.
    name_of: Names,
    pub host: Mutex<Host>,
    parts: Mutex<Parts>,
    visitors: Mutex<HashMap<u64, Visitor>>,
    next: AtomicU64,
    /// Something is due sooner.
    pub sooner: Notify,
    /// What it announces changed.
    pub changed: Notify,
    saving: Mutex<()>,
}

fn charging(state: &State) -> Option<bool> {
    let charging = state.attributes.get("battery_charging");
    charging.filter(|c| !c.is_null()).map(|c| *c == true)
}

impl Battery {
    /// `async_update_battery`.
    fn show(&self, accessory: &mut Accessory, level: Option<&Value>, charging: Option<bool>) {
        let level = level.and_then(|level| crate::num::py_float_str(&str_json(level)));
        if let Some(level) = level.filter(|l| l.is_finite()) {
            accessory.set(self.level, level);
            accessory.set(self.low, level < self.threshold);
        }
        if let Some(charging) = charging {
            accessory.set(self.charging, charging);
        }
    }
}

impl Part {
    fn desk<T>(
        &mut self,
        hass: &Hass,
        calls: &mut Vec<Call>,
        work: impl FnOnce(&mut dyn Thing, &mut Desk<'_>) -> T,
    ) -> T {
        let mut later = Vec::new();
        let mut desk = Desk {
            hass,
            entity: &self.entity,
            accessory: &mut self.accessory,
            calls,
            later: &mut later,
        };
        let done = work(&mut *self.thing, &mut desk);
        for later in later {
            let after = match later {
                Later::Also(after) => after,
                Later::Instead(after) => {
                    self.due.clear();
                    after
                }
            };
            self.due.push(Instant::now() + after);
        }
        done
    }

    /// `async_update_state_callback`.
    fn update(&mut self, hass: &Hass, calls: &mut Vec<Call>, state: &State) {
        if matches!(state.state.as_str(), "unavailable" | "unknown") {
            return;
        }
        if let Some(battery) = &self.battery {
            let level = state.attributes.get("battery_level");
            let level = level.filter(|l| battery.sensor.is_none() && !l.is_null());
            let charging = charging(state).filter(|_| battery.charger.is_none());
            battery.show(&mut self.accessory, level, charging);
        }
        self.desk(hass, calls, |thing, desk| thing.update(desk, state));
    }
}

impl Bridge {
    /// The bridge as it was left, from its files. `Err` says why it can't
    /// start.
    pub fn load(
        hass: &Hass,
        entry: &Map<String, Value>,
        config_dir: PathBuf,
        name_of: Names,
    ) -> Result<Self, String> {
        let entry_id = text(entry, "entry_id").unwrap_or_default().to_owned();
        let store = iid_store(&config_dir, &entry_id);
        let older = Store::new(&config_dir, format!("homekit.{entry_id}.iids"), 1, 1, false);
        let broken = |e: &dyn std::fmt::Display| format!("HomeKit can't start: {e}");
        let parts = Parts {
            aids: Aids::load(&aid_store(&config_dir, &entry_id)).map_err(|e| broken(&e))?,
            iids: Iids::load(&store, &older).map_err(|e| broken(&e))?,
            ..Parts::default()
        };
        let path = state_file(&config_dir, &entry_id);
        let host = match std::fs::read(&path) {
            Ok(bytes) => {
                let file = serde_json::from_slice(&bytes).ok();
                file.as_ref().and_then(Host::load)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Host::new(),
            Err(e) => return Err(broken(&e)),
        };
        let host = host.ok_or_else(|| broken(&format!("{} is damaged", path.display())))?;
        Ok(Self {
            hass: hass.clone(),
            wanted: Wanted::parse(entry),
            entry_id,
            config_dir,
            name_of,
            host: Mutex::new(host),
            parts: Mutex::new(parts),
            visitors: Mutex::default(),
            next: AtomicU64::new(0),
            sooner: Notify::new(),
            changed: Notify::new(),
            saving: Mutex::default(),
        })
    }

    /// Writes down whom it is paired with. It is written, whether or not
    /// that is waited for.
    pub fn save(self: &Arc<Self>) -> tokio::task::JoinHandle<()> {
        let this = self.clone();
        tokio::task::spawn_blocking(move || {
            // The last to write has the latest.
            let _one = this.saving.lock();
            let text = this.host.lock().to_json().to_string();
            let path = state_file(&this.config_dir, &this.entry_id);
            // It has the key: for the user alone, as Home Assistant's.
            if let Err(e) = write_atomic(&path, text.as_bytes(), true) {
                tracing::error!("Failed to persist accessory state: {e}");
            }
        })
    }

    /// Whom it is paired with changed.
    pub async fn paired(self: &Arc<Self>) {
        let _ = self.save().await;
        self.changed.notify_one();
    }

    /// Its class in Home Assistant.
    pub fn model(&self) -> &'static str {
        match &*self.parts.lock() {
            Parts {
                bridge: Some(_), ..
            } => "HomeBridge",
            parts => parts.all.first().map_or("HomeAccessory", |p| p.class),
        }
    }

    fn save_numbers(&self) {
        let mut parts = self.parts.lock();
        if std::mem::take(&mut parts.aids.changed) {
            let store = aid_store(&self.config_dir, &self.entry_id);
            if let Err(e) = parts.aids.save(&store) {
                tracing::error!("saving {}: {e}", store.path().display());
            }
        }
        if std::mem::take(&mut parts.iids.changed) {
            let store = iid_store(&self.config_dir, &self.entry_id);
            if let Err(e) = parts.iids.save(&store) {
                tracing::error!("saving {}: {e}", store.path().display());
            }
        }
    }

    /// `_async_create_accessories`, from every state there is. Whether there
    /// is something to serve. Blocking: it writes files.
    pub fn build(
        &self,
        states: &[Arc<State>],
        registries: &Registries,
        domain_of: &dyn Fn(&str) -> Option<String>,
    ) -> bool {
        let mut parts = self.parts.lock();
        let alone = self.wanted.alone;
        if !alone {
            let mut bridge = Accessory::new(1, about::clean(&self.wanted.name), 2);
            about::bridge(&mut bridge, &mut parts.iids);
            parts.bridge = Some(bridge);
        }
        // In an order that stays: a new one is a change to controllers.
        let mut states: Vec<_> = states.iter().collect();
        states.sort_by(|a, b| a.entity_id.as_str().cmp(b.entity_id.as_str()));
        for state in states {
            let id = state.entity_id.as_str();
            if !self.wanted.filter.matches(id) {
                continue;
            }
            let row = registries.entities.iter().find(|e| e.entity_id == id);
            let hidden = row.is_some_and(|r| r.entity_category.is_some() || r.hidden_by.is_some());
            if hidden && !self.wanted.filter.names(id) {
                continue;
            }
            if alone {
                let made = self.create(&mut parts, state, registries, domain_of);
                if !made {
                    tracing::error!(
                        "HomeKit {} cannot startup: entity not supported: {id}",
                        self.wanted.name
                    );
                }
                break;
            }
            self.create(&mut parts, state, registries, domain_of);
        }
        if alone && parts.all.is_empty() {
            tracing::error!(
                "HomeKit {} cannot startup: entity not available",
                self.wanted.name
            );
        }
        let any = !alone || !parts.all.is_empty();
        drop(parts);
        self.save_numbers();
        any
    }

    /// `add_bridge_accessory`.
    fn create(
        &self,
        parts: &mut Parts,
        state: &State,
        registries: &Registries,
        domain_of: &dyn Fn(&str) -> Option<String>,
    ) -> bool {
        let id = state.entity_id.as_str();
        let alone = self.wanted.alone;
        if !alone && parts.all.len() + 1 >= MOST {
            tracing::warn!(
                "Cannot add {id} as this would exceed the {MOST} device limit. \
                 Consider using the filter option"
            );
            return false;
        }
        let domain = state.entity_id.domain();
        // `state_needs_accessory_mode`, of what is served.
        if !alone && domain == "lock" {
            if self.wanted.without_alone {
                return false;
            }
            tracing::warn!(
                "The bridge {} has entity {id}. For best performance, and to prevent unexpected \
                 unavailability, create and pair a separate HomeKit instance in accessory mode \
                 for this entity",
                self.wanted.name
            );
        }
        let row = registries.entities.iter().find(|e| e.entity_id == id);
        // Before it is known whether there is anything like it.
        let aid = match alone {
            true => Some(1),
            false => parts.aids.of(id, row.map(|r| &**r)),
        };
        let Some(aid) = aid else {
            tracing::error!("Unable to generate unique aid allocation for {id}");
            return false;
        };
        let mut config = self.wanted.entities.get(id).cloned().unwrap_or_default();
        about::describe(&mut config, id, registries, domain_of, &|d| {
            (self.name_of)(d).map(str::to_owned)
        });
        if let Some(row) = row {
            link(&mut config, state, row, registries);
        }
        let Some(kind) = choose(state, &config) else {
            match super::kinds::not_yet(domain) {
                true => tracing::warn!(
                    "HomeKit {}: hars can't serve {id} yet, and leaves it out",
                    self.wanted.name
                ),
                false => tracing::debug!("{id} has no counterpart in HomeKit"),
            }
            return false;
        };
        let name = config.get("name").map(str_json);
        let name = name.map_or_else(|| about::name(state), String::from);
        let mut accessory = Accessory::new(aid, about::clean(&name), kind.category());
        let iids = &mut parts.iids;
        about::introduce(&mut accessory, iids, id, &config);
        let battery = self.battery(&mut accessory, iids, state, &config);
        let mut calls = Vec::new();
        let made = kind.make(
            &mut Desk {
                hass: &self.hass,
                entity: &state.entity_id,
                accessory: &mut accessory,
                calls: &mut calls,
                later: &mut Vec::new(),
            },
            iids,
            state,
            &config,
        );
        let Some(thing) = made else {
            tracing::warn!("Failed to create a HomeKit accessory for {id}");
            return false;
        };
        let mut part = Part {
            entity: state.entity_id.clone(),
            accessory,
            thing,
            class: kind.class(),
            battery,
            available: state.state != "unavailable",
            due: Vec::new(),
        };
        self.first_battery(&mut part, state);
        // Whoever follows one that is made anew hears of what it shows.
        self.publish(std::mem::take(&mut part.accessory.news), None);
        let mut watch = |entity: &EntityId, role| {
            let of = parts.by_entity.entry(entity.clone()).or_default();
            of.push((aid, role));
        };
        watch(&part.entity, Role::Main);
        if let Some(battery) = &part.battery {
            if let Some(sensor) = &battery.sensor {
                watch(sensor, Role::Battery);
            }
            if let Some(charger) = &battery.charger {
                watch(charger, Role::Charging);
            }
        }
        parts.all.push(part);
        true
    }

    /// The battery service, if the entity or what it is linked with has a
    /// battery.
    fn battery(
        &self,
        accessory: &mut Accessory,
        iids: &mut Iids,
        state: &State,
        config: &Config,
    ) -> Option<Battery> {
        let linked = |key: &str| {
            let id = EntityId::parse(text(config, key)?).ok()?;
            let there = self.hass.states().get(&id);
            if there.is_none() {
                tracing::warn!("{}: {key} has no state: {id}", state.entity_id);
            }
            there
        };
        let sensor = linked("linked_battery_sensor");
        let own = || {
            let level = state.attributes.get("battery_level")?;
            Some(!level.is_null() && level.as_f64() != Some(0.0) && *level != "")
        };
        let found = match &sensor {
            Some(sensor) => !sensor.state.is_empty(),
            None => own().unwrap_or(false),
        };
        if !found {
            return None;
        }
        let charger = linked("linked_battery_charging_sensor");
        let service = accessory.add(iids, "BatteryService", "", &[]);
        let charging = accessory.find(service, "ChargingState");
        // Not chargeable, until it says that it is or isn't being charged.
        accessory.init(charging, 2);
        let threshold = config.get("low_battery_threshold").and_then(Value::as_f64);
        Some(Battery {
            level: accessory.find(service, "BatteryLevel"),
            charging,
            low: accessory.find(service, "StatusLowBattery"),
            threshold: threshold.unwrap_or(20.0),
            sensor: sensor.map(|s| s.entity_id.clone()),
            charger: charger.map(|s| s.entity_id.clone()),
        })
    }

    /// What `HomeAccessory.run` shows first.
    fn first_battery(&self, part: &mut Part, state: &State) {
        let Some(battery) = &part.battery else {
            return;
        };
        let get = |id: &Option<EntityId>| id.as_ref().and_then(|id| self.hass.states().get(id));
        let (sensor, charger) = (get(&battery.sensor), get(&battery.charger));
        let level = match &sensor {
            Some(sensor) => Some(Value::from(sensor.state.as_str())),
            None => state.attributes.get("battery_level").cloned(),
        };
        let charging = match charger {
            Some(charger) => Some(charger.state == "on"),
            None => sensor
                .and_then(|s| charging(&s))
                .or_else(|| charging(state)),
        };
        battery.show(&mut part.accessory, level.as_ref(), charging);
    }

    /// An entity changed. The id of one whose accessory has to be made
    /// again.
    pub fn state_changed(&self, event: &Event) -> Option<EntityId> {
        let EventKind::StateChanged {
            entity_id,
            old_state,
            new_state,
        } = &event.kind
        else {
            return None;
        };
        let mut parts = self.parts.lock();
        let parts = &mut *parts;
        let of = parts.by_entity.get(entity_id)?;
        let mut calls = Vec::new();
        let mut again = false;
        for (aid, role) in of {
            let Some(part) = parts.all.iter_mut().find(|p| p.accessory.aid == *aid) else {
                continue;
            };
            let new = new_state.as_deref();
            match (role, new) {
                (Role::Main, new) => {
                    part.available = new.is_some_and(|s| s.state != "unavailable");
                    let Some(new) = new else { continue };
                    if let Some(old) = old_state.as_deref()
                        && old.state != "unavailable"
                        && new.state != "unavailable"
                    {
                        let more: &[&str] = match new.entity_id.domain() {
                            "light" => &LIGHT_SHAPE,
                            _ => &[],
                        };
                        let mut shape = SHAPE.iter().chain(more);
                        if shape.any(|key| old.attributes.get(*key) != new.attributes.get(*key)) {
                            again = true;
                            continue;
                        }
                    }
                    part.update(&self.hass, &mut calls, new);
                }
                (_, None) => {}
                (Role::Battery, Some(new)) => {
                    let Some(battery) = &part.battery else {
                        continue;
                    };
                    let charging = charging(new).filter(|_| battery.charger.is_none());
                    let level = Value::from(new.state.as_str());
                    battery.show(&mut part.accessory, Some(&level), charging);
                }
                (Role::Charging, Some(new)) => {
                    let Some(battery) = &part.battery else {
                        continue;
                    };
                    battery.show(&mut part.accessory, None, Some(new.state == "on"));
                }
            }
            self.publish(std::mem::take(&mut part.accessory.news), None);
        }
        again.then(|| entity_id.clone())
    }

    /// `async_reload_accessories`: makes the entity's accessory anew.
    /// Blocking: it writes files.
    pub fn renew(
        &self,
        entity: &EntityId,
        registries: &Registries,
        domain_of: &dyn Fn(&str) -> Option<String>,
    ) {
        let Some(state) = self.hass.states().get(entity) else {
            return;
        };
        let mut parts = self.parts.lock();
        let Some(place) = parts.all.iter().position(|p| p.entity == *entity) else {
            return;
        };
        let old = parts.all.remove(place);
        for of in parts.by_entity.values_mut() {
            of.retain(|(aid, _)| *aid != old.accessory.aid);
        }
        parts.by_entity.retain(|_, of| !of.is_empty());
        self.create(&mut parts, &state, registries, domain_of);
        drop(parts);
        self.save_numbers();
    }

    /// `_async_update_accessories_hash`: counts up when what it serves is
    /// something else than it was. Whether it is.
    pub fn count(&self) -> bool {
        let mut hash = ring::digest::Context::new(&ring::digest::SHA512);
        hash.update(self.database(false).to_string().as_bytes());
        let hash = crate::hap::setup::hex(hash.finish().as_ref());
        self.host.lock().serves(hash)
    }

    /// `get_accessories`.
    pub fn database(&self, with_values: bool) -> Value {
        let mut parts = self.parts.lock();
        if with_values {
            for part in &mut parts.all {
                self.refresh(part);
            }
        }
        let own = parts.bridge.iter();
        let all = own.chain(parts.all.iter().map(|p| &p.accessory));
        let all: Value = all.map(|a| a.to_json(with_values)).collect();
        json!({"accessories": all})
    }

    /// Works out the values that are only known when they are read.
    fn refresh(&self, part: &mut Part) {
        part.desk(&self.hass, &mut Vec::new(), |thing, desk| {
            thing.read(desk);
            desk.accessory.news.clear();
        });
    }

    /// What `ci` says it is, and its name.
    pub fn face(&self) -> (u8, String) {
        let parts = self.parts.lock();
        let accessory = parts.bridge.as_ref();
        let accessory = accessory.or_else(|| parts.all.first().map(|p| &p.accessory));
        accessory.map_or((1, String::new()), |a| (a.category, a.name.clone()))
    }

    // ---- controllers ----

    pub fn enter(&self, who: Uuid) -> (u64, Arc<Notify>) {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let wake = Arc::new(Notify::new());
        let visitor = Visitor {
            who,
            subscribed: HashSet::new(),
            news: Vec::new(),
            wake: wake.clone(),
            prepared: HashMap::new(),
        };
        self.visitors.lock().insert(id, visitor);
        (id, wake)
    }

    pub fn leave(&self, id: u64) {
        self.visitors.lock().remove(&id);
    }

    /// Whether the controller is still paired.
    pub fn welcome(&self, id: u64) -> bool {
        let who = self.visitors.lock().get(&id).map(|v| v.who);
        who.is_some_and(|who| self.host.lock().knows(&who))
    }

    /// Everyone is to look whether they are still welcome.
    pub fn stir(&self) {
        for visitor in self.visitors.lock().values() {
            visitor.wake.notify_one();
        }
    }

    /// Tells those who asked, but for `from`, who made the change.
    fn publish(&self, news: Vec<News>, from: Option<u64>) {
        if news.is_empty() {
            return;
        }
        let mut visitors = self.visitors.lock();
        for (id, visitor) in &mut *visitors {
            if Some(*id) == from {
                continue;
            }
            let mut any = false;
            for said in &news {
                if visitor.subscribed.contains(&said.id) {
                    match visitor.news.iter_mut().find(|n| n.id == said.id) {
                        Some(there) => *there = said.clone(),
                        None => visitor.news.push(said.clone()),
                    }
                    any = true;
                }
            }
            if any {
                visitor.wake.notify_one();
            }
        }
    }

    /// Whether there is news for the visitor, and some that can't wait.
    pub fn news_for(&self, id: u64) -> Option<bool> {
        let visitors = self.visitors.lock();
        let news = &visitors.get(&id)?.news;
        (!news.is_empty()).then(|| news.iter().any(|n| n.urgent))
    }

    pub fn take_news(&self, id: u64) -> Option<Value> {
        let mut visitors = self.visitors.lock();
        let visitor = visitors.get_mut(&id)?;
        let news = std::mem::take(&mut visitor.news);
        let still = news
            .into_iter()
            .filter(|n| visitor.subscribed.contains(&n.id));
        let all: Vec<Value> = still
            .map(|n| json!({"aid": n.id.0, "iid": n.id.1, "value": n.value}))
            .collect();
        (!all.is_empty()).then(|| json!({"characteristics": all}))
    }

    /// `prepare`: a write that is to come soon, or not at all.
    pub fn prepare(&self, id: u64, body: &Value) -> Value {
        let number = |key: &str| body.get(key).and_then(Value::as_u64);
        let Some((ttl, pid)) = number("ttl").zip(number("pid")) else {
            return json!({"status": status::INVALID});
        };
        let now = Instant::now();
        // A day is longer than anyone means.
        let end = now + std::time::Duration::from_millis(ttl.min(86_400_000));
        if let Some(visitor) = self.visitors.lock().get_mut(&id) {
            visitor.prepared.retain(|_, end| *end > now);
            visitor.prepared.insert(pid, end);
        }
        json!({"status": 0})
    }

    /// `get_characteristics`, and whether all could be read. `None` if the
    /// request makes no sense.
    pub fn read(&self, ids: &str) -> Option<(Value, bool)> {
        let mut parts = self.parts.lock();
        let parts = &mut *parts;
        let mut all = Vec::new();
        let mut fine = true;
        for id in ids.split(',') {
            let (aid, iid) = id.split_once('.')?;
            let (aid, iid): (u64, u64) = (aid.parse().ok()?, iid.parse().ok()?);
            let own = parts.bridge.as_ref().filter(|b| b.aid == aid);
            let (accessory, available) = match own {
                Some(bridge) => (bridge, true),
                None => match parts.all.iter_mut().find(|p| p.accessory.aid == aid) {
                    Some(part) => {
                        self.refresh(part);
                        (&part.accessory, part.available || aid == 1)
                    }
                    None => continue,
                },
            };
            let mut said = json!({"aid": aid, "iid": iid, "status": status::FAILED});
            match accessory.at(iid).filter(|_| available) {
                Some(at) => {
                    said["value"] = accessory.get(at).value().clone();
                    said["status"] = 0.into();
                }
                None => fine = false,
            }
            all.push(said);
        }
        if fine {
            for said in &mut all {
                if let Some(said) = said.as_object_mut() {
                    said.remove("status");
                }
            }
        }
        Some((json!({"characteristics": all}), fine))
    }

    /// `set_characteristics`. `Ok(None)` when all went well and there is
    /// nothing to say; `Err` if the request makes no sense.
    pub fn write(self: &Arc<Self>, from: u64, body: &Value) -> Result<Option<Value>, ()> {
        let asked = body.get("characteristics").and_then(Value::as_array);
        let asked = asked.ok_or(())?;
        let id = |of: &Value| {
            let number = |key: &str| of.get(key).and_then(Value::as_u64);
            number("aid").zip(number("iid")).ok_or(())
        };
        let mut expired = false;
        if let Some(visitor) = self.visitors.lock().get_mut(&from) {
            for one in asked {
                if let Some(on) = one.get("ev") {
                    match *on == true || *on == 1 {
                        true => visitor.subscribed.insert(id(one)?),
                        false => visitor.subscribed.remove(&id(one)?),
                    };
                }
            }
            if let Some(pid) = body.get("pid") {
                let end = pid.as_u64().and_then(|pid| visitor.prepared.remove(&pid));
                expired = end.is_none_or(|end| end < Instant::now());
            }
        }
        let mut calls = Vec::new();
        let mut results = Vec::new();
        let mut fine = true;
        let mut parts = self.parts.lock();
        let parts = &mut *parts;
        // What each part of an accessory was sent.
        let mut together: Vec<Together> = Vec::new();
        for one in asked {
            // Home Assistant doesn't hold a value back for coming too late.
            let value = match one.get("value") {
                Some(value) => value,
                None if expired => &Value::Null,
                None => continue,
            };
            let (aid, iid) = id(one)?;
            let mut result = |status: i64| {
                fine &= status == 0;
                results.push(json!({"aid": aid, "iid": iid, "status": status}));
            };
            if value.is_null() {
                result(status::INVALID);
                continue;
            }
            let part = parts.all.iter_mut().find(|p| p.accessory.aid == aid);
            let mut part = part;
            let accessory = match &mut part {
                Some(part) => Some(&mut part.accessory),
                None => parts.bridge.as_mut().filter(|b| b.aid == aid),
            };
            let Some((accessory, at)) = accessory.and_then(|a| {
                let at = a.at(iid)?;
                Some((a, at))
            }) else {
                result(status::GONE);
                continue;
            };
            if !accessory.get(at).allows('w') {
                result(status::READ_ONLY);
                continue;
            }
            let Some(changed) = accessory.write(at, value) else {
                result(status::FAILED);
                continue;
            };
            result(0);
            let Some(part) = part else { continue };
            let kept = part.accessory.get(at).value().clone();
            part.desk(&self.hass, &mut calls, |thing, desk| {
                thing.written(desk, at, &kept);
            });
            self.publish(std::mem::take(&mut part.accessory.news), None);
            if changed {
                part.accessory.tell(at);
                self.publish(std::mem::take(&mut part.accessory.news), Some(from));
            }
            let sent = (at, value.clone());
            match together.iter_mut().find(|t| (t.0, t.1) == (aid, at.0)) {
                Some((_, _, all)) => all.push(sent),
                None => together.push((aid, at.0, vec![sent])),
            }
        }
        for (aid, _, all) in together {
            if let Some(part) = parts.all.iter_mut().find(|p| p.accessory.aid == aid) {
                part.desk(&self.hass, &mut calls, |thing, desk| {
                    thing.all_written(desk, &all);
                });
            }
        }
        self.act(calls);
        self.sooner.notify_one();
        Ok((!fine).then(|| json!({"characteristics": results})))
    }

    // ---- actions and time ----

    /// `async_call_service`.
    fn act(&self, calls: Vec<Call>) {
        if calls.is_empty() {
            return;
        }
        let mut all = Vec::with_capacity(calls.len());
        for call in calls {
            let now = self.hass.clock().now();
            all.push((call, Context::at(now), now));
        }
        let hass = self.hass.clone();
        tokio::spawn(async move {
            let calls = all.into_iter().map(|(call, context, now)| {
                let hass = &hass;
                async move {
                    let (domain, service) = (call.domain, call.service.as_str());
                    let own = Value::from(call.entity.as_str());
                    let said = json!({
                        "entity_id": call.data.get("entity_id").unwrap_or(&own),
                        "display_name": call.name,
                        "service": service,
                        "value": call.value,
                    });
                    let changed = EventKind::Custom {
                        name: CHANGED.into(),
                        data: said,
                    };
                    hass.bus().fire(Event::new(changed, now, context.clone()));
                    let done =
                        hass.call_service(domain, service, call.data, None, false, Some(context));
                    if let Err(e) = done.await {
                        tracing::error!("HomeKit could not run {domain}.{service}: {e}");
                    }
                }
            });
            futures_util::future::join_all(calls).await;
        });
    }

    /// When the next accessory wants to go on.
    pub fn next_due(&self) -> Option<Instant> {
        let parts = self.parts.lock();
        parts.all.iter().flat_map(|p| p.due.iter().copied()).min()
    }

    pub fn run_due(&self) {
        let now = Instant::now();
        let mut parts = self.parts.lock();
        let parts = &mut *parts;
        let mut calls = Vec::new();
        for part in &mut parts.all {
            let before = part.due.len();
            part.due.retain(|due| *due > now);
            for _ in part.due.len()..before {
                part.desk(&self.hass, &mut calls, |thing, desk| thing.due(desk));
            }
            self.publish(std::mem::take(&mut part.accessory.news), None);
        }
        self.act(calls);
    }
}

pub(super) fn state_file(config: &std::path::Path, entry_id: &str) -> PathBuf {
    let name = format!("homekit.{entry_id}.state");
    config.join(".storage").join(name)
}

/// `_async_configure_linked_sensors`: the battery of the same device.
fn link(config: &mut Config, state: &State, row: &ha_registry::Entity, registries: &Registries) {
    let class = |e: &ha_registry::Entity| {
        let own = e.device_class.clone().filter(|c| !c.is_empty());
        own.or_else(|| e.original_device_class.clone())
    };
    let Some(device) = &row.device_id else { return };
    if matches!(class(row).as_deref(), Some("battery_charging" | "battery")) {
        return;
    }
    let mut look = |attribute: &str, domain: &str, of: &str, key: &str| {
        if state.attributes.contains_key(attribute) || config.contains_key(key) {
            return;
        }
        let mut all = registries.entities.iter().rev();
        let found = all.find(|e| {
            e.device_id.as_ref() == Some(device)
                && e.disabled_by.is_none()
                && e.entity_id.split('.').next() == Some(domain)
                && class(e).as_deref() == Some(of)
        });
        if let Some(found) = found {
            config.insert(key.into(), found.entity_id.clone().into());
        }
    };
    look(
        "battery_charging",
        "binary_sensor",
        "battery_charging",
        "linked_battery_charging_sensor",
    );
    look(
        "battery_level",
        "sensor",
        "battery",
        "linked_battery_sensor",
    );
}
