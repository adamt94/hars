//! The bridge against Home Assistant's, on the same entities
//! (`homekit_bridge.py`), and against `homekit_controller`'s side of the
//! protocol.

use super::bridge::{Bridge, Running, Wanted, lists};
use super::{DOMAIN, forget, spawn};
use crate::components::Components;
use crate::config_entries::{ConfigEntries, EntryState, Status};
use crate::hap::client::{Client, News, Place};
use crate::hap::host::{self, Who};
use crate::hap::http::{Parser, request};
use crate::hap::session::Half;
use crate::hap::setup::{Kind, Setup};
use crate::hap::tlv;
use crate::hap::verify::{Pairing, Verify};
use crate::homekit_controller::Shared;
use crate::mdns::{Browser, Event as Seen};

use futures_util::FutureExt;
use ha_core::{EntityId, EventKind, Hass};
use ha_registry::Registries;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpStream, UdpSocket};
use tokio::time::Instant;

fn load(
    hass: &Hass,
    entry: &Map<String, Value>,
    dir: std::path::PathBuf,
    names: crate::homekit_controller::Names,
    running: Arc<AtomicBool>,
) -> Bridge {
    let id = entry["entry_id"].as_str().unwrap().to_owned();
    Bridge::load(hass, Wanted::parse(entry).unwrap(), id, dir, names, running).unwrap()
}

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

pub(super) fn set(hass: &Hass, row: &Value) {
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
pub(super) struct Dir(pub std::path::PathBuf);

impl Dir {
    pub fn new() -> Self {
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

#[test]
fn skipped_pairing_keys_block_only_the_imported_bridge() {
    let dir = Dir::new();
    std::fs::write(
        dir.0.join("import-report.json"),
        br#"{"skipped":[{"key":"homekit.old.state","reason":"unsupported"}]}"#,
    )
    .unwrap();
    let hass = Hass::new();
    let entry = json!({"entry_id": "old", "title": "", "data": {"name": "Test"}, "options": {}});
    let open = |id: &str| {
        Bridge::load(
            &hass,
            Wanted::parse(entry.as_object().unwrap()).unwrap(),
            id.to_owned(),
            dir.0.clone(),
            names,
            Arc::new(AtomicBool::new(true)),
        )
    };
    assert!(open("old").is_err_and(|why| why.contains("skipped homekit.old.state")));
    assert!(!dir.0.join(".storage/homekit.old.state").exists());
    assert!(open("new").is_ok());
}

struct Run {
    v: Value,
    hass: Hass,
    changes: ha_core::StateChanges,
    bridge: Arc<Bridge>,
    registries: Registries,
    running: Running,
    dir: Dir,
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
    if let Some(units) = v["units"].as_str() {
        let mut config = (*hass.config()).clone();
        config.unit_system_v2 = units.into();
        hass.set_config(config);
    }
    for row in v["states"].as_array().unwrap() {
        set(&hass, row);
    }
    services(&hass, &v);
    let dir = Dir::new();
    let entry = v["entry"].as_object().unwrap();
    let running = Running(Arc::new(AtomicBool::new(true)));
    let bridge = load(&hass, entry, dir.0.clone(), names, running.0.clone());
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
        running,
        dir,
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
    let (own, _) = bridge.enter(Who::any(1));
    let (other, _) = bridge.enter(Who::any(2));
    same(
        &bridge.database(true)["accessories"],
        &v["accessories"],
        "start",
    );
    bridge.count();
    assert_eq!(bridge.host.lock().hash.as_deref(), v["hash"].as_str());
    // To those that only come later, too.
    let accessories = sorted(&v["accessories"]).into_iter();
    let asked = accessories.flat_map(|(aid, accessory)| {
        let services = accessory["services"].as_array().unwrap().iter();
        let last = services.map(|s| s["characteristics"].as_array().unwrap().len() as u64 + 1);
        let last = 60 + last.sum::<u64>();
        (1..last).map(move |iid| json!({"aid": aid, "iid": iid, "ev": true}))
    });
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

#[tokio::test(start_paused = true)]
async fn what_moves_blows_and_guards_is_served_as_by_home_assistant() {
    replay(include_str!("vectors/rig.json")).await;
}

#[tokio::test(start_paused = true)]
async fn what_heats_and_cools_is_served_as_by_home_assistant() {
    replay(include_str!("vectors/climate.json")).await;
    replay(include_str!("vectors/climate_us.json")).await;
}

#[tokio::test(start_paused = true)]
async fn televisions_players_and_doorbells_are_served_as_by_home_assistant() {
    replay(include_str!("vectors/media.json")).await;
}

/// What one request does starts before the next one is looked at.
#[tokio::test(start_paused = true)]
async fn requests_are_acted_on_in_their_order() {
    let run = start(include_str!("vectors/media.json"));
    // Those after the television is gone, which it isn't here: Play/Pause and
    // Mute, and then an arrow.
    let steps = run.v["steps"].as_array().unwrap();
    let writes: Vec<_> = steps.iter().filter_map(|s| s.get("write")).collect();
    let (own, _) = run.bridge.enter(Who::any(1));
    let mut events = run.hass.bus().subscribe();
    // Nothing else gets a turn between these.
    for sent in &writes[writes.len() - 2..] {
        assert_eq!(run.bridge.write(own, sent), Ok(None));
    }
    let mut seen = Vec::new();
    while let Ok(event) = events.try_recv() {
        seen.push(match &event.kind {
            EventKind::Custom { name, .. } => name.to_string(),
            EventKind::CallService { service, .. } => service.to_string(),
            other => panic!("{other:?}"),
        });
    }
    let changed = "homekit_state_change";
    let key = "homekit_tv_remote_key_pressed";
    assert_eq!(
        seen,
        [changed, "media_play_pause", changed, "volume_mute", key]
    );
}

/// Home Assistant looks for linked sensors when a bridge starts, not when an
/// accessory is made again.
#[tokio::test(start_paused = true)]
async fn an_accessory_made_again_stays_what_it_was() {
    let run = start(include_str!("vectors/rig.json"));
    let fan = EntityId::parse("fan.linked").unwrap();
    let database = || run.bridge.database(false)["accessories"].clone();
    let before = database();
    let mut without = Registries {
        entities: run.registries.entities.clone(),
        devices: run.registries.devices.clone(),
        ..Registries::default()
    };
    without
        .entities
        .retain(|e| !e.entity_id.starts_with("sensor."));
    run.bridge.renew(&fan, &without, &domain_of);
    same(&database(), &before, "made again");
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

    /// What the bridge that was stopped had announced isn't of the next.
    fn hush(&self) {
        while self.group.try_recv_from(&mut [0; 2000]).is_ok() {}
    }

    async fn until(&self, is: impl Fn() -> bool) {
        let seen = async {
            while !is() {
                tokio::time::sleep(Duration::from_millis(5)).await;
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
        assert!(message.starts_with(&format!("To set up Test:{} ", self.port)));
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

/// A session whose bytes the test sends itself.
struct Line {
    stream: TcpStream,
    from: Half,
    to: Half,
    sealed: Vec<u8>,
    parser: Parser,
}

impl Line {
    async fn new(home: &Home, pairing: &Pairing) -> Self {
        let mut stream = TcpStream::connect(("127.0.0.1", home.port)).await.unwrap();
        let mut parser = Parser::default();
        let (verify, first) = Verify::start().unwrap();
        let reply = step(&mut stream, &mut parser, &first).await;
        let (last, keys) = verify.answer(&reply, pairing).unwrap();
        Verify::done(&step(&mut stream, &mut parser, &last).await).unwrap();
        Self {
            stream,
            from: Half::new(&keys.to_controller).unwrap(),
            to: Half::new(&keys.to_accessory).unwrap(),
            sealed: Vec::new(),
            parser,
        }
    }

    async fn send(&mut self, bytes: &[u8]) {
        let sealed = self.to.seal(bytes).unwrap();
        // It may be closed already.
        let _ = self.stream.write_all(&sealed).await;
    }

    /// The next answer's status and body, or `None` at the end.
    async fn read(&mut self) -> Option<(u16, Vec<u8>)> {
        loop {
            if let Some(answer) = self.parser.next().unwrap() {
                return Some((answer.status(), answer.body));
            }
            let read = self.stream.read_buf(&mut self.sealed);
            let read = tokio::time::timeout(TIME, read).await.unwrap();
            if read.unwrap_or(0) == 0 {
                return None;
            }
            let into = &mut self.parser.buffer;
            self.from.open(&mut self.sealed, into).unwrap();
        }
    }
}

async fn step(stream: &mut TcpStream, parser: &mut Parser, body: &[u8]) -> Vec<u8> {
    let body = Some(("application/pairing+tlv8", body));
    let sent = request("POST", "/pair-verify", "it", body);
    stream.write_all(&sent).await.unwrap();
    loop {
        if let Some(answer) = parser.next().unwrap() {
            return answer.body;
        }
        assert!(stream.read_buf(&mut parser.buffer).await.unwrap() > 0);
    }
}

/// "Identify" is a characteristic that every accessory has, and that can be
/// written.
#[tokio::test(start_paused = true)]
async fn to_identify_does_nothing_in_the_house() {
    for text in [
        include_str!("vectors/house.json"),
        include_str!("vectors/gate.json"),
    ] {
        let mut run = start(text);
        let (from, _) = run.bridge.enter(Who::any(1));
        let mut events = run.hass.bus().subscribe();
        let mut all = 0;
        for a in run.bridge.database(false)["accessories"]
            .as_array()
            .unwrap()
        {
            let about = &a["services"][0];
            assert_eq!(about["type"], "3E");
            let about = about["characteristics"].as_array().unwrap();
            let identify = about.iter().find(|c| c["type"] == "14").unwrap();
            for value in [json!(true), json!(false), json!(1)] {
                let write = json!({"aid": a["aid"], "iid": identify["iid"], "value": value});
                let write = json!({"characteristics": [write]});
                assert_eq!(run.bridge.write(from, &write), Ok(None));
            }
            all += 1;
        }
        assert!(all > 0);
        while let Some(due) = run.bridge.next_due() {
            tokio::time::advance(due - Instant::now()).await;
            run.bridge.run_due();
        }
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
        assert!(events.try_recv().is_err());
        assert!(run.changes.try_recv().is_none());
    }
}

#[tokio::test]
async fn a_pairing_that_cannot_be_kept_is_refused() {
    let run = start(include_str!("vectors/gate.json"));
    let bridge = &run.bridge;
    let add = |n: u8| {
        move |host: &mut host::Host| {
            let id = [b'0' + n; 32];
            Ok((b"done".to_vec(), Some(host.and(&id, &[n; 32], 1)?)))
        }
    };
    assert_eq!(bridge.pair(2, add(1)).await.unwrap(), b"done");
    let known = bridge.host.lock().controllers[0].who();
    let (id, _) = bridge.enter(known);
    assert!(bridge.welcome(id));

    // The file can't be replaced.
    let file = run.dir.0.join(".storage/homekit.bridge.state");
    let kept = std::fs::read(&file).unwrap();
    std::fs::remove_file(&file).unwrap();
    std::fs::create_dir(&file).unwrap();
    let refused = host::refuse(2, tlv::ERROR_UNKNOWN);
    assert_eq!(bridge.pair(2, add(2)).await.unwrap(), refused);
    let none = |_: &mut host::Host| Ok((b"done".to_vec(), Some(Vec::new())));
    assert_eq!(bridge.pair(2, none).await.unwrap(), refused);
    // It is as the controllers were told.
    assert_eq!(bridge.host.lock().controllers.len(), 1);
    assert!(bridge.welcome(id));

    // Stopped, it doesn't write over what comes after it.
    std::fs::remove_dir(&file).unwrap();
    drop(run.running);
    bridge.save().await.unwrap();
    assert_eq!(bridge.pair(2, add(2)).await.unwrap(), refused);
    assert!(!file.exists() && !kept.is_empty());
}

#[tokio::test]
async fn a_session_takes_only_so_much() {
    let run = start(include_str!("vectors/gate.json"));
    let (id, _) = run.bridge.enter(Who::any(1));
    let prepare = |pid: u32| run.bridge.prepare(id, &json!({"ttl": 60_000, "pid": pid}));
    let taken = (0..100).filter(|pid| prepare(*pid)["status"] == 0).count();
    assert_eq!(taken, 16);
    let asked = |aid: u32| (0..1000).map(move |iid| json!({"aid": aid, "iid": iid, "ev": true}));
    for aid in 0..20 {
        let asked = json!({"characteristics": asked(aid).collect::<Value>()});
        assert_eq!(run.bridge.write(id, &asked), Ok(None));
    }
    assert_eq!(run.bridge.subscriptions(id), 8192);
}

/// Apple Home forgets what a bridge leaves out.
#[tokio::test]
async fn with_too_many_entities_the_known_ones_stay() {
    let dir = Dir::new();
    let hass = Hass::new();
    let known: Vec<_> = (0..60).map(|n| format!("switch.z{n:03}")).collect();
    let allocations: Map<String, Value> = known
        .iter()
        .enumerate()
        .map(|(n, id)| (id.clone(), json!(1000 + n)))
        .collect();
    let aids = json!({"version": 1, "minor_version": 1, "key": "homekit.bridge.aids",
                      "data": {"allocations": allocations}});
    let file = dir.0.join(".storage/homekit.bridge.aids");
    std::fs::write(file, aids.to_string()).unwrap();
    let new = (0..200).map(|n| format!("switch.a{n:03}"));
    for id in known.iter().cloned().chain(new) {
        set(&hass, &json!([id, "off", {}]));
    }
    let entry = json!({"entry_id": "bridge", "title": "", "data": {"name": "Test"},
                       "options": {"filter": {"include_domains": ["switch"]}}});
    let running = Arc::new(AtomicBool::new(true));
    let entry = entry.as_object().unwrap();
    let bridge = load(&hass, entry, dir.0.clone(), names, running);
    let states = hass.subscribe_state_changes().snapshot;
    bridge.build(&states, &Registries::default(), &domain_of);
    let all = bridge.database(false);
    let all: Vec<_> = all["accessories"].as_array().unwrap().iter().collect();
    assert_eq!(all.len(), 150);
    for n in 0..60 {
        assert!(all.iter().any(|a| a["aid"] == 1000 + n), "{n}");
    }
    // They are served in the order they always are.
    assert_eq!(all[149]["aid"], 1059);
}

/// `FILTER_SCHEMA`, and an entry whose filter it refuses: what was to be left
/// out isn't served.
#[tokio::test]
async fn a_filter_is_valid_or_nothing_is_served() {
    let vectors: Value = serde_json::from_str(include_str!("vectors/flow.json")).unwrap();
    for of in vectors["filters"].as_array().unwrap() {
        let got = lists(&of[0]).ok().map(|[include, exclude]| {
            json!({
                "include_domains": include.domains, "include_entities": include.entities,
                "include_entity_globs": include.entity_globs,
                "exclude_domains": exclude.domains, "exclude_entities": exclude.entities,
                "exclude_entity_globs": exclude.entity_globs,
            })
        });
        assert_eq!(got.unwrap_or_default(), of[1], "{}", of[0]);
    }
    let home = Home::new().await;
    home.entries.update("bridge", |entry| {
        let row = "0123456789abcdef0123456789abcdef";
        entry["data"]["filter"]["exclude_entities"] = json!([row]);
        true
    });
    // It ends by itself.
    tokio::time::timeout(TIME, home.start())
        .await
        .unwrap()
        .unwrap();
    let state = home.entries.runtime("bridge").unwrap().state;
    assert_eq!(state, EntryState::SetupError);
    assert!(TcpStream::connect(("127.0.0.1", home.port)).await.is_err());
}

/// Both families are listened to on one port, each by its own.
#[tokio::test]
async fn a_bridge_is_there_on_ipv6() {
    if std::net::TcpListener::bind("[::1]:0").is_err() {
        // This machine has none.
        return;
    }
    let home = Home::new().await;
    home.entries.update("bridge", |entry| {
        entry["data"]["ip_address"] = json!(["127.0.0.1", "::1"]);
        true
    });
    let task = home.start();
    home.announced("sf", "1").await;
    let hosts = vec!["::1".to_owned()];
    let mut setup = Setup::start(hosts, home.port, false).await.unwrap();
    let code = home.code().await.unwrap();
    setup.finish(&code).await.unwrap();
    home.announced("sf", "0").await;
    // On the same port for IPv4.
    let (status, _) = ask(home.port, "GET", "/accessories", "").await;
    assert_eq!(status, 401);
    task.abort();
    let _ = task.await;
    let any = super::listen("[::1]:0".parse().unwrap()).unwrap();
    assert!(socket2::SockRef::from(&any).only_v6().unwrap());
}

/// What can't be read isn't left out, which would open the bridge to every
/// network.
#[test]
fn addresses_are_all_used_or_none() {
    let of = |all: Value| super::addresses(&json!({"ip_address": all}), "ip_address");
    let text = |all: Value| {
        let all = of(all).unwrap();
        all.iter().map(|a| a.ip().to_string()).collect::<Vec<_>>()
    };
    assert!(text(json!(null)).is_empty() && text(json!([])).is_empty());
    assert_eq!(text(json!("192.0.2.1")), ["192.0.2.1"]);
    assert_eq!(text(json!(["::", "192.0.2.1"])), ["::", "192.0.2.1"]);
    for bad in [
        "",
        "localhost",
        "fe80::1%no-such-net",
        "192.0.2.1%lo",
        "x%y",
    ] {
        assert!(of(json!(["192.0.2.1", bad])).is_err(), "{bad}");
    }
    assert!(of(json!(5)).is_err());
    // An interface by its number, which every system takes.
    if let Ok(scoped) = of(json!("fe80::1%1")) {
        assert_eq!(scoped, ["[fe80::1%1]:0".parse().unwrap()]);
    }
}

/// `get_accessory`'s types, as the device registry has them.
#[tokio::test]
async fn a_valve_says_which_it_is() {
    for (id, config, model) in [
        ("valve.garden", json!({}), "Valve"),
        ("switch.garden", json!({"type": "valve"}), "ValveSwitch"),
        ("switch.garden", json!({"type": "sprinkler"}), "ValveSwitch"),
        ("switch.garden", json!({}), "Switch"),
    ] {
        let (hass, dir) = (Hass::new(), Dir::new());
        set(&hass, &json!([id, "off", {}]));
        let entry = json!({"entry_id": "bridge", "title": "", "data": {"name": "Test"},
            "options": {"mode": "accessory", "filter": {"include_entities": [id]},
                        "entity_config": {id: config}}});
        let running = Arc::new(AtomicBool::new(true));
        let entry = entry.as_object().unwrap();
        let bridge = load(&hass, entry, dir.0.clone(), names, running);
        let states = hass.subscribe_state_changes().snapshot;
        assert!(bridge.build(&states, &Registries::default(), &domain_of));
        assert_eq!(bridge.model(), model, "{id} {config}");
    }
}

/// Codes can't be guessed at any speed, on however many connections.
#[tokio::test]
async fn a_closed_door_answers_so() {
    let home = Home::new().await;
    let task = home.start();
    home.announced("sf", "1").await;
    let mut refusals = Vec::new();
    for _ in 0..7 {
        let setup = Setup::start(vec!["127.0.0.1".into()], home.port, false).await;
        let refusal = match setup {
            Ok(mut setup) => setup.finish("000-00-000").await.unwrap_err(),
            Err(refusal) => refusal,
        };
        refusals.push(matches!(refusal.kind, Kind::Authentication));
    }
    assert_eq!(refusals, [true, true, true, true, true, false, false]);
    task.abort();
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
    // Who is slow isn't put off by another that fails meanwhile.
    let mut slow = home.setup().await;
    let refusal = home.setup().await.finish(wrong).await.unwrap_err();
    assert!(
        matches!(refusal.kind, Kind::Authentication),
        "{}",
        refusal.why
    );
    let mut late = home.setup().await;
    let mut keys = slow.finish(&code).await.unwrap();
    let refusal = late.finish(&code).await.unwrap_err();
    assert!(matches!(refusal.kind, Kind::Unavailable), "{}", refusal.why);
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

        lamp
    };
    let lamp = tokio::select! {
        lamp = test => lamp,
        () = client.run(&tell) => panic!(),
    };

    // It starts again as it was: the controller is still paired.
    task.abort();
    let _ = task.await;
    home.hush();
    let task = home.start();
    home.announced("sf", "0").await;
    let pairing = Pairing::parse(&keys).unwrap();
    let mut first = Line::new(&home, &pairing).await;
    let mut second = Line::new(&home, &pairing).await;
    let write = json!({"characteristics": [{"aid": lamp.0, "iid": lamp.1, "value": true}]});
    let write = write.to_string();
    let write = request(
        "PUT",
        "/characteristics",
        "it",
        Some(("application/hap+json", write.as_bytes())),
    );
    let mut events = home.hass.bus().subscribe();
    first.send(&write).await;
    assert_eq!(first.read().await.unwrap().0, 204);
    let mut called = || {
        std::iter::from_fn(|| events.try_recv().ok())
            .filter(|e| matches!(e.kind, EventKind::CallService { .. }))
            .count()
    };
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(called(), 1);

    // Once it is removed nothing is done for it, though it was sent along
    // with the removal, or on another connection.
    let id = pairing.controller_id.as_bytes();
    let remove = tlv::encode(&[
        (tlv::STATE, &[1]),
        (tlv::METHOD, &[tlv::REMOVE_PAIRING]),
        (tlv::IDENTIFIER, id),
    ]);
    let remove = request(
        "POST",
        "/pairings",
        "it",
        Some(("application/pairing+tlv8", &remove)),
    );
    first.send(&[remove, write.clone()].concat()).await;
    let gone = first.read().await.unwrap();
    assert_eq!(gone, (200, tlv::encode(&[(tlv::STATE, &[2])])));
    assert_eq!(first.read().await, None);
    second.send(&write).await;
    assert_eq!(second.read().await, None);
    assert_eq!(called(), 0);
    home.announced("sf", "1").await;
    assert!(home.code().await.is_some());
    assert_eq!(home.state()["paired_clients"], json!({}));

    // Unpaired it starts with another code, and goes with its files.
    let (was, at) = (home.state(), home.code().await);
    task.abort();
    let _ = task.await;
    assert_eq!(home.code().await, None);
    home.hush();
    let task = home.start();
    home.announced("sf", "1").await;
    let code = home.code().await;
    assert!(code.is_some() && code != at);
    assert_eq!(home.state(), was);
    task.abort();
    let _ = task.await;
    forget(&home.entries, "bridge").await;
    let left = std::fs::read_dir(home.dir.0.join(".storage")).unwrap();
    let left = left.map(|f| f.unwrap().file_name().into_string().unwrap());
    let left: Vec<_> = left.filter(|f| f.starts_with("homekit.")).collect();
    assert!(left.is_empty(), "{left:?}");
}

/// The actions, against Home Assistant's (`homekit_actions.py`).
#[tokio::test]
async fn the_actions_do_as_in_home_assistant() {
    let vectors: Value = serde_json::from_str(include_str!("vectors/actions.json")).unwrap();
    for (mode, run) in vectors["runs"].as_object().unwrap() {
        let home = Home::new().await;
        for (id, state) in vectors["states"].as_object().unwrap() {
            set(&home.hass, &json!([id, state, {}]));
        }
        home.entries.update("bridge", |entry| {
            entry["data"].as_object_mut().unwrap().remove("filter");
            entry["data"].as_object_mut().unwrap().remove("mode");
            entry["options"] = run["entry"]["options"].clone();
            true
        });
        let other = home.registry.get_or_create_device(ha_registry::DeviceInfo {
            config_entry_id: "hue".into(),
            identifiers: vec![json!(["hue", "x"])],
            connections: vec![json!(["mac", "11:22:33:44:55:66"])],
            ..Default::default()
        });
        let _task = home.start();
        home.announced("sf", "1").await;
        home.until(|| home.shared.bridges.lock().len() == 1).await;
        let bridge = home.shared.bridges.lock()[0].bridge.clone();
        let own = home.registry.snapshot();
        let own = own.devices.iter().find(|d| d.identifiers[0][0] == DOMAIN);
        let ids = json!({"bridge": own.unwrap().id, "other": other.id});
        let first = bridge.host.lock().version;
        let now = || {
            let host = bridge.host.lock();
            json!([bridge.entities(), host.version - first, host.paired()])
        };
        let shown = || home.hass.notifications().list()[0]["message"].clone();
        for step in run["steps"].as_array().unwrap() {
            if step["pair"] == true {
                let mut setup = home.setup().await;
                let code = home.code().await.unwrap();
                setup.finish(&code).await.unwrap();
                home.until(|| shown().is_null()).await;
                continue;
            }
            let mut data = step["data"].clone();
            match &mut data["device_id"] {
                Value::Array(all) => {
                    for id in all {
                        let known = id.as_str().and_then(|id| ids.get(id));
                        *id = known.unwrap_or(id).clone();
                    }
                }
                Value::String(id) => *id = ids[&*id].as_str().unwrap().to_owned(),
                _ => _ = data.as_object_mut().unwrap().remove("device_id"),
            }
            let gone = step["gone"].as_str().map(|id| EntityId::parse(id).unwrap());
            if let Some(id) = gone.as_ref().filter(|_| mode == "accessory") {
                home.hass.remove_state(id);
            }
            let (mut told, before) = (vec![now()], shown());
            let service = step["call"].as_str().unwrap();
            let data = data.as_object().unwrap().clone();
            let call = home
                .hass
                .call_service(DOMAIN, service, data, None, false, None);
            tokio::pin!(call);
            let answer = loop {
                let answer = tokio::select! {
                    answer = &mut call => Some(answer),
                    () = tokio::time::sleep(Duration::from_millis(5)) => None,
                };
                // What is served changes just before the version does.
                let (seen, last) = (now(), &told[told.len() - 1]);
                if (&seen[1], &seen[2]) != (&last[1], &last[2]) {
                    told.push(seen);
                    if let Some(id) = &gone {
                        home.hass.remove_state(id);
                    }
                }
                if let Some(answer) = answer {
                    break answer;
                }
            };
            let error = answer.err().map(|e| match e {
                ha_core::ServiceError::Invalid(why) => json!(["MultipleInvalid", why]),
                e => json!([
                    "HomeAssistantError",
                    e.to_string().replace(&other.id, "other")
                ]),
            });
            let (error, wanted) = (error.unwrap_or_default(), &step["error"]);
            if step["data"]["entity_id"] == "nonsense" {
                // hars words this one its own way, in every action.
                assert_eq!(error[0], wanted[0]);
            } else {
                assert_eq!(error, *wanted, "{step:#}");
            }
            let mut all = vec![told[0].clone()];
            all.extend(step["told"].as_array().unwrap().iter().cloned());
            all.dedup();
            assert_eq!(told, all, "{step:#}");
            for waited in step["slept"].as_array().unwrap() {
                assert_eq!(*waited, super::actions::PAUSE.as_secs());
            }
            if step["shown"] == 1 {
                home.until(|| !shown().is_null() && shown() != before).await;
            } else {
                assert_eq!(shown(), before, "{step:#}");
            }
        }
    }
}

/// It is for admins, and does nothing without `homekit` in the YAML.
#[tokio::test]
async fn a_reload_starts_the_bridges_anew() {
    let home = Home::new().await;
    let endpoints = crate::Endpoints {
        homekit: home.shared.clone(),
        ..Default::default()
    };
    let status = Status::new(home.entries.clone(), "bridge");
    let entry = home.entries.get("bridge").unwrap();
    let running = crate::Running::start("bridge", status, |status| {
        spawn(&home.components, entry, &home.shared, status)
    });
    let flows = crate::flow::Manager::new(
        &home.hass,
        home.entries.clone(),
        home.components.clone(),
        endpoints,
        vec![running],
        None,
    )
    .unwrap();
    let there = Arc::new(parking_lot::Mutex::new(Ok(false)));
    let yaml = there.clone();
    home.shared.set_reload(super::Reload {
        admin: Box::new(|user| match user {
            "admin" => Some(true),
            "user" => Some(false),
            _ => None,
        }),
        in_yaml: Box::new(move || {
            let there = yaml.lock().clone();
            Box::pin(async move { there })
        }),
        flows: Arc::downgrade(&flows),
    });
    home.until(|| home.shared.bridges.lock().len() == 1).await;
    let bridge = Arc::downgrade(&home.shared.bridges.lock()[0].bridge);
    let call = |user: Option<&str>| {
        let mut context = ha_core::Context::at(home.hass.clock().now());
        context.user_id = user.map(Into::into);
        let data = Map::new();
        home.hass
            .call_service(DOMAIN, "reload", data, None, false, Some(context))
    };
    let why = |e: ha_core::ServiceError| e.to_string();
    assert_eq!(
        call(Some("user")).await.map_err(why).unwrap_err(),
        "Unauthorized"
    );
    assert_eq!(
        call(Some("x")).await.map_err(why).unwrap_err(),
        "UnknownUser"
    );
    call(Some("admin")).await.unwrap();
    assert!(bridge.upgrade().is_some());
    *there.lock() = Err("broken".into());
    assert_eq!(call(None).await.map_err(why).unwrap_err(), "broken");
    *there.lock() = Ok(true);
    call(None).await.unwrap();
    let running = || home.shared.bridges.lock().len() == 1;
    home.until(running).await;
    assert!(bridge.upgrade().is_none());

    // Whoever called goes away: they start all the same.
    let of = || home.shared.bridges.lock()[0].bridge.clone();
    let before = Arc::downgrade(&of());
    assert!(call(None).now_or_never().is_none());
    home.until(|| before.upgrade().is_none()).await;
    home.until(running).await;

    // A reset under way ends first.
    let bridge = of();
    let count = || bridge.entities().len();
    assert_eq!(count(), 2);
    let data = json!({"entity_id": "switch.lamp"});
    let data = data.as_object().unwrap().clone();
    let reset = home
        .hass
        .call_service(DOMAIN, "reset_accessory", data, None, false, None);
    let reload = async {
        home.until(|| count() == 1).await;
        call(None).await.unwrap();
        assert_eq!(count(), 2);
    };
    let (reset, ()) = tokio::join!(reset, reload);
    reset.unwrap();
    home.until(running).await;
    assert!(!Arc::ptr_eq(&of(), &bridge));

    // Also one that begins while the reload waits for its turn, of a bridge
    // that wasn't there yet when it was asked for.
    let bridge = of();
    let count = || bridge.entities().len();
    let held = flows.hold_lifecycle().await;
    let hidden = std::mem::take(&mut *home.shared.bridges.lock());
    let mut reload = Box::pin(flows.reload("bridge"));
    assert!(reload.as_mut().now_or_never().is_none());
    *home.shared.bridges.lock() = hidden;
    let reset = async {
        let data = json!({"entity_id": "switch.lamp"});
        let data = data.as_object().unwrap().clone();
        let services = home
            .hass
            .call_service(DOMAIN, "reset_accessory", data, None, false, None);
        services.await.unwrap();
    };
    let go = async {
        home.until(|| count() == 1).await;
        drop(held);
    };
    let reload = async {
        // Two that wait for the same reset both get their turn.
        let second = async {
            home.until(|| count() == 1).await;
            flows.reload("bridge").await;
        };
        tokio::join!(reload, second);
        assert_eq!(count(), 2);
    };
    let all = async { tokio::join!(reset, go, reload) };
    tokio::time::timeout(TIME, all).await.unwrap();
}

/// `_reset_lock`: an accessory that has to be made anew meanwhile waits.
#[tokio::test]
async fn a_reset_holds_back_what_changes_its_shape() {
    let home = Home::new().await;
    let _task = home.start();
    home.until(|| home.shared.bridges.lock().len() == 1).await;
    let bridge = home.shared.bridges.lock()[0].bridge.clone();
    let outlet = || {
        let all = bridge.database(false);
        let all = all["accessories"].as_array().unwrap().iter();
        all.flat_map(|a| a["services"].as_array().unwrap().clone())
            .any(|s| s["type"] == "47")
    };
    let data = json!({"entity_id": "switch.lamp"});
    let data = data.as_object().unwrap().clone();
    let reset = home
        .hass
        .call_service(DOMAIN, "reset_accessory", data, None, false, None);
    let change = async {
        home.until(|| bridge.entities() == ["switch.other"]).await;
        let other = json!(["switch.other", "on", {"device_class": "outlet"}]);
        set(&home.hass, &other);
        while bridge.entities().len() == 1 {
            assert!(!outlet());
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        home.until(outlet).await;
    };
    let (reset, ()) = tokio::join!(reset, change);
    reset.unwrap();

    // One that is gone by then goes from the bridge too.
    let other = EntityId::parse("switch.other").unwrap();
    set(&home.hass, &json!(["switch.other", "on", {}]));
    home.hass.remove_state(&other);
    home.until(|| bridge.entities() == ["switch.lamp"]).await;
}

/// An entity that has another id than when the bridge started, and one that
/// can't be served again for now.
#[tokio::test]
async fn what_is_reset_is_the_same_accessory() {
    let hass = Hass::new();
    let entry = |mode: &str| {
        let entry = json!({"entry_id": "bridge", "title": "", "data": {"name": "Test"},
                           "options": {"mode": mode, "filter": {}}});
        entry.as_object().unwrap().clone()
    };
    let start = |mode: &str, registries: &Registries| {
        let running = Arc::new(AtomicBool::new(true));
        let dir = Dir::new();
        let bridge = load(&hass, &entry(mode), dir.0.clone(), names, running);
        let states = hass.subscribe_state_changes().snapshot;
        bridge.build(&states, registries, &domain_of);
        (bridge, dir)
    };
    let row = |id: &str| Registries {
        entities: vec![Arc::new(ha_registry::Entity {
            entity_id: id.into(),
            platform: "hue".into(),
            unique_id: Some("x".into()),
            ..Default::default()
        })],
        ..Default::default()
    };
    set(&hass, &json!(["light.old", "on", {}]));
    let (bridge, _dir) = start("bridge", &row("light.old"));
    let aid = |bridge: &Bridge| bridge.database(false)["accessories"][1]["aid"].clone();
    let before = aid(&bridge);
    let (old, new) = ("light.old", "light.new");
    let (old, new) = (EntityId::parse(old).unwrap(), EntityId::parse(new).unwrap());
    hass.remove_state(&old);
    set(&hass, &json!(["light.new", "on", {}]));
    let now = row("light.new");
    let gone = bridge.take_out(std::slice::from_ref(&new), &now);
    assert!(bridge.entities().is_empty());
    bridge.put_back(gone, &now, &domain_of);
    assert_eq!(bridge.entities(), ["light.new"]);
    assert_eq!(aid(&bridge), before);

    // One whose id is another's meanwhile isn't served twice.
    let rows = |of: [&str; 2]| Registries {
        entities: ["x", "y"]
            .into_iter()
            .zip(of)
            .flat_map(|(unique, id)| {
                let mut row = (*row(id).entities[0]).clone();
                row.unique_id = Some(unique.into());
                [Arc::new(row)]
            })
            .collect(),
        ..Default::default()
    };
    set(&hass, &json!(["light.b", "on", {}]));
    let (bridge, _dir) = start("bridge", &rows(["light.new", "light.b"]));
    let gone = bridge.take_out(std::slice::from_ref(&new), &rows(["light.new", "light.b"]));
    bridge.put_back(gone, &rows(["light.c", "light.new"]), &domain_of);
    assert_eq!(bridge.entities(), ["light.b"]);
    hass.remove_state(&EntityId::parse("light.b").unwrap());

    hass.remove_state(&new);
    let cover = EntityId::parse("cover.gate").unwrap();
    let there = json!(["cover.gate", "open", {"supported_features": 3}]);
    set(&hass, &there);
    let (bridge, _dir) = start("accessory", &Registries::default());
    let whole = bridge.database(false);
    set(&hass, &json!(["cover.gate", "unavailable", {}]));
    bridge.renew(&cover, &Registries::default(), &domain_of);
    assert_eq!(bridge.database(false), whole);
    set(&hass, &there);
    bridge.renew(&cover, &Registries::default(), &domain_of);
    assert_eq!(bridge.database(false), whole);
}

/// One that couldn't be written down leaves nothing behind.
#[tokio::test]
async fn an_unpairing_that_fails_shows_no_code_later() {
    let home = Home::new().await;
    let _task = home.start();
    home.until(|| home.shared.bridges.lock().len() == 1).await;
    let bridge = home.shared.bridges.lock()[0].bridge.clone();
    home.announced("sf", "1").await;
    let (there, away) = (home.dir.0.join(".storage"), home.dir.0.join("away"));
    std::fs::rename(&there, &away).unwrap();
    std::fs::write(&there, "").unwrap();
    assert!(!bridge.unpair().await);
    let own = home.registry.snapshot().devices[0].id.clone();
    let data = json!({"device_id": own}).as_object().unwrap().clone();
    let call = home
        .hass
        .call_service(DOMAIN, "unpair", data, None, false, None);
    assert!(call.now_or_never().is_none());
    tokio::task::yield_now().await;
    let left = &bridge.show_again;
    home.until(|| !left.load(std::sync::atomic::Ordering::Relaxed))
        .await;
    std::fs::remove_file(&there).unwrap();
    std::fs::rename(&away, &there).unwrap();
    let code = home.code().await.unwrap();
    home.setup().await.finish(&code).await.unwrap();
    home.announced("sf", "0").await;
    home.until(|| home.hass.notifications().list() == json!([]))
        .await;
}

/// Several that wait for an entry's first attempt all get their turn, one
/// after the other.
#[tokio::test]
async fn those_that_wait_for_a_setup_take_turns() {
    let home = Home::new().await;
    let status = Status::new(home.entries.clone(), "bridge");
    let (end, ended) = tokio::sync::oneshot::channel::<()>();
    let running = crate::Running::start("bridge", status, |status| {
        tokio::spawn(async move {
            let _ = ended.await;
            status.set(EntryState::Loaded, None);
            std::future::pending().await
        })
    });
    let endpoints = crate::Endpoints {
        homekit: home.shared.clone(),
        ..Default::default()
    };
    let setup = running.setup.clone();
    let flows = crate::flow::Manager::new(
        &home.hass,
        home.entries.clone(),
        home.components.clone(),
        endpoints,
        vec![running],
        None,
    )
    .unwrap();
    assert!(setup.try_lock().is_err());
    let ends = async {
        tokio::task::yield_now().await;
        end.send(()).unwrap();
    };
    let all = async {
        tokio::join!(
            flows.reload("bridge"),
            flows.reload("bridge"),
            flows.remove_entry("bridge"),
            ends
        )
    };
    let (.., removed, ()) = tokio::time::timeout(TIME, all).await.unwrap();
    assert!(removed.is_some());
    assert!(home.entries.get("bridge").is_none());
}
