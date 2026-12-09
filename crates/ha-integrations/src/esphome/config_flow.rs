//! ESPHome's config flow (`components/esphome/config_flow.py`):
//! `user` (host and port), `encryption_key` (Noise PSK when the device
//! requires encryption), and `authenticate` (API password when the device
//! reports `uses_password`).
//!
//! Where `hars` differs from HA, on purpose:
//! - Only user-initiated flows (`source: "user"`). Discovery flows (zeroconf,
//!   DHCP, MQTT, hassio), reauth, reconfigure, options flow, and ESPHome
//!   Dashboard key auto-retrieval are not implemented yet.
//! - Name-conflict confirmation (`name_conflict` step) is not implemented yet.

use super::client::{ApiError, ConnectParams, Session};
use super::frame::FrameError;
use super::proto::DeviceInfoResponse;
use super::{DEFAULT_PORT, DOMAIN};
use crate::flow::{Cx, DefaultVal, Field, Flow, Handler, Kind, Step, StepFuture};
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
    steps: &["user", "encryption_key", "authenticate"],
    single_config_entry: false,
    new: || Box::new(EsphomeFlow::default()),
};

#[derive(Default)]
struct EsphomeFlow {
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
        let friendly = self.display_name();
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

    fn encryption_key_form(&self, error: Option<&'static str>) -> Step {
        Step::Form {
            step_id: Cow::Borrowed("encryption_key"),
            schema: Some(vec![Field::required_str("noise_psk")]),
            errors: Some(
                error
                    .map(|e| (Cow::Borrowed("base"), Cow::Borrowed(e)))
                    .into_iter()
                    .collect(),
            ),
            description_placeholders: Some(self.name_placeholders()),
        }
    }

    fn authenticate_form(&self, error: Option<&'static str>) -> Step {
        Step::Form {
            step_id: Cow::Borrowed("authenticate"),
            schema: Some(vec![Field::required_str("password")]),
            errors: Some(
                error
                    .map(|e| (Cow::Borrowed("base"), Cow::Borrowed(e)))
                    .into_iter()
                    .collect(),
            ),
            description_placeholders: Some(self.name_placeholders()),
        }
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
                    if self.name.is_none() || changed {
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
        let mut updates = Map::new();
        if let Some(host) = &self.host {
            updates.insert("host".into(), json!(host));
        }
        if let Some(port) = self.port {
            updates.insert("port".into(), json!(port));
        }
        updates.insert(
            "noise_psk".into(),
            self.noise_psk.as_ref().map_or(Value::Null, |k| json!(k)),
        );
        if let Some(existing_title) = cx.abort_if_unique_id_configured_updating_map(updates) {
            let mut placeholders = Map::new();
            placeholders.insert("title".into(), json!(existing_title));
            placeholders.insert(
                "name".into(),
                json!(self.device_name.as_deref().unwrap_or_default()),
            );
            placeholders.insert("mac".into(), json!(mac));
            return FetchOutcome::Abort(Step::Abort {
                reason: Cow::Borrowed("already_configured_updates"),
                description_placeholders: Some(placeholders),
            });
        }
        FetchOutcome::Ok
    }

    async fn try_fetch_device_info(&mut self, cx: &mut Cx<'_>) -> Step {
        match self.fetch_device_info(cx).await {
            FetchOutcome::Abort(step) => step,
            FetchOutcome::Ok => self.authenticate_or_add(),
            FetchOutcome::Error("requires_encryption_key") => {
                // Probe once with ZERO_NOISE_PSK to learn the device name/MAC
                // from ServerHello, as HA 2026.6.1 does.
                if self.device_name.is_none() && self.noise_psk.is_none() {
                    self.noise_psk = Some(ZERO_NOISE_PSK.to_owned());
                    let _ = self.probe_device_info(cx).await;
                    self.noise_psk = None;
                }
                self.encryption_key_form(None)
            }
            FetchOutcome::Error(err) => self.user_form(Some(err)),
        }
    }

    fn authenticate_or_add(&mut self) -> Step {
        if self.device_info.as_ref().is_some_and(|i| i.uses_password) {
            return self.authenticate_form(None);
        }
        self.password = Some(String::new());
        self.create_entry()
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

    fn create_entry(&self) -> Step {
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
        let mut options = Map::new();
        options.insert("allow_service_calls".into(), json!(false));
        Step::CreateEntry {
            title: self.display_name().to_owned(),
            data,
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
            FetchOutcome::Ok => self.authenticate_or_add(),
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
            Ok(()) => self.create_entry(),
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
                _ => Step::abort("unknown_step"),
            }
        })
    }
}
