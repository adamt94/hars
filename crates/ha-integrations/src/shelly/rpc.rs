//! Shelly Gen2/Gen3/Gen4 local HTTP (`/shelly`) and WebSocket RPC (`/rpc`)
//! client, mirroring `aioshelly==13.26.1` (`common.py`, `rpc_device/wsrpc.py`,
//! `rpc_device/device.py`).

use base64::Engine as _;
use futures_util::{SinkExt, StreamExt};
use rand::RngCore;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::fmt;
use std::net::IpAddr;
use std::time::Duration;
use tokio::net::TcpStream;
use tokio::time::{Instant, timeout, timeout_at};
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{Message, protocol::WebSocketConfig},
};

/// `aioshelly.const.DEVICE_IO_TIMEOUT`.
pub const DEVICE_IO_TIMEOUT: Duration = Duration::from_secs(10);
/// `aioshelly.const.DEVICE_INIT_TIMEOUT`.
pub const DEVICE_INIT_TIMEOUT: Duration = Duration::from_secs(30);
/// `aioshelly.const.DEVICE_POLL_TIMEOUT`.
pub const DEVICE_POLL_TIMEOUT: Duration = Duration::from_secs(45);
/// `aioshelly.const.WS_HEARTBEAT`.
pub const WS_HEARTBEAT: Duration = Duration::from_secs(55);
/// Maximum time to wait for a WebSocket pong after sending a keepalive ping,
/// matching `aiohttp`'s `_pong_heartbeat = heartbeat / 2.0` (`27.5 s` for
/// `WS_HEARTBEAT = 55 s`).
pub const WS_PONG_TIMEOUT: Duration = Duration::from_millis(WS_HEARTBEAT.as_millis() as u64 / 2);

/// Maximum WebSocket frame/message size accepted from a Shelly device (1 MiB).
const MAX_WS_MESSAGE_BYTES: usize = 1 << 20;
/// Maximum top-level component keys retained in the session status map.
pub const MAX_STATUS_KEYS: usize = 256;
/// Maximum keys retained in any nested status object.
pub const MAX_OBJECT_KEYS: usize = 128;
/// Maximum JSON nesting depth accepted in status objects.
const MAX_STATUS_DEPTH: usize = 16;
/// Conservative upper-bound budget on retained heap + inline storage for the
/// session status cache (256 KiB), accounting for `size_of::<Value>()`,
/// `String`/`Vec` spare capacity, and Rust `BTreeMap` leaf-node slot allocation
/// (11 key+value slots per node even for a 1-entry map).
pub const MAX_STATUS_BYTES: usize = 256 * 1024;
const VALUE_SLOT_BYTES: usize = std::mem::size_of::<Value>();
const BTREE_NODE_SLOTS: usize = 11;
const BTREE_MIN_FILL: usize = 5;
const BTREE_NODE_BYTES: usize =
    BTREE_NODE_SLOTS * (std::mem::size_of::<String>() + VALUE_SLOT_BYTES) + 64;

const CLIENT_SRC: &str = "hars-shelly";

/// Errors from Shelly HTTP or WebSocket RPC communication.
#[derive(Debug, thiserror::Error)]
pub enum RpcError {
    #[error("invalid host: {0}")]
    InvalidHost(String),
    #[error("connection error: {0}")]
    Connect(String),
    #[error("RPC {method} timed out")]
    Timeout { method: String },
    #[error("invalid authentication")]
    InvalidAuth,
    #[error("MAC address mismatch: expected {expected}, got {actual}")]
    MacMismatch { expected: String, actual: String },
    #[error("RPC {method} error {code}")]
    Call { method: String, code: i64 },
    #[error("device status exceeded size limit")]
    StatusLimit,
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
    validate_device_info_bounds(&map)?;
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

fn map_retained_bytes(map: &Map<String, Value>, limit: usize) -> Option<usize> {
    let mut total = std::mem::size_of::<Map<String, Value>>();
    if total > limit {
        return None;
    }
    if !map.is_empty() {
        // Each allocated BTreeMap node reserves 11 key+value slots (B = 6) and
        // non-root nodes hold at least 5 entries; charge node storage up front
        // so sparse singleton maps cannot undercount their allocated slots.
        let nodes = map.len().div_ceil(BTREE_MIN_FILL);
        let node_bytes = nodes.checked_mul(BTREE_NODE_BYTES)?;
        total = total.checked_add(node_bytes)?;
        if total > limit {
            return None;
        }
    }
    for (k, v) in map {
        total = total.checked_add(k.capacity())?;
        if total > limit {
            return None;
        }
        let heap = value_heap_bytes(v, limit - total)?;
        total = total.checked_add(heap)?;
        if total > limit {
            return None;
        }
    }
    Some(total)
}

/// Conservative upper bound on heap storage owned by `v` beyond its inline
/// `size_of::<Value>()` slot (including `String`/`Vec` spare capacity).
fn value_heap_bytes(v: &Value, limit: usize) -> Option<usize> {
    match v {
        Value::Null | Value::Bool(_) | Value::Number(_) => Some(0),
        Value::String(s) => {
            let n = s.capacity();
            (n <= limit).then_some(n)
        }
        Value::Array(arr) => {
            let mut total = arr.capacity().checked_mul(VALUE_SLOT_BYTES)?;
            if total > limit {
                return None;
            }
            for item in arr {
                let sub = value_heap_bytes(item, limit - total)?;
                total = total.checked_add(sub)?;
                if total > limit {
                    return None;
                }
            }
            Some(total)
        }
        Value::Object(m) => map_retained_bytes(m, limit),
    }
}

/// Validate that a status map stays within bounded key counts, nesting depth,
/// and cumulative retained byte budget (`MAX_STATUS_BYTES`).
pub fn validate_status_bounds(map: &Map<String, Value>) -> Result<(), RpcError> {
    validate_map_bounds(map, 0, MAX_STATUS_KEYS)?;
    if map_retained_bytes(map, MAX_STATUS_BYTES).is_none() {
        return Err(RpcError::StatusLimit);
    }
    Ok(())
}

fn validate_map_bounds(
    map: &Map<String, Value>,
    depth: usize,
    max_keys: usize,
) -> Result<(), RpcError> {
    if depth >= MAX_STATUS_DEPTH || map.len() > max_keys {
        return Err(RpcError::StatusLimit);
    }
    for v in map.values() {
        validate_value_bounds(v, depth + 1)?;
    }
    Ok(())
}

fn validate_value_bounds(v: &Value, depth: usize) -> Result<(), RpcError> {
    if depth >= MAX_STATUS_DEPTH {
        return Err(RpcError::StatusLimit);
    }
    match v {
        Value::Object(m) => validate_map_bounds(m, depth, MAX_OBJECT_KEYS),
        Value::Array(arr) => {
            if arr.len() > MAX_OBJECT_KEYS {
                return Err(RpcError::StatusLimit);
            }
            for item in arr {
                validate_value_bounds(item, depth + 1)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Deep-merge `source` into `dest` (`aioshelly.rpc_device.device.mergedicts`),
/// rejecting unbounded key growth, excessive nesting depth, or exceeding the
/// cumulative `MAX_STATUS_BYTES` retained-size budget.
pub fn merge_dicts(
    dest: &mut Map<String, Value>,
    source: Map<String, Value>,
) -> Result<(), RpcError> {
    merge_dicts_inner(dest, source, 0, MAX_STATUS_KEYS, None)?;
    if map_retained_bytes(dest, MAX_STATUS_BYTES).is_none() {
        return Err(RpcError::StatusLimit);
    }
    Ok(())
}

/// Deep-merge `source` into `dest` while recording top-level object keys into
/// `changed` without cloning existing keys (moves `k` out of `source` on the
/// hot path where `dest` already contains `k`), and enforcing `MAX_STATUS_BYTES`.
pub fn merge_dicts_tracked(
    dest: &mut Map<String, Value>,
    source: Map<String, Value>,
    changed: &mut Vec<String>,
) -> Result<(), RpcError> {
    changed.clear();
    merge_dicts_inner(dest, source, 0, MAX_STATUS_KEYS, Some(changed))?;
    if map_retained_bytes(dest, MAX_STATUS_BYTES).is_none() {
        return Err(RpcError::StatusLimit);
    }
    Ok(())
}

/// Shallowly replace top-level keys of `dest` with `source`, matching
/// `aioshelly.rpc_device.device.RpcDevice.poll` (`self._status.update(status)`),
/// while enforcing structural and cumulative retained-memory bounds.
pub fn replace_top_level(
    dest: &mut Map<String, Value>,
    source: Map<String, Value>,
) -> Result<(), RpcError> {
    for (k, v) in source {
        validate_value_bounds(&v, 1)?;
        if !dest.contains_key(&k) && dest.len() >= MAX_STATUS_KEYS {
            return Err(RpcError::StatusLimit);
        }
        dest.insert(k, v);
    }
    if map_retained_bytes(dest, MAX_STATUS_BYTES).is_none() {
        return Err(RpcError::StatusLimit);
    }
    Ok(())
}

/// Deep-merge a single component reply (e.g. `Cover.GetStatus`) into
/// `status[key]` using nested component limits (`depth = 1`, `MAX_OBJECT_KEYS`)
/// and enforcing the cumulative `MAX_STATUS_BYTES` budget on the whole `status`.
pub fn merge_component(
    status: &mut Map<String, Value>,
    key: &str,
    component: Map<String, Value>,
) -> Result<(), RpcError> {
    if let Some(Value::Object(existing)) = status.get_mut(key) {
        merge_dicts_inner(existing, component, 1, MAX_OBJECT_KEYS, None)?;
        if map_retained_bytes(status, MAX_STATUS_BYTES).is_none() {
            return Err(RpcError::StatusLimit);
        }
    }
    Ok(())
}

fn merge_dicts_inner(
    dest: &mut Map<String, Value>,
    source: Map<String, Value>,
    depth: usize,
    max_keys: usize,
    mut changed_top_objects: Option<&mut Vec<String>>,
) -> Result<(), RpcError> {
    if depth >= MAX_STATUS_DEPTH {
        return Err(RpcError::StatusLimit);
    }
    for (k, v) in source {
        validate_value_bounds(&v, depth + 1)?;
        let is_obj = v.is_object();
        match (dest.get_mut(&k), v) {
            (Some(Value::Object(target)), Value::Object(src)) => {
                merge_dicts_inner(target, src, depth + 1, MAX_OBJECT_KEYS, None)?;
                if let Some(out) = changed_top_objects.as_deref_mut() {
                    out.push(k);
                }
            }
            (Some(slot @ Value::Null), Value::Object(src)) => {
                let mut target = Map::new();
                merge_dicts_inner(&mut target, src, depth + 1, MAX_OBJECT_KEYS, None)?;
                *slot = Value::Object(target);
                if let Some(out) = changed_top_objects.as_deref_mut() {
                    out.push(k);
                }
            }
            (Some(slot), v) => {
                *slot = v;
                if is_obj && let Some(out) = changed_top_objects.as_deref_mut() {
                    out.push(k);
                }
            }
            (None, v) => {
                if dest.len() >= max_keys {
                    return Err(RpcError::StatusLimit);
                }
                if is_obj && let Some(out) = changed_top_objects.as_deref_mut() {
                    out.push(k.clone());
                }
                dest.insert(k, v);
            }
        }
    }
    Ok(())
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
#[derive(Clone)]
pub struct AuthData {
    realm: String,
    username: String,
    ha1: String,
    nonce: Option<Value>,
    nc: u64,
}

impl fmt::Debug for AuthData {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuthData")
            .field("realm", &self.realm)
            .field("username", &self.username)
            .field("ha1", &"[REDACTED]")
            .field("has_nonce", &self.nonce.is_some())
            .field("nc", &self.nc)
            .finish()
    }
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

/// Incoming event from the WebSocket reader loop.
#[derive(Debug)]
pub enum WsEvent {
    Notification(Notification),
    Response(Map<String, Value>),
    /// Any valid peer frame that does not carry a known notification or RPC
    /// response (Ping, Pong, non-JSON/binary frame, or unrecognized method),
    /// surfaced so the session resets its keepalive timer just like `aiohttp`.
    Activity,
}

/// Decoded result of an RPC response frame (used for pipelined requests such as
/// non-blocking diagnostic polls).
pub enum ResponseAction {
    Ok(Value),
    RetryAuth,
    Error(RpcError),
}

/// Hooks invoked in receive order while [`WsRpc::call_with`] awaits a
/// foreground RPC reply.
pub trait InterleavedHandler {
    /// Apply an interleaved push notification (`NotifyStatus`/`NotifyFullStatus`/`NotifyEvent`).
    fn on_notification(&mut self, notif: Notification) -> Result<(), RpcError>;
    /// Process an interleaved RPC response frame belonging to another pipelined request.
    fn on_other_response(
        &mut self,
        auth: &mut Option<AuthData>,
        frame: Map<String, Value>,
    ) -> Result<(), RpcError>;
    /// Optional deadline of an in-flight pipelined request to monitor during
    /// foreground calls without aborting the foreground RPC on expiry.
    fn pending_deadline(&self) -> Option<Instant> {
        None
    }
    /// Called when [`Self::pending_deadline`] expires during a foreground call.
    fn on_pending_timeout(&mut self) {}
}

struct NoopHandler;

impl InterleavedHandler for NoopHandler {
    fn on_notification(&mut self, _notif: Notification) -> Result<(), RpcError> {
        Ok(())
    }

    fn on_other_response(
        &mut self,
        _auth: &mut Option<AuthData>,
        _frame: Map<String, Value>,
    ) -> Result<(), RpcError> {
        Ok(())
    }
}

/// Decode a JSON-RPC response frame, updating Digest auth challenge state if
/// `allow_auth_retry` is true and the device returned `401`.
pub fn decode_response_with_auth(
    auth: &mut Option<AuthData>,
    mut response: Map<String, Value>,
    method: &str,
    allow_auth_retry: bool,
) -> ResponseAction {
    if let Some(result) = response.remove("result") {
        return ResponseAction::Ok(result);
    }
    let Some(Value::Object(err)) = response.remove("error") else {
        return ResponseAction::Error(RpcError::Call {
            method: method.to_owned(),
            code: 0,
        });
    };
    let code = err.get("code").and_then(Value::as_i64).unwrap_or(0);
    if code == 401 {
        if allow_auth_retry
            && let Some(auth) = auth.as_mut()
            && let Some(msg) = err.get("message").and_then(Value::as_str)
            && let Ok(Value::Object(challenge)) = serde_json::from_str::<Value>(msg)
        {
            return match auth.update_challenge(&challenge) {
                Ok(()) => ResponseAction::RetryAuth,
                Err(e) => ResponseAction::Error(e),
            };
        }
        return ResponseAction::Error(RpcError::InvalidAuth);
    }
    ResponseAction::Error(RpcError::Call {
        method: method.to_owned(),
        code,
    })
}

/// Maximum retained bytes for `Shelly.GetDeviceInfo` (real devices are < 1 KiB).
const MAX_DEVICE_INFO_BYTES: usize = 16 * 1024;
/// Maximum byte length for any device/component metadata string duplicated
/// across sub-devices and entities (names, hostnames, model/firmware IDs).
const MAX_METADATA_STR_BYTES: usize = 256;

/// Validate `Shelly.GetDeviceInfo` (or HTTP `/shelly`) bounds and metadata
/// string lengths before any device or entity registry rows are created.
pub fn validate_device_info_bounds(info: &Map<String, Value>) -> Result<(), RpcError> {
    validate_map_bounds(info, 0, MAX_OBJECT_KEYS)?;
    if map_retained_bytes(info, MAX_DEVICE_INFO_BYTES).is_none() {
        return Err(RpcError::StatusLimit);
    }
    for field in [
        "mac",
        "id",
        "name",
        "model",
        "fw_id",
        "ver",
        "app",
        "auth_domain",
    ] {
        if let Some(s) = info.get(field).and_then(Value::as_str)
            && s.len() > MAX_METADATA_STR_BYTES
        {
            return Err(RpcError::StatusLimit);
        }
    }
    if let Some(jwt) = info.get("jwt").and_then(Value::as_object) {
        for field in ["p", "n"] {
            if let Some(s) = jwt.get(field).and_then(Value::as_str)
                && s.len() > MAX_METADATA_STR_BYTES
            {
                return Err(RpcError::StatusLimit);
            }
        }
    }
    Ok(())
}

/// Validate that an initial or reloaded `(info, config, status)` snapshot is
/// complete (carrying `sys` in both `config` and `status`) and respects the
/// bounded metadata, key, depth, and retained-byte limits before any device or
/// entity registry rows are created.
pub fn validate_init_snapshot(
    info: &Map<String, Value>,
    config: &Map<String, Value>,
    status: &Map<String, Value>,
) -> Result<(), RpcError> {
    validate_device_info_bounds(info)?;
    if config.get("sys").and_then(Value::as_object).is_none()
        || status.get("sys").and_then(Value::as_object).is_none()
    {
        return Err(RpcError::Connect(
            "incomplete Shelly snapshot (missing sys component)".into(),
        ));
    }
    validate_status_bounds(config)?;
    validate_status_bounds(status)?;
    if let Some(name) = config
        .get("sys")
        .and_then(|s| s.get("device"))
        .and_then(|d| d.get("name"))
        .and_then(Value::as_str)
        && name.len() > MAX_METADATA_STR_BYTES
    {
        return Err(RpcError::StatusLimit);
    }
    for v in config.values() {
        if let Some(name) = v.get("name").and_then(Value::as_str)
            && name.len() > MAX_METADATA_STR_BYTES
        {
            return Err(RpcError::StatusLimit);
        }
    }
    Ok(())
}

/// Snapshot obtained during `WsRpc::connect_and_init` or a live config reload.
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
                .max_message_size(Some(MAX_WS_MESSAGE_BYTES))
                .max_frame_size(Some(MAX_WS_MESSAGE_BYTES));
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
        };

        let info_val = client
            .call("Shelly.GetDeviceInfo", None, DEVICE_INIT_TIMEOUT)
            .await?;
        let Value::Object(info) = info_val else {
            return Err(RpcError::Connect(
                "GetDeviceInfo did not return object".into(),
            ));
        };
        validate_device_info_bounds(&info)?;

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

        let Value::Object(config) = client
            .call("Shelly.GetConfig", None, DEVICE_INIT_TIMEOUT)
            .await?
        else {
            return Err(RpcError::Connect("GetConfig did not return object".into()));
        };
        let Value::Object(status) = client
            .call("Shelly.GetStatus", None, DEVICE_INIT_TIMEOUT)
            .await?
        else {
            return Err(RpcError::Connect("GetStatus did not return object".into()));
        };
        validate_init_snapshot(&info, &config, &status)?;

        Ok((
            client,
            InitSnapshot {
                info,
                config,
                status,
            },
        ))
    }

    /// Mutable access to Digest auth state (used when decoding pipelined poll
    /// responses received on the main session loop).
    pub fn auth_mut(&mut self) -> &mut Option<AuthData> {
        &mut self.auth
    }

    /// Call an RPC method, discarding interleaved push notifications (used during
    /// initial handshake before entities exist).
    pub async fn call(
        &mut self,
        method: &str,
        params: Option<Value>,
        limit: Duration,
    ) -> Result<Value, RpcError> {
        let mut pong_deadline = None;
        let mut next_ping = Instant::now() + WS_HEARTBEAT;
        let mut noop = NoopHandler;
        self.call_with(
            method,
            params,
            limit,
            &mut pong_deadline,
            &mut next_ping,
            &mut noop,
        )
        .await
    }

    /// Send a JSON-RPC request frame without awaiting its reply (enables
    /// pipelined diagnostic polls so device commands are never blocked behind
    /// a slow poll).
    pub async fn send_request(
        &mut self,
        method: &str,
        params: Option<Value>,
        limit: Duration,
        pong_deadline: Option<Instant>,
    ) -> Result<u64, RpcError> {
        self.next_id += 1;
        let id = self.next_id;
        let mut frame = Map::new();
        frame.insert("id".into(), json!(id));
        frame.insert("method".into(), json!(method));
        frame.insert("src".into(), json!(CLIENT_SRC));
        if let Some(p) = params {
            frame.insert("params".into(), p);
        }
        if let Some(dst) = &self.dst {
            frame.insert("dst".into(), json!(dst));
        }
        if let Some(auth) = self.auth.as_mut().and_then(AuthData::build_frame) {
            frame.insert("auth".into(), auth);
        }

        let encoded = serde_json::to_string(&Value::Object(frame))
            .map_err(|e| RpcError::Connect(e.to_string()))?;

        let rpc_deadline = Instant::now() + limit;
        let send_pong_wins = pong_deadline.is_some_and(|pd| pd <= rpc_deadline);
        let send_deadline = pong_deadline.map_or(rpc_deadline, |pd| pd.min(rpc_deadline));
        timeout_at(send_deadline, self.ws.send(Message::text(encoded)))
            .await
            .map_err(|_| {
                if send_pong_wins {
                    RpcError::Connect("keepalive pong timed out".into())
                } else {
                    RpcError::Connect(format!("RPC {method} send timed out"))
                }
            })?
            .map_err(|e| RpcError::Connect(e.to_string()))?;
        Ok(id)
    }

    /// Call an RPC method, retrying once on a `401` digest challenge if
    /// credentials are configured. Interleaved push notifications and responses
    /// to other pipelined requests (such as an in-flight diagnostic poll) are
    /// delivered immediately in receive order. Enforces any active
    /// `pong_deadline` on both writes and reads (clearing it on any peer frame),
    /// and enforces `handler.pending_deadline()` during reads without aborting
    /// the foreground RPC.
    pub async fn call_with<H: InterleavedHandler>(
        &mut self,
        method: &str,
        params: Option<Value>,
        limit: Duration,
        pong_deadline: &mut Option<Instant>,
        next_ping: &mut Instant,
        handler: &mut H,
    ) -> Result<Value, RpcError> {
        let rpc_deadline = Instant::now() + limit;
        self.call_inner(
            method,
            params,
            rpc_deadline,
            true,
            pong_deadline,
            next_ping,
            handler,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn call_inner<H: InterleavedHandler>(
        &mut self,
        method: &str,
        params: Option<Value>,
        rpc_deadline: Instant,
        allow_auth_retry: bool,
        pong_deadline: &mut Option<Instant>,
        next_ping: &mut Instant,
        handler: &mut H,
    ) -> Result<Value, RpcError> {
        let Some(remaining) = rpc_deadline.checked_duration_since(Instant::now()) else {
            return Err(RpcError::Timeout {
                method: method.to_owned(),
            });
        };
        if remaining.is_zero() {
            return Err(RpcError::Timeout {
                method: method.to_owned(),
            });
        }
        let id = self
            .send_request(method, params.clone(), remaining, *pong_deadline)
            .await?;

        let response = loop {
            if handler
                .pending_deadline()
                .is_some_and(|pd| Instant::now() >= pd)
            {
                handler.on_pending_timeout();
            }
            let pending_dl = handler.pending_deadline();
            let mut step_deadline = rpc_deadline;
            if let Some(pd) = *pong_deadline {
                step_deadline = step_deadline.min(pd);
            }
            if let Some(pd) = pending_dl {
                step_deadline = step_deadline.min(pd);
            }
            let raw = match timeout_at(step_deadline, self.read_raw()).await {
                Ok(res) => res?,
                Err(_) => {
                    if pong_deadline.is_some_and(|pd| pd <= step_deadline) {
                        return Err(RpcError::Connect("keepalive pong timed out".into()));
                    }
                    if pending_dl.is_some_and(|pd| pd <= step_deadline) {
                        handler.on_pending_timeout();
                        if step_deadline < rpc_deadline {
                            continue;
                        }
                    }
                    return Err(RpcError::Timeout {
                        method: method.to_owned(),
                    });
                }
            };
            // Any frame received from the peer (Pong, Ping, or JSON) proves
            // liveness and clears an outstanding keepalive pong deadline.
            *pong_deadline = None;
            *next_ping = Instant::now() + WS_HEARTBEAT;
            match raw {
                RawFrame::Activity => {}
                RawFrame::Json(obj) => match self.classify_frame(obj) {
                    Ok(notif) => handler.on_notification(notif)?,
                    Err(frame) => {
                        if frame.get("id").and_then(Value::as_u64) == Some(id) {
                            break frame;
                        }
                        if frame.contains_key("result") || frame.contains_key("error") {
                            if handler
                                .pending_deadline()
                                .is_some_and(|pd| Instant::now() >= pd)
                            {
                                handler.on_pending_timeout();
                            }
                            handler.on_other_response(&mut self.auth, frame)?;
                        }
                    }
                },
            }
        };

        match decode_response_with_auth(&mut self.auth, response, method, allow_auth_retry) {
            ResponseAction::Ok(v) => Ok(v),
            ResponseAction::RetryAuth => {
                Box::pin(self.call_inner(
                    method,
                    params,
                    rpc_deadline,
                    false,
                    pong_deadline,
                    next_ping,
                    handler,
                ))
                .await
            }
            ResponseAction::Error(e) => Err(e),
        }
    }

    /// Receive the next push notification, pipelined RPC response, or peer
    /// liveness activity frame (resetting heartbeat on any valid peer frame,
    /// matching `aiohttp`).
    pub async fn next_event(&mut self) -> Result<WsEvent, RpcError> {
        match self.read_raw().await? {
            RawFrame::Activity => Ok(WsEvent::Activity),
            RawFrame::Json(obj) => match self.classify_frame(obj) {
                Ok(notif) => Ok(WsEvent::Notification(notif)),
                Err(frame) => {
                    if frame.contains_key("result") || frame.contains_key("error") {
                        Ok(WsEvent::Response(frame))
                    } else {
                        Ok(WsEvent::Activity)
                    }
                }
            },
        }
    }

    /// Send a WebSocket ping frame (keepalive), bounded by `DEVICE_IO_TIMEOUT`.
    pub async fn send_ping(&mut self) -> Result<(), RpcError> {
        timeout(
            DEVICE_IO_TIMEOUT,
            self.ws.send(Message::Ping(Vec::new().into())),
        )
        .await
        .map_err(|_| RpcError::Connect("keepalive ping timed out".into()))?
        .map_err(|e| RpcError::Connect(e.to_string()))
    }

    /// Gracefully close the WebSocket connection and drop the underlying TCP stream.
    pub async fn close(mut self) {
        let _ = timeout(Duration::from_secs(2), self.ws.close(None)).await;
    }

    fn classify_frame(
        &mut self,
        mut frame: Map<String, Value>,
    ) -> Result<Notification, Map<String, Value>> {
        if let Some(src) = frame.get("src").and_then(Value::as_str)
            && self.dst.as_deref() != Some(src)
        {
            self.dst = Some(src.to_owned());
        }
        // Peer-initiated RPC call with an `id` is not a notification.
        if frame.get("id").is_some_and(|v| !v.is_null()) {
            return Err(frame);
        }
        let kind = match frame.get("method").and_then(Value::as_str) {
            Some("NotifyFullStatus") => 0u8,
            Some("NotifyStatus") => 1u8,
            Some("NotifyEvent") => 2u8,
            _ => return Err(frame),
        };
        let Some(Value::Object(mut params)) = frame.remove("params") else {
            return Err(frame);
        };
        match kind {
            0 => Ok(Notification::FullStatus(params)),
            1 => Ok(Notification::Status(params)),
            2 => match params.remove("events") {
                Some(Value::Array(ev)) => Ok(Notification::Event(ev)),
                _ => Err(frame),
            },
            _ => Err(frame),
        }
    }

    async fn read_raw(&mut self) -> Result<RawFrame, RpcError> {
        match self.ws.next().await {
            Some(Ok(Message::Text(text))) => {
                if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(&text) {
                    return Ok(RawFrame::Json(obj));
                }
                tracing::debug!("shelly: ignoring non-object WS JSON frame");
                Ok(RawFrame::Activity)
            }
            Some(Ok(Message::Ping(_))) => {
                timeout(DEVICE_IO_TIMEOUT, self.ws.flush())
                    .await
                    .map_err(|_| RpcError::Connect("pong flush timed out".into()))?
                    .map_err(|e| RpcError::Connect(e.to_string()))?;
                Ok(RawFrame::Activity)
            }
            Some(Ok(Message::Pong(_))) => Ok(RawFrame::Activity),
            Some(Ok(Message::Close(_))) | None => Err(RpcError::Connect("websocket closed".into())),
            Some(Err(e)) => Err(RpcError::Connect(e.to_string())),
            Some(Ok(_)) => Ok(RawFrame::Activity),
        }
    }
}

enum RawFrame {
    Json(Map<String, Value>),
    Activity,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digest_auth_matches_aioshelly_and_redacts_debug() {
        assert_eq!(sha256_hex("dummy_method:dummy_uri"), HA2_HEX);
        let mut auth = AuthData::new("shelly1pmg3-aa11bb22cc05", "admin", "secret123");
        let dbg = format!("{auth:?}");
        assert!(!dbg.contains("secret123"));
        assert!(!dbg.contains(&auth.ha1));
        assert!(dbg.contains("[REDACTED]"));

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

        let err = RpcError::Call {
            method: "Switch.Set".into(),
            code: 500,
        };
        assert_eq!(err.to_string(), "RPC Switch.Set error 500");
    }

    #[test]
    fn merge_dicts_deep_merges_replaces_null_and_enforces_limits() {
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
        merge_dicts(&mut dst, src).unwrap();
        assert_eq!(dst["switch:0"]["output"], false);
        assert_eq!(dst["switch:0"]["apower"], 10.0);
        assert_eq!(dst["switch:0"]["aenergy"]["total"], 105.0);
        assert_eq!(dst["switch:0"]["aenergy"]["minute_ts"], 1);
        assert_eq!(dst["extra"]["a"], 1);

        // Key-count ceiling
        let mut flood = Map::new();
        for i in 0..=MAX_STATUS_KEYS {
            flood.insert(format!("k{i}"), json!(i));
        }
        assert!(matches!(
            merge_dicts(&mut dst, flood),
            Err(RpcError::StatusLimit)
        ));

        // Cumulative retained-bytes ceiling across several individually valid deltas
        let mut acc = Map::new();
        let chunk = "x".repeat(40_000);
        let mut hit = false;
        for i in 0..10 {
            let mut delta = Map::new();
            delta.insert(format!("blob:{i}"), json!({"data": chunk}));
            if matches!(merge_dicts(&mut acc, delta), Err(RpcError::StatusLimit)) {
                hit = true;
                break;
            }
        }
        assert!(hit, "cumulative retained bytes should trigger StatusLimit");

        // Scalar arrays charge size_of::<Value>() + Vec spare capacity per slot.
        let mut arr_acc = Map::new();
        let nums: Vec<Value> = (0..100).map(|n| json!(n)).collect();
        let mut arr_hit = false;
        for i in 0..150 {
            let mut delta = Map::new();
            delta.insert(format!("arr:{i}"), Value::Array(nums.clone()));
            if matches!(merge_dicts(&mut arr_acc, delta), Err(RpcError::StatusLimit)) {
                arr_hit = true;
                break;
            }
        }
        assert!(
            arr_hit,
            "scalar array slots must count against MAX_STATUS_BYTES"
        );

        // Sparse singleton maps allocate a full 11-slot BTreeMap leaf node each:
        // 128 arrays of 8 singleton objects (1024 maps) must exceed MAX_STATUS_BYTES.
        let mut sparse = Map::new();
        let mut sparse_hit = false;
        for i in 0..128 {
            let group: Vec<Value> = (0..8).map(|_| json!({"a": 1})).collect();
            let mut delta = Map::new();
            delta.insert(format!("g:{i}"), Value::Array(group));
            if matches!(merge_dicts(&mut sparse, delta), Err(RpcError::StatusLimit)) {
                sparse_hit = true;
                break;
            }
        }
        assert!(
            sparse_hit,
            "sparse singleton maps must account for allocated BTreeMap node slots"
        );
    }
}
