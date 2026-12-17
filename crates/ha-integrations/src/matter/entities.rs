//! HA components/matter/{discovery,entity,adapter}.py. Retain only clusters
//! used by the adapters, indexed by numeric path for attribute reports.
use super::{EntityCallParams, Entry, OFFLINE, Result};
use crate::plugin::protocol::{DeviceUpsertParams, EntityUpsertParams};
use serde_json::{Value, json};
use std::collections::HashMap;

type Path = (u32, u32);
#[derive(Default)]
struct Endpoint {
    bridge: Option<u16>,
    last_speed: Option<u64>,
    transitions_disabled: bool,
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
    fn device(&self, id: u64, bridge: Option<u16>) -> String {
        let suffix = bridge
            .map(|n| n.to_string())
            .unwrap_or_else(|| "MatterNodeDevice".into());
        format!("{:016X}-{id:016X}-{suffix}", self.fabric)
    }

    // A composed device can have several endpoints. Retire its device row
    // only after the last endpoint has gone.
    fn retire(&self, id: u64, ep: u16, old: Endpoint) {
        let current = self.nodes.get(&id);
        for e in old.entities {
            if !current
                .and_then(|node| node.endpoints.get(&ep))
                .is_some_and(|new| new.entities.iter().any(|n| n.uid == e.uid))
            {
                self.entry.store.remove_entity(&self.entry.id, &e.uid);
            }
        }
        if !current.is_some_and(|node| {
            node.endpoints
                .values()
                .any(|e| e.bridge == old.bridge && !e.entities.is_empty())
        }) {
            self.entry.store.remove_device(
                &self.entry.id,
                &format!("deviceid_{}", self.device(id, old.bridge)),
            );
        }
    }

    fn remove(&mut self, id: u64) {
        if let Some(old) = self.nodes.remove(&id) {
            for (ep, endpoint) in old.endpoints {
                self.retire(id, ep, endpoint)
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
                p,
                (3, 1)
                    | (6, 0)
                    | (8, 0 | 2 | 3 | 17)
                    | (29, 0 | 3)
                    | (40 | 57, 1 | 3 | 5 | 10 | 14 | 17)
                    | (40, 2 | 4 | 8)
                    | (69, 0)
                    | (80, 2 | 3)
                    | (84, 0 | 1)
                    | (97, 4)
                    | (257, 0)
                    | (258, 0 | 10 | 14)
                    | (513, 0 | 17 | 18 | 28)
                    | (514, 0 | 2 | 3)
                    | (1026 | 1029 | 1030, 0)
            ) {
                node.endpoints
                    .entry(ep)
                    .or_default()
                    .attrs
                    .insert(p, value.take());
            }
        }
        let root = node.endpoints.remove(&0).unwrap_or_default();
        // Descriptor.PartsList on an aggregator lists all its bridged
        // devices, while on a composed device it lists child endpoints.
        let mut parents = HashMap::new();
        let mut bridges = HashMap::new();
        for (&ep, endpoint) in &node.endpoints {
            if endpoint.has_type(0x13) || endpoint.has(57, 17) {
                bridges.insert(
                    ep,
                    endpoint
                        .attrs
                        .iter()
                        .filter(|((c, _), _)| *c == 57)
                        .map(|(p, v)| (*p, v.clone()))
                        .collect::<HashMap<_, _>>(),
                );
                if !endpoint.has_type(0x0e)
                    && let Some(parts) = endpoint.val(29, 3).as_array()
                {
                    for part in parts
                        .iter()
                        .filter_map(|p| p.as_u64().and_then(|n| u16::try_from(n).ok()))
                    {
                        parents.insert(part, ep);
                    }
                }
            }
        }
        for (&ep, endpoint) in &mut node.endpoints {
            let owner = parents.get(&ep).copied().unwrap_or(ep);
            if let Some(info) = bridges.get(&owner) {
                endpoint.bridge = Some(owner);
                if owner != ep {
                    endpoint.attrs.extend(info.clone());
                }
            }
            endpoint.transitions_disabled = endpoint.bridge.is_none() && root.blocked_firmware();
            endpoint.last_speed = self
                .nodes
                .get(&id)
                .and_then(|n| n.endpoints.get(&ep))
                .and_then(|e| e.last_speed);
            endpoint.remember_speed();
            let device = self.device(id, endpoint.bridge);
            let (info, cluster) = if endpoint.bridge.is_some() {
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
            for (ep, endpoint) in old.endpoints {
                self.retire(id, ep, endpoint)
            }
        }
        Ok(())
    }

    pub fn event(&mut self, mut msg: Value) -> Result<()> {
        let mut data = msg["data"].take();
        match msg["event"].as_str() {
            Some("node_added" | "node_updated") => self.add(data)?,
            Some("node_removed") => self.remove(data.as_u64().ok_or(OFFLINE)?),
            Some("endpoint_removed") => {
                let id = data["node_id"].as_u64().ok_or(OFFLINE)?;
                let ep = u16::try_from(data["endpoint_id"].as_u64().ok_or(OFFLINE)?)
                    .map_err(|_| OFFLINE)?;
                if let Some(node) = self.nodes.get_mut(&id) {
                    let removed: Vec<_> = node
                        .endpoints
                        .iter_mut()
                        .filter(|(key, e)| **key == ep || e.bridge == Some(ep))
                        .map(|(&key, e)| (key, std::mem::take(e)))
                        .collect();
                    for (key, _) in &removed {
                        node.endpoints.remove(key);
                    }
                    for (key, endpoint) in removed {
                        self.retire(id, key, endpoint)
                    }
                }
            }
            Some("attribute_updated") => {
                let id = data[0].as_u64().ok_or(OFFLINE)?;
                let Some((ep, p)) = data[1].as_str().and_then(path) else {
                    return Ok(());
                };
                let Some(node) = self.nodes.get_mut(&id) else {
                    return Ok(());
                };
                if p == (57, 17) {
                    for child in node.endpoints.values_mut().filter(|e| e.bridge == Some(ep)) {
                        child.attrs.insert(p, data[2].clone());
                        for e in &child.entities {
                            child.publish(self.entry, e, node.available)?
                        }
                    }
                    return Ok(());
                }
                let Some(endpoint) = node.endpoints.get_mut(&ep) else {
                    return Ok(());
                };
                let Some(value) = endpoint.attrs.get_mut(&p) else {
                    return Ok(());
                };
                *value = data[2].take();
                if matches!(p, (514, 3) | (6, 0)) {
                    endpoint.remember_speed();
                }
                for e in &endpoint.entities {
                    if e.primary.0 == p.0
                        || (e.domain == "fan" && p == (6, 0))
                        || (e.domain == "light" && p.0 == 8)
                        || (e.domain == "vacuum" && p.0 == 97)
                    {
                        endpoint.publish(self.entry, e, node.available)?;
                    }
                }
            }
            Some("server_shutdown" | "endpoint_added") => return Err(OFFLINE),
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
    fn remember_speed(&mut self) {
        if self.val(6, 0) != false
            && let Some(n) = self.val(514, 3).as_u64().filter(|v| *v != 0)
        {
            self.last_speed = Some(n);
        }
    }

    // components/matter/light.py TRANSITION_BLOCKLIST, checked only for
    // native devices, never against a bridge's firmware.
    fn blocked_firmware(&self) -> bool {
        const BLOCKED: &[(u64, u64, &str, &str)] = &[
            (4107, 8475, "v1.0", "v1.0"),
            (4107, 8550, "v1.0", "v1.0"),
            (4107, 8551, "v1.0", "v1.0"),
            (4107, 8571, "v1.0", "v1.0"),
            (4107, 8656, "v1.0", "v1.0"),
            (4448, 36866, "V1", "V1.0.0.5"),
            (4456, 1011, "1.0.0", "2.00.00"),
            (4488, 260, "1.0", "1.0.0"),
            (4488, 514, "1.0", "1.0.0"),
            (4921, 42, "1.0", "1.01.060"),
            (4921, 43, "1.0", "1.01.060"),
            (4999, 24875, "1.0", "27.0"),
            (4999, 25057, "1.0", "27.0"),
            (5009, 514, "1.0", "1.0.0"),
            (5010, 769, "3.0", "1.0.0"),
            (5130, 544, "v0.4", "6.7.196e9d4e08-14"),
            (5127, 4232, "ver_0.1", "v1.00.51"),
            (5245, 1412, "1.0", "1.0.21"),
        ];
        let (Some(vendor), Some(product), Some(hw), Some(sw)) = (
            self.val(40, 2).as_u64(),
            self.val(40, 4).as_u64(),
            self.val(40, 8).as_str(),
            self.val(40, 10).as_str(),
        ) else {
            return false;
        };
        BLOCKED.contains(&(vendor, product, hw, sw))
    }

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

    // components/matter/light.py normalizes device levels in both directions.
    fn levels(&self) -> (f64, f64) {
        let min = self
            .val(8, 2)
            .as_f64()
            .filter(|n| *n > 0. && *n < 254.)
            .unwrap_or(1.);
        let max = self
            .val(8, 3)
            .as_f64()
            .filter(|n| *n > min && *n <= 254.)
            .unwrap_or(254.);
        (min, max - min)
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
                            let (min, span) = self.levels();
                            let brightness = (255. * (level as f64 - min) / span)
                                .round_ties_even()
                                .clamp(0., 255.) as u8;
                            attrs.insert("brightness".into(), json!(brightness));
                        } else {
                            attrs.insert("color_mode".into(), json!("onoff"));
                        }
                    }
                    if v == true { "on" } else { "off" }.into()
                }
                "lock" => match v.as_u64() {
                    Some(1) => "locked",
                    Some(0 | 2) => "unlocked",
                    Some(3) => "open",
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
                    let off = v == 0 || self.val(6, 0) == false;
                    attrs.insert(
                        "percentage".into(),
                        if off {
                            json!(0)
                        } else {
                            self.val(514, 3).clone()
                        },
                    );
                    if off { "off" } else { "on" }.into()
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
            ("light", "turn_on") if d.contains_key("brightness") => {
                let (min, span) = self.levels();
                let level =
                    (span * d.get("brightness")?.as_f64()? / 255. + min).round_ties_even() as u8;
                let transition = if self.transitions_disabled {
                    0
                } else {
                    (d.get("transition")
                        .and_then(Value::as_f64)
                        .unwrap_or_default()
                        * 10.) as u16
                };
                cmd(
                    8,
                    "MoveToLevelWithOnOff",
                    json!({"level":level,"transitionTime":transition,"optionsMask":0,"optionsOverride":0}),
                )
            }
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
            ("fan", "turn_off") => write(514, 0, json!(0)),
            ("fan", "turn_on" | "set_percentage") => write(
                514,
                2,
                json!(
                    d.get("percentage")
                        .and_then(Value::as_u64)
                        .or(self.last_speed)
                        .unwrap_or(50)
                ),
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
