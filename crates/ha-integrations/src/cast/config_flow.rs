//! Google Cast's config flow (`components/cast/config_flow.py`): one step,
//! `config`, whose form takes addresses of devices mDNS doesn't find. There
//! is one entry (`single_config_entry`).
//!
//! Not here: the flow mDNS starts by itself (HA suggests the integration
//! when it hears a device), and the options flow, which edits the hosts,
//! the allowed UUIDs and the ignored CEC devices of an entry.

use crate::flow::{Cx, Field, Flow, Handler, Selector, Step, StepFuture};
use serde_json::{Map, Value, json};

pub const HANDLER: Handler = Handler {
    domain: super::DOMAIN,
    class: "FlowHandler",
    version: 1,
    minor_version: 1,
    steps: &["user", "config"],
    single_config_entry: true,
    new: || Box::new(ConfigFlow),
};

struct ConfigFlow;

/// `_trim_items`.
fn trimmed(hosts: Option<Value>) -> Vec<Value> {
    let hosts = match hosts {
        Some(Value::Array(hosts)) => hosts,
        _ => Vec::new(),
    };
    hosts
        .iter()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|host| !host.is_empty())
        .map(|host| json!(host))
        .collect()
}

impl Flow for ConfigFlow {
    fn step<'a>(
        &'a mut self,
        _cx: &'a mut Cx<'_>,
        step_id: &'a str,
        input: Option<Map<String, Value>>,
    ) -> StepFuture<'a> {
        Box::pin(async move {
            if let Some(mut input) = input.filter(|_| step_id == "config") {
                let hosts = trimmed(input.remove("known_hosts"));
                return Step::CreateEntry {
                    title: "Google Cast".into(),
                    data: Map::from_iter([
                        ("ignore_cec".to_owned(), json!([])),
                        ("known_hosts".to_owned(), Value::from(hosts)),
                        ("uuid".to_owned(), json!([])),
                    ]),
                    options: None,
                };
            }
            Step::Form {
                step_id: "config".into(),
                schema: Some(vec![Field::optional_selector(
                    "known_hosts",
                    Selector::Texts,
                    None,
                )]),
                errors: None,
                description_placeholders: None,
            }
        })
    }
}
