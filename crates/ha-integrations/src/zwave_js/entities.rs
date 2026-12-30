//! HA components/zwave_js/{discovery,entity,helpers,switch,button,number,select,lock}.py.
use super::{EntityCallParams, Entry, OFFLINE, Result};
use crate::plugin::protocol::{DeviceUpsertParams, EntityUpsertParams};
use serde_json::{Value, json};
use std::collections::HashMap;

enum Kind {
    Switch,
    Valve,
    Lock,
    DoorLock,
    Select(Vec<(i64, String)>),
    Button,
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
fn endpoint(v: &Value) -> Option<u8> {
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
            for (kind, mut params) in lock.into_iter().chain(discover(&node, values, v)) {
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
                let target = if door_mode(v)
                    || matches!(kind, Kind::Switch)
                    || (matches!(kind, Kind::Valve) && v["metadata"]["writeable"] != true)
                {
                    let property = if door_mode(v) {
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
                self.entry
                    .store
                    .upsert_entity(params)
                    .map_err(|_| OFFLINE)?;
                let control = Control {
                    uid,
                    kind,
                    primary: value_id(v),
                    target: target.map(value_id),
                    writable: target.is_none_or(|x| x["metadata"]["writeable"] != false),
                    present: true,
                    sleeping: node["status"] == 1,
                };
                publish(self.entry, &control, &v["value"])?;
                controls.push(control);
            }
        }
        // A repeated ready event can omit values during an interview.
        // Keep their registry identity until the controller removes the node.
        for mut old in self.controls.remove(&id).into_iter().flatten() {
            if !controls.iter().any(|c| c.uid == old.uid) {
                old.present = false;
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
                for c in self.controls.get_mut(&id).into_iter().flatten() {
                    if same_property(&c.primary, args) && endpoint(&c.primary) == endpoint(args) {
                        c.present = e["event"] != "value removed";
                        publish(
                            self.entry,
                            c,
                            args.get("newValue").unwrap_or(&args["value"]),
                        )?;
                    }
                }
            }
            _ => (),
        }
        Ok(())
    }
    pub fn command(&self, call: EntityCallParams) -> Option<Command> {
        let (node, s) = self.controls.iter().find_map(|(&node, controls)| {
            controls
                .iter()
                .find(|c| c.uid == call.unique_id && c.present && c.writable)
                .map(|c| (node, c))
        })?;
        let value = match (&s.kind, call.service.as_str()) {
            (Kind::DoorLock, "lock") => json!(255),
            (Kind::DoorLock, "unlock") => json!(0),
            (Kind::Lock, "lock") => Value::Bool(true),
            (Kind::Lock, "unlock") => Value::Bool(false),
            (Kind::Switch, "turn_on") | (Kind::Button, "press") => Value::Bool(true),
            (Kind::Switch, "turn_off") => Value::Bool(false),
            (Kind::Valve, "set_value") => json!(call.data.get("value")?.as_f64()?),
            (Kind::Select(options), "select_option") => {
                let option = call.data.get("option")?.as_str()?;
                json!(options.iter().find(|(_, name)| name == option)?.0)
            }
            _ => return None,
        };
        let Some(key) = s.target.as_ref() else {
            return matches!(s.kind, Kind::Switch | Kind::DoorLock).then_some(Command::Noop);
        };
        Some(Command::Set {
            node,
            wait: !s.sleeping,
            request: json!({"command":"node.set_value","nodeId":node,"valueId":key,"value":value}),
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

fn value_id(v: &Value) -> Value {
    Value::Object(
        ["commandClass", "endpoint", "property", "propertyKey"]
            .into_iter()
            .filter(|k| !v[*k].is_null())
            .map(|k| (k.into(), v[k].clone()))
            .collect(),
    )
}

fn same_property(a: &Value, b: &Value) -> bool {
    ["commandClass", "property", "propertyKey"]
        .iter()
        .all(|k| a[*k] == b[*k])
}

fn thermostat(node: &Value, ep: u8) -> bool {
    let matches = |v: &Value| v["deviceClass"]["generic"]["label"] == "Thermostat";
    matches(node)
        || node["endpoints"]
            .as_array()
            .is_some_and(|eps| eps.iter().any(|e| e["index"] == ep && matches(e)))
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
        (37, Some("currentValue"), _) if binary_switch(values, ep) => ("switch", Kind::Switch),
        (38, Some("currentValue"), Some("number")) if thermostat(node, ep) => {
            params.min_value = Some(meta["min"].as_f64().unwrap_or(0.0));
            params.max_value = Some(meta["max"].as_f64().unwrap_or(255.0));
            params.unit_of_measurement = meta["unit"].as_str().map(str::to_owned);
            ("number", Kind::Valve)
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
        _ => return None,
    };
    params.domain = domain.into();
    let label = match kind {
        Kind::Switch | Kind::Lock => "",
        Kind::Valve => "Valve control",
        _ => {
            params.entity_category = Some("config".into());
            [&meta["label"], &v["propertyKeyName"], &v["propertyName"]]
                .iter()
                .filter_map(|x| x.as_str())
                .find(|s| !s.is_empty())
                .unwrap_or("")
        }
    };
    params.name = endpoint_name(values, v, label);
    Some((kind, params))
}

fn endpoint_name(values: &[Value], v: &Value, label: &str) -> Option<String> {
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

fn publish(entry: &Entry, c: &Control, value: &Value) -> Result<()> {
    let state = if !c.present {
        "unavailable".into()
    } else {
        match &c.kind {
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
            Kind::Valve => value.as_f64().map(|n| json!(n).to_string()),
            Kind::Select(options) => value
                .as_i64()
                .and_then(|n| options.iter().find(|o| o.0 == n).map(|o| o.1.clone())),
            Kind::Button => None,
        }
        .unwrap_or_else(|| "unknown".into())
    };
    entry
        .store
        .publish(&entry.id, &c.uid, state, Default::default())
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
