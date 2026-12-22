//! Shelly Gen2/Gen3/Gen4 local HTTP (`/shelly`) and WebSocket RPC (`/rpc`)
//! client, mirroring `aioshelly==13.26.1` (`common.py`, `rpc_device/wsrpc.py`,
//! `rpc_device/device.py`).

use base64::Engine as _;
use futures_util::{SinkExt, StreamExt};
use rand::RngCore;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::VecDeque;
use std::net::IpAddr;
use std::time::Duration;
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{Message, protocol::WebSocketConfig},
};

/// `aioshelly.const.DEVICE_IO_TIMEOUT`.
pub const DEVICE_IO_TIMEOUT: Duration = Duration::from_secs(10);
/// `aioshelly.const.DEVICE_INIT_TIMEOUT`.
pub const DEVICE_INIT_TIMEOUT: Duration = Duration::from_secs(30);
/// `aioshelly.const.WS_HEARTBEAT`.
pub const WS_HEARTBEAT: Duration = Duration::from_secs(55);

const CLIENT_SRC: &str = "hars-shelly";

/// Errors from Shelly HTTP or WebSocket RPC communication.
#[derive(Debug, thiserror::Error)]
pub enum RpcError {
    #[error("invalid host: {0}")]
    InvalidHost(String),
    #[error("connection error: {0}")]
    Connect(String),
    #[error("invalid authentication")]
    InvalidAuth,
    #[error("MAC address mismatch: expected {expected}, got {actual}")]
    MacMismatch { expected: String, actual: String },
    #[error("RPC error {code}: {message}")]
    Call { code: i64, message: String },
}

/// Format a host for use in a URL (`[v6]` for IPv6, verbatim otherwise),
/// matching `components/shelly/utils.py::get_host`.
pub fn format_host(host: &str) -> String {
    let trimmed = host.trim_matches(['[', ']']);
    match trimmed.parse::<IpAddr>() {
        Ok(IpAddr::V6(_)) => format!("[{trimmed}]"),
        _ => host.to_owned(),
    }
}

/// Basic validation of a user-entered host string before building a URL.
pub fn validate_host(host: &str) -> Result<String, RpcError> {
    let h = host.trim();
    if h.is_empty()
        || h.contains('/')
        || h.contains('?')
        || h.contains('#')
        || h.contains('@')
        || h.contains(char::is_whitespace)
    {
        return Err(RpcError::InvalidHost(host.to_owned()));
    }
    Ok(h.to_owned())
}

/// Result of `GET http://<host>:<port>/shelly` (`aioshelly.common.get_info`).
pub async fn get_info(
    host: &str,
    port: u16,
    expected_mac: Option<&str>,
) -> Result<Map<String, Value>, RpcError> {
    let host = validate_host(host)?;
    let url = format!("http://{}:{port}/shelly", format_host(&host));
    // Short-lived client: holds nothing while idle (`PERF.md` rule 7).
    let client = ha_http::Client::builder(crate::USER_AGENT)
        .build()
        .map_err(|e| RpcError::Connect(e.to_string()))?;
    let resp = timeout(DEVICE_IO_TIMEOUT, client.get(&url, &[]))
        .await
        .map_err(|_| RpcError::Connect("GET /shelly timed out".into()))?
        .map_err(|e| match e {
            ha_http::Error::Url(msg) => RpcError::InvalidHost(msg),
            other => RpcError::Connect(other.to_string()),
        })?;
    if !resp.status.is_success() {
        return Err(RpcError::Connect(format!("HTTP {}", resp.status)));
    }
    let map: Map<String, Value> = serde_json::from_slice(&resp.body)
        .map_err(|e| RpcError::Connect(format!("invalid /shelly JSON: {e}")))?;
    let Some(mac) = map.get("mac").and_then(Value::as_str) else {
        return Err(RpcError::Connect("missing mac in /shelly response".into()));
    };
    if let Some(expected) = expected_mac
        && !expected.eq_ignore_ascii_case(mac)
    {
        return Err(RpcError::MacMismatch {
            expected: expected.to_owned(),
            actual: mac.to_owned(),
        });
    }
    Ok(map)
}

/// Device generation from `/shelly` info (`get_info_gen`).
pub fn info_gen(info: &Map<String, Value>) -> u64 {
    info.get("gen").and_then(Value::as_u64).unwrap_or(1)
}

/// Whether `/shelly` info indicates authentication is enabled (`get_info_auth`).
pub fn info_auth(info: &Map<String, Value>) -> bool {
    info.get("auth").and_then(Value::as_bool).unwrap_or(false)
        || info
            .get("auth_en")
            .and_then(Value::as_bool)
            .unwrap_or(false)
}

/// Deep-merge `source` into `dest`, matching `aioshelly.rpc_device.device.mergedicts`.
pub fn merge_dicts(dest: &mut Map<String, Value>, source: Map<String, Value>) {
    for (k, v) in source {
        match (dest.get_mut(&k), v) {
            (Some(Value::Object(target)), Value::Object(src)) => merge_dicts(target, src),
            (Some(slot @ Value::Null), Value::Object(src)) => {
                let mut target = Map::new();
                merge_dicts(&mut target, src);
                *slot = Value::Object(target);
            }
            (_, v) => {
                dest.insert(k, v);
            }
        }
    }
}

fn sha256_hex(s: &str) -> String {
    let digest = Sha256::digest(s.as_bytes());
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// `SHA256("dummy_method:dummy_uri")` as specified by Shelly Gen2+ RPC Digest Auth.
const HA2_HEX: &str = "6370ec69915103833b5222b368555393393f098bfbfbb59f47e0590af135f062";

/// Shelly Gen2/3/4 SHA-256 Digest auth state (`aioshelly.rpc_device.wsrpc.AuthData`).
#[derive(Debug, Clone)]
pub struct AuthData {
    realm: String,
    username: String,
    ha1: String,
    nonce: Option<Value>,
    nc: u64,
}

impl AuthData {
    pub fn new(realm: impl Into<String>, username: impl Into<String>, password: &str) -> Self {
        let realm = realm.into();
        let username = username.into();
        let ha1 = sha256_hex(&format!("{username}:{realm}:{password}"));
        Self {
            realm,
            username,
            ha1,
            nonce: None,
            nc: 0,
        }
    }

    pub fn update_challenge(&mut self, challenge: &Map<String, Value>) -> Result<(), RpcError> {
        let algo = challenge
            .get("algorithm")
            .and_then(Value::as_str)
            .unwrap_or("");
        if algo != "SHA-256" {
            return Err(RpcError::InvalidAuth);
        }
        let Some(nonce) = challenge.get("nonce").cloned() else {
            return Err(RpcError::InvalidAuth);
        };
        let nc = match challenge.get("nc") {
            Some(Value::Number(n)) => n.as_u64().unwrap_or(1),
            Some(Value::String(s)) => s.parse::<u64>().unwrap_or(1),
            _ => 1,
        };
        self.nonce = Some(nonce);
        self.nc = nc;
        Ok(())
    }

    fn nonce_str(v: &Value) -> String {
        match v {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        }
    }

    pub fn build_frame(&mut self) -> Option<Value> {
        let nonce = self.nonce.clone()?;
        let mut raw = [0u8; 16];
        rand::rng().fill_bytes(&mut raw);
        let cnonce = base64::engine::general_purpose::STANDARD.encode(raw);
        Some(self.build_frame_with_cnonce(&nonce, &cnonce))
    }

    fn build_frame_with_cnonce(&mut self, nonce: &Value, cnonce: &str) -> Value {
        let nc = self.nc;
        let nonce_s = Self::nonce_str(nonce);
        let response = sha256_hex(&format!(
            "{}:{nonce_s}:{nc}:{cnonce}:auth:{HA2_HEX}",
            self.ha1
        ));
        self.nc = self.nc.saturating_add(1);
        json!({
            "realm": self.realm,
            "username": self.username,
            "nonce": nonce,
            "nc": nc,
            "cnonce": cnonce,
            "response": response,
            "algorithm": "SHA-256",
        })
    }
}

/// Push notification delivered over the Shelly WebSocket RPC stream.
#[derive(Debug, Clone)]
pub enum Notification {
    FullStatus(Map<String, Value>),
    Status(Map<String, Value>),
    Event(Vec<Value>),
}

/// Snapshot obtained during `WsRpc::connect_and_init`.
#[derive(Debug, Clone)]
pub struct InitSnapshot {
    pub info: Map<String, Value>,
    pub config: Map<String, Value>,
    pub status: Map<String, Value>,
}

impl InitSnapshot {
    pub fn mac(&self) -> &str {
        self.info
            .get("mac")
            .and_then(Value::as_str)
            .unwrap_or_default()
    }

    pub fn hostname(&self) -> &str {
        self.info
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default()
    }

    pub fn model(&self) -> &str {
        self.info
            .get("jwt")
            .and_then(|j| j.get("p"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .or_else(|| self.info.get("model").and_then(Value::as_str))
            .unwrap_or_default()
    }

    pub fn xmod_model_name(&self) -> Option<&str> {
        self.info
            .get("jwt")
            .and_then(|j| j.get("n"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
    }

    pub fn generation(&self) -> u64 {
        info_gen(&self.info)
    }

    pub fn firmware_version(&self) -> &str {
        self.info
            .get("fw_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
    }

    pub fn device_name(&self) -> String {
        self.config
            .get("sys")
            .and_then(|s| s.get("device"))
            .and_then(|d| d.get("name"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| self.hostname())
            .to_owned()
    }

    pub fn sleep_period(&self) -> u64 {
        self.status
            .get("sys")
            .and_then(|s| s.get("wakeup_period"))
            .and_then(Value::as_u64)
            .unwrap_or(0)
    }
}

/// Active WebSocket RPC client for one Shelly Gen2/Gen3/Gen4 device.
pub struct WsRpc {
    ws: WebSocketStream<TcpStream>,
    auth: Option<AuthData>,
    dst: Option<String>,
    next_id: u64,
    queued: VecDeque<Notification>,
}

impl WsRpc {
    /// Connect to `ws://<host>:<port>/rpc` and run HA's initialization calls:
    /// `Shelly.GetDeviceInfo`, `Shelly.GetConfig`, `Shelly.GetStatus`.
    pub async fn connect_and_init(
        host: &str,
        port: u16,
        username: Option<&str>,
        password: Option<&str>,
        expected_mac: Option<&str>,
    ) -> Result<(Self, InitSnapshot), RpcError> {
        let host = validate_host(host)?;
        let ws = timeout(DEVICE_INIT_TIMEOUT, async {
            let stream = ha_http::stream::connect_tcp(
                host.trim_matches(['[', ']']),
                port,
                DEVICE_IO_TIMEOUT,
            )
            .await
            .map_err(|e| RpcError::Connect(e.to_string()))?;
            let cfg = WebSocketConfig::default()
                .read_buffer_size(8192)
                .write_buffer_size(0)
                .max_message_size(Some(8 << 20))
                .max_frame_size(Some(8 << 20));
            let url = format!("ws://{}:{port}/rpc", format_host(&host));
            let (ws, _) = tokio_tungstenite::client_async_with_config(&url, stream, Some(cfg))
                .await
                .map_err(|e| RpcError::Connect(e.to_string()))?;
            Ok::<_, RpcError>(ws)
        })
        .await
        .map_err(|_| RpcError::Connect("connect timed out".into()))??;

        let mut client = Self {
            ws,
            auth: None,
            dst: None,
            next_id: 0,
            queued: VecDeque::new(),
        };

        let info_val = client
            .call("Shelly.GetDeviceInfo", None, DEVICE_INIT_TIMEOUT)
            .await?;
        let info = info_val
            .as_object()
            .cloned()
            .ok_or_else(|| RpcError::Connect("GetDeviceInfo did not return object".into()))?;

        let mac = info
            .get("mac")
            .and_then(Value::as_str)
            .ok_or_else(|| RpcError::Connect("missing mac in GetDeviceInfo".into()))?;
        if let Some(expected) = expected_mac
            && !expected.eq_ignore_ascii_case(mac)
        {
            return Err(RpcError::MacMismatch {
                expected: expected.to_owned(),
                actual: mac.to_owned(),
            });
        }

        if info_auth(&info)
            && let (Some(u), Some(p)) = (username, password)
            && !u.is_empty()
            && !p.is_empty()
        {
            let realm = info
                .get("auth_domain")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .or_else(|| info.get("id").and_then(Value::as_str))
                .unwrap_or_default();
            client.auth = Some(AuthData::new(realm, u, p));
        }

        let config = client
            .call("Shelly.GetConfig", None, DEVICE_INIT_TIMEOUT)
            .await?
            .as_object()
            .cloned()
            .ok_or_else(|| RpcError::Connect("GetConfig did not return object".into()))?;
        let status = client
            .call("Shelly.GetStatus", None, DEVICE_INIT_TIMEOUT)
            .await?
            .as_object()
            .cloned()
            .ok_or_else(|| RpcError::Connect("GetStatus did not return object".into()))?;

        Ok((
            client,
            InitSnapshot {
                info,
                config,
                status,
            },
        ))
    }

    /// Call an RPC method, retrying once on a `401` digest challenge if
    /// credentials are configured.
    pub async fn call(
        &mut self,
        method: &str,
        params: Option<Value>,
        limit: Duration,
    ) -> Result<Value, RpcError> {
        self.call_inner(method, params, limit, true).await
    }

    async fn call_inner(
        &mut self,
        method: &str,
        params: Option<Value>,
        limit: Duration,
        allow_auth_retry: bool,
    ) -> Result<Value, RpcError> {
        self.next_id += 1;
        let id = self.next_id;
        let mut frame = Map::new();
        frame.insert("id".into(), json!(id));
        frame.insert("method".into(), json!(method));
        frame.insert("src".into(), json!(CLIENT_SRC));
        if let Some(p) = &params {
            frame.insert("params".into(), p.clone());
        }
        if let Some(dst) = &self.dst {
            frame.insert("dst".into(), json!(dst));
        }
        if let Some(auth) = self.auth.as_mut().and_then(AuthData::build_frame) {
            frame.insert("auth".into(), auth);
        }

        let encoded = serde_json::to_string(&Value::Object(frame))
            .map_err(|e| RpcError::Connect(e.to_string()))?;

        let response = timeout(limit, async {
            self.ws
                .send(Message::text(encoded))
                .await
                .map_err(|e| RpcError::Connect(e.to_string()))?;
            loop {
                let frame = self.read_frame().await?;
                if let Some(notif) = self.classify_frame(&frame) {
                    self.queued.push_back(notif);
                    continue;
                }
                if frame.get("id").and_then(Value::as_u64) == Some(id) {
                    return Ok::<_, RpcError>(frame);
                }
            }
        })
        .await
        .map_err(|_| RpcError::Connect(format!("RPC {method} timed out")))??;

        if let Some(result) = response.get("result") {
            return Ok(result.clone());
        }
        let Some(err) = response.get("error").and_then(Value::as_object) else {
            return Err(RpcError::Call {
                code: 0,
                message: "bad response".into(),
            });
        };
        let code = err.get("code").and_then(Value::as_i64).unwrap_or(0);
        let msg = err
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        if code == 401 {
            if allow_auth_retry
                && let Some(auth) = &mut self.auth
                && let Ok(Value::Object(challenge)) = serde_json::from_str::<Value>(&msg)
            {
                auth.update_challenge(&challenge)?;
                return Box::pin(self.call_inner(method, params, limit, false)).await;
            }
            return Err(RpcError::InvalidAuth);
        }
        Err(RpcError::Call { code, message: msg })
    }

    /// Receive the next push notification (draining any that arrived while
    /// awaiting an RPC reply first).
    pub async fn next_notification(&mut self) -> Result<Notification, RpcError> {
        if let Some(n) = self.queued.pop_front() {
            return Ok(n);
        }
        loop {
            let frame = self.read_frame().await?;
            if let Some(notif) = self.classify_frame(&frame) {
                return Ok(notif);
            }
        }
    }

    /// Send a WebSocket ping frame (keepalive).
    pub async fn send_ping(&mut self) -> Result<(), RpcError> {
        self.ws
            .send(Message::Ping(Vec::new().into()))
            .await
            .map_err(|e| RpcError::Connect(e.to_string()))
    }

    /// Gracefully close the WebSocket connection.
    pub async fn close(&mut self) {
        let _ = timeout(Duration::from_secs(2), self.ws.close(None)).await;
    }

    fn classify_frame(&mut self, frame: &Map<String, Value>) -> Option<Notification> {
        if let Some(src) = frame.get("src").and_then(Value::as_str) {
            self.dst = Some(src.to_owned());
        }
        let method = frame.get("method").and_then(Value::as_str)?;
        // Peer-initiated RPC call with an `id` is not a notification.
        if frame.get("id").is_some_and(|v| !v.is_null()) {
            return None;
        }
        let params = frame.get("params").and_then(Value::as_object)?;
        match method {
            "NotifyFullStatus" => Some(Notification::FullStatus(params.clone())),
            "NotifyStatus" => Some(Notification::Status(params.clone())),
            "NotifyEvent" => params
                .get("events")
                .and_then(Value::as_array)
                .map(|ev| Notification::Event(ev.clone())),
            _ => None,
        }
    }

    async fn read_frame(&mut self) -> Result<Map<String, Value>, RpcError> {
        loop {
            match self.ws.next().await {
                Some(Ok(Message::Text(text))) => {
                    if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(&text) {
                        return Ok(obj);
                    }
                    tracing::debug!("shelly: ignoring non-object WS JSON frame");
                }
                Some(Ok(Message::Ping(_))) => {
                    self.ws
                        .flush()
                        .await
                        .map_err(|e| RpcError::Connect(e.to_string()))?;
                }
                Some(Ok(Message::Pong(_))) => {}
                Some(Ok(Message::Close(_))) | None => {
                    return Err(RpcError::Connect("websocket closed".into()));
                }
                Some(Err(e)) => return Err(RpcError::Connect(e.to_string())),
                Some(Ok(_)) => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digest_auth_matches_aioshelly() {
        assert_eq!(sha256_hex("dummy_method:dummy_uri"), HA2_HEX);
        let mut auth = AuthData::new("shelly1pmg3-aa11bb22cc05", "admin", "secret123");
        let ch: Map<String, Value> = serde_json::from_value(json!({
            "auth_type": "digest",
            "nonce": 1700000001,
            "nc": 1,
            "realm": "shelly1pmg3-aa11bb22cc05",
            "algorithm": "SHA-256",
        }))
        .unwrap();
        auth.update_challenge(&ch).unwrap();
        let f1 = auth.build_frame_with_cnonce(&json!(1700000001), "ZmFrZWNub25jZQ==");
        assert_eq!(f1["nc"], 1);
        assert_eq!(f1["username"], "admin");
        assert_eq!(f1["algorithm"], "SHA-256");
        let f2 = auth.build_frame_with_cnonce(&json!(1700000001), "ZmFrZWNub25jZQ==");
        assert_eq!(f2["nc"], 2);
        assert_ne!(f1["response"], f2["response"]);
    }

    #[test]
    fn merge_dicts_deep_merges_and_replaces_null() {
        let mut dst: Map<String, Value> = serde_json::from_value(json!({
            "switch:0": {"output": true, "apower": 10.0, "aenergy": {"total": 100.0, "minute_ts": 1}},
            "extra": null
        }))
        .unwrap();
        let src: Map<String, Value> = serde_json::from_value(json!({
            "switch:0": {"output": false, "aenergy": {"total": 105.0}},
            "extra": {"a": 1}
        }))
        .unwrap();
        merge_dicts(&mut dst, src);
        assert_eq!(dst["switch:0"]["output"], false);
        assert_eq!(dst["switch:0"]["apower"], 10.0);
        assert_eq!(dst["switch:0"]["aenergy"]["total"], 105.0);
        assert_eq!(dst["switch:0"]["aenergy"]["minute_ts"], 1);
        assert_eq!(dst["extra"]["a"], 1);
    }
}
