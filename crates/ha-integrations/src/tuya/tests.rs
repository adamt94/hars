//! The integration against a fake Tuya cloud on 127.0.0.1, checked against
//! what Home Assistant 2026.6.1 did with the same cloud: the vectors in
//! `vectors/` come from `scripts/vectors/tuya.py`, which runs HA's `tuya`
//! integration on tuya-device-sharing-sdk 0.2.8 and tuya-device-handlers
//! 0.0.22 against the devices in `vectors/cloud.json`.
//!
//! The fake signs and encrypts as the cloud does: it derives each request's
//! key from its request id and the refresh token it last gave out. Its MQTT
//! broker is a plain socket.

use super::*;
use crate::config_entries::ConfigEntries;
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use md5::Digest;
use std::collections::VecDeque;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

fn vector(name: &str) -> Value {
    let text = match name {
        "cloud" => include_str!("vectors/cloud.json"),
        "setup" => include_str!("vectors/setup.json"),
        "pushes" => include_str!("vectors/pushes.json"),
        "services" => include_str!("vectors/services.json"),
        "crypto" => include_str!("vectors/crypto.json"),
        _ => unreachable!(),
    };
    serde_json::from_str(text).unwrap()
}

/// A request as the fake saw it, its body decrypted.
#[derive(Debug, Clone)]
struct Seen {
    method: String,
    path: String,
    body: Option<Value>,
}

#[derive(Default)]
struct Cloud {
    /// What it answers with: `cloud.json`, unless set.
    data: std::sync::OnceLock<Value>,
    // A scan result can arrive after the user has deleted the entry.
    scan_started: tokio::sync::Notify,
    release_scan: tokio::sync::Notify,
    hold_scan: Mutex<bool>,
    login: Mutex<VecDeque<Value>>,
    /// The refresh token the fake last handed out: requests are keyed on it.
    refresh: Mutex<String>,
    seen: Mutex<Vec<Seen>>,
    /// Replies to use instead, by `"METHOD path"`, each used once.
    once: Mutex<HashMap<String, VecDeque<Value>>>,
    /// HTTP 500 for the next n requests.
    fail: Mutex<usize>,
    /// Where `access/config` sends MQTT.
    broker: Mutex<String>,
    /// Answer token refreshes only after a pause.
    slow_refresh: Mutex<bool>,
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() + 1 {
            out.push(u8::from_str_radix(&s[i + 1..i + 3], 16).unwrap());
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).unwrap()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The SDK's encryption read back: `b64(nonce) + b64(ciphertext)`.
fn open(enc: &str, secret: &str) -> Value {
    let (n, c) = enc.split_at(16);
    let mut raw = B64.decode(n).unwrap();
    raw.extend(B64.decode(c).unwrap());
    serde_json::from_str(&api::decrypt(&B64.encode(raw), secret).unwrap()).unwrap()
}

/// A `result` as Tuya encrypts it: `b64(nonce + ciphertext)`.
fn seal(v: &Value, secret: &str) -> String {
    let enc = api::encrypt(&v.to_string(), secret);
    let (n, c) = enc.split_at(16);
    let mut raw = B64.decode(n).unwrap();
    raw.extend(B64.decode(c).unwrap());
    B64.encode(raw)
}

impl Cloud {
    /// `scripts/vectors/tuya.py`'s `Cloud.result`, on the same input.
    fn result(&self, method: &str, path: &str) -> Value {
        if let Some(v) = self
            .once
            .lock()
            .get_mut(&format!("{method} {path}"))
            .and_then(VecDeque::pop_front)
        {
            return v;
        }
        let cloud = self.data.get_or_init(|| vector("cloud"));
        let devices: Vec<String> = cloud["devices"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| d["id"].as_str().unwrap().to_owned())
            .collect();
        if path == "/v1.0/m/life/users/homes" {
            return cloud["homes"].clone();
        }
        if path == "/v1.0/m/life/ha/home/devices" {
            return cloud["devices"].clone();
        }
        for d in &devices {
            if path == format!("/v1.1/m/life/{d}/specifications") {
                return cloud["specifications"][d].clone();
            }
            if path == format!("/v1.0/m/life/devices/{d}/status") {
                return cloud["status"][d].clone();
            }
            if path == format!("/v1.0/m/life/ha/{d}/dp-report-types") {
                return cloud["report_types"].get(d).cloned().unwrap_or(json!([]));
            }
            if path == format!("/v1.1/m/thing/{d}/commands") {
                return json!(true);
            }
        }
        if path == "/v1.0/m/life/ha/access/config" {
            let mut mqtt = cloud["mqtt"].clone();
            mqtt["url"] = json!(*self.broker.lock());
            return mqtt;
        }
        if path.starts_with("/v1.0/m/token/") {
            *self.refresh.lock() = "refresh2".into();
            return json!({"expireTime": 7200, "uid": "uid",
                "accessToken": "access2", "refreshToken": "refresh2"});
        }
        Value::Null
    }

    fn take(&self) -> Vec<Seen> {
        std::mem::take(&mut *self.seen.lock())
    }
}

/// The fake cloud's base URL.
async fn cloud() -> (String, Arc<Cloud>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let c = Arc::new(Cloud::default());
    *c.refresh.lock() = "refresh1".into();
    *c.broker.lock() = "tcp://127.0.0.1:1".into();
    let srv = c.clone();
    tokio::spawn(async move {
        loop {
            let (mut s, _) = listener.accept().await.unwrap();
            let srv = srv.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let (head, end, len) = loop {
                    let mut chunk = [0u8; 4096];
                    let n = s.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&buf[..end]).into_owned();
                        let len: usize = head
                            .lines()
                            .find_map(|l| {
                                l.to_lowercase()
                                    .strip_prefix("content-length:")
                                    .map(|v| v.trim().parse().unwrap())
                            })
                            .unwrap_or(0);
                        if buf.len() >= end + 4 + len {
                            break (head, end, len);
                        }
                    }
                };
                let mut lines = head.lines();
                let mut first = lines.next().unwrap().split(' ');
                let method = first.next().unwrap().to_owned();
                let target = first.next().unwrap().to_owned();
                let headers: HashMap<String, String> = lines
                    .filter_map(|l| l.split_once(':'))
                    .map(|(k, v)| (k.to_lowercase(), v.trim().to_owned()))
                    .collect();
                let path = target.split('?').next().unwrap().to_owned();
                if path.starts_with("/v1.0/m/life/home-assistant/qrcode/tokens") {
                    let request = srv.login.lock().pop_front().unwrap();
                    assert_eq!(request[0], method);
                    assert_eq!(request[1], format!("https://apigw.iotbing.com{target}"));
                    let reply = if request[2].is_null() {
                        "not JSON".to_owned()
                    } else {
                        request[2].to_string()
                    };
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                        reply.len()
                    );
                    if method == "GET" && *srv.hold_scan.lock() {
                        srv.scan_started.notify_one();
                        srv.release_scan.notified().await;
                        // Cancellation can have closed the client socket.
                        let _ = s.write_all(response.as_bytes()).await;
                    } else {
                        s.write_all(response.as_bytes()).await.unwrap();
                    }
                    return;
                }
                let rid = headers.get("x-requestid").cloned().unwrap_or_default();
                let refresh = srv.refresh.lock().clone();
                let hash_key = hex(&md5::Md5::digest(format!("{rid}{refresh}").as_bytes()));
                let secret = api::secret(&rid, &hash_key);
                let raw = String::from_utf8_lossy(&buf[end + 4..end + 4 + len]).into_owned();
                // The signature, checked as Tuya checks it.
                let query = target
                    .split_once("?encdata=")
                    .map(|(_, q)| percent_decode(q))
                    .unwrap_or_default();
                let body_enc = serde_json::from_str::<Value>(&raw)
                    .ok()
                    .and_then(|b| b.get("encdata").and_then(Value::as_str).map(str::to_owned))
                    .unwrap_or_default();
                let h = |k: &str| headers.get(k).map(String::as_str).unwrap_or("");
                let signed = [
                    ("X-appKey", h("x-appkey")),
                    ("X-requestId", h("x-requestid")),
                    ("X-sid", h("x-sid")),
                    ("X-time", h("x-time")),
                    ("X-token", h("x-token")),
                ];
                assert_eq!(
                    api::sign(&hash_key, &signed, &query, &body_enc),
                    h("x-sign"),
                    "bad signature on {method} {path}"
                );
                let body = serde_json::from_str::<Value>(&raw).ok().and_then(|b| {
                    b.get("encdata")
                        .and_then(Value::as_str)
                        .map(|e| open(e, &secret))
                });
                srv.seen.lock().push(Seen {
                    method: method.clone(),
                    path: path.clone(),
                    body,
                });
                if path.starts_with("/v1.0/m/token/") && *srv.slow_refresh.lock() {
                    tokio::time::sleep(Duration::from_millis(300)).await;
                }
                let failing = {
                    let mut f = srv.fail.lock();
                    let failing = *f > 0;
                    *f = f.saturating_sub(1);
                    failing
                };
                let (status, reply) = if failing {
                    (500, String::new())
                } else {
                    let result = srv.result(&method, &path);
                    let reply = match result.get("error") {
                        Some(e) => json!({"success": false, "code": e["code"], "msg": e["msg"]}),
                        None => json!({"success": true, "t": 1, "result": seal(&result, &secret)}),
                    };
                    (200, reply.to_string())
                };
                let res = format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                    reply.len()
                );
                let _ = s.write_all(res.as_bytes()).await;
            });
        }
    });
    (base, c)
}

/// The entry, with a token good for an hour, or one that ran out.
fn entry(hass: &Hass, expired: bool) -> Map<String, Value> {
    let now = hass.clock().now().as_millisecond();
    let t = if expired { now - 3 * 3_600_000 } else { now };
    json!({
        "entry_id": "tuya1", "domain": "tuya", "title": "Tuya",
        "data": {"endpoint": "unused", "terminal_id": "term", "user_code": "code",
            "token_info": {"t": t, "expire_time": 3600, "uid": "uid",
                "access_token": "access1", "refresh_token": "refresh1"}},
        "options": {}, "pref_disable_new_entities": false,
    })
    .as_object()
    .cloned()
    .unwrap()
}

struct Running {
    hass: Hass,
    registry: Arc<Registry>,
    store: Arc<ConfigEntries>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn start(base: &str, expired: bool) -> Running {
    start_on(Hass::new(), base, expired)
}

fn start_on(hass: Hass, base: &str, expired: bool) -> Running {
    let registry = Registry::in_memory(&hass, Default::default());
    start_with(hass, registry, base, expired)
}

fn start_with(hass: Hass, registry: Arc<Registry>, base: &str, expired: bool) -> Running {
    let entry = entry(&hass, expired);
    let store = ConfigEntries::in_memory(&hass, vec![entry.clone()]);
    let components = Components::new(&hass, registry.clone(), crate::light::Profiles::default());
    let endpoints = crate::Endpoints {
        tuya: Some(base.to_owned()),
        ..Default::default()
    };
    let task = crate::spawn_tuya(
        &components,
        entry,
        &endpoints,
        Some(store.clone()),
        Status::new(store.clone(), "tuya1"),
    );
    Running {
        hass,
        registry,
        store,
        task,
    }
}

async fn until(what: &str, mut ok: impl FnMut() -> bool) {
    for _ in 0..200 {
        if ok() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("timed out waiting for {what}");
}

/// Every state, as the vectors hold them.
fn states(hass: &Hass) -> Value {
    let mut out = Map::new();
    for s in hass.states().all() {
        out.insert(
            s.entity_id.to_string(),
            json!({"state": s.state.as_str(), "attributes": s.attributes}),
        );
    }
    Value::Object(out)
}

fn entry_state(r: &Running) -> Option<EntryState> {
    r.store.runtime("tuya1").map(|rt| rt.state)
}

const ACCESS_CONFIG: &str = "/v1.0/m/life/ha/access/config";

/// A loaded entry whose MQTT link has been asked for: that request comes
/// after set-up, and would otherwise land among a test's own requests.
async fn loaded(base: &str, cloud: &Cloud) -> Running {
    let r = start(base, false);
    until("loaded", || entry_state(&r) == Some(EntryState::Loaded)).await;
    until("MQTT link asked for", || {
        cloud.seen.lock().iter().any(|s| s.path == ACCESS_CONFIG)
    })
    .await;
    r
}

#[test]
fn crypto_matches_the_sdk() {
    let v = vector("crypto");
    let s = |k: &str| v[k].as_str().unwrap().to_owned();
    let hk = hex(&md5::Md5::digest(
        format!("{}{}", s("rid"), s("refresh_token")).as_bytes(),
    ));
    assert_eq!(hk, s("hash_key"));
    assert_eq!(api::secret(&s("rid"), &hk), s("secret"));
    let h = &v["headers"];
    let headers: Vec<(&str, &str)> = ["X-appKey", "X-requestId", "X-sid", "X-time", "X-token"]
        .iter()
        .map(|k| (*k, h[*k].as_str().unwrap()))
        .collect();
    assert_eq!(api::sign(&hk, &headers, &s("query"), &s("body")), s("sign"));
    // The SDK's ciphertext, opened here, is its plain text.
    let enc = v["encrypt"]["out"].as_str().unwrap();
    let plain: Value = serde_json::from_str(v["encrypt"]["plain"].as_str().unwrap()).unwrap();
    assert_eq!(open(enc, &s("secret")), plain);
}

#[tokio::test]
async fn setup_matches_ha() {
    let (base, cloud) = cloud().await;
    let r = loaded(&base, &cloud).await;
    let want = vector("setup");
    assert_eq!(states(&r.hass), want["states"]);
    // The registry rows HA made, field by field.
    let rows = serde_json::to_value(&r.registry.snapshot().entities).unwrap();
    let keys: Vec<String> = want["entities"][0]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    let mut got: Vec<Value> = rows
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            let row: Map<String, Value> = keys
                .iter()
                .map(|k| (k.clone(), e.get(k).cloned().unwrap_or(Value::Null)))
                .collect();
            Value::Object(row)
        })
        .collect();
    got.sort_by_key(|e| e["unique_id"].as_str().unwrap().to_owned());
    assert_eq!(Value::Array(got), want["entities"]);
    let devices = serde_json::to_value(&r.registry.snapshot().devices).unwrap();
    let mut got: Vec<Value> = devices
        .as_array()
        .unwrap()
        .iter()
        .map(|d| {
            json!({"identifiers": d["identifiers"], "manufacturer": d["manufacturer"],
                "model": d["model"], "model_id": d["model_id"], "name": d["name"]})
        })
        .collect();
    got.sort_by_key(|d| d["identifiers"].to_string());
    assert_eq!(Value::Array(got), want["devices"]);
    // The same requests, in the same order. hars has no Tuya scenes, so it
    // doesn't ask for them.
    let paths: Vec<String> = cloud
        .take()
        .into_iter()
        .map(|s| s.path)
        .filter(|p| p != ACCESS_CONFIG)
        .collect();
    let want_paths: Vec<String> = want["requests"]
        .as_array()
        .unwrap()
        .iter()
        .map(|q| q["path"].as_str().unwrap().to_owned())
        .filter(|p| p != "/v1.0/m/scene/ha/home/scenes")
        .collect();
    assert_eq!(paths, want_paths);
}

#[tokio::test]
async fn services_match_ha() {
    let (base, cloud) = cloud().await;
    let r = loaded(&base, &cloud).await;
    for step in vector("services").as_array().unwrap() {
        let call = &step["call"];
        let (domain, service) = (call[0].as_str().unwrap(), call[1].as_str().unwrap());
        cloud.take();
        let data = call[2].as_object().cloned().unwrap();
        let result = r
            .hass
            .call_service(domain, service, data, None, false, None)
            .await;
        let sent: Vec<Value> = cloud
            .take()
            .into_iter()
            .filter(|s| s.method == "POST")
            .map(|s| s.body.unwrap()["commands"].clone())
            .collect();
        assert_eq!(Value::Array(sent), step["sent"], "{call}");
        match (&result, step["error"].get("message")) {
            (Ok(_), None) => {}
            (Err(e), Some(m)) => assert_eq!(e.to_string(), m.as_str().unwrap(), "{call}"),
            _ => panic!("{call}: {result:?} against {}", step["error"]),
        }
    }
}

async fn read_packet(s: &mut tokio::net::TcpStream) -> (u8, Vec<u8>) {
    let first = s.read_u8().await.unwrap();
    let mut len = 0usize;
    let mut shift = 0;
    loop {
        let b = s.read_u8().await.unwrap();
        len |= ((b & 0x7f) as usize) << shift;
        if b & 0x80 == 0 {
            break;
        }
        shift += 7;
    }
    let mut body = vec![0; len];
    s.read_exact(&mut body).await.unwrap();
    (first, body)
}

fn publish(payload: &Value) -> Vec<u8> {
    let mut body = vec![0, 1, b't'];
    body.extend_from_slice(payload.to_string().as_bytes());
    let mut p = vec![0x30];
    let mut len = body.len();
    loop {
        let mut b = (len % 128) as u8;
        len /= 128;
        if len > 0 {
            b |= 0x80;
        }
        p.push(b);
        if len == 0 {
            break;
        }
    }
    p.extend_from_slice(&body);
    p
}

/// A broker: each connection's subscribed topics are reported, and each
/// message from `rx` is published on the connection there is. `None`
/// drops it.
async fn broker(
    mut rx: tokio::sync::mpsc::Receiver<Option<Value>>,
) -> (String, tokio::sync::mpsc::Receiver<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("tcp://{}", listener.local_addr().unwrap());
    let (tx, topics) = tokio::sync::mpsc::channel(4);
    tokio::spawn(async move {
        loop {
            let (mut s, _) = listener.accept().await.unwrap();
            let _connect = read_packet(&mut s).await;
            s.write_all(&[0x20, 2, 0, 0]).await.unwrap();
            let (_, sub) = read_packet(&mut s).await;
            let (mut at, mut these) = (2, Vec::new());
            while at + 2 <= sub.len() {
                let n = u16::from_be_bytes([sub[at], sub[at + 1]]) as usize;
                these.push(String::from_utf8_lossy(&sub[at + 2..at + 2 + n]).into_owned());
                at += 3 + n;
            }
            tx.send(these).await.unwrap();
            while let Some(Some(msg)) = rx.recv().await {
                s.write_all(&publish(&msg)).await.unwrap();
            }
        }
    });
    (url, topics)
}

#[tokio::test]
async fn pushes_match_ha_and_a_dropped_link_reconnects() {
    let (base, cloud) = cloud().await;
    let (tx, rx) = tokio::sync::mpsc::channel(8);
    let (url, mut topics) = broker(rx).await;
    *cloud.broker.lock() = url;
    let r = loaded(&base, &cloud).await;
    let want = vector("setup")["topics"].clone();
    assert_eq!(json!(topics.recv().await.unwrap()), want);
    for (i, step) in vector("pushes").as_array().unwrap().iter().enumerate() {
        if i == 2 {
            // The broker drops the link; the next message comes on a new
            // one, made with fresh credentials.
            tx.send(None).await.unwrap();
            assert_eq!(json!(topics.recv().await.unwrap()), want);
        }
        tx.send(Some(step["message"].clone())).await.unwrap();
        let expected = step["states"].clone();
        until(&format!("push {i}"), || states(&r.hass) == expected).await;
    }
    let configs = cloud
        .take()
        .iter()
        .filter(|s| s.path == ACCESS_CONFIG)
        .count();
    assert_eq!(configs, 2);
}

#[tokio::test]
async fn retries_until_the_cloud_answers() {
    let (base, cloud) = cloud().await;
    *cloud.fail.lock() = 1;
    let r = start(&base, false);
    until("retry", || entry_state(&r) == Some(EntryState::SetupRetry)).await;
    // The services exist while the cloud is down.
    for (domain, service) in [
        ("humidifier", "set_humidity"),
        ("fan", "set_direction"),
        ("select", "select_option"),
        ("number", "set_value"),
    ] {
        assert!(
            r.hass.services().has_service(domain, service),
            "{domain}.{service}"
        );
    }
    assert_eq!(states(&r.hass), json!({}));
    // Before start, HA retries once `homeassistant_started` fires.
    r.hass.start();
    until("loaded", || entry_state(&r) == Some(EntryState::Loaded)).await;
    assert_eq!(states(&r.hass), vector("setup")["states"]);
}

#[tokio::test]
async fn an_invalid_signature_is_not_retried() {
    let (base, cloud) = cloud().await;
    cloud.once.lock().insert(
        "GET /v1.0/m/life/users/homes".into(),
        VecDeque::from([json!({"error": {"code": -9999999, "msg": "sign invalid"}})]),
    );
    let r = start(&base, false);
    until("setup error", || {
        entry_state(&r) == Some(EntryState::SetupError)
    })
    .await;
}

#[tokio::test]
async fn an_expired_token_is_refreshed_and_kept() {
    let (base, cloud) = cloud().await;
    let r = start(&base, true);
    until("loaded", || entry_state(&r) == Some(EntryState::Loaded)).await;
    assert_eq!(cloud.take()[0].path, "/v1.0/m/token/refresh1");
    let kept = r.store.get("tuya1").unwrap()["data"]["token_info"].clone();
    assert_eq!(kept["access_token"], "access2");
    assert_eq!(kept["refresh_token"], "refresh2");
    assert_eq!(kept["uid"], "uid");
    // Later requests were keyed on the new refresh token, or they would
    // not have decrypted.
    assert_eq!(states(&r.hass), vector("setup")["states"]);
}

#[tokio::test]
async fn the_same_command_is_sent_once_unless_it_failed() {
    let (base, cloud) = cloud().await;
    let r = loaded(&base, &cloud).await;
    let data = || {
        json!({"entity_id": "switch.dry_child_lock"})
            .as_object()
            .cloned()
            .unwrap()
    };
    cloud.take();
    *cloud.fail.lock() = 1;
    let call = |d| {
        r.hass
            .call_service("switch", "turn_on", d, None, false, None)
    };
    assert!(call(data()).await.is_err());
    call(data()).await.unwrap();
    // The SDK's filter: the same command within 10 s, once it was sent.
    call(data()).await.unwrap();
    let posts = cloud
        .take()
        .into_iter()
        .filter(|s| s.method == "POST")
        .count();
    assert_eq!(posts, 2);
}

#[tokio::test]
async fn a_mode_out_of_range_is_not_sent() {
    let (base, cloud) = cloud().await;
    let mut spec = vector("cloud")["specifications"]["dev_dehumidifier"].clone();
    let mode = json!({"code": "mode", "desc": "", "name": "mode", "type": "Enum",
        "values": "{\"range\":[\"auto\",\"sleep\"]}"});
    for k in ["functions", "status"] {
        spec[k].as_array_mut().unwrap().push(mode.clone());
    }
    cloud.once.lock().insert(
        "GET /v1.1/m/life/dev_dehumidifier/specifications".into(),
        VecDeque::from([spec]),
    );
    let r = loaded(&base, &cloud).await;
    cloud.take();
    let call = |mode: &str| {
        let data = json!({"entity_id": "humidifier.dry", "mode": mode});
        r.hass.call_service(
            "humidifier",
            "set_mode",
            data.as_object().cloned().unwrap(),
            None,
            false,
            None,
        )
    };
    let err = call("bogus").await.unwrap_err();
    assert!(matches!(err, ServiceError::Unknown(_)), "{err:?}");
    assert_eq!(
        err.to_string(),
        "Enum value `bogus` out of range: ['auto', 'sleep']"
    );
    assert!(cloud.take().is_empty());
    call("sleep").await.unwrap();
    let sent: Vec<Value> = cloud
        .take()
        .into_iter()
        .filter(|s| s.method == "POST")
        .map(|s| s.body.unwrap()["commands"].clone())
        .collect();
    assert_eq!(sent, vec![json!([{"code": "mode", "value": "sleep"}])]);
}

#[tokio::test]
async fn overlapping_calls_send_a_command_once() {
    let (base, cloud) = cloud().await;
    let r = loaded(&base, &cloud).await;
    cloud.take();
    let call = || {
        let data = json!({"entity_id": "switch.dry_child_lock"});
        r.hass.call_service(
            "switch",
            "turn_on",
            data.as_object().cloned().unwrap(),
            None,
            false,
            None,
        )
    };
    let (a, b) = tokio::join!(call(), call());
    a.unwrap();
    b.unwrap();
    let posts = cloud
        .take()
        .into_iter()
        .filter(|s| s.method == "POST")
        .count();
    assert_eq!(posts, 1);
}

#[tokio::test]
async fn shadow_mode_never_refreshes_the_token() {
    let (base, cloud) = cloud().await;
    let hass = Hass::new();
    hass.set_shadow();
    let r = start_on(hass, &base, true);
    until("loaded", || entry_state(&r) == Some(EntryState::Loaded)).await;
    assert!(
        !cloud
            .take()
            .iter()
            .any(|s| s.path.starts_with("/v1.0/m/token/"))
    );
    let kept = r.store.get("tuya1").unwrap()["data"]["token_info"].clone();
    assert_eq!(kept["refresh_token"], "refresh1");
}

#[tokio::test]
async fn a_cancelled_call_still_keeps_the_refreshed_token() {
    let (base, cloud) = cloud().await;
    *cloud.slow_refresh.lock() = true;
    let clock = ha_core::Clock::system();
    let token = Token::from_value(&json!({
        "t": clock.now().as_millisecond() - 3 * 3_600_000, "expire_time": 3600,
        "uid": "uid", "access_token": "access1", "refresh_token": "refresh1"}));
    let client = ha_http::Client::builder(crate::USER_AGENT).build().unwrap();
    let api = Api::new(client, clock, base, token, false);
    let kept = Arc::new(Mutex::new(None));
    {
        let kept = kept.clone();
        api.on_token(move |t| *kept.lock() = Some(t.refresh_token.clone()));
    }
    let call = tokio::spawn({
        let api = api.clone();
        async move { api.get("/v1.0/m/life/users/homes", None).await }
    });
    until("refresh asked for", || {
        cloud
            .seen
            .lock()
            .iter()
            .any(|s| s.path.starts_with("/v1.0/m/token/"))
    })
    .await;
    // An automation restarted mid-call: Tuya has moved to the new pair.
    call.abort();
    until("new pair kept", || kept.lock().is_some()).await;
    assert_eq!(kept.lock().as_deref(), Some("refresh2"));
    assert_eq!(api.token().refresh_token, "refresh2");
}

#[tokio::test]
async fn a_cancelled_call_still_sends_its_command() {
    let (base, cloud) = cloud().await;
    // The fake's new tokens are already stale, so every request refreshes
    // first; a slow refresh leaves time to cancel before the command goes.
    let r = start(&base, true);
    until("loaded", || entry_state(&r) == Some(EntryState::Loaded)).await;
    until("MQTT link asked for", || {
        cloud.seen.lock().iter().any(|s| s.path == ACCESS_CONFIG)
    })
    .await;
    *cloud.slow_refresh.lock() = true;
    cloud.take();
    let hass = r.hass.clone();
    let call = tokio::spawn(async move {
        let data = json!({"entity_id": "switch.dry_child_lock"});
        hass.call_service(
            "switch",
            "turn_on",
            data.as_object().cloned().unwrap(),
            None,
            false,
            None,
        )
        .await
    });
    until("refresh asked for", || {
        cloud
            .seen
            .lock()
            .iter()
            .any(|s| s.path.starts_with("/v1.0/m/token/"))
    })
    .await;
    // An automation restarted mid-call, as HA's executor job, the command
    // still goes.
    call.abort();
    until("command sent", || {
        cloud
            .seen
            .lock()
            .iter()
            .any(|s| s.path.ends_with("/commands"))
    })
    .await;
}

#[test]
fn strings_are_shown_as_python_shows_them() {
    let list = |v: &[&str]| py_list(&v.iter().map(|s| (*s).into()).collect::<Vec<_>>());
    assert_eq!(list(&["auto", "sleep"]), "['auto', 'sleep']");
    assert_eq!(list(&["kid's mode"]), r#"["kid's mode"]"#);
    assert_eq!(list(&[r#"a'b"c"#]), r#"['a\'b"c']"#);
    assert_eq!(list(&["a\\b\n"]), r"['a\\b\n']");
    assert_eq!(list(&[]), "[]");
}

#[tokio::test]
async fn login_matches_ha_and_starts_the_entry() {
    use crate::flow::{FlowResult, Manager, schema_json};
    let (base, cloud) = cloud().await;
    let clock = ha_core::SimulatedClock::new("2026-06-01T00:00:00Z".parse().unwrap());
    let hass = Hass::with_clock(clock.clock());
    let store = ConfigEntries::in_memory(&hass, vec![]);
    let registry = Registry::in_memory(&hass, Default::default());
    let components = Components::new(&hass, registry.clone(), crate::light::Profiles::default());
    let manager = Manager::new(
        &hass,
        store.clone(),
        components,
        crate::Endpoints {
            tuya: Some(base),
            ..Default::default()
        },
        vec![],
        None,
    )
    .unwrap();
    let steps: Vec<Value> = serde_json::from_str(include_str!("vectors/config_flow.json")).unwrap();
    let mut ids = Vec::new();
    let mut original = Value::Null;
    for n in 0..2 {
        let mut id = String::new();
        for row in &steps {
            if n == 0 && row["type"] == "create_entry" {
                // A broken login reply followed by a failed QR refresh
                // must keep the last scan usable and save no credentials.
                let login = &row["requests"][0];
                let mut incomplete = login[2].clone();
                incomplete["result"]["refresh_token"] = Value::Null;
                let mut insecure = login[2].clone();
                insecure["result"]["endpoint"] = json!("http://example.invalid");
                for bad in [Value::Null, incomplete, insecure] {
                    let mut request = login.clone();
                    request[2] = bad;
                    let mut refresh = steps[3]["requests"][1].clone();
                    refresh[2] = json!({"success":false});
                    cloud.login.lock().extend([request, refresh]);
                    let FlowResult::Form { schema, errors, .. } =
                        manager.configure(&id, Some(vec![])).await.unwrap()
                    else {
                        panic!("bad credentials accepted")
                    };
                    assert_eq!(schema_json(schema.as_deref()), steps[3]["schema"]);
                    assert_eq!(errors.unwrap()[0].1, "login_error");
                    assert!(store.list().unwrap().is_empty());
                }
            }
            cloud
                .login
                .lock()
                .extend(row["requests"].as_array().unwrap().iter().cloned());
            let result = match row["input"].as_object() {
                None => manager.init(DOMAIN, "user").await.unwrap(),
                Some(answer) => manager
                    .configure(&id, Some(answer.clone().into_iter().collect()))
                    .await
                    .unwrap(),
            };
            assert!(cloud.login.lock().is_empty());
            match result {
                FlowResult::Form {
                    flow_id,
                    step_id,
                    schema,
                    errors,
                    description_placeholders,
                    ..
                } => {
                    id = flow_id;
                    assert_eq!(row["step"], step_id.as_ref());
                    assert_eq!(row["schema"], schema_json(schema.as_deref()));
                    assert_eq!(
                        row["errors"],
                        json!(errors.map(|pairs| pairs.into_iter().collect::<HashMap<_, _>>()))
                    );
                    assert_eq!(row["placeholders"], json!(description_placeholders));
                    assert_eq!(store.list().unwrap().len(), n);
                }
                FlowResult::CreateEntry {
                    title,
                    entry,
                    runtime,
                    ..
                } => {
                    assert_eq!(row["title"], title);
                    assert_eq!(row["data"], entry["data"]);
                    assert_eq!(runtime.unwrap().state, EntryState::Loaded);
                    ids.push(entry["entry_id"].as_str().unwrap().to_owned());
                }
                _ => panic!("unexpected abort"),
            }
        }
        assert_eq!(manager.in_progress(), 0);
        if n == 0 {
            original = states(&hass);
            assert!(!original.as_object().unwrap().is_empty());
        }
    }
    // Both accounts list the same devices. Removing the duplicate must
    // leave the original entry's registry rows and live entities intact.
    assert!(
        registry
            .snapshot()
            .devices
            .iter()
            .all(|device| ids.iter().all(|id| device.config_entries.contains(id)))
    );
    manager.remove_entry(&ids[1]).await.unwrap();
    assert_eq!(states(&hass), original);
    let rows = registry.snapshot();
    assert_eq!(rows.entities.len(), original.as_object().unwrap().len());
    assert!(
        rows.entities
            .iter()
            .all(|row| row.config_entry_id.as_deref() == Some(ids[0].as_str()))
    );
    manager.remove_entry(&ids[0]).await.unwrap();
}

#[tokio::test]
async fn refused_login_reauthenticates_only_the_failed_entry() {
    use crate::flow::{FlowResult, Manager, schema_json};
    for (fixture, cancel) in [
        (include_str!("vectors/reauth.json"), false),
        (include_str!("vectors/reauth_fallback.json"), false),
        (include_str!("vectors/reauth.json"), true),
    ] {
        let steps: Vec<Value> = serde_json::from_str(fixture).unwrap();
        let (base, cloud) = cloud().await;
        cloud.once.lock().insert(
            "GET /v1.0/m/life/users/homes".into(),
            VecDeque::from([json!({"error":{"code":-9999999,"msg":"sign invalid"}})]),
        );
        cloud.login.lock().extend(
            steps
                .iter()
                .flat_map(|row| row["requests"].as_array().unwrap().iter().cloned()),
        );
        let clock = ha_core::SimulatedClock::new("2026-06-01T00:00:00Z".parse().unwrap());
        let hass = Hass::with_clock(clock.clock());
        let mut failed = entry(&hass, false);
        failed.get_mut("data").unwrap()["user_code"] = steps[0]["input"]["user_code"].clone();
        let mut other = failed.clone();
        other.insert("entry_id".into(), json!("other"));
        let store = ConfigEntries::in_memory(&hass, vec![other.clone(), failed.clone()]);
        let components = Components::new(
            &hass,
            Registry::in_memory(&hass, Default::default()),
            crate::light::Profiles::default(),
        );
        let endpoints = crate::Endpoints {
            tuya: Some(base),
            ..Default::default()
        };
        let task = crate::Running::start("tuya1", Status::new(store.clone(), "tuya1"), |status| {
            crate::spawn_tuya(&components, failed, &endpoints, Some(store.clone()), status)
        });
        // Exercise both orderings at startup.
        if !cancel {
            until("failure before manager", || task.task.is_finished()).await;
        }
        let manager = Manager::new(
            &hass,
            store.clone(),
            components,
            endpoints,
            vec![task],
            None,
        )
        .unwrap();
        let events = Arc::new(Mutex::new(Vec::new()));
        let received = events.clone();
        manager.subscribe_flows(
            Arc::new(Mutex::new(true)),
            Box::new(move |v| {
                received.lock().push(v);
                true
            }),
        );
        until("QR form", || !manager.progress().is_empty()).await;
        let progress = manager.progress();
        assert_eq!(progress.len(), 1);
        let id = progress[0]["flow_id"].as_str().unwrap();
        assert_eq!(
            progress[0],
            json!({"flow_id":id,"handler":"tuya","context":steps[0]["context"],"step_id":steps[0]["step"]})
        );
        assert_eq!(
            *events.lock(),
            vec![
                json!([]),
                json!([{"type":"added","flow_id":id,"flow":progress[0]}])
            ]
        );
        assert_eq!(
            store.runtime("tuya1").unwrap().state,
            EntryState::SetupError
        );
        // A client connecting after startup gets a snapshot. Once it
        // unsubscribes, completion cannot deliver a second event.
        let active = Arc::new(Mutex::new(true));
        let initial = json!([{"type":null,"flow_id":id,"flow":progress[0]}]);
        manager.subscribe_flows(
            active.clone(),
            Box::new(move |value| {
                assert_eq!(value, initial);
                true
            }),
        );
        *active.lock() = false;
        manager.prune_flows();
        if cancel {
            // Idle dialogs can be opened again. Prefer evicting them
            // over the pending scan when the bounded list fills.
            for _ in 0..crate::flow::MAX_FLOWS {
                manager.init(DOMAIN, "user").await.unwrap();
            }
            assert_eq!(manager.progress(), progress);
            *cloud.hold_scan.lock() = true;
            let scan = {
                let manager = manager.clone();
                let id = id.to_owned();
                tokio::spawn(async move { manager.configure(&id, Some(vec![])).await })
            };
            cloud.scan_started.notified().await;
            manager.remove_entry("tuya1").await.unwrap();
            cloud.release_scan.notify_one();
            assert!(matches!(
                scan.await.unwrap(),
                Err(crate::flow::Error::UnknownFlow)
            ));
            assert_eq!(manager.tasks(), 0);
            assert_eq!(events.lock().len(), 3);
            assert!(store.get("tuya1").is_none());
        } else {
            for (i, row) in steps.iter().enumerate() {
                let input = (i != 0).then(|| {
                    row["input"]
                        .as_object()
                        .unwrap()
                        .clone()
                        .into_iter()
                        .collect()
                });
                match manager.configure(id, input).await.unwrap() {
                    FlowResult::Form {
                        step_id,
                        schema,
                        description_placeholders,
                        ..
                    } => {
                        assert_eq!(step_id.as_ref(), row["step"]);
                        assert_eq!(schema_json(schema.as_deref()), row["schema"]);
                        assert_eq!(json!(description_placeholders), row["placeholders"]);
                    }
                    FlowResult::Abort { reason, .. } => {
                        assert_eq!(reason.as_ref(), row["reason"]);
                        assert_eq!(store.get("tuya1").unwrap()["data"], row["data"]);
                    }
                    _ => panic!("created duplicate"),
                }
            }
            assert!(cloud.login.lock().is_empty());
            until("reloaded", || {
                store.runtime("tuya1").unwrap().state == EntryState::Loaded
            })
            .await;
            assert_eq!(states(&hass), vector("setup")["states"]);
            manager.reload("tuya1").await;
            until("live reload", || {
                store.runtime("tuya1").unwrap().state == EntryState::Loaded
            })
            .await;
            assert_eq!(states(&hass), vector("setup")["states"]);
            manager.remove_entry("tuya1").await.unwrap();
        }
        assert!(manager.progress().is_empty());
        assert_eq!(events.lock()[2], json!([{"type":"removed","flow_id":id}]));
        assert_eq!(store.list().unwrap(), vec![other]);
    }
}

#[tokio::test]
async fn read_only_registry_keeps_shared_devices_on_the_first_account() {
    let (base, _cloud) = cloud().await;
    let clock = ha_core::SimulatedClock::new("2026-06-01T00:00:00Z".parse().unwrap());
    let first = start_on(Hass::with_clock(clock.clock()), &base, false);
    until("first account", || {
        entry_state(&first) == Some(EntryState::Loaded)
    })
    .await;
    let mut rows = (*first.registry.snapshot()).clone();
    rows.device_file.minor = ha_registry::STORES
        .iter()
        .find(|s| s.0 == ha_registry::DEVICE_KEY)
        .unwrap()
        .2
        - 1;
    let registry = Registry::new(
        &first.hass,
        &std::env::temp_dir().join("hars-tuya-read-only"),
        rows,
    );
    assert!(registry.read_only().is_some());
    let components = Components::new(&first.hass, registry, crate::light::Profiles::default());
    let mut second = entry(&first.hass, false);
    second.insert("entry_id".into(), json!("second"));
    let store = ConfigEntries::in_memory(&first.hass, vec![second.clone()]);
    let task = crate::spawn_tuya(
        &components,
        second,
        &crate::Endpoints {
            tuya: Some(base),
            ..Default::default()
        },
        Some(store.clone()),
        Status::new(store.clone(), "second"),
    );
    until("second account", || {
        store
            .runtime("second")
            .is_some_and(|r| r.state == EntryState::Loaded)
    })
    .await;
    // No remaining entities means no second MQTT subscription task.
    assert!(task.is_finished());
    task.await.unwrap();
    assert_eq!(states(&first.hass), vector("setup")["states"]);
}

/// `devices.json`, or the file of all of HA's test devices that
/// `scripts/vectors/tuya_devices.py --all` wrote.
fn devices() -> Value {
    match std::env::var("HARS_TUYA_DEVICES") {
        Ok(path) => serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap(),
        Err(_) => serde_json::from_str(include_str!("vectors/devices.json")).unwrap(),
    }
}

/// Every state, with the time of a press or an event as the vectors have it.
fn timeless(hass: &Hass) -> Value {
    let mut out = states(hass);
    for (id, state) in out.as_object_mut().unwrap() {
        let timed = id.starts_with("button.") || id.starts_with("event.");
        if timed && state["state"].as_str().unwrap().starts_with("20") {
            state["state"] = json!("<time>");
        }
    }
    out
}

/// Panics with what differs, item by item.
fn same(what: &str, got: &Value, want: &Value) {
    let mut all = Vec::new();
    fn walk(at: String, got: &Value, want: &Value, all: &mut Vec<String>) {
        match (got, want) {
            (Value::Object(g), Value::Object(w)) => {
                let keys: std::collections::BTreeSet<&String> = g.keys().chain(w.keys()).collect();
                for k in keys {
                    match (g.get(k), w.get(k)) {
                        (Some(g), Some(w)) => walk(format!("{at}/{k}"), g, w, all),
                        (g, w) => all.push(format!("{at}/{k}: {g:?} against {w:?}")),
                    }
                }
            }
            _ if got != want => all.push(format!("{at}: {got} against {want}")),
            _ => {}
        }
    }
    walk(String::new(), got, want, &mut all);
    let (n, first) = (all.len(), all.iter().take(60).cloned().collect::<Vec<_>>());
    assert!(
        all.is_empty(),
        "{what}: {n} differences\n{}",
        first.join("\n")
    );
}

/// An object, with the entries of another over its own.
fn over(base: &Value, changed: &Value) -> Value {
    let mut out = base.as_object().unwrap().clone();
    out.extend(changed.as_object().unwrap().clone());
    Value::Object(out)
}

/// The registry's rows by unique id, with the fields the vectors keep.
fn rows(registry: &Registry, want: &Value) -> Value {
    let fields = want.as_object().unwrap().values().next().unwrap();
    let fields = fields.as_object().unwrap();
    let rows = serde_json::to_value(&registry.snapshot().entities).unwrap();
    let rows = rows.as_array().unwrap().iter().map(|row| {
        let domain = row["entity_id"]
            .as_str()
            .unwrap()
            .split('.')
            .next()
            .unwrap();
        let id = format!("{domain} {}", row["unique_id"].as_str().unwrap());
        let kept = fields.keys().map(|k| (k.clone(), row[k].clone()));
        (id, Value::Object(kept.collect()))
    });
    Value::Object(rows.collect())
}

fn check_setup(r: &Running, want: [Value; 3]) {
    let [entities, devices, states] = want;
    same("entities", &rows(&r.registry, &entities), &entities);
    let got = serde_json::to_value(&r.registry.snapshot().devices).unwrap();
    let mut got: Map<String, Value> = got
        .as_array()
        .unwrap()
        .iter()
        .map(|d| {
            let kept =
                ["manufacturer", "model", "model_id", "name"].map(|k| (k.to_owned(), d[k].clone()));
            let id = d["identifiers"][0][1].as_str().unwrap().to_owned();
            (id, Value::Object(kept.into_iter().collect()))
        })
        .collect();
    // HA has entities for these that hars has not.
    got.retain(|id, d| {
        devices.get(id).is_some() || !d["model"].as_str().unwrap().ends_with(" (unsupported)")
    });
    same("devices", &got.into(), &devices);
    same("states", &timeless(&r.hass), &states);
}

#[tokio::test]
async fn devices_match_ha() {
    let want = devices();
    let (base, cloud) = cloud().await;
    cloud.data.set(want["cloud"].clone()).unwrap();
    let (tx, rx) = tokio::sync::mpsc::channel(8);
    let (url, mut topics) = broker(rx).await;
    *cloud.broker.lock() = url;
    let clock = ha_core::SimulatedClock::new("2026-06-01T00:00:00Z".parse().unwrap());
    let r = start_on(Hass::with_clock(clock.clock()), &base, false);
    until("loaded", || entry_state(&r) == Some(EntryState::Loaded)).await;
    let metric = &want["metric"];
    check_setup(
        &r,
        ["entities", "devices", "states"].map(|k| metric[k].clone()),
    );

    let pushed = over(&metric["states"], &want["pushed"]);
    topics.recv().await.unwrap();
    for message in want["pushes"].as_array().unwrap() {
        tx.send(Some(message.clone())).await.unwrap();
    }
    for _ in 0..200 {
        if timeless(&r.hass) == pushed {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    same("pushed", &timeless(&r.hass), &pushed);

    let mut got = Map::new();
    let mut expected = Map::new();
    let mut recent = Vec::new();
    for step in want["services"].as_array().unwrap() {
        let call = &step["call"];
        let (domain, service) = (call[0].as_str().unwrap(), call[1].as_str().unwrap());
        cloud.take();
        // The SDK's filter lets the same command through after 10 s.
        let command = step["sent"].to_string();
        if recent.contains(&command) {
            tokio::time::pause();
            tokio::time::advance(Duration::from_secs(11)).await;
            tokio::time::resume();
            recent.clear();
        }
        recent.push(command);
        let data = call[2].as_object().cloned().unwrap();
        let result = r
            .hass
            .call_service(domain, service, data, None, false, None)
            .await;
        let sent = cloud
            .take()
            .into_iter()
            .filter(|s| s.path.ends_with("/commands"));
        let sent: Vec<Value> = sent.map(|s| s.body.unwrap()["commands"].clone()).collect();
        let error = result.err().map(|e| e.to_string());
        got.insert(call.to_string(), json!({"sent": sent, "error": error}));
        let error = step["error"].get("message");
        expected.insert(
            call.to_string(),
            json!({"sent": step["sent"], "error": error}),
        );
    }
    same("services", &got.into(), &expected.into());
}

#[tokio::test]
async fn devices_match_ha_in_fahrenheit() {
    let want = devices();
    let (base, cloud) = cloud().await;
    cloud.data.set(want["cloud"].clone()).unwrap();
    let hass = Hass::new();
    let mut config = (*hass.config()).clone();
    config.unit_system_v2 = "us_customary".into();
    hass.set_config(config);
    let r = start_on(hass, &base, false);
    until("loaded", || entry_state(&r) == Some(EntryState::Loaded)).await;
    let (metric, us) = (&want["metric"], &want["us_customary"]);
    check_setup(
        &r,
        ["entities", "devices", "states"].map(|k| over(&metric[k], &us[k])),
    );
}

/// The next start: what the user chose for an entity is kept, and a device
/// that left the account goes (`cleanup_device_registry`).
#[tokio::test]
async fn a_restart_keeps_the_users_choices_and_drops_gone_devices() {
    let mut account = devices()["cloud"].clone();
    let (base, cloud) = cloud().await;
    cloud.data.set(account.clone()).unwrap();
    let r = loaded(&base, &cloud).await;
    let options = json!({"sensor": {"unit_of_measurement": "°F"}});
    let choices = EntityPatch {
        options: Some(options),
        device_class: Some(Some("door".into())),
        ..Default::default()
    };
    r.registry.update_entity("sensor.aqi_temperature", choices);
    let rows = (*r.registry.snapshot()).clone();
    let was = states(&r.hass)["sensor.aqi_temperature"].clone();
    drop(r);

    let devices = account["devices"].as_array_mut().unwrap();
    let kept = devices.len() - 1;
    devices.retain(|d| d["name"] != "Smogo");
    assert_eq!(devices.len(), kept);
    let (base, cloud) = self::cloud().await;
    cloud.data.set(account).unwrap();
    let hass = Hass::new();
    let registry = Registry::in_memory(&hass, rows);
    let r = start_with(hass, registry, &base, false);
    until("loaded", || entry_state(&r) == Some(EntryState::Loaded)).await;
    let celsius: f64 = was["state"].as_str().unwrap().parse().unwrap();
    let now = states(&r.hass)["sensor.aqi_temperature"].clone();
    let fahrenheit: f64 = now["state"].as_str().unwrap().parse().unwrap();
    assert!((fahrenheit - (celsius * 1.8 + 32.0)).abs() < 1e-9);
    assert_eq!(now["attributes"]["unit_of_measurement"], "°F");
    assert_eq!(now["attributes"]["device_class"], "door");
    let rows = r.registry.snapshot();
    assert_eq!(rows.devices.len(), kept);
    assert!(
        rows.devices
            .iter()
            .all(|d| d.name.as_deref() != Some("Smogo"))
    );
}

/// A reload takes every entity's handler away: a command after it goes to
/// the cloud once.
#[tokio::test]
async fn a_reloaded_entry_sends_a_command_once() {
    let (base, cloud) = cloud().await;
    cloud.data.set(devices()["cloud"].clone()).unwrap();
    let hass = Hass::new();
    let entry = entry(&hass, false);
    let store = ConfigEntries::in_memory(&hass, vec![entry.clone()]);
    let registry = Registry::in_memory(&hass, Default::default());
    let components = Components::new(&hass, registry, crate::light::Profiles::default());
    let endpoints = crate::Endpoints {
        tuya: Some(base),
        ..Default::default()
    };
    let task = crate::Running::start("tuya1", Status::new(store.clone(), "tuya1"), |status| {
        crate::spawn_tuya(&components, entry, &endpoints, Some(store.clone()), status)
    });
    let tasks = vec![task];
    let manager =
        crate::flow::Manager::new(&hass, store.clone(), components, endpoints, tasks, None)
            .unwrap();
    let is_loaded = || {
        let runtime = store.runtime("tuya1");
        runtime.is_some_and(|r| r.state == EntryState::Loaded)
    };
    until("loaded", is_loaded).await;
    manager.reload("tuya1").await;
    until("reloaded", is_loaded).await;
    for (domain, service, id) in [
        ("button", "press", "button.v20_reset_filter"),
        ("cover", "open_cover", "cover.kitchen_blinds_blind"),
        ("vacuum", "start", "vacuum.v20"),
    ] {
        assert!(states(&hass).get(id).is_some(), "{id}");
        cloud.take();
        let data = json!({"entity_id": id}).as_object().cloned().unwrap();
        hass.call_service(domain, service, data, None, false, None)
            .await
            .unwrap();
        let sent = cloud.take();
        let sent = sent.iter().filter(|s| s.path.ends_with("/commands"));
        assert_eq!(sent.count(), 1, "{id}");
    }
    manager.remove_entry("tuya1").await.unwrap();
}

/// A reply without a list the SDK needs fails set-up, as in HA, and the
/// account's devices stay.
#[tokio::test]
async fn a_malformed_reply_keeps_the_devices() {
    let (base, cloud) = cloud().await;
    let r = loaded(&base, &cloud).await;
    let rows = (*r.registry.snapshot()).clone();
    drop(r);
    let id = vector("cloud")["devices"][0]["id"].clone();
    let id = id.as_str().unwrap();
    for (path, result) in [
        ("/v1.0/m/life/users/homes".to_owned(), Value::Null),
        ("/v1.0/m/life/users/homes".to_owned(), json!([{}])),
        (
            "/v1.0/m/life/users/homes".to_owned(),
            json!([{"ownerId": 42}]),
        ),
        (
            "/v1.0/m/life/users/homes".to_owned(),
            json!([{"name": "Home"}]),
        ),
        ("/v1.0/m/life/ha/home/devices".to_owned(), Value::Null),
        ("/v1.0/m/life/ha/home/devices".to_owned(), json!({})),
        ("/v1.0/m/life/ha/home/devices".to_owned(), json!([{}])),
        (
            "/v1.0/m/life/ha/home/devices".to_owned(),
            json!([{"id": id, "status": null}]),
        ),
        (
            format!("/v1.1/m/life/{id}/specifications"),
            json!({"functions": [{}], "status": []}),
        ),
        (
            format!("/v1.0/m/life/devices/{id}/status"),
            json!({"productKey": "p", "dpStatusRelationDTOS": [{"supportLocal": true}]}),
        ),
        (
            format!("/v1.0/m/life/devices/{id}/status"),
            json!({"dpStatusRelationDTOS": []}),
        ),
        (format!("/v1.1/m/life/{id}/specifications"), json!({})),
        (format!("/v1.0/m/life/devices/{id}/status"), json!({})),
        (format!("/v1.0/m/life/ha/{id}/dp-report-types"), Value::Null),
    ] {
        let once = VecDeque::from([result]);
        cloud.once.lock().insert(format!("GET {path}"), once);
        let hass = Hass::new();
        let registry = Registry::in_memory(&hass, rows.clone());
        let r = start_with(hass, registry, &base, false);
        until(&path, || entry_state(&r) == Some(EntryState::SetupRetry)).await;
        let now = r.registry.snapshot();
        assert_eq!(now.devices.len(), rows.devices.len(), "{path}");
        assert_eq!(now.entities.len(), rows.entities.len(), "{path}");
    }
}

/// `EntityPlatform._async_add_entity`: on a device the user disabled, a new
/// entity is disabled by it.
#[tokio::test]
async fn entities_of_a_disabled_device_do_not_run() {
    let (base, cloud) = cloud().await;
    let r = loaded(&base, &cloud).await;
    let mut rows = (*r.registry.snapshot()).clone();
    assert!(!states(&r.hass).as_object().unwrap().is_empty());
    drop(r);
    let was = rows.entities.len();
    // One entity of a device is left, so that the others are new.
    for device in &mut rows.devices {
        let device = Arc::make_mut(device);
        device.disabled_by = Some("user".into());
        let mut first = true;
        let id = device.id.clone();
        rows.entities
            .retain(|e| e.device_id.as_deref() != Some(id.as_str()) || std::mem::take(&mut first));
    }
    assert!(rows.entities.len() < was);
    let hass = Hass::new();
    let registry = Registry::in_memory(&hass, rows);
    let r = start_with(hass, registry, &base, false);
    until("loaded", || entry_state(&r) == Some(EntryState::Loaded)).await;
    let now = r.registry.snapshot();
    assert_eq!(now.entities.len(), was);
    for e in &now.entities {
        assert_eq!(e.disabled_by.as_deref(), Some("device"), "{}", e.entity_id);
    }
    assert_eq!(states(&r.hass), json!({}));
}

/// With a registry hars can't write, an entity HA would add as disabled is
/// not there at all.
#[tokio::test]
async fn read_only_registry_leaves_out_entities_that_start_disabled() {
    let want = devices();
    let rows = |disabled: bool| {
        let rows = want["metric"]["entities"].as_object().unwrap().values();
        let mut ids: Vec<String> = rows
            .filter(|e| e["disabled_by"].is_null() != disabled)
            .map(|e| e["entity_id"].as_str().unwrap().to_owned())
            .collect();
        ids.sort();
        ids
    };
    assert!(rows(true).contains(&"button.poopy_nano_2_factory_reset".to_owned()));
    for disable_new in [false, true] {
        let (base, cloud) = cloud().await;
        cloud.data.set(want["cloud"].clone()).unwrap();
        let hass = Hass::new();
        let mut newer = ha_registry::Registries::default();
        newer.device_file.minor = 999;
        let dir = std::env::temp_dir().join("hars-tuya-read-only-new");
        let registry = Registry::new(&hass, &dir, newer);
        assert!(registry.read_only().is_some());
        let components = Components::new(&hass, registry, crate::light::Profiles::default());
        let mut entry = entry(&hass, false);
        entry.insert("pref_disable_new_entities".into(), json!(disable_new));
        let store = ConfigEntries::in_memory(&hass, vec![entry.clone()]);
        let endpoints = crate::Endpoints {
            tuya: Some(base),
            ..Default::default()
        };
        let status = Status::new(store.clone(), "tuya1");
        let task = crate::spawn_tuya(&components, entry, &endpoints, Some(store.clone()), status);
        until("loaded", || {
            store
                .runtime("tuya1")
                .is_some_and(|r| r.state == EntryState::Loaded)
        })
        .await;
        let got: Vec<String> = states(&hass).as_object().unwrap().keys().cloned().collect();
        let shown = if disable_new { Vec::new() } else { rows(false) };
        assert_eq!(got, shown);
        task.abort();
    }
}

/// The SDK's conversions of a value in a local-format push.
#[test]
fn conversions_match_the_sdk() {
    let v: Value = serde_json::from_str(include_str!("vectors/conversions.json")).unwrap();
    for case in v.as_array().unwrap() {
        let (_, local) = super::model::Local::parse(&case["relation"]).unwrap();
        // A colour is JSON in a string, which Python spaces otherwise.
        let read = |v: &Value| {
            let object = v.as_str().and_then(|s| serde_json::from_str(s).ok());
            object.filter(Value::is_object).unwrap_or(v.clone())
        };
        let got = local.convert(&case["value"]);
        let want = case.get("result");
        assert_eq!(got.as_ref().map(read), want.map(read), "{case}");
    }
}

/// `CONTEXT_RECENT_TIME_SECONDS`: what a device reports within 5 s of a
/// service call is that call's doing.
#[tokio::test]
async fn a_report_soon_after_a_call_has_its_context() {
    let want = devices();
    let pushed = over(&want["metric"]["states"], &want["pushed"]);
    // One entity that the pushes change for each domain that has services.
    let mut calls: HashMap<&str, &Value> = HashMap::new();
    for step in want["services"].as_array().unwrap() {
        let id = step["call"][2]["entity_id"].as_str().unwrap();
        let domain = step["call"][0].as_str().unwrap();
        if step["error"].is_null() && domain != "button" && !want["pushed"][id].is_null() {
            calls.entry(domain).or_insert(&step["call"]);
        }
    }
    assert_eq!(calls.len(), 9, "{:?}", calls.keys());
    for (seconds, recent) in [(3, true), (6, false)] {
        let (base, cloud) = cloud().await;
        cloud.data.set(want["cloud"].clone()).unwrap();
        let (tx, rx) = tokio::sync::mpsc::channel(8);
        let (url, mut topics) = broker(rx).await;
        *cloud.broker.lock() = url;
        let clock = ha_core::SimulatedClock::new("2026-06-01T00:00:00Z".parse().unwrap());
        let r = start_on(Hass::with_clock(clock.clock()), &base, false);
        until("loaded", || entry_state(&r) == Some(EntryState::Loaded)).await;
        topics.recv().await.unwrap();
        let context = ha_core::Context::at(r.hass.clock().now()).with_user("u1");
        for call in calls.values() {
            let data = call[2].as_object().cloned().unwrap();
            let (domain, service) = (call[0].as_str().unwrap(), call[1].as_str().unwrap());
            r.hass
                .call_service(domain, service, data, None, false, Some(context.clone()))
                .await
                .unwrap();
        }
        clock.jump_to(r.hass.clock().now() + Duration::from_secs(seconds));
        for message in want["pushes"].as_array().unwrap() {
            tx.send(Some(message.clone())).await.unwrap();
        }
        until("pushes", || timeless(&r.hass) == pushed).await;
        for call in calls.values() {
            let id = call[2]["entity_id"].as_str().unwrap();
            let id = ha_core::EntityId::parse(id).unwrap();
            let state = r.hass.states().get(&id).unwrap();
            assert_eq!(state.context == context, recent, "{id} after {seconds} s");
        }
    }
}
