//! The actions a node defines in its YAML (`api: actions:`), registered as
//! `esphome.<node>_<action>` the way `components/esphome/manager.py` does
//! (`_setup_services`, `execute_service`).
//!
//! Deliberate difference: an entry's actions go when it is unloaded or
//! deleted (HA keeps them, broken, until it restarts).

use super::client::Command;
use super::entity::{Link, MAX_UNANSWERED};
use super::proto::{ActionResponse, UserService, arg, msg};
use ha_core::py::class_json;
use ha_core::{
    Context, Event, EventKind, Hass, Kind, Range, Schema, ServiceCall, ServiceError,
    ServiceResponse, SupportsResponse,
};
use serde_json::{Map, Value, json};
use std::sync::Arc;
use std::time::Duration;

/// `DEFAULT_EXECUTE_SERVICE_TIMEOUT`.
pub const EXECUTE_TIMEOUT: Duration = Duration::from_secs(30);

/// `SupportsResponseType`: `ONLY` and `OPTIONAL` answer with data;
/// `STATUS` only says how it went.
const OPTIONAL: u32 = 1;
const ONLY: u32 = 2;
const STATUS: u32 = 100;

/// A node's actions and the names they are registered under (`None`: one
/// with an argument of a type HA doesn't know).
#[derive(Default)]
pub struct Actions(Vec<(Option<String>, Arc<UserService>)>);

impl Actions {
    /// `_setup_services`: take the list a node sent when it connected.
    /// Actions that are as they were stay registered as they are.
    pub(super) fn update(
        &mut self,
        hass: &Hass,
        link: &Arc<Link>,
        node: &str,
        listed: Vec<UserService>,
    ) {
        let mut old = std::mem::take(&mut self.0);
        let mut new = Vec::new();
        for service in listed {
            let known = old.iter().position(|(_, s)| s.key == service.key);
            match known.map(|i| old.swap_remove(i)) {
                Some(same) if *same.1 == service => self.0.push(same),
                changed => {
                    // Removed before anything is registered.
                    remove(hass, changed);
                    new.push(service);
                }
            }
        }
        remove(hass, old);
        for service in new {
            let service = Arc::new(service);
            let name = register(hass, link, node, &service);
            self.0.push((name, service));
        }
    }

    pub(super) fn clear(&mut self, hass: &Hass) {
        remove(hass, std::mem::take(&mut self.0));
    }
}

fn remove(hass: &Hass, gone: impl IntoIterator<Item = (Option<String>, Arc<UserService>)>) {
    for name in gone.into_iter().filter_map(|(name, _)| name) {
        hass.services().remove(super::DOMAIN, &name);
        announce(hass, "service_removed", &name);
    }
}

/// `service_registered` and `service_removed`: an open frontend asks for the
/// actions again.
fn announce(hass: &Hass, what: &str, service: &str) {
    let now = hass.clock().now();
    let kind = EventKind::Custom {
        name: what.into(),
        data: json!({"domain": super::DOMAIN, "service": service.to_lowercase()}),
    };
    hass.bus().fire(Event::new(kind, now, Context::at(now)));
}

/// `_async_register_service`.
fn register(
    hass: &Hass,
    link: &Arc<Link>,
    node: &str,
    service: &Arc<UserService>,
) -> Option<String> {
    let name = format!("{}_{}", node.replace('-', "_"), service.name);
    let mut schema = Schema::new();
    for (arg, kind) in &service.args {
        let one = match kind % 4 {
            arg::BOOL => Kind::Boolean,
            arg::INT => Kind::BigInt,
            arg::FLOAT => Kind::Float(Range::ANY),
            _ => Kind::String,
        };
        let kind = match *kind {
            arg::BOOL..=arg::STRING => one,
            arg::BOOL_ARRAY..=arg::STRING_ARRAY => Kind::Items(Box::new(one)),
            unknown => {
                tracing::error!(
                    "Can't register service {name} because {arg} is of unknown type {unknown}"
                );
                return None;
            }
        };
        schema = schema.required(arg.clone(), kind);
    }
    let supports = match service.supports_response {
        OPTIONAL => SupportsResponse::Optional,
        ONLY => SupportsResponse::Only,
        _ => SupportsResponse::None,
    };
    let described = (service.clone(), node.to_owned());
    let (link, called) = (link.clone(), service.clone());
    hass.services().register_described(
        super::DOMAIN,
        &name,
        schema,
        supports,
        move || describe(&described.0, &described.1),
        move |call| execute(link.clone(), called.clone(), call),
    );
    announce(hass, "service_registered", &name);
    Some(name)
}

/// `ARG_TYPE_METADATA` by [`arg`]: what a list holds, an example, and the
/// selector as JSON.
const ARGS: [(&str, &str, &str); 8] = [
    ("", "False", r#"{"boolean": null}"#),
    ("", "42", r#"{"number": {"mode": "box"}}"#),
    ("", "12.3", r#"{"number": {"mode": "box", "step": 0.001}}"#),
    ("", "Example text", r#"{"text": null}"#),
    ("boolean values", "[True, False]", OBJECT),
    ("integer values", "[42, 34]", OBJECT),
    ("floating point numbers", "[ 12.3, 34.5 ]", OBJECT),
    ("strings", "['Example text', 'Another example']", OBJECT),
];
const OBJECT: &str = r#"{"object": {}}"#;

/// The description HA gives an action.
fn describe(service: &UserService, node: &str) -> Value {
    let mut fields = Map::new();
    for (name, kind) in &service.args {
        let (list_of, example, selector) = ARGS[*kind as usize % ARGS.len()];
        let mut field = Map::new();
        let mut put = |key: &str, value: Value| field.insert(key.to_owned(), value);
        put("name", name.as_str().into());
        put("required", true.into());
        put(
            "description",
            match list_of {
                "" => Value::Null,
                what => format!("A list of {what}.").into(),
            },
        );
        put("example", example.into());
        put(
            "selector",
            serde_json::from_str(selector).unwrap_or_default(),
        );
        fields.insert(name.clone(), field.into());
    }
    let about = format!("Performs the action {} of the node {node}", service.name);
    json!({ "name": "", "description": about, "fields": fields })
}

/// `execute_service`.
async fn execute(
    link: Arc<Link>,
    service: Arc<UserService>,
    call: ServiceCall,
) -> Result<Option<ServiceResponse>, ServiceError> {
    let failed = |error: String| {
        let node = link.node();
        let message = format!(
            "Failed to execute the action call {} on {}: {error}",
            service.name, node.name
        );
        raised(
            &service,
            &node.name,
            "action_call_failed",
            Some(error),
            message,
        )
    };
    let wait = matches!(service.supports_response, OPTIONAL | ONLY | STATUS);
    // Whether the caller gets the data the node answers with.
    let data_wanted = service.supports_response == ONLY
        || (service.supports_response == OPTIONAL && call.return_response);

    if link.session().is_none() {
        return Err(failed(link.node().not_connected()));
    }
    let answer = if wait {
        let full = || failed(format!("{MAX_UNANSWERED} calls still wait for its answer"));
        Some(link.expect_answer().ok_or_else(full)?)
    } else {
        None
    };
    let call_id = answer.as_ref().map_or(0, |(id, _)| *id);
    let request = service
        .encode_call(
            &call.data,
            call_id,
            data_wanted,
            link.node().api_version < (1, 3),
        )
        .map_err(ServiceError::Unknown)?;
    link.queue(Command::Packet(msg::EXECUTE_SERVICE_REQUEST, request))
        .map_err(failed)?;
    let Some((_, answer)) = answer else {
        return Ok(None);
    };
    // A connection lost meanwhile isn't noticed before the time is up.
    let Ok(Ok(answer)) = tokio::time::timeout(EXECUTE_TIMEOUT, answer).await else {
        let node = link.node();
        let message = format!(
            "Timeout waiting for response from action call {} on {}",
            service.name, node.name
        );
        return Err(raised(
            &service,
            &node.name,
            "action_call_timeout",
            None,
            message,
        ));
    };
    let ActionResponse {
        success,
        error_message,
        response_data,
        ..
    } = answer;
    if !success {
        return Err(failed(error_message));
    }
    if !data_wanted || response_data.is_empty() {
        return Ok(None);
    }
    let why = match serde_json::from_slice(&response_data) {
        Ok(Value::Object(data)) => return Ok(Some(data)),
        Ok(other) => format!(
            "Expected JSON to be parsed as a dict got {}",
            class_json(&other)
        ),
        Err(e) => e.to_string(),
    };
    Err(failed(format!("Invalid JSON response: {why}")))
}

fn raised(
    service: &UserService,
    node: &str,
    key: &str,
    error: Option<String>,
    message: String,
) -> ServiceError {
    let mut p = Map::new();
    p.insert("call_name".into(), json!(service.name));
    p.insert("device_name".into(), json!(node));
    if let Some(error) = error {
        p.insert("error".into(), json!(error));
    }
    ServiceError::translated(super::DOMAIN, key, Some(p), message)
}
