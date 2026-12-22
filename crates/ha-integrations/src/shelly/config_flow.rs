//! Shelly's config flow (`components/shelly/config_flow.py`):
//! `user` (goes straight to `user_manual`, matching HA when no devices are
//! discovered), `user_manual` (host and port), and `credentials` (password for
//! authenticated Gen2/Gen3/Gen4 RPC devices).
//!
//! Where `hars` differs from HA, on purpose:
//! - Only user-initiated flows (`source: "user"`). Background zeroconf and
//!   Bluetooth discovery/provisioning, reauth, reconfigure, and options flows
//!   are not implemented yet (`PERF.md` rule 4: no idle network scanners).
//! - Only Gen2/Gen3/Gen4 RPC devices (`gen` in 2..=4) are supported; Gen1
//!   devices fail with `cannot_connect` and a warning in the log.

use super::rpc::{self, RpcError, WsRpc};
use super::{DEFAULT_PORT, DOMAIN};
use crate::flow::{Cx, DefaultVal, Field, Flow, Handler, Kind, Step, StepFuture};
use serde_json::{Map, Value, json};
use std::borrow::Cow;

/// `ShellyConfigFlow` (`VERSION = 1`, `MINOR_VERSION = 3`).
pub static HANDLER: Handler = Handler {
    domain: DOMAIN,
    class: "ShellyConfigFlow",
    version: 1,
    minor_version: 3,
    steps: &["user", "user_manual", "credentials"],
    single_config_entry: false,
    new: || Box::new(ShellyFlow::default()),
};

#[derive(Default)]
struct ShellyFlow {
    host: String,
    port: u16,
    info: Map<String, Value>,
}

impl ShellyFlow {
    fn manual_form(error: Option<&'static str>) -> Step {
        let host = Field::required_str("host");
        let port = Field {
            name: Cow::Borrowed("port"),
            required: true,
            kind: Kind::IntRange { min: 1, max: 65535 },
            default: Some(DefaultVal::Int(i64::from(DEFAULT_PORT))),
            suggested: None,
        };
        Step::form("user_manual", vec![host, port], error)
    }

    fn credentials_form(password_default: &str, error: Option<&'static str>) -> Step {
        let password = Field {
            name: Cow::Borrowed("password"),
            required: true,
            kind: Kind::Str,
            default: Some(DefaultVal::Str(Cow::Owned(password_default.to_owned()))),
            suggested: None,
        };
        Step::form("credentials", vec![password], error)
    }

    async fn validate_and_create(
        &self,
        username: Option<&str>,
        password: Option<&str>,
    ) -> Result<Step, RpcError> {
        let expected_mac = self.info.get("mac").and_then(Value::as_str);
        let (mut client, snap) =
            WsRpc::connect_and_init(&self.host, self.port, username, password, expected_mac)
                .await?;
        client.close().await;

        let model = snap.model();
        if model.is_empty() {
            return Ok(Step::abort("firmware_not_fully_provisioned"));
        }

        let generation = snap.generation();
        if !(2..=4).contains(&generation) {
            tracing::warn!(
                "Shelly device at {}:{} reports generation {generation}; only Gen2/Gen3/Gen4 RPC devices are supported yet",
                self.host,
                self.port
            );
            return Err(RpcError::Connect(
                "only Shelly Gen2/Gen3/Gen4 RPC devices are supported".into(),
            ));
        }

        let sleep_period = snap.sleep_period();
        if sleep_period > 0 {
            tracing::warn!(
                "Shelly device at {}:{} reports wakeup_period={sleep_period}; sleeping outbound-WS devices are not supported yet",
                self.host,
                self.port
            );
            return Err(RpcError::Connect(
                "sleeping Shelly devices are not supported yet".into(),
            ));
        }

        let mut data = Map::new();
        if let Some(u) = username {
            data.insert("username".into(), json!(u));
        }
        if let Some(p) = password {
            data.insert("password".into(), json!(p));
        }
        data.insert("host".into(), json!(self.host));
        data.insert("port".into(), json!(self.port));
        data.insert("sleep_period".into(), json!(sleep_period));
        data.insert("model".into(), json!(model));
        data.insert("gen".into(), json!(generation));

        Ok(Step::CreateEntry {
            title: snap.device_name(),
            data,
            options: None,
        })
    }

    async fn step_manual(&mut self, cx: &mut Cx<'_>, input: Option<Map<String, Value>>) -> Step {
        let Some(input) = input else {
            return Self::manual_form(None);
        };
        let host = input
            .get("host")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_owned();
        let port = input
            .get("port")
            .and_then(Value::as_u64)
            .and_then(|p| u16::try_from(p).ok())
            .unwrap_or(DEFAULT_PORT);

        let info = match rpc::get_info(&host, port, None).await {
            Ok(info) => info,
            Err(RpcError::InvalidHost(_)) => return Self::manual_form(Some("invalid_host")),
            Err(RpcError::MacMismatch { .. }) => {
                return Self::manual_form(Some("mac_address_mismatch"));
            }
            Err(_) => return Self::manual_form(Some("cannot_connect")),
        };

        let generation = rpc::info_gen(&info);
        if !(2..=4).contains(&generation) {
            tracing::warn!(
                "Shelly device at {host}:{port} reports generation {generation}; only Gen2/Gen3/Gen4 RPC devices are supported yet"
            );
            return Self::manual_form(Some("cannot_connect"));
        }

        let Some(mac) = info.get("mac").and_then(Value::as_str) else {
            return Self::manual_form(Some("cannot_connect"));
        };
        cx.set_unique_id(mac);
        if let Some(abort) = cx.abort_if_unique_id_configured_updating("host", &host) {
            return abort;
        }

        self.host = host;
        self.port = port;
        self.info = info;

        if rpc::info_auth(&self.info) {
            return Self::credentials_form("", None);
        }

        match self.validate_and_create(None, None).await {
            Ok(step) => step,
            Err(RpcError::InvalidHost(_)) => Self::manual_form(Some("invalid_host")),
            Err(RpcError::MacMismatch { .. }) => Self::manual_form(Some("mac_address_mismatch")),
            Err(RpcError::InvalidAuth) => Self::credentials_form("", None),
            Err(_) => Self::manual_form(Some("cannot_connect")),
        }
    }

    async fn step_credentials(&mut self, input: Option<Map<String, Value>>) -> Step {
        let Some(input) = input else {
            return Self::credentials_form("", None);
        };
        let password = input
            .get("password")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();

        match self
            .validate_and_create(Some("admin"), Some(&password))
            .await
        {
            Ok(step) => step,
            Err(RpcError::InvalidAuth) => Self::credentials_form(&password, Some("invalid_auth")),
            Err(RpcError::MacMismatch { .. }) => {
                Self::credentials_form(&password, Some("mac_address_mismatch"))
            }
            Err(_) => Self::credentials_form(&password, Some("cannot_connect")),
        }
    }
}

impl Flow for ShellyFlow {
    fn step<'a>(
        &'a mut self,
        cx: &'a mut Cx<'_>,
        step_id: &'a str,
        input: Option<Map<String, Value>>,
    ) -> StepFuture<'a> {
        Box::pin(async move {
            match step_id {
                "user" => self.step_manual(cx, None).await,
                "user_manual" => self.step_manual(cx, input).await,
                "credentials" => self.step_credentials(input).await,
                _ => Step::abort("unknown"),
            }
        })
    }
}
