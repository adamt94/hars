//! HA components/zwave_js/{discovery,entity,helpers,switch}.py.
use super::{EntityCallParams, Entry, OFFLINE, Result};
use crate::plugin::protocol::{DeviceUpsertParams, EntityUpsertParams};
use serde_json::{Value, json};
use std::collections::HashMap;

struct Switch {
    uid: String,
    target: Option<Value>,
    present: bool,
    writable: bool,
    sleeping: bool,
}
pub(super) struct Nodes<'a> {
    entry: &'a Entry,
    home: u32,
    switches: HashMap<(u16, u8), Switch>,
}
fn endpoint(v: &Value) -> Option<u8> {
    u8::try_from(v.get("endpoint").map_or(Some(0), Value::as_u64)?).ok()
}
impl<'a> Nodes<'a> {
    pub fn new(home: u32, entry: &'a Entry) -> Self {
        Self {
            home,
            entry,
            switches: HashMap::new(),
        }
    }
    fn remove(&mut self, id: u16) {
        self.switches.retain(|&(node, _), entity| {
            if node == id {
                self.entry.store.remove_entity(&self.entry.id, &entity.uid);
            }
            node != id
        });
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
        for v in values
            .iter()
            .filter(|v| v["commandClass"] == 37 && v["property"] == "currentValue")
        {
            let Some(ep) = endpoint(v) else { continue };
            if !binary_switch(values, ep) {
                continue;
            }
            let target = values.iter().find(|x| {
                x["commandClass"] == 37 && x["property"] == "targetValue" && endpoint(x) == Some(ep)
            });
            let writable = target.is_none_or(|x| x["metadata"]["writeable"] != false);
            let target = target.map(|x| {
                let mut key = json!({"commandClass":37,"property":"targetValue"});
                if !x["endpoint"].is_null() {
                    key["endpoint"] = json!(ep)
                }
                key
            });
            let uid = format!("{}.{id}-37-{ep}-currentValue", self.home);
            self.entry
                .store
                .upsert_entity(EntityUpsertParams {
                    entry_id: self.entry.id.clone(),
                    domain: "switch".into(),
                    name: endpoint_name(values, ep),
                    device_identifier: Some(identifier.clone()),
                    unique_id: uid.clone(),
                    ..Default::default()
                })
                .map_err(|_| OFFLINE)?;
            let switch = Switch {
                uid,
                target,
                present: true,
                writable,
                sleeping: node["status"] == 1,
            };
            self.publish(&switch, &v["value"])?;
            self.switches.insert((id, ep), switch);
        }
        Ok(())
    }
    fn publish(&self, s: &Switch, value: &Value) -> Result<()> {
        let state = if !s.present {
            "unavailable"
        } else {
            match value.as_bool() {
                Some(true) => "on",
                Some(false) => "off",
                None => "unknown",
            }
        };
        self.entry
            .store
            .publish(&self.entry.id, &s.uid, state.into(), Default::default())
            .map_err(|_| OFFLINE)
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
        for (&(id, _), switch) in &mut self.switches {
            if id == node {
                switch.sleeping = sleeping
            }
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
                if args["commandClass"] != 37 || args["property"] != "currentValue" {
                    return Ok(());
                }
                let id = e["nodeId"]
                    .as_u64()
                    .and_then(|n| u16::try_from(n).ok())
                    .ok_or(OFFLINE)?;
                let key = (id, endpoint(args).ok_or(OFFLINE)?);
                if let Some(s) = self.switches.get_mut(&key) {
                    s.present = e["event"] != "value removed";
                    self.publish(
                        &self.switches[&key],
                        args.get("newValue").unwrap_or(&args["value"]),
                    )?;
                }
            }
            _ => (),
        }
        Ok(())
    }
    pub fn command(&self, call: EntityCallParams) -> Option<Command> {
        let (&(node, _), s) = self
            .switches
            .iter()
            .find(|(_, s)| s.uid == call.unique_id && s.present && s.writable)?;
        let on = match call.service.as_str() {
            "turn_on" => true,
            "turn_off" => false,
            _ => return None,
        };
        let Some(key) = s.target.as_ref() else {
            return Some(Command::Noop);
        };
        Some(Command::Set {
            node,
            wait: !s.sleeping,
            request: json!({"command":"node.set_value","nodeId":node,"valueId":key,"value":on}),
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

fn endpoint_name(values: &[Value], ep: u8) -> Option<String> {
    values
        .iter()
        .any(|v| {
            v["commandClass"] == 37
                && v["property"] == "currentValue"
                && endpoint(v).is_some_and(|n| n < ep)
        })
        .then(|| format!("({ep})"))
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
