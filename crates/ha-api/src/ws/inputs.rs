//! DictStorageCollectionWebsocket for input helpers.
use super::{Conn, Invalid, Subscription, TaskSub, commands::required_str, only_keys};
use ha_components::inputs::{
    BOOLEAN, BUTTON, COUNTER, DATETIME, EditError, Item, NUMBER, SELECT, TEXT, boolean,
    helper_fields, id_key,
};
use serde_json::{Map, Value, json};
use std::sync::Arc;

/// serde_json::Value sorts object keys. Only helper updates need the
/// original wire order for HA's entity registry collection fingerprint.
pub(super) fn update_order(raw: &str) -> Box<[String]> {
    use serde::de::{Deserializer, IgnoredAny, MapAccess, Visitor};
    struct Keys;
    impl<'de> Visitor<'de> for Keys {
        type Value = Box<[String]>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("an input helper update")
        }
        fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
            let mut order = Vec::new();
            while let Some(key) = map.next_key::<String>()? {
                map.next_value::<IgnoredAny>()?;
                order.push(key);
            }
            Ok(order.into_boxed_slice())
        }
    }
    serde_json::Deserializer::from_str(raw)
        .deserialize_map(Keys)
        .unwrap_or_default()
}

pub(super) fn is_update(msg: &Value) -> bool {
    matches!(
        msg.get("type").and_then(Value::as_str),
        Some(
            "input_boolean/update"
                | "input_button/update"
                | "input_number/update"
                | "input_select/update"
                | "counter/update"
                | "input_datetime/update"
                | "input_text/update"
        )
    )
}

// Python sets equate booleans, integers and equal whole-valued floats.
// Keep strings distinct and avoid rounding large integers through f64.
fn duplicate_options(options: &[Value]) -> bool {
    let mut seen = std::collections::HashSet::new();
    options.iter().any(|value| {
        let integer = match value {
            // vol.Unique also rejects unhashable list and dict entries.
            Value::Array(_) | Value::Object(_) => return true,
            Value::Bool(b) => Some(i128::from(*b)),
            Value::Number(n) => n.as_i128().or_else(|| {
                let f = n.as_f64()?;
                (f.fract() == 0. && f.abs() < 1e38).then_some(f as i128)
            }),
            _ => None,
        };
        !seen.insert(integer.ok_or(value))
    })
}

fn fields_without_initial(msg: &Map<String, Value>) -> Result<Item, Invalid> {
    let name = required_str(msg, "name")?;
    if name.is_empty() {
        return Err(
            "length of value must be at least 1 for dictionary value @ data['name']".into(),
        );
    }
    let icon = msg
        .get("icon")
        .map(|v| ha_core::py::str_json(v).into_owned());
    if icon.as_ref().is_some_and(|s| !s.contains(':')) {
        return Err("Icons should be specified in the form \"prefix:name\" for dictionary value @ data['icon']".into());
    }
    Ok(Item {
        id: String::new(),
        name: Some(name.into()),
        icon,
        initial: None,
        extra: Default::default(),
    })
}

fn fields(msg: &Map<String, Value>) -> Result<Item, Invalid> {
    let mut item = fields_without_initial(msg)?;
    let initial = msg
        .get("initial")
        .map(boolean)
        .transpose()
        .map_err(|e| format!("{e} for dictionary value @ data['initial']"))?;
    item.initial = initial.map(Value::Bool);
    Ok(item)
}

pub(super) fn dispatch(
    conn: &mut Conn,
    id: u64,
    ty: &str,
    msg: &Map<String, Value>,
    order: &[String],
) -> Option<Result<(), Invalid>> {
    let (domain, action) = ty.split_once('/')?;
    if !matches!(
        domain,
        BOOLEAN | BUTTON | TEXT | NUMBER | SELECT | DATETIME | COUNTER
    ) {
        return None;
    }
    if !matches!(
        action,
        "list" | "subscribe" | "create" | "update" | "delete"
    ) {
        return None;
    }
    Some(handle(conn, id, domain, action, msg, order))
}

// Out-of-range Python integers are carried as decimal text internally.
// HA's WebSocket JSON encoder rejects the whole result or event.
fn overflows(item: &Value) -> bool {
    ["initial", "step", "minimum", "maximum"]
        .iter()
        .any(|k| item.get(*k).is_some_and(Value::is_string))
}
fn handle(
    conn: &mut Conn,
    id: u64,
    domain: &str,
    action: &str,
    msg: &Map<String, Value>,
    order: &[String],
) -> Result<(), Invalid> {
    let components = &conn.shared.config.components;
    let inputs = if domain == COUNTER {
        &components.counter
    } else if domain == DATETIME {
        &components.input_datetime
    } else if domain == SELECT {
        &components.input_select
    } else if domain == NUMBER {
        &components.input_number
    } else if domain == TEXT {
        &components.input_text
    } else if domain == BUTTON {
        &components.input_button
    } else {
        &components.input_boolean
    };
    if matches!(action, "list" | "subscribe") {
        only_keys(msg, &[])?;
        if action == "list" {
            let items = inputs.list();
            if domain == COUNTER
                && items
                    .as_array()
                    .is_some_and(|rows| rows.iter().any(overflows))
            {
                conn.out
                    .error(json!(id), "unknown_error", "Invalid JSON in response");
            } else {
                conn.out.result(id, items);
            }
            return Ok(());
        }
        let (initial, mut rx) = inputs.subscribe();
        conn.out.result(id, Value::Null);
        let counter = domain == COUNTER;
        if counter
            && initial
                .as_array()
                .is_some_and(|rows| rows.iter().any(|v| overflows(&v["item"])))
        {
            conn.out
                .error(json!(id), "unknown_error", "Invalid JSON in response");
        } else {
            conn.out.event(id, &initial);
        }
        let out = conn.out.clone();
        let live = Arc::new(parking_lot::Mutex::new(true));
        let task_live = live.clone();
        let task = tokio::spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(change) => {
                        let active = task_live.lock();
                        if !*active {
                            return;
                        }
                        let sent = if counter && overflows(&change["item"]) {
                            out.error(json!(id), "unknown_error", "Invalid JSON in response")
                        } else {
                            out.event(id, &json!([*change]))
                        };
                        if !sent {
                            return;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        out.overflowed();
                        return;
                    }
                    Err(_) => return,
                }
            }
        });
        conn.subs.insert(
            id,
            Subscription::Task(TaskSub {
                abort: task.abort_handle(),
                live,
            }),
        );
        return Ok(());
    }
    // HA raises a HomeAssistantError for invalid uniqueness before it
    // reports any accumulated schema errors, even for other fields.
    if domain == SELECT
        && matches!(action, "create" | "update")
        && let Some(options) = msg.get("options")
        && (options.is_object()
            || options
                .as_array()
                .is_some_and(|list| duplicate_options(list)))
    {
        conn.out.error(
            json!(id),
            "home_assistant_error",
            "Duplicate options are not allowed",
        );
        return Ok(());
    }
    let id_field = id_key(domain);
    match action {
        "create" | "update" if matches!(domain, TEXT | NUMBER) => {
            let mut keys = vec![
                "name",
                "icon",
                "min",
                "max",
                "initial",
                "mode",
                if domain == NUMBER { "step" } else { "pattern" },
                "unit_of_measurement",
            ];
            if action == "update" {
                keys.push(id_field);
            }
            only_keys(msg, &keys)
        }
        "create" | "update" if domain == COUNTER => {
            let mut keys = vec![
                "name", "initial", "icon", "step", "minimum", "maximum", "restore",
            ];
            if action == "update" {
                keys.push(id_field);
            }
            only_keys(msg, &keys)
        }
        "create" if domain == DATETIME => {
            only_keys(msg, &["name", "initial", "icon", "has_date", "has_time"])
        }
        "update" if domain == DATETIME => only_keys(
            msg,
            &[id_field, "name", "initial", "icon", "has_date", "has_time"],
        ),
        "create" if domain == SELECT => only_keys(msg, &["name", "initial", "icon", "options"]),
        "update" if domain == SELECT => {
            only_keys(msg, &[id_field, "name", "initial", "icon", "options"])
        }
        "create" if domain == BUTTON => only_keys(msg, &["name", "icon"]),
        "update" if domain == BUTTON => only_keys(msg, &[id_field, "name", "icon"]),
        "create" => only_keys(msg, &["name", "initial", "icon"]),
        "update" => only_keys(msg, &[id_field, "name", "initial", "icon"]),
        _ => only_keys(msg, &[id_field]),
    }?;
    let key = (action != "create")
        .then(|| required_str(msg, id_field))
        .transpose()?;
    let item =
        if matches!(domain, TEXT | NUMBER | SELECT | DATETIME | COUNTER) && action != "delete" {
            let mut data: Map<_, _> = msg
                .iter()
                .filter(|(k, _)| !matches!(k.as_str(), "type" | "id") && *k != id_field)
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            if domain == COUNTER {
                helper_fields(domain, &mut data)?;
            }
            let mut item = fields_without_initial(&data)?;
            if domain != COUNTER {
                helper_fields(domain, &mut data)?;
            }
            data.remove("name");
            data.remove("icon");
            item.initial = data.remove("initial");
            item.extra = data;
            Some(item)
        } else {
            (action != "delete").then(|| fields(msg)).transpose()?
        };
    if conn.principal.permission != ha_auth::Permission::Admin {
        conn.out.error(json!(id), "unauthorized", "Unauthorized");
        return Ok(());
    }
    let Some(registry) = conn
        .shared
        .config
        .registry
        .as_ref()
        .filter(|_| inputs.writable())
    else {
        super::device_registry::unwritable(conn, id, domain);
        return Ok(());
    };
    if registry.unwritable(ha_registry::ENTITY_KEY) {
        super::device_registry::unwritable(conn, id, ha_registry::ENTITY_KEY);
        return Ok(());
    }
    match inputs.edit(&conn.shared.hass, registry, key, item, order) {
        Ok(result) => {
            conn.out.result(id, result);
        }
        Err(EditError::IntegerOverflow) => {
            conn.out.error(json!(id), "unknown_error", "Unknown error");
        }
        Err(EditError::DuplicateOptions) => {
            conn.out.error(
                json!(id),
                "home_assistant_error",
                "Duplicate options are not allowed",
            );
        }
        Err(EditError::Invalid { reason, fields }) => {
            conn.out.error(
                json!(id),
                "invalid_format",
                &super::humanize(&fields, &reason),
            );
        }
        Err(EditError::NotFound) => {
            conn.out.error(
                json!(id),
                "not_found",
                &format!("Unable to find {id_field} {}", key.unwrap_or_default()),
            );
            // HA 2026.6.1 ws_delete_item falls through after ItemNotFound.
            if action == "delete" {
                conn.out.result(id, Value::Null);
            }
        }
    }
    Ok(())
}
