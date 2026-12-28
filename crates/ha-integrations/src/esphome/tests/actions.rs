//! A node's actions, its Home Assistant actions and events, and the states
//! it follows, against `vectors/actions.json`: the messages both ways are
//! the bytes of HA 2026.6.1's run.

use super::super::actions::EXECUTE_TIMEOUT;
use super::super::entity::MAX_UNANSWERED;
use super::super::frame::MAX_PAYLOAD;
use super::super::requests::{MAX_CALLS, MAX_STATES, MAX_WAITING, Requests};
use super::climate::{bytes, packets};
use super::*;
use ha_core::{
    EntityId, EventKind, Kind, Range, Schema, ServiceCall, ServiceError, SupportsResponse,
};
use tokio::sync::broadcast;

const VECTORS: &str = include_str!("../vectors/actions.json");

/// A running entry of one fake node.
pub(super) struct Rig {
    pub hass: Hass,
    pub registry: Arc<Registry>,
    pub node: FakeNode,
    pub task: tokio::task::JoinHandle<()>,
}

impl Rig {
    pub fn start(node: FakeNode, device_info: &Value, options: Option<Value>) -> Self {
        Self::start_as(node, device_info, options, false)
    }

    fn start_as(
        mut node: FakeNode,
        device_info: &Value,
        options: Option<Value>,
        shadow: bool,
    ) -> Self {
        let clock = SimulatedClock::new(jiff::Timestamp::UNIX_EPOCH);
        let hass = Hass::with_clock(clock.clock());
        if shadow {
            hass.set_shadow();
        }
        node.device_info_pb = bytes(device_info);
        let registry = Registry::in_memory(&hass, Registries::default());
        let components = Components::new(&hass, registry.clone(), Profiles::default());
        let mut entry = json!({
            "entry_id": "esp-actions",
            "domain": DOMAIN,
            "title": "Node",
            "version": 1,
            "minor_version": 1,
            "data": {"host": "127.0.0.1", "port": 6053},
        });
        if let Some(options) = options {
            entry["options"] = options;
        }
        let task = tokio::spawn(run(
            components,
            entry.as_object().unwrap().clone(),
            None,
            FakeNode::dialer(HashMap::from([(6053, node.clone())])),
            hass.setup_guard(),
            Status::none(),
        ));
        Self {
            hass,
            registry,
            node,
            task,
        }
    }

    /// Wait for the node to have been subscribed to `times` times.
    pub async fn subscribed(&self, times: usize) {
        let asked = || {
            let sent = self.node.sent.lock();
            let last = |(mid, _): &&Packet| *mid == msg::SUBSCRIBE_HOME_ASSISTANT_STATES_REQUEST;
            sent.iter().filter(last).count()
        };
        yield_until(|| asked() >= times).await;
        assert_eq!(asked(), times, "subscriptions");
        settle().await;
    }

    /// Drop the connection (after `DisconnectRequest`, if `expected`).
    pub async fn disconnect(&self, expected: bool) {
        self.node.reject.store(true, Ordering::Release);
        if expected {
            self.node.push(msg::DISCONNECT_REQUEST, Vec::new());
            settle().await;
        }
        self.node.drop_active();
        settle().await;
    }

    pub async fn reconnect(&self) {
        self.node.reject.store(false, Ordering::Release);
        tokio::time::advance(Duration::from_secs(61)).await;
        settle().await;
    }

    /// What the client has sent since the last look.
    pub fn take_sent(&self) -> Vec<Packet> {
        std::mem::take(&mut self.node.sent.lock())
    }

    async fn call(
        &self,
        service: &str,
        data: Value,
        respond: bool,
    ) -> Result<Option<ha_core::ServiceResponse>, ServiceError> {
        let data = data.as_object().unwrap().clone();
        self.hass
            .call_service(DOMAIN, service, data, None, respond, None)
            .await
    }
}

/// Let every task run until it waits, renders included.
pub(super) async fn settle() {
    for _ in 0..60 {
        tokio::task::yield_now().await;
    }
    while ha_core::template::run::in_flight() > 0 {
        tokio::task::spawn_blocking(|| std::thread::sleep(Duration::from_millis(2)))
            .await
            .unwrap();
    }
    for _ in 0..60 {
        tokio::task::yield_now().await;
    }
}

fn node_like(v: &Value, api_minor: u32) -> FakeNode {
    let mut node = minimal_node("node", "Node", "AA:BB:CC:DD:EE:FF", false, None, "");
    node.api_minor = api_minor;
    if let Some(services) = v.get("services") {
        node.entities = packets(services);
    }
    node
}

/// The descriptions of every `esphome` action, as `get_services` has them.
fn descriptions(hass: &Hass) -> Map<String, Value> {
    let all = hass.services().services();
    let ours = all.into_iter().find(|(domain, _)| domain == DOMAIN);
    let ours = ours.map(|(_, services)| services).unwrap_or_default();
    ours.into_iter()
        .map(|(name, supports)| {
            let mut d = hass.services().description(DOMAIN, &name).unwrap();
            if supports != SupportsResponse::None {
                d["response"] = json!({"optional": supports == SupportsResponse::Optional});
            }
            (name.to_string(), d)
        })
        .collect()
}

fn sent(expected: &Value) -> Vec<Vec<u8>> {
    expected.as_array().unwrap().iter().map(bytes).collect()
}

fn payloads(packets: Vec<Packet>, id: u32) -> Vec<Vec<u8>> {
    packets
        .into_iter()
        .map(|(mid, payload)| {
            assert_eq!(mid, id);
            payload
        })
        .collect()
}

fn assert_raised(err: &ServiceError, exp: &Value, label: &str) {
    let message = exp["message"].as_str().unwrap();
    match (err, exp["type"].as_str().unwrap()) {
        (ServiceError::Unknown(why), "ValueError") => assert_eq!(why, message, "{label}"),
        // The JSON parser's own words differ.
        (ServiceError::Translated(r), "HomeAssistantError")
            if message.contains("Invalid JSON response: unexpected") =>
        {
            let common = &message[..message.find("unexpected").unwrap()];
            assert!(r.message.starts_with(common), "{label}: {}", r.message);
        }
        (ServiceError::Translated(r), "HomeAssistantError") => {
            assert_eq!(r.message, message, "{label}");
            assert_eq!(r.domain, exp["translation_domain"].as_str().unwrap());
            assert_eq!(r.key, exp["translation_key"].as_str().unwrap());
            let p = r.placeholders.clone().map(Value::Object);
            assert_eq!(p.unwrap_or_default(), exp["translation_placeholders"]);
        }
        (
            ServiceError::Invalid(_)
            | ServiceError::NotFound { .. }
            | ServiceError::ResponseNotSupported
            | ServiceError::ResponseRequired,
            "MultipleInvalid" | "ServiceNotFound" | "ServiceValidationError",
        ) => assert_eq!(err.ha_str(), message, "{label}"),
        _ => panic!("{label}: {err:?}, HA raised {exp}"),
    }
}

async fn replay_calls(rig: &Rig, calls: &Value) {
    for c in calls.as_array().unwrap() {
        let service = c["service"].as_str().unwrap();
        let respond = c["return_response"].as_bool().unwrap();
        let label = format!("{service} {} {respond}", c["data"]);
        rig.take_sent();
        let result = rig.call(service, c["data"].clone(), respond).await;
        match (result, c.get("error")) {
            (Ok(response), None) => {
                let response = response.map_or(Value::Null, Value::Object);
                assert_eq!(response, c["response"], "{label}");
            }
            (Err(e), Some(exp)) => assert_raised(&e, exp, &label),
            (got, _) => panic!("{label}: got {got:?}, HA {c}"),
        }
        settle().await;
        let got = payloads(rig.take_sent(), msg::EXECUTE_SERVICE_REQUEST);
        assert_eq!(got, sent(&c["sent"]), "{label}: messages");
    }
}

#[tokio::test(start_paused = true)]
async fn user_defined_actions_match_ha_vectors() {
    let vectors: Value = serde_json::from_str(VECTORS).unwrap();
    let v = &vectors["actions"];
    let node = node_like(v, 14);
    for (key, reply) in v["replies"].as_object().unwrap() {
        let key = key.parse().unwrap();
        node.replies.lock().insert(key, bytes(reply));
    }
    let rig = Rig::start(node, &v["device_info"], None);
    rig.subscribed(1).await;
    let hass = &rig.hass;
    assert_eq!(Value::Object(descriptions(hass)), v["descriptions"]);
    let started = tokio::time::Instant::now();
    replay_calls(&rig, &v["calls"]).await;
    // Only the one the node never answers waits (its error is above).
    assert_eq!(started.elapsed().as_secs(), EXECUTE_TIMEOUT.as_secs());

    // Offline, they stay and say so.
    rig.disconnect(false).await;
    let names: Vec<String> = descriptions(hass)
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    assert_eq!(json!(names), v["registered_offline"]);
    replay_calls(&rig, &v["call_offline"]).await;

    // Back with another list: what is gone goes, what changed changes.
    *rig.node.relisted.lock() = Some((packets(&v["services_later"]), Vec::new()));
    rig.reconnect().await;
    assert_eq!(Value::Object(descriptions(hass)), v["descriptions_later"]);

    rig.task.abort();
    let _ = rig.task.await;
    assert!(descriptions(hass).is_empty(), "removed with the entry");
}

#[tokio::test(start_paused = true)]
async fn actions_of_an_old_node_use_its_integer_field() {
    let vectors: Value = serde_json::from_str(VECTORS).unwrap();
    let v = &vectors["actions"]["legacy"];
    let rig = Rig::start(node_like(v, 2), &v["device_info"], None);
    rig.subscribed(1).await;
    replay_calls(&rig, &v["calls"]).await;
}

/// An answer reaches the call it is for, whatever order they come in, and
/// one nobody waits for is ignored.
#[tokio::test(start_paused = true)]
async fn answers_go_to_their_own_calls() {
    let vectors: Value = serde_json::from_str(VECTORS).unwrap();
    let v = &vectors["actions"];
    let rig = Rig::start(node_like(v, 14), &v["device_info"], None);
    rig.subscribed(1).await;
    rig.take_sent();
    let call = || rig.call("garden_node_only", json!({}), true);
    let answer = |call_id, n: u32| {
        let reply = proto::ActionResponse {
            call_id,
            success: true,
            response_data: json!({ "n": n }).to_string().into_bytes(),
            ..Default::default()
        };
        rig.node.push(msg::EXECUTE_SERVICE_RESPONSE, reply.encode());
    };
    let replies = async {
        settle().await;
        assert_eq!(rig.take_sent().len(), 2);
        answer(9, 9);
        answer(2, 2);
        answer(1, 1);
        answer(1, 3);
    };
    let (a, b, ()) = tokio::join!(call(), call(), replies);
    assert_eq!(a.unwrap().unwrap()["n"], 1);
    assert_eq!(b.unwrap().unwrap()["n"], 2);
}

/// A connection lost while a call waits isn't noticed: the call ends when
/// its time is up, as HA's does.
#[tokio::test(start_paused = true)]
async fn a_call_whose_node_goes_away_times_out() {
    let vectors: Value = serde_json::from_str(VECTORS).unwrap();
    let v = &vectors["actions"];
    let rig = Rig::start(node_like(v, 14), &v["device_info"], None);
    rig.subscribed(1).await;
    let started = tokio::time::Instant::now();
    let gone = async {
        settle().await;
        rig.disconnect(false).await;
    };
    let (result, ()) = tokio::join!(rig.call("garden_node_status", json!({}), false), gone);
    let Err(ServiceError::Translated(raised)) = result else {
        panic!("{result:?}");
    };
    assert_eq!(raised.key, "action_call_timeout");
    assert_eq!(started.elapsed().as_secs(), EXECUTE_TIMEOUT.as_secs());
}

/// `demo_services` of the vector script.
fn demo_services(hass: &Hass) {
    let echo = |call: ServiceCall| async move {
        let got = json!({"got": *call.data});
        Ok(call
            .return_response
            .then(|| got.as_object().unwrap().clone()))
    };
    let level = Schema::new().required("level", Kind::Int(Range::ANY));
    let (optional, only) = (SupportsResponse::Optional, SupportsResponse::Only);
    let services = hass.services();
    services.register("demo", "echo", optional, echo);
    services.register("demo", "only", only, echo);
    services.register("demo", "quiet", SupportsResponse::None, |_| async {
        Ok(None)
    });
    services.register("demo", "fail", optional, |_| async {
        Err(ServiceError::Failed("It broke.".into()))
    });
    services.register("demo", "refuse", optional, |_| async {
        let why = "Not like that".to_owned();
        Err(ServiceError::validation("", "", None, why))
    });
    let h = hass.clone();
    services.register("demo", "nested", optional, move |_| {
        let h = h.clone();
        async move {
            h.call_service("demo", "gone", Map::new(), None, false, None)
                .await
        }
    });
    services.register_with_schema("demo", "strict", Some(level), optional, echo);
}

fn action_responses(sent: Vec<Vec<u8>>) -> Vec<(u32, bool, String, Value)> {
    sent.iter()
        .map(|payload| {
            let r = proto::ActionResponse::decode(payload).unwrap();
            // Key order isn't kept.
            let data = match r.response_data.as_slice() {
                [] => Value::Null,
                data => serde_json::from_slice(data).unwrap(),
            };
            (r.call_id, r.success, r.error_message, data)
        })
        .collect()
}

/// What a listener on the bus sees of a node's request.
fn seen(bus: &mut broadcast::Receiver<Arc<ha_core::Event>>, device: &str) -> Vec<Value> {
    let mut out = Vec::new();
    while let Ok(event) = bus.try_recv() {
        let (kind, data) = match &event.kind {
            EventKind::CallService { .. } | EventKind::Custom { .. } => {
                let e = json!(event);
                match &event.kind {
                    EventKind::Custom { name, data } => (name.to_string(), data.clone()),
                    _ => ("call_service".to_owned(), e["data"].clone()),
                }
            }
            _ => continue,
        };
        let text = data.to_string().replace(device, "<device>");
        out.push(json!([kind, serde_json::from_str::<Value>(&text).unwrap()]));
    }
    out
}

async fn replay_requests(v: &Value, scenario: &str, options: Option<Value>) {
    let rig = Rig::start(node_like(v, 14), &v["device_info"], options);
    rig.subscribed(1).await;
    let v = &v[scenario];
    assert_eq!(rig.take_sent(), packets(&v["subscribed"]));
    let hass = &rig.hass;
    demo_services(hass);
    hass.set_state(
        EntityId::parse("sensor.outside").unwrap(),
        "12.5",
        Default::default(),
    );
    let device = rig.registry.snapshot().devices[0].id.clone();
    let mut bus = hass.bus().subscribe();
    for step in v["requests"].as_array().unwrap() {
        let request = bytes(&step["request"]);
        let label = format!(
            "{scenario}: {:?}",
            proto::ActionRequest::decode(&request).unwrap()
        );
        rig.node.push(msg::HOMEASSISTANT_ACTION_REQUEST, request);
        settle().await;
        assert_eq!(
            Value::Array(seen(&mut bus, &device)),
            step["events"],
            "{label}: events"
        );
        assert_eq!(
            action_responses(payloads(
                rig.take_sent(),
                msg::HOMEASSISTANT_ACTION_RESPONSE
            )),
            action_responses(sent(&step["sent"])),
            "{label}: answers"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn calls_of_an_allowed_node_match_ha_vectors() {
    let vectors: Value = serde_json::from_str(VECTORS).unwrap();
    let allowed = json!({"allow_service_calls": true});
    replay_requests(&vectors["calls"], "allowed", Some(allowed)).await;
}

#[tokio::test(start_paused = true)]
async fn calls_of_a_refused_node_match_ha_vectors() {
    let vectors: Value = serde_json::from_str(VECTORS).unwrap();
    let refused = json!({"allow_service_calls": false});
    replay_requests(&vectors["calls"], "refused", Some(refused)).await;
}

/// `DEFAULT_ALLOW_SERVICE_CALLS`, for an entry without the option.
#[tokio::test(start_paused = true)]
async fn calls_without_the_option_match_ha_vectors() {
    let vectors: Value = serde_json::from_str(VECTORS).unwrap();
    replay_requests(&vectors["calls"], "default", Some(json!({}))).await;
}

/// Only `true` allows calls once the option is there.
#[test]
fn anything_but_true_refuses_calls() {
    let allowed = |options: Value| {
        let entry = json!({"data": {"host": "h"}, "options": options});
        let config = super::super::Config::of(entry.as_object().unwrap()).unwrap();
        config.allow_service_calls
    };
    assert!(allowed(json!({"allow_service_calls": true})));
    for value in [json!(false), Value::Null, json!("false"), json!(0)] {
        assert!(!allowed(json!({"allow_service_calls": value})));
    }
}

fn action(service: &str, call_id: u32) -> Vec<u8> {
    let mut buf = Vec::new();
    let mut e = Encoder::new(&mut buf);
    e.str_field(1, service);
    e.u32_field(6, call_id);
    buf
}

/// Calls start in the order the node made them, only so many run at once,
/// and they outlive the connection but not the entry.
#[tokio::test(start_paused = true)]
async fn calls_start_in_order_and_are_bounded() {
    let vectors: Value = serde_json::from_str(VECTORS).unwrap();
    let rig = Rig::start(
        node_like(&Value::Null, 14),
        &vectors["calls"]["device_info"],
        Some(json!({"allow_service_calls": true})),
    );
    rig.subscribed(1).await;
    rig.take_sent();
    let started: Arc<Mutex<Vec<String>>> = Arc::default();
    let finished = Arc::new(AtomicU32::new(0));
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    for i in 0..=MAX_CALLS {
        let (started, finished) = (started.clone(), finished.clone());
        let gate = gate.clone();
        rig.hass.services().register(
            "demo",
            format!("s{i}"),
            SupportsResponse::None,
            move |call: ServiceCall| {
                let (started, finished) = (started.clone(), finished.clone());
                let gate = gate.clone();
                async move {
                    started.lock().push(call.service.to_string());
                    gate.acquire().await.unwrap().forget();
                    finished.fetch_add(1, Ordering::AcqRel);
                    Ok(None)
                }
            },
        );
    }
    for i in 0..=MAX_CALLS {
        let request = action(&format!("demo.s{i}"), i as u32 + 1);
        rig.node.push(msg::HOMEASSISTANT_ACTION_REQUEST, request);
    }
    settle().await;
    let expected: Vec<String> = (0..MAX_CALLS).map(|i| format!("s{i}")).collect();
    assert_eq!(*started.lock(), expected, "in order, and not the last");

    // The node goes to sleep; what it asked for is still done.
    rig.disconnect(true).await;
    gate.add_permits(1);
    settle().await;
    assert_eq!(finished.load(Ordering::Acquire), 1);
    // Nobody to answer. A new connection takes new calls.
    rig.reconnect().await;
    rig.take_sent();
    let request = action(&format!("demo.s{MAX_CALLS}"), 99);
    rig.node.push(msg::HOMEASSISTANT_ACTION_REQUEST, request);
    settle().await;
    assert_eq!(started.lock().len(), MAX_CALLS + 1);

    rig.task.abort();
    let _ = rig.task.await;
    gate.add_permits(MAX_CALLS);
    settle().await;
    assert_eq!(finished.load(Ordering::Acquire), 1, "ended with the entry");
}

/// An answer that doesn't fit a message is a failure, not a lost node.
#[tokio::test(start_paused = true)]
async fn a_response_too_long_to_send_is_a_failure() {
    let vectors: Value = serde_json::from_str(VECTORS).unwrap();
    let rig = Rig::start(
        node_like(&Value::Null, 14),
        &vectors["calls"]["device_info"],
        Some(json!({"allow_service_calls": true})),
    );
    rig.subscribed(1).await;
    rig.take_sent();
    rig.hass
        .services()
        .register("demo", "big", SupportsResponse::Optional, |_| async {
            let big = json!({"x": "y".repeat(70_000)});
            Ok(big.as_object().cloned())
        });
    let mut request = action("demo.big", 5);
    Encoder::new(&mut request).bool_field(7, true);
    rig.node.push(msg::HOMEASSISTANT_ACTION_REQUEST, request);
    settle().await;
    let answers = payloads(rig.take_sent(), msg::HOMEASSISTANT_ACTION_RESPONSE);
    let why = "The response is too long".to_owned();
    assert_eq!(action_responses(answers), [(5, false, why, Value::Null)]);
    assert_eq!(rig.node.connects.load(Ordering::Acquire), 1);
}

#[tokio::test(start_paused = true)]
async fn followed_states_match_ha_vectors() {
    let vectors: Value = serde_json::from_str(VECTORS).unwrap();
    let v = &vectors["states"];
    // Not behind the option.
    let refused = json!({"allow_service_calls": false});
    let rig = Rig::start(node_like(v, 14), &v["device_info"], Some(refused));
    rig.subscribed(1).await;
    assert_eq!(rig.take_sent(), packets(&v["subscribed"]));
    let mut connected = true;
    for step in v["steps"].as_array().unwrap() {
        // The last two are after a disconnect, and after a reconnect.
        if step["set"][1] == "5" {
            rig.disconnect(false).await;
            connected = false;
        } else if !connected {
            rig.reconnect().await;
            rig.take_sent();
        }
        let id = |v: &Value| EntityId::parse(v[0].as_str().unwrap()).unwrap();
        if let Some(requests) = step.get("push") {
            for request in sent(requests) {
                rig.node
                    .push(msg::SUBSCRIBE_HOME_ASSISTANT_STATE_RESPONSE, request);
            }
        } else if let Some(set) = step.get("set") {
            let attributes = set[2].as_object().unwrap().clone();
            let state = set[1].as_str().unwrap();
            rig.hass.set_state(id(set), state, attributes);
        } else {
            assert!(rig.hass.remove_state(&id(&step["remove"])));
        }
        settle().await;
        let got = payloads(rig.take_sent(), msg::HOME_ASSISTANT_STATE_RESPONSE);
        assert_eq!(got, sent(&step["sent"]), "{step}");
    }
}

/// A node can't make hars follow states without end.
#[tokio::test(start_paused = true)]
async fn followed_states_are_bounded() {
    let vectors: Value = serde_json::from_str(VECTORS).unwrap();
    let v = &vectors["states"];
    let rig = Rig::start(node_like(v, 14), &v["device_info"], None);
    rig.subscribed(1).await;
    rig.take_sent();
    let id = EntityId::parse("sensor.a").unwrap();
    rig.hass.set_state(id.clone(), "1", Default::default());
    for _ in 0..MAX_STATES + 5 {
        let mut buf = Vec::new();
        Encoder::new(&mut buf).str_field(1, "sensor.a");
        rig.node
            .push(msg::SUBSCRIBE_HOME_ASSISTANT_STATE_RESPONSE, buf);
    }
    for _ in 0..20 {
        settle().await;
    }
    assert_eq!(rig.take_sent().len(), MAX_STATES);
}

/// Nor can one that doesn't read them make hars keep every change.
#[tokio::test(start_paused = true)]
async fn a_node_too_far_behind_is_disconnected() {
    let vectors: Value = serde_json::from_str(VECTORS).unwrap();
    let v = &vectors["states"];
    let rig = Rig::start(node_like(v, 14), &v["device_info"], None);
    rig.subscribed(1).await;
    let id = EntityId::parse("sensor.a").unwrap();
    rig.hass.set_state(id.clone(), "0", Default::default());
    let mut buf = Vec::new();
    Encoder::new(&mut buf).str_field(1, "sensor.a");
    rig.node
        .push(msg::SUBSCRIBE_HOME_ASSISTANT_STATE_RESPONSE, buf);
    settle().await;
    rig.take_sent();
    // The session doesn't run in between.
    let change = |n: usize| {
        for i in 1..=n {
            rig.hass
                .set_state(id.clone(), i.to_string(), Default::default());
        }
    };
    change(MAX_WAITING);
    for _ in 0..100 {
        settle().await;
    }
    assert_eq!(rig.take_sent().len(), MAX_WAITING);
    change(MAX_WAITING + 1);
    // It connects again.
    rig.subscribed(1).await;
    let sent = rig.take_sent();
    let state = |(mid, _): &Packet| *mid == msg::HOME_ASSISTANT_STATE_RESPONSE;
    assert!(!sent.iter().any(state));
}

/// A node allowed to call actions, and an action of Home Assistant that
/// ends when the semaphore says so.
async fn slow_rig() -> (Rig, Arc<tokio::sync::Semaphore>) {
    let vectors: Value = serde_json::from_str(VECTORS).unwrap();
    let rig = Rig::start(
        node_like(&Value::Null, 14),
        &vectors["calls"]["device_info"],
        Some(json!({"allow_service_calls": true})),
    );
    rig.subscribed(1).await;
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let wait = gate.clone();
    rig.hass
        .services()
        .register("demo", "slow", SupportsResponse::None, move |_| {
            let gate = wait.clone();
            async move {
                gate.acquire().await.unwrap().forget();
                Ok(None)
            }
        });
    rig.take_sent();
    (rig, gate)
}

/// A node that restarted uses its call ids again: it doesn't get the answer
/// to a call from before.
#[tokio::test(start_paused = true)]
async fn an_answer_stays_on_the_connection_of_its_call() {
    let (rig, gate) = slow_rig().await;
    let answers = || payloads(rig.take_sent(), msg::HOMEASSISTANT_ACTION_RESPONSE).len();
    let ask = || {
        rig.node
            .push(msg::HOMEASSISTANT_ACTION_REQUEST, action("demo.slow", 1));
    };
    ask();
    settle().await;
    rig.disconnect(false).await;
    rig.reconnect().await;
    rig.subscribed(1).await;
    rig.take_sent();
    gate.add_permits(1);
    settle().await;
    assert_eq!(gate.available_permits(), 0, "the call ended");
    assert_eq!(answers(), 0);
    ask();
    gate.add_permits(1);
    settle().await;
    assert_eq!(answers(), 1);
}

/// In shadow mode a node gets no answers and no states: it would act on
/// them.
#[tokio::test(start_paused = true)]
async fn shadow_mode_does_not_ask_what_a_node_wants() {
    let vectors: Value = serde_json::from_str(VECTORS).unwrap();
    let node = node_like(&Value::Null, 14);
    let info = &vectors["calls"]["device_info"];
    let allowed = Some(json!({"allow_service_calls": true}));
    let subscribed = node.subscribed.clone();
    let subscribed = subscribed.notified();
    let rig = Rig::start_as(node, info, allowed, true);
    subscribed.await;
    settle().await;
    assert_eq!(rig.take_sent(), []);
    // Nor does it answer one that asks all the same.
    let id = EntityId::parse("sensor.a").unwrap();
    rig.hass.set_state(id, "1", Default::default());
    let mut bus = rig.hass.bus().subscribe();
    let mut follow = Vec::new();
    Encoder::new(&mut follow).str_field(1, "sensor.a");
    let mut event = action("esphome.pressed", 0);
    Encoder::new(&mut event).bool_field(5, true);
    for (mid, request) in [
        (
            msg::HOMEASSISTANT_ACTION_REQUEST,
            action("light.turn_on", 1),
        ),
        (msg::HOMEASSISTANT_ACTION_REQUEST, event),
        (msg::SUBSCRIBE_HOME_ASSISTANT_STATE_RESPONSE, follow),
    ] {
        rig.node.push(mid, request);
    }
    settle().await;
    assert_eq!(rig.take_sent(), []);
    assert_eq!(seen(&mut bus, "-"), Vec::<Value>::new());
}

/// A tag's name is that of its entity.
#[tokio::test(start_paused = true)]
async fn a_scanned_tag_has_its_name() {
    let vectors: Value = serde_json::from_str(VECTORS).unwrap();
    let info = &vectors["calls"]["device_info"];
    let rig = Rig::start(node_like(&Value::Null, 14), info, None);
    rig.subscribed(1).await;
    let patch = ha_registry::EntityPatch {
        original_name: Some(Some("Tag 74".into())),
        ..Default::default()
    };
    rig.registry
        .get_or_create_entity("tag", "tag", "74", None, patch);
    let mut bus = rig.hass.bus().subscribe();
    for (tag, name) in [("74", json!("Tag 74")), ("75", Value::Null)] {
        let mut request = Vec::new();
        let mut e = Encoder::new(&mut request);
        e.str_field(1, "esphome.tag_scanned");
        let mut pair = Vec::new();
        let mut p = Encoder::new(&mut pair);
        p.str_field(1, "tag_id");
        p.str_field(2, tag);
        push_submsg(&mut request, 2, &pair);
        Encoder::new(&mut request).bool_field(5, true);
        rig.node.push(msg::HOMEASSISTANT_ACTION_REQUEST, request);
        settle().await;
        let seen = seen(&mut bus, "-");
        assert_eq!(seen.len(), 1, "{seen:?}");
        assert_eq!(seen[0][0], "tag_scanned");
        assert_eq!(seen[0][1]["name"], name);
    }
}

/// An open frontend hears of actions that come and go.
#[tokio::test(start_paused = true)]
async fn actions_are_announced() {
    let vectors: Value = serde_json::from_str(VECTORS).unwrap();
    let v = &vectors["actions"];
    let node = node_like(v, 14);
    let rig = Rig::start(node, &v["device_info"], None);
    let mut bus = rig.hass.bus().subscribe();
    rig.subscribed(1).await;
    let names = descriptions(&rig.hass);
    let events = |bus: &mut _, what: &str| {
        let mut of: Vec<String> = seen(bus, "-")
            .into_iter()
            .filter(|e| e[0] == what && e[1]["domain"] == DOMAIN)
            .map(|e| e[1]["service"].as_str().unwrap().to_owned())
            .collect();
        of.sort();
        of
    };
    let expected: Vec<String> = names.keys().map(|n| n.to_lowercase()).collect();
    assert!(!expected.is_empty());
    assert_eq!(events(&mut bus, "service_registered"), expected);
    // Its next firmware has none.
    *rig.node.relisted.lock() = Some(Default::default());
    rig.disconnect(false).await;
    rig.reconnect().await;
    rig.subscribed(2).await;
    assert_eq!(events(&mut bus, "service_removed"), expected);
}

/// A state the node just got isn't followed by an older one that waited.
#[tokio::test(start_paused = true)]
async fn a_followed_state_never_goes_back() {
    let (hass, link) = (
        Hass::with_clock(SimulatedClock::new(jiff::Timestamp::UNIX_EPOCH).clock()),
        Default::default(),
    );
    let mut requests = Requests::new(hass.clone(), link, None, false);
    let id = EntityId::parse("sensor.a").unwrap();
    let set = |state: &str, level: u32| {
        let attributes = json!({ "level": level });
        hass.set_state(id.clone(), state, attributes.as_object().unwrap().clone());
    };
    let follow = |attribute: &str| proto::StateRequest {
        entity_id: "sensor.a".into(),
        attribute: attribute.into(),
        once: false,
    };
    let message = |state: &str, attribute: &str| {
        proto::encode_home_assistant_state("sensor.a", state, attribute)
    };
    set("a", 1);
    assert_eq!(
        requests.on_state_request(&follow("")),
        Some(message("a", ""))
    );
    set("b", 2);
    set("b", 3);
    assert_eq!(
        requests.on_state_request(&follow("level")),
        Some(message("3", "level"))
    );
    set("c", 4);
    assert_eq!(requests.next_states().await.unwrap(), [message("b", "")]);
    assert_eq!(
        requests.next_states().await.unwrap(),
        [message("c", ""), message("4", "level")]
    );
    // Nor does asking again, or once, bring back an older one.
    for once in [false, true] {
        set("d", 4);
        set("e", 4);
        let again = proto::StateRequest { once, ..follow("") };
        assert_eq!(requests.on_state_request(&again), Some(message("e", "")));
        set("f", 4);
        for _ in 0..2 {
            assert_eq!(requests.next_states().await.unwrap(), Vec::<Vec<u8>>::new());
        }
        assert_eq!(
            requests.next_states().await.unwrap(),
            vec![message("f", ""); 2]
        );
    }
    // One that gets no answer, for want of the attribute or as it is too
    // long, takes nothing back.
    let long = json!({ "level": "x".repeat(MAX_PAYLOAD) });
    for (level, unanswered) in [(6, json!({})), (7, long)] {
        set("f", level);
        hass.set_state(id.clone(), "f", unanswered.as_object().unwrap().clone());
        let once = proto::StateRequest {
            once: true,
            ..follow("level")
        };
        assert_eq!(requests.on_state_request(&once), None);
        assert_eq!(
            requests.next_states().await.unwrap(),
            [message(&level.to_string(), "level")]
        );
        // The unanswered change itself, which is no message.
        assert_eq!(requests.next_states().await.unwrap(), Vec::<Vec<u8>>::new());
    }
}

/// While other threads change the state it asks for, a node never hears of
/// an older value after a newer one, and ends with the last.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_followed_state_is_in_order_under_concurrent_changes() {
    const LAST: u32 = 3000;
    let hass = Hass::new();
    let mut requests = Requests::new(hass.clone(), Default::default(), None, false);
    let id = EntityId::parse("sensor.a").unwrap();
    hass.set_state(id.clone(), "0", Default::default());
    let writer = std::thread::spawn({
        let hass = hass.clone();
        move || {
            for i in 1..=LAST {
                hass.set_state(id.clone(), i.to_string(), Default::default());
            }
        }
    });
    let number = |message: &[u8]| {
        let mut d = proto::Decoder::new(message);
        loop {
            match d.next_tag().unwrap().unwrap() {
                (2, 2) => return d.read_string().unwrap().parse::<u32>().unwrap(),
                (_, wire) => d.skip(wire).unwrap(),
            }
        }
    };
    let mut newest = 0;
    let mut ask = true;
    while newest < LAST {
        let got = if ask {
            let request = proto::StateRequest {
                entity_id: "sensor.a".into(),
                attribute: String::new(),
                once: requests.follows() >= 8,
            };
            requests.on_state_request(&request).into_iter().collect()
        } else {
            requests.next_states().await.unwrap()
        };
        for n in got.iter().map(|m| number(m)) {
            assert!(n >= newest, "{n} after {newest}");
            newest = n;
        }
        ask = !ask;
    }
    writer.join().unwrap();
}

/// Calls a node never answers don't pile up.
#[tokio::test(start_paused = true)]
async fn unanswered_calls_are_bounded() {
    let vectors: Value = serde_json::from_str(VECTORS).unwrap();
    let v = &vectors["actions"];
    let rig = Rig::start(node_like(v, 14), &v["device_info"], None);
    rig.subscribed(1).await;
    rig.take_sent();
    let calls: Vec<_> = (0..MAX_UNANSWERED)
        .map(|_| {
            let hass = rig.hass.clone();
            tokio::spawn(async move {
                hass.call_service(DOMAIN, "garden_node_status", Map::new(), None, false, None)
                    .await
            })
        })
        .collect();
    settle().await;
    assert_eq!(rig.take_sent().len(), MAX_UNANSWERED);
    let key = |result| match result {
        Err(ServiceError::Translated(raised)) => raised.key.to_string(),
        other => panic!("{other:?}"),
    };
    let one_more = rig.call("garden_node_status", json!({}), false).await;
    assert_eq!(key(one_more), "action_call_failed");
    assert_eq!(rig.take_sent(), []);
    for call in calls {
        assert_eq!(key(call.await.unwrap()), "action_call_timeout");
    }
    // They made room.
    let again = rig.call("garden_node_status", json!({}), false).await;
    assert_eq!(key(again), "action_call_timeout");
}

/// An entry from before HA kept MAC addresses takes that of the node it
/// finds, and then no other: the next one at the address may not call
/// actions in its name.
#[tokio::test(start_paused = true)]
async fn an_entry_without_a_mac_address_takes_the_first() {
    for old_id in [json!("garden"), Value::Null] {
        let hass = Hass::with_clock(SimulatedClock::new(jiff::Timestamp::UNIX_EPOCH).clock());
        let entry = json!({
            "entry_id": "esp",
            "domain": DOMAIN,
            "title": "Node",
            "unique_id": old_id,
            "data": {"host": "127.0.0.1", "port": 6053, "device_name": "garden"},
            "options": {"allow_service_calls": true},
        });
        let entry = entry.as_object().unwrap().clone();
        let entries = ConfigEntries::in_memory(&hass, vec![entry.clone()]);
        let node = |mac| minimal_node("garden", "Garden", mac, false, None, "");
        let (first, other) = (node("AA:BB:CC:DD:EE:01"), node("AA:BB:CC:DD:EE:02"));
        let at: Arc<Mutex<Dial>> = Arc::new(Mutex::new(FakeNode::dialer(HashMap::from([(
            6053,
            first.clone(),
        )]))));
        let now = at.clone();
        let dial: Dial = Arc::new(move |host, port| (now.lock().clone())(host, port));
        let task = tokio::spawn(run(
            Components::new(
                &hass,
                Registry::in_memory(&hass, Registries::default()),
                Profiles::default(),
            ),
            entry,
            Some(entries.clone()),
            dial,
            hass.setup_guard(),
            Status::none(),
        ));
        yield_until(|| first.sent.lock().len() == 2).await;
        let id = || entries.get("esp").unwrap()["unique_id"].clone();
        assert_eq!(id(), "aa:bb:cc:dd:ee:01", "{old_id}");
        *at.lock() = FakeNode::dialer(HashMap::from([(6053, other.clone())]));
        first.drop_active();
        settle().await;
        tokio::time::advance(Duration::from_secs(61)).await;
        settle().await;
        assert_eq!(other.connects.load(Ordering::Acquire), 1);
        assert_eq!(*other.sent.lock(), [], "not subscribed to");
        assert_eq!(id(), "aa:bb:cc:dd:ee:01");
        task.abort();
    }
}
