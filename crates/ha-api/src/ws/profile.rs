//! Profile token commands from `components/auth/__init__.py`.
use super::{Conn, Invalid, commands::required_str, only_keys};
use serde_json::{Map, Value, json};

pub(super) fn dispatch(
    conn: &mut Conn,
    id: u64,
    ty: &str,
    msg: &Map<String, Value>,
) -> Option<Result<(), Invalid>> {
    Some(match ty {
        "auth/refresh_tokens" => only_keys(msg, &[]).map(|()| {
            conn.out
                .result(id, conn.shared.auth.refresh_token_metadata(&conn.principal));
        }),
        "auth/long_lived_access_token" => create(conn, id, msg),
        "auth/delete_refresh_token" => delete(conn, id, msg),
        _ => return None,
    })
}

fn create(conn: &mut Conn, id: u64, msg: &Map<String, Value>) -> Result<(), Invalid> {
    only_keys(msg, &["client_name", "client_icon", "lifespan"])?;
    let name = required_str(msg, "client_name")?;
    let icon = msg
        .get("client_icon")
        .map(|_| required_str(msg, "client_icon"))
        .transpose()?;
    let days = match msg.get("lifespan") {
        None => return Err("required key not provided @ data['lifespan']".into()),
        Some(Value::Bool(b)) => i64::from(*b),
        Some(v) => v
            .as_i64()
            .ok_or("expected int for dictionary value @ data['lifespan']")?,
    };
    match conn
        .shared
        .auth
        .long_lived_access_token(&conn.principal, name, icon, days)
    {
        Some(token) => persist(conn, id, Value::String(token)),
        None => {
            // HA's ValueError (including duplicate names) reaches async_handle_exception.
            conn.out.error(json!(id), "unknown_error", "Unknown error");
        }
    }
    Ok(())
}

fn delete(conn: &mut Conn, id: u64, msg: &Map<String, Value>) -> Result<(), Invalid> {
    only_keys(msg, &["refresh_token_id"])?;
    let target = required_str(msg, "refresh_token_id")?;
    if conn
        .shared
        .auth
        .delete_refresh_token(&conn.principal, target)
    {
        persist(conn, id, json!({}));
    } else {
        conn.out
            .error(json!(id), "invalid_token_id", "Received invalid token");
    }
    Ok(())
}

// Keep commands ordered and bound pending saves to one per connection.
// A disconnect (including self-revocation) must not cancel the write.
fn persist(conn: &mut Conn, id: u64, result: Value) {
    let auth = conn.shared.auth.clone();
    let out = conn.out.clone();
    conn.busy = Some(super::Busy::Save(tokio::task::spawn_blocking(move || {
        match auth.save() {
            Ok(()) => out.result(id, result),
            Err(e) => {
                tracing::error!("saving auth state: {e}");
                out.error(json!(id), "unknown_error", "Unknown error")
            }
        };
        None
    })));
}
