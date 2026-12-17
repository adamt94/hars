//! HA components/matter/{discovery,entity,adapter}.py. Retain only clusters
//! used by the adapters, indexed by numeric path for attribute reports.
use super::{EntityCallParams, Entry, OFFLINE, Result};
use crate::plugin::protocol::{DeviceUpsertParams, EntityUpsertParams};
use serde_json::{Value, json};
use std::collections::HashMap;

type Path = (u32, u32);
#[derive(Default)]
struct Endpoint {
    attrs: HashMap<Path, Value>,
    entities: Vec<Entity>,
}
struct Entity {
    domain: &'static str,
    primary: Path,
    uid: String,
}
struct Node {
    available: bool,
    endpoints: HashMap<u16, Endpoint>,
}
pub(super) struct Nodes<'a> {
    fabric: u64,
    entry: &'a Entry,
    nodes: HashMap<u64, Node>,
}

fn path(s: &str) -> Option<(u16, Path)> {
    let mut parts = s.split('/');
    let result = (
        parts.next()?.parse().ok()?,
        (parts.next()?.parse().ok()?, parts.next()?.parse().ok()?),
    );
    parts.next().is_none().then_some(result)
}

impl<'a> Nodes<'a> {
    pub fn new(fabric: u64, entry: &'a Entry) -> Self {
        Self {
            fabric,
            entry,
            nodes: HashMap::new(),
        }
    }
    fn remove(&mut self, id: u64) {
        if let Some(old) = self.nodes.remove(&id) {
            for ep in old.endpoints.values() {
                for e in &ep.entities {
                    self.entry.store.remove_entity(&self.entry.id, &e.uid)
                }
            }
        }
    }
    pub fn add(&mut self, mut data: Value) -> Result<()> {
        let id = data["node_id"].as_u64().ok_or(OFFLINE)?;
        let mut node = Node {
            available: data["available"] == true,
            endpoints: HashMap::new(),
        };
        for (key, value) in data["attributes"].as_object_mut().ok_or(OFFLINE)? {
            let Some((ep, p)) = path(key) else { continue };
            if matches!(
                p.0,
                3 | 6
                    | 8
                    | 29
                    | 40
                    | 57
                    | 80
                    | 84
                    | 97
                    | 257
                    | 258
                    | 513
                    | 514
                    | 1026
                    | 1029
                    | 1030
                    | 69
            ) {
                node.endpoints
                    .entry(ep)
                    .or_default()
                    .attrs
                    .insert(p, value.take());
            }
        }
        let root = node.endpoints.remove(&0).unwrap_or_default();
        for (&ep, endpoint) in &mut node.endpoints {
            let bridged = endpoint.has_type(0x13) || endpoint.has(57, 17);
            let suffix = if bridged {
                ep.to_string()
            } else {
                "MatterNodeDevice".into()
            };
            let device = format!("{:016X}-{id:016X}-{suffix}", self.fabric);
            let (info, cluster) = if bridged {
                (&*endpoint, 57)
            } else {
                (&root, 40)
            };
            let field = |a| {
                info.val(cluster, a)
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
            };
            let name = field(5)
                .or_else(|| field(14))
                .or_else(|| field(3))
                .unwrap_or_else(|| format!("Matter {id}"));
            let identifier = format!("deviceid_{device}");
            let specs = endpoint.discover();
            if specs.is_empty() {
                continue;
            }
            self.entry
                .store
                .upsert_device(DeviceUpsertParams {
                    entry_id: self.entry.id.clone(),
                    identifier: identifier.clone(),
                    connections: vec![],
                    name: Some(name.clone()),
                    manufacturer: field(1),
                    model: field(3),
                    model_id: None,
                    sw_version: field(10),
                    suggested_area: None,
                })
                .map_err(|_| OFFLINE)?;
            for (domain, key, primary, label) in specs {
                let entity = Entity {
                    domain,
                    primary,
                    uid: format!("{device}-{ep}-{key}-{}-{}", primary.0, primary.1),
                };
                let mut params = EntityUpsertParams {
                    domain: domain.into(),
                    unique_id: entity.uid.clone(),
                    entry_id: self.entry.id.clone(),
                    device_identifier: Some(identifier.clone()),
                    name: (!label.is_empty()).then(|| label.into()),
                    ..Default::default()
                };
                endpoint.describe(&entity, &mut params);
                self.entry
                    .store
                    .upsert_entity(params)
                    .map_err(|_| OFFLINE)?;
                endpoint.publish(self.entry, &entity, node.available)?;
                endpoint.entities.push(entity);
            }
        }
        if let Some(old) = self.nodes.insert(id, node) {
            for (&ep, endpoint) in &old.endpoints {
                for e in &endpoint.entities {
                    if !self.nodes[&id]
                        .endpoints
                        .get(&ep)
                        .is_some_and(|new| new.entities.iter().any(|n| n.uid == e.uid))
                    {
                        self.entry.store.remove_entity(&self.entry.id, &e.uid)
                    }
                }
            }
        }
        Ok(())
    }

    pub fn event(&mut self, mut msg: Value) -> Result<()> {
        let mut data = msg["data"].take();
        match msg["event"].as_str() {
            Some("node_added" | "node_updated") => self.add(data)?,
            Some("node_removed") => self.remove(data.as_u64().ok_or(OFFLINE)?),
            Some("attribute_updated") => {
                let id = data[0].as_u64().ok_or(OFFLINE)?;
                let Some((ep, p)) = data[1].as_str().and_then(path) else {
                    return Ok(());
                };
                let Some(node) = self.nodes.get_mut(&id) else {
                    return Ok(());
                };
                let Some(endpoint) = node.endpoints.get_mut(&ep) else {
                    return Ok(());
                };
                let Some(value) = endpoint.attrs.get_mut(&p) else {
                    return Ok(());
                };
                *value = data[2].take();
                for e in &endpoint.entities {
                    if e.primary.0 == p.0
                        || p == (57, 17)
                        || (e.domain == "light" && p.0 == 8)
                        || (e.domain == "vacuum" && p.0 == 97)
                    {
                        endpoint.publish(self.entry, e, node.available)?;
                    }
                }
            }
            Some("server_shutdown" | "endpoint_added" | "endpoint_removed") => return Err(OFFLINE),
            _ => (),
        }
        Ok(())
    }
    pub fn command(&self, call: EntityCallParams) -> Option<Value> {
        for (&id, node) in &self.nodes {
            for (&ep, endpoint) in &node.endpoints {
                if endpoint
                    .entities
                    .iter()
                    .any(|e| e.uid == call.unique_id && e.domain == call.domain)
                    && node.available
                    && endpoint.val(57, 17) != false
                {
                    return endpoint.command(id, ep, call);
                }
            }
        }
        None
    }
}

type Spec = (&'static str, &'static str, Path, &'static str);
impl Endpoint {
    fn val(&self, c: u32, a: u32) -> &Value {
        self.attrs.get(&(c, a)).unwrap_or(&Value::Null)
    }
    fn has(&self, c: u32, a: u32) -> bool {
        self.attrs.contains_key(&(c, a))
    }
    fn has_type(&self, t: u64) -> bool {
        self.val(29, 0)
            .as_array()
            .is_some_and(|list| list.iter().any(|v| v["0"] == t || v["deviceType"] == t))
    }
    fn discover(&self) -> Vec<Spec> {
        let mut found = Vec::new();
        if self.has(6, 0) {
            if [0x100, 0x101, 0x104, 0x105, 0x10b, 0x10c, 0x10d, 0x110]
                .iter()
                .any(|&t| self.has_type(t))
            {
                found.push(("light", "MatterLight", (6, 0), ""));
            } else if !self.has(514, 0) {
                found.push((
                    "switch",
                    if self.has_type(0x10a) {
                        "MatterPlug"
                    } else {
                        "MatterSwitch"
                    },
                    (6, 0),
                    "",
                ));
            }
        }
        for spec in [
            ("sensor", "TemperatureSensor", (1026, 0), "Temperature"),
            ("sensor", "HumiditySensor", (1029, 0), "Humidity"),
            ("binary_sensor", "OccupancySensor", (1030, 0), "Occupancy"),
            ("binary_sensor", "ContactSensor", (69, 0), "Door"),
            ("button", "IdentifyButton", (3, 1), "Identify"),
            ("climate", "MatterThermostat", (513, 0), ""),
            (
                "cover",
                if self.has(258, 14) {
                    "MatterCoverPositionAwareLift"
                } else {
                    "MatterCover"
                },
                (258, 10),
                "",
            ),
            ("lock", "MatterLock", (257, 0), ""),
            ("fan", "MatterFan", (514, 0), ""),
            ("select", "MatterModeSelect", (80, 3), "Mode"),
            ("number", "on_level", (8, 17), "On level"),
            ("vacuum", "MatterVacuumCleaner", (84, 1), ""),
        ] {
            let (_, _, (c, a), _) = spec;
            if self.has(c, a)
                && match c {
                    3 => self.val(c, a).as_u64().is_some_and(|v| v > 0),
                    69 => self.has_type(0x15),
                    80 => self.modes(c).next().is_some(),
                    84 => self.has(97, 4),
                    258 => self.has(258, 0),
                    514 => self.has(c, 2) && self.has(c, 3),
                    _ => true,
                }
            {
                found.push(spec)
            }
        }
        found
    }
    fn modes(&self, c: u32) -> impl Iterator<Item = (&str, u64)> {
        self.val(c, if c == 80 { 2 } else { 0 })
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| {
                Some((
                    v.get("0").or_else(|| v.get("label"))?.as_str()?,
                    v.get("1").or_else(|| v.get("mode"))?.as_u64()?,
                ))
            })
    }
    fn describe(&self, e: &Entity, p: &mut EntityUpsertParams) {
        let class = match e.domain {
            "switch" => "outlet",
            "sensor" => {
                p.unit_of_measurement = Some(if e.primary.0 == 1026 { "°C" } else { "%" }.into());
                if e.primary.0 == 1026 {
                    "temperature"
                } else {
                    "humidity"
                }
            }
            "binary_sensor" => {
                if e.primary.0 == 69 {
                    "door"
                } else {
                    "occupancy"
                }
            }
            "button" => {
                p.entity_category = Some("diagnostic".into());
                "identify"
            }
            "light" => {
                p.supported_color_modes.push(
                    if self.has(8, 0) {
                        "brightness"
                    } else {
                        "onoff"
                    }
                    .into(),
                );
                return;
            }
            "number" => {
                p.min_value = Some(0.);
                p.max_value = Some(255.);
                p.step = Some(1.);
                p.mode = Some("box".into());
                p.entity_category = Some("config".into());
                return;
            }
            "select" => {
                p.options = Some(self.modes(80).map(|(s, _)| s.to_owned()).collect());
                p.entity_category = Some("config".into());
                return;
            }
            "climate" => {
                let mut modes = vec!["off".into()];
                if self.has(513, 18) {
                    modes.push("heat".into())
                }
                if self.has(513, 17) {
                    modes.push("cool".into())
                }
                p.hvac_modes = Some(modes);
                p.supported_features = 1;
                return;
            }
            "fan" => {
                p.supported_features = 49;
                return;
            }
            "cover" => {
                p.supported_features = if self.has(258, 14) { 15 } else { 11 };
                return;
            }
            "vacuum" => {
                p.supported_features = 8192 | 8 | 4 | 16;
                return;
            }
            _ => return,
        };
        p.device_class = Some(class.into());
    }

    fn publish(&self, entry: &Entry, e: &Entity, available: bool) -> Result<()> {
        let (c, a) = e.primary;
        let v = self.val(c, a);
        let mut attrs = serde_json::Map::new();
        let state = if !available || self.val(57, 17) == false {
            "unavailable".into()
        } else if v.is_null() && e.domain != "number" {
            "unknown".into()
        } else {
            match e.domain {
                "sensor" => {
                    attrs.insert("state_class".into(), json!("measurement"));
                    v.as_f64()
                        .map(|n| format!("{:?}", n / 100.))
                        .unwrap_or_else(|| "unknown".into())
                }
                "binary_sensor" => if v == false && c == 69
                    || c == 1030 && v.as_u64().unwrap_or_default() & 1 != 0
                {
                    "on"
                } else {
                    "off"
                }
                .into(),
                "switch" | "light" => {
                    if e.domain == "light" && v == true {
                        if let Some(level) = self.val(8, 0).as_u64() {
                            attrs.insert("color_mode".into(), json!("brightness"));
                            attrs.insert("brightness".into(), json!(level.min(254)));
                        } else {
                            attrs.insert("color_mode".into(), json!("onoff"));
                        }
                    }
                    if v == true { "on" } else { "off" }.into()
                }
                "lock" => match v.as_u64() {
                    Some(1) => "locked",
                    Some(2) => "unlocked",
                    Some(0) => "jammed",
                    _ => "unknown",
                }
                .into(),
                "number" => v.as_u64().unwrap_or(255).to_string(),
                "select" => self
                    .modes(80)
                    .find(|(_, n)| v == *n)
                    .map(|(s, _)| s)
                    .unwrap_or("unknown")
                    .into(),
                "fan" => {
                    attrs.insert("percentage".into(), self.val(514, 3).clone());
                    if v == 0 { "off" } else { "on" }.into()
                }
                "cover" => {
                    let pos = self.val(258, 14).as_u64().map(|p| 100 - p.min(10000) / 100);
                    if let Some(p) = pos {
                        attrs.insert("current_position".into(), json!(p));
                        attrs.insert("is_closed".into(), json!(p == 0));
                    }
                    match v.as_u64().unwrap_or_default() & 3 {
                        1 => "opening",
                        2 => "closing",
                        _ if pos == Some(0) => "closed",
                        _ if pos.is_some() => "open",
                        _ => "unknown",
                    }
                    .into()
                }
                "climate" => {
                    let mode = self.val(513, 28);
                    for (key, t) in [
                        ("current_temperature", v),
                        (
                            "temperature",
                            self.val(513, if mode == 3 { 17 } else { 18 }),
                        ),
                    ] {
                        attrs.insert(key.into(), json!(t.as_f64().map(|t| t / 100.)));
                    }
                    match mode.as_u64() {
                        Some(0) => "off",
                        Some(3) => "cool",
                        Some(4) => "heat",
                        _ => "unknown",
                    }
                    .into()
                }
                "vacuum" => match self.val(97, 4).as_u64() {
                    Some(65 | 66) => "docked",
                    Some(64) => "returning",
                    Some(3) => "error",
                    Some(2) => "paused",
                    Some(1) => "cleaning",
                    _ => "idle",
                }
                .into(),
                _ => "unknown".into(),
            }
        };
        entry
            .store
            .publish(&entry.id, &e.uid, state, attrs)
            .map_err(|_| OFFLINE)
    }
}

impl Endpoint {
    // Match mode tags, never assume that all vacuums use the same mode numbers.
    fn run_mode(&self, tag: u64) -> Option<u64> {
        self.val(84, 0).as_array()?.iter().find_map(|m| {
            let tags = m.get("2").or_else(|| m.get("modeTags"))?.as_array()?;
            if !tags.iter().any(|t| t["1"] == tag || t["value"] == tag) {
                return None;
            }
            m.get("1").or_else(|| m.get("mode"))?.as_u64()
        })
    }
    fn command(&self, node: u64, ep: u16, call: EntityCallParams) -> Option<Value> {
        let cmd = |cluster: u32, name: &str, payload: Value| {
            json!({"command":"device_command","args":{
                "node_id":node,"endpoint_id":ep,"cluster_id":cluster,"command_name":name,"payload":payload,
                "response_type":null,"timed_request_timeout_ms":if cluster==257{Some(10000)}else{None::<i32>},"interaction_timeout_ms":null
            }})
        };
        let write = |cluster: u32, attr: u32, value: Value| {
            json!({"command":"write_attribute","args":{
                "node_id":node,"attribute_path":format!("{ep}/{cluster}/{attr}"),"value":value
            }})
        };
        let d = call.data;
        Some(match (call.domain.as_str(), call.service.as_str()) {
            ("light", "turn_on") if d.contains_key("brightness") => cmd(
                8,
                "MoveToLevelWithOnOff",
                json!({"level":d.get("brightness")?.as_u64()?.min(254),"transitionTime":0,"optionsMask":0,"optionsOverride":0}),
            ),
            ("light" | "switch", "turn_on") => cmd(6, "On", json!({})),
            ("light" | "switch", "turn_off") => cmd(6, "Off", json!({})),
            ("button", "press") => cmd(3, "Identify", json!({"identifyTime":15})),
            ("lock", service @ ("lock" | "unlock")) if !d.contains_key("code") => cmd(
                257,
                if service == "lock" {
                    "LockDoor"
                } else {
                    "UnlockDoor"
                },
                json!({}),
            ),
            ("cover", "open_cover") => cmd(258, "UpOrOpen", json!({})),
            ("cover", "close_cover") => cmd(258, "DownOrClose", json!({})),
            ("cover", "stop_cover") => cmd(258, "StopMotion", json!({})),
            ("cover", "set_cover_position") => cmd(
                258,
                "GoToLiftPercentage",
                json!({"liftPercent100thsValue":10000-100*d.get("position")?.as_u64()?.min(100)}),
            ),
            ("number", "set_value") => {
                let n = d.get("value")?.as_f64()? as u8;
                write(8, 17, json!((n != 255).then_some(n)))
            }
            ("select", "select_option") => {
                let (_, n) = self
                    .modes(80)
                    .find(|(s, _)| Some(*s) == d.get("option").and_then(Value::as_str))?;
                cmd(80, "ChangeToMode", json!({"newMode":n}))
            }
            ("fan", "turn_off") => write(514, 2, json!(0)),
            ("fan", "turn_on" | "set_percentage") => write(
                514,
                2,
                json!(d.get("percentage").and_then(Value::as_u64).unwrap_or(100)),
            ),
            ("climate", "set_hvac_mode") => write(
                513,
                28,
                json!(match d.get("hvac_mode")?.as_str()? {
                    "off" => 0,
                    "heat" => 4,
                    "cool" => 3,
                    _ => return None,
                }),
            ),
            ("climate", "set_temperature") => {
                let attr = if self.val(513, 28) == 3 || !self.has(513, 18) {
                    17
                } else {
                    18
                };
                if !self.has(513, attr) || d.contains_key("hvac_mode") {
                    return None;
                }
                write(
                    513,
                    attr,
                    json!((d.get("temperature")?.as_f64()? * 100.).round() as i64),
                )
            }
            ("vacuum", "pause") => cmd(97, "Pause", json!({})),
            ("vacuum", "return_to_base") => cmd(97, "GoHome", json!({})),
            ("vacuum", "start") if self.val(97, 4) == 2 => cmd(97, "Resume", json!({})),
            ("vacuum", s @ ("start" | "stop")) => cmd(
                84,
                "ChangeToMode",
                json!({"newMode":self.run_mode(if s=="start"{0x4001}else{0x4000})?}),
            ),
            _ => return None,
        })
    }
}
