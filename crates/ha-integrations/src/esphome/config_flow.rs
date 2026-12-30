//! ESPHome's config flow (`components/esphome/config_flow.py`):
//! `user` (host and port), `encryption_key` (Noise PSK when the device
//! requires encryption), and `authenticate` (API password when the device
//! reports `uses_password`). For an entry that exists: `reauth` (its device
//! refused the key or the password), `reconfigure` (its address) and the
//! options (`init`).
//!
//! Where `hars` differs from HA, on purpose:
//! - Discovery flows (zeroconf, DHCP, MQTT, hassio) and retrieving a key from
//!   the ESPHome Dashboard or HA's key storage are not implemented yet.
//! - The `name_conflict` menu is not implemented yet: a new device with the
//!   name of another is added beside it, and reconfiguring an entry to a
//!   replacement with its name ends as with any other device.
//! - The Bluetooth scanning mode is offered if it is saved, or while the
//!   device is connected; not between its connections.

use super::client::{ApiError, ConnectParams, Session};
use super::frame::FrameError;
use super::proto::DeviceInfoResponse;
use super::proxy::{DEFAULT_MODE, MODE_OPTION, MODES};
use super::{DEFAULT_PORT, DOMAIN};
use crate::flow::{
    Cx, DefaultVal, Field, Flow, Handler, Kind, SOURCE_REAUTH, SOURCE_RECONFIGURE, Selector, Step,
    StepFuture,
};
use serde_json::{Map, Value, json};
use std::borrow::Cow;

const ZERO_NOISE_PSK: &str = "MDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDA=";
const DEFAULT_NAME: &str = "ESPHome";

/// `EsphomeFlowHandler` (`VERSION = 1`, `MINOR_VERSION = 1`).
pub static HANDLER: Handler = Handler {
    domain: DOMAIN,
    class: "EsphomeFlowHandler",
    version: 1,
    minor_version: 1,
    steps: &[
        "user",
        "encryption_key",
        "authenticate",
        SOURCE_REAUTH,
        "reauth_confirm",
        "reauth_encryption_removed_confirm",
        SOURCE_RECONFIGURE,
        "init",
    ],
    single_config_entry: false,
    new: || Box::new(EsphomeFlow::default()),
};

/// A flow for an entry: `reauth`, `reconfigure`, or else its options.
pub fn of_entry(source: &str, entry: &Map<String, Value>) -> Box<dyn Flow> {
    let reauth = match source {
        SOURCE_REAUTH => true,
        SOURCE_RECONFIGURE => false,
        _ => return Box::new(OptionsFlow::new(entry)),
    };
    let of = Existing {
        reauth,
        entry_id: text(entry, "entry_id").unwrap_or_default(),
        title: text(entry, "title").unwrap_or_default(),
        unique_id: text(entry, "unique_id").unwrap_or_default(),
        data: object(entry, "data"),
    };
    let port = of.data.get("port").and_then(Value::as_u64);
    let mut flow = EsphomeFlow {
        host: text(&of.data, "host"),
        port: port.and_then(|p| p.try_into().ok()).or(Some(DEFAULT_PORT)),
        device_name: text(&of.data, "device_name"),
        ..Default::default()
    };
    if reauth {
        flow.password = text(&of.data, "password");
        flow.name = Some(of.title.clone());
    } else {
        flow.noise_psk = text(&of.data, "noise_psk");
    }
    flow.of = Some(of);
    Box::new(flow)
}

fn text(of: &Map<String, Value>, key: &str) -> Option<String> {
    of.get(key)?.as_str().map(str::to_owned)
}

fn object(of: &Map<String, Value>, key: &str) -> Map<String, Value> {
    let object = of.get(key).and_then(Value::as_object);
    object.cloned().unwrap_or_default()
}

/// The entry a flow is for.
struct Existing {
    /// Or reconfigure.
    reauth: bool,
    entry_id: String,
    title: String,
    unique_id: String,
    data: Map<String, Value>,
}

#[derive(Default)]
struct EsphomeFlow {
    of: Option<Existing>,
    host: Option<String>,
    port: Option<u16>,
    password: Option<String>,
    noise_psk: Option<String>,
    device_info: Option<DeviceInfoResponse>,
    device_name: Option<String>,
    device_mac: Option<String>,
    name: Option<String>,
}

enum FetchOutcome {
    Ok,
    Error(&'static str),
    Abort(Step),
}

impl EsphomeFlow {
    fn display_name(&self) -> &str {
        self.name.as_deref().unwrap_or(DEFAULT_NAME)
    }

    /// `_async_get_human_readable_name`.
    fn human_readable_name(&self) -> String {
        let mut friendly = self.display_name();
        if let Some(of) = &self.of
            && let Some(device) = self.device_name.as_deref().filter(|d| !d.is_empty())
            && (friendly == DEFAULT_NAME || friendly == device)
        {
            friendly = &of.title;
        }
        match self.device_name.as_deref() {
            None => friendly.to_owned(),
            Some(dn) if dn.is_empty() || friendly == dn => friendly.to_owned(),
            Some(dn) => format!("{friendly} ({dn})"),
        }
    }

    fn name_placeholders(&self) -> Map<String, Value> {
        let mut p = Map::new();
        p.insert("name".into(), json!(self.human_readable_name()));
        p
    }

    fn user_form(&self, error: Option<&'static str>) -> Step {
        let host_field = match &self.host {
            Some(h) => Field {
                name: Cow::Borrowed("host"),
                required: true,
                kind: Kind::Str,
                default: Some(DefaultVal::Str(Cow::Owned(h.clone()))),
                suggested: None,
            },
            None => Field::required_str("host"),
        };
        let port_field = Field::optional_int_range(
            "port",
            i64::from(self.port.unwrap_or(DEFAULT_PORT)),
            1,
            65535,
        );
        Step::form("user", vec![host_field, port_field], error)
    }

    /// A form that asks for one thing, and names the device.
    fn ask(&self, step_id: &'static str, field: &'static str, error: Option<&'static str>) -> Step {
        let error = error.map(|e| (Cow::Borrowed("base"), Cow::Borrowed(e)));
        Step::Form {
            step_id: Cow::Borrowed(step_id),
            schema: Some(vec![Field::required_str(field)]),
            errors: Some(error.into_iter().collect()),
            description_placeholders: Some(self.name_placeholders()),
        }
    }

    fn encryption_key_form(&self, error: Option<&'static str>) -> Step {
        self.ask("encryption_key", "noise_psk", error)
    }

    fn authenticate_form(&self, error: Option<&'static str>) -> Step {
        self.ask("authenticate", "password", error)
    }

    async fn probe_device_info(&mut self, cx: &Cx<'_>) -> Result<(), &'static str> {
        let host = self.host.as_deref().unwrap_or_default();
        let port = self.port.unwrap_or(DEFAULT_PORT);
        let params = ConnectParams {
            host,
            port,
            password: self.password.as_deref(),
            noise_psk: self.noise_psk.as_deref(),
            expected_name: None,
            expected_mac: None,
        };
        let mut session = match Session::connect(&cx.endpoints.esphome, &params, false).await {
            Ok(s) => s,
            Err(err) => return Err(self.classify_connect_error(err)),
        };
        let res = session.device_info(Some(cx.hass)).await;
        session.disconnect_gracefully().await;
        match res {
            Ok(info) => {
                self.device_mac = Some(ha_registry::format_mac(&info.mac_address));
                self.device_name = Some(info.name.clone());
                self.name = Some(if !info.friendly_name.is_empty() {
                    info.friendly_name.clone()
                } else {
                    info.name.clone()
                });
                self.device_info = Some(info);
                Ok(())
            }
            Err(err) => Err(self.classify_connect_error(err)),
        }
    }

    fn classify_connect_error(&mut self, err: ApiError) -> &'static str {
        match err {
            ApiError::InvalidAuth => "invalid_auth",
            ApiError::Frame(FrameError::RequiresEncryption) => "requires_encryption_key",
            ApiError::Frame(FrameError::InvalidEncryptionKey {
                server_name,
                server_mac,
            }) => {
                if let Some(sn) = server_name {
                    let changed = self.device_name.as_deref() != Some(sn.as_str());
                    self.device_name = Some(sn.clone());
                    if let Some(sm) = server_mac {
                        self.device_mac = Some(ha_registry::format_mac(&sm));
                    }
                    if changed {
                        self.name = Some(sn);
                    }
                }
                "invalid_psk"
            }
            _ => "connection_error",
        }
    }

    async fn fetch_device_info(&mut self, cx: &mut Cx<'_>) -> FetchOutcome {
        if let Err(err) = self.probe_device_info(cx).await {
            return FetchOutcome::Error(err);
        }
        let Some(mac) = self.device_mac.clone() else {
            return FetchOutcome::Error("connection_error");
        };
        cx.set_unique_id(&mac);
        if self.of.is_none()
            && let Some(abort) = self.abort_if_configured(cx)
        {
            return FetchOutcome::Abort(abort);
        }
        FetchOutcome::Ok
    }

    /// `_abort_unique_id_configured_with_details`: another entry has the
    /// device, and gets its address and key.
    fn abort_if_configured(&self, cx: &mut Cx<'_>) -> Option<Step> {
        let other = cx.configured()?;
        let mut updates = Map::new();
        if let Some(host) = &self.host {
            updates.insert("host".into(), json!(host));
        }
        if let Some(port) = self.port {
            updates.insert("port".into(), json!(port));
        }
        updates.insert("noise_psk".into(), json!(self.noise_psk));
        let title = cx.abort_if_unique_id_configured_updating_map(updates)?;
        let name = other.get("data").and_then(|data| data.get("device_name"));
        let reason = match &self.of {
            Some(of) if !of.reauth => "reconfigure_already_configured",
            _ => "already_configured_updates",
        };
        Some(abort(
            reason,
            json!({
                "title": title,
                "name": name.unwrap_or(&json!("unknown")),
                "mac": self.device_mac,
            }),
        ))
    }

    async fn try_fetch_device_info(&mut self, cx: &mut Cx<'_>) -> Step {
        match self.fetch_device_info(cx).await {
            FetchOutcome::Abort(step) => step,
            FetchOutcome::Ok => self.authenticate_or_add(cx),
            FetchOutcome::Error("requires_encryption_key") => {
                // Probe once with ZERO_NOISE_PSK to learn the device name/MAC
                // from ServerHello, as HA 2026.6.1 does.
                let none = |s: &Option<String>| s.as_deref().is_none_or(str::is_empty);
                if none(&self.device_name) && none(&self.noise_psk) {
                    self.noise_psk = Some(ZERO_NOISE_PSK.to_owned());
                    let _ = self.probe_device_info(cx).await;
                    self.noise_psk = None;
                }
                self.encryption_key_form(None)
            }
            FetchOutcome::Error(err) => self.user_form(Some(err)),
        }
    }

    fn authenticate_or_add(&mut self, cx: &mut Cx<'_>) -> Step {
        if self.device_info.as_ref().is_some_and(|i| i.uses_password) {
            return self.authenticate_form(None);
        }
        self.password = Some(String::new());
        self.validated(cx)
    }

    async fn try_login(&self, cx: &Cx<'_>) -> Result<(), &'static str> {
        let host = self.host.as_deref().unwrap_or_default();
        let port = self.port.unwrap_or(DEFAULT_PORT);
        let params = ConnectParams {
            host,
            port,
            password: self.password.as_deref(),
            noise_psk: self.noise_psk.as_deref(),
            expected_name: None,
            expected_mac: None,
        };
        let mut session = match Session::connect(&cx.endpoints.esphome, &params, true).await {
            Ok(s) => s,
            Err(ApiError::InvalidAuth) => return Err("invalid_auth"),
            Err(_) => return Err("connection_error"),
        };
        // Round-trip a ping so any `AuthenticationResponse(invalid_password=true)`
        // sent right after `HelloResponse` (including for an empty password) is
        // surfaced before we accept the credentials.
        let ping_res = session.ping(Some(cx.hass)).await;
        session.disconnect_gracefully().await;
        match ping_res {
            Ok(()) => Ok(()),
            Err(ApiError::InvalidAuth) => Err("invalid_auth"),
            Err(_) => Err("connection_error"),
        }
    }

    /// `_async_validated_connection`.
    fn validated(&self, cx: &mut Cx<'_>) -> Step {
        let Some(of) = &self.of else {
            return self.create_entry();
        };
        let same = self.device_mac.as_deref() == Some(of.unique_id.as_str());
        if !same && let Some(abort) = self.abort_if_configured(cx) {
            return abort;
        }
        if !of.reauth
            && let Some(title) = cx.other_entry_with_data(
                &of.entry_id,
                "device_name",
                self.device_name.as_deref().unwrap_or_default(),
            )
        {
            return abort(
                "reconfigure_name_conflict",
                json!({
                    "name": of.data.get("device_name"),
                    "host": self.host,
                    "expected_mac": ha_registry::format_mac(&of.unique_id),
                    "existing_title": title,
                }),
            );
        }
        if !same {
            return self.wrong_device(of);
        }
        let mut data = of.data.clone();
        data.extend(self.config_data());
        Step::CreateEntry {
            title: of.title.clone(),
            data,
            options: None,
        }
    }

    /// `_async_abort_wrong_device`: another device answers at the address.
    fn wrong_device(&self, of: &Existing) -> Step {
        let reason = if of.reauth {
            "reauth_unique_id_changed"
        } else {
            "reconfigure_unique_id_changed"
        };
        abort(
            reason,
            json!({
                "name": of.data.get("device_name").unwrap_or(&json!(of.title)),
                "host": self.host,
                "expected_mac": ha_registry::format_mac(&of.unique_id),
                "unexpected_mac": self.device_mac,
                "unexpected_device_name": self.device_name,
            }),
        )
    }

    /// `_async_make_config_data`.
    fn config_data(&self) -> Map<String, Value> {
        let mut data = Map::new();
        data.insert(
            "host".into(),
            json!(self.host.as_deref().unwrap_or_default()),
        );
        data.insert("port".into(), json!(self.port.unwrap_or(DEFAULT_PORT)));
        data.insert(
            "password".into(),
            json!(self.password.as_deref().unwrap_or_default()),
        );
        data.insert(
            "noise_psk".into(),
            json!(self.noise_psk.as_deref().unwrap_or_default()),
        );
        data.insert(
            "device_name".into(),
            json!(self.device_name.as_deref().unwrap_or_default()),
        );
        data
    }

    fn create_entry(&self) -> Step {
        let mut options = Map::new();
        options.insert("allow_service_calls".into(), json!(false));
        Step::CreateEntry {
            title: self.display_name().to_owned(),
            data: self.config_data(),
            options: Some(options),
        }
    }

    async fn step_user(&mut self, cx: &mut Cx<'_>, input: Option<Map<String, Value>>) -> Step {
        let Some(input) = input else {
            return self.user_form(None);
        };
        self.host = input.get("host").and_then(Value::as_str).map(str::to_owned);
        self.port = input
            .get("port")
            .and_then(Value::as_i64)
            .and_then(|p| u16::try_from(p).ok())
            .or(Some(DEFAULT_PORT));
        self.try_fetch_device_info(cx).await
    }

    /// `async_step_reauth`: see what the device wants now.
    async fn step_reauth(&mut self, cx: &mut Cx<'_>) -> Step {
        let error = match self.fetch_device_info(cx).await {
            FetchOutcome::Abort(step) => return step,
            FetchOutcome::Ok => None,
            FetchOutcome::Error(error) => Some(error),
        };
        let uses_password = self.device_info.as_ref().is_some_and(|i| i.uses_password);
        let set = |s: &Option<String>| s.as_deref().is_some_and(|s| !s.is_empty());
        if error.is_none() && !uses_password && set(&self.password) {
            return self.authenticate_or_add(cx);
        }
        if error == Some("invalid_auth") || (error.is_none() && uses_password) {
            return self.authenticate_form(None);
        }
        if let Some(of) = &self.of
            && error.is_none()
            && set(&text(&of.data, "noise_psk"))
        {
            // It no longer encrypts, if it is the same device.
            let expected = ha_registry::format_mac(&of.unique_id);
            if !expected.is_empty() && self.device_mac.as_deref() != Some(expected.as_str()) {
                return self.wrong_device(of);
            }
            return self.encryption_removed_form();
        }
        self.reauth_form(None)
    }

    fn reauth_form(&self, error: Option<&'static str>) -> Step {
        self.ask("reauth_confirm", "noise_psk", error)
    }

    fn encryption_removed_form(&self) -> Step {
        Step::Form {
            step_id: Cow::Borrowed("reauth_encryption_removed_confirm"),
            schema: None,
            errors: None,
            description_placeholders: Some(self.name_placeholders()),
        }
    }

    async fn step_reauth_confirm(
        &mut self,
        cx: &mut Cx<'_>,
        input: Option<Map<String, Value>>,
    ) -> Step {
        let Some(input) = input else {
            return self.reauth_form(None);
        };
        self.noise_psk = text(&input, "noise_psk");
        match self.fetch_device_info(cx).await {
            FetchOutcome::Abort(step) => step,
            FetchOutcome::Ok => self.authenticate_or_add(cx),
            FetchOutcome::Error(error) => self.reauth_form(Some(error)),
        }
    }

    async fn step_encryption_key(
        &mut self,
        cx: &mut Cx<'_>,
        input: Option<Map<String, Value>>,
    ) -> Step {
        let Some(input) = input else {
            return self.encryption_key_form(None);
        };
        self.noise_psk = input
            .get("noise_psk")
            .and_then(Value::as_str)
            .map(str::to_owned);
        match self.fetch_device_info(cx).await {
            FetchOutcome::Abort(step) => step,
            FetchOutcome::Ok => self.authenticate_or_add(cx),
            FetchOutcome::Error(err) => self.encryption_key_form(Some(err)),
        }
    }

    async fn step_authenticate(
        &mut self,
        cx: &mut Cx<'_>,
        input: Option<Map<String, Value>>,
    ) -> Step {
        let Some(input) = input else {
            return self.authenticate_form(None);
        };
        self.password = input
            .get("password")
            .and_then(Value::as_str)
            .map(str::to_owned);
        match self.try_login(cx).await {
            Ok(()) => self.validated(cx),
            Err(err) => self.authenticate_form(Some(err)),
        }
    }
}

impl Flow for EsphomeFlow {
    fn step<'a>(
        &'a mut self,
        cx: &'a mut Cx<'_>,
        step_id: &'a str,
        input: Option<Map<String, Value>>,
    ) -> StepFuture<'a> {
        Box::pin(async move {
            match step_id {
                "user" => self.step_user(cx, input).await,
                "encryption_key" => self.step_encryption_key(cx, input).await,
                "authenticate" => self.step_authenticate(cx, input).await,
                SOURCE_REAUTH => self.step_reauth(cx).await,
                "reauth_confirm" => self.step_reauth_confirm(cx, input).await,
                "reauth_encryption_removed_confirm" if input.is_some() => {
                    self.noise_psk = None;
                    self.validated(cx)
                }
                "reauth_encryption_removed_confirm" => self.encryption_removed_form(),
                SOURCE_RECONFIGURE => self.user_form(None),
                _ => Step::abort("unknown_step"),
            }
        })
    }

    fn title_name(&self) -> Option<String> {
        self.name.is_some().then(|| self.human_readable_name())
    }
}

fn abort(reason: &'static str, placeholders: Value) -> Step {
    Step::Abort {
        reason: Cow::Borrowed(reason),
        description_placeholders: placeholders.as_object().cloned(),
    }
}

/// `OptionsFlowHandler`, with the options the entry has.
struct OptionsFlow {
    options: Map<String, Value>,
    /// The entry's Bluetooth proxy, if it has one.
    scanner: String,
}

impl OptionsFlow {
    fn new(entry: &Map<String, Value>) -> Self {
        let mac = object(entry, "data").remove("bluetooth_mac_address");
        let mac = mac.or_else(|| entry.get("unique_id").cloned());
        Self {
            options: object(entry, "options"),
            scanner: mac
                .as_ref()
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
        }
    }
}

impl Flow for OptionsFlow {
    fn step<'a>(
        &'a mut self,
        cx: &'a mut Cx<'_>,
        _: &'a str,
        input: Option<Map<String, Value>>,
    ) -> StepFuture<'a> {
        let field = |name, default| Field {
            name: Cow::Borrowed(name),
            required: true,
            kind: Kind::Bool,
            default: Some(DefaultVal::Bool(
                self.options.get(name).map_or(default, |v| v == true),
            )),
            suggested: None,
        };
        let step = match input {
            None => {
                // An entry from before the option had what it allows now.
                let mut schema = vec![
                    field("allow_service_calls", true),
                    field("subscribe_logs", false),
                ];
                let mode = self.options.get(MODE_OPTION);
                if mode.is_some() || cx.components.bluetooth.has_modes(&self.scanner) {
                    let mode = mode.and_then(Value::as_str).unwrap_or(DEFAULT_MODE);
                    schema.push(Field::required_selector(
                        MODE_OPTION,
                        Selector::Select {
                            options: MODES,
                            translation_key: Some(MODE_OPTION),
                        },
                        DefaultVal::Str(mode.to_owned().into()),
                    ));
                }
                Step::Form {
                    step_id: Cow::Borrowed("init"),
                    schema: Some(schema),
                    errors: None,
                    description_placeholders: None,
                }
            }
            Some(data) => Step::CreateEntry {
                title: String::new(),
                data,
                options: None,
            },
        };
        Box::pin(std::future::ready(step))
    }
}
