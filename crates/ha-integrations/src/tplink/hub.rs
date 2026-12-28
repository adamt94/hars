//! A device's entities (`entity.py` and the platforms): their registry
//! rows, their states, and the services' calls on them. The entry's task
//! ([`super::entry`]) and the entities share the connection; one request is
//! under way at a time.

use super::DOMAIN;
use super::connect::{Command, Conn};
use super::device::{Arg, Category, DESCS, Desc, Dev, Kind, LightOp, Val};
use super::wire::Error;
use crate::components::Components;
use crate::light::{self, BoxFuture, Capabilities, ColorMode, LightState, Modes, Params, TurnOff};
use crate::num;
use ha_core::{EntityId, Hass, ServiceError};
use ha_registry::{DeviceInfo, EntityPatch, Registries, Registry};
use parking_lot::Mutex;
use serde_json::{Map, Value, json};
use std::sync::Arc;

/// A light, or a feature's entity.
#[derive(Debug, Clone, Copy, PartialEq)]
enum What {
    Light,
    Fan,
    Feature(&'static Desc),
}

impl What {
    fn domain(self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Fan => "fan",
            Self::Feature(desc) => desc.domain,
        }
    }
}

/// An entity as HA would make it, whether it is enabled or not.
#[derive(Debug, Clone)]
struct Plan {
    /// Its device among [`Conn::devices`].
    dev: usize,
    what: What,
    unique_id: String,
    /// The registry device it is on (its identifier), and that one's name.
    device: usize,
    device_name: String,
    name: Option<String>,
}

/// `legacy_device_id`.
fn legacy_id(id: &str) -> &str {
    id.split('_').nth(1).unwrap_or(id)
}

/// `get_device_name`, and HA's "Unnamed" device names.
fn name(devs: &[Dev], i: usize) -> String {
    if let Some(alias) = &devs[i].alias {
        return alias.clone();
    }
    if i == 0 {
        return format!("Unnamed {}", devs[0].model);
    }
    let kind = devs[i].kind;
    let alike = |d: &&Dev| d.kind == kind;
    let count = devs[1..].iter().filter(alike).count();
    let before = devs[1..i].iter().filter(alike).count();
    match count {
        1 => kind.name().to_owned(),
        _ => format!("{} {}", kind.name(), before + 1),
    }
}

fn light_unique_id(devs: &[Dev], i: usize) -> String {
    let dev = &devs[i];
    // An IOT dimmer's id is its MAC address.
    let iot_dimmer = dev.kind == Kind::Dimmer && dev.id.contains(':');
    if iot_dimmer || devs.len() > 1 {
        return legacy_id(&dev.id).to_owned();
    }
    dev.mac.replace(':', "").to_uppercase()
}

/// Every entity of the device and its children, platform by platform.
fn plans(devs: &[Dev]) -> Vec<Plan> {
    let mut all = Vec::new();
    for domain in super::PLATFORMS {
        for (i, dev) in devs.iter().enumerate() {
            let own = name(devs, i);
            let root = name(devs, 0);
            // A child's light and its main switch are on the parent.
            let main = |what, unique_id| Plan {
                dev: i,
                what,
                unique_id,
                device: 0,
                device_name: root.clone(),
                name: (i > 0).then(|| own.clone()),
            };
            if *domain == "fan" && dev.get("fan").is_some() {
                all.push(main(What::Fan, legacy_id(&dev.id).to_owned()));
            }
            if *domain == "light" && dev.light.is_some() {
                all.push(main(What::Light, light_unique_id(devs, i)));
            }
            for desc in DESCS.iter().filter(|d| d.domain == *domain) {
                let specialized = desc.category == Category::Primary
                    && dev.kind.specialized()
                    && desc.key != "current_consumption";
                if specialized || dev.get(desc.key).is_none() {
                    continue;
                }
                let id = legacy_id(&dev.id);
                if desc.key == "state" {
                    all.push(main(What::Feature(desc), id.to_owned()));
                    continue;
                }
                all.push(Plan {
                    dev: i,
                    what: What::Feature(desc),
                    unique_id: format!("{id}_{}", desc.suffix),
                    device: i,
                    device_name: match i {
                        0 => root.clone(),
                        _ => format!("{root} {own}"),
                    },
                    name: Some(desc.name.to_owned()),
                });
            }
        }
    }
    all
}

/// The capabilities of a dev's light.
fn capabilities(dev: &Dev) -> Capabilities {
    let Some(l) = &dev.light else {
        return Capabilities::default();
    };
    let modes = [
        (true, ColorMode::Onoff),
        (l.brightness.is_some(), ColorMode::Brightness),
        (l.kelvin.is_some(), ColorMode::ColorTemp),
        (l.hs.is_some(), ColorMode::Hs),
    ];
    let mut features = light::FEATURE_TRANSITION;
    if l.effects.is_some() {
        features |= light::FEATURE_EFFECT;
    }
    Capabilities {
        modes: Modes::filtered(modes.into_iter().filter(|m| m.0).map(|m| m.1)),
        features,
        effect_list: l.effects.clone(),
    }
}

fn light_state(dev: &Dev) -> LightState {
    let Some(l) = &dev.light else {
        return LightState::default();
    };
    let modes = capabilities(dev).modes;
    let color_mode = match modes.single() {
        _ if l.effect.is_some() => ColorMode::Brightness,
        Some(only) => only,
        None if l.color_temp.is_some_and(|k| k != 0) => ColorMode::ColorTemp,
        None => ColorMode::Hs,
    };
    let (min, max) = l.kelvin.unwrap_or_default();
    LightState {
        on: l.on,
        color_mode: Some(color_mode),
        brightness: l
            .brightness
            .map(|b| num::round_int(b as f64 * 255.0 / 100.0)),
        color_temp_kelvin: l.color_temp,
        min_color_temp_kelvin: min,
        max_color_temp_kelvin: max,
        hs_color: l.hs.map(|(h, s)| (h as f64, s as f64)),
        effect: l
            .effects
            .as_ref()
            .map(|_| l.effect.clone().unwrap_or_else(|| "off".into())),
        ..Default::default()
    }
}

/// `capability_attributes` of a feature's entity.
fn feature_capabilities(desc: &Desc, value: Option<&Val>) -> Option<Map<String, Value>> {
    let all = match (desc.domain, value) {
        ("sensor", _) => json!({"state_class": desc.state_class?}),
        ("number", Some(Val::Number(_, max))) => {
            let mode = match desc.key {
                "power_protection_threshold" => "slider",
                _ => "box",
            };
            json!({"min": 0, "max": max, "step": 1.0, "mode": mode})
        }
        ("select", Some(Val::Choice(_, options))) => json!({"options": options}),
        _ => return None,
    };
    all.as_object().cloned()
}

/// A feature's state: `None` for `unavailable`.
fn feature_state(desc: &Desc, value: Option<&Val>) -> Option<String> {
    Some(match value? {
        Val::Gone => return None,
        Val::Unknown => "unknown".into(),
        Val::Bool(on) => if *on { "on" } else { "off" }.into(),
        Val::Int(n) | Val::Number(n, _) => n.to_string(),
        Val::Float(x) => {
            let x = desc.precision.map_or(*x, |p| num::round(*x, p.into()));
            ha_core::py::repr_float(x)
        }
        Val::Text(text) => text.clone(),
        Val::Time(t) => ha_core::isoformat(*t),
        Val::Choice(i, options) => options.get(*i)?.clone(),
        Val::Action => "unknown".into(),
    })
}

// ---- the registry ----

/// The devices' and entities' rows, as HA's set-up makes them on every
/// start. Rows that exist are changed only where HA's values differ, so an
/// imported install's come out as they went in. Nothing is made when the
/// registry can't be written.
pub(super) fn register(registry: &Registry, entry_id: &str, devs: &[Dev], disable_new: bool) {
    if registry.read_only().is_some() {
        return;
    }
    // A wall switch and its parts are one device, by its address.
    let merged = devs[0].kind == Kind::WallSwitch;
    let make = |i: usize, name: &str| {
        let dev = &devs[i];
        let apart = i > 0 && !merged;
        registry.get_or_create_device(DeviceInfo {
            config_entry_id: entry_id.to_owned(),
            identifiers: vec![json!([DOMAIN, dev.id])],
            connections: match apart {
                true => Vec::new(),
                false => vec![json!(["mac", dev.mac])],
            },
            manufacturer: Some("TP-Link".into()),
            model: Some(dev.model.clone()),
            name: Some(name.to_owned()),
            sw_version: Some(dev.sw.clone()),
            hw_version: Some(dev.hw.clone()),
            via_device: apart.then(|| json!([DOMAIN, devs[0].id])),
            ..Default::default()
        })
    };
    let mut made: Vec<(usize, Arc<ha_registry::Device>)> = Vec::new();
    // Whose name the merged device has now.
    let mut named = usize::MAX;
    for plan in plans(devs) {
        let (i, domain) = (plan.device, plan.what.domain());
        let old = registry.entity_by_unique_id(domain, DOMAIN, &plan.unique_id);
        // A new row's entity id is made of the name of the part it is of.
        let rename = merged && old.is_none() && named != i;
        let device = match made.iter().position(|(n, _)| *n == i) {
            Some(at) if !rename => made[at].1.clone(),
            _ => {
                let device = make(i, &plan.device_name);
                named = i;
                made.push((i, device.clone()));
                device
            }
        };
        let dev = &devs[plan.dev];
        let mut patch = EntityPatch {
            config_entry_id: Some(Some(entry_id.to_owned())),
            device_id: Some(Some(device.id.clone())),
            entity_category: Some(None),
            has_entity_name: Some(true),
            object_id_base: Some(plan.name.clone()),
            original_name: Some(plan.name.clone()),
            original_icon: Some(None),
            original_device_class: Some(None),
            capabilities: Some(None),
            supported_features: Some(0),
            translation_key: Some(None),
            unit_of_measurement: Some(None),
            pref_disable_new: disable_new,
            ..Default::default()
        };
        let mut disabled_by = None;
        let mut precision = None;
        match plan.what {
            What::Fan => {
                patch.capabilities = Some(Some(json!({"preset_modes":null})));
                patch.supported_features = Some(FAN_FEATURES.into());
            }
            What::Light => {
                let caps = capabilities(dev);
                let all = light::attributes(&caps, &light_state(dev), false);
                patch.capabilities = Some(Some(Value::Object(all)));
                patch.supported_features = Some(caps.features.into());
            }
            What::Feature(desc) => {
                let value = dev.get(desc.key);
                patch.capabilities = Some(feature_capabilities(desc, value).map(Value::Object));
                patch.original_device_class = Some(desc.class.map(str::to_owned));
                patch.unit_of_measurement = Some(desc.unit.map(str::to_owned));
                patch.entity_category = Some(match desc.category {
                    Category::Primary => None,
                    Category::Config => Some("config".into()),
                    Category::Info | Category::Debug => Some("diagnostic".into()),
                });
                if desc.key != "state" {
                    patch.translation_key = Some(Some(desc.key.to_owned()));
                    // A name from HA's translations: a row HA made has it in
                    // the install's language.
                    if old.is_some() {
                        patch.original_name = None;
                        patch.object_id_base = None;
                    }
                }
                if desc.category == Category::Debug {
                    disabled_by = Some("integration".to_owned());
                }
                let known = !matches!(value, None | Some(Val::Unknown | Val::Gone));
                precision = desc.precision.filter(|_| known);
            }
        }
        let row =
            registry.get_or_create_entity(domain, DOMAIN, &plan.unique_id, disabled_by, patch);
        if row.disabled_by.is_some() {
            continue;
        }
        let mut patch = EntityPatch::default();
        if device.disabled_by.is_some() {
            patch.disabled_by = Some(Some("device".into()));
        } else if let Some(options) =
            precision.and_then(|p| crate::sensor::with_precision(&row, p.into()))
        {
            patch.options = Some(options);
        } else {
            continue;
        }
        registry.update_entity(&row.entity_id, patch);
    }
    // In HA the part that comes last by chance names it.
    if merged && named != 0 && named != usize::MAX {
        make(0, &name(devs, 0));
    }
}

/// An entity's id, friendly name and the user's icon, as the registry has
/// them.
#[derive(Debug, Clone, PartialEq)]
struct Ident {
    entity_id: EntityId,
    friendly: String,
    icon: Option<String>,
}

fn row<'a>(registries: &'a Registries, plan: &Plan) -> Option<&'a Arc<ha_registry::Entity>> {
    registries.entities.iter().find(|e| {
        e.platform == DOMAIN
            && e.unique_id.as_ref().and_then(Value::as_str) == Some(&plan.unique_id)
            && e.entity_id.split('.').next() == Some(plan.what.domain())
    })
}

/// `None` for a disabled entity.
fn ident(
    names: &crate::naming::Names<'_>,
    registries: &Registries,
    devs: &[Dev],
    plan: &Plan,
) -> Option<Ident> {
    let id = &devs[plan.device].id;
    // Parts registered as one device have the name it got last.
    let device = names.registry_device(id).and_then(|d| d.name.as_deref());
    let (entity_id, friendly) = names.entity(
        plan.what.domain(),
        &plan.unique_id,
        id,
        device.unwrap_or(&plan.device_name),
        plan.name.as_deref(),
    )?;
    Some(Ident {
        entity_id,
        friendly,
        icon: row(registries, plan).and_then(|e| e.icon.clone()),
    })
}

// ---- the entities ----

/// An entity that runs.
struct Item {
    plan: Plan,
    ident: Ident,
    /// What HA settles when the entity is made: a number's range, a
    /// select's options.
    fixed: Option<Map<String, Value>>,
    /// A button's last press.
    pressed: Option<String>,
}

struct Now {
    /// False once the entry is stopped: nothing of it writes a state after.
    alive: bool,
    /// `last_update_success`.
    ok: bool,
    devs: Vec<Dev>,
    items: Vec<Item>,
}

/// How a refresh went.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Refreshed {
    Ok,
    Failed(String),
    /// The device wants another account.
    Auth(String),
    /// It has other sockets than when it was set up.
    Changed,
}

pub(super) struct Hub {
    hass: Hass,
    components: Arc<Components>,
    host: String,
    /// The device's MAC address, as the entry has it.
    unique_id: String,
    conn: tokio::sync::Mutex<Conn>,
    now: Mutex<Now>,
    /// A command was sent: `async_request_refresh`.
    pub refresh_soon: tokio::sync::Notify,
}

pub(super) fn today(hass: &Hass) -> jiff::civil::Date {
    let tz = jiff::tz::TimeZone::get(&hass.config().time_zone);
    let tz = tz.unwrap_or(jiff::tz::TimeZone::UTC);
    hass.clock().now().to_zoned(tz).date()
}

/// "Unexpected device found at …", if the device at the address is another.
pub(super) fn stranger(host: &str, expected: &str, devs: &[Dev]) -> Option<String> {
    let found = ha_registry::format_mac(&devs.first()?.mac);
    (found != expected)
        .then(|| format!("Unexpected device found at {host}; expected {expected}, found {found}"))
}

/// `async_refresh_after`'s errors.
fn raised(func: &str, e: Error) -> ServiceError {
    let (key, what) = match e {
        Error::Auth(_) => ("device_authentication", "Device authentication error"),
        Error::Timeout(_) => ("device_timeout", "Timeout communicating with the device"),
        _ => ("device_error", "Unable to communicate with the device"),
    };
    let placeholders = json!({"func": func, "exc": e.to_string()});
    ServiceError::translated(
        DOMAIN,
        key,
        placeholders.as_object().cloned(),
        format!("{what} {func}: {e}"),
    )
}

impl Hub {
    /// The entities of a device whose rows are registered, written once and
    /// open to the services.
    pub fn start(
        components: &Arc<Components>,
        host: &str,
        unique_id: &str,
        conn: Conn,
        devs: Vec<Dev>,
    ) -> Arc<Self> {
        let hass = components.hass();
        let registries = components.registries();
        let names = crate::naming::Names::new(hass, &registries, DOMAIN);
        let mut items = Vec::new();
        for plan in plans(&devs) {
            let Some(ident) = ident(&names, &registries, &devs, &plan) else {
                continue;
            };
            let (mut fixed, mut pressed) = (None, None);
            if let What::Feature(desc) = plan.what {
                fixed = feature_capabilities(desc, devs[plan.dev].get(desc.key));
                if desc.domain == "button" {
                    pressed = crate::button::restore(hass, &ident.entity_id);
                }
            }
            items.push(Item {
                plan,
                ident,
                fixed,
                pressed,
            });
        }
        let hub = Arc::new(Self {
            hass: hass.clone(),
            components: components.clone(),
            host: host.to_owned(),
            unique_id: unique_id.to_owned(),
            conn: tokio::sync::Mutex::new(conn),
            now: Mutex::new(Now {
                alive: true,
                ok: true,
                devs,
                items,
            }),
            refresh_soon: tokio::sync::Notify::new(),
        });
        {
            let now = hub.now.lock();
            for (i, item) in now.items.iter().enumerate() {
                hub.serve(i, item);
                hub.write(&now, item, None);
            }
        }
        hub
    }

    /// Whether anything is listening: HA polls for no one else.
    pub fn listened(&self) -> bool {
        !self.now.lock().items.is_empty()
    }

    /// The entry is stopped (HA's unload): its entities go with their
    /// states and their place as service targets.
    pub fn stop(&self) {
        let mut now = self.now.lock();
        now.alive = false;
        for item in &now.items {
            self.dismiss(item);
        }
    }

    /// Open an entity to its component's services.
    fn serve(self: &Arc<Self>, i: usize, item: &Item) {
        let entity = Entity {
            hub: self.clone(),
            i,
            id: item.ident.entity_id.clone(),
        };
        let c = &self.components;
        match item.plan.what.domain() {
            "fan" => c.fans().add(Arc::new(entity)),
            "light" => c.lights().add(Arc::new(entity)),
            "switch" => c.switches().add(Arc::new(entity)),
            "button" => c.buttons().add(Arc::new(entity)),
            "number" => c.numbers().add(Arc::new(entity)),
            "select" => c.selects().add(Arc::new(entity)),
            _ => {}
        }
    }

    fn dismiss(&self, item: &Item) {
        let (c, id) = (&self.components, &item.ident.entity_id);
        match item.plan.what.domain() {
            "fan" => c.fans().remove(id),
            "light" => c.lights().remove(id),
            "switch" => c.switches().remove(id),
            "button" => {
                c.buttons().remove(id);
                self.hass.restore().unregister(&self.hass, id.as_str());
            }
            "number" => c.numbers().remove(id),
            "select" => c.selects().remove(id),
            _ => {}
        }
        self.hass.remove_state(id);
    }

    /// Write an entity's state as it is now.
    fn write(&self, now: &Now, item: &Item, context: Option<ha_core::Context>) {
        let dev = &now.devs[item.plan.dev];
        let mut a = item.fixed.clone().unwrap_or_default();
        let state = match item.plan.what {
            What::Fan => {
                a.insert("preset_modes".into(), Value::Null);
                a.insert("supported_features".into(), json!(FAN_FEATURES));
                fan_speed(dev).filter(|_| now.ok).map(|speed| {
                    a.insert(
                        "percentage".into(),
                        json!((speed > 0).then_some(speed * 25)),
                    );
                    a.insert("percentage_step".into(), json!(25.0));
                    a.insert("preset_mode".into(), Value::Null);
                    if speed == 0 { "off" } else { "on" }.to_owned()
                })
            }
            What::Light => {
                let (caps, s) = (capabilities(dev), light_state(dev));
                let ok = now.ok && dev.light.is_some();
                a = light::attributes(&caps, &s, ok);
                // A device's hue and saturation are whole numbers.
                if s.color_mode == Some(ColorMode::Hs)
                    && let Some(hs) = dev.light.as_ref().and_then(|l| l.hs)
                    && let Some(shown @ Value::Array(_)) = a.get_mut("hs_color")
                {
                    *shown = json!(hs);
                }
                a.insert("supported_features".into(), json!(caps.features));
                ok.then(|| if s.on { "on" } else { "off" }.to_owned())
            }
            What::Feature(desc) => {
                if let Some(unit) = desc.unit {
                    a.insert("unit_of_measurement".into(), json!(unit));
                }
                if let Some(class) = desc.class {
                    a.insert("device_class".into(), json!(class));
                }
                let state = feature_state(desc, dev.get(desc.key)).filter(|_| now.ok);
                match (&item.pressed, state) {
                    (Some(pressed), Some(_)) => Some(pressed.clone()),
                    (_, state) => state,
                }
            }
        };
        if let Some(icon) = &item.ident.icon {
            a.insert("icon".into(), json!(icon));
        }
        a.insert("friendly_name".into(), json!(item.ident.friendly));
        let state = state.unwrap_or_else(|| "unavailable".into());
        self.hass
            .set_state_with_context(item.ident.entity_id.clone(), state, a, context);
    }

    /// `_async_refresh`: ask the device, then write what changed.
    /// `sockets`: an older strip's sockets' readings too.
    pub async fn refresh(&self, sockets: bool) -> Refreshed {
        let read = async {
            let mut conn = self.conn.lock().await;
            conn.update(today(&self.hass), sockets).await?;
            let devs = conn.devices(self.hass.clock().now());
            // The address may have gone to another device since.
            match stranger(&self.host, &self.unique_id, &devs) {
                Some(why) => Err(Error::Connection(why)),
                None => Ok(devs),
            }
        };
        let read = read.await;
        let mut now = self.now.lock();
        let was_ok = now.ok;
        now.ok = read.is_ok();
        let (old, result) = match read {
            Ok(devs)
                if !devs
                    .iter()
                    .map(|d| &d.id)
                    .eq(now.devs.iter().map(|d| &d.id)) =>
            {
                return Refreshed::Changed;
            }
            Ok(devs) => (std::mem::replace(&mut now.devs, devs), Refreshed::Ok),
            Err(Error::Auth(why)) => (Vec::new(), Refreshed::Auth(why)),
            Err(e) => (Vec::new(), Refreshed::Failed(e.to_string())),
        };
        if !now.alive {
            return result;
        }
        match (&result, was_ok) {
            (Refreshed::Failed(e) | Refreshed::Auth(e), true) => {
                tracing::error!("Error fetching {} data: {e}", self.host);
            }
            (Refreshed::Ok, false) => tracing::info!("Fetching {} data recovered", self.host),
            _ => {}
        }
        for item in &now.items {
            let changed = result == Refreshed::Ok && {
                let (old, new) = (&old[item.plan.dev], &now.devs[item.plan.dev]);
                match item.plan.what {
                    What::Fan => fan_speed(old) != fan_speed(new),
                    What::Light => old.light != new.light,
                    What::Feature(desc) => old.get(desc.key) != new.get(desc.key),
                }
            };
            if changed || was_ok != now.ok {
                self.write(&now, item, None);
            }
        }
        result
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
            if row(&registries, &item.plan).is_none() {
                continue;
            }
            let fresh = ident(&names, &registries, &now.devs, &item.plan);
            let Some(fresh) = fresh.filter(|fresh| *fresh != item.ident) else {
                continue;
            };
            let moved = fresh.entity_id != item.ident.entity_id;
            if moved {
                self.dismiss(item);
            }
            let item = &mut now.items[i];
            item.ident = fresh;
            let button = item.plan.what.domain() == "button";
            if moved
                && button
                && let Some(last) = crate::button::restored(&self.hass, &item.ident.entity_id)
            {
                item.pressed = last;
            }
            if moved {
                self.serve(i, &now.items[i]);
            }
            self.write(&now, &now.items[i], None);
        }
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
}

/// An entity, as its component knows it: by the id it had when it was
/// handed over (one whose id changes is handed over again).
struct Entity {
    hub: Arc<Hub>,
    i: usize,
    id: EntityId,
}

impl Entity {
    /// What `of` makes of its device's feature now.
    fn value<T>(&self, of: impl FnOnce(&Item, Option<&Val>) -> T) -> T {
        let now = self.hub.now.lock();
        let item = &now.items[self.i];
        let value = match item.plan.what {
            What::Feature(desc) => now.devs[item.plan.dev].get(desc.key),
            What::Light | What::Fan => None,
        };
        of(item, value)
    }

    fn dev<T>(&self, of: impl FnOnce(&Dev) -> T) -> T {
        let now = self.hub.now.lock();
        of(&now.devs[now.items[self.i].plan.dev])
    }

    fn is_available(&self) -> bool {
        let now = self.hub.now.lock();
        let item = &now.items[self.i];
        let dev = &now.devs[item.plan.dev];
        now.ok
            && match item.plan.what {
                What::Fan => fan_speed(dev).is_some(),
                What::Light => dev.light.is_some(),
                What::Feature(desc) => !matches!(dev.get(desc.key), None | Some(Val::Gone)),
            }
    }

    async fn send(&self, command: Command) -> Result<(), Error> {
        let child = self.hub.now.lock().items[self.i].plan.dev.checked_sub(1);
        self.hub.conn.lock().await.run(child, command).await
    }

    /// A service call: the command, then a refresh in a moment.
    async fn call(&self, func: &str, command: Command) -> Result<(), ServiceError> {
        self.send(command).await.map_err(|e| raised(func, e))?;
        self.hub.refresh_soon.notify_one();
        Ok(())
    }

    fn set(&self, arg: Arg) -> Command {
        let key = match self.hub.now.lock().items[self.i].plan.what {
            What::Feature(desc) => desc.key,
            What::Fan => "fan",
            What::Light => "light",
        };
        Command::Set(key, arg)
    }
}

const FAN_FEATURES: u32 =
    crate::fan::feature::SET_SPEED | crate::fan::feature::TURN_OFF | crate::fan::feature::TURN_ON;

fn fan_speed(dev: &Dev) -> Option<u8> {
    match dev.get("fan") {
        Some(Val::Int(n)) => Some(*n as u8),
        _ => None,
    }
}

impl crate::fan::Fan for Entity {
    fn entity_id(&self) -> &EntityId {
        &self.id
    }
    fn available(&self) -> bool {
        self.is_available()
    }
    fn supported_features(&self) -> u32 {
        FAN_FEATURES
    }
    fn is_on(&self) -> bool {
        self.percentage().is_some()
    }
    fn speed_count(&self) -> u32 {
        4
    }
    fn percentage(&self) -> Option<u8> {
        self.dev(fan_speed).filter(|s| *s > 0).map(|s| s * 25)
    }
    fn turn_on(&self, percentage: Option<u8>, _preset_mode: Option<&str>) -> BoxFuture<'_> {
        let speed = percentage.unwrap_or(100).div_ceil(25);
        Box::pin(self.call("async_turn_on", self.set(Arg::Int(speed.into()))))
    }
    fn turn_off(&self) -> BoxFuture<'_> {
        Box::pin(self.call("async_turn_off", self.set(Arg::Int(0))))
    }
    fn set_percentage(&self, percentage: u8) -> BoxFuture<'_> {
        // HA wraps turn_on and turn_off in async_refresh_after, but
        // percentage changes leave the next poll to report the speed.
        let command = self.set(Arg::Int(percentage.div_ceil(25).into()));
        Box::pin(async move {
            self.send(command)
                .await
                .map_err(|e| ServiceError::Unknown(e.to_string()))
        })
    }
}

impl crate::switch::Switch for Entity {
    fn entity_id(&self) -> &EntityId {
        &self.id
    }

    fn available(&self) -> bool {
        self.is_available()
    }

    fn is_on(&self) -> bool {
        self.value(|_, v| v == Some(&Val::Bool(true)))
    }

    fn turn(&self, on: bool) -> BoxFuture<'_> {
        let func = if on {
            "async_turn_on"
        } else {
            "async_turn_off"
        };
        Box::pin(self.call(func, self.set(Arg::Bool(on))))
    }
}

impl crate::number::Number for Entity {
    fn entity_id(&self) -> &EntityId {
        &self.id
    }

    fn available(&self) -> bool {
        self.is_available()
    }

    fn max_value(&self) -> f64 {
        self.value(|item, _| {
            let max = item.fixed.as_ref().and_then(|f| f.get("max")?.as_f64());
            max.unwrap_or(crate::number::DEFAULT_MAX_VALUE)
        })
    }

    fn set_value(&self, value: f64) -> BoxFuture<'_> {
        Box::pin(self.call("async_set_native_value", self.set(Arg::Int(value as i64))))
    }
}

impl crate::select::Select for Entity {
    fn entity_id(&self) -> &EntityId {
        &self.id
    }

    fn available(&self) -> bool {
        self.is_available()
    }

    fn options(&self) -> Vec<String> {
        self.value(|item, _| {
            let options = item
                .fixed
                .as_ref()
                .and_then(|f| f.get("options")?.as_array());
            let options = options.into_iter().flatten();
            options
                .filter_map(|o| o.as_str().map(str::to_owned))
                .collect()
        })
    }

    fn current_option(&self) -> Option<String> {
        self.value(|_, v| match v {
            Some(Val::Choice(i, options)) => options.get(*i).cloned(),
            _ => None,
        })
    }

    fn select_option(&self, option: &str) -> BoxFuture<'_> {
        // By its place in the device's own list, which may have changed.
        let i = self.value(|_, v| match v {
            Some(Val::Choice(_, options)) => options.iter().position(|o| o == option),
            _ => None,
        });
        let command = self.set(Arg::Option(i.unwrap_or(usize::MAX)));
        Box::pin(self.call("async_select_option", command))
    }
}

impl crate::button::Button for Entity {
    fn entity_id(&self) -> &EntityId {
        &self.id
    }

    fn available(&self) -> bool {
        self.is_available()
    }

    fn press(&self, at: String, context: &ha_core::Context) -> BoxFuture<'_> {
        {
            // Under one lock, so a rename comes before or after both.
            let mut now = self.hub.now.lock();
            now.items[self.i].pressed = Some(at);
            if now.alive {
                self.hub
                    .write(&now, &now.items[self.i], Some(context.clone()));
            }
        }
        let command = self.set(Arg::Press);
        // HA lets the library's own error out here.
        Box::pin(async move {
            let sent = self.send(command).await;
            sent.map_err(|e| ServiceError::Unknown(e.to_string()))
        })
    }
}

/// `_async_extract_brightness_transition` and `async_turn_on` of HA's two
/// light entities.
fn turn_on(dev: &Dev, p: &Params) -> Vec<LightOp> {
    let Some(l) = &dev.light else {
        return Vec::new();
    };
    let brightness = p
        .brightness
        .map(|b| num::round_int(b as f64 * 100.0 / 255.0));
    let transition = p.transition.map(|t| (t * 1000.0) as i64);
    // A dimmer comes on only with a transition.
    let transition = transition.or((dev.kind == Kind::Dimmer).then_some(1));
    let mut ops = Vec::new();
    if let Some(effect) = p.effect.as_ref().filter(|_| l.effects.is_some()) {
        if effect == "Off" || effect == "off" {
            if l.effect.is_some() {
                ops.push(LightOp::Effect {
                    name: None,
                    brightness: None,
                });
            }
            let rest = Params {
                effect: None,
                ..p.clone()
            };
            if rest.is_empty() {
                return ops;
            }
        } else if l.effects.iter().flatten().any(|e| e == effect) {
            let name = Some(effect.clone());
            return vec![LightOp::Effect { name, brightness }];
        } else {
            tracing::error!("Invalid effect {effect} for {}", dev.model);
            return ops;
        }
    }
    let kelvin = p.color_temp_kelvin.zip(l.kelvin);
    if let Some((kelvin, (min, max))) = kelvin {
        let kelvin = kelvin.min(max).max(min);
        ops.push(LightOp::Kelvin {
            kelvin,
            brightness,
            transition,
        });
        if l.has_effects {
            return ops;
        }
    }
    ops.push(match p.hs_color {
        Some((hue, saturation)) => LightOp::Color {
            hue: hue as i64,
            saturation: saturation as i64,
            brightness,
            transition,
        },
        None => LightOp::On {
            brightness,
            transition,
        },
    });
    ops
}

impl light::Light for Entity {
    fn entity_id(&self) -> &EntityId {
        &self.id
    }

    fn capabilities(&self) -> Capabilities {
        self.dev(capabilities)
    }

    fn state(&self) -> LightState {
        self.dev(light_state)
    }

    fn available(&self) -> bool {
        self.is_available()
    }

    fn turn_on(&self, params: Params) -> BoxFuture<'_> {
        let ops = self.dev(|dev| turn_on(dev, &params));
        Box::pin(self.call("async_turn_on", Command::Light(ops)))
    }

    fn turn_off(&self, params: TurnOff) -> BoxFuture<'_> {
        let transition = params.transition.map(|t| (t * 1000.0) as i64);
        let ops = vec![LightOp::Off { transition }];
        Box::pin(self.call("async_turn_off", Command::Light(ops)))
    }
}
