//! Replays what HA 2026.6.1 with PyChromecast 14.0.10 did with a fake
//! device (`vectors/player.json`, from `scripts/vectors/cast.py`): every
//! message to the device, every state, every error and the registry rows.
//! The same connection task runs, over an in-memory stream with a paused
//! clock. Then what a recording can't show: retries, dead connections and
//! discovery against sockets on 127.0.0.1.

use super::models::{Device, Service};
use super::*;
use crate::esphome::client::BoxStream;
use ha_core::{Hass, ServiceError};
use ha_registry::{Lookup, Registries, Registry};
use parking_lot::Mutex;
use serde_json::json;
use std::collections::{HashMap, VecDeque};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};
use tokio::time::{Instant, sleep, timeout};

const HEARTBEAT: &str = "urn:x-cast:com.google.cast.tp.heartbeat";
const RECEIVER: &str = "urn:x-cast:com.google.cast.receiver";
const CONNECTION: &str = "urn:x-cast:com.google.cast.tp.connection";

/// A message as the vectors have it: the other end, namespace and payload.
type Message = (String, String, Value);

fn frame(source: &str, namespace: &str, payload: &Value) -> Vec<u8> {
    let mut frame = Vec::new();
    // Written as from `sender-0`: the tests' device gives its own name.
    proto::encode(&mut frame, "*", namespace, &payload.to_string());
    let mut body = frame[4..].to_vec();
    // A field that comes again replaces the first.
    body.extend([0x12, source.len() as u8]);
    body.extend(source.as_bytes());
    let mut out = (body.len() as u32).to_be_bytes().to_vec();
    out.extend(body);
    out
}

/// The device's end of a connection.
struct Wire<S = DuplexStream> {
    stream: S,
    buffer: Vec<u8>,
}

impl<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin> Wire<S> {
    fn new(stream: S) -> Self {
        let buffer = Vec::new();
        Self { stream, buffer }
    }

    async fn send(&mut self, source: &str, namespace: &str, payload: &Value) {
        let frame = frame(source, namespace, payload);
        self.stream.write_all(&frame).await.unwrap();
    }

    /// The next message; `None` when the other end hung up.
    async fn read(&mut self) -> Option<Message> {
        loop {
            if let Some(n) = proto::frame_length(&self.buffer).unwrap()
                && self.buffer.len() >= 4 + n
            {
                let body: Vec<u8> = self.buffer.drain(..4 + n).skip(4).collect();
                let message = proto::decode(&body).unwrap();
                assert_eq!(message.source, "sender-0");
                // `destination_id`: after the version and the source.
                let at = 2 + 2 + message.source.len();
                assert_eq!(body[at], 0x1a);
                let to = &body[at + 2..at + 2 + usize::from(body[at + 1])];
                return Some((
                    String::from_utf8(to.to_vec()).unwrap(),
                    message.namespace.to_owned(),
                    serde_json::from_str(message.payload).unwrap(),
                ));
            }
            match self.stream.read_buf(&mut self.buffer).await {
                Ok(0) | Err(_) => return None,
                Ok(_) => {}
            }
        }
    }

    /// The next message but for the pings, which are answered.
    async fn next(&mut self) -> Option<Message> {
        loop {
            let message = self.read().await?;
            if message.1 != HEARTBEAT {
                return Some(message);
            }
            if message.2["type"] == "PING" {
                let pong = json!({"type": "PONG", "requestId": message.2["requestId"]});
                self.send("receiver-0", HEARTBEAT, &pong).await;
            }
        }
    }
}

/// Connections made, by port, until the test takes them.
type Dialled = Arc<Mutex<HashMap<u16, VecDeque<DuplexStream>>>>;

fn dialler() -> (Dial, Dialled) {
    let dialled = Dialled::default();
    let made = dialled.clone();
    let dial: Dial = Arc::new(move |_, port| {
        let made = made.clone();
        Box::pin(async move {
            let (ours, theirs) = tokio::io::duplex(1 << 20);
            made.lock().entry(port).or_default().push_back(theirs);
            Ok(Box::new(ours) as BoxStream)
        })
    });
    (dial, dialled)
}

async fn dialled(dialled: &Dialled, port: u16) -> Wire {
    let wait = async {
        loop {
            let stream = dialled.lock().get_mut(&port).and_then(VecDeque::pop_front);
            match stream {
                Some(stream) => return Wire::new(stream),
                None => sleep(Duration::from_millis(1)).await,
            }
        }
    };
    timeout(Duration::from_secs(700), wait)
        .await
        .expect("no connection was made")
}

pub(super) struct Setup {
    pub(super) hass: Hass,
    pub(super) registry: Arc<Registry>,
    pub(super) components: Arc<Components>,
}

pub(super) fn setup() -> Setup {
    let hass = Hass::new();
    let registry = Registry::in_memory(&hass, Registries::default());
    let components = Components::new(&hass, Lookup::from(registry.clone()), Default::default());
    components.media_players();
    Setup {
        hass,
        registry,
        components,
    }
}

fn entry(data: &Value) -> Map<String, Value> {
    let entry = json!({"entry_id": "cast-entry", "domain": "cast", "data": data});
    entry.as_object().unwrap().clone()
}

pub(super) fn service(port: u16) -> Service {
    Service {
        instance: Some(format!("device-{port}")),
        host: "127.0.0.1".into(),
        port,
    }
}

fn device(v: &Value) -> Device {
    let cast_type = match v["cast_type"].as_str().unwrap() {
        "cast" => status::CastType::Cast,
        "audio" => status::CastType::Audio,
        _ => status::CastType::Group,
    };
    let text = |key: &str| v[key].as_str().unwrap().to_owned();
    Device {
        uuid: uuid::Uuid::parse(&text("uuid")).unwrap(),
        name: Some(text("name")),
        model: text("model"),
        kind: Some((cast_type, text("manufacturer"))),
    }
}

pub(super) fn tv() -> Device {
    device(
        &json!({"uuid": "11111111-2222-3333-4444-555555555501", "name": "TV",
        "model": "Chromecast", "cast_type": "cast", "manufacturer": "Google Inc."}),
    )
}

/// HA signs a URL of its own; `hars` can't, and gives it unsigned.
fn unsigned(value: &mut Value) {
    match value {
        Value::String(text) => {
            if let Some((url, _)) = text.split_once("?authSig=") {
                *text = url.to_owned();
            }
        }
        Value::Array(items) => items.iter_mut().for_each(unsigned),
        Value::Object(map) => map.values_mut().for_each(unsigned),
        _ => {}
    }
}

/// The states, with what differs between two runs made the same, and the
/// proxied picture `hars` doesn't have taken out.
fn states(hass: &Hass) -> Value {
    let mut states = Map::new();
    for state in hass.states().all() {
        let mut attributes = serde_json::to_value(&state.attributes).unwrap();
        if let Some(at) = attributes.get_mut("media_position_updated_at") {
            assert!(at.as_str().unwrap().ends_with("+00:00"));
            *at = json!("<time>");
        }
        let id = state.entity_id.to_string();
        states.insert(
            id,
            json!({"state": state.state.as_str(), "attributes": attributes}),
        );
    }
    Value::Object(states)
}

struct Replay {
    name: String,
    setup: Setup,
    hub: Arc<Hub>,
    dialled: Dialled,
    ports: HashMap<String, u16>,
    wires: HashMap<String, Wire>,
    /// The request ids HA used and the ones we did, by device.
    ids: HashMap<String, HashMap<u64, Value>>,
}

impl Replay {
    fn new(name: &str, scenario: &Value) -> Self {
        let setup = setup();
        let text = |key: &str| scenario[key].as_str().map(str::to_owned);
        setup.hass.set_config(ha_core::config::CoreConfig {
            internal_url: text("internal_url"),
            external_url: text("external_url"),
            ..Default::default()
        });
        let (dial, dialled) = dialler();
        let at = Where {
            dial,
            local: Local {
                port: 8123,
                ip: Some(text("local_ip").unwrap().parse().unwrap()),
            },
            ..Default::default()
        };
        let hub = Hub::new(setup.components.clone(), &entry(&scenario["data"]), at);
        let devices = scenario["devices"].as_array().unwrap();
        let labels = devices
            .iter()
            .map(|d| d["label"].as_str().unwrap().to_owned());
        Self {
            name: name.to_owned(),
            setup,
            hub,
            dialled,
            ports: labels.zip(10_000..).collect(),
            wires: HashMap::new(),
            ids: HashMap::new(),
        }
    }

    async fn wire(&mut self, label: &str) -> &mut Wire {
        if !self.wires.contains_key(label) {
            let wire = dialled(&self.dialled, self.ports[label]).await;
            self.wires.insert(label.to_owned(), wire);
        }
        self.wires.get_mut(label).unwrap()
    }

    /// The messages of a step: ours are what HA sent, the device's are
    /// sent to us.
    async fn exchange(&mut self, at: &str, log: &Value) {
        for line in log.as_array().unwrap() {
            let text = |i: usize| line[i].as_str().unwrap();
            let (label, peer, namespace) = (text(0), text(2), text(3));
            let mut payload = line[4].clone();
            let id = payload.get("requestId").and_then(Value::as_u64);
            if text(1) == "d" {
                if let Some(ours) = id.and_then(|id| self.ids.get(label)?.get(&id)) {
                    payload["requestId"] = ours.clone();
                }
                self.wire(label).await.send(peer, namespace, &payload).await;
                continue;
            }
            unsigned(&mut payload);
            let ping = namespace == HEARTBEAT;
            let wire = self.wire(label).await;
            let read = async {
                if ping {
                    wire.read().await
                } else {
                    wire.next().await
                }
            };
            let read = timeout(Duration::from_secs(60), read).await;
            let (to, ns, mut sent) = read
                .unwrap_or_else(|_| panic!("{at}: {label} was not sent {line}"))
                .unwrap_or_else(|| panic!("{at}: hung up on {label} before {line}"));
            if let Some(id) = id {
                let ours = std::mem::replace(&mut sent["requestId"], json!(id));
                assert!(ours.as_u64().is_some_and(|n| n > 0), "{at}: {sent}");
                self.ids
                    .entry(label.to_owned())
                    .or_default()
                    .insert(id, ours);
            }
            assert_eq!(
                (to.as_str(), ns.as_str(), sent),
                (peer, namespace, payload),
                "{at}"
            );
        }
    }

    /// Nothing more was sent.
    async fn quiet(&mut self, at: &str) {
        for (label, wire) in &mut self.wires {
            if let Ok(Some(more)) = timeout(Duration::from_millis(50), wire.next()).await {
                panic!("{at}: {label} was also sent {more:?}");
            }
        }
    }

    async fn step(&mut self, n: usize, scenario: &Value) {
        let step = &scenario["steps"][n];
        let at = format!("{} step {n}", self.name);
        let label = |key: &str| step.get(key).and_then(Value::as_str);
        let mut call = None;
        if let Some(label) = label("discover") {
            let port = self.ports[label];
            let found = scenario["devices"].as_array().unwrap();
            let found = found.iter().find(|d| d["label"] == label).unwrap();
            let dynamic = found["dynamic"] == true;
            self.hub.add(device(found), dynamic, vec![service(port)]);
        } else if let Some(name) = label("call") {
            let (hass, name) = (self.setup.hass.clone(), name.to_owned());
            let data = step["data"].as_object().unwrap().clone();
            call = Some(tokio::spawn(async move {
                hass.call_service("media_player", &name, data, None, false, None)
                    .await
            }));
        } else if let Some(label) = label("drop") {
            self.wires.remove(label);
            self.ids.remove(label);
        }
        self.exchange(&at, &step["log"]).await;
        if let Some(call) = call {
            let result = call.await.unwrap().map(drop);
            assert_error(&at, result, step.get("error"));
        }
        self.quiet(&at).await;
        let mut expected = step["states"].clone();
        for state in expected.as_object_mut().unwrap().values_mut() {
            if let Some(local) = state["attributes"].get_mut("entity_picture_local") {
                *local = Value::Null;
            }
        }
        assert_eq!(states(&self.setup.hass), expected, "{at}");
    }

    fn registries(&self, expected: &Value) {
        let now = self.setup.registry.snapshot();
        let mut entities: Vec<Value> = now.entities.iter().map(|e| json!(**e)).collect();
        entities.sort_by_key(|e| e["entity_id"].as_str().unwrap().to_owned());
        let mut devices: Vec<Value> = now.devices.iter().map(|d| json!(**d)).collect();
        devices.sort_by_key(|d| d["identifiers"].to_string());
        for (kind, rows) in [("devices", devices), ("entities", entities)] {
            let expected = expected[kind].as_array().unwrap();
            assert_eq!(rows.len(), expected.len(), "{}: {kind}", self.name);
            for (row, expected) in rows.iter().zip(expected) {
                for (key, value) in expected.as_object().unwrap() {
                    assert_eq!(&row[key], value, "{}: {kind} {key}", self.name);
                }
            }
        }
    }
}

fn assert_error(at: &str, result: Result<(), ServiceError>, expected: Option<&Value>) {
    let Some(expected) = expected else {
        result.unwrap_or_else(|e| panic!("{at}: {e}"));
        return;
    };
    let error = result.expect_err(at);
    assert_eq!(error.to_string(), expected["message"], "{at}");
    let raised = match (&error, expected["type"].as_str().unwrap()) {
        (ServiceError::Failed(_), "HomeAssistantError") => None,
        (ServiceError::Translated(raised), "HomeAssistantError")
        | (ServiceError::Validation(raised), "ServiceNotSupported") => Some(raised),
        (ServiceError::Unknown(_), "TypeError" | "KeyError" | "JSONDecodeError") => None,
        (_, kind) => panic!("{at}: {error:?} isn't a {kind}"),
    };
    let raised = raised.map(|r| {
        (
            json!(r.key.as_str()),
            json!(r.domain.as_str()),
            json!(r.placeholders),
        )
    });
    let expected = expected.get("translation_key").map(|key| {
        (
            key.clone(),
            expected["translation_domain"].clone(),
            expected["translation_placeholders"].clone(),
        )
    });
    assert_eq!(raised, expected, "{at}");
}

/// Every scenario of `vectors/player.json`.
#[tokio::test(start_paused = true)]
async fn devices_are_driven_and_shown_as_ha_does() {
    let scenarios: Value = serde_json::from_str(include_str!("vectors/player.json")).unwrap();
    let scenarios = scenarios.as_object().unwrap();
    assert_eq!(scenarios.len(), 17);
    for (name, scenario) in scenarios {
        let mut replay = Replay::new(name, scenario);
        for n in 0..scenario["steps"].as_array().unwrap().len() {
            replay.step(n, scenario).await;
        }
        replay.registries(&scenario["registries"]);
        replay.hub.stop();
        sleep(Duration::from_millis(1)).await;
        assert_eq!(states(&replay.setup.hass), json!({}), "{name}");
        // Stopped, it hangs up.
        for (label, wire) in &mut replay.wires {
            assert_eq!(wire.next().await, None, "{name}: {label}");
        }
        assert_eq!(Arc::strong_count(&replay.hub), 1, "{name}");
    }
}

/// `vectors/playlists.json`: `parse_playlist` of each file.
#[test]
fn playlists_as_ha_reads_them() {
    let vectors: Value = serde_json::from_str(include_str!("vectors/playlists.json")).unwrap();
    for case in vectors.as_array().unwrap() {
        let text = |key: &str| case.get(key).and_then(Value::as_str).unwrap_or_default();
        let body = text("body");
        let body: Vec<u8> = (0..body.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&body[i..i + 2], 16).unwrap())
            .collect();
        let expected = if case["supported"] == true {
            Err(playlist::Error::Supported)
        } else if let Some(error) = case.get("error").and_then(Value::as_str) {
            Err(playlist::Error::Bad(error.replace("<base>", "http://h/")))
        } else {
            Ok(playlist::Item {
                url: text("url").to_owned(),
                title: case["title"].as_str().map(str::to_owned),
            })
        };
        let url = format!("http://h/{}", text("name"));
        let parsed = playlist::parse(&url, text("content_type"), &body);
        assert_eq!(parsed, expected, "{case}");
    }
}

/// `vectors/config_flow.json`: the form, its errors, the entry and the
/// second flow's refusal.
#[tokio::test(start_paused = true)]
async fn the_config_flow_is_has() {
    use crate::flow::{Error, FlowResult, Manager, SOURCE_USER, schema_json};
    let vectors: Value = serde_json::from_str(include_str!("vectors/config_flow.json")).unwrap();
    for case in vectors.as_array().unwrap() {
        let Setup {
            hass, components, ..
        } = setup();
        let entries = crate::config_entries::ConfigEntries::in_memory(&hass, Vec::new());
        let endpoints = crate::Endpoints {
            cast: Where {
                // Discovery finds nothing, and known hosts don't answer.
                mdns: SocketAddrV4::new(std::net::Ipv4Addr::LOCALHOST, 9),
                ports: Ports { https: 9, http: 9 },
                dial: dialler().0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut case = case.clone();
        if let Some(hosts) = case["input"].get("known_hosts").and_then(Value::as_array)
            && !hosts.is_empty()
            && case.get("result").is_some()
        {
            // Not the documentation addresses of the vectors: a task runs.
            for key in ["input", "result"] {
                let text = case[key].to_string();
                let text = text
                    .replace("192.0.2.31", "127.0.0.1")
                    .replace("tv.example", "::1");
                case[key] = serde_json::from_str(&text).unwrap();
            }
        }
        let flows =
            Manager::new(&hass, entries.clone(), components, endpoints, vec![], None).unwrap();
        let shown = flows.init(DOMAIN, SOURCE_USER).await.unwrap();
        let FlowResult::Form {
            flow_id,
            step_id,
            schema,
            errors,
            ..
        } = shown
        else {
            panic!("{shown:?}");
        };
        let form = json!({"type": "form", "step_id": step_id, "errors": errors.map(|_| 0),
                          "data_schema": schema_json(schema.as_deref())});
        assert_eq!(form, case["form"]);
        let input = case["input"].as_object().unwrap().clone();
        let result = flows
            .configure(&flow_id, Some(input.into_iter().collect()))
            .await;
        if let Some(expected) = case.get("invalid") {
            let Err(Error::InvalidData(errors)) = result else {
                panic!("{result:?}");
            };
            for (key, message) in expected.as_object().unwrap() {
                let ours = match &errors[key] {
                    Value::String(ours) => ours.clone(),
                    // The generator wrote the list as Python shows it.
                    ours => ours.to_string(),
                };
                assert_eq!(json!(ours), *message);
            }
            continue;
        }
        let Ok(FlowResult::CreateEntry { title, entry, .. }) = result else {
            panic!("{result:?}");
        };
        let expected = &case["result"];
        assert_eq!(title, expected["title"].as_str().unwrap());
        for key in ["data", "options", "unique_id", "version", "minor_version"] {
            assert_eq!(entry[key], expected[key], "{key}");
        }
        let entry_id = entry["entry_id"].as_str().unwrap();
        let state = entries.runtime(entry_id).unwrap().state;
        assert_eq!(state, EntryState::Loaded);
        let again = flows.init(DOMAIN, SOURCE_USER).await.unwrap();
        let FlowResult::Abort { reason, .. } = again else {
            panic!("{again:?}");
        };
        assert_eq!(reason, case["again"]["reason"].as_str().unwrap());
        // It unloads, and can then be added again.
        assert_eq!(flows.remove_entry(entry_id).await, Some(false));
        let again = flows.init(DOMAIN, SOURCE_USER).await.unwrap();
        assert!(matches!(again, FlowResult::Form { .. }));
    }
}

/// Connection attempts, by when they were made; `answer` is given each.
pub(super) fn counted(
    answer: fn() -> std::io::Result<BoxStream>,
) -> (Dial, Arc<Mutex<Vec<Instant>>>) {
    let times = Arc::new(Mutex::new(Vec::new()));
    let made = times.clone();
    let dial: Dial = Arc::new(move |_, _| {
        made.lock().push(Instant::now());
        Box::pin(async move { answer() })
    });
    (dial, times)
}

fn waits(times: &Mutex<Vec<Instant>>) -> Vec<u64> {
    let times = times.lock();
    let pairs = times.iter().zip(times.iter().skip(1));
    pairs.map(|(a, b)| (*b - *a).as_secs()).collect()
}

pub(super) fn hub(setup: &Setup, dial: Dial) -> Arc<Hub> {
    let at = Where {
        dial,
        ..Default::default()
    };
    Hub::new(setup.components.clone(), &entry(&json!({})), at)
}

/// A device that is off is tried ever less often, and at once when it is
/// announced somewhere new.
#[tokio::test(start_paused = true)]
async fn a_device_that_is_off_is_tried_ever_less_often() {
    let setup = setup();
    let (dial, times) = counted(|| Err(std::io::ErrorKind::ConnectionRefused.into()));
    let hub = hub(&setup, dial);
    hub.add(tv(), false, vec![service(1)]);
    sleep(Duration::from_secs(1300)).await;
    assert_eq!(waits(&times), [5, 10, 20, 40, 80, 160, 300, 300, 300]);
    let shown = states(&setup.hass);
    assert_eq!(shown["media_player.tv"]["state"], "unavailable");

    // Nothing announces it any more: it is still tried where it was.
    hub.moved(tv().uuid, vec![]);
    let before = times.lock().len();
    sleep(Duration::from_secs(1)).await;
    assert_eq!(times.lock().len(), before);
    hub.moved(tv().uuid, vec![service(2)]);
    sleep(Duration::from_secs(1)).await;
    assert_eq!(times.lock().len(), before + 1);
    hub.stop();
}

/// One that hangs up on us at once isn't dialled in a loop.
#[tokio::test(start_paused = true)]
async fn a_device_that_hangs_up_is_waited_for() {
    let setup = setup();
    let (dial, times) = counted(|| Ok(Box::new(tokio::io::duplex(1 << 16).0)));
    let hub = hub(&setup, dial);
    hub.add(tv(), false, vec![service(1)]);
    sleep(Duration::from_secs(1000)).await;
    let waits = waits(&times);
    assert!(waits.len() < 10 && waits[0] == 0, "{waits:?}");
    hub.stop();
}

/// Answer the first status and ping of a connection.
async fn greet(wire: &mut Wire) {
    for expected in [CONNECTION, RECEIVER] {
        assert_eq!(wire.read().await.unwrap().1, expected);
    }
    let status = json!({"type": "RECEIVER_STATUS", "requestId": 1,
                        "status": {"volume": {"level": 0.5, "muted": false}}});
    wire.send("receiver-0", RECEIVER, &status).await;
    let ping = wire.read().await.unwrap();
    assert_eq!(ping.1, HEARTBEAT);
    let pong = json!({"type": "PONG", "requestId": ping.2["requestId"]});
    wire.send("receiver-0", HEARTBEAT, &pong).await;
}

/// The heartbeat: ours goes with the device's when it sends one, by itself
/// when it doesn't, and a device that stops answering is dropped and
/// connected to again.
#[tokio::test(start_paused = true)]
async fn a_dead_connection_is_replaced() {
    let setup = setup();
    let (dial, connections) = dialler();
    let hub = hub(&setup, dial);
    hub.add(tv(), false, vec![service(1)]);
    let mut wire = dialled(&connections, 1).await;
    greet(&mut wire).await;
    let state = || states(&setup.hass)["media_player.tv"]["state"].clone();
    sleep(Duration::from_millis(1)).await;
    assert_eq!(state(), "off");

    // The device pings every 5 s: each is answered, and every second one
    // has ours with it.
    let mut ours = 0;
    for _ in 0..6 {
        sleep(Duration::from_secs(5)).await;
        wire.send("receiver-0", HEARTBEAT, &json!({"type": "PING"}))
            .await;
        let pong = wire.read().await.unwrap();
        assert_eq!(pong.2, json!({"type": "PONG"}));
        if let Ok(ping) = timeout(Duration::from_millis(1), wire.read()).await {
            let ping = ping.unwrap();
            assert_eq!(ping.2["type"], "PING");
            ours += 1;
            let pong = json!({"type": "PONG", "requestId": ping.2["requestId"]});
            wire.send("receiver-0", HEARTBEAT, &pong).await;
        }
    }
    assert_eq!(ours, 3);

    // Then it is silent: one more ping, and the end.
    let silent = Instant::now();
    assert_eq!(wire.read().await.unwrap().2["type"], "PING");
    assert_eq!(wire.read().await, None);
    assert!(silent.elapsed() <= Duration::from_secs(21));
    let mut wire = dialled(&connections, 1).await;
    greet(&mut wire).await;
    sleep(Duration::from_millis(1)).await;
    assert_eq!(state(), "off");

    // A message that is too long ends it too.
    wire.stream.write_all(&[0xff; 4]).await.unwrap();
    assert_eq!(wire.next().await, None);
    hub.stop();
}

/// A new id and a new device name reach the entity, whose services go with
/// it; a disabled one isn't connected to.
#[tokio::test(start_paused = true)]
async fn the_entity_follows_the_registry() {
    let setup = setup();
    let (dial, connections) = dialler();
    let hub = hub(&setup, dial);
    let follower = Follow(Arc::downgrade(&hub));
    let edited = || crate::components::Follower::registry_changed(&follower, &setup.components);
    hub.add(tv(), false, vec![service(1)]);
    let mut wire = dialled(&connections, 1).await;
    greet(&mut wire).await;
    sleep(Duration::from_millis(1)).await;

    setup
        .registry
        .rename_entity(
            "media_player.tv",
            "media_player.den",
            &Default::default(),
            &|_| true,
        )
        .unwrap();
    edited();
    let shown = states(&setup.hass);
    assert_eq!(shown.as_object().unwrap().len(), 1);
    assert_eq!(shown["media_player.den"]["state"], "off");
    let call = |id: &str| {
        let data = json!({"entity_id": id, "is_volume_muted": true});
        let data = data.as_object().unwrap().clone();
        let hass = setup.hass.clone();
        tokio::spawn(async move {
            hass.call_service("media_player", "volume_mute", data, None, false, None)
                .await
        })
    };
    let muted = call("media_player.den");
    let set = wire.next().await.unwrap();
    assert_eq!(set.2["volume"], json!({"muted": true}));
    let status = json!({"type": "RECEIVER_STATUS", "requestId": set.2["requestId"],
                        "status": {"volume": {"level": 0.5, "muted": true}}});
    wire.send("receiver-0", RECEIVER, &status).await;
    muted.await.unwrap().unwrap();
    call("media_player.tv").await.unwrap().unwrap();
    let more = timeout(Duration::from_secs(1), wire.next()).await;
    assert!(more.is_err(), "{more:?}");
    hub.stop();

    // Set up again with the entity disabled.
    let disabled = ha_registry::EntityPatch {
        disabled_by: Some(Some("user".into())),
        ..Default::default()
    };
    setup.registry.update_entity("media_player.den", disabled);
    let (dial, times) = counted(|| Err(std::io::ErrorKind::ConnectionRefused.into()));
    let hub = self::hub(&setup, dial);
    hub.add(tv(), false, vec![service(1)]);
    sleep(Duration::from_secs(60)).await;
    assert_eq!(times.lock().len(), 0);
    assert_eq!(states(&setup.hass), json!({}));
}

/// A player that keeps the collection locked, as a service that picks its
/// targets does, until it is told to go on.
struct Slow {
    id: ha_core::EntityId,
    reached: std::sync::mpsc::Sender<()>,
    go_on: Mutex<std::sync::mpsc::Receiver<()>>,
}

impl crate::media_player::MediaPlayer for Slow {
    fn entity_id(&self) -> &ha_core::EntityId {
        &self.id
    }
    fn available(&self) -> bool {
        self.reached.send(()).unwrap();
        self.go_on.lock().recv().unwrap();
        true
    }
    fn supported_features(&self) -> u32 {
        0
    }
}

/// A device comes, is renamed or goes while a service asks the players
/// whether they are available: neither waits for the other.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_service_and_a_change_of_players_dont_lock_each_other_out() {
    type Change = fn(&Arc<Hub>, &Setup);
    let changes: [Change; 3] = [
        |hub, _| {
            let uuid = uuid::Uuid::parse("11111111-2222-3333-4444-555555555509").unwrap();
            hub.add(Device { uuid, ..tv() }, false, vec![service(2)]);
        },
        |hub, setup| {
            let to = "media_player.den";
            let rename =
                setup
                    .registry
                    .rename_entity("media_player.tv", to, &Default::default(), &|_| true);
            rename.unwrap();
            let follower = Follow(Arc::downgrade(hub));
            crate::components::Follower::registry_changed(&follower, &setup.components);
        },
        |hub, _| hub.stop(),
    ];
    for change in changes {
        let setup = Arc::new(setup());
        let (dial, _) = counted(|| Err(std::io::ErrorKind::ConnectionRefused.into()));
        let hub = hub(&setup, dial);
        let (reached, at_slow) = std::sync::mpsc::channel();
        let (go, go_on) = std::sync::mpsc::channel();
        setup.components.media_players().add(Arc::new(Slow {
            id: ha_core::EntityId::parse("media_player.a_slow_one").unwrap(),
            reached,
            go_on: Mutex::new(go_on),
        }));
        hub.add(tv(), false, vec![service(1)]);
        let hass = setup.hass.clone();
        let call = tokio::spawn(async move {
            let data = json!({"entity_id": "all"}).as_object().unwrap().clone();
            hass.call_service("media_player", "media_pause", data, None, false, None)
                .await
        });
        let (changed, players) = (hub.clone(), setup.clone());
        let change = tokio::task::spawn_blocking(move || {
            at_slow.recv().unwrap();
            // Go on once the change below has met the lock.
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(100));
                go.send(()).unwrap();
            });
            change(&changed, &players);
        });
        let both = async { (call.await.unwrap(), change.await.unwrap()) };
        timeout(Duration::from_secs(10), both)
            .await
            .unwrap()
            .0
            .unwrap();
        hub.stop();
    }
}

/// A device that stops reading: only so many commands wait for it.
#[tokio::test(start_paused = true)]
async fn a_stalled_device_doesnt_pile_up_commands() {
    let setup = setup();
    let (dial, connections) = dialler();
    let hub = hub(&setup, dial);
    hub.add(tv(), false, vec![service(1)]);
    let mut wire = dialled(&connections, 1).await;
    greet(&mut wire).await;
    sleep(Duration::from_millis(1)).await;
    let play = |n: usize| {
        let hass = setup.hass.clone();
        // More than the connection's buffer takes.
        let url = format!("http://192.0.2.1/{n}{}.mp3", "a".repeat(100_000));
        let data = json!({"entity_id": "media_player.tv", "media_content_type": "music",
                          "media_content_id": url});
        let data = data.as_object().unwrap().clone();
        async move {
            let start = Instant::now();
            let call = hass.call_service("media_player", "play_media", data, None, false, None);
            assert!(call.await.is_err());
            start.elapsed()
        }
    };
    let calls: Vec<_> = (0..200).map(|n| tokio::spawn(play(n))).collect();
    let mut at_once = 0;
    for call in calls {
        at_once += usize::from(call.await.unwrap() < Duration::from_secs(1));
    }
    assert!(at_once >= 200 - 2 * 32, "{at_once}");
    hub.stop();
}

/// A device can't make `hars` keep an endless list of members.
#[test]
fn a_groups_members_are_bounded() {
    let mut session = session::Session::start(status::CastType::Group);
    for n in 0..1000 {
        let id = format!("11111111-2222-3333-4444-{n:012}");
        let added = json!({"type": "DEVICE_ADDED", "device": {"deviceId": id}});
        session.receive(&proto::Message {
            source: "receiver-0",
            namespace: session::NS_MULTIZONE,
            payload: &added.to_string(),
        });
    }
    assert_eq!(session.members().len(), 256);
}

fn hex(text: &Value) -> Vec<u8> {
    let text = text.as_str().unwrap();
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap())
        .collect()
}

/// The whole entry, against an mDNS responder on 127.0.0.1: it asks, a
/// device answers and is connected to where it said, and what the entry
/// made goes with it.
#[tokio::test]
async fn an_announced_device_is_connected_to() {
    let setup = setup();
    let vectors: Value = serde_json::from_str(include_str!("vectors/discovery.json")).unwrap();
    let responder = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let std::net::SocketAddr::V4(mdns) = responder.local_addr().unwrap() else {
        panic!();
    };
    let (dial, connections) = dialler();
    let at = Where {
        mdns,
        dial,
        ..Default::default()
    };
    let task = tokio::spawn(run(
        setup.components.clone(),
        entry(&json!({"known_hosts": [], "ignore_cec": [], "uuid": []})),
        at,
        setup.hass.setup_guard(),
        Status::none(),
    ));
    let whole = async {
        let mut packet = [0; 1500];
        let (n, from) = responder.recv_from(&mut packet).await.unwrap();
        assert_eq!(packet[..n], hex(&vectors["query"]));
        let announced = hex(&vectors["mdns"][0]["packet"]);
        responder.send_to(&announced, from).await.unwrap();
        let mut wire = dialled(&connections, 8009).await;
        greet(&mut wire).await;
        while states(&setup.hass).as_object().unwrap().is_empty()
            || !states(&setup.hass).to_string().contains("\"off\"")
        {
            sleep(Duration::from_millis(5)).await;
        }
        task.abort();
        let _ = task.await;
        assert_eq!(wire.next().await, None);
        assert_eq!(states(&setup.hass), json!({}));
    };
    timeout(Duration::from_secs(20), whole).await.unwrap();
}

/// A host the entry names, which mDNS doesn't announce: asked over HTTP
/// when it has no HTTPS, and connected to.
#[tokio::test]
async fn a_known_host_is_asked_and_connected_to() {
    let setup = setup();
    let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let http = server.local_addr().unwrap().port();
    let asked = Arc::new(Mutex::new(Vec::new()));
    let log = asked.clone();
    let server = tokio::spawn(async move {
        loop {
            let (mut stream, _) = server.accept().await.unwrap();
            let mut request = [0; 2048];
            let n = stream.read(&mut request).await.unwrap();
            let request = String::from_utf8_lossy(&request[..n]).into_owned();
            log.lock().push(request.lines().next().unwrap().to_owned());
            let body = json!({"name": "Den", "device_info": {
                "name": "Den", "model_name": "Some speaker", "manufacturer": "A maker",
                "ssdp_udn": "11111111-2222-3333-4444-555555555502",
                "capabilities": {"display_supported": false, "multizone_supported": false}}})
            .to_string();
            let answer = format!(
                "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(answer.as_bytes()).await.unwrap();
        }
    });
    let (dial, connections) = dialler();
    let at = Where {
        mdns: SocketAddrV4::new(std::net::Ipv4Addr::LOCALHOST, 9),
        ports: Ports { https: 9, http },
        dial,
        ..Default::default()
    };
    let task = tokio::spawn(run(
        setup.components.clone(),
        entry(&json!({"known_hosts": ["127.0.0.1"]})),
        at,
        setup.hass.setup_guard(),
        Status::none(),
    ));
    let whole = async {
        let mut wire = dialled(&connections, 8009).await;
        greet(&mut wire).await;
    };
    timeout(Duration::from_secs(20), whole).await.unwrap();
    assert_eq!(
        *asked.lock(),
        ["GET /setup/eureka_info?params=device_info,name HTTP/1.1"]
    );
    let device = setup.registry.snapshot().devices[0].clone();
    assert_eq!(device.manufacturer.as_deref(), Some("A maker"));
    assert_eq!(device.model.as_deref(), Some("Some speaker"));
    task.abort();
    server.abort();
}
