//! Adding a bridge in Settings and its options, against what Home
//! Assistant 2026.6.1's flows answered (`homekit_flow.py`).

use super::DOMAIN;
use super::tests::{Dir, set};
use crate::components::Components;
use crate::config_entries::{Change, ConfigEntries, Listener};
use crate::flow::{Error, FlowResult, Manager, SOURCE_USER, schema_json};
use crate::homekit_controller::Shared;
use ha_core::Hass;
use ha_registry::{Entity, Registries};
use parking_lot::Mutex;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::sync::Arc;
use std::time::Duration;

/// The random end of a name as the vectors have it.
fn plain(value: &Value) -> Value {
    let name = |text: &str| {
        let rest = text.strip_prefix("HASS Bridge ")?;
        let port = &rest[2..];
        let known = |c: char| c.is_ascii_uppercase() || c.is_ascii_digit();
        assert!(rest[..2].chars().all(known), "{text}");
        Some(format!("HASS Bridge ??{port}"))
    };
    match value {
        Value::String(text) => name(text).unwrap_or_else(|| text.clone()).into(),
        Value::Array(all) => all.iter().map(plain).collect(),
        Value::Object(all) => {
            let all = all.iter().map(|(k, v)| (k.clone(), plain(v)));
            Value::Object(all.collect())
        }
        other => other.clone(),
    }
}

/// The result as the vectors have it, and its flow.
fn told(result: FlowResult) -> (Value, String) {
    match result {
        FlowResult::Form {
            flow_id,
            step_id,
            schema,
            errors,
            description_placeholders,
            ..
        } => {
            let schema = schema.map(|schema| schema_json(Some(&schema)));
            let errors = errors.map(|errors| json!(errors));
            let form = json!({
                "type": "form", "step_id": step_id, "data_schema": schema, "errors": errors,
                "description_placeholders": description_placeholders,
            });
            (form, flow_id)
        }
        FlowResult::CreateEntry {
            title,
            options,
            flow_id,
            ..
        } => (
            json!({"type": "create_entry", "title": title, "options": options}),
            flow_id,
        ),
        FlowResult::Options { flow_id, .. } => (
            json!({"type": "create_entry", "title": "", "options": null}),
            flow_id,
        ),
        FlowResult::Abort { reason, .. } => panic!("{reason}"),
    }
}

/// The states an entry was seen in, each once in a row: HA tells some twice.
type Heard = Arc<Mutex<BTreeMap<String, Vec<Value>>>>;

/// hars with a run's states, rows and entries, but nothing served: it hasn't
/// started.
struct Rig {
    entries: Arc<ConfigEntries>,
    flows: Arc<Manager>,
    heard: Heard,
    _dir: Dir,
}

impl Rig {
    fn new(vectors: &Value, run: &Value) -> Self {
        let hass = Hass::new();
        for row in run["states"].as_array().unwrap() {
            set(&hass, row);
        }
        let rows = vectors["rows"].as_object().unwrap().iter();
        let rows = rows.map(|(id, of)| {
            let text = |key: &str| of[key].as_str().map(str::to_owned);
            Arc::new(Entity {
                entity_id: id.as_str().into(),
                hidden_by: text("hidden_by"),
                entity_category: text("entity_category"),
                ..Entity::default()
            })
        });
        let registries = Registries {
            entities: rows.collect(),
            ..Registries::default()
        };
        let registry = ha_registry::Registry::in_memory(&hass, registries);
        let dir = Dir::new();
        let entries = ConfigEntries::load(&hass, &dir.0);
        for of in run["before"].as_array().unwrap() {
            let text = |key: &str| of[key].as_str().unwrap();
            let data = of["data"].as_object().unwrap().clone();
            let mut entry = entries.new_entry(DOMAIN, text("source"), text("title"), None, data);
            entry.insert("options".into(), of["options"].clone());
            entries.add(entry);
        }
        let heard = Heard::default();
        let listener: Listener = {
            let (heard, entries) = (heard.clone(), entries.clone());
            Box::new(move |change: Change, entry: &Map<String, Value>| {
                let id = entry["entry_id"].as_str().unwrap();
                let title = plain(&entry["title"]).as_str().unwrap().to_owned();
                let state = entries.runtime(id).map(|r| r.state);
                let state = state.map_or("not_loaded", |s| s.as_str());
                let mut heard = heard.lock();
                once(
                    heard.entry(title).or_default(),
                    json!([change.as_str(), state]),
                );
                true
            })
        };
        entries.subscribe(Arc::new(Mutex::new(true)), listener, || {});
        let profiles = crate::light::Profiles::default();
        let components = Components::new(&hass, registry, profiles);
        assert_eq!(vectors["taken"], json!([21065, 21068]));
        let nowhere = SocketAddrV4::new(Ipv4Addr::LOCALHOST, 9);
        let shared = Shared::at(nowhere, Duration::ZERO);
        let endpoints = crate::Endpoints {
            homekit: Arc::new(shared.with_free(|port| ![21065, 21068].contains(&port))),
            ..Default::default()
        };
        let none = Vec::new();
        let flows = Manager::new(&hass, entries.clone(), components, endpoints, none, None);
        Self {
            entries,
            flows: flows.unwrap(),
            heard,
            _dir: dir,
        }
    }

    fn now(&self) -> Value {
        let all = self.entries.list().unwrap_or_default();
        let keys = ["title", "source", "data", "options"];
        let one = |e: &Map<String, Value>| -> Value {
            let of = keys.iter().map(|k| ((*k).to_owned(), e[*k].clone()));
            Value::Object(of.collect())
        };
        plain(&all.iter().map(one).collect())
    }
}

fn once(all: &mut Vec<Value>, one: Value) {
    if all.last() != Some(&one) {
        all.push(one);
    }
}

fn answer(of: &Value) -> Option<Vec<(String, Value)>> {
    Some(of.as_object().unwrap().clone().into_iter().collect())
}

#[tokio::test]
async fn bridges_are_added_and_changed_as_in_home_assistant() {
    let vectors: Value = serde_json::from_str(include_str!("vectors/flow.json")).unwrap();
    for (name, run) in vectors["runs"].as_object().unwrap() {
        let rig = Rig::new(&vectors, run);
        let (entries, flows) = (&rig.entries, &rig.flows);
        let now = || rig.now();
        let mut flow = String::new();
        for (i, step) in run["steps"].as_array().unwrap().iter().enumerate() {
            let result = if let Some(title) = step.get("options") {
                let all = entries.list().unwrap_or_default();
                let entry = all.iter().find(|e| e["title"] == *title).unwrap();
                flows
                    .init_options(entry["entry_id"].as_str().unwrap())
                    .await
            } else if let Some(change) = step.get("change") {
                let all = entries.list().unwrap_or_default();
                let entry = all.iter().find(|e| e["title"] == change["title"]).unwrap();
                entries.update(entry["entry_id"].as_str().unwrap(), |entry| {
                    entry.insert("options".into(), change["options"].clone());
                    true
                });
                flows.configure(&flow, None).await
            } else if let Some(given) = step.get("answer") {
                flows.configure(&flow, answer(given)).await
            } else {
                flows.init(DOMAIN, SOURCE_USER).await
            };
            let at = format!("{name}, step {i}: {step:#}");
            match result {
                Err(Error::InvalidData(errors)) => {
                    assert_eq!(json!(errors), step["invalid"], "{at}");
                    continue;
                }
                Err(Error::Raised) => {
                    assert!(step["raised"].is_string(), "{at}");
                    continue;
                }
                Err(e) => panic!("{e:?}: {at}"),
                Ok(result) => {
                    let (result, id) = told(result);
                    flow = id;
                    assert_eq!(plain(&result), step["result"], "{at}");
                }
            }
            let mut told: BTreeMap<String, Vec<Value>> = BTreeMap::new();
            for (title, all) in step["told"].as_object().unwrap() {
                let of = told.entry(title.clone()).or_default();
                all.as_array()
                    .unwrap()
                    .iter()
                    .for_each(|one| once(of, one.clone()));
            }
            // The others are set up beside the flow's own.
            for _ in 0..50 {
                if now() == step["entries"] && *rig.heard.lock() == told {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert_eq!(now(), step["entries"], "{at}");
            assert_eq!(std::mem::take(&mut *rig.heard.lock()), told, "{at}");
        }
    }
}

#[tokio::test]
async fn two_bridges_added_at_once_share_nothing() {
    let vectors: Value = serde_json::from_str(include_str!("vectors/flow.json")).unwrap();
    let run = &vectors["runs"]["a first bridge, and another"];
    let rig = Rig::new(&vectors, run);
    let mut steps = run["steps"].as_array().unwrap().iter();
    let domains = &steps.find(|s| s["result"]["step_id"] == "pairing").unwrap()["answer"];
    let mut ids = Vec::new();
    for _ in 0..2 {
        let (_, id) = told(rig.flows.init(DOMAIN, SOURCE_USER).await.unwrap());
        rig.flows.configure(&id, answer(domains)).await.unwrap();
        ids.push(id);
    }
    let end = |id| rig.flows.configure(id, Some(Vec::new()));
    // Another entry is being added, so both have to wait for their turn.
    let held = rig.flows.hold_lifecycle().await;
    let go = async {
        tokio::task::yield_now().await;
        drop(held);
    };
    let (a, b, ()) = tokio::join!(end(&ids[0]), end(&ids[1]), go);
    for made in [a, b] {
        assert_eq!(told(made.unwrap()).0["type"], "create_entry");
    }
    let all = rig.entries.list().unwrap();
    let mut ports: Vec<_> = all.iter().map(|e| e["data"]["port"].as_u64()).collect();
    let mut things: Vec<_> = all.iter().filter(|e| e["source"] == "accessory").collect();
    let count = (all.len(), things.len());
    ports.sort_unstable();
    ports.dedup();
    assert_eq!(ports.len(), count.0);
    let thing =
        |e: &&Map<String, Value>| e["data"]["entity_id"].to_string() + &e["options"].to_string();
    things.sort_by_key(thing);
    things.dedup_by_key(|e| thing(e));
    assert_eq!((things.len(), count.0), (count.1, count.1 + 2));
    assert!(count.1 > 0);
}
