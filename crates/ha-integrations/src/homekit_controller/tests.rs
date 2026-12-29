//! The integration against an accessory on 127.0.0.1, checked against what
//! Home Assistant 2026.6.1 made of the same database, pushes and service
//! calls: the vectors in `vectors/` come from `scripts/vectors/homekit.py`,
//! and their accessories from Home Assistant's own tests (Apache-2.0).

use super::*;
use crate::config_entries::{ConfigEntries, EntryState};
use crate::hap::accessory::Accessory;
use ha_core::{EntityId, Hass, ServiceError};
use ha_registry::{EntityPatch, Registry};
use serde_json::json;
use std::collections::BTreeMap;
use std::time::Duration;

const PAIRING: &str = "00:00:00:00:00:00";

struct Bench {
    hass: Hass,
    registry: Arc<Registry>,
    entries: Arc<ConfigEntries>,
    components: Arc<Components>,
    entry: Map<String, Value>,
    shared: Shared,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl Drop for Bench {
    fn drop(&mut self) {
        if let Some(task) = &self.task {
            task.abort();
        }
    }
}

async fn until(what: &str, done: impl Fn() -> bool) {
    for _ in 0..1000 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("not in time: {what}");
}

impl Bench {
    fn new(accessory: &Accessory) -> Self {
        let hass = Hass::new();
        let registry = Registry::in_memory(&hass, Default::default());
        let entry = json!({
            "entry_id": "entry", "domain": DOMAIN, "title": "Test", "version": 1,
            "minor_version": 1, "unique_id": null, "data": accessory.entry(),
        });
        let entry = entry.as_object().unwrap().clone();
        let entries = ConfigEntries::in_memory(&hass, vec![entry.clone()]);
        let profiles = crate::light::Profiles::default();
        let components = Components::new(&hass, registry.clone(), profiles);
        Self {
            hass,
            registry,
            entries,
            components,
            entry,
            // Nobody answers there.
            shared: Shared::at("127.0.0.1:9".parse().unwrap(), Duration::ZERO),
            task: None,
        }
    }

    fn run(&mut self) {
        let status = Status::new(self.entries.clone(), "entry");
        self.task = Some(spawn(
            &self.components,
            self.entry.clone(),
            &self.shared,
            status,
        ));
    }

    async fn stop(&mut self) {
        let task = self.task.take().unwrap();
        task.abort();
        let _ = task.await;
    }

    fn state(&self) -> EntryState {
        let runtime = self.entries.runtime("entry");
        runtime.map_or(EntryState::NotLoaded, |r| r.state)
    }

    async fn loaded(accessory: &Accessory) -> Self {
        let mut bench = Self::new(accessory);
        bench.run();
        bench.wait(EntryState::Loaded).await;
        bench
    }

    async fn wait(&self, state: EntryState) {
        until(&format!("{state:?}"), || self.state() == state).await;
    }

    fn states(&self) -> BTreeMap<String, Value> {
        let all = self.hass.states().all().into_iter();
        let one = |s: Arc<ha_core::State>| {
            let state = json!({"state": s.state.as_str(), "attributes": s.attributes});
            (s.entity_id.to_string(), state)
        };
        all.map(one).collect()
    }

    fn shown(&self, id: &str) -> String {
        let state = self.hass.states().get(&EntityId::parse(id).unwrap());
        state.map_or("none".into(), |s| s.state.to_string())
    }

    async fn call(&self, domain: &str, service: &str, data: Value) -> Result<(), ServiceError> {
        let data = data.as_object().unwrap().clone();
        let done = self
            .hass
            .call_service(domain, service, data, None, false, None);
        done.await.map(|_| ())
    }
}

/// Numbers are equal as Python's are, and floats that went through other
/// arithmetic to their last digits. A time is any.
fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(a), Value::Number(b)) => {
            a.is_f64() == b.is_f64()
                && (a.as_f64().unwrap() - b.as_f64().unwrap()).abs()
                    <= 1e-9 * b.as_f64().unwrap().abs()
        }
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same(a, b))
        }
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len() && a.iter().all(|(k, a)| b.get(k).is_some_and(|b| same(a, b)))
        }
        (Value::String(a), Value::String(b)) if b == "<time>" => a.starts_with("20"),
        (a, b) => a == b,
    }
}

fn map(v: &Value) -> BTreeMap<String, Value> {
    let all = v.as_object().unwrap().iter();
    all.map(|(k, v)| (k.clone(), v.clone())).collect()
}

fn compare(
    at: &str,
    now: &BTreeMap<String, Value>,
    expected: &BTreeMap<String, Value>,
    bad: &mut Vec<String>,
) {
    let ids: std::collections::BTreeSet<&String> = now.keys().chain(expected.keys()).collect();
    for id in ids {
        match (now.get(id), expected.get(id)) {
            (Some(now), Some(expected)) if same(now, expected) => {}
            (now, expected) => bad.push(format!("{at}: {id}:\n  is {now:?}\n  not {expected:?}")),
        }
    }
}

/// The registry's rows as the vectors have them.
fn rows(bench: &Bench, v: &Value, bad: &mut Vec<String>) {
    let snapshot = bench.registry.snapshot();
    let device = |id: Option<&str>| {
        let mut all = snapshot.devices.iter();
        let found = all.find(|d| Some(d.id.as_str()) == id);
        found.map_or(Value::Null, |d| d.identifiers[0][1].clone())
    };
    let now = snapshot.entities.iter().map(|e| {
        let row = serde_json::to_value(e).unwrap();
        let mut row = row.as_object().unwrap().clone();
        row.insert("device".into(), device(e.device_id.as_deref()));
        (e.entity_id.to_string(), row)
    });
    let expected: BTreeMap<String, Value> = v["entities"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| (e["entity_id"].as_str().unwrap().to_owned(), e.clone()))
        .collect();
    let now = now.map(|(id, mut row)| {
        if let Some(expected) = expected.get(&id) {
            row.retain(|k, _| expected.get(k).is_some());
        }
        (id, Value::Object(row))
    });
    compare("entities", &now.collect(), &expected, bad);
    let now = snapshot.devices.iter().map(|d| {
        let id = d.identifiers[0][1].as_str().unwrap().to_owned();
        let row = json!({
            "identifiers": d.identifiers, "manufacturer": d.manufacturer, "model": d.model,
            "name": d.name, "sw_version": d.sw_version, "hw_version": d.hw_version,
            "serial_number": d.serial_number, "via": device(d.via_device_id.as_deref()),
        });
        (id, row)
    });
    let expected = v["devices"].as_array().unwrap().iter().map(|d| {
        let id = d["identifiers"][0][1].as_str().unwrap().to_owned();
        (id, d.clone())
    });
    compare("devices", &now.collect(), &expected.collect(), bad);
}

/// What the rows can do, which is as it was but for what `changed`.
fn capabilities(at: &str, bench: &Bench, v: &Value, changed: &Value, bad: &mut Vec<String>) {
    let snapshot = bench.registry.snapshot();
    let now = snapshot.entities.iter();
    let now = now.map(|e| (e.entity_id.to_string(), json!(e.capabilities)));
    let rows = v["entities"].as_array().unwrap().iter();
    let expected = rows.map(|e| {
        let id = e["entity_id"].as_str().unwrap();
        let now = changed.get(id).unwrap_or(&e["capabilities"]);
        (id.to_owned(), now.clone())
    });
    compare(at, &now.collect(), &expected.collect(), bad);
}

/// Waits for the states to be these, a moment.
async fn settled(
    at: &str,
    bench: &Bench,
    expected: &BTreeMap<String, Value>,
    bad: &mut Vec<String>,
) {
    for _ in 0..40 {
        let mut wrong = Vec::new();
        compare(at, &bench.states(), expected, &mut wrong);
        if wrong.is_empty() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    compare(at, &bench.states(), expected, bad);
}

/// Everything Home Assistant did with an accessory, done again.
async fn replay(v: &Value) -> Vec<String> {
    let mut bad = Vec::new();
    let accessory = Accessory::start(PAIRING, &v["accessories"]).await;
    let bench = Bench::loaded(&accessory).await;
    let mut expected = map(&v["states"]);
    settled("set up", &bench, &expected, &mut bad).await;
    rows(&bench, v, &mut bad);
    let mut expected_now = |new: &Value| {
        expected.extend(map(new));
        expected.clone()
    };
    let pushes = v["pushes"].as_array().unwrap();
    // Home Assistant is told of all there is, hars of what it shows.
    let shows = |p: &&Value| !p["states"].as_object().unwrap().is_empty();
    let ids = pushes.iter().filter(shows).map(|p| &p["push"]);
    let ids: Vec<_> = ids
        .map(|p| (p[0].as_u64().unwrap(), p[1].as_u64().unwrap()))
        .collect();
    until("subscribed", || {
        let told = accessory.subscribed();
        ids.iter().all(|id| told.contains(id))
    })
    .await;
    for push in pushes {
        let p = &push["push"];
        let said = match p.get(3) {
            Some(status) => json!({"aid": p[0], "iid": p[1], "status": status}),
            None => json!({"aid": p[0], "iid": p[1], "value": p[2]}),
        };
        let id = (p[0].as_u64().unwrap(), p[1].as_u64().unwrap());
        if !accessory.subscribed().contains(&id) {
            continue;
        }
        accessory.tell(said);
        let expected = expected_now(&push["states"]);
        settled(&format!("push {p}"), &bench, &expected, &mut bad).await;
        if bad.len() > 20 {
            return bad;
        }
    }
    capabilities("after the pushes", &bench, v, &v["changed"][0], &mut bad);
    accessory.take();
    for step in v["calls"].as_array().unwrap() {
        let call = &step["call"];
        let (domain, service) = (call[0].as_str().unwrap(), call[1].as_str().unwrap());
        let done = bench.call(domain, service, call[2].clone()).await;
        if done.is_err() != !step["error"].is_null() {
            bad.push(format!("{call}: {done:?}"));
        }
        let said = match &done {
            Err(ServiceError::Validation(e) | ServiceError::Translated(e)) => json!(e.placeholders),
            _ => Value::Null,
        };
        if !same(&said, &step["placeholders"]) {
            bad.push(format!("{call}: says {said}, not {}", step["placeholders"]));
        }
        let puts = accessory.take().into_iter().map(|(name, sent)| {
            assert_eq!(name, "PUT /characteristics");
            let sent = sent.as_array().unwrap().iter();
            sent.map(|c| json!([c["aid"], c["iid"], c["value"]]))
                .collect()
        });
        let puts = Value::Array(puts.collect());
        if !same(&puts, &step["puts"]) {
            bad.push(format!("{call}: sent {puts}, not {}", step["puts"]));
        }
        let mut expected = expected_now(&step["states"]);
        if domain == "button" {
            let id = call[2]["entity_id"].as_str().unwrap();
            let mut pressed = expected[id].clone();
            pressed["state"] = json!("<time>");
            expected = expected_now(&json!({ id: pressed }));
        }
        settled(&call.to_string(), &bench, &expected, &mut bad).await;
        if bad.len() > 20 {
            break;
        }
    }
    capabilities("after the calls", &bench, v, &v["changed"][1], &mut bad);
    let first = &v["devices"][0]["identifiers"][0];
    let snapshot = bench.registry.snapshot();
    let mut devices = snapshot.devices.iter();
    let device = devices.find(|d| d.identifiers.contains(first)).unwrap();
    for step in v["renames"].as_array().unwrap() {
        let name = ha_registry::DevicePatch {
            name_by_user: Some(step["name"].as_str().map(str::to_owned)),
            ..Default::default()
        };
        let follows = &crate::components::follows;
        let edit = || bench.registry.update_device(&device.id, &name, follows);
        bench.components.registry_edit(edit).unwrap();
        let at = format!("rename {}", step["name"]);
        let expected = expected_now(&step["states"]);
        settled(&at, &bench, &expected, &mut bad).await;
        let rows = bench.registry.snapshot();
        let names = rows.entities.iter();
        let names = names.map(|e| (e.entity_id.to_string(), json!(e.name)));
        compare(&at, &names.collect(), &map(&step["names"]), &mut bad);
    }
    bad
}

macro_rules! accessories {
    ($($name:ident)*) => {
        /// The committed vectors, by name.
        fn vector(name: &str) -> Value {
            let text = match name {
                $(stringify!($name) => include_str!(concat!("vectors/", stringify!($name), ".json")),)*
                _ => panic!("{name}"),
            };
            serde_json::from_str(text).unwrap()
        }

        $(
            #[tokio::test]
            async fn $name() {
                let bad = replay(&vector(stringify!($name))).await;
                assert!(bad.is_empty(), "{}", bad.join("\n"));
            }
        )*
    };
}

accessories! {
    aqara_gateway
    connectsense
    ecobee3
    eve_energy
    haa_fan1
    home_assistant_bridge_basic_cover
    hue_bridge
    koogeek_ls1
    lg_tv
    mss565
    nanoleaf_strip_nl55
    netatmo_home_coach
    schlage_sense
    somfy_venetian_blinds
    vocolinc_flowerbud
}

/// All of Home Assistant's accessories, when `homekit.py --all` made them:
/// `HARS_HOMEKIT_VECTORS` is where.
#[tokio::test]
async fn other_vectors() {
    let Ok(dir) = std::env::var("HARS_HOMEKIT_VECTORS") else {
        return;
    };
    let mut paths: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    paths.sort();
    let mut wrong = 0;
    let all = paths.iter().map(|path| async move {
        let v = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        (path, replay(&v).await)
    });
    for (path, bad) in futures_util::future::join_all(all).await {
        if !bad.is_empty() {
            wrong += 1;
            println!("{}: {}", path.display(), bad.join("\n"));
        }
    }
    assert_eq!(wrong, 0, "of {}", paths.len());
}

/// A plug with a power meter behind a bridge, whose name has its own ways.
fn bridge() -> Value {
    let c = |iid: u64, kind: &str, format: &str, perms: &[&str], value: Value| json!({"iid": iid, "type": kind, "format": format, "perms": perms, "value": value});
    let info = |name: &str| {
        json!({"iid": 1, "type": "3E", "characteristics": [
            c(2, "14", "bool", &["pw"], Value::Null),
            c(3, "23", "string", &["pr"], json!(name)),
            c(4, "20", "string", &["pr"], json!("Maker")),
            c(5, "21", "string", &["pr"], json!("Model")),
        ]})
    };
    json!([
        {"aid": 1, "services": [info("Bridge")]},
        {"aid": 7, "services": [info("Plug"), {"iid": 10, "type": "47", "characteristics": [
            c(11, "25", "bool", &["pr", "pw", "ev"], json!(false)),
            c(12, "26", "bool", &["pr", "ev"], json!(true)),
        ]}]},
    ])
}

const ON: (u64, u64) = (7, 11);
const PLUG: &str = "switch.plug";

/// Time goes by.
async fn pass(seconds: u64) {
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(seconds)).await;
    tokio::time::resume();
    tokio::time::sleep(Duration::from_millis(30)).await;
}

async fn told(accessory: &Accessory) {
    until("subscribed", || accessory.subscribed().contains(&ON)).await;
}

#[tokio::test]
async fn an_accessory_that_does_not_tell_is_polled() {
    let accessory = Accessory::start(PAIRING, &bridge()).await;
    accessory.behave(|b| b.no_events = true);
    let bench = Bench::loaded(&accessory).await;
    assert_eq!(bench.shown(PLUG), "off");
    tokio::time::sleep(Duration::from_millis(400)).await;
    accessory.take();
    accessory.set(ON, json!(1));
    pass(60).await;
    assert_eq!(bench.shown(PLUG), "off");
    assert!(accessory.take().is_empty());
    pass(10).await;
    until("polled", || bench.shown(PLUG) == "on").await;
    let asked = accessory.take();
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert_eq!(asked[0].0, "GET /characteristics?id=7.11,7.12");
    // Being refused events is no reason to connect again.
    assert_eq!(accessory.connections(), 1);
}

#[tokio::test]
async fn an_accessory_that_is_gone_is_unavailable_until_it_is_back() {
    let accessory = Accessory::start(PAIRING, &bridge()).await;
    let bench = Bench::loaded(&accessory).await;
    told(&accessory).await;
    accessory.turn(false);
    accessory.set(ON, json!(true));
    // The first poll and what it waits for a connection, and the second's.
    for _ in 0..14 {
        pass(10).await;
    }
    assert_eq!(bench.shown(PLUG), "off");
    for _ in 0..7 {
        pass(10).await;
    }
    assert_eq!(bench.shown(PLUG), "unavailable");
    assert_eq!(bench.state(), EntryState::Loaded);
    let gone = bench.call("switch", "turn_on", json!({"entity_id": PLUG}));
    assert!(gone.await.is_ok(), "an unavailable entity is passed over");

    accessory.turn(true);
    accessory.take();
    pass(60).await;
    until("back", || bench.shown(PLUG) != "unavailable").await;
    assert_eq!(accessory.connections(), 2);
    until("subscribed again", || {
        let asked = accessory.asked();
        asked.iter().any(|(name, _)| name == "PUT /characteristics")
    })
    .await;
    pass(60).await;
    until("polled", || bench.shown(PLUG) == "on").await;
    accessory.tell(json!({"aid": 7, "iid": 11, "value": false}));
    until("told", || bench.shown(PLUG) == "off").await;
}

#[tokio::test]
async fn an_accessory_that_forgot_the_pairing_is_not_asked_again() {
    let accessory = Accessory::start(PAIRING, &bridge()).await;
    accessory.behave(|b| b.forgot = true);
    let mut bench = Bench::new(&accessory);
    bench.run();
    bench.wait(EntryState::SetupError).await;
    let why = bench.entries.runtime("entry").unwrap().reason.unwrap();
    assert!(why.contains("refuses the pairing"), "{why}");
    assert!(bench.states().is_empty());
}

#[tokio::test]
async fn an_accessory_that_is_off_is_tried_again() {
    let accessory = Accessory::start(PAIRING, &bridge()).await;
    accessory.turn(false);
    let mut bench = Bench::new(&accessory);
    bench.hass.start();
    bench.run();
    tokio::time::sleep(Duration::from_millis(50)).await;
    for _ in 0..3 {
        pass(10).await;
    }
    bench.wait(EntryState::SetupRetry).await;
    accessory.turn(true);
    pass(10).await;
    bench.wait(EntryState::Loaded).await;
    assert_eq!(bench.shown(PLUG), "off");
}

#[tokio::test]
async fn accessories_on_other_radios_say_so() {
    let accessory = Accessory::start(PAIRING, &bridge()).await;
    for connection in ["BLE", "CoAP"] {
        let mut bench = Bench::new(&accessory);
        bench.entry["data"]["Connection"] = json!(connection);
        assert!(!entry_supported(&bench.entry));
        bench.run();
        bench.wait(EntryState::SetupError).await;
        let why = bench.entries.runtime("entry").unwrap().reason.unwrap();
        assert!(why.contains("over IP only"), "{why}");
        // Nor is it asked to forget anything.
        unpair(&bench.entry).await;
    }
    assert_eq!(accessory.connections(), 0);
    // Entries from before there was a choice.
    let mut entry = Bench::new(&accessory).entry.clone();
    entry["data"].as_object_mut().unwrap().remove("Connection");
    assert!(entry_supported(&entry));
}

#[tokio::test]
async fn what_the_accessory_refuses_is_not_shown() {
    let accessory = Accessory::start(PAIRING, &bridge()).await;
    let bench = Bench::loaded(&accessory).await;
    told(&accessory).await;
    let on = json!({"entity_id": PLUG});
    accessory.behave(|b| _ = b.status.insert(ON, -70402));
    let done = bench.call("switch", "turn_on", on.clone()).await;
    assert!(done.is_ok(), "{done:?}");
    assert_eq!(bench.shown(PLUG), "off");
    accessory.behave(|b| b.status.clear());
    bench.call("switch", "turn_on", on.clone()).await.unwrap();
    assert_eq!(bench.shown(PLUG), "on");
    // One that doesn't answer is an error to whoever asked, and another
    // connection.
    accessory.behave(|b| b.silent = true);
    let asked = bench.call("switch", "turn_off", on);
    let late = async {
        tokio::time::sleep(Duration::from_millis(50)).await;
        pass(31).await;
    };
    let (done, ()) = tokio::join!(asked, late);
    assert!(done.is_err());
    assert_eq!(bench.shown(PLUG), "on");
    accessory.behave(|b| b.silent = false);
    pass(1).await;
    until("connected again", || accessory.connections() == 2).await;
}

#[tokio::test]
async fn rows_follow_the_accessory_and_entities_their_rows() {
    let accessory = Accessory::start(PAIRING, &bridge()).await;
    let mut bench = Bench::new(&accessory);
    let row = |domain: &str, id: &str| {
        let of = EntityPatch {
            config_entry_id: Some(Some("entry".into())),
            ..Default::default()
        };
        let id = format!("{PAIRING}{id}");
        bench
            .registry
            .get_or_create_entity(domain, DOMAIN, &id, None, of)
            .entity_id
            .to_string()
    };
    // Of parts it no longer has, of one it has on a platform that isn't
    // run, and one that is of no scheme.
    let gone = [
        row("switch", "_9_10"),
        row("sensor", "_7_10_99"),
        row("light", "_7_11"),
    ];
    let kept = [
        row("switch", "_7_10_12"),
        row("light", "_7"),
        row("sensor", "_a_b"),
    ];
    // Entities of an entry that isn't set up yet are there without a value.
    for id in &gone {
        let id = EntityId::parse(id).unwrap();
        bench
            .hass
            .set_state(id, "unavailable".to_owned(), Map::new());
    }
    bench.run();
    bench.wait(EntryState::Loaded).await;
    let has = |id: &str| {
        let snapshot = bench.registry.snapshot();
        snapshot.entities.iter().any(|e| e.entity_id == *id)
    };
    assert!(gone.iter().all(|id| !has(id)));
    assert!(gone.iter().all(|id| bench.shown(id) == "none"));
    assert!(kept.iter().all(|id| has(id)));
    let entry = bench.entries.get("entry").unwrap();
    assert_eq!(entry["unique_id"], PAIRING);

    // The device's new name is its entity's, and so is a new id.
    let snapshot = bench.registry.snapshot();
    let device = snapshot
        .devices
        .iter()
        .find(|d| d.name.as_deref() == Some("Plug"));
    let device = device.unwrap().id.clone();
    let states = bench
        .hass
        .states()
        .get(&EntityId::parse(PLUG).unwrap())
        .unwrap();
    assert_eq!(states.attributes["friendly_name"], "Plug");
    bench.components.registry_edit(|| {
        let registry = &bench.registry;
        let name = ha_registry::DevicePatch {
            name_by_user: Some(Some("Kettle".into())),
            ..Default::default()
        };
        registry
            .update_device(&device, &name, &crate::components::follows)
            .unwrap();
        let (to, patch) = ("switch.kettle", EntityPatch::default());
        let follows = &crate::components::follows;
        registry.rename_entity(PLUG, to, &patch, follows).unwrap();
    });
    assert_eq!(bench.shown(PLUG), "none");
    let state = bench
        .hass
        .states()
        .get(&EntityId::parse("switch.kettle").unwrap())
        .unwrap();
    assert_eq!(state.attributes["friendly_name"], "Kettle");
    bench
        .call("switch", "turn_on", json!({"entity_id": "switch.kettle"}))
        .await
        .unwrap();
    assert_eq!(bench.shown("switch.kettle"), "on");

    bench.stop().await;
    assert!(bench.states().is_empty());
    // A disabled entity isn't made.
    let off = EntityPatch {
        disabled_by: Some(Some("user".into())),
        ..Default::default()
    };
    bench.registry.update_entity("switch.kettle", off);
    bench.run();
    bench.wait(EntryState::Loaded).await;
    assert_eq!(bench.shown("switch.kettle"), "none");
}

#[tokio::test]
async fn an_entry_that_goes_leaves_the_accessory_unpaired() {
    let accessory = Accessory::start(PAIRING, &bridge()).await;
    let mut bench = Bench::loaded(&accessory).await;
    bench.stop().await;
    accessory.take();
    unpair(&bench.entry).await;
    let asked = accessory.take();
    assert_eq!(asked, [("POST /pairings".to_owned(), Value::Null)]);
    // One that is gone doesn't hold up the removal for long.
    accessory.turn(false);
    let late = async {
        tokio::time::sleep(Duration::from_millis(50)).await;
        pass(11).await;
    };
    tokio::join!(unpair(&bench.entry), late);
}

fn turn(bench: &Bench, on: bool) -> tokio::task::JoinHandle<Result<(), ServiceError>> {
    let data = json!({"entity_id": PLUG}).as_object().unwrap().clone();
    let service = if on { "turn_on" } else { "turn_off" };
    let hass = bench.hass.clone();
    tokio::spawn(async move {
        let done = hass.call_service("switch", service, data, None, false, None);
        done.await.map(|_| ())
    })
}

#[tokio::test]
async fn news_counts_in_the_order_it_came() {
    let accessory = Accessory::start(PAIRING, &bridge()).await;
    let bench = Bench::loaded(&accessory).await;
    told(&accessory).await;
    // It is turned on just after a poll found it off.
    let on = json!({"aid": 7, "iid": 11, "value": true});
    accessory.behave(|b| b.then = Some(on));
    pass(70).await;
    until("on", || bench.shown(PLUG) == "on").await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(bench.shown(PLUG), "on");
    // And off just after it did as it was told.
    let off = json!({"aid": 7, "iid": 11, "value": false});
    accessory.behave(|b| b.then = Some(off));
    turn(&bench, true).await.unwrap().unwrap();
    until("off", || bench.shown(PLUG) == "off").await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(bench.shown(PLUG), "off");
}

#[tokio::test]
async fn a_call_that_is_given_up_is_not_sent_later() {
    let accessory = Accessory::start(PAIRING, &bridge()).await;
    let bench = Bench::loaded(&accessory).await;
    told(&accessory).await;
    accessory.take();
    accessory.behave(|b| b.hold = true);
    // This one is under way when its caller goes, so it counts.
    let sent = turn(&bench, true);
    until("sent", || accessory.asked().len() == 1).await;
    let queued = turn(&bench, false);
    tokio::time::sleep(Duration::from_millis(30)).await;
    for call in [sent, queued] {
        call.abort();
        assert!(call.await.unwrap_err().is_cancelled());
    }
    accessory.behave(|b| b.hold = false);
    until("on", || bench.shown(PLUG) == "on").await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    let asked = accessory.take();
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert_eq!(bench.shown(PLUG), "on");
}

#[tokio::test]
async fn a_failed_write_is_not_shown() {
    let accessory = Accessory::start(PAIRING, &bridge()).await;
    let bench = Bench::loaded(&accessory).await;
    told(&accessory).await;
    let listed = r#"{"characteristics": [{"aid": 7, "iid": 11, "status": 0}]}"#;
    let silent = r#"{"characteristics": [{"aid": 7, "iid": 11}]}"#;
    for (head, body, fine) in [
        ("HTTP/1.1 500 Error", r#"{"status": -70402}"#, false),
        ("HTTP/1.1 207 Multi-Status", r#"{"status": -70402}"#, false),
        ("HTTP/1.1 207 Multi-Status", silent, false),
        ("HTTP/1.1 400 Bad Request", "", false),
        ("HTTP/1.1 500 Error", "{}", false),
        // Home Assistant doesn't fail the call for these. The accessory
        // lists what went wrong, and what it lists isn't taken as set.
        ("HTTP/1.1 500 Error", listed, true),
        ("HTTP/1.1 500 Error", r#"{"characteristics": []}"#, true),
        ("HTTP/1.1 207 Multi-Status", listed, true),
    ] {
        accessory.behave(|b| b.put = Some((head, body)));
        let done = turn(&bench, true).await.unwrap();
        assert_eq!(done.is_ok(), fine, "{head} {body}: {done:?}");
        assert_eq!(bench.shown(PLUG), "off", "{head} {body}");
    }
    accessory.behave(|b| b.put = None);
    turn(&bench, true).await.unwrap().unwrap();
    assert_eq!(bench.shown(PLUG), "on");
    assert_eq!(accessory.connections(), 1);
}

#[tokio::test]
async fn one_that_never_stops_talking_is_cut_off() {
    use tokio::io::AsyncWriteExt;
    let accessory = Accessory::start(PAIRING, &bridge()).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut data = accessory.entry();
    let port = listener.local_addr().unwrap().port();
    data.insert("AccessoryPort".into(), port.into());
    let keys = Pairing::parse(&data).unwrap();
    let client = Client::new(keys, Arc::new(config_flow::place(&data)));
    let flood = async {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut sent = 0;
        while let Ok(n) = stream.write(&[b'a'; 60_000]).await {
            sent += n;
            assert!(sent < 64 << 20);
        }
    };
    tokio::select! {
        () = flood => {}
        () = client.run(&|_| {}) => {}
        () = tokio::time::sleep(Duration::from_secs(20)) => panic!("still listening"),
    }
}

fn parsed(mut services: Value) -> Vec<crate::hap::model::Accessory> {
    let info = json!({"iid": 1, "type": "3E", "characteristics": []});
    services.as_array_mut().unwrap().insert(0, info);
    let all = json!({"accessories": [{"aid": 1, "services": services}]});
    crate::hap::model::parse(all.to_string().as_bytes()).unwrap()
}

/// A platform stays up when what brought it up goes (`self.platforms`): the
/// low battery makes no binary sensor by itself.
#[test]
fn a_platform_stays_up() {
    let motion = json!({"iid": 10, "type": "85", "characteristics": [
        {"iid": 11, "type": "22", "perms": ["pr", "ev"], "format": "bool"},
    ]});
    let battery = json!({"iid": 20, "type": "96", "characteristics": [
        {"iid": 21, "type": "79", "perms": ["pr", "ev"], "format": "uint8"},
    ]});
    let both = parsed(json!([motion, battery]));
    let battery = parsed(json!([battery]));
    let low = |all, up: &mut _| {
        let plans = plan::plans(PAIRING, all, up).unwrap();
        plans.iter().any(|p| p.unique_id.ends_with("_1_20"))
    };
    assert!(!low(&battery, &mut Vec::new()));
    let mut up = Vec::new();
    assert!(low(&both, &mut up));
    assert!(low(&battery, &mut up));
}

/// Who wants a poll while one runs has it with that one.
#[tokio::test]
async fn polls_do_not_queue() {
    let switch = json!([
        {"iid": 1, "type": "3E", "characteristics": []},
        {"iid": 2, "type": "49", "characteristics": [
            {"iid": 3, "type": "25", "perms": ["pr", "pw"], "format": "bool", "value": 1},
        ]},
    ]);
    let all = json!([{"aid": 1, "services": switch}]);
    let accessory = Accessory::start(PAIRING, &all).await;
    let bench = Bench::new(&accessory);
    let data = accessory.entry();
    let keys = Pairing::parse(&data).unwrap();
    let client = Arc::new(Client::new(keys, Arc::new(config_flow::place(&data))));
    let hub = hub::Hub::new(&bench.components, client.clone(), PAIRING);
    let all = crate::hap::model::parse(json!({"accessories": all}).to_string().as_bytes());
    let (all, mut up) = (all.unwrap(), Vec::new());
    let plans = plan::plans(PAIRING, &all, &mut up).unwrap();
    let registry = &bench.registry;
    hub::register(&bench.hass, registry, "entry", PAIRING, &all, &plans, false);
    hub.adopt(vec![1], up, plans, false);
    let tell = |news| hub.news(news);
    let polls = async {
        let poll = || entry::poll(&hub, &client);
        tokio::join!(poll(), poll(), poll());
        assert_eq!(accessory.asked().len(), 1);
        poll().await;
        assert_eq!(accessory.asked().len(), 2);
    };
    tokio::select! {
        () = client.run(&tell) => panic!("it ended"),
        () = polls => {}
    }
}

/// Parts that come and go leave nothing behind, unless a command to one is
/// under way.
#[tokio::test]
async fn what_is_gone_takes_no_room() {
    let accessory = Accessory::start(PAIRING, &json!([])).await;
    let bench = Bench::new(&accessory);
    let data = accessory.entry();
    let keys = crate::hap::verify::Pairing::parse(&data).unwrap();
    let client = crate::hap::client::Client::new(keys, Arc::new(config_flow::place(&data)));
    let hub = hub::Hub::new(&bench.components, Arc::new(client), PAIRING);
    let becomes = |iids: &[u64]| {
        let switch = |i: &u64| {
            json!({"iid": i, "type": "49", "characteristics": [
                {"iid": i + 1, "type": "25", "perms": ["pr", "pw"], "format": "bool"},
            ]})
        };
        let all = parsed(iids.iter().map(switch).collect());
        let mut up = hub.platforms();
        let plans = plan::plans(PAIRING, &all, &mut up).unwrap();
        hub.retire(&plans);
        let registry = &bench.registry;
        hub::register(&bench.hass, registry, "entry", PAIRING, &all, &plans, false);
        hub.adopt(vec![1], up, plans, false);
        hub.reveal();
        assert_eq!(hub.entities(), iids.len());
    };
    for i in 1..50 {
        becomes(&[2, 10 * i, 10 * i + 5]);
        assert_eq!(hub.held(), 3);
    }
    assert_eq!(bench.hass.states().all().len(), 3);
    becomes(&[]);
    assert_eq!(hub.held(), 0);
}

#[test]
fn accessories_no_real_one_is_like_are_refused() {
    let identify = |n: usize| {
        let c = |i: usize| json!({"iid": i + 10, "type": "14", "perms": ["pw"], "format": "bool"});
        let all: Vec<Value> = (0..n).map(c).collect();
        let all = json!({"accessories": [{"aid": 1, "services": [
            {"iid": 1, "type": "3E", "characteristics": all},
        ]}]});
        crate::hap::model::parse(all.to_string().as_bytes()).unwrap()
    };
    assert_eq!(
        plan::plans(PAIRING, &identify(100), &mut Vec::new())
            .unwrap()
            .len(),
        100
    );
    assert!(plan::plans(PAIRING, &identify(4096), &mut Vec::new()).is_none());
    // Its name is in each of its entities', and no longer than can be.
    let named = |name: String, n: u64| {
        let info = json!({"iid": 1, "type": "3E", "characteristics": [
            {"iid": 2, "type": "23", "perms": ["pr"], "format": "string", "value": name},
        ]});
        let switch = |i: u64| {
            json!({"iid": i, "type": "49", "characteristics": [
                {"iid": i + 1, "type": "25", "perms": ["pr"], "format": "bool"},
            ]})
        };
        let services = std::iter::once(info).chain((10..10 + 2 * n).step_by(2).map(switch));
        let services: Vec<Value> = services.collect();
        let all = json!({"accessories": [{"aid": 1, "services": services}]});
        crate::hap::model::parse(all.to_string().as_bytes()).unwrap()
    };
    let fine = named("n".repeat(64), 1995);
    assert_eq!(
        plan::plans(PAIRING, &fine, &mut Vec::new()).unwrap().len(),
        1995
    );
    let long = plan::plans(PAIRING, &named("n".repeat(1 << 20), 1995), &mut Vec::new()).unwrap();
    assert!(long.iter().all(|p| p.name.len() == 256));
    assert!(plan::plans(PAIRING, &named("n".into(), 3001), &mut Vec::new()).is_none());
    // Each of these would be written for whatever the one level says.
    let sharing = |n: u64| {
        let level = |i: u64| json!({"iid": i, "type": "8", "perms": ["pr", "ev"], "format": "int"});
        let light = |i: u64| {
            json!({"iid": i, "type": "43", "linked": [2], "characteristics": [
                {"iid": i + 1, "type": "25", "perms": ["pr"], "format": "bool"},
            ]})
        };
        let first = [
            json!({"iid": 1, "type": "3E", "characteristics": []}),
            json!({"iid": 2, "type": "FF", "characteristics": [level(3)]}),
        ];
        let lights = (0..n).map(|i| light(10 + 2 * i));
        let services: Vec<Value> = first.into_iter().chain(lights).collect();
        let all = json!({"accessories": [{"aid": 1, "services": services}]});
        let all = crate::hap::model::parse(all.to_string().as_bytes()).unwrap();
        plan::plans(PAIRING, &all, &mut Vec::new()).map(|plans| plans.len())
    };
    assert_eq!(sharing(20), Some(20));
    assert_eq!(sharing(21), None);
    // A link is to one service, however many have its number.
    let mut services = vec![json!({"iid": 1, "type": "3E", "characteristics": []})];
    services.resize(
        9_999,
        json!({"iid": 3, "type": "49", "linked": [3, 3], "characteristics": [
            {"iid": 4, "type": "25", "perms": ["pr"], "format": "bool"},
        ]}),
    );
    let all = json!({"accessories": [{"aid": 1, "services": services}]});
    let all = crate::hap::model::parse(all.to_string().as_bytes()).unwrap();
    let plans = plan::plans(PAIRING, &all, &mut Vec::new()).unwrap();
    assert_eq!(plans.len(), 1);
    assert_eq!(plans[0].parts.len(), 2);
}

#[tokio::test]
async fn a_poll_goes_on_over_the_next_connection() {
    // More than it is asked for at once.
    let mut all = bridge();
    for aid in 8..40 {
        let mut other = all[1].clone();
        other["aid"] = json!(aid);
        all.as_array_mut().unwrap().push(other);
    }
    let accessory = Accessory::start(PAIRING, &all).await;
    accessory.behave(|b| b.no_events = true);
    let bench = Bench::loaded(&accessory).await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    accessory.take();
    accessory.set(ON, json!(true));
    accessory.behave(|b| b.leave = true);
    pass(70).await;
    until("polled", || bench.shown(PLUG) == "on").await;
    assert_eq!(accessory.take().len(), 2);
    assert_eq!(accessory.connections(), 2);
}

#[tokio::test]
async fn one_accessory_that_will_not_tell_does_not_silence_the_others() {
    let mut all = bridge();
    let mut other = all[1].clone();
    other["aid"] = json!(3);
    all.as_array_mut().unwrap().insert(1, other);
    let accessory = Accessory::start(PAIRING, &all).await;
    accessory.behave(|b| b.deaf = Some(3));
    let _bench = Bench::loaded(&accessory).await;
    told(&accessory).await;
}

#[tokio::test]
async fn one_with_nothing_to_ask_is_there_while_its_connection_is() {
    let accessory = Accessory::start(PAIRING, &json!([bridge()[0]])).await;
    let bench = Bench::loaded(&accessory).await;
    let shown = || bench.shown("button.bridge_identify");
    assert_eq!(shown(), "unknown");
    tokio::time::sleep(Duration::from_millis(300)).await;
    accessory.turn(false);
    tokio::time::sleep(Duration::from_millis(30)).await;
    pass(70).await;
    until("gone", || shown() == "unavailable").await;
    accessory.turn(true);
    pass(60).await;
    until("back", || shown() == "unknown").await;
}

#[tokio::test]
async fn many_of_a_name_get_a_number_each() {
    let plug = |i: u64| {
        json!({"iid": i, "type": "49", "characteristics": [
            {"iid": i + 1, "type": "25", "perms": ["pr"], "format": "bool", "value": true},
        ]})
    };
    let mut all = bridge();
    let services = all[1]["services"].as_array_mut().unwrap();
    services.extend((100..1100).step_by(2).map(plug));
    let accessory = Accessory::start(PAIRING, &all).await;
    let bench = Bench::loaded(&accessory).await;
    assert_eq!(bench.shown("switch.plug_501"), "on");
}

/// A bridge with another accessory of one service.
fn with(service: Value) -> Value {
    let mut all = bridge();
    let mut other = all[1].clone();
    other["aid"] = json!(9);
    other["services"][0]["characteristics"][1]["value"] = json!("Other");
    other["services"][1] = service;
    all.as_array_mut().unwrap().push(other);
    all
}

#[tokio::test]
async fn a_press_like_the_last_one_is_another_press() {
    let button = json!({"iid": 10, "type": "89", "characteristics": [
        {"iid": 11, "type": "73", "format": "uint8", "perms": ["pr", "ev"], "value": null,
         "valid-values": [0, 2]},
    ]});
    let accessory = Accessory::start(PAIRING, &with(button)).await;
    let bench = Bench::loaded(&accessory).await;
    let subscribed = || accessory.subscribed().contains(&(9, 11));
    until("subscribed", subscribed).await;
    let id = "event.other";
    let shown = || bench.states()[id].clone();
    assert_eq!(shown()["state"], "unknown");
    let types = json!(["single_press", "long_press"]);
    assert_eq!(shown()["attributes"]["event_types"], types);
    let mut last = shown();
    for _ in 0..2 {
        tokio::time::sleep(Duration::from_millis(3)).await;
        accessory.tell(json!({"aid": 9, "iid": 11, "value": 2}));
        until("pressed", || shown() != last).await;
        last = shown();
        assert_eq!(last["attributes"]["event_type"], "long_press");
    }
    // One it can't have is none, and nor is what a poll finds.
    accessory.tell(json!({"aid": 9, "iid": 11, "value": 1}));
    accessory.take();
    pass(70).await;
    until("polled", || !accessory.asked().is_empty()).await;
    tokio::time::sleep(Duration::from_millis(30)).await;
    let polled = accessory.take();
    assert!(polled.iter().all(|(name, _)| !name.contains("9.11")));
    assert_eq!(shown(), last);
}

#[tokio::test]
async fn a_lock_is_asked_whether_it_did_as_it_was_told() {
    let c = |iid: u64, kind: &str, perms: &[&str]| json!({"iid": iid, "type": kind, "format": "uint8", "perms": perms, "value": 0});
    let lock = json!({"iid": 10, "type": "45", "characteristics": [
        c(11, "1D", &["pr"]), c(12, "1E", &["pr", "pw"]),
    ]});
    let accessory = Accessory::start(PAIRING, &with(lock)).await;
    let bench = Bench::loaded(&accessory).await;
    told(&accessory).await;
    let id = "lock.other";
    assert_eq!(bench.shown(id), "unlocked");
    let data = json!({"entity_id": id});
    bench.call("lock", "lock", data).await.unwrap();
    assert_eq!(bench.shown(id), "locking");
    accessory.set((9, 11), json!(1));
    tokio::time::sleep(Duration::from_millis(30)).await;
    pass(11).await;
    until("locked", || bench.shown(id) == "locked").await;
    // The minute's poll comes when it would have.
    accessory.set((9, 11), json!(0));
    pass(50).await;
    assert_eq!(bench.shown(id), "locked");
    pass(10).await;
    until("unlocked", || bench.shown(id) == "locking").await;
    // One that asks soon after a poll waits until that is ten seconds ago.
    pass(7).await;
    let data = json!({"entity_id": id});
    bench.call("lock", "lock", data).await.unwrap();
    accessory.set((9, 11), json!(1));
    tokio::time::sleep(Duration::from_millis(30)).await;
    pass(4).await;
    until("locked", || bench.shown(id) == "locked").await;
}

/// What is due while a poll runs is not asked for once more after it.
#[tokio::test]
async fn a_slow_poll_is_not_followed_by_another() {
    let c = |iid: u64, kind: &str, perms: &[&str]| json!({"iid": iid, "type": kind, "format": "uint8", "perms": perms, "value": 0});
    let lock = json!({"iid": 10, "type": "45", "characteristics": [
        c(11, "1D", &["pr"]), c(12, "1E", &["pr", "pw"]),
    ]});
    let accessory = Accessory::start(PAIRING, &with(lock)).await;
    let bench = Bench::loaded(&accessory).await;
    told(&accessory).await;
    pass(45).await;
    let data = json!({"entity_id": "lock.other"});
    bench.call("lock", "lock", data).await.unwrap();
    tokio::time::sleep(Duration::from_millis(30)).await;
    accessory.take();
    accessory.behave(|b| b.hold = true);
    accessory.set((9, 11), json!(1));
    pass(11).await;
    // The minute's poll is due while this one waits for its answer.
    pass(24).await;
    assert_eq!(bench.shown("lock.other"), "locking");
    accessory.behave(|b| b.hold = false);
    until("locked", || bench.shown("lock.other") == "locked").await;
    let polls = || {
        let asked = accessory.take();
        asked
            .iter()
            .filter(|(name, _)| name.starts_with("GET"))
            .count()
    };
    assert_eq!(polls(), 1);
    pass(40).await;
    assert_eq!(polls(), 0);
    pass(12).await;
    assert_eq!(polls(), 1);
}

/// A blind that can't be reached doesn't say which way it goes.
#[tokio::test]
async fn a_blind_out_of_reach_keeps_the_way_it_went() {
    let c = |iid: u64, kind: &str, value: u64| json!({"iid": iid, "type": kind, "format": "uint8", "perms": ["pr", "pw", "ev"], "value": value});
    let blind = json!({"iid": 10, "type": "8C", "characteristics": [
        c(11, "72", 1), c(12, "6D", 50), c(13, "7C", 100), c(14, "24", 0),
    ]});
    let accessory = Accessory::start(PAIRING, &with(blind)).await;
    let bench = Bench::loaded(&accessory).await;
    until("subscribed", || accessory.subscribed().contains(&(9, 11))).await;
    let id = "cover.other";
    assert_eq!(bench.shown(id), "opening");
    // It closes while its position can't be read.
    accessory.set((9, 11), json!(0));
    accessory.behave(|b| _ = b.status.insert((9, 12), -70402));
    pass(71).await;
    until("out of reach", || bench.shown(id) == "unavailable").await;
    accessory.set((9, 11), json!(2));
    accessory.behave(|b| b.status.clear());
    pass(60).await;
    until("stopped", || bench.shown(id) == "open").await;
    accessory.take();
    let data = json!({"entity_id": id});
    bench.call("cover", "toggle", data).await.unwrap();
    let sent = &accessory.take()[0].1[0];
    assert_eq!((&sent["iid"], &sent["value"]), (&json!(13), &json!(0)));
}

/// Limits that change while the row has a new id the entity doesn't know of
/// yet are the row's once it does.
#[tokio::test]
async fn limits_that_change_during_a_rename_reach_the_row() {
    let c = |iid: u64, kind: &str, value: u64, min: u64, max: u64| json!({"iid": iid, "type": kind, "format": "float", "perms": ["pr", "pw", "ev"], "value": value, "minValue": min, "maxValue": max});
    let thermostat = json!({"iid": 10, "type": "4A", "characteristics": [
        c(11, "0F", 1, 0, 2), c(12, "33", 1, 0, 3), c(13, "11", 20, 0, 50),
        c(14, "35", 21, 10, 30), c(15, "12", 18, 5, 25), c(16, "0D", 24, 15, 35),
    ]});
    let accessory = Accessory::start(PAIRING, &with(thermostat)).await;
    let bench = Bench::loaded(&accessory).await;
    let subscribed = || accessory.subscribed().contains(&(9, 12));
    until("subscribed", subscribed).await;
    let limits = |id: &str| {
        let snapshot = bench.registry.snapshot();
        let row = snapshot.entities.iter().find(|e| e.entity_id == *id);
        let can = json!(row.unwrap().capabilities);
        (can["min_temp"].as_f64(), can["max_temp"].as_f64())
    };
    let (from, to) = ("climate.other", "climate.hall");
    assert_eq!(limits(from), (Some(10.0), Some(30.0)));
    let follows = &crate::components::follows;
    let patch = EntityPatch::default();
    bench
        .registry
        .rename_entity(from, to, &patch, follows)
        .unwrap();
    accessory.tell(json!({"aid": 9, "iid": 12, "value": 3}));
    until("on auto", || bench.shown(from) == "heat_cool").await;
    bench.components.registry_edit(|| ());
    assert_eq!(bench.shown(to), "heat_cool");
    assert_eq!(limits(to), (Some(5.0), Some(35.0)));
}

#[tokio::test]
async fn limits_no_real_one_has_do_no_harm() {
    let c = |iid: u64, kind: &str, value: Value| json!({"iid": iid, "type": kind, "format": "float", "perms": ["pr", "pw"], "value": value, "minValue": -1e300, "maxValue": 1e300, "minStep": 1e-300});
    let fan = json!({"iid": 10, "type": "B7", "characteristics": [
        c(11, "B0", json!(1)), c(12, "29", json!(1e300)),
    ]});
    let blind = json!({"iid": 10, "type": "8C", "characteristics": [
        c(11, "72", json!(2)), c(12, "6D", json!(1e300)), c(13, "7C", json!(0)),
        c(14, "6E", json!(1e300)), c(15, "7D", json!(-1e300)),
    ]});
    for (service, id, call, data) in [
        (
            fan,
            "fan.other",
            "set_percentage",
            json!({"percentage": 50}),
        ),
        (
            blind,
            "cover.other",
            "set_cover_tilt_position",
            json!({"tilt_position": 50}),
        ),
    ] {
        let accessory = Accessory::start(PAIRING, &with(service)).await;
        let bench = Bench::loaded(&accessory).await;
        assert_ne!(bench.shown(id), "none");
        let mut data = data;
        data["entity_id"] = json!(id);
        bench
            .call(id.split('.').next().unwrap(), call, data)
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn an_event_is_its_own_button_s_and_keeps_its_last_press() {
    let button = |iid: u64, linked: Value| {
        json!({"iid": iid, "type": "89", "linked": linked, "characteristics": [
            {"iid": iid + 1, "type": "73", "format": "uint8", "perms": ["pr", "ev"]},
            {"iid": iid + 2, "type": "23", "format": "string", "perms": ["pr"],
             "value": format!("Button {iid}")},
        ]})
    };
    let mut all = with(button(10, json!([20])));
    let services = all[2]["services"].as_array_mut().unwrap();
    services.push(button(20, json!([])));
    let accessory = Accessory::start(PAIRING, &all).await;
    let bench = Bench::loaded(&accessory).await;
    let subscribed = || accessory.subscribed().contains(&(9, 21));
    until("subscribed", subscribed).await;
    let (first, second) = ("event.other_button_10", "event.other_button_20");
    accessory.tell(json!({"aid": 9, "iid": 21, "value": 0}));
    until("pressed", || bench.shown(second) != "unknown").await;
    assert_eq!(bench.shown(first), "unknown");
    let pressed = bench.states()[second].clone();
    bench.components.registry_edit(|| {
        let (to, patch) = ("event.moved", EntityPatch::default());
        let follows = &crate::components::follows;
        let registry = &bench.registry;
        registry.rename_entity(second, to, &patch, follows).unwrap();
    });
    until("moved", || bench.shown("event.moved") != "none").await;
    let now = bench.states()["event.moved"].clone();
    assert_eq!(now["state"], pressed["state"]);
    assert_eq!(now["attributes"], pressed["attributes"]);
}

#[test]
fn a_television_has_no_more_inputs_than_can_be() {
    let inputs = |n: u64| {
        let input = |i: u64| {
            json!({"iid": 100 + i, "type": "D9", "characteristics": [
                {"iid": 1000 + i, "type": "E3", "perms": ["pr"], "format": "string"},
            ]})
        };
        let linked: Vec<u64> = (100..100 + n).collect();
        let first = [
            json!({"iid": 1, "type": "3E", "characteristics": []}),
            json!({"iid": 2, "type": "D8", "linked": linked, "characteristics": [
                {"iid": 3, "type": "B0", "perms": ["pr"], "format": "uint8"},
            ]}),
        ];
        let services: Vec<Value> = first.into_iter().chain((0..n).map(input)).collect();
        let all = json!({"accessories": [{"aid": 1, "services": services}]});
        crate::hap::model::parse(all.to_string().as_bytes()).unwrap()
    };
    assert_eq!(
        plan::plans(PAIRING, &inputs(100), &mut Vec::new())
            .unwrap()
            .len(),
        1
    );
    assert!(plan::plans(PAIRING, &inputs(101), &mut Vec::new()).is_none());
}

/// Home Assistant raises an error for these, and so has no state.
#[tokio::test]
async fn a_fan_without_a_range_of_speeds_shows_none() {
    for (min, max, step) in [(1, 1, 1), (0, 100, 1000)] {
        let fan = json!({"iid": 10, "type": "B7", "characteristics": [
            {"iid": 11, "type": "B0", "format": "uint8", "perms": ["pr"], "value": 1},
            {"iid": 12, "type": "29", "format": "float", "perms": ["pr"], "value": 1,
             "minValue": min, "maxValue": max, "minStep": step},
        ]});
        let accessory = Accessory::start(PAIRING, &with(fan)).await;
        let bench = Bench::loaded(&accessory).await;
        assert_eq!(bench.shown("switch.plug"), "off");
        assert_eq!(bench.shown("fan.other"), "none");
    }
}

#[tokio::test]
async fn a_fan_turns_only_the_ways_there_are() {
    let fan = json!({"iid": 10, "type": "B7", "characteristics": [
        {"iid": 11, "type": "B0", "format": "uint8", "perms": ["pr", "pw"], "value": 1},
        {"iid": 12, "type": "28", "format": "int", "perms": ["pr", "pw"], "value": 0},
    ]});
    let accessory = Accessory::start(PAIRING, &with(fan)).await;
    let bench = Bench::loaded(&accessory).await;
    told(&accessory).await;
    accessory.take();
    let turn = |way| json!({"entity_id": "fan.other", "direction": way});
    let done = bench.call("fan", "set_direction", turn("backwards")).await;
    assert!(done.is_err());
    assert!(accessory.take().is_empty());
    let done = bench.call("fan", "set_direction", turn("reverse")).await;
    done.unwrap();
    let state = bench.states()["fan.other"].clone();
    assert_eq!(state["attributes"]["direction"], "reverse");
}

#[tokio::test]
async fn a_change_has_the_context_of_its_call() {
    let tv = json!({"iid": 10, "type": "D8", "characteristics": [
        {"iid": 11, "type": "B0", "format": "uint8", "perms": ["pr", "pw"], "value": 1},
    ]});
    let accessory = Accessory::start(PAIRING, &with(tv)).await;
    let bench = Bench::loaded(&accessory).await;
    let context = ha_core::Context::new();
    let data = json!({"entity_id": "media_player.other"});
    let data = data.as_object().unwrap().clone();
    let done = bench.hass.call_service(
        "media_player",
        "turn_off",
        data,
        None,
        false,
        Some(context.clone()),
    );
    done.await.unwrap();
    let id = EntityId::parse("media_player.other").unwrap();
    let state = bench.hass.states().get(&id).unwrap();
    assert_eq!(state.state, "off");
    assert_eq!(state.context.id, context.id);
}
