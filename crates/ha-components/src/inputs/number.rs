//! Home Assistant input_number uses Python floats even for integral settings.
use super::{Helper, Item};
use ha_core::{
    Attributes, EntityId, Kind, Range, Schema, ServiceCall, ServiceError, py::repr_float,
};
use serde_json::{Value, json};

pub(super) fn fields(data: &mut Attributes) -> Result<(), String> {
    let float = Kind::Float(Range::ANY);
    let schema = Schema::new()
        .required("min", float.clone())
        .required("max", float.clone())
        .optional("initial", float.clone())
        .optional("step", float)
        .optional("mode", Kind::OneOf(&["box", "slider"]))
        .optional("unit_of_measurement", Kind::String)
        .optional("icon", Kind::String)
        .optional("name", Kind::String);
    if let Some(coerced) = schema.validate(data).map_err(|err| match err {
        ServiceError::Invalid(reason) => reason,
        other => other.to_string(),
    })? {
        *data = coerced;
    }
    data.entry("step").or_insert(json!(1.0));
    data.entry("mode").or_insert_with(|| json!("slider"));
    for key in ["min", "max", "step", "initial"] {
        if let Some(v) = data.get_mut(key) {
            let n = v.as_f64().ok_or("expected float")?;
            if key == "step" && n < 1e-9 {
                return Err(
                    "value must be at least 1e-09 for dictionary value @ data['step']".into(),
                );
            }
            *v = json!(n);
        }
    }
    Ok(())
}

fn limits(data: &Attributes) -> Result<(f64, f64), String> {
    let min = data
        .get("min")
        .and_then(Value::as_f64)
        .ok_or("missing minimum")?;
    let max = data
        .get("max")
        .and_then(Value::as_f64)
        .ok_or("missing maximum")?;
    if min >= max {
        return Err(format!(
            "Maximum ({}) is not greater than minimum ({})",
            repr_float(min),
            repr_float(max)
        ));
    }
    Ok((min, max))
}

pub(super) fn bounds(data: &Attributes, initial: Option<&Value>) -> Result<(), String> {
    let (min, max) = limits(data)?;
    if let Some(value) = initial.and_then(Value::as_f64)
        && !(min..=max).contains(&value)
    {
        return Err(format!(
            "Initial value {} not in range {}-{}",
            repr_float(value),
            repr_float(min),
            repr_float(max)
        ));
    }
    Ok(())
}

pub(super) fn state(
    item: &Item,
    previous: Option<&str>,
    restored: impl FnOnce() -> Option<f64>,
) -> String {
    // A config edit clamps the current value. On startup an out-of-range
    // restored state instead falls back to the minimum.
    let (min, max) = limits(&item.extra).expect("validated number");
    let value = if let Some(current) = previous.and_then(|s| s.parse::<f64>().ok()) {
        current.clamp(min, max)
    } else {
        item.initial
            .as_ref()
            .and_then(Value::as_f64)
            .or_else(restored)
            .filter(|v| (min..=max).contains(v))
            .unwrap_or(min)
    };
    repr_float(value)
}

pub(super) fn apply(
    entity: &EntityId,
    helper: &Helper,
    name: &str,
    call: &ServiceCall,
) -> Result<String, ServiceError> {
    let (min, max) = limits(&helper.attrs).map_err(ServiceError::Invalid)?;
    let value = if name == "set_value" {
        call.data["value"]
            .as_f64()
            .expect("validated service value")
    } else {
        let current = helper.value.parse::<f64>().expect("numeric helper state");
        let step = helper.attrs["step"].as_f64().expect("validated step");
        if name == "increment" {
            (current + step).min(max)
        } else {
            (current - step).max(min)
        }
    };
    if !(min..=max).contains(&value) {
        return Err(ServiceError::Invalid(format!(
            "Invalid value for {entity}: {} (range {} - {})",
            repr_float(value),
            repr_float(min),
            repr_float(max)
        )));
    }
    Ok(repr_float(value))
}
