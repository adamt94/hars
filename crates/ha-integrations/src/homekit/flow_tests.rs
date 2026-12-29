//! Adding a bridge in Settings and its options, against what Home
//! Assistant 2026.6.1's flows answered (`homekit_flow.py`).

use super::DOMAIN;
use super::tests::{Dir, set};
use crate::components::Components;
use crate::config_entries::ConfigEntries;
use crate::flow::{Error, FlowResult, Manager, SOURCE_USER, schema_json};
use crate::homekit_controller::Shared;
use ha_core::Hass;
use ha_registry::{Entity, Registries};
use serde_json::{Value, json};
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
        FlowResult::CreateEntry { title, flow_id, .. } => {
            (json!({"type": "create_entry", "title": title}), flow_id)
        }
        FlowResult::Options { flow_id, .. } => {
            (json!({"type": "create_entry", "title": ""}), flow_id)
        }
        FlowResult::Abort { reason, .. } => panic!("{reason}"),
    }
}

#[tokio::test]
async fn bridges_are_added_and_changed_as_in_home_assistant() {
    let vectors: Value = serde_json::from_str(include_str!("vectors/flow.json")).unwrap();
    for (name, run) in vectors["runs"].as_object().unwrap() {
        // It hasn't started: nothing is served.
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
        let profiles = crate::light::Profiles::default();
        let components = Components::new(&hass, registry, profiles);
        assert_eq!(vectors["taken"], json!([21065, 21068]));
        let nowhere = SocketAddrV4::new(Ipv4Addr::LOCALHOST, 9);
        let shared = Shared::at(nowhere, Duration::ZERO);
        let endpoints = crate::Endpoints {
            homekit: Arc::new(shared.with_free(|port| ![21065, 21068].contains(&port))),
            ..Default::default()
        };
        let flows = Manager::new(
            &hass,
            entries.clone(),
            components,
            endpoints,
            Vec::new(),
            None,
        )
        .unwrap();
        let now = || {
            let all = entries.list().unwrap_or_default();
            let keys = ["title", "source", "data", "options"];
            let one = |e: &serde_json::Map<String, Value>| -> Value {
                let of = keys.iter().map(|k| ((*k).to_owned(), e[*k].clone()));
                Value::Object(of.collect())
            };
            plain(&all.iter().map(one).collect())
        };
        let mut flow = String::new();
        for (i, step) in run["steps"].as_array().unwrap().iter().enumerate() {
            let result = if let Some(title) = step.get("options") {
                let all = entries.list().unwrap_or_default();
                let entry = all.iter().find(|e| e["title"] == *title).unwrap();
                flows
                    .init_options(entry["entry_id"].as_str().unwrap())
                    .await
            } else if let Some(answer) = step.get("answer") {
                let answer = answer.as_object().unwrap().iter();
                let answer = answer.map(|(k, v)| (k.clone(), v.clone())).collect();
                flows.configure(&flow, Some(answer)).await
            } else {
                flows.init(DOMAIN, SOURCE_USER).await
            };
            let at = format!("{name}, step {i}: {step:#}");
            match result {
                Err(Error::InvalidData(errors)) => {
                    assert_eq!(json!(errors), step["invalid"], "{at}");
                    continue;
                }
                Err(e) => panic!("{e:?}: {at}"),
                Ok(result) => {
                    let (result, id) = told(result);
                    flow = id;
                    assert_eq!(plain(&result), step["result"], "{at}");
                }
            }
            // The others are set up beside the flow's own.
            for _ in 0..50 {
                if now() == step["entries"] {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert_eq!(now(), step["entries"], "{at}");
        }
    }
}
