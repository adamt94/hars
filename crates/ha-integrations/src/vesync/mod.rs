//! The `vesync` integration (`components/vesync`), for Levoit's Core air
//! purifiers (200S, 300S, 400S and 600S): a fan with its speeds and modes,
//! the filter's life, the air quality and PM2.5 where there is a sensor,
//! and switches for the display and the child lock. Everything goes
//! through VeSync's cloud, asked every 60 s as HA does.
//!
//! Where `hars` differs from HA 2026.6.1, on purpose:
//! - Other VeSync devices are logged and skipped, and so are the Core
//!   200S's night light select and the firmware update entities.
//! - VeSync being away at start-up is retried, whichever request fails, if
//!   no purifier could be asked. One that couldn't, next to others that
//!   could, is asked again at the next poll, and has all its entities from
//!   then on; HA adds those it found nothing for only at a reload.
//! - When VeSync refuses a renewed login, the entities become unavailable
//!   and the entry fails. HA goes on showing their last readings.
//! - There is no reauthentication flow: after a changed password the entry
//!   is removed and added again. Its entities keep their ids.
//! - HA's `night_light` attribute is missing while the light is dimmed (a
//!   value its library can't hold); here too, without the error behind it.

pub mod api;
pub mod config_flow;

use crate::components::{Components, Follower};
use crate::config_entries::{EntryState, Status};
use crate::context::Recent;
use crate::light::BoxFuture;
use api::{Api, ApiError, Kind, Listed};
use ha_core::{Attributes, Clock, Context, EntityId, Hass, ServiceError};
use ha_registry::{DeviceInfo, EntityPatch, Registry};
use parking_lot::Mutex;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

pub const DOMAIN: &str = "vesync";

/// What running an entry loads, for `get_config`'s `components`.
pub const COMPONENTS: &[&str] = &["vesync", "fan", "sensor", "switch"];

/// `UPDATE_INTERVAL`, which HA chose for VeSync's daily quota.
const INTERVAL: Duration = Duration::from_secs(60);

/// A model's speeds, and whether it measures the air (and so has an auto
/// mode). By the start of its type: the rest is where it was sold.
fn model(kind: &str) -> Option<(u8, bool)> {
    const MODELS: [(&str, u8, bool); 10] = [
        ("Core200S", 3, false),
        ("LAP-C201S", 3, false),
        ("LAP-C202S", 3, false),
        ("Core300S", 3, true),
        ("LAP-C301S", 3, true),
        ("LAP-C302S", 3, true),
        ("Core400S", 4, true),
        ("LAP-C401S", 4, true),
        ("Core600S", 4, true),
        ("LAP-C601S", 4, true),
    ];
    let found = MODELS.iter().find(|(start, ..)| kind.starts_with(start))?;
    Some((found.1, found.2))
}

/// An entity a purifier can have.
struct Description {
    domain: &'static str,
    /// After the device's id in the unique id; empty for the fan.
    key: &'static str,
    name: Option<&'static str>,
    translation_key: Option<&'static str>,
    class: Option<&'static str>,
    unit: Option<&'static str>,
    category: Option<&'static str>,
}

const fn description(
    domain: &'static str,
    key: &'static str,
    name: &'static str,
    translation_key: &'static str,
) -> Description {
    Description {
        domain,
        key,
        name: Some(name),
        translation_key: Some(translation_key),
        class: None,
        unit: None,
        category: None,
    }
}

static DESCRIPTIONS: [Description; 6] = [
    Description {
        name: None,
        ..description("fan", "", "", "vesync")
    },
    Description {
        unit: Some("%"),
        category: Some("diagnostic"),
        ..description("sensor", "filter-life", "Filter lifetime", "filter_life")
    },
    description("sensor", "air-quality", "Air quality", "air_quality"),
    Description {
        translation_key: None,
        class: Some("pm25"),
        unit: Some("μg/m³"),
        ..description("sensor", "pm25", "PM2.5", "")
    },
    description("switch", "display", "Display", "display"),
    description("switch", "child_lock", "Child lock", "child_lock"),
];

const FEATURES: u32 = {
    use crate::fan::feature::*;
    SET_SPEED | PRESET_MODE | TURN_OFF | TURN_ON
};

/// `PurifierCoreDetailsResult`, as far as it is used.
#[derive(Deserialize)]
struct Details {
    enabled: bool,
    filter_life: i64,
    mode: String,
    level: i64,
    air_quality: Option<i64>,
    air_quality_value: Option<i64>,
    display: Option<bool>,
    child_lock: Option<bool>,
    configuration: Option<Configuration>,
    night_light: Option<String>,
}

#[derive(Deserialize)]
struct Configuration {
    display: bool,
}

/// What is known of a purifier (`PurifierState`).
#[derive(Debug, Clone, Default)]
struct Live {
    online: bool,
    on: bool,
    mode: Option<String>,
    level: Option<i64>,
    filter_life: Option<i64>,
    air_quality: Option<&'static str>,
    pm25: Option<i64>,
    /// Whether the display is lit, and whether it is set to be.
    lit: Option<bool>,
    display: Option<bool>,
    child_lock: Option<bool>,
    night_light: Option<&'static str>,
}

fn on_off(on: bool) -> &'static str {
    if on { "on" } else { "off" }
}

impl Live {
    /// `_set_purifier_state`.
    fn take(&mut self, d: Details, measures: bool) {
        self.on = d.enabled;
        self.filter_life = Some(d.filter_life);
        self.mode = Some(d.mode);
        self.level = Some(d.level);
        self.lit = Some(d.display == Some(true));
        self.child_lock = Some(d.child_lock == Some(true));
        if let Some(configuration) = d.configuration {
            self.display = Some(configuration.display);
        }
        if measures {
            self.pm25 = d.air_quality_value;
            self.air_quality = d.air_quality.map(|level| match level {
                1 => "excellent",
                2 => "good",
                3 => "moderate",
                4 => "poor",
                _ => "unknown",
            });
        }
        self.night_light = match d.night_light.as_deref() {
            Some("on") => Some("on"),
            Some("off") => Some("off"),
            _ => None,
        };
    }

    /// An entity's state; `None` if the device has nothing for it.
    fn read(&self, key: &str) -> Option<String> {
        Some(match key {
            "filter-life" => self.filter_life?.to_string(),
            "air-quality" => self.air_quality?.to_owned(),
            "pm25" => self.pm25?.to_string(),
            "display" => on_off(self.display?).to_owned(),
            "child_lock" => on_off(self.child_lock?).to_owned(),
            _ => on_off(self.on).to_owned(),
        })
    }

    fn manual(&self) -> bool {
        self.mode.as_deref() == Some("manual")
    }

    /// The speed, of a fan that runs at a set one.
    fn percentage(&self, speeds: u8) -> Option<u8> {
        let level = self.level.filter(|_| self.manual())?;
        let level = u8::try_from(level).ok().filter(|l| *l <= speeds)?;
        Some(percentage(level, speeds))
    }
}

/// `ordered_list_item_to_percentage`, for levels from 1.
fn percentage(level: u8, speeds: u8) -> u8 {
    (u16::from(level) * 100 / u16::from(speeds)) as u8
}

struct Purifier {
    listed: Listed,
    /// `base_unique_id`.
    id: String,
    speeds: u8,
    measures: bool,
    live: Mutex<Live>,
    /// Held by a command and by a poll: a poll that began before a command
    /// must not bring older readings back.
    turn: tokio::sync::Mutex<()>,
}

/// What an entry's entities share.
struct Shared {
    hass: Hass,
    api: Api,
    /// False once the entry is stopped: nothing is written from then on.
    alive: Mutex<bool>,
}

impl Shared {
    /// The device's status, if VeSync has it. An error is VeSync's, not the
    /// device's.
    async fn refresh(&self, p: &Purifier) -> Result<(), ApiError> {
        let _turn = p.turn.lock().await;
        let mut reply = self
            .api
            .bypass(&p.listed, "getPurifierStatus", json!({}))
            .await?;
        let code = api::error_code(&reply);
        let mut live = p.live.lock();
        live.online = api::classify(code) != Kind::Offline;
        if code != 0 {
            return Ok(());
        }
        let details = reply
            .get_mut("result")
            .and_then(|r| r.get_mut("result"))
            .map(Value::take)
            .unwrap_or_default();
        match Details::deserialize(details) {
            Ok(details) => live.take(details, p.measures),
            Err(e) => tracing::debug!("vesync: {} sent an odd status: {e}", p.listed.name),
        }
        Ok(())
    }

    /// Tell a device something, and keep what it changes. The error's
    /// message is pyvesync's (`last_response.message`).
    async fn tell(
        &self,
        p: &Purifier,
        method: &str,
        data: Value,
        done: impl FnOnce(&mut Live),
    ) -> Result<(), String> {
        let reply = self
            .api
            .bypass(&p.listed, method, data)
            .await
            .map_err(|e| e.to_string())?;
        let mut live = p.live.lock();
        let Some((code, message)) = api::error(&reply) else {
            live.online = true;
            done(&mut live);
            return Ok(());
        };
        live.online = api::classify(code) != Kind::Offline;
        Err(message)
    }

    async fn power(&self, p: &Purifier, on: bool) -> Result<(), String> {
        let data = json!({"enabled": on, "id": 0});
        self.tell(p, "setSwitch", data, |live| live.on = on).await
    }

    async fn speed(&self, p: &Purifier, level: u8) -> Result<(), String> {
        let data = json!({"id": 0, "level": level, "type": "wind"});
        self.tell(p, "setLevel", data, |live| {
            live.level = Some(level.into());
            live.mode = Some("manual".into());
            live.on = true;
        })
        .await
    }

    /// `async_set_percentage`.
    async fn set_percentage(&self, p: &Purifier, wanted: u8) -> Result<(), String> {
        let doing = |what: &'static str| move |e: String| format!("{what}{e}");
        if wanted == 0 {
            let why = doing("An error occurred while turning off: ");
            return self.power(p, false).await.map_err(why);
        }
        let live = p.live.lock().clone();
        if !live.on {
            let why = doing("An error occurred while turning on: ");
            self.power(p, true).await.map_err(why)?;
        }
        if !live.manual() {
            // The library's manual mode is the speed it last had.
            let last = live.level.and_then(|l| u8::try_from(l).ok());
            let last = last.filter(|l| (1..=p.speeds).contains(l)).unwrap_or(1);
            let why = doing("An error occurred while setting manual mode.");
            self.speed(p, last).await.map_err(why)?;
        }
        let level = (1..p.speeds)
            .find(|level| wanted <= percentage(*level, p.speeds))
            .unwrap_or(p.speeds);
        let why = doing("An error occurred while changing fan speed: ");
        self.speed(p, level).await.map_err(why)
    }

    /// `async_set_preset_mode`.
    async fn set_mode(&self, p: &Purifier, mode: &str) -> Result<(), String> {
        let on = p.live.lock().on;
        if !on {
            // Whether it worked, the mode's reply says.
            let _ = self.power(p, true).await;
        }
        self.tell(p, "setPurifierMode", json!({"mode": mode}), |live| {
            live.mode = Some(mode.to_owned());
            live.on = true;
        })
        .await
    }

    async fn switch(&self, p: &Purifier, key: &str, on: bool) -> Result<(), String> {
        if key == "display" {
            let done = |live: &mut Live| live.display = Some(on);
            self.tell(p, "setDisplay", json!({"state": on}), done).await
        } else {
            let done = |live: &mut Live| live.child_lock = Some(on);
            self.tell(p, "setChildLock", json!({"child_lock": on}), done)
                .await
        }
    }
}

/// One entity. Its id and friendly name follow the registry.
struct Entity {
    shared: Arc<Shared>,
    device: Arc<Purifier>,
    is: &'static Description,
    now: Mutex<(EntityId, String)>,
    /// The user's, over the description's.
    class: Option<String>,
    icon: Option<String>,
    /// The last service call's, for the change it brings.
    recent: Mutex<Recent>,
}

impl Entity {
    fn write(&self) {
        let now = self.now.lock();
        let mut a = capabilities(self.is, &self.device).unwrap_or_default();
        let state = {
            let live = self.device.live.lock();
            match live.online {
                false => "unavailable".to_owned(),
                true => {
                    if self.is.domain == "fan" {
                        fan_attributes(&live, &self.device, &mut a);
                    }
                    live.read(self.is.key).unwrap_or_else(|| "unknown".into())
                }
            }
        };
        if let Some(unit) = self.is.unit {
            a.insert("unit_of_measurement".into(), json!(unit));
        }
        if let Some(class) = self.class.as_deref().or(self.is.class) {
            a.insert("device_class".into(), json!(class));
        }
        if let Some(icon) = &self.icon {
            a.insert("icon".into(), json!(icon));
        }
        a.insert("friendly_name".into(), json!(now.1));
        if self.is.domain == "fan" {
            a.insert("supported_features".into(), json!(FEATURES));
        }
        let hass = &self.shared.hass;
        let context = self.recent.lock().get(hass.clock());
        if *self.shared.alive.lock() {
            hass.set_state_with_context(now.0.clone(), state, a, context);
        }
    }

    /// Run a command when the device is free, and write what came of it.
    /// As in HA, one that fails writes nothing.
    fn act<'a>(
        &'a self,
        command: impl Future<Output = Result<(), String>> + Send + 'a,
    ) -> BoxFuture<'a> {
        Box::pin(async move {
            {
                let _turn = self.device.turn.lock().await;
                command.await.map_err(ServiceError::Failed)?;
            }
            self.write();
            Ok(())
        })
    }
}

/// The capability attributes: kept while unavailable, and in the registry.
fn capabilities(is: &Description, p: &Purifier) -> Option<Attributes> {
    let mut a = Attributes::new();
    match is.domain {
        "fan" => a.insert("preset_modes".into(), json!(modes(p))),
        "sensor" if is.unit.is_some() => a.insert("state_class".into(), json!("measurement")),
        _ => return None,
    };
    Some(a)
}

fn modes(p: &Purifier) -> &'static [&'static str] {
    if p.measures {
        &["auto", "sleep"]
    } else {
        &["sleep"]
    }
}

fn fan_attributes(live: &Live, p: &Purifier, a: &mut Attributes) {
    let preset = live
        .mode
        .as_deref()
        .filter(|m| ["auto", "sleep", "turbo", "pet"].contains(m));
    a.insert("percentage".into(), json!(live.percentage(p.speeds)));
    a.insert("percentage_step".into(), json!(100.0 / f64::from(p.speeds)));
    a.insert("preset_mode".into(), json!(preset));
    // Only other models count it; HA shows it for all.
    a.insert("active_time".into(), Value::Null);
    if let Some(lit) = live.lit {
        a.insert("display_status".into(), json!(on_off(lit)));
    }
    if let Some(locked) = live.child_lock {
        a.insert("child_lock".into(), json!(locked));
    }
    if let Some(light) = live.night_light {
        a.insert("night_light".into(), json!(light));
    }
    a.insert("mode".into(), json!(live.mode));
}

/// A fan or switch as its component knows it: by an id that doesn't change.
struct Handle {
    entity_id: EntityId,
    entity: Arc<Entity>,
}

macro_rules! handle {
    () => {
        fn entity_id(&self) -> &EntityId {
            &self.entity_id
        }
        fn available(&self) -> bool {
            self.entity.device.live.lock().online
        }
        fn set_context(&self, clock: &Clock, context: &Context) {
            *self.entity.recent.lock() = Recent::new(clock, context.clone());
        }
    };
}

impl crate::fan::Fan for Handle {
    handle!();
    fn supported_features(&self) -> u32 {
        FEATURES
    }
    fn is_on(&self) -> bool {
        self.entity.device.live.lock().on
    }
    fn percentage(&self) -> Option<u8> {
        let p = &self.entity.device;
        p.live.lock().percentage(p.speeds)
    }
    fn speed_count(&self) -> u32 {
        self.entity.device.speeds.into()
    }
    fn preset_modes(&self) -> Vec<String> {
        let modes = modes(&self.entity.device).iter();
        modes.map(|m| (*m).to_owned()).collect()
    }
    fn turn_on(&self, percentage: Option<u8>, preset_mode: Option<&str>) -> BoxFuture<'_> {
        match (preset_mode, percentage) {
            (Some(mode), _) => self.set_preset_mode(mode),
            (None, Some(percentage)) => self.set_percentage(percentage),
            (None, None) => {
                let e = &self.entity;
                e.act(e.shared.power(&e.device, true))
            }
        }
    }
    fn turn_off(&self) -> BoxFuture<'_> {
        let e = &self.entity;
        e.act(e.shared.power(&e.device, false))
    }
    fn set_percentage(&self, percentage: u8) -> BoxFuture<'_> {
        let e = &self.entity;
        e.act(e.shared.set_percentage(&e.device, percentage))
    }
    fn set_preset_mode(&self, preset_mode: &str) -> BoxFuture<'_> {
        let e = &self.entity;
        let mode = preset_mode.to_owned();
        e.act(async move { e.shared.set_mode(&e.device, &mode).await })
    }
}

impl crate::switch::Switch for Handle {
    handle!();
    fn is_on(&self) -> bool {
        let live = self.entity.device.live.lock();
        live.read(self.entity.is.key).as_deref() == Some("on")
    }
    fn turn(&self, on: bool) -> BoxFuture<'_> {
        let e = &self.entity;
        e.act(e.shared.switch(&e.device, e.is.key, on))
    }
}

/// Hand an entity to its component, for the services.
fn add(components: &Components, entity: &Arc<Entity>, entity_id: &EntityId) {
    let handle = Handle {
        entity_id: entity_id.clone(),
        entity: entity.clone(),
    };
    match entity.is.domain {
        "fan" => components.fans().add(Arc::new(handle)),
        "switch" => components.switches().add(Arc::new(handle)),
        _ => {}
    }
}

struct Entities(Vec<Arc<Entity>>);

impl Follower for Entities {
    /// An entity whose name or id changed writes its state again; under a
    /// new id, the old one's state goes.
    fn registry_changed(&self, components: &Components) {
        let hass = components.hass();
        let registries = components.registries();
        let names = crate::naming::Names::new(hass, &registries, DOMAIN);
        for e in &self.0 {
            let Some(fresh) = name(&names, &e.device, e.is) else {
                continue;
            };
            {
                let mut now = e.now.lock();
                if *now == fresh {
                    continue;
                }
                let old = std::mem::replace(&mut *now, fresh);
                if old.0 != now.0 {
                    match e.is.domain {
                        "fan" => components.fans().remove(&old.0),
                        "switch" => components.switches().remove(&old.0),
                        _ => {}
                    }
                    hass.remove_state(&old.0);
                    add(components, e, &now.0);
                }
            }
            e.write();
        }
    }
}

fn unique_id(p: &Purifier, is: &Description) -> String {
    match is.key {
        "" => p.id.clone(),
        key => format!("{}-{key}", p.id),
    }
}

fn name(
    names: &crate::naming::Names<'_>,
    p: &Purifier,
    is: &Description,
) -> Option<(EntityId, String)> {
    names.entity(is.domain, &unique_id(p, is), &p.id, &p.listed.name, is.name)
}

/// Sign in, and every purifier with its first status. A device that is
/// offline has none, and neither has one that VeSync gave an error for
/// while it answered for another (`update_all_devices`).
async fn fetch(shared: &Shared) -> Result<Vec<Arc<Purifier>>, ApiError> {
    let mut found = Vec::new();
    let (mut answered, mut failed) = (false, None);
    for listed in shared.api.devices().await? {
        let Some((speeds, measures)) = model(&listed.model) else {
            tracing::info!(
                "VeSync {} ({}) isn't supported by hars yet",
                listed.name,
                listed.model
            );
            continue;
        };
        let sub = listed.sub_device.map(|n| n.to_string()).unwrap_or_default();
        let p = Purifier {
            id: format!("{}{sub}", listed.cid),
            listed,
            speeds,
            measures,
            live: Mutex::default(),
            turn: tokio::sync::Mutex::default(),
        };
        match shared.refresh(&p).await {
            Ok(()) => answered = true,
            Err(e @ ApiError::Auth) => return Err(e),
            Err(e) => {
                tracing::warn!("vesync: no status of {}: {e}", p.listed.name);
                failed = Some(e);
            }
        }
        found.push(Arc::new(p));
    }
    match failed {
        Some(e) if !answered => Err(e),
        _ => Ok(found),
    }
}

/// The registry rows, made or brought up to date as HA's platforms do.
fn register(
    registry: &Registry,
    entry_id: &str,
    disable_new: bool,
    found: &[(Arc<Purifier>, Vec<&'static Description>)],
    versions: &HashMap<String, String>,
) {
    if registry.read_only().is_some() {
        return;
    }
    for (p, descriptions) in found {
        if descriptions.is_empty() {
            continue;
        }
        let device = registry.get_or_create_device(DeviceInfo {
            config_entry_id: entry_id.to_owned(),
            identifiers: vec![json!([DOMAIN, p.id])],
            manufacturer: Some("VeSync".into()),
            model: Some(p.listed.model.clone()),
            name: Some(p.listed.name.clone()),
            sw_version: versions.get(&p.listed.cid).cloned(),
            ..Default::default()
        });
        for is in descriptions {
            let text = |s: Option<&str>| Some(s.map(str::to_owned));
            let features = if is.domain == "fan" { FEATURES } else { 0 };
            let patch = EntityPatch {
                capabilities: Some(capabilities(is, p).map(Value::Object)),
                config_entry_id: text(Some(entry_id)),
                device_id: text(Some(&device.id)),
                entity_category: text(is.category),
                has_entity_name: Some(true),
                object_id_base: text(is.name),
                original_device_class: text(is.class),
                original_icon: Some(None),
                original_name: text(is.name),
                supported_features: Some(features.into()),
                translation_key: text(is.translation_key),
                unit_of_measurement: text(is.unit),
                pref_disable_new: disable_new,
                ..Default::default()
            };
            registry.get_or_create_entity(is.domain, DOMAIN, &unique_id(p, is), None, patch);
        }
    }
}

/// The entities of the purifiers, registered, in their components and
/// written. With `switchbot_cloud::SETUP` held.
fn build(
    components: &Components,
    shared: &Arc<Shared>,
    entry: &Map<String, Value>,
    purifiers: Vec<Arc<Purifier>>,
    versions: &HashMap<String, String>,
) -> Vec<Arc<Entity>> {
    let hass = components.hass();
    let before = components.registries();
    let row = |rows: &ha_registry::Registries, p: &Purifier, is: &Description| {
        let id = unique_id(p, is);
        let mut all = rows.entities.iter().filter(|e| e.platform == DOMAIN);
        all.find(|e| {
            e.entity_id.split('.').next() == Some(is.domain)
                && e.unique_id.as_ref().and_then(Value::as_str) == Some(&id)
        })
        .map(|e| (**e).clone())
    };
    // HA refuses an entity whose unique id another one that runs has: a
    // device shared with a second account.
    let free = |p: &Purifier, is: &Description| {
        row(&before, p, is)
            .and_then(|row| EntityId::parse(&row.entity_id).ok())
            .and_then(|id| hass.states().get(&id))
            .is_none_or(|state| state.attributes.contains_key("restored"))
    };
    let found: Vec<_> = purifiers
        .into_iter()
        .map(|p| {
            let live = p.live.lock().clone();
            let has = |is: &&Description| live.read(is.key).is_some() && free(&p, is);
            let descriptions = DESCRIPTIONS.iter().filter(has).collect::<Vec<_>>();
            (p, descriptions)
        })
        .collect();
    let entry_id = entry.get("entry_id").and_then(Value::as_str);
    if let (Some(registry), Some(entry_id)) = (components.registry(), entry_id) {
        let disable_new = entry.get("pref_disable_new_entities") == Some(&Value::Bool(true));
        register(registry, entry_id, disable_new, &found, versions);
    }
    let registries = components.registries();
    let names = crate::naming::Names::new(hass, &registries, DOMAIN);
    let mut entities = Vec::new();
    for (device, descriptions) in found {
        for is in descriptions {
            let Some(now) = name(&names, &device, is) else {
                continue;
            };
            let row = row(&registries, &device, is);
            let entity_id = now.0.clone();
            let entity = Arc::new(Entity {
                shared: shared.clone(),
                device: device.clone(),
                is,
                now: Mutex::new(now),
                class: row.as_ref().and_then(|r| r.device_class.clone()),
                icon: row.as_ref().and_then(|r| r.icon.clone()),
                recent: Mutex::default(),
            });
            add(components, &entity, &entity_id);
            entity.write();
            entities.push(entity);
        }
    }
    entities
}

/// Set up an entry (on HA's retry ladder) and poll. `ready` is done after
/// the first attempt; `status` hears where the setup is.
pub async fn run(
    components: Arc<Components>,
    entry: Map<String, Value>,
    base: Option<String>,
    ready: ha_core::SetupGuard,
    status: Status,
) {
    let mut ready = Some(ready);
    let hass = components.hass().clone();
    let field = |k: &str| entry.get("data")?.get(k)?.as_str();
    let zone = hass.config().time_zone.clone();
    let api = match (field("username"), field("password")) {
        (Some(username), Some(password)) => {
            Api::new(base, username, password, &zone).map_err(|e| e.to_string())
        }
        _ => Err("the entry has no username or password".to_owned()),
    };
    let api = match api {
        Ok(api) => api,
        Err(e) => {
            tracing::error!("vesync: {e}");
            status.set(EntryState::SetupError, None);
            return;
        }
    };
    let shared = Arc::new(Shared {
        hass: hass.clone(),
        api,
        alive: Mutex::new(true),
    });
    let refused = |e: ApiError| {
        tracing::error!("vesync: {e}");
        status.set(EntryState::SetupError, Some(e.to_string()));
    };
    let mut tries = 0u32;
    let purifiers = loop {
        if tries > 0 {
            status.set(EntryState::SetupInProgress, None);
        }
        match fetch(&shared).await {
            Ok(purifiers) => break purifiers,
            Err(e @ ApiError::Auth) => return refused(e),
            Err(e) => {
                let why = e.to_string();
                status.set(EntryState::SetupRetry, Some(why.clone()));
                if let Some(r) = ready.take() {
                    r.done();
                }
                let wait = (5u64 << tries.min(7)).min(600);
                tracing::info!(
                    "Config entry for vesync not ready yet: {why}; Retrying in {wait} seconds"
                );
                tries += 1;
                hass.setup_retry_wait(Duration::from_secs(wait) + jitter())
                    .await;
            }
        }
    };
    let online: Vec<&str> = purifiers
        .iter()
        .filter(|p| p.live.lock().online)
        .map(|p| p.listed.cid.as_str())
        .collect();
    // Only shown on the device's page: without it the entry still loads.
    let versions = match online.is_empty() {
        true => Vec::new(),
        false => shared.api.firmware(&online).await.unwrap_or_default(),
    };
    let mut entities = {
        let _one = crate::switchbot_cloud::SETUP.lock();
        let versions = versions.into_iter().collect();
        let entities = build(&components, &shared, &entry, purifiers, &versions);
        let entry_id = entry.get("entry_id").and_then(Value::as_str);
        if let Some(entry_id) = entry_id.filter(|_| !entities.is_empty()) {
            components.follow(entry_id, Arc::new(Entities(entities.clone())));
        }
        entities
    };
    // When this task ends (its entry was removed), the entities stop
    // writing: whoever stops it waits for that before removing the states.
    struct Stopped(Arc<Shared>);
    impl Drop for Stopped {
        fn drop(&mut self) {
            *self.0.alive.lock() = false;
        }
    }
    let _stopped = Stopped(shared.clone());
    status.set(EntryState::Loaded, None);
    drop(ready);
    let mut devices: Vec<Arc<Purifier>> = entities.iter().map(|e| e.device.clone()).collect();
    devices.dedup_by(|a, b| Arc::ptr_eq(a, b));
    if devices.is_empty() {
        return;
    }
    if entry.get("pref_disable_polling") == Some(&Value::Bool(true)) {
        // Its entities run until the entry is stopped.
        return std::future::pending().await;
    }
    // Those without a first status have no entities for what it would say.
    let mut late: Vec<Arc<Purifier>> = devices.clone();
    late.retain(|p| p.live.lock().mode.is_none());
    let every = INTERVAL + jitter();
    let mut away = false;
    loop {
        tokio::time::sleep(every).await;
        for p in &devices {
            match shared.refresh(p).await {
                Ok(()) => away = false,
                Err(e @ ApiError::Auth) => {
                    for p in &devices {
                        p.live.lock().online = false;
                    }
                    entities.iter().for_each(|e| e.write());
                    refused(e);
                    return std::future::pending().await;
                }
                // As HA, which keeps the last readings.
                Err(e) => {
                    if !std::mem::replace(&mut away, true) {
                        tracing::warn!("vesync: {e}");
                    }
                    continue;
                }
            }
            let of_device = |e: &&Arc<Entity>| Arc::ptr_eq(&e.device, p);
            entities.iter().filter(of_device).for_each(|e| e.write());
            let known = p.live.lock().mode.is_some();
            if known && let Some(at) = late.iter().position(|l| Arc::ptr_eq(l, p)) {
                let _one = crate::switchbot_cloud::SETUP.lock();
                let late = vec![late.swap_remove(at)];
                entities.extend(build(&components, &shared, &entry, late, &HashMap::new()));
                let entry_id = entry.get("entry_id").and_then(Value::as_str);
                if let Some(entry_id) = entry_id {
                    components.follow(entry_id, Arc::new(Entities(entities.clone())));
                }
            }
        }
    }
}

/// HA's per-coordinator offset, 0.05–0.5 s.
fn jitter() -> Duration {
    Duration::from_micros(rand::random_range(50_000..500_001))
}

#[cfg(test)]
mod tests;
