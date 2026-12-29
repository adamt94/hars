//! Finding accessories and pairing with them, against stand-ins for the
//! mDNS group and an accessory on 127.0.0.1. `vectors/flow.json` is what
//! Home Assistant 2026.6.1's flow made of the same announcements, answers
//! and inputs (`scripts/vectors/homekit.py`).

use super::finder::{Description, Shared, change};
use super::*;
use crate::config_entries::{Change, ConfigEntries, EntryState};
use crate::flow::{Error, FlowResult, Manager, SOURCE_USER, schema_json};
use crate::hap::accessory::Accessory;
use crate::mdns::{Browser, Event};
use futures_util::StreamExt;
use ha_core::{EntityId, Hass};
use ha_registry::{EntityPatch, Registry};
use parking_lot::Mutex;
use serde_json::json;
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;
use tokio::net::UdpSocket;
use tokio::time::Instant;

const KIND: &str = "_hap._tcp.local.";
const ID: &str = "02:00:5E:10:00:01";
const CODE: &str = "031-45-154";

fn vectors() -> Value {
    serde_json::from_str(include_str!("vectors/flow.json")).unwrap()
}

/// The announcement of a service: name, `TXT` record, addresses, port.
fn announce(service: &Value, ttl: u32) -> Vec<u8> {
    fn name(labels: &[&str]) -> Vec<u8> {
        let label = |l: &&str| [&[l.len() as u8], l.as_bytes()].concat();
        let mut out: Vec<u8> = labels.iter().flat_map(label).collect();
        out.push(0);
        out
    }
    let instance = service[0].as_str().unwrap();
    let kind = ["_hap", "_tcp", "local"];
    let whole = name(&[instance, "_hap", "_tcp", "local"]);
    let host = name(&[&format!("host-{}", service[3]), "local"]);
    let port = service[3].as_u64().unwrap() as u16;
    let text = service[1]
        .as_object()
        .into_iter()
        .flatten()
        .flat_map(|(k, v)| {
            let entry = format!("{k}={}", v.as_str().unwrap());
            [&[entry.len() as u8], entry.as_bytes()].concat()
        });
    let mut records = vec![
        (name(&kind), 12, whole.clone()),
        (
            whole.clone(),
            33,
            [&[0; 4], &port.to_be_bytes()[..], &host].concat(),
        ),
        (whole, 16, text.collect()),
    ];
    for address in service[2].as_array().unwrap() {
        // Its addresses can come on their own.
        if service[1].is_null() {
            records.clear();
        }
        records.push(match address.as_str().unwrap().parse().unwrap() {
            IpAddr::V4(a) => (host.clone(), 1, a.octets().to_vec()),
            IpAddr::V6(a) => (host.clone(), 28, a.octets().to_vec()),
        });
    }
    let mut packet = vec![0, 0, 0x84, 0, 0, 0, 0, records.len() as u8, 0, 0, 0, 0];
    for (name, kind, data) in records {
        packet.extend(name);
        packet.extend([0, kind, 0, 1]);
        packet.extend(ttl.to_be_bytes());
        packet.extend((data.len() as u16).to_be_bytes());
        packet.extend(data);
    }
    packet
}

/// Tells whoever asks of these services.
struct Network {
    at: SocketAddr,
    socket: Arc<UdpSocket>,
    services: Arc<Mutex<Vec<Value>>>,
    /// Who asked last.
    asker: Arc<Mutex<Option<SocketAddr>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Network {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Network {
    async fn new(services: Vec<Value>) -> Self {
        let socket = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let services = Arc::new(Mutex::new(services));
        let asker = Arc::<Mutex<Option<SocketAddr>>>::default();
        let (heard, all, last) = (socket.clone(), services.clone(), asker.clone());
        let task = tokio::spawn(async move {
            let mut packet = [0; 1500];
            loop {
                let (_, from) = heard.recv_from(&mut packet).await.unwrap();
                *last.lock() = Some(from);
                let all = all.lock().clone();
                for service in all {
                    heard
                        .send_to(&announce(&service, 4500), from)
                        .await
                        .unwrap();
                }
            }
        });
        Self {
            at: socket.local_addr().unwrap(),
            socket,
            services,
            asker,
            task,
        }
    }

    fn shared(&self) -> Arc<Shared> {
        let SocketAddr::V4(at) = self.at else {
            unreachable!()
        };
        Arc::new(Shared::at(at, Duration::from_millis(150)))
    }

    /// Says it to whoever has asked, without being asked again.
    async fn say(&self, service: &Value) {
        *self.services.lock() = vec![service.clone()];
        let asker = self.asker.lock().unwrap();
        let packet = announce(service, 4500);
        self.socket.send_to(&packet, asker).await.unwrap();
    }
}

/// How an accessory says where it is.
fn lamp(accessory: &Accessory) -> Value {
    let paired = if accessory.paired() { "0" } else { "1" };
    let text = json!({"id": ID, "c#": "3", "sf": paired, "ci": "5", "ff": "0"});
    json!(["Lamp", text, ["127.0.0.1"], accessory.port()])
}

fn database() -> Value {
    let c = |iid: u64, kind: &str, format: &str, perms: &[&str], value: Value| json!({"iid": iid, "type": kind, "format": format, "perms": perms, "value": value});
    json!([{"aid": 1, "services": [
        {"iid": 1, "type": "3E", "characteristics": [
            c(3, "23", "string", &["pr"], json!("The Lamp")),
        ]},
        {"iid": 10, "type": "47", "characteristics": [
            c(11, "25", "bool", &["pr", "pw", "ev"], json!(false)),
        ]},
    ]}])
}

struct Home {
    hass: Hass,
    registry: Arc<Registry>,
    entries: Arc<ConfigEntries>,
    components: Arc<Components>,
    shared: Arc<Shared>,
    flows: Arc<Manager>,
}

impl Home {
    fn new(network: &Network, entries: Vec<Map<String, Value>>) -> Self {
        let hass = Hass::new();
        let registry = Registry::in_memory(&hass, Default::default());
        let entries = ConfigEntries::in_memory(&hass, entries);
        let profiles = crate::light::Profiles::default();
        let components = Components::new(&hass, registry.clone(), profiles);
        let shared = network.shared();
        let endpoints = crate::Endpoints {
            homekit: shared.clone(),
            ..Default::default()
        };
        let flows = Manager::new(
            &hass,
            entries.clone(),
            components.clone(),
            endpoints,
            Vec::new(),
            None,
        );
        Self {
            hass,
            registry,
            entries,
            components,
            shared,
            flows: flows.unwrap(),
        }
    }

    async fn start(&self) -> FlowResult {
        self.flows.init(DOMAIN, SOURCE_USER).await.unwrap()
    }

    async fn answer(&self, flow: &FlowResult, input: Value) -> Result<FlowResult, Error> {
        let FlowResult::Form { flow_id, .. } = flow else {
            panic!("no form: {flow:?}");
        };
        let input = input.as_object().unwrap().clone().into_iter().collect();
        self.flows.configure(flow_id, Some(input)).await
    }

    /// The flow, started again until it's as it should: on a busy machine an
    /// accessory can take longer to be heard than it has.
    async fn start_until(&self, right: impl Fn(&FlowResult) -> bool) -> FlowResult {
        let mut result = self.start().await;
        for _ in 0..50 {
            if right(&result) {
                break;
            }
            result = self.start().await;
        }
        result
    }

    /// Up to the form that lists the accessory.
    async fn offers(&self) -> FlowResult {
        let form = |r: &FlowResult| matches!(r, FlowResult::Form { .. });
        self.start_until(form).await
    }

    /// Up to the form that asks for the code.
    async fn half(&self) -> FlowResult {
        let choice = self.offers().await;
        let asks = self.answer(&choice, json!({"device": "Lamp"})).await;
        asks.unwrap()
    }

    fn shown(&self, id: &str) -> String {
        let state = self.hass.states().get(&EntityId::parse(id).unwrap());
        state.map_or("none".into(), |s| s.state.to_string())
    }

    fn data(&self) -> Value {
        self.entries.list().unwrap()[0]["data"].clone()
    }
}

/// A result as the generator writes Home Assistant's.
fn told(result: &FlowResult) -> Value {
    match result {
        FlowResult::Form {
            step_id,
            schema,
            errors,
            description_placeholders,
            ..
        } => {
            let errors = errors.as_ref().map(|all| {
                let all = all.iter().map(|(k, v)| (k.to_string(), json!(v)));
                all.collect::<Map<_, _>>()
            });
            json!({
                "type": "form", "step_id": step_id, "errors": errors,
                "description_placeholders": description_placeholders,
                "data_schema": schema_json(schema.as_deref()),
            })
        }
        FlowResult::Abort {
            reason,
            description_placeholders,
            ..
        } => json!({
            "type": "abort", "reason": reason,
            "description_placeholders": description_placeholders,
        }),
        FlowResult::CreateEntry { title, entry, .. } => {
            let mut data = entry["data"].clone();
            for made_up in ["iOSPairingId", "iOSDeviceLTSK", "iOSDeviceLTPK"] {
                data[made_up] = json!(data[made_up].as_str().unwrap().len());
            }
            json!({
                "type": "create_entry", "title": title, "data": data,
                "description_placeholders": null, "unique_id": entry["unique_id"],
            })
        }
        other => panic!("{other:?}"),
    }
}

async fn until(what: &str, done: impl Fn() -> bool) {
    for _ in 0..2000 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("not in time: {what}");
}

#[tokio::test]
async fn announcements_say_what_they_do_to_aiohomekit() {
    let v = vectors();
    let services = v["services"].as_array().unwrap();
    for (service, expected) in services.iter().zip(v["parsed"].as_array().unwrap()) {
        let mut browser = Browser::new(KIND, &["id", "c#", "sf", "ff", "ci"], true);
        let events = browser.receive(&announce(service, 4500), Instant::now());
        let found = events.iter().find_map(|e| match e {
            Event::Found(service) => Some(Description::new(service)),
            Event::Lost(_) => None,
        });
        let found = found.flatten();
        let Some(found) = found else {
            assert_eq!(*expected, Value::Null, "{service}");
            continue;
        };
        let status = expected["status"].as_u64().unwrap();
        assert_eq!(json!(found.name), expected["name"]);
        assert_eq!(json!(found.id), expected["id"]);
        assert_eq!(json!(found.addresses), expected["addresses"]);
        assert_eq!(json!(found.port), expected["port"]);
        assert_eq!(json!(found.config), expected["config_num"]);
        assert_eq!(json!(found.category), expected["category"]);
        assert_eq!(found.paired(), status & 1 == 0, "{service}");
        let features = expected["features"].as_u64().unwrap();
        assert_eq!(found.with_auth(), features & 1 == 1, "{service}");
    }
}

async fn replay(case: Value) -> Vec<String> {
    let accessory = Accessory::start(ID, &database()).await;
    accessory.reset();
    let network = Network::new(vec![lamp(&accessory)]).await;
    let home = Home::new(&network, Vec::new());
    let replies = case["replies"].as_array().unwrap().iter();
    let replies = replies.map(|r| r.as_str().map(str::to_owned)).collect();
    accessory.behave(|b| b.setup = replies);
    let mut result = home.offers().await;
    let mut results = vec![told(&result)];
    for input in case["inputs"].as_array().unwrap() {
        if !matches!(result, FlowResult::Form { .. }) {
            break;
        }
        result = home.answer(&result, input.clone()).await.unwrap();
        results.push(told(&result));
    }
    let mut bad = Vec::new();
    let expected = case["results"].as_array().unwrap();
    for (ours, theirs) in results.iter_mut().zip(expected) {
        if theirs["type"] == "create_entry" {
            assert_eq!(ours["data"]["AccessoryIP"], "127.0.0.1");
            assert_eq!(ours["data"]["AccessoryIPs"], json!(["127.0.0.1"]));
            assert_eq!(ours["data"]["AccessoryPort"], accessory.port());
            for key in ["AccessoryIP", "AccessoryIPs", "AccessoryPort"] {
                ours["data"][key] = theirs["data"][key].clone();
            }
        }
        if ours != theirs {
            bad.push(format!("{}\n  is {ours}\n  not {theirs}", case["replies"]));
        }
    }
    if results.len() != expected.len() || json!(accessory.states()) != case["asked"] {
        let asked = accessory.states();
        bad.push(format!("{}: asked {asked:?}", case["replies"]));
    }
    bad
}

#[tokio::test(flavor = "multi_thread")]
async fn flows_go_as_home_assistant_s_do() {
    let v = vectors();
    let services = v["services"].as_array().unwrap().clone();
    let ours = services.iter().filter(|s| s[0] == "Ours").cloned();
    for (services, expected) in [(ours.collect(), &v["nothing"]), (services, &v["choice"])] {
        let network = Network::new(services).await;
        let home = Home::new(&network, Vec::new());
        // Until all are heard, then it has to be right.
        let n = |v: &Value| {
            let options = v.pointer("/data_schema/0/options");
            options.and_then(Value::as_array).map_or(0, Vec::len)
        };
        let all = |r: &FlowResult| n(&told(r)) >= n(expected);
        let result = home.start_until(all).await;
        assert_eq!(told(&result), *expected);
    }
    let cases = v["cases"].as_array().unwrap().iter();
    // All at once they'd run into the client's timeouts on a busy machine.
    let cases = cases.map(|case| async { tokio::spawn(replay(case.clone())).await });
    let mut cases = futures_util::stream::iter(cases).buffer_unordered(16);
    let mut bad = Vec::new();
    while let Some(case) = cases.next().await {
        bad.extend(case.unwrap());
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// The user looks for the code while the accessory hangs up.
#[tokio::test]
async fn a_connection_lost_while_the_code_is_typed_is_made_again() {
    let accessory = Accessory::start(ID, &database()).await;
    accessory.reset();
    let network = Network::new(vec![lamp(&accessory)]).await;
    let home = Home::new(&network, Vec::new());
    let asks = home.half().await;
    // Nobody looks for accessories while a form waits.
    assert!(!home.shared.looks());
    assert!(accessory.busy());
    accessory.turn(false);
    until("the end of the connection", || !accessory.busy()).await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    accessory.turn(true);
    let done = home.answer(&asks, json!({"pairing_code": CODE})).await;
    assert!(
        matches!(done, Ok(FlowResult::CreateEntry { .. })),
        "{done:?}"
    );
    assert_eq!(home.shown("switch.the_lamp"), "off");
}

/// Whoever closes the dialog, or goes away, while the accessory pairs
/// leaves it as it was.
#[tokio::test]
async fn a_pairing_nobody_gets_to_use_ends() {
    for closes in [true, false] {
        let accessory = Accessory::start(ID, &database()).await;
        accessory.reset();
        let network = Network::new(vec![lamp(&accessory)]).await;
        let home = Home::new(&network, Vec::new());
        let asks = home.half().await;
        let FlowResult::Form { flow_id, .. } = &asks else {
            unreachable!()
        };
        accessory.behave(|b| b.keep = Some(5));
        let answer = home.answer(&asks, json!({"pairing_code": CODE}));
        let leave = async {
            // It has paired, and its answer is on the way.
            until("the keys", || accessory.states().contains(&5)).await;
            if closes {
                home.flows.abort(flow_id).unwrap();
                std::future::pending::<()>().await;
            }
        };
        tokio::select! {
            done = answer => assert_eq!(done, Err(Error::UnknownFlow)),
            () = leave => {}
        }
        assert!(accessory.paired());
        accessory.behave(|b| b.keep = None);
        until("the end of the pairing", || !accessory.paired()).await;
        assert_eq!(home.entries.list().unwrap().len(), 0);
        assert!(accessory.take().iter().any(|(r, _)| r == "POST /pairings"));
    }
}

/// One that announces another's id isn't taken for it.
#[tokio::test]
async fn an_accessory_that_signs_with_another_id_is_refused() {
    let accessory = Accessory::start("02:00:5E:10:00:02", &database()).await;
    accessory.reset();
    let network = Network::new(vec![lamp(&accessory)]).await;
    let home = Home::new(&network, Vec::new());
    let asks = home.half().await;
    let done = home.answer(&asks, json!({"pairing_code": CODE})).await;
    assert!(matches!(done, Ok(FlowResult::Form { .. })), "{done:?}");
    assert!(accessory.states().contains(&5));
    until("the end of the pairing", || !accessory.paired()).await;
    assert_eq!(home.entries.list().unwrap().len(), 0);
}

#[test]
fn what_an_accessory_says_is_kept_within_bounds() {
    let mut browser = Browser::new(KIND, &["id", "c#", "sf", "ff", "ci"], true);
    let text = json!({"id": ID, "ci": i64::MIN.to_string()});
    let service = json!(["Lamp", text, ["127.0.0.1"], 80]);
    let mut all = Vec::new();
    for event in browser.receive(&announce(&service, 4500), Instant::now()) {
        change(&mut all, event);
    }
    assert_eq!(all[0].category(), "None");
    // Names are the same in any case.
    assert!(!change(
        &mut all,
        Event::Lost("Lam._hap._tcp.local.".into())
    ));
    assert!(change(
        &mut all,
        Event::Lost("Lamp._hap._TCP.LOCAL.".into())
    ));
    assert!(all.is_empty());
}

/// A service of another type isn't taken for an accessory, as its goodbye
/// wouldn't be either.
#[test]
fn a_service_of_another_type_is_no_accessory() {
    let mut browser = Browser::new(KIND, &["id", "c#", "sf", "ff", "ci"], true);
    let service = json!(["Lamp", {"id": ID}, ["127.0.0.1"], 80]);
    let good = announce(&service, 4500);
    // The type in the `PTR`'s owner stays; that of the instance changes.
    let kind = b"\x04_hap\x04_tcp";
    let mut bad = good.clone();
    let places = (0..good.len()).filter(|i| good[*i..].starts_with(kind));
    for at in places.skip(1) {
        bad[at + 1..at + 5].copy_from_slice(b"_hat");
    }
    assert_ne!(good, bad);
    assert_eq!(browser.receive(&bad, Instant::now()), []);
    assert!(browser.instances.is_empty());
    assert_eq!(browser.receive(&good, Instant::now()).len(), 1);
}

/// An accessory with IPv6 alone that leaves its address out is asked for it.
#[test]
fn an_ipv6_address_is_asked_for() {
    let now = Instant::now();
    for v6 in [true, false] {
        let mut browser = Browser::new(KIND, &["id", "c#", "sf", "ff", "ci"], v6);
        let split = announce(&json!(["Lamp", {"id": ID}, [], 80]), 4500);
        assert_eq!(browser.receive(&split, now), []);
        let query = browser.tick(now).0.unwrap();
        let asks = |kind: u8| query.windows(5).any(|w| w == [0, 0, kind, 0, 1]);
        assert!(asks(1));
        assert_eq!(asks(28), v6);
        let address = announce(&json!(["Lamp", null, ["fd00::1"], 80]), 120);
        let events = browser.receive(&address, now);
        assert_eq!(events.len(), usize::from(v6), "{events:?}");
    }
}

/// An address that nobody can use doesn't end the search for one, which
/// itself ends whatever comes back.
#[test]
fn questions_end() {
    for (addresses, queries) in [
        (json!(["169.254.1.2"]), 3),
        (json!([]), 3),
        (json!(["fd00::1"]), 0),
    ] {
        let mut now = Instant::now();
        let mut browser = Browser::new(KIND, &["id", "c#", "sf", "ff", "ci"], true);
        let whole = announce(&json!(["Lamp", {"id": ID}, addresses, 80]), 4500);
        let _ = browser.receive(&whole, now);
        let mut asked = 0;
        for _ in 0..600 {
            if browser.tick(now).0.is_some() {
                asked += 1;
                let _ = browser.receive(&whole, now);
            }
            now += Duration::from_secs(1);
        }
        assert_eq!(asked, queries, "{addresses}");
        // It has one now.
        let address = announce(&json!(["Lamp", null, ["fd00::1"], 80]), 120);
        let events = browser.receive(&address, now);
        let usable = events.iter().find_map(|e| match e {
            Event::Found(service) => Description::new(service),
            Event::Lost(_) => None,
        });
        assert_eq!(usable.is_some(), queries > 0);
    }
}

/// An accessory that moved, and leaves its address out unless it is asked for
/// it, is where it says then.
#[test]
fn an_old_address_is_asked_for_again() {
    let now = Instant::now();
    let mut browser = Browser::new(KIND, &["id", "c#", "sf", "ff", "ci"], true);
    let say = |text: Value, addresses: Value| announce(&json!(["Lamp", text, addresses, 80]), 4500);
    let text = json!({"id": ID});
    let _ = browser.receive(&say(text.clone(), json!(["192.0.2.1"])), now);
    let split = say(text, json!([]));
    assert_eq!(browser.receive(&split, now), []);
    assert_eq!(browser.tick(now).0, None);

    browser.doubt();
    assert!(browser.next().unwrap() <= now);
    let query = browser.tick(now).0.unwrap();
    for kind in [1, 16, 28, 33] {
        assert!(query.windows(5).any(|w| w == [0, 0, kind, 0, 1]));
    }
    // Once.
    assert_eq!(browser.receive(&split, now), []);
    assert_eq!(browser.tick(now).0, None);
    let events = browser.receive(&say(Value::Null, json!(["192.0.2.2"])), now);
    let [Event::Found(service)] = &events[..] else {
        panic!("{events:?}");
    };
    assert_eq!(json!(service.addresses), json!(["192.0.2.2"]));

    // It started again on another port, and only its type's answer comes.
    let mut only = announce(&json!(["Lamp", {}, [], 80]), 4500);
    only[7] = 1;
    assert_eq!(browser.receive(&only, now), []);
    browser.doubt();
    assert!(browser.tick(now).0.is_some());
    let moved = announce(&json!(["Lamp", {"id": ID}, ["192.0.2.2"], 81]), 4500);
    let events = browser.receive(&moved, now);
    assert!(
        matches!(&events[..], [Event::Found(s)] if s.port == 81),
        "{events:?}"
    );
}

/// Only a subtype's name is one, not an instance's that ends as it does.
#[test]
fn an_instance_can_be_named_like_a_subtype() {
    let now = Instant::now();
    for (name, instance) in [("Lamp._sub", true), ("Lamp_sub", true), ("_x._sub", false)] {
        let mut browser = Browser::new(KIND, &["id"], true);
        browser.announce(format!("{name}.{KIND}"), 120, now);
        assert_eq!(browser.instances.len(), usize::from(instance), "{name}");
    }
}

/// Another accessory that is only heard of when asked for, while an entry's
/// listener has long asked.
#[tokio::test]
async fn a_dialog_has_accessories_asked_for_again() {
    let accessory = Accessory::start(ID, &database()).await;
    accessory.reset();
    let network = Network::new(Vec::new()).await;
    let home = Home::new(&network, Vec::new());
    let entry = home.shared.finder();
    assert!(entry.all().await.is_empty());
    // Its last question of its own.
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(4)).await;
    tokio::time::resume();
    tokio::time::sleep(Duration::from_millis(30)).await;
    network.services.lock().push(lamp(&accessory));
    let asks = home.half().await;
    assert!(matches!(asks, FlowResult::Form { step_id, .. } if step_id == "pair"));
}

/// A replacement happens as a whole or not at all, whoever goes away.
#[tokio::test]
async fn a_replacement_is_never_left_half_done() {
    let accessory = Accessory::start(ID, &database()).await;
    accessory.reset();
    let network = Network::new(vec![lamp(&accessory)]).await;
    let home = Home::new(&network, Vec::new());
    let code = || json!({"pairing_code": CODE});
    let asks = home.half().await;
    home.answer(&asks, code()).await.unwrap();
    let id = || home.entries.list().unwrap()[0]["entry_id"].clone();
    let first = id();
    let reset = || {
        accessory.reset();
        accessory.turn(false);
        accessory.turn(true);
        accessory.take();
    };

    // The dialog is closed while the old entry's turn is waited for.
    reset();
    let asks = home.half().await;
    let FlowResult::Form { flow_id, .. } = &asks else {
        unreachable!()
    };
    let turn = home.flows.hold_lifecycle().await;
    let close = async {
        let read = |(r, _): &(String, Value)| r.starts_with("GET /accessories");
        until("the name", || accessory.take().iter().any(read)).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        home.flows.abort(flow_id).unwrap();
        drop(turn);
    };
    let (done, ()) = tokio::join!(home.answer(&asks, code()), close);
    assert_eq!(done, Err(Error::UnknownFlow));
    assert_eq!(id(), first);
    assert_eq!(home.flows.tasks(), 1);
    until("the end of the pairing", || !accessory.paired()).await;

    // The client goes away as soon as the new entry is there.
    reset();
    let asks = home.half().await;
    let there = async {
        while id() == first {
            tokio::task::yield_now().await;
        }
    };
    tokio::select! {
        done = home.answer(&asks, code()) => panic!("too soon: {done:?}"),
        () = there => {}
    }
    let state = || {
        let runtime = home.entries.runtime(id().as_str().unwrap());
        runtime.map(|r| r.state)
    };
    until("the set-up", || state() == Some(EntryState::Loaded)).await;
    assert_eq!(home.entries.list().unwrap().len(), 1);
    assert_eq!(home.flows.tasks(), 1);
    assert_eq!(home.shown("switch.the_lamp"), "off");
    let owner = || home.registry.snapshot().entities[0].config_entry_id.clone();
    assert_eq!(owner().as_deref(), id().as_str());
    assert!(accessory.paired());
}

/// An accessory that was reset and paired again keeps its entities, and its
/// old entry goes.
#[tokio::test]
async fn an_accessory_paired_anew_replaces_its_entry() {
    let accessory = Accessory::start(ID, &database()).await;
    let network = Network::new(vec![lamp(&accessory)]).await;
    let home = Home::new(&network, Vec::new());
    accessory.reset();
    network.services.lock()[0] = lamp(&accessory);
    let pair = async || {
        let asks = home.half().await;
        let done = home.answer(&asks, json!({"pairing_code": CODE})).await;
        let FlowResult::CreateEntry { entry, .. } = done.unwrap() else {
            panic!("no entry");
        };
        entry["entry_id"].as_str().unwrap().to_owned()
    };
    let first = pair().await;
    home.components.registry_edit(|| {
        let (from, to) = ("switch.the_lamp", "switch.kettle");
        let (patch, follows) = (EntityPatch::default(), &crate::components::follows);
        let done = home.registry.rename_entity(from, to, &patch, follows);
        done.unwrap();
    });
    until("the new name", || home.shown("switch.kettle") == "off").await;

    accessory.reset();
    accessory.turn(false);
    accessory.turn(true);
    accessory.take();
    let heard = Arc::<Mutex<Vec<(String, String)>>>::default();
    let (entries, hears) = (Arc::downgrade(&home.entries), heard.clone());
    let listener = move |change: Change, entry: &Map<String, Value>| {
        let id = entry["entry_id"].as_str().unwrap();
        let runtime = entries.upgrade().unwrap().runtime(id);
        let state = runtime.map_or("", |r| r.state.as_str());
        hears
            .lock()
            .push((id.into(), format!("{change:?} {state}")));
        true
    };
    let live = Arc::new(Mutex::new(true));
    home.entries.subscribe(live, Box::new(listener), || {});
    let second = pair().await;
    assert_ne!(first, second);
    let entries = home.entries.list().unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["entry_id"], json!(second));
    let runtime = home.entries.runtime(&second).unwrap();
    assert_eq!(runtime.state, EntryState::Loaded);
    assert_eq!(home.shown("switch.kettle"), "off");
    assert_eq!(home.shown("switch.the_lamp"), "none");
    // The old one was unloaded before it went.
    let of = |id: &str| {
        let all = heard.lock();
        let of = all.iter().filter(|(entry, _)| entry == id);
        of.map(|(_, what)| what.clone()).collect::<Vec<_>>()
    };
    let gone = [
        "Updated unload_in_progress",
        "Updated not_loaded",
        "Removed not_loaded",
    ];
    assert_eq!(of(&first), gone);
    assert_eq!(of(&second).last().unwrap(), "Updated loaded");
    let snapshot = home.registry.snapshot();
    assert_eq!(snapshot.entities.len(), 1);
    assert_eq!(
        snapshot.entities[0].config_entry_id.as_deref(),
        Some(&*second)
    );
    assert_eq!(home.flows.tasks(), 1);
    // The new pairing isn't taken for the old one's.
    assert!(accessory.paired());
}

#[tokio::test]
async fn an_entry_follows_its_accessory() {
    let first = Accessory::start(ID, &database()).await;
    let entry = json!({
        "entry_id": "entry", "domain": DOMAIN, "title": "Test", "version": 1,
        "minor_version": 1, "unique_id": ID.to_lowercase(), "data": first.entry(),
    });
    let entry = entry.as_object().unwrap().clone();
    let network = Network::new(vec![lamp(&first)]).await;
    let home = Home::new(&network, vec![entry.clone()]);
    let status = Status::new(home.entries.clone(), "entry");
    let task = spawn(&home.components, entry, &home.shared, status);
    until("the lamp", || home.shown("switch.the_lamp") == "off").await;
    // It is where the entry says: nothing is written.
    let changed = || home.entries.list().unwrap()[0].contains_key("modified_at");
    assert!(!changed());

    // The router gives it another address.
    let second = Accessory::start(ID, &database()).await;
    second.set((1, 11), json!(true));
    first.turn(false);
    network.say(&lamp(&second)).await;
    until("the move", || second.connections() == 1).await;
    // A poll shows it, as nobody told of the change.
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(71)).await;
    tokio::time::resume();
    until("the lamp", || home.shown("switch.the_lamp") == "on").await;
    assert_eq!(home.data()["AccessoryPort"], second.port());
    assert!(changed());

    // One that is there but not paired is not where the entry's is.
    let mut other = lamp(&second);
    other[1]["sf"] = json!("1");
    other[3] = json!(first.port());
    network.say(&other).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(home.data()["AccessoryPort"], second.port());

    // Nobody looks for accessories when there is no entry.
    task.abort();
    let _ = task.await;
    assert!(!home.shared.looks());
}

/// An accessory that moved and whose word of it was lost is asked for.
#[tokio::test]
async fn an_accessory_out_of_reach_is_looked_for() {
    let first = Accessory::start(ID, &database()).await;
    let entry = json!({
        "entry_id": "entry", "domain": DOMAIN, "title": "Test", "version": 1,
        "minor_version": 1, "unique_id": ID.to_lowercase(), "data": first.entry(),
    });
    let entry = entry.as_object().unwrap().clone();
    let network = Network::new(vec![lamp(&first)]).await;
    let home = Home::new(&network, vec![entry.clone()]);
    home.flows.run_entry(entry);
    until("the lamp", || home.shown("switch.the_lamp") == "off").await;
    let second = Accessory::start(ID, &database()).await;
    network.services.lock()[0] = lamp(&second);
    first.turn(false);
    // It isn't there any more, and is asked for a minute after the first
    // questions.
    tokio::time::sleep(Duration::from_millis(50)).await;
    for _ in 0..7 {
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(10)).await;
        tokio::time::resume();
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    until("the move", || second.connections() == 1).await;
    assert_eq!(home.data()["AccessoryPort"], second.port());
}

/// A set-up that waits for its next try doesn't once the accessory is found
/// elsewhere.
#[tokio::test]
async fn an_accessory_found_elsewhere_is_set_up_at_once() {
    let gone = Accessory::start(ID, &database()).await;
    gone.turn(false);
    let there = Accessory::start(ID, &database()).await;
    let entry = json!({
        "entry_id": "entry", "domain": DOMAIN, "title": "Test", "version": 1,
        "minor_version": 1, "unique_id": ID.to_lowercase(), "data": gone.entry(),
    });
    let entry = entry.as_object().unwrap().clone();
    let network = Network::new(Vec::new()).await;
    let home = Home::new(&network, vec![entry.clone()]);
    home.flows.run_entry(entry);
    until("a try", || network.asker.lock().is_some()).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(11)).await;
    tokio::time::resume();
    let state = || home.entries.runtime("entry").map(|r| r.state);
    until("the wait", || state() == Some(EntryState::SetupRetry)).await;
    // Home Assistant hasn't started, so the next try waits for that: only
    // the news can bring it on.
    network.say(&lamp(&there)).await;
    until("the lamp", || home.shown("switch.the_lamp") == "off").await;
}

/// A bridge that says that what it has changed, and the removal of its
/// devices, as `vectors/changes.json` has them of Home Assistant.
#[tokio::test]
async fn an_accessory_changes_as_in_home_assistant() {
    let v: Value = serde_json::from_str(include_str!("vectors/changes.json")).unwrap();
    let steps = v["steps"].as_array().unwrap();
    let pairing = "00:00:00:00:00:00";
    let accessory = Accessory::start(pairing, &steps[0]["accessories"]).await;
    let says = |config: usize| {
        let text = json!({"id": pairing, "c#": config.to_string(), "sf": "0", "ci": "2"});
        json!(["Bridge", text, ["127.0.0.1"], accessory.port()])
    };
    let network = Network::new(vec![says(1)]).await;
    let entry = json!({
        "entry_id": "entry", "domain": DOMAIN, "title": "Test", "version": 1,
        "minor_version": 1, "unique_id": pairing, "data": accessory.entry(),
    });
    let entry = entry.as_object().unwrap().clone();
    let home = Home::new(&network, vec![entry.clone()]);
    home.flows.run_entry(entry);
    let now = || {
        let snapshot = home.registry.snapshot();
        let states = home.hass.states().all().into_iter();
        let states = states.map(|s| {
            let state = json!({"state": s.state.as_str(), "attributes": s.attributes});
            (s.entity_id.to_string(), state)
        });
        let entities = snapshot.entities.iter();
        let devices = snapshot.devices.iter();
        let id = |d: &ha_registry::Device| d.identifiers[0][1].as_str().unwrap().to_owned();
        json!({
            "states": states.collect::<Map<_, _>>(),
            "entities": entities.map(|e| (e.entity_id.to_string(), json!(e.unique_id))).collect::<Map<_, _>>(),
            "devices": devices.map(|d| (id(d), json!(d.sw_version))).collect::<Map<_, _>>(),
        })
    };
    for (i, step) in steps.iter().enumerate() {
        if i > 0 {
            accessory.becomes(&step["accessories"]);
            network.say(&says(i + 1)).await;
        }
        let mut expected = json!({});
        for key in ["states", "entities", "devices"] {
            expected[key] = step[key].clone();
        }
        let mut last = Value::Null;
        for _ in 0..400 {
            last = now();
            if last == expected {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(last, expected, "{}", step["what"]);
        if step["what"] != "the lamp goes" {
            continue;
        }
        for removal in v["removals"].as_array().unwrap() {
            if removal["entry"] != "entry" {
                continue;
            }
            let snapshot = home.registry.snapshot();
            let its = |d: &&Arc<ha_registry::Device>| d.identifiers[0][1] == removal["device"];
            let Some(device) = snapshot.devices.iter().find(its) else {
                assert_eq!(removal["error"]["message"], "Unknown device");
                continue;
            };
            let goes = home.components.lets_go("entry", device).unwrap();
            assert_eq!(json!(goes), removal["success"], "{removal}");
            if goes {
                home.registry.remove_device_entry(&device.id, "entry");
            }
        }
    }
    assert_eq!(accessory.connections(), 1);
}

/// An accessory is only asked for what it has when that changed, until it
/// says; what an entity remembers stays.
#[tokio::test]
async fn a_change_is_asked_for_once_and_again_if_that_fails() {
    let mut all = database();
    let button = json!({"iid": 20, "type": "89", "characteristics": [
        {"iid": 21, "type": "73", "format": "uint8", "perms": ["pr", "ev"]},
    ]});
    all[0]["services"].as_array_mut().unwrap().push(button);
    let accessory = Accessory::start(ID, &all).await;
    let says = |config: &str| {
        let mut said = lamp(&accessory);
        said[1]["c#"] = json!(config);
        said
    };
    let network = Network::new(vec![says("3")]).await;
    let entry = json!({
        "entry_id": "entry", "domain": DOMAIN, "title": "Test", "version": 1,
        "minor_version": 1, "unique_id": ID.to_lowercase(), "data": accessory.entry(),
    });
    let entry = entry.as_object().unwrap().clone();
    let home = Home::new(&network, vec![entry.clone()]);
    home.flows.run_entry(entry);
    until("the button", || accessory.subscribed().contains(&(1, 21))).await;
    accessory.tell(json!({"aid": 1, "iid": 21, "value": 0}));
    until("the press", || home.shown("event.the_lamp") != "unknown").await;
    let pressed = home.shown("event.the_lamp");

    // What it said first may have come after it was read: then it is read
    // once more. The same number, and a lower one, are no change.
    let asked = || {
        let all = accessory.asked();
        all.iter().filter(|(r, _)| r == "GET /accessories").count()
    };
    tokio::time::sleep(Duration::from_millis(100)).await;
    let first = asked();
    assert!(first <= 2, "{first}");
    let mut other = says("3");
    other[1]["ci"] = json!("7");
    network.say(&other).await;
    network.say(&says("2")).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(asked(), first);

    // It can't be reached as it says that it changed: that is tried again,
    // and it is polled all the while, so it becomes unavailable.
    let lock = json!({"iid": 30, "type": "49", "characteristics": [
        {"iid": 31, "type": "25", "format": "bool", "perms": ["pr", "pw", "ev"], "value": true},
    ]});
    let without = all.clone();
    all[0]["services"].as_array_mut().unwrap().push(lock);
    accessory.becomes(&all);
    accessory.turn(false);
    until("its end", || !accessory.busy()).await;
    network.say(&says("4")).await;
    let pass = async |times: usize| {
        for _ in 0..times {
            tokio::time::pause();
            tokio::time::advance(Duration::from_secs(5)).await;
            tokio::time::resume();
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    pass(80).await;
    assert_eq!(home.shown("switch.the_lamp"), "unavailable");
    assert_eq!(asked(), first);
    accessory.turn(true);
    let there = ha_core::EntityId::parse("switch.the_lamp_2").unwrap();
    // It connects within a minute, and the next try is at most one later.
    for _ in 0..40 {
        if home.hass.states().get(&there).is_none() {
            pass(1).await;
        }
    }
    let new = || home.shown("switch.the_lamp_2");
    until("the new switch", || new() == "on").await;
    assert_eq!(asked(), first + 1);
    assert_eq!(home.shown("event.the_lamp"), pressed);
    until("the button", || accessory.subscribed().contains(&(1, 21))).await;
    // One subscribes to all of them again, and commands reach both.
    until("the switch", || accessory.subscribed().contains(&(1, 31))).await;
    for (service, state) in [("turn_on", "on"), ("turn_off", "off")] {
        let data = json!({"entity_id": ["switch.the_lamp", "switch.the_lamp_2"]});
        let data = data.as_object().unwrap().clone();
        let call = home
            .hass
            .call_service("switch", service, data, None, false, None);
        call.await.unwrap();
        until(state, || new() == state).await;
        until(state, || home.shown("switch.the_lamp") == state).await;
    }

    // The button goes, and is back with its last press. What has its number
    // meanwhile is off, not a press.
    let button = all[0]["services"].as_array().unwrap().len() - 2;
    all[0]["services"][button] = json!({"iid": 20, "type": "49", "characteristics": [
        {"iid": 21, "type": "25", "format": "bool", "perms": ["pr", "pw", "ev"], "value": 0},
    ]});
    accessory.becomes(&all);
    network.say(&says("5")).await;
    let event = ha_core::EntityId::parse("event.the_lamp").unwrap();
    until("its end", || home.hass.states().get(&event).is_none()).await;
    accessory.becomes(&without);
    network.say(&says("6")).await;
    until("the button", || home.hass.states().get(&event).is_some()).await;
    assert_eq!(home.shown("event.the_lamp"), pressed);
    let state = home.entries.runtime("entry").unwrap().state;
    assert_eq!(state, EntryState::Loaded);
}

/// What an accessory says first is news too: it may have changed since it
/// was read. An answer that makes no sense isn't the last word either.
#[tokio::test]
async fn the_first_word_of_an_accessory_is_news() {
    let mut all = database();
    let accessory = Accessory::start(ID, &all).await;
    let network = Network::new(Vec::new()).await;
    let entry = json!({
        "entry_id": "entry", "domain": DOMAIN, "title": "Test", "version": 1,
        "minor_version": 1, "unique_id": ID.to_lowercase(), "data": accessory.entry(),
    });
    let entry = entry.as_object().unwrap().clone();
    let home = Home::new(&network, vec![entry.clone()]);
    home.flows.run_entry(entry);
    until("the lamp", || home.shown("switch.the_lamp") == "off").await;
    until("the browser", || network.asker.lock().is_some()).await;
    let lock = json!({"iid": 30, "type": "49", "characteristics": [
        {"iid": 31, "type": "25", "format": "bool", "perms": ["pr", "pw", "ev"], "value": true},
    ]});
    all[0]["services"].as_array_mut().unwrap().push(lock);
    accessory.becomes(&json!("nonsense"));
    let asked = || {
        let all = accessory.asked();
        all.iter().filter(|(r, _)| r == "GET /accessories").count()
    };
    let before = asked();
    network.say(&lamp(&accessory)).await;
    until("an answer", || asked() == before + 1).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    accessory.becomes(&all);
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(61)).await;
    tokio::time::resume();
    until("the new switch", || home.shown("switch.the_lamp_2") == "on").await;
}

/// Numbers may be another's after a change: neither what is told from the
/// moment of the new list on, nor a command, is for who had them before.
#[tokio::test]
async fn numbers_are_whose_they_are_now() {
    let on = |iid: u64| {
        json!({"iid": iid, "type": "25", "format": "bool",
               "perms": ["pr", "pw", "ev"], "value": 1})
    };
    let switch = |sid: u64, c: Value| json!({"iid": sid, "type": "49", "characteristics": [c]});
    let press = json!({"iid": 21, "type": "73", "format": "uint8", "perms": ["pr", "ev"]});
    let button = json!({"iid": 20, "type": "89", "characteristics": [press]});
    let info = database()[0]["services"][0].clone();
    let with = |services: Value| json!([{"aid": 1, "services": services}]);
    let accessory = Accessory::start(
        ID,
        &with(json!([
            info,
            switch(10, on(11)),
            switch(15, on(16)),
            button
        ])),
    )
    .await;
    let says = |config: &str| {
        let mut said = lamp(&accessory);
        said[1]["c#"] = json!(config);
        said
    };
    let network = Network::new(vec![says("3")]).await;
    let entry = json!({
        "entry_id": "entry", "domain": DOMAIN, "title": "Test", "version": 1,
        "minor_version": 1, "unique_id": ID.to_lowercase(), "data": accessory.entry(),
    });
    let entry = entry.as_object().unwrap().clone();
    let home = Home::new(&network, vec![entry.clone()]);
    home.flows.run_entry(entry);
    until("the button", || accessory.subscribed().contains(&(1, 21))).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(home.shown("event.the_lamp"), "unknown");
    let row = |sid: u64| {
        let id = json!(format!("{ID}_1_{sid}"));
        let snapshot = home.registry.snapshot();
        let mut rows = snapshot.entities.iter();
        let row = rows.find(|e| {
            let row = e.unique_id.as_ref().and_then(Value::as_str);
            row.is_some_and(|row| row.eq_ignore_ascii_case(id.as_str().unwrap()))
        });
        row.unwrap().entity_id.to_string()
    };
    let (first, second) = (row(10), row(15));
    let mut events = home.hass.bus().subscribe();

    // The switches swap numbers, and a third is what the button was.
    let swapped = [switch(10, on(16)), switch(15, on(11)), switch(20, on(21))];
    let [a, b, c] = swapped;
    accessory.becomes(&with(json!([info, a, b, c])));
    let asked = accessory.asked().len();
    accessory.behave(|behaviour| {
        behaviour.hold = true;
        let said = |iid: u64, value: u64| json!({"aid": 1, "iid": iid, "value": value});
        // The second switch is off for a moment.
        behaviour.then = vec![said(21, 0), said(11, 0), said(11, 1)];
    });
    network.say(&says("4")).await;
    until("the question", || accessory.asked().len() > asked).await;
    let data = json!({"entity_id": [first]});
    let data = data.as_object().unwrap().clone();
    let off = home
        .hass
        .call_service("switch", "turn_off", data, None, false, None);
    let go_on = async {
        tokio::time::sleep(Duration::from_millis(50)).await;
        accessory.behave(|behaviour| behaviour.hold = false);
    };
    let (done, ()) = tokio::join!(off, go_on);
    done.unwrap();
    let sent: Vec<Value> = accessory
        .asked()
        .into_iter()
        .filter(|(name, sent)| name == "PUT /characteristics" && sent[0].get("ev").is_none())
        .map(|(_, sent)| sent[0]["iid"].clone())
        .collect();
    assert_eq!(sent, [16]);
    until("off", || home.shown(&first) == "off").await;
    assert_eq!(home.shown(&second), "on");
    until("the third", || {
        home.hass.states().all().iter().any(|s| {
            s.entity_id.as_str().starts_with("switch.")
                && ![&first, &second].contains(&&s.entity_id.to_string())
        })
    })
    .await;
    let mut seconds = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let ha_core::EventKind::StateChanged {
            entity_id,
            new_state: Some(new),
            ..
        } = &event.kind
            && entity_id.as_str() == second
        {
            seconds.push(new.state.to_string());
        }
        let said = format!("{event:?}");
        assert!(!said.contains(r#""event_type": String("#), "{said}");
    }
    assert_eq!(seconds, ["off", "on"]);
}
