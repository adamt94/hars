//! The entities of a device that only advertises: what `BTHome` and the
//! like share (`bluetooth/passive_update_processor.py`). A sensor or binary
//! sensor for every kind of reading the device has ever sent, made when the
//! first comes and kept over restarts with its last value; and an event
//! entity for every button and the like.

use super::address_text;
use crate::climate::Temp;
use crate::components::Components;
use crate::event::LastEvent;
use crate::naming::Names;
use crate::sensor::units::{self, Units};
use ha_core::storage::{DelayedSave, Store};
use ha_core::{Attributes, EntityId, Hass};
use ha_registry::{DeviceInfo, Entity, EntityPatch, Registries, Registry};
use parking_lot::Mutex;
use serde_json::{Map, Value, json};
use smol_str::SmolStr;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock, Weak};
use std::time::Duration;

/// One reading of an advertisement.
#[derive(Debug, PartialEq)]
pub struct Reading {
    pub key: SmolStr,
    pub binary: bool,
    /// The library's device class and unit, by which the table has it.
    pub class: &'static str,
    pub unit: &'static str,
    pub value: Value,
}

/// A button pressed, or the like.
#[derive(Debug, PartialEq)]
pub struct Event {
    /// `button`, or `button_2` of several.
    pub key: SmolStr,
    pub kind: &'static str,
    pub properties: Option<Map<String, Value>>,
}

/// An event entity's description, by the first part of its key.
pub struct EventClass {
    pub class: &'static str,
    pub name: &'static str,
    pub device_class: Option<&'static str>,
    pub types: &'static [&'static str],
}

/// What an integration's entities are made of.
pub struct Platform {
    pub domain: &'static str,
    /// Its `descriptions.txt` (`scripts/vectors/bluetooth.py` describes it).
    pub descriptions: &'static str,
    pub events: &'static [EventClass],
}

/// A line of `descriptions.txt`.
#[derive(Clone, Copy, PartialEq)]
struct Description(&'static str);

impl Description {
    fn cell(self, n: usize) -> Option<&'static str> {
        self.0.split('|').nth(n).filter(|c| !c.is_empty())
    }
    fn binary(self) -> bool {
        self.0.starts_with("binary_sensor|")
    }
    fn domain(self) -> &'static str {
        if self.binary() {
            "binary_sensor"
        } else {
            "sensor"
        }
    }
    fn key(self) -> &'static str {
        self.cell(3).unwrap_or_default()
    }
    fn class(self) -> Option<&'static str> {
        self.cell(4)
    }
    fn unit(self) -> Option<&'static str> {
        self.cell(5)
    }
    fn state_class(self) -> Option<&'static str> {
        self.cell(6)
    }
    fn category(self) -> Option<&'static str> {
        self.cell(7)
    }
    fn disabled(self) -> bool {
        self.cell(8).is_some()
    }
    fn translation_key(self) -> Option<&'static str> {
        self.cell(9)
    }
    fn name(self) -> Option<&'static str> {
        self.cell(10)
    }
    fn units(self) -> Units<'static> {
        Units {
            class: self.class().and_then(units::class),
            native: self.unit(),
            suggested: None,
        }
    }
    /// `serialize_entity_description`.
    fn stored(self) -> Value {
        let mut out = Map::new();
        let mut put = |key: &str, value: Option<&str>| {
            if let Some(value) = value {
                out.insert(key.into(), value.into());
            }
        };
        put("key", Some(self.key()));
        put("device_class", self.class());
        put("entity_category", self.category());
        put("translation_key", self.translation_key());
        put("native_unit_of_measurement", self.unit());
        put("state_class", self.state_class());
        if self.disabled() {
            out.insert("entity_registry_enabled_default".into(), false.into());
        }
        Value::Object(out)
    }
}

/// An entity as the registry has it.
#[derive(Clone, PartialEq)]
struct Ident {
    id: EntityId,
    friendly: String,
    class: Option<SmolStr>,
    icon: Option<SmolStr>,
}

struct Item {
    key: SmolStr,
    description: Description,
    value: Value,
    /// It was made, or refused as it is disabled (then `ident` is `None`).
    made: bool,
    ident: Option<Ident>,
    /// The unit its state is in.
    unit: Option<String>,
}

struct EventItem {
    key: SmolStr,
    class: &'static EventClass,
    ident: Ident,
    last: LastEvent,
}

/// A device's name, model and manufacturer.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DeviceNames {
    pub name: Option<String>,
    pub model: Option<String>,
    pub manufacturer: Option<String>,
}

/// An entry's entities.
pub struct Entities {
    hass: Hass,
    platform: &'static Platform,
    address: SmolStr,
    entry_id: String,
    disable_new: bool,
    device: DeviceNames,
    items: Vec<Item>,
    events: Vec<EventItem>,
    /// Entities to make, of events that came before they were.
    waiting: Vec<Event>,
    /// Something of it was heard lately.
    pub available: bool,
    /// It is available whether heard or not.
    pub sleepy: bool,
    /// The entry runs: nothing is written once it doesn't.
    pub alive: bool,
}

const IDENTIFIERS: &str = super::DOMAIN;

/// The row of an entity.
fn row<'a>(
    registries: &'a Registries,
    platform: &str,
    domain: &str,
    unique_id: &str,
) -> Option<&'a Entity> {
    let row = registries.entities.iter().find(|e| {
        e.platform == platform
            && e.entity_id.split('.').next() == Some(domain)
            && e.unique_id.as_ref().and_then(Value::as_str) == Some(unique_id)
    });
    row.map(|row| &**row)
}

/// What an entity's row is made with.
struct Making<'a> {
    domain: &'static str,
    key: &'a str,
    name: Option<String>,
    device_class: Option<&'static str>,
    category: Option<&'static str>,
    translation_key: Option<&'static str>,
    capabilities: Map<String, Value>,
    disabled: bool,
}

impl Entities {
    pub fn new(
        hass: &Hass,
        platform: &'static Platform,
        address: u64,
        entry_id: &str,
        disable_new: bool,
    ) -> Self {
        Self {
            hass: hass.clone(),
            platform,
            address: address_text(address),
            entry_id: entry_id.to_owned(),
            disable_new,
            device: DeviceNames::default(),
            items: Vec::new(),
            events: Vec::new(),
            waiting: Vec::new(),
            available: false,
            sleepy: false,
            alive: true,
        }
    }

    /// `async_set_restore_data`: what the device last sent, by platform.
    pub fn restore(&mut self, stored: &Value) {
        for domain in ["sensor", "binary_sensor"] {
            let stored = &stored[domain];
            let device = &stored["devices"][""];
            let text = |key: &str| device[key].as_str().map(str::to_owned);
            if device.is_object() {
                self.device = DeviceNames {
                    name: text("name"),
                    model: text("model"),
                    manufacturer: text("manufacturer"),
                };
            }
            let Some(all) = stored["entity_descriptions"].as_object() else {
                continue;
            };
            for (full, description) in all {
                // Of the device itself, not of a part of it.
                let Some(key) = full.strip_suffix("___") else {
                    continue;
                };
                let known = self.platform.descriptions.lines().map(Description);
                let mut known = known.filter(|d| d.domain() == domain);
                let Some(description) = known.find(|d| description["key"] == d.key()) else {
                    continue;
                };
                self.items.push(Item {
                    key: key.into(),
                    description,
                    value: stored["entity_data"][full].clone(),
                    made: false,
                    ident: None,
                    unit: None,
                });
            }
        }
    }

    /// `async_get_restore_data` of the entry's processors.
    pub fn stored(&self) -> Value {
        let of = |domain: &str| {
            let mut device = Map::new();
            for (key, value) in [
                ("name", &self.device.name),
                ("manufacturer", &self.device.manufacturer),
                ("model", &self.device.model),
            ] {
                if let Some(value) = value {
                    device.insert(key.into(), json!(value));
                }
            }
            let (mut descriptions, mut data) = (Map::new(), Map::new());
            for item in &self.items {
                if item.description.domain() == domain {
                    let key = format!("{}___", item.key);
                    descriptions.insert(key.clone(), item.description.stored());
                    data.insert(key, item.value.clone());
                }
            }
            let mut devices = Map::new();
            if !device.is_empty() {
                devices.insert(String::new(), Value::Object(device));
            }
            json!({"devices": devices, "entity_descriptions": descriptions,
                   "entity_names": {}, "entity_data": data})
        };
        json!({"sensor": of("sensor"), "binary_sensor": of("binary_sensor")})
    }

    /// Whether anything waits for [`Entities::make`].
    pub fn waits(&self) -> bool {
        self.alive && (!self.waiting.is_empty() || self.items.iter().any(|i| !i.made))
    }

    /// Whether the stored device metadata already matches the given values.
    pub fn has_device_names(
        &self,
        name: Option<&str>,
        model: Option<&str>,
        manufacturer: Option<&str>,
    ) -> bool {
        self.device.name.as_deref() == name
            && self.device.model.as_deref() == model
            && self.device.manufacturer.as_deref() == manufacturer
    }

    /// `async_handle_update`: the device was heard. Whether that changed
    /// what is stored.
    pub fn heard(&mut self, device: Option<DeviceNames>, readings: Vec<Reading>) -> bool {
        let mut all = !std::mem::replace(&mut self.available, true);
        let mut changed = false;
        if let Some(device) = device
            && device != self.device
        {
            self.device = device;
            (all, changed) = (true, true);
        }
        let mut write = Vec::new();
        for r in readings {
            let same = |i: &Item| i.key == r.key && i.description.binary() == r.binary;
            if let Some(n) = self.items.iter().position(same) {
                let item = &mut self.items[n];
                if item.value != r.value {
                    item.value = r.value;
                    write.push(n);
                }
                continue;
            }
            let mut known = self.platform.descriptions.lines().map(Description);
            let given = |d: &Description| {
                d.binary() == r.binary
                    && d.cell(1) == Some(r.class)
                    && d.cell(2).unwrap_or_default() == r.unit
            };
            if let Some(description) = known.find(given) {
                changed = true;
                self.items.push(Item {
                    key: r.key,
                    description,
                    value: r.value,
                    made: false,
                    ident: None,
                    unit: None,
                });
            }
        }
        changed |= !write.is_empty();
        if all {
            self.write_all();
        } else {
            for n in write {
                self.write(&self.items[n]);
            }
        }
        changed
    }

    /// `_trigger_event` of an event entity. One that is to be made has it
    /// as its first.
    pub fn event(&mut self, event: Event) {
        let Some(n) = self.events.iter().position(|e| e.key == event.key) else {
            self.waiting.push(event);
            return;
        };
        let e = &mut self.events[n];
        let properties = event.properties;
        if e.last
            .trigger(&self.hass, e.class.types, event.kind, properties)
        {
            self.write_event(&self.events[n]);
        }
    }

    /// The device is gone, or can be told no more of.
    pub fn gone(&mut self) {
        if std::mem::replace(&mut self.available, false) {
            self.write_all();
        }
    }

    fn write_all(&self) {
        for item in &self.items {
            self.write(item);
        }
    }

    fn write(&self, item: &Item) {
        let Some(ident) = item.ident.as_ref().filter(|_| self.alive) else {
            return;
        };
        let d = item.description;
        let mut a = Attributes::new();
        if let Some(class) = d.state_class() {
            a.insert("state_class".into(), class.into());
        }
        if let Some(unit) = &item.unit {
            a.insert("unit_of_measurement".into(), json!(unit));
        }
        let state = if self.available || self.sleepy {
            match &item.value {
                Value::Bool(on) => if *on { "on" } else { "off" }.to_owned(),
                Value::String(s) => s.clone(),
                Value::Number(n) => {
                    let n = match (n.as_i64(), n.as_f64()) {
                        (Some(i), _) => Temp::Int(i),
                        (None, f) => Temp::Float(f.unwrap_or_default()),
                    };
                    d.units().state(n, item.unit.as_deref())
                }
                _ => "unknown".into(),
            }
        } else {
            "unavailable".into()
        };
        self.set(ident, state, a);
    }

    /// An event entity is always available.
    fn write_event(&self, event: &EventItem) {
        if self.alive {
            let mut a = Attributes::new();
            a.insert("event_types".into(), json!(event.class.types));
            event.last.attributes(&mut a);
            self.set(&event.ident, event.last.state(), a);
        }
    }

    fn set(&self, ident: &Ident, state: String, mut a: Attributes) {
        if let Some(class) = &ident.class {
            a.insert("device_class".into(), json!(class));
        }
        if let Some(icon) = &ident.icon {
            a.insert("icon".into(), json!(icon));
        }
        a.insert("friendly_name".into(), json!(ident.friendly));
        self.hass.set_state(ident.id.clone(), state, a);
    }

    fn unique_id(&self, key: &str) -> String {
        format!("{}-{key}", self.address)
    }

    /// `process_service_info`'s row of a device that sent an event, with
    /// what only that writes: the version. Its id.
    pub fn device_row(&self, registry: &Registry, sw_version: Option<&str>) -> Option<String> {
        let identifier = json!([IDENTIFIERS, self.address]);
        if registry.read_only().is_some() {
            let registries = registry.snapshot();
            let mut devices = registries.devices.iter();
            let row = devices.find(|d| d.identifiers.contains(&identifier));
            return row.map(|d| d.id.clone());
        }
        let row = registry.get_or_create_device(DeviceInfo {
            config_entry_id: self.entry_id.clone(),
            identifiers: vec![identifier.clone()],
            connections: vec![identifier],
            manufacturer: self.device.manufacturer.clone(),
            model: self.device.model.clone(),
            name: Some(self.name().to_owned()),
            sw_version: sw_version.map(str::to_owned),
            ..Default::default()
        });
        Some(row.id.clone())
    }

    fn name(&self) -> &str {
        self.device.name.as_deref().unwrap_or(&self.address)
    }

    /// Make the entities of the readings and events that have none. The
    /// caller holds `switchbot_cloud::SETUP`.
    pub fn make(&mut self, components: &Components) {
        if !self.waits() {
            return;
        }
        for n in 0..self.items.len() {
            if self.items[n].made {
                continue;
            }
            let item = &self.items[n];
            let d = item.description;
            let mut capabilities = Map::new();
            if let Some(class) = d.state_class() {
                capabilities.insert("state_class".into(), class.into());
            }
            let made = self.entity(
                components,
                Making {
                    domain: d.domain(),
                    key: &item.key,
                    name: d.name().map(str::to_owned),
                    device_class: d.class(),
                    category: d.category(),
                    translation_key: d.translation_key(),
                    capabilities,
                    disabled: d.disabled(),
                },
                (!d.binary()).then(|| d.units()),
            );
            let item = &mut self.items[n];
            item.made = true;
            if let Some((ident, unit)) = made {
                (item.ident, item.unit) = (Some(ident), unit);
                self.write(&self.items[n]);
            }
        }
        for event in std::mem::take(&mut self.waiting) {
            if !self.events.iter().any(|e| e.key == event.key) {
                self.make_event(components, event.key.clone());
            }
            // One that is disabled stays unmade.
            if self.events.iter().any(|e| e.key == event.key) {
                self.event(event);
            }
        }
    }

    /// `BTHomeEventEntity`.
    fn make_event(&mut self, components: &Components, key: SmolStr) {
        let (base, number) = match key.split_once('_') {
            Some((base, number)) => (base, Some(number)),
            None => (key.as_str(), None),
        };
        let Some(class) = self.platform.events.iter().find(|c| c.class == base) else {
            return;
        };
        let making = Making {
            domain: "event",
            key: &key,
            name: Some(match number {
                Some(number) => format!("{} {number}", class.name),
                None => class.name.to_owned(),
            }),
            device_class: class.device_class,
            category: None,
            translation_key: Some(class.class),
            capabilities: Map::from_iter([("event_types".to_owned(), json!(class.types))]),
            disabled: false,
        };
        if let Some((ident, _)) = self.entity(components, making, None) {
            let last = LastEvent::register(&self.hass, &ident.id);
            self.events.push(EventItem {
                key,
                class,
                ident,
                last,
            });
        }
    }

    /// The event entities there were (`bthome/event.py`'s set-up).
    pub fn known_events(&mut self, components: &Components) {
        let registries = components.registries();
        let own = |e: &&Arc<Entity>| {
            e.config_entry_id.as_deref() == Some(self.entry_id.as_str())
                && e.entity_id.starts_with("event.")
        };
        let ids = registries.entities.iter().filter(own);
        let keys: Vec<SmolStr> = ids
            .filter_map(|e| e.unique_id.as_ref()?.as_str()?.split_once('-'))
            .map(|(_, key)| key.into())
            .collect();
        for key in keys {
            self.make_event(components, key);
        }
        for event in &self.events {
            self.write_event(event);
        }
    }

    /// An entity's row, made or brought up to date, and what it says.
    /// `None` for one that is disabled.
    fn entity(
        &self,
        components: &Components,
        making: Making<'_>,
        sensor: Option<Units<'_>>,
    ) -> Option<(Ident, Option<String>)> {
        let unique_id = self.unique_id(making.key);
        let live = components.registry();
        if let Some(registry) = live.filter(|r| r.read_only().is_none()) {
            self.register(registry, &making, &unique_id, sensor);
        }
        let registries = components.registries();
        let row = row(&registries, self.platform.domain, making.domain, &unique_id);
        // A registry that can't be written has no row to say that an
        // entity starts disabled.
        if row.is_none() && (self.disable_new || making.disabled) {
            return None;
        }
        let ident = self.ident(&registries, &making, &unique_id, row)?;
        let unit = sensor.and_then(|units| units.shown(&self.hass, row));
        Some((ident, unit))
    }

    fn ident(
        &self,
        registries: &Registries,
        making: &Making<'_>,
        unique_id: &str,
        row: Option<&Entity>,
    ) -> Option<Ident> {
        let mut names = Names::new(&self.hass, registries, self.platform.domain);
        names.devices = IDENTIFIERS;
        let (id, friendly) = names.entity(
            making.domain,
            unique_id,
            &self.address,
            self.name(),
            making.name.as_deref(),
        )?;
        let users = |v: Option<&String>| v.map(SmolStr::new);
        Some(Ident {
            id,
            friendly,
            class: users(row.and_then(|r| r.device_class.as_ref()))
                .or(making.device_class.map(SmolStr::new_static)),
            icon: users(row.and_then(|r| r.icon.as_ref())),
        })
    }

    fn register(
        &self,
        registry: &Registry,
        making: &Making<'_>,
        unique_id: &str,
        sensor: Option<Units<'_>>,
    ) {
        let event = making.domain == "event";
        let domain = if event {
            self.platform.domain
        } else {
            IDENTIFIERS
        };
        let text = |s: Option<&str>| Some(s.map(str::to_owned));
        let device = registry.get_or_create_device(DeviceInfo {
            config_entry_id: self.entry_id.clone(),
            identifiers: vec![json!([domain, self.address])],
            connections: vec![json!([IDENTIFIERS, self.address])],
            manufacturer: self.device.manufacturer.clone().filter(|_| !event),
            model: self.device.model.clone().filter(|_| !event),
            name: (!event).then(|| self.name().to_owned()),
            ..Default::default()
        });
        let set_options = |row: &Entity, options: Value| {
            let options = EntityPatch {
                options: Some(options),
                ..Default::default()
            };
            registry.update_entity(&row.entity_id, options);
        };
        let platform = self.platform.domain;
        let old = registry.entity_by_unique_id(making.domain, platform, unique_id);
        let settled = sensor.map(|s| s.when_registered(&self.hass, old.as_deref()));
        let (unit, mut options) = settled.map_or((None, None), |s| (s.unit, s.options));
        if let Some(old) = &old
            && let Some(changed) = options.take()
        {
            set_options(old, changed);
        }
        let capabilities = &making.capabilities;
        let patch = EntityPatch {
            capabilities: Some(
                (!capabilities.is_empty()).then(|| Value::Object(capabilities.clone())),
            ),
            config_entry_id: text(Some(&self.entry_id)),
            device_id: text(Some(&device.id)),
            entity_category: text(making.category),
            has_entity_name: Some(true),
            object_id_base: Some(making.name.clone()),
            options,
            original_device_class: text(making.device_class),
            original_icon: Some(None),
            original_name: Some(making.name.clone()),
            supported_features: Some(0),
            translation_key: text(making.translation_key),
            unit_of_measurement: Some(unit),
            pref_disable_new: self.disable_new,
            ..Default::default()
        };
        let disabled = making.disabled.then(|| "integration".to_owned());
        let row =
            registry.get_or_create_entity(making.domain, platform, unique_id, disabled, patch);
        if row.disabled_by.is_some() {
            return;
        }
        // Nothing of a device the user disabled runs.
        if device.disabled_by.is_some() {
            let disabled = EntityPatch {
                disabled_by: Some(Some("device".into())),
                ..Default::default()
            };
            registry.update_entity(&row.entity_id, disabled);
            return;
        }
        // HA only writes the suggested precision of a sensor that runs.
        if let Some(units) = sensor
            && let shown = units.shown(&self.hass, Some(&row))
            && let Some(precision) = units.precision(None, shown.as_deref())
            && let Some(options) = crate::sensor::with_precision(&row, precision)
        {
            set_options(&row, options);
        }
    }

    /// `_async_registry_updated`: the entities take the ids and names the
    /// registry has now. The caller holds `switchbot_cloud::SETUP`.
    pub fn renamed(&mut self, components: &Components) {
        if !self.alive {
            return;
        }
        let registries = components.registries();
        let (hass, platform) = (self.hass.clone(), self.platform.domain);
        // One whose row is gone or disabled runs on as it was.
        let fresh = |this: &Self, making: Making<'_>, old: &Ident| {
            let unique_id = this.unique_id(making.key);
            let row = row(&registries, platform, making.domain, &unique_id)?;
            let new = this.ident(&registries, &making, &unique_id, Some(row))?;
            (new != *old).then_some(new)
        };
        let making = |domain, key, name, device_class| Making {
            domain,
            key,
            name,
            device_class,
            category: None,
            translation_key: None,
            capabilities: Map::new(),
            disabled: false,
        };
        let (mut items, mut events) = (Vec::new(), Vec::new());
        for (n, item) in self.items.iter().enumerate() {
            let d = item.description;
            if let Some(old) = &item.ident {
                let name = d.name().map(str::to_owned);
                let making = making(d.domain(), item.key.as_str(), name, d.class());
                items.extend(fresh(self, making, old).map(|new| (n, new)));
            }
        }
        for (n, e) in self.events.iter().enumerate() {
            let name = match e.key.split_once('_') {
                Some((_, number)) => format!("{} {number}", e.class.name),
                None => e.class.name.to_owned(),
            };
            let making = making("event", &e.key, Some(name), e.class.device_class);
            events.extend(fresh(self, making, &e.ident).map(|new| (n, new)));
        }
        // All old ids go before the new come: two entities can swap theirs.
        for (n, new) in &items {
            if let Some(old) = self.items[*n].ident.as_ref().filter(|old| old.id != new.id) {
                hass.remove_state(&old.id);
            }
        }
        for (n, new) in &events {
            let old = &self.events[*n].ident;
            if old.id != new.id {
                hass.restore().unregister(&hass, old.id.as_str());
                hass.remove_state(&old.id);
            }
        }
        for (n, new) in items {
            self.items[n].ident = Some(new);
            self.write(&self.items[n]);
        }
        for (n, new) in events {
            let mut e = self.events.swap_remove(n);
            if e.ident.id != new.id {
                e.last = e.last.moved(&hass, &new.id);
            }
            e.ident = new;
            self.write_event(&e);
            self.events.push(e);
            let end = self.events.len() - 1;
            self.events.swap(n, end);
        }
    }
}

/// Who has something to keep over a restart.
pub trait Keeps: Send + Sync {
    fn stored(&self) -> Value;
}

/// Where an entry's data is.
#[derive(Clone)]
enum Kept {
    Running(Weak<dyn Keeps>),
    /// `hars` is stopping, and the entry has.
    Last(Value),
}

/// `STORAGE_KEY` and `STORAGE_SAVE_INTERVAL`.
pub const KEY: &str = "bluetooth.passive_update_processor";
const SAVE_EVERY: Duration = Duration::from_secs(15 * 60);

/// Validate `.storage/bluetooth.passive_update_processor` during `hars import`.
pub fn check_store(config_dir: &std::path::Path) -> Result<(), ha_core::storage::StoreError> {
    Store::new(config_dir, KEY, 1, 1, false)
        .load::<Map<String, Value>>()
        .map(|_| ())
}

/// What the devices last sent, over restarts: `.storage/`'s
/// `bluetooth.passive_update_processor`, by entry id.
#[derive(Default)]
pub struct Restore {
    all: Mutex<Map<String, Value>>,
    entries: Arc<Mutex<Vec<(String, Kept)>>>,
    save: OnceLock<Arc<DelayedSave>>,
    loading: tokio::sync::Mutex<bool>,
}

impl Restore {
    /// An entry's data from the last run, or since it was last stopped.
    /// `dir` is the configuration directory, if there is one.
    pub async fn take(&self, hass: &Hass, dir: Option<PathBuf>, entry_id: &str) -> Option<Value> {
        let mut loaded = self.loading.lock().await;
        if !std::mem::replace(&mut *loaded, true)
            && let Some(dir) = dir
        {
            let store = Store::new(&dir, KEY, 1, 1, false);
            let read = tokio::task::spawn_blocking(move || (store.load(), store)).await;
            match read {
                Ok((Ok(all), store)) => {
                    *self.all.lock() = all.unwrap_or_default();
                    self.keep(hass, store);
                }
                Ok((Err(e), _)) => tracing::error!("{e}; it is left as it is"),
                Err(e) => tracing::error!("reading {KEY}: {e}"),
            }
        }
        self.all.lock().remove(entry_id)
    }

    fn keep(&self, hass: &Hass, store: Store) {
        let entries = self.entries.clone();
        let save = DelayedSave::spawn(KEY, move || {
            let entries = entries.lock().clone();
            let data = entries.into_iter().filter_map(|(id, e)| match e {
                Kept::Running(e) => Some((id, e.upgrade()?.stored())),
                Kept::Last(data) => Some((id, data)),
            });
            store.save(&data.collect::<Map<String, Value>>())
        });
        let last = save.clone();
        // HA writes at every stop.
        hass.on_final_write(KEY, move || async move {
            last.schedule(Duration::ZERO);
            last.flush().await;
        });
        let _ = self.save.set(save);
    }

    /// Store what `entry` has from now on.
    pub fn add(&self, entry_id: &str, entry: Weak<dyn Keeps>) {
        let entry = Kept::Running(entry);
        self.entries.lock().push((entry_id.to_owned(), entry));
    }

    /// The entry has stopped: it finds its data when it starts again.
    pub fn stopped(&self, hass: &Hass, entry_id: &str, data: Value) {
        let mut entries = self.entries.lock();
        entries.retain(|(id, _)| id != entry_id);
        if crate::esphome::is_stopping(hass) {
            entries.push((entry_id.to_owned(), Kept::Last(data)));
            return;
        }
        drop(entries);
        self.all.lock().insert(entry_id.to_owned(), data);
        self.changed();
    }

    /// Something an entry stores changed. HA writes every 15 minutes.
    pub fn changed(&self) {
        if let Some(save) = self.save.get()
            && !save.pending()
        {
            save.schedule(SAVE_EVERY);
        }
    }
}
