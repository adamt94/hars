//! HA's `user`, `pick_device` and `user_auth_confirm` steps
//! (`config_flow.py`), checked against `vectors/config_flow.json`.
//!
//! `hars` has no re-authentication flow. Adding a device again by its
//! address repairs an entry whose account no longer works: a login that
//! succeeds is tried by every entry that waits for one.

use super::DOMAIN;
use super::connect::{Conn, Found, Params, Shared, discover, try_all};
use super::device::Dev;
use super::hub::today;
use super::tpap;
use super::wire::{Credentials, Error};
use crate::config_entries::EntryState;
use crate::flow::{Cx, Field, Flow, Handler, Kind, Step, StepFuture};
use serde_json::{Map, Value, json};
use std::net::{IpAddr, Ipv4Addr};

pub(crate) static HANDLER: Handler = Handler {
    domain: DOMAIN,
    class: "TPLinkConfigFlow",
    version: 1,
    minor_version: 5,
    steps: &["user", "pick_device", "user_auth_confirm"],
    single_config_entry: false,
    new: || Box::new(Setup::default()),
};

#[derive(Default)]
struct Setup {
    /// What the picker offers.
    offered: Vec<Found>,
    host: String,
    port: Option<u16>,
    /// The device at `host`, if a discovery found it.
    found: Option<Found>,
}

fn show(
    step: &'static str,
    fields: Vec<Field>,
    errors: &[(&'static str, &'static str)],
    placeholders: Value,
) -> Step {
    let mut form = Step::form(step, fields, None);
    if let Step::Form {
        errors: e,
        description_placeholders: p,
        ..
    } = &mut form
    {
        *e = Some(
            errors
                .iter()
                .map(|(k, v)| ((*k).into(), (*v).into()))
                .collect(),
        );
        *p = placeholders.as_object().cloned();
    }
    form
}

fn user(error: Option<&str>) -> Step {
    let fields = vec![Field::optional_str("host", "")];
    match error {
        None => show("user", fields, &[], json!({})),
        Some(e) => show(
            "user",
            fields,
            &[("base", "cannot_connect")],
            json!({"error": e}),
        ),
    }
}

/// `_async_get_host_port`.
fn host_port(text: &str) -> (&str, Option<u16>) {
    let (host, port) = match text.split_once('[') {
        Some((_, rest)) => {
            let (host, rest) = rest.split_once(']').unwrap_or((rest, ""));
            (host, rest.split_once(':').map_or("", |(_, port)| port))
        }
        None => text.split_once(':').unwrap_or((text, "")),
    };
    (host, port.parse().ok().filter(|p| *p != 0))
}

/// The host as an IPv4 address to ask by UDP.
async fn resolve(host: &str) -> Option<Ipv4Addr> {
    let found = tokio::net::lookup_host((host, 0)).await.ok()?;
    found.into_iter().find_map(|a| match a.ip() {
        IpAddr::V4(ip) => Some(ip),
        IpAddr::V6(_) => None,
    })
}

impl Setup {
    fn picker(&self) -> Step {
        let options = self
            .offered
            .iter()
            .map(|f| (f.mac.clone(), f.label()))
            .collect();
        let fields = vec![Field::required("device", Kind::Select(options))];
        let mut form = Step::form("pick_device", fields, None);
        if let Step::Form { errors, .. } = &mut form {
            *errors = None;
        }
        form
    }

    /// `user_auth_confirm`, with what went wrong.
    fn auth(&self, error: Option<(&'static str, &'static str, String)>) -> Step {
        let fields = vec![
            Field::required_str("username"),
            Field::required_str("password"),
        ];
        let mut placeholders = json!({"host": self.host});
        let mut errors = Vec::new();
        if let Some((field, key, why)) = error {
            errors.push((field, key));
            placeholders["error"] = json!(why);
        }
        show("user_auth_confirm", fields, &errors, placeholders)
    }

    /// `_async_abort_entries_match`, but for an entry that waits for an
    /// account.
    fn configured(&self, cx: &Cx<'_>) -> bool {
        cx.entries.list().unwrap_or_default().iter().any(|e| {
            let data = &e.get("data").unwrap_or(&Value::Null);
            let id = e
                .get("entry_id")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let state = cx.entries.runtime(id).map(|r| r.state);
            e.get("domain").and_then(Value::as_str) == Some(DOMAIN)
                && !crate::config_entries::ignored(e)
                && !(data["connection_parameters"]["encryption_type"] == "AES"
                    && state == Some(EntryState::SetupRetry))
                && data["host"] == self.host.as_str()
                && self.port.is_none_or(|p| data["port"] == p)
                && state != Some(EntryState::SetupError)
        })
    }

    /// `_async_create_or_update_entry_from_device`.
    fn create(&self, cx: &mut Cx<'_>, params: &Params, mut conn: Conn) -> Step {
        let devs = conn.devices(cx.hass.clock().now());
        let dev: &Dev = &devs[0];
        cx.set_unique_id(&ha_registry::format_mac(&dev.mac));
        let existing = cx
            .configured()
            .filter(|e| !crate::config_entries::ignored(e));
        let existing_aes = existing.as_ref().is_some_and(|e| {
            e.get("data")
                .is_some_and(|d| d["connection_parameters"]["encryption_type"] == "AES")
        });
        // A firmware upgrade can switch AES to KLAP. Only a successful
        // login for the same MAC can replace the old credentials.
        if existing.is_some() && params.aes() && !existing_aes
            || existing_aes
                && !params.aes()
                && (!params.uses_http() || conn.credentials_hash().is_none())
        {
            return Step::abort("already_configured");
        }
        if !existing_aes
            && !params.aes()
            && let Some(abort) = cx.abort_if_unique_id_configured_updating("host", &self.host)
        {
            return abort;
        }
        let mut data = Map::new();
        data.insert("host".into(), json!(self.host));
        data.insert("alias".into(), json!(dev.alias));
        data.insert("model".into(), json!(dev.model));
        data.insert("connection_parameters".into(), params.json());
        data.insert("uses_http".into(), json!(params.uses_http()));
        if let Some(hash) = conn.credentials_hash() {
            data.insert("credentials_hash".into(), json!(hash));
        }
        if let Some(port) = self.port {
            data.insert("port".into(), json!(port));
        }
        if existing_aes && self.port.is_none() {
            // Override any old explicit port when repairing by address.
            data.insert("port".into(), json!(params.http_port.unwrap_or(80)));
        }
        if existing_aes
            && cx
                .abort_if_unique_id_configured_updating_map(data.clone())
                .is_some()
        {
            if params.aes() {
                cx.endpoints.tplink.entry_repaired();
            }
            return Step::abort("already_configured");
        }
        let title = match &dev.alias {
            Some(alias) => format!("{alias} {}", dev.model),
            None => dev.model.clone(),
        };
        Step::CreateEntry {
            title,
            data,
            options: None,
        }
    }

    /// `_async_try_connect` to the device a discovery found.
    async fn connect(
        &self,
        cx: &Cx<'_>,
        found: &Found,
        account: Option<&Credentials>,
    ) -> Result<Conn, Error> {
        let auth = account
            .filter(|_| found.params.uses_http())
            .map(|a| found.params.auth(a));
        Conn::open(&found.params, &self.host, self.port, auth, today(cx.hass)).await
    }

    fn create_with_cached_account(&self, cx: &mut Cx<'_>, params: &Params, conn: Conn) -> Step {
        let step = self.create(cx, params, conn);
        // The flow manager reloads loaded and retrying entries. An
        // authentication failure waits on the shared account instead.
        if matches!(step, Step::Abort { .. })
            && params.uses_http()
            && cx
                .configured()
                .and_then(|entry| cx.entries.runtime(entry.get("entry_id")?.as_str()?))
                .is_some_and(|r| r.state == EntryState::SetupError)
        {
            cx.endpoints.tplink.retry_account();
        }
        step
    }

    async fn start(&mut self, cx: &mut Cx<'_>, text: &str) -> Step {
        let shared = cx.endpoints.tplink.clone();
        if text.is_empty() {
            return self.search(cx, &shared).await;
        }
        let (host, port) = host_port(text);
        (self.host, self.port, self.found) = (host.to_owned(), port, None);
        if self.configured(cx) {
            return Step::abort("already_configured");
        }
        let account = shared.account();
        if let Some(ip) = resolve(host).await {
            self.found = discover(&shared, Some((ip, port)), |_| true).await.pop();
        }
        let Some(found) = self.found.clone() else {
            return match try_all(host, port, account.as_ref(), today(cx.hass)).await {
                Some((params, conn)) => self.create_with_cached_account(cx, &params, conn),
                None => self.auth(None),
            };
        };
        if found.tpap() || found.params.aes() {
            return self.auth(None);
        }
        match self.connect(cx, &found, account.as_ref()).await {
            Ok(conn) => self.create_with_cached_account(cx, &found.params, conn),
            Err(Error::Auth(_)) => self.auth(None),
            Err(e) => user(Some(&e.to_string())),
        }
    }

    async fn search(&mut self, cx: &Cx<'_>, shared: &Shared) -> Step {
        let known = cx.current_unique_ids();
        self.offered = discover(shared, None, |_| false).await;
        // What `hars` can't run isn't offered.
        self.offered
            .retain(|f| !known.contains(&f.mac) && (f.params.supported() || f.tpap()));
        match self.offered.is_empty() {
            true => Step::abort("no_devices_found"),
            false => self.picker(),
        }
    }

    async fn pick(&mut self, cx: &mut Cx<'_>, mac: &str) -> Step {
        let Some(found) = self.offered.iter().find(|f| f.mac == mac).cloned() else {
            return Step::abort("cannot_connect");
        };
        (self.host, self.port) = (found.host.clone(), found.port);
        self.found = Some(found.clone());
        cx.set_unique_id(mac);
        if found.tpap() || found.params.aes() {
            return self.auth(None);
        }
        // Discovery identified this device by MAC. An offline entry can
        // still hold the address DHCP just gave to this one.
        let account = cx.endpoints.tplink.account();
        match self.connect(cx, &found, account.as_ref()).await {
            Ok(conn) => self.create(cx, &found.params, conn),
            Err(Error::Auth(_)) => self.auth(None),
            Err(_) => Step::abort("cannot_connect"),
        }
    }

    async fn login(&mut self, cx: &mut Cx<'_>, account: Credentials) -> Step {
        let step = match self.found.clone() {
            Some(found) if found.tpap() => return self.login_tpap(cx, &found, account).await,
            Some(found) => match self.connect(cx, &found, Some(&account)).await {
                Ok(conn) => self.create(cx, &found.params, conn),
                Err(e @ Error::Auth(_)) => {
                    return self.auth(Some(("password", "invalid_auth", e.to_string())));
                }
                Err(e) => return self.auth(Some(("base", "cannot_connect", e.to_string()))),
            },
            None => match try_all(&self.host, self.port, Some(&account), today(cx.hass)).await {
                Some((params, conn)) => self.create(cx, &params, conn),
                None => {
                    let why = "try_connect_all failed".to_owned();
                    return self.auth(Some(("base", "cannot_connect", why)));
                }
            },
        };
        // Last: an entry that hears of it finds its new address.
        if !self.found.as_ref().is_some_and(|f| f.params.aes()) {
            cx.endpoints.tplink.set_account(account);
        }
        step
    }

    /// The TPAP plug's client logs in with the account itself each time, so
    /// that is kept, in a private file.
    async fn login_tpap(&self, cx: &mut Cx<'_>, found: &Found, account: Credentials) -> Step {
        let Ok(host) = found.host.parse::<Ipv4Addr>() else {
            return Step::abort("cannot_connect");
        };
        let account = tpap::Credentials {
            username: account.username,
            password: account.password,
        };
        let info = match tpap::login(host, &found.mac, &account).await {
            Ok((_, info)) => info,
            Err("invalid_auth") => {
                let why = "Check your TP-Link ID and password".to_owned();
                return self.auth(Some(("password", "invalid_auth", why)));
            }
            Err(_) => {
                let why = "Check the plug and its local address".to_owned();
                return self.auth(Some(("base", "cannot_connect", why)));
            }
        };
        cx.set_unique_id(&found.mac);
        if let Some(abort) = cx.abort_if_unique_id_configured() {
            return abort;
        }
        let Some((key, guard)) = tpap::save(cx.entries, account).await else {
            return Step::abort("cannot_connect");
        };
        *cx.pending_secret = Some(guard);
        let mut data = Map::new();
        data.insert("host".into(), json!(host));
        data.insert("alias".into(), json!(info.nickname));
        data.insert("model".into(), json!(info.model));
        data.insert("uses_http".into(), json!(true));
        data.insert("credential_id".into(), json!(key));
        Step::CreateEntry {
            title: format!("{} {}", info.nickname, info.model),
            data,
            options: None,
        }
    }
}

impl Flow for Setup {
    fn step<'a>(
        &'a mut self,
        cx: &'a mut Cx<'_>,
        step: &'a str,
        input: Option<Map<String, Value>>,
    ) -> StepFuture<'a> {
        Box::pin(async move {
            let Some(input) = input else {
                return match step {
                    "pick_device" => self.picker(),
                    "user_auth_confirm" => self.auth(None),
                    _ => user(None),
                };
            };
            let value = |k: &str| input.get(k).and_then(Value::as_str).unwrap_or_default();
            match step {
                "pick_device" => self.pick(cx, value("device")).await,
                "user_auth_confirm" => {
                    let account = Credentials {
                        username: value("username").to_owned(),
                        password: value("password").to_owned(),
                    };
                    self.login(cx, account).await
                }
                _ => self.start(cx, value("host").trim()).await,
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts_are_split_as_home_assistant_does() {
        assert_eq!(host_port("plug.local"), ("plug.local", None));
        assert_eq!(host_port("192.0.2.7:9998"), ("192.0.2.7", Some(9998)));
        assert_eq!(host_port("192.0.2.7:x"), ("192.0.2.7", None));
        assert_eq!(host_port("[2001:db8::7]"), ("2001:db8::7", None));
        assert_eq!(host_port("[2001:db8::7]:80"), ("2001:db8::7", Some(80)));
    }
}
