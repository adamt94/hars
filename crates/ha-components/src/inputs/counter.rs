//! Counter accepts a non-negative initial and step, but a decrement can
//! take the state below zero. Only set_value enforces multiples of step.
use super::{Helper, Item};
use ha_core::{Attributes, EntityId, Kind, Range, Schema, ServiceCall, ServiceError};
use serde_json::{Value, json};
use std::cmp::Ordering;

pub(super) const NONNEGATIVE: Kind = Kind::Int(Range {
    min: Some(0.0),
    max: None,
});

pub(super) fn fields(data: &mut Attributes) -> Result<(), String> {
    if let Some(icon) = data.get_mut("icon") {
        *icon = Value::String(ha_core::py::str_json(icon).into_owned());
    }
    for key in ["minimum", "maximum"] {
        if data.get(key).is_some_and(Value::is_null) {
            data.remove(key);
        }
    }
    let schema = Schema::new()
        .optional("name", Kind::String)
        .optional("icon", Kind::String)
        .optional("initial", Kind::BigInt)
        .optional("step", Kind::BigInt)
        .optional("restore", Kind::Boolean)
        .optional("minimum", Kind::BigInt)
        .optional("maximum", Kind::BigInt);
    if let Some(fields) = schema.validate(data).map_err(|e| match e {
        ServiceError::Invalid(s) if s.ends_with("['minimum']") || s.ends_with("['maximum']") => {
            s.replace("expected int", "not a valid value")
        }
        ServiceError::Invalid(s) => s,
        _ => e.to_string(),
    })? {
        *data = fields;
    }
    for key in ["initial", "step"] {
        if data.get(key).is_some_and(|v| {
            v.as_i64().is_some_and(|n| n < 0) || v.as_str().is_some_and(|s| s.starts_with('-'))
        }) {
            return Err(format!(
                "value must be at least 0 for dictionary value @ data['{key}']"
            ));
        }
    }
    data.entry("minimum").or_insert(Value::Null);
    data.entry("maximum").or_insert(Value::Null);
    data.entry("initial").or_insert(json!(0));
    data.entry("step").or_insert(json!(1));
    data.entry("restore").or_insert(json!(true));
    Ok(())
}

// HA loads JSON integers outside the signed/unsigned 64-bit range as
// floats. Its storage reader does not run the WebSocket creation schema.
pub(super) fn load(item: &mut Item) -> Result<(), String> {
    let mut wide = Attributes::new();
    if let Some(initial) = item.initial.take() {
        item.extra.insert("initial".into(), initial);
    }
    for k in ["initial", "step", "minimum", "maximum"] {
        if item.extra.get(k).is_some_and(Value::is_f64) {
            wide.insert(k.into(), item.extra.remove(k).unwrap());
        }
    }
    fields(&mut item.extra)?;
    item.extra.extend(wide);
    item.initial = item.extra.remove("initial");
    Ok(())
}

fn integer(value: &Value) -> Option<i128> {
    value
        .as_number()
        .and_then(|n| n.as_i128())
        .or_else(|| value.as_str()?.parse().ok())
}

pub(super) fn exceeds_wire_range(item: &Item) -> bool {
    item.initial.as_ref().is_some_and(Value::is_string)
        || ["step", "minimum", "maximum"]
            .iter()
            .any(|key| item.extra.get(*key).is_some_and(Value::is_string))
}

// As in Python, compare an integer to the integral part first. Casting
// the integer to f64 loses the low bits near a large imported bound.
fn compare_float(n: i128, f: f64) -> std::cmp::Ordering {
    if f >= -(i128::MIN as f64) {
        return std::cmp::Ordering::Less;
    }
    if f < i128::MIN as f64 {
        return std::cmp::Ordering::Greater;
    }
    n.cmp(&(f as i128)).then_with(|| {
        0.0_f64
            .partial_cmp(&f.fract())
            .unwrap_or(std::cmp::Ordering::Equal)
    })
}

// The YAML loader preserves Python integers outside the JSON range as
// decimal text. Keep common counters on the allocation-free i128 path.
fn big(v: &Value) -> Option<String> {
    if v.is_f64() || v.is_null() {
        return None;
    }
    Some(ha_core::py::str_json(v).into_owned())
}

fn magnitude(a: &str, b: &str) -> Ordering {
    a.len().cmp(&b.len()).then_with(|| a.cmp(b))
}

fn compare(a: &str, b: &str) -> Ordering {
    match (a.strip_prefix('-'), b.strip_prefix('-')) {
        (Some(x), Some(y)) => magnitude(y, x),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => magnitude(a, b),
    }
}

// Only the overflow path needs decimal arithmetic. Both inputs are
// canonical integers and the schema guarantees a non-negative step.
fn shift(value: &str, step: &str, decrement: bool) -> String {
    let mut negative = value.starts_with('-');
    let mut a = value.trim_start_matches('-');
    let mut b = step;
    let subtract = negative != decrement;
    if magnitude(a, b).is_lt() {
        std::mem::swap(&mut a, &mut b);
        negative = decrement;
    }
    let mut digits = Vec::with_capacity(a.len() + 2);
    let mut rhs = b.bytes().rev();
    let mut carry = 0i16;
    for x in a.bytes().rev() {
        let y = i16::from(rhs.next().unwrap_or(b'0') - b'0');
        let digit = i16::from(x - b'0') + carry + if subtract { -y } else { y };
        carry = digit.div_euclid(10);
        digits.push(b'0' + digit.rem_euclid(10) as u8);
    }
    if carry > 0 {
        digits.push(b'1');
    }
    while digits.len() > 1 && digits.last() == Some(&b'0') {
        digits.pop();
    }
    if negative && digits != b"0" {
        digits.push(b'-');
    }
    digits.reverse();
    String::from_utf8(digits).expect("decimal digits")
}

fn big_cmp_float(n: &str, f: f64) -> Ordering {
    // Fixed precision prints every integral digit, even above 2**53.
    let integral = f.trunc();
    let text = if integral == 0.0 {
        "0".to_owned()
    } else {
        format!("{integral:.0}")
    };
    compare(n, &text).then_with(|| 0.0_f64.partial_cmp(&f.fract()).unwrap_or(Ordering::Equal))
}

fn big_bounds(mut n: String, attrs: &Attributes) -> String {
    let mut float = None;
    if let Some(min) = attrs.get("minimum") {
        if let Some(limit) = big(min) {
            if compare(&n, &limit).is_lt() {
                n = limit;
            }
        } else {
            float = min.as_f64().filter(|&f| !big_cmp_float(&n, f).is_gt());
        }
    }
    if let Some(max) = attrs.get("maximum") {
        if let Some(limit) = big(max) {
            if float.map_or_else(
                || !compare(&n, &limit).is_lt(),
                |f| !big_cmp_float(&limit, f).is_gt(),
            ) {
                return limit;
            }
        } else if let Some(limit) = max.as_f64()
            && float.map_or_else(|| !big_cmp_float(&n, limit).is_lt(), |f| f >= limit)
        {
            return ha_core::py::repr_float(limit);
        }
    }
    float.map_or_else(|| n, ha_core::py::repr_float)
}

pub(super) fn restored(s: &str, attrs: &Attributes) -> Option<String> {
    if let Ok(n) = s.parse() {
        return Some(bounded(n, attrs));
    }
    Some(big_bounds(ha_core::parse_python_big_int(s)?, attrs))
}

pub(super) fn bounded(n: i128, config: &Attributes) -> String {
    // max(minimum, state), then min(maximum, state). On a tie Python
    // retains the first argument, including the type of the bound.
    let mut current = Some(n);
    let mut float = 0.0;
    for key in ["minimum", "maximum"] {
        let Some(limit) = config.get(key).filter(|v| !v.is_null()) else {
            continue;
        };
        let exact = integer(limit);
        if exact.is_none() && limit.is_string() {
            return big_bounds(n.to_string(), config);
        }
        let other = limit.as_f64().unwrap_or_default();
        let order = match (current, exact) {
            (Some(a), Some(b)) => a.cmp(&b),
            (Some(a), None) => compare_float(a, other),
            (None, Some(b)) => compare_float(b, float).reverse(),
            (None, None) => float.total_cmp(&other),
        };
        if (key == "minimum" && !order.is_gt()) || (key == "maximum" && !order.is_lt()) {
            current = exact;
            float = other;
        }
    }
    current.map_or_else(|| ha_core::py::repr_float(float), |n| n.to_string())
}

pub(super) fn state(
    item: &Item,
    previous: Option<&str>,
    restore: impl FnOnce() -> Option<String>,
) -> String {
    if let Some(previous) = previous {
        if let Some(n) = restored(previous, &item.extra) {
            return n;
        }
        if let Ok(n) = previous.parse() {
            return float_state(n, &item.extra);
        }
    }
    if item.extra["restore"] == true
        && let Some(n) = restore()
    {
        return n;
    }
    // Initial values are not clamped.
    item.initial
        .as_ref()
        .map_or_else(|| "0".into(), |v| ha_core::py::str_json(v).into_owned())
}

fn float_state(mut n: f64, attrs: &Attributes) -> String {
    if let Some(min) = attrs.get("minimum").and_then(Value::as_f64) {
        n = n.max(min)
    }
    if let Some(max) = attrs.get("maximum").and_then(Value::as_f64) {
        n = n.min(max)
    }
    ha_core::py::repr_float(n)
}

pub(super) fn apply(
    entity: &EntityId,
    helper: &Helper,
    action: &str,
    call: &ServiceCall,
) -> Result<String, ServiceError> {
    let attrs = &helper.attrs;
    let step = integer(&attrs["step"]);
    let current = helper.value.parse::<i128>().ok();
    if action != "set_value" && !attrs["step"].is_f64() && !helper.value.contains(['.', 'e']) {
        let overflow = match action {
            "increment" => current
                .zip(step)
                .and_then(|(v, d)| v.checked_add(d))
                .is_none(),
            "decrement" => current
                .zip(step)
                .and_then(|(v, d)| v.checked_sub(d))
                .is_none(),
            _ => attrs["initial"].is_string() && integer(&attrs["initial"]).is_none(),
        };
        if overflow {
            let invalid = || ServiceError::Failed("invalid counter integer".into());
            let next = if action == "reset" {
                big(&attrs["initial"]).ok_or_else(invalid)?
            } else {
                let value = ha_core::parse_python_big_int(&helper.value).ok_or_else(invalid)?;
                let step = big(&attrs["step"]).ok_or_else(invalid)?;
                shift(&value, &step, action == "decrement")
            };
            return Ok(big_bounds(next, attrs));
        }
    }
    let wide = match action {
        "increment" | "decrement" => step.is_none() || current.is_none(),
        "reset" => attrs["initial"].is_f64(),
        _ => false,
    };
    if wide {
        let n = helper
            .value
            .parse::<f64>()
            .map_err(|_| ServiceError::Failed("invalid counter state".into()))?;
        let delta = attrs["step"]
            .as_f64()
            .ok_or_else(|| ServiceError::Failed("invalid counter step".into()))?;
        let value = match action {
            "increment" => n + delta,
            "decrement" => n - delta,
            _ => attrs["initial"].as_f64().expect("validated float"),
        };
        return Ok(float_state(value, attrs));
    }
    let next = match action {
        "increment" => current.zip(step).and_then(|(n, d)| n.checked_add(d)),
        "decrement" => current.zip(step).and_then(|(n, d)| n.checked_sub(d)),
        "reset" => integer(&attrs["initial"]),
        "set_value" => {
            let value = integer(&call.data["value"]).expect("validated counter value");
            let error =
                |why: String| ServiceError::Unknown(format!("Value {value} for {entity} {why}"));
            for key in ["maximum", "minimum"] {
                if let Some(limit) = attrs.get(key) {
                    let outside = if let Some(n) = integer(limit) {
                        if key == "maximum" {
                            value > n
                        } else {
                            value < n
                        }
                    } else if let Some(n) = limit.as_str() {
                        // A bound beyond i128 dominates every service value.
                        (key == "maximum") == n.starts_with('-')
                    } else if let Some(n) = limit.as_f64() {
                        if key == "maximum" {
                            compare_float(value, n).is_gt()
                        } else {
                            compare_float(value, n).is_lt()
                        }
                    } else {
                        false
                    };
                    if outside {
                        return Err(error(format!(
                            "exceeding the {key} value of {}",
                            ha_core::py::str_json(limit)
                        )));
                    }
                }
            }
            let multiple = if let Some(step) = step {
                value.checked_rem(step).map(|n| n == 0)
            } else if attrs["step"].is_string() {
                Some(value == 0)
            } else {
                attrs["step"]
                    .as_f64()
                    .filter(|s| *s != 0.)
                    .map(|s| value as f64 % s == 0.)
            }
            .ok_or_else(|| ServiceError::Unknown("division by zero".into()))?;
            if !multiple {
                return Err(error(format!(
                    "is not a multiple of the step size {}",
                    ha_core::py::str_json(&attrs["step"])
                )));
            }
            return Ok(value.to_string());
        }
        _ => unreachable!(),
    }
    .ok_or_else(|| ServiceError::Failed("counter overflow".into()))?;
    Ok(bounded(next, attrs))
}

#[test]
fn decimal_carry_borrow_and_sign_match_integer_arithmetic() {
    for n in [-10000i64, -999, -1, 0, 1, 999, 10000] {
        for step in [0, 1, 999, 10000, 99999] {
            let (a, b) = (n.to_string(), step.to_string());
            assert_eq!(shift(&a, &b, false), (n + step).to_string());
            assert_eq!(shift(&a, &b, true), (n - step).to_string());
        }
    }
}
