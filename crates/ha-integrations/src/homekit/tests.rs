//! The bridge against Home Assistant's, on the same entities
//! (`homekit_bridge.py`), and against `homekit_controller`'s side of the
//! protocol.

use super::bridge::Bridge;
use super::{DOMAIN, forget, spawn};
use crate::components::Components;
use crate::config_entries::{ConfigEntries, Status};
use crate::hap::client::{Client, News, Place};
use crate::hap::http::{Parser, request};
use crate::hap::setup::{Kind, Setup};
use crate::hap::verify::Pairing;
use crate::homekit_controller::Shared;
use crate::mdns::{Browser, Event as Seen};

use ha_core::{EntityId, EventKind, Hass};
use ha_registry::Registries;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::{TcpStream, UdpSocket};
use tokio::time::Instant;

/// The names of the integrations in the vectors.
fn names(domain: &str) -> Option<&'static str> {
    match domain {
        "hue" => Some("Philips Hue"),
        "tuya" => Some("Tuya"),
        _ => None,
    }
}

fn registries(v: &Value) -> Registries {
    let rows = |kind: &str| v["registries"][kind][kind].clone();
    let entities: Vec<ha_registry::Entity> = serde_json::from_value(rows("entities")).unwrap();
    let devices: Vec<ha_registry::Device> = serde_json::from_value(rows("devices")).unwrap();
    Registries {
        entities: entities.into_iter().map(Arc::new).collect(),
        devices: devices.into_iter().map(Arc::new).collect(),
        ..Registries::default()
    }
}

fn domain_of(entry: &str) -> Option<String> {
    (entry == "hue-entry").then(|| "hue".to_owned())
}

fn set(hass: &Hass, row: &Value) {
    let attributes: Map<String, Value> = row[2].as_object().unwrap().clone();
    let id = EntityId::parse(row[0].as_str().unwrap()).unwrap();
    hass.set_state(id, row[1].as_str().unwrap(), attributes);
}

/// Python writes `1.0` where a number is a float; to a controller it is 1.
fn plain(value: &Value) -> Value {
    match value {
        Value::Number(n) => match n.as_f64() {
            Some(f) if f.fract() == 0.0 && f.abs() < 1e15 => json!(f as i64),
            _ => value.clone(),
        },
        Value::Array(all) => all.iter().map(plain).collect(),
        Value::Object(all) => {
            let all = all.iter().map(|(k, v)| (k.clone(), plain(v)));
            Value::Object(all.collect())
        }
        _ => value.clone(),
    }
}

/// A config directory that goes with the test.
struct Dir(std::path::PathBuf);

impl Dir {
    fn new() -> Self {
        let name = format!("hars-homekit-{:x}", rand::random::<u64>());
        let dir = std::env::temp_dir().join(name);
        std::fs::create_dir_all(dir.join(".storage")).unwrap();
        Self(dir)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Run {
    v: Value,
    hass: Hass,
    changes: ha_core::StateChanges,
    bridge: Arc<Bridge>,
    registries: Registries,
    _dir: Dir,
}

/// The services the vectors' Home Assistant had.
fn services(hass: &Hass, v: &Value) {
    let steps = v["steps"].as_array().unwrap().iter();
    let calls = steps.filter_map(|s| s["calls"].as_array()).flatten();
    for call in calls.filter(|c| c[0] == "call_service") {
        let (domain, service) = (&call[2]["domain"], &call[2]["service"]);
        hass.services().register(
            domain.as_str().unwrap(),
            service.as_str().unwrap(),
            ha_core::SupportsResponse::None,
            |_| async { Ok(None) },
        );
    }
}

fn start(text: &str) -> Run {
    let v: Value = serde_json::from_str(text).unwrap();
    let now = "2026-06-15T12:00:00Z".parse().unwrap();
    let hass = Hass::with_clock(ha_core::SimulatedClock::new(now).clock());
    for row in v["states"].as_array().unwrap() {
        set(&hass, row);
    }
    services(&hass, &v);
    let dir = Dir::new();
    let entry = v["entry"].as_object().unwrap();
    let bridge = Bridge::load(&hass, entry, dir.0.clone(), names).unwrap();
    let registries = registries(&v);
    let mut changes = hass.subscribe_state_changes();
    let states = std::mem::take(&mut changes.snapshot);
    assert!(bridge.build(&states, &registries, &domain_of));
    // The numbers it keeps, in the files Home Assistant has them in.
    for (what, minor) in [("aids", 1), ("iids", 2)] {
        if v[what] == json!({}) {
            continue;
        }
        let file = dir.0.join(format!(".storage/homekit.bridge.{what}"));
        let file: Value = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
        assert_eq!(file["version"], minor, "{what}");
        assert_eq!(file["data"]["allocations"], v[what], "{what}");
    }
    Run {
        v,
        hass,
        changes,
        bridge: Arc::new(bridge),
        registries,
        _dir: dir,
    }
}

fn sorted(accessories: &Value) -> BTreeMap<u64, Value> {
    let all = accessories.as_array().unwrap().iter();
    all.map(|a| (a["aid"].as_u64().unwrap(), plain(a)))
        .collect()
}

fn same(got: &Value, want: &Value, at: &str) {
    let (got, want) = (sorted(got), sorted(want));
    let aids = |all: &BTreeMap<u64, Value>| all.keys().copied().collect::<Vec<_>>();
    for (aid, want) in &want {
        let Some(got) = got.get(aid) else {
            panic!("{at}: {aid} is missing: {want:#}");
        };
        let services = |a: &Value| a["services"].as_array().unwrap().clone();
        for (got, want) in services(got).iter().zip(services(want)) {
            let of = |s: &Value| s["characteristics"].as_array().unwrap().clone();
            for (got, want) in of(got).iter().zip(of(&want)) {
                assert_eq!(*got, want, "{at}: {aid}");
            }
        }
        assert_eq!(got, want, "{at}: {aid}");
    }
    assert_eq!(aids(&got), aids(&want), "{at}");
}

fn news(bridge: &Bridge, id: u64) -> Value {
    let all = bridge
        .take_news(id)
        .unwrap_or(json!({"characteristics": []}));
    let all = all["characteristics"].as_array().unwrap().iter();
    all.map(|n| json!([n["aid"], n["iid"], n["value"]]))
        .collect()
}

async fn replay(text: &str) {
    let mut run = start(text);
    let bridge = run.bridge.clone();
    let v = run.v.clone();
    // Another is told of all there is, and what it was told as a whole.
    let (own, _) = bridge.enter([1; 16]);
    let (other, _) = bridge.enter([2; 16]);
    same(
        &bridge.database(true)["accessories"],
        &v["accessories"],
        "start",
    );
    bridge.count();
    assert_eq!(bridge.host.lock().hash.as_deref(), v["hash"].as_str());
    // To those that only come later, too.
    let aids = sorted(&v["accessories"]).into_keys();
    let asked =
        aids.flat_map(|aid| (1..60).map(move |iid| json!({"aid": aid, "iid": iid, "ev": true})));
    let asked = json!({"characteristics": asked.collect::<Value>()});
    for id in [own, other] {
        assert_eq!(bridge.write(id, &asked), Ok(None));
    }
    let mut events = run.hass.bus().subscribe();
    let mut contexts = Vec::new();
    for (i, step) in v["steps"].as_array().unwrap().iter().enumerate() {
        let what = ["state", "gone", "write", "read", "prepare"];
        let what = what.iter().find(|w| step.get(*w).is_some());
        let at = match what {
            Some(what) => format!("step {i}: {what} {}", step[what]),
            None => format!("step {i}"),
        };
        let mut answer = Value::Null;
        if let Some(row) = step.get("state") {
            set(&run.hass, row);
        } else if let Some(gone) = step.get("gone") {
            let id = EntityId::parse(gone.as_str().unwrap()).unwrap();
            run.hass.remove_state(&id);
        } else if let Some(sent) = step.get("write") {
            answer = bridge.write(own, sent).unwrap().unwrap_or_default();
        } else if let Some(sent) = step.get("prepare") {
            answer = bridge.prepare(own, sent);
        } else if let Some(ids) = step.get("read") {
            let ids: Vec<_> = ids.as_array().unwrap().iter().collect();
            let ids: Vec<_> = ids.iter().map(|id| id.as_str().unwrap()).collect();
            let (got, fine) = bridge.read(&ids.join(",")).unwrap();
            answer = got;
            if fine {
                // Home Assistant's says so in its answer's status instead.
                for one in answer["characteristics"].as_array_mut().unwrap() {
                    one["status"] = json!(0);
                }
            }
        } else if step.get("due").is_some() {
            if let Some(due) = bridge.next_due() {
                tokio::time::advance(due - tokio::time::Instant::now()).await;
            }
            bridge.run_due();
        } else {
            same(&bridge.database(true)["accessories"], &step["answer"], &at);
            answer = step["answer"].clone();
        }
        while let Some(event) = run.changes.try_recv() {
            if let Some(again) = bridge.state_changed(&event) {
                bridge.renew(&again, &run.registries, &domain_of);
                bridge.count();
            }
        }
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
        assert_eq!(plain(&answer), plain(&step["answer"]), "{at}: answer");
        for (who, id) in [("own", own), ("news", other)] {
            let empty = json!([]);
            let want = step.get(who).unwrap_or(&empty).as_array().unwrap().iter();
            let want: Value = want.map(|n| json!([n[0], n[1], n[2]])).collect();
            assert_eq!(plain(&news(&bridge, id)), plain(&want), "{at}: {who}");
        }
        let mut calls = Vec::new();
        while let Ok(event) = events.try_recv() {
            let (name, data) = match &event.kind {
                EventKind::Custom { name, data } => (name.to_string(), json!(data)),
                EventKind::CallService {
                    domain,
                    service,
                    service_data,
                } => (
                    "call_service".to_owned(),
                    json!({"domain": domain, "service": service, "service_data": service_data}),
                ),
                _ => continue,
            };
            let context = event.context.id;
            let context = contexts
                .iter()
                .position(|c| *c == context)
                .unwrap_or_else(|| {
                    contexts.push(context);
                    contexts.len() - 1
                });
            calls.push(json!([name, context, data]));
        }
        let empty = json!([]);
        let want = step.get("calls").unwrap_or(&empty);
        assert_eq!(plain(&json!(calls)), plain(want), "{at}: calls");
        assert_eq!(json!(bridge.host.lock().version), step["version"], "{at}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_house_is_served_as_by_home_assistant() {
    replay(include_str!("vectors/house.json")).await;
}

#[tokio::test(start_paused = true)]
async fn one_accessory_is_served_as_by_home_assistant() {
    replay(include_str!("vectors/gate.json")).await;
    replay(include_str!("vectors/without_locks.json")).await;
}

const TIME: Duration = Duration::from_secs(5);

/// A bridge that runs, with a stand-in for the mDNS group.
struct Home {
    hass: Hass,
    registry: Arc<ha_registry::Registry>,
    entries: Arc<ConfigEntries>,
    components: Arc<Components>,
    shared: Arc<Shared>,
    group: UdpSocket,
    port: u16,
    dir: Dir,
}

impl Home {
    async fn new() -> Self {
        let hass = Hass::new();
        let group = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let SocketAddr::V4(at) = group.local_addr().unwrap() else {
            panic!()
        };
        let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = free.local_addr().unwrap().port();
        drop(free);
        let dir = Dir::new();
        let entries = ConfigEntries::load(&hass, &dir.0);
        let entry = json!({
            "entry_id": "bridge", "domain": DOMAIN, "title": format!("Test:{port}"),
            "version": 1, "minor_version": 1, "unique_id": null, "source": "import",
            // As from YAML: its options are still in its data.
            "data": {"name": "Test", "port": port, "mode": "bridge",
                     "filter": {"include_domains": ["switch"]}},
            "options": {},
        });
        entries.add(entry.as_object().unwrap().clone());
        let registry = ha_registry::Registry::in_memory(&hass, Registries::default());
        let profiles = crate::light::Profiles::default();
        let components = Components::new(&hass, registry.clone(), profiles);
        for (id, state) in [
            ("switch.lamp", "off"),
            ("switch.other", "on"),
            ("sun.sun", "x"),
        ] {
            set(&hass, &json!([id, state, {}]));
        }
        hass.services().register(
            "switch",
            "turn_on",
            ha_core::SupportsResponse::None,
            |_| async { Ok(None) },
        );
        hass.start();
        Self {
            hass,
            registry,
            entries,
            components,
            shared: Arc::new(Shared::at(at, Duration::ZERO)),
            group,
            port,
            dir,
        }
    }

    fn start(&self) -> tokio::task::JoinHandle<()> {
        let entry = self.entries.get("bridge").unwrap();
        let status = Status::new(self.entries.clone(), "bridge");
        spawn(&self.components, entry, &self.shared, status)
    }

    /// What is announced, once it says this of `key`.
    async fn announced(&self, key: &'static str, value: &str) -> crate::mdns::Service {
        const KEYS: &[&str] = &["id", "c#", "sf", "ci", "md"];
        let mut browser = Browser::new(crate::hap::announce::KIND, KEYS, false);
        let mut buffer = [0; 2000];
        let seen = async {
            loop {
                let (n, _) = self.group.recv_from(&mut buffer).await.unwrap();
                for seen in browser.receive(&buffer[..n], Instant::now()) {
                    if let Seen::Found(service) = seen
                        && service.text.iter().any(|(k, v)| k == key && v == value)
                    {
                        return service;
                    }
                }
            }
        };
        tokio::time::timeout(TIME, seen).await.unwrap()
    }

    /// The code in the user's notification.
    async fn code(&self) -> Option<String> {
        let all = self.hass.notifications().list();
        let one = all
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["notification_id"] == "bridge")?;
        assert_eq!(one["title"], "HomeKit Pairing");
        let message = one["message"].as_str().unwrap();
        assert!(message.starts_with(&format!("To set up Test:{} in the Home App", self.port)));
        let code = message.split("### ").nth(1).unwrap();
        Some(code.lines().next().unwrap().to_owned())
    }

    fn state(&self) -> Value {
        let file = self.dir.0.join(".storage/homekit.bridge.state");
        serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap()
    }

    async fn setup(&self) -> Setup {
        let hosts = vec!["127.0.0.1".to_owned()];
        Setup::start(hosts, self.port, false).await.unwrap()
    }
}

/// The answer's status and body to one request on a line of its own.
async fn ask(port: u16, method: &str, target: &str, body: &str) -> (u16, String) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut line = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let body = Some(("application/hap+json", body.as_bytes()));
    line.write_all(&request(method, target, "127.0.0.1", body))
        .await
        .unwrap();
    let mut parser = Parser::default();
    loop {
        assert!(line.read_buf(&mut parser.buffer).await.unwrap() > 0);
        if let Some(answer) = parser.next().unwrap() {
            return (answer.status(), String::from_utf8(answer.body).unwrap());
        }
    }
}

#[tokio::test]
async fn a_controller_pairs_reads_writes_and_leaves() {
    let home = Home::new().await;
    let task = home.start();
    let said = home.announced("sf", "1").await;
    assert_eq!(said.port, home.port);
    assert!(said.name.starts_with("Test "), "{}", said.name);
    let entry = home.entries.get("bridge").unwrap();
    assert_eq!(entry["data"], json!({"name": "Test", "port": home.port}));
    assert_eq!(entry["options"]["mode"], "bridge");
    let row = home.registry.snapshot().devices[0].clone();
    assert_eq!(row.model.as_deref(), Some("HomeBridge"));

    // A stranger gets nothing.
    let refused = "{\"status\":-70401}".to_owned();
    assert_eq!(
        ask(home.port, "GET", "/accessories", "").await,
        (401, refused.clone())
    );
    let read = ask(home.port, "GET", "/characteristics?id=1.2", "").await;
    assert_eq!(read, (401, refused));
    let write = "{\"characteristics\":[]}";
    let wrote = ask(home.port, "PUT", "/characteristics", write).await;
    assert_eq!(wrote, (401, String::new()));
    let odd = "{\"status\":-70402}".to_owned();
    for (method, target) in [("POST", "/pairings"), ("GET", "/"), ("POST", "/pair-setup")] {
        assert_eq!(
            ask(home.port, method, target, "x").await,
            (500, odd.clone()),
            "{target}"
        );
    }

    let code = home.code().await.unwrap();
    let wrong = if code == "111-22-333" {
        "111-22-334"
    } else {
        "111-22-333"
    };
    let refusal = home.setup().await.finish(wrong).await.unwrap_err();
    assert!(
        matches!(refusal.kind, Kind::Authentication),
        "{}",
        refusal.why
    );
    let mut keys = home.setup().await.finish(&code).await.unwrap();
    home.announced("sf", "0").await;
    assert_eq!(home.code().await, None);
    let state = home.state();
    assert_eq!(state["paired_clients"].as_object().unwrap().len(), 1);
    let taken = Setup::start(vec!["127.0.0.1".into()], home.port, false).await;
    assert!(matches!(taken.err().unwrap().kind, Kind::Unavailable));
    // Another controller doesn't get in with keys of its own.
    let own = keys["iOSDeviceLTSK"].clone();
    keys["iOSDeviceLTSK"] = "11".repeat(32).into();
    let place = || Arc::new(Place::new(vec!["127.0.0.1".into()], home.port));
    let thief = Client::new(Pairing::parse(&keys).unwrap(), place());
    let thief_ran = tokio::time::timeout(Duration::from_millis(300), thief.run(&|_| {})).await;
    assert!(thief_ran.is_err() && !thief.connected());
    keys["iOSDeviceLTSK"] = own;

    let client = Client::new(Pairing::parse(&keys).unwrap(), place());
    let (tell, mut told) = tokio::sync::mpsc::unbounded_channel();
    let tell = move |news| {
        if let News::Changes(all) = news {
            let all = all
                .into_iter()
                .map(|(id, said)| (id, said["value"].clone()));
            let _ = tell.send(all.collect::<Vec<_>>());
        }
    };
    let test = async {
        let mut up = false;
        for _ in 0..100 {
            tokio::time::sleep(Duration::from_millis(20)).await;
            up = client.connected();
            if up {
                break;
            }
        }
        assert!(up);
        let all = client.accessories().await.unwrap();
        assert_eq!(all.len(), 3);
        let on = |place: usize| {
            let service = &all[place].services[1];
            let on = &service.characteristics[0];
            assert_eq!(format!("{:?}", on.kind), "25");
            ((all[place].aid, on.iid), on.value.clone())
        };
        let ((lamp, off), (other, lit)) = (on(1), on(2));
        assert_eq!((off, lit), (json!(false), json!(true)));
        client.subscribe(&[lamp, other]).await.unwrap();
        while told.try_recv().is_ok() {}

        // Changes at home are told, several as one.
        set(&home.hass, &json!(["switch.lamp", "on", {}]));
        set(&home.hass, &json!(["switch.other", "off", {}]));
        set(&home.hass, &json!(["switch.lamp", "off", {}]));
        let news = tokio::time::timeout(TIME, told.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(news, [(lamp, json!(false)), (other, json!(false))]);

        let mut events = home.hass.bus().subscribe();
        client
            .write(vec![(lamp, json!(true), false)])
            .await
            .unwrap();
        let called = async {
            loop {
                let event = events.recv().await.unwrap();
                if let EventKind::CallService {
                    service,
                    service_data,
                    ..
                } = &event.kind
                {
                    return (service.to_string(), json!(service_data));
                }
            }
        };
        let called = tokio::time::timeout(TIME, called).await.unwrap();
        assert_eq!(
            called,
            ("turn_on".into(), json!({"entity_id": "switch.lamp"}))
        );

        client.unpair().await.unwrap();
    };
    tokio::select! {
        () = test => {}
        () = client.run(&tell) => panic!(),
    }
    home.announced("sf", "1").await;
    assert!(home.code().await.is_some());
    assert_eq!(home.state()["paired_clients"], json!({}));

    // It starts again as it was, and goes with its files.
    let (was, at) = (home.state(), home.code().await);
    task.abort();
    let _ = task.await;
    assert_eq!(home.code().await, None);
    let task = home.start();
    home.announced("sf", "1").await;
    let code = home.code().await;
    assert!(code.is_some() && code != at);
    assert_eq!(home.state(), was);
    task.abort();
    let _ = task.await;
    forget(&home.entries, "bridge");
    let left = std::fs::read_dir(home.dir.0.join(".storage")).unwrap();
    let left = left.map(|f| f.unwrap().file_name().into_string().unwrap());
    let left: Vec<_> = left.filter(|f| f.starts_with("homekit.")).collect();
    assert!(left.is_empty(), "{left:?}");
}
