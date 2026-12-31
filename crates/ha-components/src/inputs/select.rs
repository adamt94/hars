//! Input select keeps the configured choices separate from runtime overrides.
use super::Helper;
use ha_core::{Attributes, Kind, Schema, ServiceCall, ServiceError, py};
use serde_json::{Value, json};
use std::collections::HashSet;

pub(super) const ACTIONS: &[&str] = &[
    "select_first",
    "select_last",
    "select_next",
    "select_previous",
    "select_option",
    "set_options",
];

fn options_kind() -> Kind {
    Kind::List(Box::new(Kind::String))
}

fn nonempty(data: &Attributes) -> Result<Option<Attributes>, ServiceError> {
    if data
        .get("options")
        .is_some_and(|v| v.is_null() || v.as_array().is_some_and(Vec::is_empty))
    {
        return Err(ServiceError::Invalid(
            "length of value must be at least 1 for dictionary value @ data['options']".into(),
        ));
    }
    Ok(None)
}

pub(super) fn schema(action: &str) -> Schema {
    let schema = Schema::entity_service();
    match action {
        "select_next" | "select_previous" => schema.optional("cycle", Kind::StrictBool),
        "select_option" => schema.required("option", Kind::String),
        "set_options" => schema
            .required("options", options_kind())
            .pre_validate(nonempty),
        _ => schema,
    }
}

pub(super) fn description(action: &str) -> Value {
    match action {
        "select_next" | "select_previous" => {
            json!({"cycle":{"default":true,"selector":{"boolean":{}}}})
        }
        "select_option" => json!({"option":{"required":true,"example":"\"Item A\"",
            "selector":{"state":{"hide_states":["unavailable","unknown"],"multiple":false}}}}),
        "set_options" => {
            json!({"options":{"required":true,"example":"[\"Item A\", \"Item B\", \"Item C\"]",
            "selector":{"text":{"multiline":false,"multiple":true}}}})
        }
        _ => json!({}),
    }
}

pub(super) fn fields(data: &mut Attributes) -> Result<(), String> {
    let schema = Schema::new()
        .required("options", options_kind())
        .optional("name", Kind::String)
        .optional("initial", Kind::String)
        .optional("icon", Kind::String)
        .pre_validate(nonempty);
    if let Some(coerced) = schema.validate(data).map_err(|e| match e {
        ServiceError::Invalid(s) => s,
        other => other.to_string(),
    })? {
        *data = coerced;
    }
    Ok(())
}

pub(super) fn dedup(data: &mut Attributes) {
    if let Some(options) = data.get_mut("options").and_then(Value::as_array_mut) {
        let mut seen = HashSet::new();
        options.retain(|v| seen.insert(v.clone()));
    }
}

pub(super) fn validate(data: &Attributes, initial: Option<&Value>) -> Result<(), String> {
    let options = data
        .get("options")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty() && a.iter().all(Value::is_string))
        .ok_or("invalid options")?;
    if let Some(value) = initial
        && !options.contains(value)
    {
        return Err(format!(
            "initial state {} is not part of the options: {}",
            py::str_json(value),
            labels(options, ",")
        ));
    }
    Ok(())
}

fn labels(options: &[Value], separator: &str) -> String {
    options
        .iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join(separator)
}

pub(super) fn apply(
    helper: &mut Helper,
    action: &str,
    call: &ServiceCall,
) -> Result<String, ServiceError> {
    if action == "set_options" {
        let values = &call.data["options"];
        let options = values.as_array().expect("validated options");
        let mut seen = HashSet::new();
        if options.iter().any(|v| !seen.insert(v)) {
            return Err(ServiceError::Failed(format!(
                "Duplicated options: {}",
                py::str_json(values)
            )));
        }
        let choice = options
            .iter()
            .find(|v| **v == helper.value.as_ref())
            .unwrap_or(&options[0]);
        helper.attrs.insert("options".into(), values.clone());
        return Ok(choice.as_str().unwrap().to_owned());
    }
    let options = helper.attrs["options"]
        .as_array()
        .expect("validated choices");
    let last = options.len() - 1;
    let index = match action {
        "select_first" => 0,
        "select_last" => last,
        "select_option" => {
            let option = &call.data["option"];
            options.iter().position(|v| v == option).ok_or_else(|| {
                ServiceError::Failed(format!(
                    "Invalid option: {} (possible options: {})",
                    py::str_json(option),
                    labels(options, ", ")
                ))
            })?
        }
        _ => {
            let current = options
                .iter()
                .position(|v| v == helper.value.as_ref())
                .unwrap_or(0);
            let cycle = call
                .data
                .get("cycle")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            if action == "select_next" {
                if cycle && current == last {
                    0
                } else {
                    (current + 1).min(last)
                }
            } else if cycle && current == 0 {
                last
            } else {
                current.saturating_sub(1)
            }
        }
    };
    Ok(options[index].as_str().unwrap().to_owned())
}
