//! A device's entities: which of its category's descriptions it has the
//! data points for (each platform's `async_discover_device`), what they
//! write, and how each component's services reach them (`entity.py`).

use super::actuators::{Action, Cover, Fan, Humidifier, Move, Vacuum};
use super::climate::{Climate, convert};
use super::light::Light;
use super::model::{Boolean, Dev, Enum, Status};
use super::sensor::{Binary, Event, Number, Sensor};
use super::table::{self, Row};
use super::{Device, Shared, no_dpcode};
use crate::climate::Temp;
use crate::context::Recent;
use crate::event::LastEvent;
use crate::light::{self, BoxFuture};
use crate::sensor::system_unit;
use ha_core::{Attributes, Context, EntityId, Hass, ServiceError};
use ha_registry::Entity;
use parking_lot::Mutex;
use serde_json::{Map, Value, json};
use smol_str::SmolStr;
use std::sync::Arc;

/// What an entity reads and writes.
pub(super) enum Body {
    Binary(Binary),
    Button(Arc<Boolean>),
    Climate(Arc<Climate>),
    Cover(Arc<Cover>),
    Event(Event),
    Fan(Arc<Fan>),
    Humidifier(Arc<Humidifier>),
    Light(Arc<Light>),
    Number(Arc<Number>),
    Select(Arc<Enum>),
    Sensor(Sensor),
    Switch(Arc<Boolean>),
    Vacuum(Arc<Vacuum>),
}

impl Body {
    /// `None` where the device lacks what the description needs.
    fn new(dev: &Dev, row: &Row, system: &'static str) -> Option<Self> {
        Some(match row.platform {
            "binary_sensor" => Body::Binary(Binary::new(dev, row)?),
            "button" => Body::Button(dev.boolean(&[row.key], true)?.into()),
            "climate" => Body::Climate(Climate::new(dev, row, system).into()),
            "cover" => Body::Cover(Cover::new(dev, row)?.into()),
            "event" => Body::Event(Event::new(dev, row)?),
            "fan" => Body::Fan(Fan::new(dev)?.into()),
            "humidifier" => Body::Humidifier(Humidifier::new(dev, row)?.into()),
            "light" => Body::Light(Light::new(dev, row)?.into()),
            "number" => Body::Number(Number::new(dev, row)?.into()),
            "select" => Body::Select(dev.enumeration(&[row.key], true)?.into()),
            "sensor" => Body::Sensor(Sensor::new(dev, row)?),
            "switch" => Body::Switch(dev.boolean(&[row.key], true)?.into()),
            "vacuum" => Body::Vacuum(Vacuum::new(dev).into()),
            _ => return None,
        })
    }

    /// The capability attributes: kept while unavailable, and stored in
    /// the registry row.
    pub fn capabilities(&self, system: &str) -> Attributes {
        let mut a = Attributes::new();
        match self {
            Body::Climate(x) => x.capabilities(system, &mut a),
            Body::Event(x) => {
                a.insert("event_types".into(), json!(x.types));
            }
            Body::Fan(x) => x.capabilities(&mut a),
            Body::Humidifier(x) => x.capabilities(&mut a),
            Body::Light(x) => {
                a = light::attributes(&x.capabilities, &x.state(&Status::default()), false);
            }
            Body::Number(x) => x.capabilities(&mut a),
            Body::Select(x) => {
                a.insert("options".into(), json!(x.range));
            }
            Body::Sensor(x) => x.capabilities(&mut a),
            Body::Vacuum(x) => x.capabilities(&mut a),
            Body::Binary(_) | Body::Button(_) | Body::Cover(_) | Body::Switch(_) => {}
        }
        a
    }

    pub fn features(&self) -> Option<u32> {
        Some(match self {
            Body::Climate(x) => x.features,
            Body::Cover(x) => x.features,
            Body::Fan(x) => x.features,
            Body::Humidifier(x) => x.features(),
            Body::Light(x) => x.capabilities.features,
            Body::Vacuum(x) => x.features,
            _ => return None,
        })
    }

    fn unit(&self) -> Option<&str> {
        match self {
            Body::Number(x) => x.unit.as_deref(),
            Body::Sensor(x) => x.unit.as_deref(),
            _ => None,
        }
    }

    /// Takes what a sensor's or number's row says of its unit.
    pub fn settle(&mut self, hass: &Hass, row: Option<&Entity>) {
        match self {
            Body::Sensor(x) => x.settle(hass, row),
            Body::Number(x) => {
                if let Some(x) = Arc::get_mut(x) {
                    x.settle(hass, row);
                }
            }
            _ => {}
        }
    }
}

/// An entity a device has, before it is registered.
pub(super) struct Plan {
    pub row: Row,
    pub body: Body,
}

impl Plan {
    pub fn unique_id(&self, dev: &Dev) -> String {
        format!("tuya.{}{}", dev.id, self.row.key)
    }

    pub fn device_class(&self) -> Option<&'static str> {
        match &self.body {
            Body::Number(x) => x.class,
            Body::Sensor(x) => x.class,
            _ => self.row.device_class(),
        }
    }

    pub fn unit(&self) -> Option<String> {
        self.body.unit().map(str::to_owned)
    }

    /// Its name after the device's. One that came from a device class goes
    /// with it.
    pub fn name(&self) -> Option<String> {
        let kept = self.row.translation_key.is_some()
            || self.row.device_class().is_none()
            || self.device_class().is_some();
        self.row.name.filter(|_| kept).map(table::Name::text)
    }
}

/// The entities of a device. Of two with the same unique id, HA refuses
/// the second.
pub(super) fn plans(dev: &Dev, system: &'static str) -> Vec<Plan> {
    let mut out: Vec<Plan> = Vec::new();
    for row in table::rows(&dev.category) {
        let again = |p: &Plan| p.row.platform == row.platform && p.row.key == row.key;
        if out.iter().any(again) {
            continue;
        }
        if let Some(body) = Body::new(dev, &row, system) {
            out.push(Plan { row, body });
        }
    }
    out
}

/// What an entity remembers: a button's last press, an event's last
/// occurrence.
enum Last {
    None,
    Press(Option<String>),
    Event(LastEvent),
}

/// One entity: its id and friendly name as the registry had them at
/// set-up, and what its description reads.
pub(super) struct Ent {
    shared: Arc<Shared>,
    pub device: Arc<Device>,
    entity_id: EntityId,
    friendly: String,
    class: Option<SmolStr>,
    icon: Option<SmolStr>,
    body: Body,
    last: Mutex<Last>,
    /// The last service call's, for the changes it brings.
    recent: Mutex<Recent>,
}

/// The codes a push reported, with their timestamps if it gave them.
pub(super) type Updated = Vec<(SmolStr, Option<i64>)>;

fn on_off(on: Option<bool>) -> Option<String> {
    on.map(|on| if on { "on" } else { "off" }.to_owned())
}

impl Ent {
    pub fn new(
        shared: Arc<Shared>,
        device: Arc<Device>,
        plan: Plan,
        (entity_id, friendly): (EntityId, String),
        row: Option<&Entity>,
    ) -> Self {
        let hass = &shared.hass;
        let last = match &plan.body {
            Body::Button(_) => Last::Press(crate::button::restore(hass, &entity_id)),
            Body::Event(_) => Last::Event(LastEvent::register(hass, &entity_id)),
            _ => Last::None,
        };
        let users = |v: Option<&String>| v.map(SmolStr::new);
        let class = plan.device_class().map(SmolStr::new_static);
        let icon = plan.row.get('i').map(SmolStr::new_static);
        Self {
            class: users(row.and_then(|r| r.device_class.as_ref())).or(class),
            icon: users(row.and_then(|r| r.icon.as_ref())).or(icon),
            shared,
            device,
            entity_id,
            friendly,
            body: plan.body,
            last: Mutex::new(last),
            recent: Mutex::default(),
        }
    }

    /// `_process_device_update`: a push that lacks an entity's code leaves
    /// its state unwritten, for the platforms that look. Whether to write.
    pub fn takes(&self, updated: &Updated) -> bool {
        let code = match &self.body {
            Body::Binary(x) => x.code(),
            Body::Event(x) => x.code(),
            Body::Number(x) => x.code(),
            Body::Select(x) => x.code,
            Body::Sensor(x) => x.code(),
            Body::Switch(x) => x.code,
            _ => return true,
        };
        let reports = || updated.iter().filter(|(c, _)| c == code);
        if reports().next().is_none() {
            return false;
        }
        // Reported twice in a message, a code has the later one's time.
        let at = reports().rev().find_map(|(_, at)| *at);
        let live = self.device.live.lock();
        match (&self.body, &mut *self.last.lock()) {
            (Body::Sensor(x), _) => x.counts(&live.status, at),
            (Body::Event(x), Last::Event(last)) => match x.read(&live.status) {
                Some((kind, a)) => last.trigger(&self.shared.hass, &x.types, &kind, a),
                None => false,
            },
            _ => true,
        }
    }

    /// The state (`None` is unknown) and the attributes only written while
    /// available.
    fn compute(&self, s: &Status, system: &str, a: &mut Attributes) -> Option<String> {
        match &self.body {
            Body::Binary(x) => on_off(x.read(s)),
            Body::Button(_) => match &*self.last.lock() {
                Last::Press(at) => at.clone(),
                _ => None,
            },
            Body::Climate(x) => {
                x.attributes(s, system, a);
                x.hvac_mode(s).map(str::to_owned)
            }
            Body::Cover(x) => {
                x.attributes(s, a);
                let closed = x.is_closed(s)?;
                Some(if closed { "closed" } else { "open" }.to_owned())
            }
            Body::Event(_) => match &*self.last.lock() {
                Last::Event(last) => {
                    last.attributes(a);
                    Some(last.state())
                }
                _ => None,
            },
            Body::Fan(x) => {
                x.attributes(s, a);
                on_off(x.is_on(s))
            }
            Body::Humidifier(x) => {
                x.attributes(s, a);
                on_off(x.is_on(s))
            }
            Body::Light(x) => {
                a.extend(light::attributes(&x.capabilities, &x.state(s), true));
                on_off(x.switch.read(s))
            }
            Body::Number(x) => x.state(s),
            Body::Select(x) => x.read(s).map(str::to_owned),
            Body::Sensor(x) => x.state(s),
            Body::Switch(x) => on_off(x.read(s)),
            Body::Vacuum(x) => {
                x.attributes(s, a);
                x.activity(s).map(str::to_owned)
            }
        }
    }

    pub fn write(&self) {
        let hass = &self.shared.hass;
        let context = self.recent.lock().get(hass.clock());
        let system = system_unit(hass);
        let mut a;
        let state = {
            let live = self.device.live.lock();
            a = match &self.body {
                // Its state's attributes have them.
                Body::Light(_) if live.online => Map::new(),
                body => body.capabilities(system),
            };
            match live.online {
                true => self
                    .compute(&live.status, system, &mut a)
                    .unwrap_or_else(|| "unknown".into()),
                false => "unavailable".into(),
            }
        };
        if let Some(unit) = self.body.unit() {
            a.insert("unit_of_measurement".into(), json!(unit));
        }
        if let Some(class) = &self.class {
            a.insert("device_class".into(), json!(class));
        }
        if let Some(icon) = &self.icon {
            a.insert("icon".into(), json!(icon));
        }
        a.insert("friendly_name".into(), json!(self.friendly));
        if let Some(features) = self.body.features() {
            a.insert("supported_features".into(), json!(features));
        }
        if *self.shared.alive.lock() {
            tracing::debug!("tuya: {} = {state}", self.entity_id);
            hass.set_state_with_context(self.entity_id.clone(), state, a, context);
        }
    }

    /// `_async_send_commands`. A value the device doesn't take is Python's
    /// `ValueError`.
    fn send(&self, commands: Result<Vec<Value>, String>) -> BoxFuture<'_> {
        Box::pin(async move {
            let commands = commands.map_err(ServiceError::Unknown)?;
            if commands.is_empty() {
                return Ok(());
            }
            self.shared
                .send(&self.device.id, Value::Array(commands))
                .await
        })
    }

    fn with<T>(&self, read: impl FnOnce(&Status) -> T) -> T {
        read(&self.device.live.lock().status)
    }
}

/// Hands an entity to its component, for its services.
pub(super) fn add(components: &crate::components::Components, ent: &Arc<Ent>) {
    macro_rules! on {
        ($x:ident) => {
            Arc::new(On {
                ent: ent.clone(),
                x: $x.clone(),
            })
        };
    }
    match &ent.body {
        Body::Binary(_) | Body::Event(_) | Body::Sensor(_) => {}
        Body::Button(x) => components.buttons().add(on!(x)),
        Body::Climate(x) => components.climates().add(on!(x)),
        Body::Cover(x) => components.covers().add(on!(x)),
        Body::Fan(x) => components.fans().add(on!(x)),
        Body::Humidifier(x) => components.humidifiers().add(on!(x)),
        Body::Light(x) => components.lights().add(on!(x)),
        Body::Number(x) => components.numbers().add(on!(x)),
        Body::Select(x) => components.selects().add(on!(x)),
        Body::Switch(x) => components.switches().add(on!(x)),
        Body::Vacuum(x) => components.vacuums().add(on!(x)),
    }
}

/// An entity as its component sees it.
struct On<X> {
    ent: Arc<Ent>,
    x: Arc<X>,
}

macro_rules! entity {
    () => {
        fn entity_id(&self) -> &EntityId {
            &self.ent.entity_id
        }
        fn available(&self) -> bool {
            self.ent.device.live.lock().online
        }
    };
}

macro_rules! controlled {
    () => {
        entity!();
        fn set_context(&self, clock: &ha_core::Clock, context: &Context) {
            *self.ent.recent.lock() = Recent::new(clock, context.clone());
        }
    };
}

impl crate::switch::Switch for On<Boolean> {
    controlled!();
    fn is_on(&self) -> bool {
        self.ent.with(|s| self.x.read(s)) == Some(true)
    }
    fn turn(&self, on: bool) -> BoxFuture<'_> {
        self.ent.send(Ok(vec![self.x.command(on)]))
    }
}

impl crate::button::Button for On<Boolean> {
    entity!();
    fn press(&self, at: String, context: &Context) -> BoxFuture<'_> {
        *self.ent.last.lock() = Last::Press(Some(at));
        let hass = &self.ent.shared.hass;
        *self.ent.recent.lock() = Recent::new(hass.clock(), context.clone());
        self.ent.write();
        self.ent.send(Ok(vec![self.x.command(true)]))
    }
}

impl crate::select::Select for On<Enum> {
    controlled!();
    fn options(&self) -> Vec<String> {
        self.x.range.iter().map(SmolStr::to_string).collect()
    }
    fn current_option(&self) -> Option<String> {
        self.ent.with(|s| self.x.read(s).map(str::to_owned))
    }
    fn select_option(&self, option: &str) -> BoxFuture<'_> {
        self.ent.send(self.x.command(option).map(|c| vec![c]))
    }
}

impl crate::number::Number for On<Number> {
    controlled!();
    fn min_value(&self) -> f64 {
        self.x.bounds().0
    }
    fn max_value(&self) -> f64 {
        self.x.bounds().1
    }
    fn step(&self) -> f64 {
        self.x.step()
    }
    fn set_value(&self, value: f64) -> BoxFuture<'_> {
        self.ent.send(self.x.set(value))
    }
}

impl crate::light::Light for On<Light> {
    controlled!();
    fn capabilities(&self) -> light::Capabilities {
        self.x.capabilities.clone()
    }
    fn state(&self) -> light::LightState {
        self.ent.with(|s| self.x.state(s))
    }
    fn turn_on(&self, params: light::Params) -> BoxFuture<'_> {
        self.ent.send(self.ent.with(|s| self.x.turn_on(&params, s)))
    }
    fn turn_off(&self, _params: light::TurnOff) -> BoxFuture<'_> {
        self.ent.send(Ok(vec![self.x.switch.command(false)]))
    }
}

impl crate::cover::Cover for On<Cover> {
    controlled!();
    fn supported_features(&self) -> u32 {
        self.x.features
    }
    fn is_closed(&self) -> Option<bool> {
        self.ent.with(|s| self.x.is_closed(s))
    }
    fn current_position(&self) -> Option<u8> {
        self.ent.with(|s| self.x.position(s))
    }
    fn current_tilt_position(&self) -> Option<u8> {
        self.ent.with(|s| self.x.tilt(s))
    }
    fn open_cover(&self) -> BoxFuture<'_> {
        self.ent.send(self.ent.with(|s| self.x.go(Move::Open, s)))
    }
    fn close_cover(&self) -> BoxFuture<'_> {
        self.ent.send(self.ent.with(|s| self.x.go(Move::Close, s)))
    }
    fn stop_cover(&self) -> BoxFuture<'_> {
        self.ent.send(self.ent.with(|s| self.x.go(Move::Stop, s)))
    }
    fn set_cover_position(&self, position: u8) -> BoxFuture<'_> {
        self.ent
            .send(self.ent.with(|s| self.x.set_position(position, s)))
    }
    fn set_cover_tilt_position(&self, position: u8) -> BoxFuture<'_> {
        self.ent
            .send(self.ent.with(|s| self.x.set_tilt(position, s)))
    }
}

impl crate::fan::Fan for On<Fan> {
    controlled!();
    fn supported_features(&self) -> u32 {
        self.x.features
    }
    fn is_on(&self) -> bool {
        self.ent.with(|s| self.x.is_on(s)) == Some(true)
    }
    fn percentage(&self) -> Option<u8> {
        self.ent.with(|s| self.x.percentage(s))
    }
    fn speed_count(&self) -> u32 {
        self.x.speed_count()
    }
    fn preset_modes(&self) -> Vec<String> {
        self.x.modes()
    }
    fn turn_on(&self, percentage: Option<u8>, preset_mode: Option<&str>) -> BoxFuture<'_> {
        self.ent.send(self.x.turn_on(percentage, preset_mode))
    }
    fn turn_off(&self) -> BoxFuture<'_> {
        self.ent.send(Ok(self.x.turn(false)))
    }
    fn set_percentage(&self, percentage: u8) -> BoxFuture<'_> {
        self.ent.send(self.x.set_percentage(percentage))
    }
    fn set_preset_mode(&self, preset_mode: &str) -> BoxFuture<'_> {
        self.ent.send(self.x.set_mode(preset_mode))
    }
    fn oscillate(&self, oscillating: bool) -> BoxFuture<'_> {
        self.ent.send(Ok(self.x.oscillate(oscillating)))
    }
    fn set_direction(&self, direction: &str) -> BoxFuture<'_> {
        self.ent.send(self.x.set_direction(direction))
    }
}

impl On<Humidifier> {
    /// `ActionDPCodeNotFoundError`: the device has no function for this.
    fn refused(&self, target: bool) -> BoxFuture<'_> {
        let (expected, available) = self.x.missing(target);
        let e = no_dpcode(&expected, available);
        Box::pin(async move { Err(e) })
    }
}

impl crate::humidifier::Humidifier for On<Humidifier> {
    controlled!();
    fn supported_features(&self) -> u32 {
        self.x.features()
    }
    fn is_on(&self) -> bool {
        self.ent.with(|s| self.x.is_on(s)) == Some(true)
    }
    fn min_humidity(&self) -> Temp {
        Temp::Int(self.x.bounds().0)
    }
    fn max_humidity(&self) -> Temp {
        Temp::Int(self.x.bounds().1)
    }
    fn turn(&self, on: bool) -> BoxFuture<'_> {
        match self.x.turn(on) {
            Some(commands) => self.ent.send(Ok(commands)),
            None => self.refused(false),
        }
    }
    fn set_humidity(&self, humidity: i64) -> BoxFuture<'_> {
        match self.x.set_humidity(humidity) {
            Some(commands) => self.ent.send(commands),
            None => self.refused(true),
        }
    }
    fn set_mode(&self, mode: &str) -> BoxFuture<'_> {
        self.ent.send(self.x.set_mode(mode))
    }
}

impl crate::vacuum::Vacuum for On<Vacuum> {
    controlled!();
    fn supported_features(&self) -> u32 {
        self.x.features
    }
    fn start(&self) -> BoxFuture<'_> {
        self.ent.send(Ok(self.x.act(Action::Start)))
    }
    fn pause(&self) -> BoxFuture<'_> {
        self.ent.send(Ok(self.x.act(Action::Pause)))
    }
    fn stop(&self) -> BoxFuture<'_> {
        self.ent.send(Ok(self.x.act(Action::Stop)))
    }
    fn return_to_base(&self) -> BoxFuture<'_> {
        self.ent.send(Ok(self.x.act(Action::Home)))
    }
    fn locate(&self) -> BoxFuture<'_> {
        self.ent.send(Ok(self.x.act(Action::Locate)))
    }
    fn set_fan_speed(&self, speed: &str) -> BoxFuture<'_> {
        self.ent.send(self.x.set_speed(speed))
    }
    fn send_command(&self, command: &str, params: Option<Value>) -> BoxFuture<'_> {
        let value = match &params {
            None | Some(Value::Null) => None,
            Some(Value::Array(list)) => list.first(),
            Some(Value::Object(map)) if map.is_empty() => None,
            Some(_) => {
                let e = "Params must be a list for Tuya vacuum commands";
                return self.ent.send(Err(e.into()));
            }
        };
        self.ent.send(match value {
            Some(value) => Ok(vec![json!({"code": command, "value": value})]),
            None => Err("Params cannot be omitted for Tuya vacuum commands".into()),
        })
    }
}

impl crate::climate::Climate for On<Climate> {
    controlled!();
    fn supported_features(&self) -> u32 {
        self.x.features
    }
    fn hvac_mode(&self) -> Option<String> {
        self.ent.with(|s| self.x.hvac_mode(s)).map(str::to_owned)
    }
    fn hvac_modes(&self) -> &[&'static str] {
        &self.x.hvac_modes
    }
    fn fan_modes_vec(&self) -> Vec<String> {
        self.x.fan_modes()
    }
    fn preset_modes_vec(&self) -> Vec<String> {
        self.x.presets.clone()
    }
    fn swing_modes_vec(&self) -> Vec<String> {
        self.x.swing_modes()
    }
    fn native_temperature(&self, value: f64) -> f64 {
        convert(
            value,
            Some(system_unit(&self.ent.shared.hass)),
            Some(self.x.unit),
        )
    }
    fn temp_bounds(&self) -> (Temp, Temp) {
        self.x.temp_bounds()
    }
    fn humidity_bounds(&self) -> (Temp, Temp) {
        let (min, max) = self.x.humidity_bounds();
        (Temp::Int(min), Temp::Int(max))
    }
    fn set_hvac_mode(&self, mode: &str) -> BoxFuture<'_> {
        self.ent.send(self.x.set_hvac_mode(mode))
    }
    fn set_fan_mode(&self, mode: &str) -> BoxFuture<'_> {
        self.ent.send(self.x.set_fan(mode))
    }
    fn set_preset_mode(&self, mode: &str) -> BoxFuture<'_> {
        self.ent.send(self.x.set_preset(mode))
    }
    fn set_humidity(&self, humidity: i64) -> BoxFuture<'_> {
        self.ent.send(self.x.set_humidity(humidity))
    }
    fn set_swing_mode(&self, mode: &str) -> BoxFuture<'_> {
        self.ent.send(Ok(self.x.set_swing(mode)))
    }
    fn set_temperature(&self, args: crate::climate::SetTemperature) -> BoxFuture<'_> {
        // Without one, `kwargs["temperature"]` is a `KeyError`.
        let value = args.temperature.ok_or_else(|| "'temperature'".to_owned());
        self.ent.send(value.and_then(|v| self.x.set_temperature(v)))
    }
    fn turn_on(&self) -> BoxFuture<'_> {
        self.ent.send(Ok(self.x.turn(true)))
    }
    fn turn_off(&self) -> BoxFuture<'_> {
        self.ent.send(Ok(self.x.turn(false)))
    }
}
