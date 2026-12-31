//! Counter accepts a non-negative initial and step, but a decrement can
//! take the state below zero. Only set_value enforces multiples of step.
use super::{Helper, Item};
use ha_core::{Attributes, EntityId, Kind, Range, Schema, ServiceCall, ServiceError};
use serde_json::{Value, json};

pub(super) const NONNEGATIVE: Kind = Kind::Int(Range {
    min: Some(0.0),
    max: None,
});

pub(super) fn fields(data: &mut Attributes) -> Result<(), String> {
    for key in ["minimum", "maximum"] {
        if data.get(key).is_some_and(Value::is_null) {
            data.remove(key);
        }
    }
    let schema = Schema::new()
        .optional("name", Kind::String)
        .optional("icon", Kind::String)
        .optional("initial", NONNEGATIVE)
        .optional("step", NONNEGATIVE)
        .optional("restore", Kind::Boolean)
        .optional("minimum", Kind::Int(Range::ANY))
        .optional("maximum", Kind::Int(Range::ANY));
    if let Some(fields) = schema.validate(data).map_err(|e| match e {
        ServiceError::Invalid(s) => s,
        _ => e.to_string(),
    })? {
        *data = fields;
    }
    data.entry("minimum").or_insert(Value::Null);
    data.entry("maximum").or_insert(Value::Null);
    data.entry("initial").or_insert(json!(0));
    data.entry("step").or_insert(json!(1));
    data.entry("restore").or_insert(json!(true));
    Ok(())
}

fn integer(value: &Value) -> Option<i128> {
    value.as_number()?.as_i128()
}

fn bounded(mut n: i128, config: &Attributes) -> i128 {
    // HA applies the minimum first even for inverted bounds.
    if let Some(min) = config.get("minimum").and_then(integer) {
        n = n.max(min);
    }
    if let Some(max) = config.get("maximum").and_then(integer) {
        n = n.min(max);
    }
    n
}

pub(super) fn state(
    item: &Item,
    previous: Option<&str>,
    restore: impl FnOnce() -> Option<i128>,
) -> String {
    let saved = previous.and_then(|s| s.parse().ok()).or_else(|| {
        if item.extra["restore"] == true {
            restore()
        } else {
            None
        }
    });
    // Only a restored state or config edit is clamped on installation.
    saved
        .map_or_else(
            || item.initial.as_ref().and_then(integer).unwrap_or_default(),
            |n| bounded(n, &item.extra),
        )
        .to_string()
}

pub(super) fn apply(
    entity: &EntityId,
    helper: &Helper,
    action: &str,
    call: &ServiceCall,
) -> Result<String, ServiceError> {
    let attrs = &helper.attrs;
    let step = integer(&attrs["step"]).expect("validated counter step");
    let current = helper.value.parse::<i128>().expect("integer counter state");
    let next = match action {
        "increment" => current.checked_add(step),
        "decrement" => current.checked_sub(step),
        "reset" => integer(&attrs["initial"]),
        "set_value" => {
            let value = integer(&call.data["value"]).expect("validated counter value");
            let error =
                |why: String| ServiceError::Unknown(format!("Value {value} for {entity} {why}"));
            if let Some(max) = attrs.get("maximum").and_then(integer)
                && value > max
            {
                return Err(error(format!("exceeding the maximum value of {max}")));
            }
            if let Some(min) = attrs.get("minimum").and_then(integer)
                && value < min
            {
                return Err(error(format!("exceeding the minimum value of {min}")));
            }
            if step == 0 {
                return Err(ServiceError::Unknown("division by zero".into()));
            }
            if value % step != 0 {
                return Err(error(format!("is not a multiple of the step size {step}")));
            }
            return Ok(value.to_string());
        }
        _ => unreachable!(),
    }
    .ok_or_else(|| ServiceError::Failed("counter overflow".into()))?;
    Ok(bounded(next, attrs).to_string())
}
