//! Shelly's config flow (`components/shelly/config_flow.py`):
//! `user` (goes straight to `user_manual`, matching HA when no devices are
//! discovered), `user_manual` (host and port), and `credentials` (username and
//! password for Gen1, password for Gen2/Gen3/Gen4).
//!
//! Where `hars` differs from HA, on purpose:
//! - Only user-initiated flows (`source: "user"`). Background zeroconf and
//!   Bluetooth discovery/provisioning, reauth, reconfigure, and options flows
//!   are not implemented yet (`PERF.md` rule 4: no idle network scanners).
//! - Gen1 support is limited to online single-relay switches and plugs.

use super::entity::gen1;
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

    fn credentials_form(
        &self,
        username: &str,
        password: &str,
        error: Option<&'static str>,
    ) -> Step {
        let field = |name, value: &str| Field {
            default: Some(DefaultVal::Str(Cow::Owned(value.to_owned()))),
            ..Field::required_str(name)
        };
        let password = field("password", password);
        let fields = if rpc::info_gen(&self.info) == 1 {
            vec![field("username", username), password]
        } else {
            vec![password]
        };
        Step::form("credentials", fields, error)
    }

    async fn validate_and_create(
        &self,
        cx: &Cx<'_>,
        username: Option<&str>,
        password: Option<&str>,
    ) -> Result<Step, RpcError> {
        let expected_mac = self.info.get("mac").and_then(Value::as_str);
        if rpc::info_gen(&self.info) == 1 {
            let mac = expected_mac.ok_or_else(|| RpcError::Connect("missing MAC".into()))?;
            let session = tokio::time::timeout(
                rpc::DEVICE_INIT_TIMEOUT,
                gen1::connect(cx.components, &self.host, mac, username.zip(password)),
            )
            .await
            .map_err(|_| RpcError::Connect("Gen1 setup timed out".into()))??;
            let title = session
                .name()
                .ok_or_else(|| RpcError::Connect("missing name".into()))?;
            return Ok(self.entry(title.to_owned(), session.model(), 1, username, password));
        }
        let (client, snap) =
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

        Ok(self.entry(snap.device_name(), model, generation, username, password))
    }

    fn entry(
        &self,
        title: String,
        model: &str,
        generation: u64,
        username: Option<&str>,
        password: Option<&str>,
    ) -> Step {
        let mut data = Map::new();
        if let Some(u) = username {
            data.insert("username".into(), json!(u));
        }
        if let Some(p) = password {
            data.insert("password".into(), json!(p));
        }
        data.insert("host".into(), json!(self.host));
        data.insert("port".into(), json!(self.port));
        data.insert("sleep_period".into(), json!(0));
        data.insert("model".into(), json!(model));
        data.insert("gen".into(), json!(generation));

        Step::CreateEntry {
            title,
            data,
            options: None,
        }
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
        if generation == 1 {
            if port != DEFAULT_PORT {
                return Self::manual_form(Some("custom_port_not_supported"));
            }
            if info
                .get("type")
                .and_then(Value::as_str)
                .and_then(gen1::model_name)
                .is_none()
            {
                return Self::manual_form(Some("cannot_connect"));
            }
        } else if !(2..=4).contains(&generation) {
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
            return self.credentials_form("", "", None);
        }

        match self.validate_and_create(cx, None, None).await {
            Ok(step) => step,
            Err(RpcError::InvalidHost(_)) => Self::manual_form(Some("invalid_host")),
            Err(RpcError::MacMismatch { .. }) => Self::manual_form(Some("mac_address_mismatch")),
            Err(RpcError::InvalidAuth) => self.credentials_form("", "", None),
            Err(_) => Self::manual_form(Some("cannot_connect")),
        }
    }

    async fn step_credentials(&mut self, cx: &Cx<'_>, input: Option<Map<String, Value>>) -> Step {
        let Some(input) = input else {
            return self.credentials_form("", "", None);
        };
        let username = if rpc::info_gen(&self.info) == 1 {
            input
                .get("username")
                .and_then(Value::as_str)
                .unwrap_or_default()
        } else {
            "admin"
        };
        let password = input
            .get("password")
            .and_then(Value::as_str)
            .unwrap_or_default();
        match self
            .validate_and_create(cx, Some(username), Some(password))
            .await
        {
            Ok(step) => step,
            Err(RpcError::InvalidAuth) => {
                self.credentials_form(username, password, Some("invalid_auth"))
            }
            Err(RpcError::MacMismatch { .. }) => {
                self.credentials_form(username, password, Some("mac_address_mismatch"))
            }
            Err(_) => self.credentials_form(username, password, Some("cannot_connect")),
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
                "credentials" => self.step_credentials(cx, input).await,
                _ => Step::abort("unknown"),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gen1_credentials_and_entry_match_ha() {
        let v: Value = serde_json::from_str(include_str!("vectors/gen1.json")).unwrap();
        let flow = ShellyFlow {
            info: v["info"].as_object().unwrap().clone(),
            host: "127.0.0.1".into(),
            port: 80,
        };
        let Step::Form {
            schema: Some(fields),
            ..
        } = flow.credentials_form("", "", None)
        else {
            panic!("missing credentials")
        };
        assert_eq!(fields.len(), 2);
        for (field, name) in fields.iter().zip(["username", "password"]) {
            assert_eq!(field.name, name);
            assert!(field.required);
            assert_eq!(
                field.default,
                Some(DefaultVal::Str(
                    v["credentials"][name].as_str().unwrap().to_owned().into()
                ))
            );
        }
        let Step::CreateEntry { title, data, .. } = flow.entry(
            v["settings"]["name"].as_str().unwrap().into(),
            v["info"]["type"].as_str().unwrap(),
            1,
            Some("test-user"),
            Some("test-pass"),
        ) else {
            panic!("missing entry")
        };
        assert_eq!(v["submit"]["title"], title);
        assert_eq!(v["submit"]["data"], Value::Object(data));
        let mut entry = v["submit"].clone();
        entry["data"]["password"] = json!("");
        let cfg = crate::shelly::Config::of(entry.as_object().unwrap()).unwrap();
        assert_eq!(cfg.username.as_deref(), Some("test-user"));
        assert_eq!(cfg.password.as_deref(), Some(""));
    }
}
