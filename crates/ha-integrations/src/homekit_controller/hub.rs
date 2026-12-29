//! A pairing's entities: their registry rows, their states, and the
//! services' calls on them (`HKDevice` and `HomeKitEntity`).

use super::kinds::{Press, Read, kind::*};
use super::plan::{Light, Part, Plan, What};
use super::{ACCESSORY_ID, DOMAIN};
use crate::climate::Temp;
use crate::components::Components;
use crate::context::Recent;
use crate::event::LastEvent;
use crate::hap::client::{Client, News};
use crate::hap::model::{Accessory, Characteristic, Id, Uuid};
use crate::light::{self, BoxFuture, ColorMode, LightState, Params, TurnOff};
use crate::num;
use crate::sensor::system_unit;
use crate::sensor::units::{self, Units};
use ha_core::{Clock, Context, EntityId, Hass, ServiceError};
use ha_registry::{DeviceInfo, EntityPatch, Registries, Registry};
use parking_lot::Mutex;
use serde_json::{Map, Value, json};
use std::sync::Arc;

/// `MAX_POLL_FAILURES_TO_DECLARE_UNAVAILABLE`.
const MOST_FAILURES: u8 = 3;

/// A pairing's place among the devices: `<pairing>:aid:<accessory>`.
fn device_id(pairing: &str, aid: u64) -> String {
    format!("{pairing}:aid:{aid}")
}

// ---- what an entity shows ----

fn value(parts: &[Part], kind: Uuid) -> &Value {
    let own = parts.iter().rev().find(|p| p.own && p.it.kind == kind);
    own.map_or(&Value::Null, |p| &p.it.value)
}

/// Python's truth of an `is_on`; none is unknown.
fn on(v: &Value) -> Option<bool> {
    match v {
        Value::Null => None,
        Value::Bool(on) => Some(*on),
        v => Some(v.as_f64() != Some(0.0)),
    }
}

fn is(v: &Value, number: i64) -> bool {
    v.as_f64() == Some(number as f64) || (number == 1 && *v == json!(true))
}

impl Plan {
    pub(super) fn value(&self, kind: Uuid) -> &Value {
        value(&self.parts, kind)
    }

    /// Its service's characteristic of a kind.
    pub(super) fn characteristic(&self, kind: Uuid) -> Option<&Characteristic> {
        let mut parts = self.parts.iter().rev();
        parts.find(|p| p.own && p.it.kind == kind).map(|p| &p.it)
    }

    /// The characteristic of an entity that is of a single one.
    pub(super) fn one(&self) -> Option<&Characteristic> {
        let part = self.parts.iter().find(|p| Some(p.it.iid) == self.iid);
        part.map(|p| &p.it)
    }

    fn single(&self) -> &Value {
        self.one().map_or(&Value::Null, |c| &c.value)
    }

    fn is_on(&self) -> Option<bool> {
        match &self.what {
            What::Switch(kind) => on(self.value(*kind)),
            What::Valve => on(self.value(ACTIVE)),
            What::CharacteristicSwitch(_) => Some(is(self.single(), 1)),
            What::Light(_) => on(self.value(ON)),
            What::Binary("motion", kind) => Some(*self.value(*kind) == json!(true)),
            What::Binary(_, kind) => Some(is(self.value(*kind), 1)),
            _ => None,
        }
    }

    fn units(&self) -> Units<'static> {
        match &self.what {
            What::Sensor { kind, .. } => Units {
                class: kind.class.and_then(units::class),
                native: kind.unit,
                suggested: None,
            },
            _ => Units {
                class: None,
                native: None,
                suggested: None,
            },
        }
    }

    /// `native_value`, as the sensor component writes it in `unit`.
    fn reading(&self, unit: Option<&str>) -> Option<String> {
        let What::Sensor { kind, service } = &self.what else {
            return None;
        };
        let v = match service {
            true => self.value(kind.kind),
            false => self.single(),
        };
        let number = v.as_i64();
        Some(match kind.read {
            Read::Number => {
                let v = match number {
                    Some(int) => Temp::Int(int),
                    None => Temp::Float(v.as_f64()?),
                };
                self.units().state(v, unit)
            }
            Read::Listed(all) => (*all.get(usize::try_from(number?).ok()?)?).to_owned(),
            Read::Flags(all) => {
                let set = |(bit, _): &&(i64, &str)| *bit == 0 || number.unwrap_or(0) & bit != 0;
                all.iter().find(set)?.1.to_owned()
            }
        })
    }

    /// `HomeKitBatterySensor.icon`.
    fn icon(&self, available: bool) -> Option<String> {
        let What::Sensor { kind, .. } = &self.what else {
            return None;
        };
        if kind.kind != BATTERY_LEVEL {
            return None;
        }
        let level = self.value(BATTERY_LEVEL).as_f64().filter(|_| available);
        let Some(level) = level else {
            return Some("mdi:battery-unknown".into());
        };
        let charging = is(self.value(CHARGING_STATE), 1);
        let tens = |by: f64| num::round_int(level / by - 0.01) * by as i64;
        Some(if charging && level > 10.0 {
            format!("mdi:battery-charging-{}", tens(20.0))
        } else if charging {
            "mdi:battery-outline".into()
        } else if is(self.value(STATUS_LO_BATT), 1) {
            "mdi:battery-alert".into()
        } else if level < 95.0 {
            format!("mdi:battery-{}", tens(10.0).max(10))
        } else {
            "mdi:battery".into()
        })
    }

    fn light(&self, of: &Light) -> LightState {
        let number = |kind| self.value(kind).as_f64();
        let kelvin = number(COLOR_TEMPERATURE).and_then(|m| light::color::mired_to_kelvin(m).ok());
        let brightness = number(BRIGHTNESS).map(|b| b * 255.0 / 100.0);
        LightState {
            on: self.is_on() == Some(true),
            color_mode: Some(of.mode),
            brightness: brightness.map(|b| b as i64),
            brightness_part: brightness.map_or(0.0, f64::fract),
            color_temp_kelvin: kelvin,
            min_color_temp_kelvin: of.min_kelvin,
            max_color_temp_kelvin: of.max_kelvin,
            hs_color: number(HUE).zip(number(SATURATION)),
            ..Default::default()
        }
    }

    fn light_attributes(&self, of: &Light, available: bool) -> Map<String, Value> {
        let mut a = light::attributes(&of.capabilities, &self.light(of), available);
        // A brightness is as it comes of the percentage, and a colour as
        // the accessory has it.
        if let Some(shown) = a.get_mut("brightness").filter(|v| !v.is_null())
            && let Some(percent) = self.value(BRIGHTNESS).as_f64()
        {
            *shown = json!(percent * 255.0 / 100.0);
        }
        if of.mode == ColorMode::Hs
            && let Some(shown) = a.get_mut("hs_color").filter(|v| !v.is_null())
        {
            let round = |kind| match self.value(kind) {
                v if v.is_i64() => v.clone(),
                v => v.as_f64().map_or(Value::Null, |v| num::round(v, 3).into()),
            };
            *shown = json!([round(HUE), round(SATURATION)]);
        }
        a
    }

    fn capability_attributes(&self, system: &str, available: bool) -> Map<String, Value> {
        let mut a = match &self.what {
            What::Light(of) => return self.light_attributes(of, available),
            what => what.capabilities(),
        };
        self.capabilities(system, &mut a);
        a
    }

    /// `extra_state_attributes`.
    fn extra(&self, a: &mut Map<String, Value>) {
        let mut add = |key: &str, v: &Value, of: fn(&Value) -> Value| {
            if !v.is_null() {
                a.insert(key.to_owned(), of(v));
            }
        };
        match self.what {
            What::Switch(ON) => add("outlet_in_use", self.value(OUTLET_IN_USE), Value::clone),
            What::Valve => {
                add("in_use", self.value(IN_USE), |v| is(v, 1).into());
                add("is_configured", self.value(IS_CONFIGURED), |v| {
                    is(v, 1).into()
                });
                add(
                    "remaining_duration",
                    self.value(REMAINING_DURATION),
                    Value::clone,
                );
            }
            _ => {}
        }
    }
}

// ---- the registry ----

/// The devices' and entities' rows, as Home Assistant's set-up makes them
/// on every start (`async_process_entity_map` and the platforms). Rows that
/// exist are changed only where its values differ, so an imported install's
/// come out as they went in. Nothing is made when the registry can't be
/// written.
pub(super) fn register(
    hass: &Hass,
    registry: &Registry,
    entry_id: &str,
    pairing: &str,
    all: &[Accessory],
    plans: &[Plan],
    disable_new: bool,
) {
    if registry.read_only().is_some() {
        return;
    }
    reap(hass, registry, entry_id, all);
    // Accessory 1, which the others are behind, comes first.
    let mut order: Vec<&Accessory> = all.iter().collect();
    order.sort_by_key(|a| a.aid);
    let mut devices = std::collections::HashMap::new();
    for accessory in order {
        let device = registry.get_or_create_device(DeviceInfo {
            config_entry_id: entry_id.to_owned(),
            identifiers: vec![json!([ACCESSORY_ID, device_id(pairing, accessory.aid)])],
            manufacturer: Some(accessory.info(MANUFACTURER)),
            model: Some(accessory.info(MODEL)),
            name: Some(accessory.info(NAME)),
            sw_version: Some(accessory.info(FIRMWARE_REVISION)),
            hw_version: Some(accessory.info(HARDWARE_REVISION)),
            serial_number: Some(accessory.info(SERIAL_NUMBER)),
            via_device: (accessory.aid != 1).then(|| json!([ACCESSORY_ID, device_id(pairing, 1)])),
            ..Default::default()
        });
        devices.insert(accessory.aid, device);
    }
    for plan in plans {
        let device = &devices[&plan.aid];
        let platform = plan.what.platform();
        let old = registry.entity_by_unique_id(platform, DOMAIN, &plan.unique_id);
        let set = |id: &str, patch: EntityPatch| _ = registry.update_entity(id, patch);
        let text = |s: Option<&str>| Some(s.map(str::to_owned));
        let mut patch = EntityPatch {
            config_entry_id: text(Some(entry_id)),
            device_id: text(Some(&device.id)),
            entity_category: text(plan.what.category()),
            has_entity_name: Some(false),
            object_id_base: text(Some(&plan.name)),
            original_device_class: text(plan.what.device_class()),
            original_icon: Some(plan.icon(true)),
            original_name: text(Some(&plan.name)),
            supported_features: Some(plan.features().unwrap_or(0).into()),
            translation_key: text(plan.what.translation_key()),
            unit_of_measurement: Some(None),
            pref_disable_new: disable_new,
            ..Default::default()
        };
        let capabilities = plan.capability_attributes(system_unit(hass), false);
        patch.capabilities =
            Some((!capabilities.is_empty()).then_some(Value::Object(capabilities)));
        let sensor = matches!(plan.what, What::Sensor { .. });
        if sensor {
            // The sensor component settles the unit, which may first keep
            // the old one in the row's options.
            let settled = plan.units().when_registered(hass, old.as_deref());
            match (&old, settled.options) {
                (Some(row), Some(options)) => {
                    let options = EntityPatch {
                        options: Some(options),
                        ..Default::default()
                    };
                    set(&row.entity_id, options);
                }
                (_, first) => patch.options = first,
            }
            patch.unit_of_measurement = Some(settled.unit);
        }
        let row = registry.get_or_create_entity(platform, DOMAIN, &plan.unique_id, None, patch);
        if row.disabled_by.is_some() {
            continue;
        }
        if device.disabled_by.is_some() {
            let disabled = EntityPatch {
                disabled_by: text(Some("device")),
                ..Default::default()
            };
            set(&row.entity_id, disabled);
        } else if sensor
            && let unit = plan.units().shown(hass, Some(&row))
            && let Some(precision) = plan.units().precision(None, unit.as_deref())
            && let Some(options) = crate::sensor::with_precision(&row, precision)
        {
            let options = EntityPatch {
                options: Some(options),
                ..Default::default()
            };
            set(&row.entity_id, options);
        }
    }
}

/// `async_reap_stale_entity_registry_entries`: rows of what the accessory
/// no longer has go.
fn reap(hass: &Hass, registry: &Registry, entry_id: &str, all: &[Accessory]) {
    let exists = |aid: u64, sid: Option<u64>, cid: Option<u64>| {
        let mut accessories = all.iter().filter(|a| a.aid == aid);
        let Some(sid) = sid else {
            return accessories.next().is_some();
        };
        let mut services = accessories
            .flat_map(|a| &a.services)
            .filter(|s| s.iid == sid);
        let Some(cid) = cid else {
            return services.next().is_some();
        };
        // The button that puts a Bluetooth accessory on a Thread network
        // is not for one that is reached over IP.
        let known = |iid, kind| iid == cid && kind != THREAD_CONTROL_POINT;
        services.any(|s| s.characteristics.iter().any(|c| known(c.iid, c.kind)))
    };
    let snapshot = registry.snapshot();
    let stale = snapshot.entities.iter().filter(|e| {
        let ours = e.config_entry_id.as_deref() == Some(entry_id);
        let id = e.unique_id.as_ref().and_then(Value::as_str);
        let Some(id) = id.filter(|_| ours) else {
            return false;
        };
        // One that is not of the scheme stays.
        let parts: Option<Vec<u64>> = id.split('_').skip(1).map(|n| n.parse().ok()).collect();
        match parts.as_deref() {
            Some(&[aid]) => !exists(aid, None, None),
            Some(&[aid, sid]) => !exists(aid, Some(sid), None),
            Some(&[aid, sid, cid]) => !exists(aid, Some(sid), Some(cid)),
            _ => false,
        }
    });
    for row in stale {
        registry.remove_entity(&row.entity_id);
        // What stood in for it until the entry was set up.
        if let Ok(id) = EntityId::parse(&row.entity_id) {
            hass.remove_state(&id);
        }
    }
}

/// An entity's id, and what the registry says of it.
#[derive(Debug, Clone, PartialEq)]
struct Ident {
    entity_id: EntityId,
    friendly: String,
    class: Option<String>,
    icon: Option<String>,
    /// The unit a sensor is shown in.
    unit: Option<String>,
}

/// `None` for a disabled entity.
fn ident(
    hass: &Hass,
    names: &crate::naming::Names<'_>,
    registries: &Registries,
    pairing: &str,
    plan: &Plan,
) -> Option<Ident> {
    let platform = plan.what.platform();
    let row = registries.entities.iter().find(|e| {
        e.platform == DOMAIN
            && e.unique_id.as_ref().and_then(Value::as_str) == Some(&plan.unique_id)
            && e.entity_id.split('.').next() == Some(platform)
    });
    let identifier = json!([ACCESSORY_ID, device_id(pairing, plan.aid)]);
    let device = registries
        .devices
        .iter()
        .find(|d| d.identifiers.contains(&identifier));
    if row.is_none() && device.is_some_and(|d| d.disabled_by.is_some()) {
        return None;
    }
    // `_async_get_full_entity_name`: the device's name as it is now, then
    // the entity's without it.
    let device = device.and_then(|d| d.display_name()).unwrap_or_default();
    let own = ha_registry::strip_prefix(&plan.name, device);
    let own = own.unwrap_or_else(|| plan.name.clone());
    let full = [device, &own].map(str::to_owned).into_iter();
    let full: Vec<String> = full.filter(|n| !n.is_empty()).collect();
    let (entity_id, friendly) =
        names.entity(platform, &plan.unique_id, "", &full.join(" "), None)?;
    Some(Ident {
        entity_id,
        friendly,
        class: row
            .and_then(|r| r.device_class.clone())
            .or_else(|| plan.what.device_class().map(str::to_owned)),
        icon: row.and_then(|r| r.icon.clone()),
        unit: plan.units().shown(hass, row.map(|r| &**r)),
    })
}

// ---- the entities ----

/// An entity that runs.
pub(super) struct Item {
    pub(super) plan: Plan,
    ident: Ident,
    /// A button's last press.
    pressed: Option<String>,
    /// An event's last time.
    event: Option<LastEvent>,
    /// Whether a cover opened when it last moved.
    pub(super) opened: bool,
    /// The capabilities its row has, for one whose own may change.
    listed: Option<Map<String, Value>>,
    recent: Recent,
    /// Whether the accessory has it no longer. Its place is another's once
    /// no command to it is under way.
    gone: bool,
    /// Whether it is yet to be shown: its values are being asked for.
    fresh: bool,
    /// Held by whoever knows it by its place.
    held: Arc<()>,
}

struct Now {
    /// False once the entry is stopped: nothing of it writes a state after.
    alive: bool,
    available: bool,
    failures: u8,
    items: Vec<Item>,
    /// Where each characteristic is, in order: the item, and which of its
    /// parts.
    places: Vec<(Id, u32, u32)>,
    /// The accessories it has, with entities or not.
    accessories: Vec<u64>,
    /// The platforms it brought up: they stay up.
    platforms: Vec<&'static str>,
    /// What was said since the accessory listed what it has, one time after
    /// the other, until its entities are changed to match.
    waiting: Option<Vec<Changes>>,
    /// How many polls there were.
    polls: u64,
}

type Changes = Vec<(Id, Map<String, Value>)>;

pub(super) struct Hub {
    hass: Hass,
    components: Arc<Components>,
    pairing: String,
    client: Arc<Client>,
    now: Mutex<Now>,
    /// Held during a poll, and while the accessory's parts are read.
    pub polling: tokio::sync::Mutex<()>,
    /// Held by commands, and against them while it is read what has which
    /// number.
    pub topology: tokio::sync::RwLock<()>,
    /// Which characteristics there are to follow has changed.
    pub changed: tokio::sync::Notify,
    /// The connection is there again.
    pub connected: tokio::sync::Notify,
    /// Something was told to do what it may not tell of.
    pub ask: tokio::sync::Notify,
}

impl Hub {
    /// Of an accessory whose parts aren't known yet.
    pub fn new(components: &Arc<Components>, client: Arc<Client>, pairing: &str) -> Arc<Self> {
        Arc::new(Self {
            hass: components.hass().clone(),
            components: components.clone(),
            pairing: pairing.to_owned(),
            client,
            now: Mutex::new(Now {
                alive: true,
                available: false,
                failures: 0,
                items: Vec::new(),
                places: Vec::new(),
                accessories: Vec::new(),
                platforms: Vec::new(),
                waiting: None,
                polls: 0,
            }),
            topology: tokio::sync::RwLock::new(()),
            polling: tokio::sync::Mutex::new(()),
            changed: tokio::sync::Notify::new(),
            connected: tokio::sync::Notify::new(),
            ask: tokio::sync::Notify::new(),
        })
    }

    /// What the accessory has no longer goes, before its rows do: what is
    /// to be restored of it is kept with its state.
    pub fn retire(&self, plans: &[Plan]) {
        let mut now = self.now.lock();
        for item in now.items.iter_mut().filter(|i| !i.gone) {
            if !plans.iter().any(|plan| item.is(plan)) {
                self.dismiss(item);
                item.gone = true;
            }
        }
    }

    /// The entities of accessories whose rows are registered: the new ones
    /// are written and open to the services ([`Self::reveal`] does that with
    /// those that come later), and one that was there goes on as it was.
    pub fn adopt(
        self: &Arc<Self>,
        accessories: Vec<u64>,
        platforms: Vec<&'static str>,
        plans: Vec<Plan>,
        disable_new: bool,
    ) {
        let hass = &self.hass;
        let registries = self.components.registries();
        let names = crate::naming::Names::new(hass, &registries, DOMAIN);
        let mut now = self.now.lock();
        let first = now.platforms.is_empty();
        if first {
            now.available = self.client.connected();
        }
        (now.accessories, now.platforms) = (accessories, platforms);
        for mut plan in plans {
            plan.parts.shrink_to_fit();
            let there = now.items.iter().position(|i| !i.gone && i.is(&plan));
            let of_row = |e: &Arc<ha_registry::Entity>| {
                let id = e.unique_id.as_ref().and_then(Value::as_str);
                e.platform == DOMAIN && id == Some(&plan.unique_id)
            };
            let has_row = registries.entities.iter().any(of_row);
            let ident = ident(hass, &names, &registries, &self.pairing, &plan).filter(|ident| {
                let mut rows = registries.entities.iter();
                !disable_new || rows.any(|e| e.entity_id == ident.entity_id.as_str())
            });
            let Some(ident) = ident else {
                if let Some(i) = there {
                    self.dismiss(&now.items[i]);
                    now.items[i].gone = true;
                }
                continue;
            };
            if let Some(i) = there {
                let item = &mut now.items[i];
                // The list may hold older values than were heard since.
                for part in &mut plan.parts {
                    let same = |p: &&Part| (p.it.iid, p.it.kind) == (part.it.iid, part.it.kind);
                    if let Some(was) = item.plan.parts.iter().find(same) {
                        part.it.keep(&was.it);
                    }
                }
                item.plan = plan;
                // What it lists may be new.
                item.listed = None;
                // Without a row its id is its own: it has it.
                if has_row {
                    self.rename(&mut now, i, ident);
                }
                self.write(&mut now, i);
                continue;
            }
            let item = Item {
                event: matches!(plan.what, What::Event { .. })
                    .then(|| LastEvent::register(hass, &ident.entity_id)),
                opened: true,
                listed: None,
                pressed: match plan.what {
                    What::Button(_) => crate::button::restore(hass, &ident.entity_id),
                    _ => None,
                },
                plan,
                ident,
                recent: Recent::default(),
                gone: false,
                fresh: !first && has_row,
                held: Arc::new(()),
            };
            let i = now.items.iter().position(Item::is_free);
            let i = i.unwrap_or(now.items.len());
            if i < now.items.len() {
                now.items[i] = item;
            } else {
                now.items.push(item);
            }
            if !now.items[i].fresh {
                self.serve(i, &now.items[i]);
                self.write(&mut now, i);
            }
        }
        while now.items.last().is_some_and(Item::is_free) {
            now.items.pop();
        }
        for item in now.items.iter_mut().filter(|i| i.is_free()) {
            item.plan.parts = Vec::new();
            (item.event, item.listed) = (None, None);
        }
        now.items.shrink_to_fit();
        let mut places: Vec<(Id, u32, u32)> = Vec::new();
        for (i, item) in now.items.iter().enumerate().filter(|(_, item)| !item.gone) {
            for (part, p) in item.plan.parts.iter().enumerate() {
                if p.followed() {
                    let id = (item.plan.aid, p.it.iid);
                    places.push((id, i as u32, part as u32));
                }
            }
        }
        places.sort_unstable();
        places.shrink_to_fit();
        now.places = places;
        self.catch_up(&mut now);
    }

    /// Those that came with a change are written and open to the services.
    pub fn reveal(self: &Arc<Self>) {
        let mut now = self.now.lock();
        for i in 0..now.items.len() {
            if std::mem::take(&mut now.items[i].fresh) && !now.items[i].gone {
                self.close(&now.items[i]);
                self.serve(i, &now.items[i]);
                self.write(&mut now, i);
            }
        }
    }

    /// The accessory's list was of no use: things are as they were.
    pub fn release(&self) {
        let mut now = self.now.lock();
        self.catch_up(&mut now);
    }

    /// Each is a change of its own, as it would have been.
    fn catch_up(&self, now: &mut Now) {
        for changes in now.waiting.take().unwrap_or_default() {
            self.change(now, changes);
        }
    }

    pub fn polls(&self) -> u64 {
        self.now.lock().polls
    }

    pub fn count_poll(&self) {
        self.now.lock().polls += 1;
    }

    pub fn platforms(&self) -> Vec<&'static str> {
        self.now.lock().platforms.clone()
    }

    pub fn accessories(&self) -> usize {
        self.now.lock().accessories.len()
    }

    pub fn entities(&self) -> usize {
        let now = self.now.lock();
        now.items.iter().filter(|i| !i.gone).count()
    }

    /// What it holds a place for.
    #[cfg(test)]
    pub fn held(&self) -> usize {
        self.now.lock().items.len()
    }

    /// The characteristics to ask for, or to be told of.
    pub fn ids(&self, wanted: impl Fn(&Part) -> bool) -> Vec<Id> {
        let now = self.now.lock();
        let part = |i: &u32, part: &u32| &now.items[*i as usize].plan.parts[*part as usize];
        let wanted = now.places.iter().filter(|(_, i, p)| wanted(part(i, p)));
        let mut ids: Vec<Id> = wanted.map(|(id, ..)| *id).collect();
        ids.dedup();
        ids
    }

    /// The entry is stopped (Home Assistant's unload): its entities go with
    /// their states and their place as service targets.
    pub fn stop(&self) {
        let mut now = self.now.lock();
        now.alive = false;
        for item in now.items.iter().filter(|i| !i.gone) {
            self.dismiss(item);
        }
    }

    /// Open an entity to its component's services.
    fn serve(self: &Arc<Self>, i: usize, item: &Item) {
        let entity = || {
            Arc::new(Entity {
                hub: self.clone(),
                i,
                id: item.ident.entity_id.clone(),
                _held: item.held.clone(),
            })
        };
        let c = &self.components;
        match item.plan.what.platform() {
            "button" => c.buttons().add(entity()),
            "climate" => c.climates().add(entity()),
            "cover" => c.covers().add(entity()),
            "fan" => c.fans().add(entity()),
            "humidifier" => c.humidifiers().add(entity()),
            "light" => c.lights().add(entity()),
            "lock" => c.locks().add(entity()),
            "media_player" => c.media_players().add(entity()),
            "number" => c.numbers().add(entity()),
            "select" => c.selects().add(entity()),
            "switch" => c.switches().add(entity()),
            _ => {}
        }
    }

    fn dismiss(&self, item: &Item) {
        self.close(item);
        self.forget(item);
    }

    /// No longer a target of the services.
    fn close(&self, item: &Item) {
        let (c, id) = (&self.components, &item.ident.entity_id);
        match item.plan.what.platform() {
            "button" => c.buttons().remove(id),
            "climate" => c.climates().remove(id),
            "cover" => c.covers().remove(id),
            "fan" => c.fans().remove(id),
            "humidifier" => c.humidifiers().remove(id),
            "light" => c.lights().remove(id),
            "lock" => c.locks().remove(id),
            "media_player" => c.media_players().remove(id),
            "number" => c.numbers().remove(id),
            "select" => c.selects().remove(id),
            "switch" => c.switches().remove(id),
            _ => {}
        }
    }

    /// Its state goes.
    fn forget(&self, item: &Item) {
        let id = &item.ident.entity_id;
        if matches!(item.plan.what, What::Button(_) | What::Event { .. }) {
            self.hass.restore().unregister(&self.hass, id.as_str());
        }
        self.hass.remove_state(id);
    }

    /// Write an entity's state as it is now.
    fn write(&self, now: &mut Now, i: usize) {
        if !now.alive || now.items[i].gone || now.items[i].fresh {
            return;
        }
        let available = now.available;
        let item = &mut now.items[i];
        let available = item.available(available);
        if let Some(opens) = item.plan.opens().filter(|_| available) {
            item.opened = opens;
        }
        let (plan, ident) = (&item.plan, &item.ident);
        let system = system_unit(&self.hass);
        let mut a = plan.capability_attributes(system, available);
        // Those of the others don't change.
        let changes = matches!(plan.what, What::Climate { .. } | What::Television);
        let listed = (changes && item.listed.as_ref() != Some(&a)).then(|| a.clone());
        if available {
            plan.extra(&mut a);
        }
        let state = match &plan.what {
            _ if !available => Some("unavailable".to_owned()),
            What::Button(_) => item.pressed.clone(),
            What::Sensor { .. } => plan.reading(ident.unit.as_deref()),
            What::Event { .. } => item.event.as_ref().map(|event| {
                event.attributes(&mut a);
                event.state()
            }),
            What::Switch(_)
            | What::Valve
            | What::CharacteristicSwitch(_)
            | What::Light(_)
            | What::Binary(..) => plan
                .is_on()
                .map(|on| if on { "on" } else { "off" }.to_owned()),
            _ => match plan.state(system, &mut a) {
                Some(state) => state,
                None => return,
            },
        };
        if let Some(unit) = &ident.unit {
            a.insert("unit_of_measurement".into(), json!(unit));
        }
        if let Some(class) = &ident.class {
            a.insert("device_class".into(), json!(class));
        }
        if let Some(icon) = ident.icon.clone().or_else(|| plan.icon(available)) {
            a.insert("icon".into(), json!(icon));
        }
        a.insert("friendly_name".into(), json!(ident.friendly));
        if let Some(features) = plan.features() {
            a.insert("supported_features".into(), json!(features));
        }
        if let Some(listed) = listed {
            if let Some(registry) = self.components.registry()
                && registry.read_only().is_none()
            {
                let of = (!listed.is_empty()).then(|| Value::Object(listed.clone()));
                let patch = EntityPatch {
                    capabilities: Some(of),
                    ..Default::default()
                };
                registry.update_entity(ident.entity_id.as_str(), patch);
            }
            item.listed = Some(listed);
        }
        let state = state.unwrap_or_else(|| "unknown".into());
        let context = item.recent.get(self.hass.clock());
        let id = ident.entity_id.clone();
        self.hass.set_state_with_context(id, state, a, context);
    }

    /// `async_set_available_state`.
    fn set_available(&self, now: &mut Now, available: bool) -> bool {
        let changed = now.available != available
            && (available || self.hass.core_state() != ha_core::CoreState::Stopping);
        if changed {
            now.available = available;
        }
        changed
    }

    /// `process_new_events`: what the accessory says, asked or not. It is
    /// there, then.
    pub fn news(&self, news: News) {
        let changes = match news {
            News::Listed => {
                let mut now = self.now.lock();
                if !now.platforms.is_empty() {
                    now.waiting.get_or_insert_default();
                }
                return;
            }
            News::Connected => {
                self.connected.notify_one();
                Vec::new()
            }
            News::Changes(changes) => changes,
        };
        let mut now = self.now.lock();
        let mut write = Vec::new();
        if self.set_available(&mut now, true) {
            write.extend(0..now.items.len());
        }
        for i in write {
            self.write(&mut now, i);
        }
        match &mut now.waiting {
            Some(waiting) => waiting.push(changes),
            None => self.change(&mut now, changes),
        }
    }

    /// What characteristics changed to.
    fn change(&self, now: &mut Now, changes: Changes) {
        let mut write = Vec::new();
        let Now { items, places, .. } = now;
        for (id, said) in &changes {
            let from = places.partition_point(|(of, ..)| of < id);
            let places = places[from..].iter().take_while(|(of, ..)| of == id);
            for (_, i, part) in places {
                let item = &mut items[*i as usize];
                let part = &mut item.plan.parts[*part as usize];
                let changed = part.it.change(said) && !part.aside;
                // The same press again is another one.
                let pressed = part.own
                    && said.contains_key("value")
                    && item.event.as_mut().is_some_and(|event| {
                        let presses = ["single_press", "double_press", "long_press"];
                        let press = part.it.value.as_u64().and_then(|v| presses.get(v as usize));
                        let What::Event { types, .. } = &item.plan.what else {
                            return false;
                        };
                        press.is_some_and(|press| event.trigger(&self.hass, types, press, None))
                    });
                if changed || pressed {
                    write.push(*i as usize);
                }
            }
        }
        write.sort_unstable();
        write.dedup();
        for i in write {
            self.write(now, i);
        }
    }

    /// A poll came to nothing. After a few, so has the accessory.
    pub fn failed(&self) {
        let mut now = self.now.lock();
        now.failures = now.failures.saturating_add(1);
        if now.failures >= MOST_FAILURES && self.set_available(&mut now, false) {
            for i in 0..now.items.len() {
                self.write(&mut now, i);
            }
        }
    }

    /// There is nothing to ask it: it is there if its connection is.
    pub fn look(&self) {
        let mut now = self.now.lock();
        if self.set_available(&mut now, self.client.connected()) {
            for i in 0..now.items.len() {
                self.write(&mut now, i);
            }
        }
    }

    /// It answered a poll, and what it said was news.
    pub fn answered(&self) {
        self.now.lock().failures = 0;
        self.news(News::Changes(Vec::new()));
    }

    /// `Entity._async_registry_updated`: ids, names and icons as the
    /// registry has them now. A row that is gone or disabled changes
    /// nothing until the entry is set up again.
    fn follow(self: &Arc<Self>) {
        let registries = self.components.registries();
        let names = crate::naming::Names::new(&self.hass, &registries, DOMAIN);
        let mut now = self.now.lock();
        if !now.alive {
            return;
        }
        for i in 0..now.items.len() {
            let item = &now.items[i];
            if item.gone {
                continue;
            }
            let id = Some(item.plan.unique_id.as_str());
            let of_row = |e: &Arc<ha_registry::Entity>| {
                e.platform == DOMAIN && e.unique_id.as_ref().and_then(Value::as_str) == id
            };
            if !registries.entities.iter().any(of_row) {
                continue;
            }
            let fresh = ident(&self.hass, &names, &registries, &self.pairing, &item.plan);
            let Some(fresh) = fresh.filter(|fresh| *fresh != item.ident) else {
                continue;
            };
            self.rename(&mut now, i, fresh);
            self.write(&mut now, i);
        }
    }

    /// An entity goes on as the registry has it now.
    fn rename(self: &Arc<Self>, now: &mut Now, i: usize, fresh: Ident) {
        let item = &mut now.items[i];
        let moved = fresh.entity_id != item.ident.entity_id;
        if moved {
            self.dismiss(item);
        }
        item.ident = fresh;
        if moved {
            // What it listed since its row moved reached no row.
            item.listed = None;
            if matches!(item.plan.what, What::Button(_))
                && let Some(last) = crate::button::restored(&self.hass, &item.ident.entity_id)
            {
                item.pressed = last;
            }
            if let Some(last) = item.event.take() {
                item.event = Some(last.moved(&self.hass, &item.ident.entity_id));
            }
            self.serve(i, &now.items[i]);
        }
    }
}

impl Item {
    fn is_free(&self) -> bool {
        self.gone && Arc::strong_count(&self.held) == 1
    }

    fn is(&self, plan: &Plan) -> bool {
        self.plan.unique_id == plan.unique_id && self.plan.what.platform() == plan.what.platform()
    }

    /// `HomeKitEntity.available`.
    fn available(&self, connected: bool) -> bool {
        let reached = |p: &Part| !p.own || p.aside || !p.followed() || p.it.available();
        connected && !self.gone && self.plan.parts.iter().all(reached)
    }
}

/// What `Components` holds for an entry: not the hub, which goes with its
/// entry's task.
pub(super) struct Follow(pub std::sync::Weak<Hub>);

impl crate::components::Follower for Follow {
    fn registry_changed(&self, _: &Components) {
        if let Some(hub) = self.0.upgrade() {
            hub.follow();
        }
    }

    /// `async_remove_config_entry_device`: not one that is still there.
    fn lets_go(&self, device: &ha_registry::Device) -> Option<bool> {
        let hub = self.0.upgrade()?;
        let its = |aid: &u64| json!([ACCESSORY_ID, device_id(&hub.pairing, *aid)]);
        let is = |aid: &u64| device.identifiers.contains(&its(aid));
        Some(!hub.now.lock().accessories.iter().any(is))
    }
}

/// An entity, as its component knows it: by the id it had when it was
/// handed over (one whose id changes is handed over again).
pub(super) struct Entity {
    hub: Arc<Hub>,
    i: usize,
    pub(super) id: EntityId,
    _held: Arc<()>,
}

impl Entity {
    pub(super) fn hass(&self) -> &Hass {
        &self.hub.hass
    }

    /// `async_request_update`.
    pub(super) fn ask_soon(&self) {
        self.hub.ask.notify_one();
    }

    pub(super) fn with<T>(&self, of: impl FnOnce(&Item) -> T) -> T {
        of(&self.hub.now.lock().items[self.i])
    }

    pub(super) fn is_available(&self) -> bool {
        let now = self.hub.now.lock();
        now.items[self.i].available(now.available)
    }

    pub(super) fn remember(&self, clock: &Clock, context: &Context) {
        self.hub.now.lock().items[self.i].recent = Recent::new(clock, context.clone());
    }

    /// `async_put_characteristics`. What the accessory takes is shown at
    /// once.
    pub(super) async fn put(&self, values: Vec<(Uuid, Value)>) -> Result<(), ServiceError> {
        let _there = self.hub.topology.read().await;
        let values: Result<Vec<(Id, Value, bool)>, ServiceError> = self.with(|item| {
            if item.gone {
                let why = "The accessory doesn't have it any more";
                return Err(ServiceError::Unknown(why.into()));
            }
            let one = |(kind, value): &(Uuid, Value)| {
                let mut parts = item.plan.parts.iter().rev();
                let part = parts.find(|p| p.own && p.it.kind == *kind);
                let part = part.ok_or_else(|| {
                    ServiceError::Unknown(format!("It has no characteristic {kind:?}"))
                })?;
                let value = part.it.convert(value.clone());
                Ok(((item.plan.aid, part.it.iid), value, part.it.readable))
            };
            values.iter().map(one).collect()
        });
        let values = values?;
        let sent = self.hub.client.write(values).await;
        sent.map_err(|e| ServiceError::Unknown(e.to_string()))
    }
}

impl crate::switch::Switch for Entity {
    fn entity_id(&self) -> &EntityId {
        &self.id
    }

    fn available(&self) -> bool {
        self.is_available()
    }

    fn set_context(&self, clock: &Clock, context: &Context) {
        self.remember(clock, context);
    }

    fn is_on(&self) -> bool {
        self.with(|item| item.plan.is_on()) == Some(true)
    }

    fn turn(&self, on: bool) -> BoxFuture<'_> {
        let kind = self.with(|item| match &item.plan.what {
            What::Switch(kind) => *kind,
            What::CharacteristicSwitch(of) => of.kind,
            _ => ACTIVE,
        });
        Box::pin(self.put(vec![(kind, i64::from(on).into())]))
    }
}

impl crate::button::Button for Entity {
    fn entity_id(&self) -> &EntityId {
        &self.id
    }

    fn available(&self) -> bool {
        self.is_available()
    }

    fn press(&self, at: String, context: &Context) -> BoxFuture<'_> {
        let mut now = self.hub.now.lock();
        now.items[self.i].pressed = Some(at);
        now.items[self.i].recent = Recent::new(self.hub.hass.clock(), context.clone());
        self.hub.write(&mut now, self.i);
        let puts = match now.items[self.i].plan.what {
            What::Button(of) => match of.press {
                Press::True => vec![(of.kind, 1.into())],
                Press::Text(text) => vec![(of.kind, text.into())],
                Press::FalseThenTrue => vec![(of.kind, 0.into()), (of.kind, 1.into())],
            },
            _ => Vec::new(),
        };
        drop(now);
        Box::pin(async move {
            for put in puts {
                self.put(vec![put]).await?;
            }
            Ok(())
        })
    }
}

impl light::Light for Entity {
    fn entity_id(&self) -> &EntityId {
        &self.id
    }

    fn capabilities(&self) -> light::Capabilities {
        self.with(|item| match &item.plan.what {
            What::Light(of) => of.capabilities.clone(),
            _ => Default::default(),
        })
    }

    fn state(&self) -> LightState {
        self.with(|item| match &item.plan.what {
            What::Light(of) => item.plan.light(of),
            _ => Default::default(),
        })
    }

    fn available(&self) -> bool {
        self.is_available()
    }

    fn set_context(&self, clock: &Clock, context: &Context) {
        self.remember(clock, context);
    }

    fn turn_on(&self, p: Params) -> BoxFuture<'_> {
        let mut puts = Vec::new();
        if let Some(brightness) = p.brightness {
            let brightness = brightness as f64 + p.brightness_part;
            let percent = (brightness * 100.0 / 255.0) as i64;
            puts.push((BRIGHTNESS, percent.into()));
        }
        let mut color = p.hs_color;
        if let Some(kelvin) = p.color_temp_kelvin {
            let tunable = self.with(|item| {
                let mut parts = item.plan.parts.iter();
                parts.any(|p| p.own && p.it.kind == COLOR_TEMPERATURE)
            });
            if tunable {
                if let Ok(mired) = light::color::kelvin_to_mired(kelvin as f64) {
                    puts.push((COLOR_TEMPERATURE, mired.into()));
                }
            } else {
                // Some do temperatures with colours: they may not have
                // both characteristics.
                color = color.or(Some(light::color::temperature_to_hs(kelvin as f64)));
            }
        }
        if let Some((hue, saturation)) = color {
            puts.push((HUE, hue.into()));
            puts.push((SATURATION, saturation.into()));
        }
        puts.push((ON, 1.into()));
        Box::pin(self.put(puts))
    }

    fn turn_off(&self, _: TurnOff) -> BoxFuture<'_> {
        Box::pin(self.put(vec![(ON, 0.into())]))
    }
}
