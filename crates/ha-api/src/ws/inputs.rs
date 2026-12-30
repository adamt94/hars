//! DictStorageCollectionWebsocket for toggle and button helpers.
use super::{Conn, Invalid, Subscription, TaskSub, commands::required_str, only_keys};
use ha_components::inputs::{BOOLEAN, BUTTON, Item, boolean, id_key};
use serde_json::{Map, Value, json};
use std::sync::Arc;

fn fields(msg: &Map<String, Value>) -> Result<Item, Invalid> {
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
    let initial = msg
        .get("initial")
        .map(boolean)
        .transpose()
        .map_err(|e| format!("{e} for dictionary value @ data['initial']"))?;
    Ok(Item {
        id: String::new(),
        name: Some(name.into()),
        icon,
        initial,
        extra: Default::default(),
    })
}

pub(super) fn dispatch(
    conn: &mut Conn,
    id: u64,
    ty: &str,
    msg: &Map<String, Value>,
) -> Option<Result<(), Invalid>> {
    let (domain, action) = ty.split_once('/')?;
    if !matches!(domain, BOOLEAN | BUTTON) {
        return None;
    }
    if !matches!(
        action,
        "list" | "subscribe" | "create" | "update" | "delete"
    ) {
        return None;
    }
    Some(handle(conn, id, domain, action, msg))
}

fn handle(
    conn: &mut Conn,
    id: u64,
    domain: &str,
    action: &str,
    msg: &Map<String, Value>,
) -> Result<(), Invalid> {
    let components = &conn.shared.config.components;
    let inputs = if domain == BUTTON {
        &components.input_button
    } else {
        &components.input_boolean
    };
    if matches!(action, "list" | "subscribe") {
        only_keys(msg, &[])?;
        if action == "list" {
            conn.out.result(id, inputs.list());
            return Ok(());
        }
        let (initial, mut rx) = inputs.subscribe();
        conn.out.result(id, Value::Null);
        conn.out.event(id, &initial);
        let out = conn.out.clone();
        let live = Arc::new(parking_lot::Mutex::new(true));
        let task_live = live.clone();
        let task = tokio::spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(change) => {
                        let active = task_live.lock();
                        if !*active || !out.event(id, &json!([*change])) {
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
    let id_field = id_key(domain);
    match action {
        "create" if domain == BUTTON => only_keys(msg, &["name", "icon"]),
        "update" if domain == BUTTON => only_keys(msg, &[id_field, "name", "icon"]),
        "create" => only_keys(msg, &["name", "initial", "icon"]),
        "update" => only_keys(msg, &[id_field, "name", "initial", "icon"]),
        _ => only_keys(msg, &[id_field]),
    }?;
    let key = (action != "create")
        .then(|| required_str(msg, id_field))
        .transpose()?;
    let item = (action != "delete").then(|| fields(msg)).transpose()?;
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
    if let Some(result) = inputs.edit(&conn.shared.hass, registry, key, item) {
        conn.out.result(id, result);
    } else {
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
    Ok(())
}
