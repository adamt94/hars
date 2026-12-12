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
    let extra = msg
        .keys()
        .filter(|k| {
            !matches!(
                k.as_str(),
                "id" | "type" | "client_name" | "client_icon" | "lifespan"
            )
        })
        .map(|k| format!("extra keys not allowed @ data['{k}']"));
    let name = required_str(msg, "client_name");
    let icon = msg
        .get("client_icon")
        .map(|_| required_str(msg, "client_icon"))
        .transpose();
    let days = match msg.get("lifespan") {
        None => Err("required key not provided @ data['lifespan']".to_owned()),
        Some(Value::Bool(b)) => Ok(i64::from(*b)),
        Some(v) if v.is_u64() || v.is_i64() => Ok(v.as_i64().unwrap_or(i64::MAX)),
        Some(_) => Err("expected int for dictionary value @ data['lifespan']".to_owned()),
    };
    if extra.clone().next().is_some() || name.is_err() || icon.is_err() || days.is_err() {
        return Err([name.err(), icon.err(), days.err()]
            .into_iter()
            .flatten()
            .chain(extra)
            .collect::<Vec<_>>()
            .join("\n"));
    };
    let (name, icon, days) = (name?.to_owned(), icon?.map(str::to_owned), days?);
    save(
        conn,
        id,
        ("unknown_error", "Unknown error"),
        move |auth, caller| {
            Ok(auth
                .long_lived_access_token(caller, &name, icon.as_deref(), days)?
                .map(Value::String))
        },
    );
    Ok(())
}

fn delete(conn: &mut Conn, id: u64, msg: &Map<String, Value>) -> Result<(), Invalid> {
    only_keys(msg, &["refresh_token_id"])?;
    let target = required_str(msg, "refresh_token_id")?.to_owned();
    save(
        conn,
        id,
        ("invalid_token_id", "Received invalid token"),
        move |auth, caller| {
            Ok(auth
                .delete_refresh_token(caller, &target)?
                .then(|| json!({})))
        },
    );
    Ok(())
}

// Keep commands ordered and bound pending saves to one per connection.
// A disconnect (including self-revocation) must not cancel the write.
fn save(
    conn: &mut Conn,
    id: u64,
    failure: (&'static str, &'static str),
    change: impl FnOnce(&ha_auth::Auth, &ha_auth::Principal) -> std::io::Result<Option<Value>>
    + Send
    + 'static,
) {
    let auth = conn.shared.auth.clone();
    let caller = conn.principal.clone();
    let out = conn.out.clone();
    conn.busy = Some(super::Busy::Save(tokio::task::spawn_blocking(move || {
        match change(&auth, &caller) {
            Ok(Some(result)) => out.result(id, result),
            Ok(None) => out.error(json!(id), failure.0, failure.1),
            Err(e) => {
                tracing::error!("saving auth state: {e}");
                out.error(json!(id), "unknown_error", "Unknown error")
            }
        };
        None
    })));
}
