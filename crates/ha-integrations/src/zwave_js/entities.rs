//! HA components/zwave_js/{discovery,entity,helpers,switch,button,number,select,lock,fan,light}.py.
use super::color::{self, Color};
use super::cover::{self, Motor};
use super::{EntityCallParams, Entry, OFFLINE, Result};
use crate::plugin::protocol::{DeviceUpsertParams, EntityUpsertParams};
use serde_json::{Value, json};
use std::collections::HashMap;

enum Kind {
    Notification(super::notification::Notification),
    Thermostat(Box<super::thermostat::Thermostat>),
    Sensor(super::sensor::Sensor),
    Switch,
    Siren { volume: bool },
    Volume(f64),
    Tone(Vec<(i64, String)>),
    Motor(Box<Motor>),
    Barrier,
    Level(Level),
    Valve,
    Lock,
    DoorLock,
    Select(Vec<(i64, String)>),
    Button,
}

struct Level {
    color: Option<Box<Color>>,
    fan: bool,
    transition: bool,
    reported: Option<u8>,
    restore: Option<u64>,
}

impl Level {
    fn set(&self, call: &EntityCallParams) -> Option<u8> {
        let field = if self.fan { "percentage" } else { "brightness" };
        match call.service.as_str() {
            "turn_off" => return Some(0),
            "turn_on" if !call.data.contains_key(field) => return Some(255),
            "turn_on" => (),
            "set_percentage" if self.fan => (),
            _ => return None,
        }
        let n = u16::try_from(call.data.get(field)?.as_u64()?).ok()?;
        match (self.fan, n) {
            (_, 0) => Some(0),
            (true, 1..=100) => Some((n * 99).div_ceil(100) as u8),
            (false, 1..=255) => Some(((n * 99 + 127) / 255).max(1) as u8),
            _ => None,
        }
    }
}

struct Control {
    primary: Value,
    kind: Kind,
    uid: String,
    target: Option<Value>,
    present: bool,
    writable: bool,
    sleeping: bool,
}
pub(super) struct Nodes<'a> {
    entry: &'a Entry,
    home: u32,
    controls: HashMap<u16, Vec<Control>>,
}
pub(super) fn endpoint(v: &Value) -> Option<u8> {
    u8::try_from(
        v.get("endpoint")
            .filter(|e| !e.is_null())
            .map_or(Some(0), Value::as_u64)?,
    )
    .ok()
}
impl<'a> Nodes<'a> {
    pub fn new(home: u32, entry: &'a Entry) -> Self {
        Self {
            home,
            entry,
            controls: HashMap::new(),
        }
    }
    fn remove(&mut self, id: u16) {
        for entity in self.controls.remove(&id).into_iter().flatten() {
            self.entry.store.remove_entity(&self.entry.id, &entity.uid);
        }
        self.entry
            .store
            .remove_device(&self.entry.id, &format!("{}-{id}", self.home));
    }
    pub fn add(&mut self, node: Value) -> Result<()> {
        let id = node["nodeId"]
            .as_u64()
            .and_then(|i| u16::try_from(i).ok())
            .ok_or(OFFLINE)?;
        if node["ready"] != true {
            return Ok(());
        }
        let Some(values) = node["values"].as_array() else {
            return Ok(());
        };
        let identifier = format!("{}-{id}", self.home);
        let name = node["name"]
            .as_str()
            .filter(|s| !s.is_empty())
            .or_else(|| {
                node["deviceConfig"]["description"]
                    .as_str()
                    .filter(|s| !s.is_empty())
            })
            .map_or_else(|| format!("Node {id}"), str::to_owned);
        self.entry
            .store
            .upsert_device(DeviceUpsertParams {
                entry_id: self.entry.id.clone(),
                identifier: identifier.clone(),
                name: Some(name),
                manufacturer: node["deviceConfig"]["manufacturer"]
                    .as_str()
                    .map(str::to_owned),
                model: node["deviceConfig"]["label"].as_str().map(str::to_owned),
                model_id: None,
                connections: vec![],
                sw_version: node["firmwareVersion"].as_str().map(str::to_owned),
                suggested_area: node["location"].as_str().map(str::to_owned),
            })
            .map_err(|_| OFFLINE)?;
        let mut controls = Vec::new();
        for v in values {
            // Door Lock exposes both a lock and a mode selector.
            let lock = door_mode(v).then(|| {
                (
                    Kind::DoorLock,
                    EntityUpsertParams {
                        domain: "lock".into(),
                        name: endpoint_name(values, v, ""),
                        ..Default::default()
                    },
                )
            });
            let notifications = super::notification::discover(values, v)
                .into_iter()
                .map(|(n, p, source)| (Kind::Notification(n), p, source));
            for (kind, mut params, source) in lock
                .into_iter()
                .chain(discover(&node, values, v))
                .map(|(k, p)| (k, p, v))
                .chain(notifications)
            {
                let ep = endpoint(v).ok_or(OFFLINE)?;
                let cc = &v["commandClass"];
                let prop = |x: &Value| x.as_str().map_or_else(|| x.to_string(), str::to_owned);
                let mut uid = format!(
                    "{}:{}.{id}-{cc}-{ep}-{}",
                    params.domain,
                    self.home,
                    prop(&v["property"])
                );
                if !v["propertyKey"].is_null() {
                    uid.push('-');
                    uid.push_str(&prop(&v["propertyKey"]));
                }
                if let Kind::Notification(n) = &kind
                    && let Some(code) = n.suffix()
                {
                    use std::fmt::Write;
                    write!(uid, ".{code}").unwrap();
                }
                let target = if matches!(
                    kind,
                    Kind::Sensor(_) | Kind::Thermostat(_) | Kind::Notification(_)
                ) {
                    None
                } else if door_mode(v)
                    || matches!(
                        kind,
                        Kind::Switch | Kind::Level(_) | Kind::Motor(_) | Kind::Barrier
                    )
                    || (matches!(kind, Kind::Valve) && v["metadata"]["writeable"] != true)
                {
                    let property = if matches!(kind, Kind::Barrier) {
                        "targetState"
                    } else if door_mode(v) {
                        "targetMode"
                    } else {
                        "targetValue"
                    };
                    values.iter().find(|x| {
                        x["commandClass"] == *cc
                            && x["property"] == property
                            && endpoint(x) == Some(ep)
                            && x["propertyKey"] == v["propertyKey"]
                    })
                } else {
                    Some(v)
                };
                params.unique_id = uid.clone();
                params.entry_id = self.entry.id.clone();
                params.device_identifier = Some(identifier.clone());
                let defaults = match &kind {
                    Kind::Notification(n) => n.defaults(&params),
                    Kind::Sensor(sensor) => sensor.defaults(&params),
                    Kind::Thermostat(_) => crate::plugin::entities::DiscoveryDefaults {
                        climate_precision: Some(crate::climate::Precision::Tenths),
                        ..Default::default()
                    },
                    _ => Default::default(),
                };
                self.entry
                    .store
                    .upsert_with_defaults(params, defaults)
                    .map_err(|_| OFFLINE)?;
                let control = Control {
                    uid,
                    kind,
                    primary: value_id(source),
                    target: target.map(value_id),
                    writable: target.is_none_or(|x| x["metadata"]["writeable"] != false),
                    present: true,
                    sleeping: node["status"] == 1,
                };
                publish(self.entry, &control, &source["value"])?;
                controls.push(control);
            }
        }
        // A repeated ready event can omit values during an interview.
        // Keep their registry identity until the controller removes the node.
        for mut old in self.controls.remove(&id).into_iter().flatten() {
            if !controls.iter().any(|c| c.uid == old.uid) {
                old.present = false;
                if let Kind::Motor(motor) = &mut old.kind {
                    motor.unavailable();
                }
                publish(self.entry, &old, &Value::Null)?;
                controls.push(old);
            }
        }
        self.controls.insert(id, controls);
        Ok(())
    }
    pub fn reconcile(&self, present: &std::collections::HashSet<u16>) {
        let components = self.entry.store.components();
        let Some(registry) = components.registry() else {
            return;
        };
        for device in &registry.snapshot().devices {
            if !device.config_entries.contains(&self.entry.id) {
                continue;
            }
            let mut stale = false;
            for identifier in &device.identifiers {
                if identifier[0] != super::DOMAIN {
                    continue;
                }
                let Some(id) = identifier[1].as_str() else {
                    continue;
                };
                if id.starts_with("provision_") {
                    stale = false;
                    break;
                }
                if let Some((home, node)) = id.split_once('-')
                    && home.parse() == Ok(self.home)
                    && let Ok(node) = node.parse::<u16>()
                {
                    if present.contains(&node) {
                        stale = false;
                        break;
                    }
                    stale = true;
                }
            }
            if stale {
                registry.remove_device_entry(&device.id, &self.entry.id)
            }
        }
    }
    pub fn status(&mut self, node: u16, sleeping: bool) {
        for c in self.controls.get_mut(&node).into_iter().flatten() {
            c.sleeping = sleeping;
        }
    }
    pub fn event(&mut self, mut msg: Value) -> Result<()> {
        if msg["type"] != "event" {
            return Ok(());
        }
        let e = &mut msg["event"];
        match (e["source"].as_str(), e["event"].as_str()) {
            (Some("driver"), Some("driver ready")) => return Err(OFFLINE),
            (Some("controller"), Some("node added")) => return self.add(e["node"].take()),
            (Some("controller"), Some("node removed")) => {
                if let Some(id) = e["node"]["nodeId"]
                    .as_u64()
                    .and_then(|n| u16::try_from(n).ok())
                {
                    self.remove(id)
                }
            }
            (Some("node"), Some("ready")) => return self.add(e["nodeState"].take()),
            (Some("node"), Some("value updated" | "value added" | "value removed")) => {
                let args = &e["args"];
                let id = e["nodeId"]
                    .as_u64()
                    .and_then(|n| u16::try_from(n).ok())
                    .ok_or(OFFLINE)?;
                let present = e["event"] != "value removed";
                let value = if present {
                    args.get("newValue").unwrap_or(&args["value"])
                } else {
                    &Value::Null
                };
                for c in self.controls.get_mut(&id).into_iter().flatten() {
                    if let Kind::Thermostat(t) = &mut c.kind {
                        if t.report(args, value, present) {
                            if endpoint(&c.primary) == endpoint(args)
                                && same_property(&c.primary, args)
                            {
                                c.present = present;
                            }
                            publish(self.entry, c, value)?;
                        }
                        continue;
                    }
                    if endpoint(&c.primary) != endpoint(args) {
                        continue;
                    }
                    let primary = same_property(&c.primary, args);
                    if let Kind::Motor(motor) = &mut c.kind {
                        if motor.tilt_report(args, value) && !primary && c.present {
                            motor.publish(self.entry, &c.uid)?;
                        }
                        if c.present && c.target.as_ref().is_some_and(|t| same_property(t, args)) {
                            motor.report(true, value);
                            motor.publish(self.entry, &c.uid)?;
                        }
                    }
                    if let Kind::Level(level) = &mut c.kind
                        && let Some(color) = &mut level.color
                        && color.report(args, value)
                        && !primary
                        && c.present
                    {
                        publish_level(self.entry, c, false)?;
                    }
                    if primary {
                        c.present = present;
                        if let Kind::Motor(motor) = &mut c.kind {
                            if c.present {
                                motor.report(false, value);
                            } else {
                                motor.unavailable();
                            }
                        }
                        if let Kind::Level(level) = &mut c.kind {
                            level.reported = reported(value);
                            level.restore = None;
                        }
                        publish(self.entry, c, value)?;
                    }
                }
            }
            _ => (),
        }
        Ok(())
    }
    /// Apply motion or restore-previous-level feedback only to the matching
    /// command. A newer command or re-interview supersedes the old one.
    pub fn completed(&mut self, node: u16, seq: u64, status: Option<u64>) -> Result<()> {
        for c in self.controls.get_mut(&node).into_iter().flatten() {
            if c.present
                && let Kind::Motor(motor) = &mut c.kind
                && motor.completed(seq, status)
            {
                motor.publish(self.entry, &c.uid)?;
                break;
            }
            if c.present
                && let Kind::Level(level) = &mut c.kind
                && level.restore == Some(seq)
            {
                level.restore = None;
                publish_level(self.entry, c, true)?;
                break;
            }
        }
        Ok(())
    }

    #[cfg(test)]
    pub fn command(&mut self, call: EntityCallParams) -> Option<Command> {
        self.prepare(call, 1)
    }

    pub fn prepare(&mut self, call: EntityCallParams, seq: u64) -> Option<Command> {
        let (node, s) = self.controls.iter_mut().find_map(|(&node, controls)| {
            controls
                .iter_mut()
                .find(|c| {
                    c.uid == call.unique_id
                        && c.present
                        && (c.writable || matches!(c.kind, Kind::Motor(_)))
                })
                .map(|c| (node, c))
        })?;
        if let Kind::Level(level) = &mut s.kind {
            if matches!(call.service.as_str(), "colors_on" | "colors_off") {
                return match &mut level.color {
                    Some(color) => color.prepare(&call, node, !s.sleeping),
                    None => Some(Command::Noop),
                };
            }
            if s.primary["commandClass"] == 51 {
                return Some(Command::Noop);
            }
        }
        if let Kind::Thermostat(t) = &mut s.kind {
            let us = self.entry.store.components().hass().config().unit_system_v2 == "us_customary";
            return t.prepare(&call, node, !s.sleeping, us);
        }
        if let Kind::Motor(motor) = &mut s.kind {
            let (key, value) =
                motor.prepare(&call, seq, s.target.as_ref().filter(|_| s.writable))?;
            return Some(Command::Set {
                node,
                wait: !s.sleeping,
                request: json!({"command":"node.set_value","nodeId":node,"valueId":key,"value":value}),
            });
        }
        let value = match (&s.kind, call.service.as_str()) {
            (Kind::Barrier, "open_cover") => json!(255),
            (Kind::Barrier, "close_cover") => json!(0),
            (Kind::Level(level), _) if s.primary["commandClass"] == 37 => {
                json!(level.set(&call)? > 0)
            }
            (Kind::Level(level), _) => json!(level.set(&call)?),
            (Kind::DoorLock, "lock") => json!(255),
            (Kind::DoorLock, "unlock") => json!(0),
            (Kind::Lock, "lock") => Value::Bool(true),
            (Kind::Lock, "unlock") => Value::Bool(false),
            (Kind::Switch, "turn_on") | (Kind::Button, "press") => Value::Bool(true),
            (Kind::Switch, "turn_off") => Value::Bool(false),
            (Kind::Siren { .. }, "turn_off") => json!(0),
            (Kind::Siren { .. }, "turn_on") => call.data.get("tone").cloned().unwrap_or(json!(255)),
            (Kind::Volume(scale), "set_value") => json!(crate::num::round_int(
                call.data.get("value")?.as_f64()? * scale
            )),
            (Kind::Valve, "set_value") => json!(call.data.get("value")?.as_f64()?),
            (Kind::Select(options) | Kind::Tone(options), "select_option") => {
                let option = call.data.get("option")?.as_str()?;
                json!(options.iter().find(|(_, name)| name == option)?.0)
            }
            _ => return None,
        };
        let Some(key) = s.target.as_ref() else {
            return matches!(s.kind, Kind::Switch | Kind::DoorLock | Kind::Level(_))
                .then_some(Command::Noop);
        };
        let mut request =
            json!({"command":"node.set_value","nodeId":node,"valueId":key,"value":value});
        if let Kind::Siren { volume } = &s.kind
            && let Some(v) = call.data.get("volume_level")
        {
            if !volume {
                return None;
            }
            request["options"] = json!({"volume":crate::num::round_int(v.as_f64()?*100.)});
        }
        if let Kind::Level(level) = &mut s.kind {
            level.restore = (value == 255).then_some(seq);
            if level.transition {
                request["options"] = color::duration(&call);
            }
        }
        Some(Command::Set {
            node,
            wait: !s.sleeping,
            request,
        })
    }
}

pub(super) enum Command {
    Noop,
    Set {
        node: u16,
        wait: bool,
        request: Value,
    },
}

pub(super) fn value_id(v: &Value) -> Value {
    Value::Object(
        ["commandClass", "endpoint", "property", "propertyKey"]
            .into_iter()
            .filter(|k| !v[*k].is_null())
            .map(|k| (k.into(), v[k].clone()))
            .collect(),
    )
}

pub(super) fn same_property(a: &Value, b: &Value) -> bool {
    ["commandClass", "property", "propertyKey"]
        .iter()
        .all(|k| a[*k] == b[*k])
}

fn reported(value: &Value) -> Option<u8> {
    value.as_u64().filter(|n| *n <= 99).map(|n| n as u8)
}

fn multilevel(
    node: &Value,
    values: &[Value],
    v: &Value,
    ep: u8,
    params: &mut EntityUpsertParams,
) -> Option<(&'static str, Kind)> {
    use crate::fan::feature;
    let class = |field: &str, label: &str| {
        let matches = |v: &Value| v["deviceClass"][field]["label"] == label;
        matches(node)
            || node["endpoints"]
                .as_array()
                .is_some_and(|eps| eps.iter().any(|e| e["index"] == ep && matches(e)))
    };
    let target = values.iter().find(|x| {
        x["commandClass"] == 38
            && x["property"] == "targetValue"
            && endpoint(x) == Some(ep)
            && x["propertyKey"] == v["propertyKey"]
    });
    let switch = class("generic", "Multilevel Switch");
    if switch
        && [
            "Motor Control Class A",
            "Motor Control Class B",
            "Motor Control Class C",
            "Multiposition Motor",
        ]
        .iter()
        .any(|label| class("specific", label))
    {
        return Some((
            "cover",
            Kind::Motor(Box::new(Motor::new(values, v, params)?)),
        ));
    }
    let fan = switch
        && class("specific", "Fan Switch")
        && target.is_some_and(|x| x["metadata"]["type"] == "number");
    if !fan && class("generic", "Thermostat") {
        let meta = &v["metadata"];
        params.min_value = Some(meta["min"].as_f64().unwrap_or(0.0));
        params.max_value = Some(meta["max"].as_f64().unwrap_or(255.0));
        params.unit_of_measurement = meta["unit"].as_str().map(str::to_owned);
        return Some(("number", Kind::Valve));
    }
    let transition = !fan && target.is_some_and(color::transition);
    let domain = if fan {
        params.supported_features = feature::SET_SPEED | feature::TURN_ON | feature::TURN_OFF;
        "fan"
    } else {
        params.supported_color_modes = vec!["brightness".into()];
        if transition {
            params.supported_features = crate::light::FEATURE_TRANSITION;
        }
        "light"
    };
    Some((
        domain,
        Kind::Level(Level {
            color: if fan {
                None
            } else {
                Color::discover(values, v, params)
            },
            fan,
            transition,
            reported: reported(&v["value"]),
            restore: None,
        }),
    ))
}

fn door_mode(v: &Value) -> bool {
    v["commandClass"] == 98 && v["property"] == "currentMode" && v["metadata"]["type"] == "number"
}

fn discover(node: &Value, values: &[Value], v: &Value) -> Option<(Kind, EntityUpsertParams)> {
    let ep = endpoint(v)?;
    let meta = &v["metadata"];
    let mut params = EntityUpsertParams::default();
    let (domain, kind) = match (
        v["commandClass"].as_u64()?,
        v["property"].as_str(),
        meta["type"].as_str(),
    ) {
        (64, Some("mode"), Some("number")) | (67, Some("setpoint"), Some("number")) => (
            "climate",
            Kind::Thermostat(Box::new(super::thermostat::Thermostat::discover(
                values,
                v,
                &mut params,
            )?)),
        ),
        (121, Some("toneId"), Some("number")) => {
            use crate::siren::feature;
            params.supported_features = feature::TURN_ON | feature::TURN_OFF | feature::VOLUME_SET;
            if let Some(tones) = meta["states"].as_object().filter(|t| !t.is_empty()) {
                if !crate::siren::valid_tones(&meta["states"]) {
                    return None;
                }
                params.supported_features |= feature::TONES;
                params.available_tones = Some(Value::Object(tones.clone()));
            }
            let volume = meta["valueChangeOptions"]
                .as_array()
                .is_some_and(|a| a.iter().any(|v| v == "volume"));
            ("siren", Kind::Siren { volume })
        }
        (121, Some(prop @ ("defaultToneId" | "defaultVolume")), Some("number")) => {
            let tone = values.iter().find(|x| {
                x["commandClass"] == 121
                    && x["property"] == "toneId"
                    && x["metadata"]["type"] == "number"
                    && endpoint(x) == Some(ep)
            })?;
            if prop == "defaultVolume" {
                let scale = meta["max"].as_f64()? - meta["min"].as_f64()?;
                params.min_value = Some(0.);
                params.max_value = Some(1.);
                params.step = Some(0.01);
                ("number", Kind::Volume(if scale == 0. { 1. } else { scale }))
            } else {
                let mut options: Vec<(i64, String)> = tone["metadata"]["states"]
                    .as_object()
                    .into_iter()
                    .flatten()
                    .filter_map(|(k, v)| Some((k.parse().ok()?, v.as_str()?.into())))
                    .collect();
                options.sort_by_key(|o| o.0);
                params.name = Some("Default tone".into());
                params.options = Some(
                    options
                        .iter()
                        .filter(|o| !matches!(o.0, 0 | 255))
                        .map(|o| o.1.clone())
                        .collect(),
                );
                ("select", Kind::Tone(options))
            }
        }
        (37, Some("currentValue"), _) if binary_switch(values, ep) => ("switch", Kind::Switch),
        (37, Some("currentValue"), _) | (51, Some("currentColor"), _)
            if v["propertyKey"].is_null()
                && (v["commandClass"] == 37
                    || !values.iter().any(|x| {
                        endpoint(x) == Some(ep)
                            && x["property"] == "currentValue"
                            && (x["commandClass"] == 37 || x["commandClass"] == 38)
                    })) =>
        {
            let color = Color::discover(values, v, &mut params)?;
            let transition = v["commandClass"] == 37
                && values.iter().any(|x| {
                    endpoint(x) == Some(ep)
                        && x["commandClass"] == 37
                        && x["property"] == "targetValue"
                        && color::transition(x)
                });
            if transition {
                params.supported_features |= crate::light::FEATURE_TRANSITION;
            }
            (
                "light",
                Kind::Level(Level {
                    fan: false,
                    transition,
                    color: Some(color),
                    reported: None,
                    restore: None,
                }),
            )
        }
        (38, Some("currentValue"), Some("number")) => multilevel(node, values, v, ep, &mut params)?,
        (106, Some("currentValue"), _) => (
            "cover",
            Kind::Motor(Box::new(Motor::window(values, v, &mut params)?)),
        ),
        (102, Some("currentState"), Some("number"))
            if values.iter().any(|x| {
                x["commandClass"] == 102
                    && endpoint(x) == Some(ep)
                    && x["property"] == "targetState"
                    && x["metadata"]["type"] == "number"
                    && x["propertyKey"] == v["propertyKey"]
            }) =>
        {
            params.device_class = Some("garage".into());
            params.supported_features = crate::cover::feature::OPEN | crate::cover::feature::CLOSE;
            ("cover", Kind::Barrier)
        }
        (118, Some("locked"), Some("boolean"))
            if !values
                .iter()
                .any(|x| door_mode(x) && endpoint(x) == Some(ep)) =>
        {
            ("lock", Kind::Lock)
        }
        (117, Some("local" | "rf"), Some("number")) | (98, Some("currentMode"), Some("number")) => {
            let mut options: Vec<(i64, String)> = meta["states"]
                .as_object()
                .into_iter()
                .flatten()
                .filter_map(|(k, v)| Some((k.parse().ok()?, v.as_str()?.into())))
                .collect();
            options.sort_by_key(|o| o.0);
            params.options = Some(options.iter().map(|o| o.1.clone()).collect());
            ("select", Kind::Select(options))
        }
        (50, Some("reset"), Some("boolean")) => ("button", Kind::Button),
        (135, _, Some("boolean")) if meta["readable"] == false && meta["writeable"] == true => {
            ("button", Kind::Button)
        }
        _ => {
            let sensor = super::sensor::Sensor::discover(node, v, ep, &mut params)?;
            (sensor.domain(), Kind::Sensor(sensor))
        }
    };
    params.domain = domain.into();
    let label = match kind {
        Kind::Switch
        | Kind::Lock
        | Kind::Level(_)
        | Kind::Barrier
        | Kind::Motor(_)
        | Kind::Thermostat(_) => "",
        Kind::Valve => "Valve control",
        _ => {
            if !matches!(kind, Kind::Sensor(_) | Kind::Siren { .. } | Kind::Volume(_)) {
                params.entity_category = Some("config".into());
            }
            [&meta["label"], &v["propertyKeyName"], &v["propertyName"]]
                .iter()
                .filter_map(|x| x.as_str())
                .find(|s| !s.is_empty())
                .unwrap_or("")
        }
    };
    params.name = endpoint_name(values, v, params.name.as_deref().unwrap_or(label));
    Some((kind, params))
}

pub(super) fn endpoint_name(values: &[Value], v: &Value, label: &str) -> Option<String> {
    let ep = endpoint(v)?;
    if values
        .iter()
        .any(|x| same_property(v, x) && endpoint(x).is_some_and(|n| n < ep))
    {
        Some(format!("{label} ({ep})").trim().into())
    } else {
        (!label.is_empty()).then(|| label.into())
    }
}

fn publish_level(entry: &Entry, c: &Control, optimistic: bool) -> Result<()> {
    let Kind::Level(level) = &c.kind else {
        unreachable!()
    };
    let mut attrs = serde_json::Map::new();
    let brightness = match &level.color {
        Some(color) => color.publish(&mut attrs, level.reported),
        None => level.reported.map(|n| (u16::from(n) * 255 + 49) / 99),
    };
    let state = match (optimistic, brightness) {
        (true, _) => "on",
        (_, None) => "unknown",
        (_, Some(0)) => "off",
        _ => "on",
    };
    if level.fan {
        attrs.insert(
            "percentage".into(),
            json!(level.reported.map(|n| u16::from(n) * 100 / 99)),
        );
    } else {
        attrs.insert("brightness".into(), json!(brightness));
    }
    entry
        .store
        .publish(&entry.id, &c.uid, state.into(), attrs)
        .map_err(|_| OFFLINE)
}

fn publish(entry: &Entry, c: &Control, value: &Value) -> Result<()> {
    let mut attrs = serde_json::Map::new();
    let state = if !c.present {
        "unavailable".into()
    } else {
        match &c.kind {
            Kind::Thermostat(t) => return t.publish(entry, &c.uid),
            Kind::Motor(motor) => return motor.publish(entry, &c.uid),
            Kind::Barrier => cover::barrier_state(value),
            Kind::Level(_) => return publish_level(entry, c, false),
            Kind::DoorLock => match value.as_u64() {
                None | Some(254) => None,
                Some(255) => Some("locked".into()),
                Some(_) => Some("unlocked".into()),
            },
            Kind::Lock => value.as_bool().map(|locked| {
                if locked {
                    "locked".into()
                } else {
                    "unlocked".into()
                }
            }),
            Kind::Switch => value
                .as_bool()
                .map(|on| if on { "on".into() } else { "off".into() }),
            Kind::Siren { .. } => value
                .as_u64()
                .map(|n| if n == 0 { "off" } else { "on" }.into()),
            Kind::Volume(scale) => value.as_f64().map(|n| json!(n / scale).to_string()),
            Kind::Tone(options) => Some(value.as_i64().map_or_else(
                || "None".into(),
                |n| {
                    options
                        .iter()
                        .find(|o| o.0 == n)
                        .map_or_else(|| n.to_string(), |o| o.1.clone())
                },
            )),
            Kind::Valve => value.as_f64().map(|n| json!(n).to_string()),
            Kind::Select(options) => value
                .as_i64()
                .and_then(|n| options.iter().find(|o| o.0 == n).map(|o| o.1.clone())),
            Kind::Notification(n) => n.state(value, &mut attrs),
            Kind::Sensor(sensor) => sensor.state(value, &mut attrs),
            Kind::Button => None,
        }
        .unwrap_or_else(|| "unknown".into())
    };
    entry
        .store
        .publish(&entry.id, &c.uid, state, attrs)
        .map_err(|_| OFFLINE)
}

// HA pairs color with a dimmer first. Only a color endpoint without
// a dimmer consumes Binary Switch for the light's on/off control.
fn binary_switch(values: &[Value], ep: u8) -> bool {
    let here = |v: &&Value| endpoint(v) == Some(ep);
    let mut local = values.iter().filter(here);
    !local.clone().any(|v| {
        v["commandClass"] == 51 && v["property"] == "currentColor" && v["propertyKey"].is_null()
    }) || local.any(|v| {
        v["commandClass"] == 38
            && v["property"] == "currentValue"
            && v["metadata"]["type"] == "number"
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binary_switch_discovery_matches_ha() {
        let fixtures: Value = serde_json::from_str(include_str!("vectors/setup.json")).unwrap();
        for case in fixtures["discovery"].as_array().unwrap() {
            assert_eq!(
                binary_switch(case["values"].as_array().unwrap(), 0),
                case["platform"] == "switch"
            );
        }
    }
}
