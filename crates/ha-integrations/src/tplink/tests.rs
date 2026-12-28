//! Against `vectors/`, made by `scripts/vectors/tplink.py`: HA 2026.6.1 and
//! python-kasa 0.10.2 run on stand-in devices. The replies are made up;
//! what HA makes of them is what is checked.

use super::connect::{Conn, Shared};
use super::entry::migrate;
use super::hub::{Hub, Refreshed, register, today};
use super::wire::{Error, Link, Session, Version, unxor, xor};
use crate::components::Components;
use crate::config_entries::{ConfigEntries, EntryState};
use crate::flow::{FlowResult, Manager, SOURCE_USER};
use ha_core::{EntityId, Hass, ServiceError, SimulatedClock};
use ha_registry::{EntityPatch, Lookup, Registries, Registry};
use parking_lot::Mutex;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// A device as a map from a query to its reply, as the vectors have it: the
/// key is `module.method` or `method`, after `CHILD/` for a socket.
pub(super) struct Fake {
    replies: Mutex<Map<String, Value>>,
    /// The commands received: which children, which, and with what.
    log: Mutex<Vec<Value>>,
    /// The code every command is refused with.
    reject: Mutex<Option<i64>>,
    /// What every request fails with.
    away: Mutex<Option<Error>>,
    asked: Mutex<Vec<String>>,
    batch_error: Mutex<Option<i64>>,
    first_meter_error: Mutex<Option<Error>>,
}

impl Fake {
    fn new(replies: &Value) -> Arc<Self> {
        Arc::new(Self {
            replies: Mutex::new(replies.as_object().unwrap().clone()),
            log: Mutex::default(),
            reject: Mutex::default(),
            away: Mutex::default(),
            asked: Mutex::default(),
            batch_error: Mutex::default(),
            first_meter_error: Mutex::default(),
        })
    }

    pub(super) fn exchange(&self, request: &Value) -> Result<Vec<u8>, Error> {
        if let Some(e) = &*self.away.lock() {
            return Err(e.clone());
        }
        if request.get("emeter").is_some()
            && request["context"]["child_ids"][0] == "8006000000005E00530200"
            && let Some(error) = &*self.first_meter_error.lock()
        {
            return Err(error.clone());
        }
        Ok(self.answer(request).to_string().into_bytes())
    }

    fn answer(&self, request: &Value) -> Value {
        let smart = self.replies.lock().contains_key("get_device_info");
        match smart {
            true => self.smart(request, None),
            false => self.iot(request),
        }
    }

    fn reply(&self, child: Option<&str>, query: &str) -> Option<Value> {
        let key = child.map_or(query.to_owned(), |c| format!("{c}/{query}"));
        self.asked.lock().push(key.clone());
        self.replies.lock().get(&key).cloned()
    }

    fn iot(&self, request: &Value) -> Value {
        let ids = request["context"]["child_ids"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let child = ids.first().and_then(Value::as_str);
        let mut out = Map::new();
        for (module, methods) in request.as_object().unwrap() {
            if module == "context" {
                continue;
            }
            let mut replies = Map::new();
            for (method, args) in methods.as_object().unwrap() {
                let query = format!("{module}.{method}");
                let reply = match method.starts_with("get_") {
                    true => self.reply(child, &query),
                    false => {
                        self.log.lock().push(json!([ids, query, args]));
                        Some(json!({"err_code": self.reject.lock().unwrap_or(0)}))
                    }
                };
                if let Some(reply) = reply {
                    replies.insert(method.clone(), reply);
                }
            }
            let replies = match replies.is_empty() {
                true => json!({"err_code": -1, "err_msg": "module not support"}),
                false => Value::Object(replies),
            };
            out.insert(module.clone(), replies);
        }
        Value::Object(out)
    }

    fn smart(&self, request: &Value, child: Option<&str>) -> Value {
        let (method, params) = (request["method"].as_str().unwrap(), &request["params"]);
        match method {
            "multipleRequest" => {
                if let Some(code) = *self.batch_error.lock() {
                    return json!({"error_code": code});
                }
                let replies = params["requests"].as_array().unwrap().iter().map(|r| {
                    let mut reply = self.smart(r, child);
                    reply["method"] = r["method"].clone();
                    reply
                });
                json!({"error_code": 0, "result": {"responses": replies.collect::<Vec<_>>()}})
            }
            "control_child" => {
                let reply = self.smart(&params["requestData"], params["device_id"].as_str());
                json!({"error_code": 0, "result": {"responseData": reply}})
            }
            _ if method.starts_with("get_") || method == "component_nego" => {
                match self.reply(child, method) {
                    Some(reply) => json!({"error_code": 0, "result": reply}),
                    None => json!({"error_code": -1008}),
                }
            }
            _ => {
                let ids: Vec<_> = child.into_iter().collect();
                self.log.lock().push(json!([ids, method, params]));
                json!({"error_code": self.reject.lock().unwrap_or(0)})
            }
        }
    }

    /// Replies that are others now, whole or (`into`) in part.
    fn change(&self, changes: &Value, into: bool) {
        let mut replies = self.replies.lock();
        for (key, change) in changes.as_object().into_iter().flatten() {
            match (into, replies.get_mut(key)) {
                (true, Some(Value::Object(reply))) => {
                    reply.extend(change.as_object().unwrap().clone());
                }
                _ => {
                    replies.insert(key.clone(), change.clone());
                }
            }
        }
    }
}

struct Bench {
    hass: Hass,
    registry: Arc<Registry>,
    components: Arc<Components>,
}

/// HA as the vectors ran it.
fn bench() -> Bench {
    let clock = SimulatedClock::new("2026-06-14T08:26:53Z".parse().unwrap());
    let hass = Hass::with_clock(clock.clock());
    hass.set_config(ha_core::config::CoreConfig {
        time_zone: "Europe/London".into(),
        ..Default::default()
    });
    let registry = Registry::in_memory(&hass, Registries::default());
    let components = Components::new(&hass, Lookup::from(registry.clone()), Default::default());
    components.lights();
    components.switches();
    components.buttons();
    components.numbers();
    components.selects();
    Bench {
        hass,
        registry,
        components,
    }
}

impl Bench {
    /// An entry's set-up, but for its task.
    async fn start(&self, fake: &Arc<Fake>, unique_id: &str) -> Result<Arc<Hub>, Error> {
        let smart = fake.replies.lock().contains_key("get_device_info");
        let mut conn = Conn::on(Link::fake(fake.clone()), smart, today(&self.hass)).await?;
        let devs = conn.devices(self.hass.clock().now());
        register(&self.registry, "entry", &devs, false);
        Ok(Hub::start(
            &self.components,
            "127.0.0.1",
            unique_id,
            conn,
            devs,
        ))
    }

    fn enable_all(&self) {
        let rows = self.registry.snapshot();
        for row in rows.entities.iter().filter(|e| e.disabled_by.is_some()) {
            let patch = EntityPatch {
                disabled_by: Some(None),
                ..Default::default()
            };
            self.registry.update_entity(&row.entity_id, patch);
        }
    }

    fn states(&self) -> BTreeMap<String, Value> {
        let states = self.hass.states().all();
        let states = states.into_iter().map(|s| {
            let mut state = s.state.to_string();
            let id = s.entity_id.to_string();
            if id.starts_with("button.") && state != "unavailable" && state != "unknown" {
                state = "<now>".into();
            }
            (id, json!({"state": state, "attributes": s.attributes}))
        });
        states.collect()
    }

    fn state(&self, id: &str) -> Option<String> {
        let state = self.hass.states().get(&EntityId::parse(id).unwrap())?;
        Some(state.state.to_string())
    }

    async fn call(&self, call: &Value) -> Result<(), ServiceError> {
        let (domain, service) = (call[0].as_str().unwrap(), call[1].as_str().unwrap());
        let data = call[2].as_object().unwrap().clone();
        let done = self
            .hass
            .call_service(domain, service, data, None, false, None);
        done.await.map(drop)
    }
}

/// Where two values differ, so a failure can be read.
fn differences(at: &str, now: &Value, expected: &Value, bad: &mut Vec<String>) {
    match (now, expected) {
        (Value::Object(a), Value::Object(b)) => {
            let mut keys: Vec<_> = a.keys().chain(b.keys()).collect();
            keys.sort();
            keys.dedup();
            for key in keys {
                let of = |v: &Map<String, Value>| v.get(key).cloned().unwrap_or("(nothing)".into());
                differences(&format!("{at} {key}"), &of(a), &of(b), bad);
            }
        }
        _ if now != expected => bad.push(format!("{at} is {now}, not {expected}")),
        _ => {}
    }
}

fn compare(
    at: &str,
    now: &BTreeMap<String, Value>,
    expected: &BTreeMap<String, Value>,
    bad: &mut Vec<String>,
) {
    let mut ids: Vec<_> = now.keys().chain(expected.keys()).collect();
    ids.sort();
    ids.dedup();
    for id in ids {
        match (now.get(id), expected.get(id)) {
            (Some(now), Some(expected)) => differences(&format!("{at}: {id}"), now, expected, bad),
            (Some(_), None) => bad.push(format!("{at}: {id} is too many")),
            _ => bad.push(format!("{at}: {id} is missing")),
        }
    }
}

fn map(v: &Value) -> BTreeMap<String, Value> {
    v.as_object().unwrap().clone().into_iter().collect()
}

/// The rows, as the vectors have them.
fn rows(bench: &Bench, expected: &Value, bad: &mut Vec<String>) {
    let now = bench.registry.snapshot();
    let identifier = |id: Option<&str>| {
        let device = now.devices.iter().find(|d| Some(d.id.as_str()) == id)?;
        let mut ids: Vec<_> = device
            .identifiers
            .iter()
            .map(|i| i[1].to_string())
            .collect();
        ids.sort();
        serde_json::from_str::<Value>(&ids[0]).ok()
    };
    let mut devices = BTreeMap::new();
    for device in &now.devices {
        let mut row = json!(**device);
        row["via_device"] = json!(identifier(device.via_device_id.as_deref()));
        let identifiers = row["identifiers"].as_array_mut().unwrap();
        identifiers.sort_by_key(Value::to_string);
        devices.insert(row["identifiers"].to_string(), row);
    }
    let mut entities = BTreeMap::new();
    for entity in &now.entities {
        let mut row = json!(**entity);
        row["device"] = json!(identifier(entity.device_id.as_deref()));
        entities.insert(entity.entity_id.to_string(), row);
    }
    for (kind, key, now) in [
        ("devices", "identifiers", devices),
        ("entities", "entity_id", entities),
    ] {
        let expected = expected[kind].as_array().unwrap();
        let name = |row: &Value| match &row[key] {
            Value::String(id) => id.clone(),
            ids => ids.to_string(),
        };
        let expected: BTreeMap<_, _> = expected
            .iter()
            .map(|row| (name(row), row.clone()))
            .collect();
        let now = now.into_iter().map(|(id, row)| {
            let keys = expected.get(&id).and_then(Value::as_object);
            let row = match keys {
                Some(keys) => keys.keys().map(|k| (k.clone(), row[k].clone())).collect(),
                None => row.as_object().unwrap().clone(),
            };
            (id, Value::Object(row))
        });
        compare(kind, &now.collect(), &expected, bad);
    }
}

/// HA's error, but for python-kasa's own words in it.
fn error(
    at: &str,
    result: Result<(), ServiceError>,
    expected: Option<&Value>,
    bad: &mut Vec<String>,
) {
    let now = match &result {
        Ok(()) => Value::Null,
        Err(ServiceError::Translated(raised)) => {
            let placeholders = raised.placeholders.clone().unwrap_or_default();
            let exc = placeholders["exc"].as_str().unwrap();
            assert_eq!(
                raised.message.strip_suffix(exc).map(|m| m.ends_with(": ")),
                Some(true)
            );
            json!([
                "HomeAssistantError",
                raised.domain,
                raised.key,
                placeholders["func"]
            ])
        }
        Err(ServiceError::Unknown(_)) => json!("DeviceError"),
        Err(ServiceError::Validation(raised)) => {
            json!([raised.domain, raised.key, raised.placeholders])
        }
        Err(e) => json!(e.to_string()),
    };
    let expected = expected.map_or(Value::Null, |e| match e["type"].as_str().unwrap() {
        kind @ "HomeAssistantError" => {
            let func = &e["translation_placeholders"]["func"];
            json!([kind, e["translation_domain"], e["translation_key"], func])
        }
        "ServiceValidationError" => {
            json!([
                e["translation_domain"],
                e["translation_key"],
                e["translation_placeholders"]
            ])
        }
        // Buttons and fan percentage changes pass through the library error.
        "DeviceError" | "KasaException" => json!("DeviceError"),
        kind => json!(kind),
    });
    if now != expected {
        bad.push(format!("{at}: {now} ({result:?}), not {expected}"));
    }
}

/// One device of the vectors: its rows, its states, and what each command
/// sends and changes.
async fn replay(v: &Value) -> Vec<String> {
    let mut bad = Vec::new();
    let bench = bench();
    let fake = Fake::new(&v["replies"]);
    let unique_id = v["entry"]["unique_id"].as_str().unwrap();
    let hub = match bench.start(&fake, unique_id).await {
        Ok(hub) => hub,
        Err(e) => return vec![format!("no set-up: {e:?}")],
    };
    rows(&bench, v, &mut bad);
    compare("first", &bench.states(), &map(&v["first_states"]), &mut bad);
    hub.stop();
    assert!(bench.states().is_empty());
    bench.enable_all();
    let hub = bench.start(&fake, unique_id).await.unwrap();
    let mut expected = map(&v["states"]);
    compare("all", &bench.states(), &expected, &mut bad);
    assert_eq!(*fake.log.lock(), Vec::<Value>::new());
    for (n, step) in v["steps"].as_array().unwrap().iter().enumerate() {
        let mut at = format!("step {n} {}", step.get("call").unwrap_or(&step["set"]));
        at.truncate(160);
        if step.get("call").is_some() {
            *fake.reject.lock() = step.get("reject").and_then(Value::as_i64);
            let result = bench.call(&step["call"]).await;
            *fake.reject.lock() = None;
            error(&at, result, step.get("error"), &mut bad);
            let log = Value::Array(std::mem::take(&mut *fake.log.lock()));
            if log != step["log"] {
                bad.push(format!("{at}\n sent {log}\n  not {}", step["log"]));
            }
        }
        fake.change(&step["replies"], false);
        assert_eq!(hub.refresh(true).await, Refreshed::Ok, "{at}");
        expected.extend(map(&step["states"]));
        compare(&at, &bench.states(), &expected, &mut bad);
        // So that one difference isn't told again on every step.
        expected = bench.states();
    }
    bad
}

macro_rules! devices {
    ($($name:ident)*) => {$(
        #[tokio::test(start_paused = true)]
        async fn $name() {
            let v = include_str!(concat!("vectors/", stringify!($name), ".json"));
            let bad = replay(&serde_json::from_str(v).unwrap()).await;
            assert!(bad.is_empty(), "{} differences\n{}", bad.len(), bad.join("\n"));
        }
    )*};
}

devices! {
    ks240 plug strip wall dimmer bulb light_strip klap_plug
    tapo_plug tapo_strip tapo_dimmer tapo_bulb tapo_light_strip
    off_bulb unnamed_strip unnamed_plug early_meter old_meter plain_strip
}

/// Over other vectors, in the directory HARS_TPLINK_VECTORS: made from
/// python-kasa's own fixtures, which are too GPL to be here.
#[tokio::test(start_paused = true)]
async fn other_vectors() {
    let Ok(dir) = std::env::var("HARS_TPLINK_VECTORS") else {
        return;
    };
    let (mut good, mut bad) = (0, 0);
    let mut files: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|f| f.unwrap().path())
        .collect();
    files.sort();
    for file in files {
        let v: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        let differ = replay(&v).await;
        match differ.is_empty() {
            true => good += 1,
            false => {
                bad += 1;
                println!(
                    "## {}: {}\n{}",
                    file.display(),
                    differ.len(),
                    differ.join("\n")
                );
            }
        }
    }
    println!("{good} agree, {bad} don't");
}

// ---- what vectors can't show ----

fn vectors(text: &str) -> Value {
    serde_json::from_str(text).unwrap()
}

/// A KS240 as it answers: its switches are one device in HA, which names it
/// after whichever part comes last. `hars` always takes its own name.
#[tokio::test(start_paused = true)]
async fn a_wall_switch_with_parts_is_one_device() {
    let component = |id: &str| json!({"id": id, "ver_code": 1});
    let info = |id: &str, name: &str| {
        json!({"device_id": id, "type": "SMART.KASASWITCH", "model": "KS240", "mac": "00-00-5E-00-53-20",
               "fw_ver": "1.0", "hw_ver": "1.0", "nickname": name})
    };
    let mut dimmer = info("DIM", "TGFtcA==");
    dimmer.as_object_mut().unwrap().extend(
        json!({"category": "kasa.switch.outlet.sub-dimmer", "device_on": true, "brightness": 44, "on_time": 5})
            .as_object()
            .unwrap()
            .clone(),
    );
    let mut fan = info("FAN", "RmFu");
    fan["category"] = json!("kasa.switch.outlet.sub-fan");
    fan["device_on"] = json!(true);
    let its = [component("brightness"), component("preset")];
    let fake = Fake::new(&json!({
        "component_nego": {"component_list": [component("child_device"), component("brightness"), component("preset")]},
        "get_device_info": info("KS", "SGFsbA=="),
        "get_child_device_list": {"child_device_list": [fan.clone(), dimmer.clone()]},
        "get_child_device_component_list": {"child_component_list": [
            {"device_id": "FAN", "component_list": [component("fan_control")]},
            {"device_id": "DIM", "component_list": its}]},
        "DIM/get_device_info": dimmer,
        "DIM/get_preset_rules": {"brightness": [100, 50]},
        "FAN/get_device_info": fan,
    }));
    let bench = bench();
    let hub = bench.start(&fake, "00:00:5e:00:53:20").await.unwrap();
    let rows = bench.registry.snapshot();
    assert_eq!(rows.devices.len(), 1);
    let device = &rows.devices[0];
    assert_eq!(device.name.as_deref(), Some("Hall"));
    assert_eq!(device.identifiers.len(), 3);
    assert_eq!(bench.state("fan.hall_fan"), None); // No speed reported.
    let light = "light.hall_lamp";
    assert_eq!(bench.state(light).as_deref(), Some("on"));
    let restart = |id: &str| {
        rows.entities
            .iter()
            .find(|e| *e.entity_id == *id)
            .unwrap()
            .unique_id
            .clone()
    };
    assert_eq!(restart("button.hall_restart"), Some(json!("KS_reboot")));
    assert_eq!(
        restart("button.hall_lamp_restart"),
        Some(json!("DIM_reboot"))
    );
    let call = json!(["light", "turn_on", {"entity_id": light, "brightness": 255}]);
    bench.call(&call).await.unwrap();
    assert_eq!(
        *fake.log.lock(),
        [json!([["DIM"], "set_device_info", {"brightness": 100}])]
    );
    hub.stop();
    // The next start changes nothing.
    bench.start(&fake, "00:00:5e:00:53:20").await.unwrap();
    let again = bench.registry.snapshot();
    assert_eq!(json!(rows.devices), json!(again.devices));
    assert_eq!(json!(rows.entities), json!(again.entities));
}

/// A device that stops answering, says it is another's, or has another
/// socket.
#[tokio::test(start_paused = true)]
async fn failures_make_every_entity_unavailable_and_answers_bring_them_back() {
    let v = vectors(include_str!("vectors/strip.json"));
    let bench = bench();
    let fake = Fake::new(&v["replies"]);
    let hub = bench.start(&fake, "00:00:5e:00:53:02").await.unwrap();
    let all = bench.states();
    for e in [
        Error::Timeout("slow".into()),
        Error::Connection("gone".into()),
        Error::Device("odd".into()),
    ] {
        *fake.away.lock() = Some(e);
        assert!(matches!(hub.refresh(false).await, Refreshed::Failed(_)));
        assert!(bench.states().values().all(|s| s["state"] == "unavailable"));
        *fake.away.lock() = None;
        assert_eq!(hub.refresh(false).await, Refreshed::Ok);
        assert_eq!(bench.states(), all);
    }
    *fake.away.lock() = Some(Error::Auth("no".into()));
    assert_eq!(hub.refresh(false).await, Refreshed::Auth("no".into()));
    *fake.away.lock() = None;
    // The address went to another device.
    let mut sysinfo = v["replies"]["system.get_sysinfo"].clone();
    sysinfo["mac"] = json!("00:00:5E:00:53:77");
    fake.change(&json!({"system.get_sysinfo": sysinfo}), false);
    let Refreshed::Failed(why) = hub.refresh(false).await else {
        panic!("another device was taken for this one");
    };
    assert_eq!(
        why,
        "Unexpected device found at 127.0.0.1; expected 00:00:5e:00:53:02, found 00:00:5e:00:53:77"
    );
    assert!(bench.states().values().all(|s| s["state"] == "unavailable"));
    let mut sysinfo = v["replies"]["system.get_sysinfo"].clone();
    sysinfo["children"].as_array_mut().unwrap().pop();
    fake.change(&json!({"system.get_sysinfo": sysinfo}), false);
    assert_eq!(hub.refresh(false).await, Refreshed::Changed);
    // Nothing of a stopped entry writes a state.
    hub.stop();
    hub.refresh(false).await;
    assert!(bench.states().is_empty());
}

/// Every 5 s; a strip's sockets' energy every minute; 0.35 s after a
/// command.
#[tokio::test(start_paused = true)]
async fn a_device_is_asked_as_often_as_ha_asks_it() {
    let v = vectors(include_str!("vectors/strip.json"));
    let bench = bench();
    let fake = Fake::new(&v["replies"]);
    let hub = bench.start(&fake, "00:00:5e:00:53:02").await.unwrap();
    let watched = hub.clone();
    let task = tokio::spawn(async move {
        let nowhere = Shared::at(([127, 0, 0, 1], 9).into(), Duration::from_millis(1));
        let mut search = super::entry::Search {
            next: tokio::time::Instant::now(),
            enabled: true,
        };
        let mac = "00:00:5e:00:53:02";
        super::entry::watch(
            &watched,
            true,
            &nowhere,
            &mut search,
            mac,
            &Map::new,
            &|_| {},
        )
        .await
    });
    let count = |what: &str| {
        let asked = std::mem::take(&mut *fake.asked.lock());
        asked.iter().filter(|q| q.ends_with(what)).count()
    };
    count("");
    tokio::time::sleep(Duration::from_millis(4900)).await;
    assert_eq!(count("get_sysinfo"), 0);
    tokio::time::sleep(Duration::from_millis(50_000)).await;
    let asked = std::mem::take(&mut *fake.asked.lock());
    let of = |what: &str| asked.iter().filter(|q| q.ends_with(what)).count();
    assert_eq!(
        (of("get_sysinfo"), of("get_realtime")),
        (10, 0),
        "{asked:?}"
    );
    tokio::time::sleep(Duration::from_secs(6)).await;
    assert_eq!(count("get_realtime"), 2);
    // Commands in one breath are followed by one refresh.
    tokio::time::sleep(Duration::from_secs(1)).await;
    count("");
    for service in ["turn_on", "turn_off"] {
        let call = json!(["switch", service, {"entity_id": "switch.bench_strip_radio"}]);
        bench.call(&call).await.unwrap();
    }
    tokio::time::sleep(Duration::from_millis(340)).await;
    assert_eq!(count("get_sysinfo"), 0);
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(count("get_sysinfo"), 1);
    // Another account is wanted: the entry has to know.
    *fake.away.lock() = Some(Error::Auth("no".into()));
    assert_eq!(task.await.unwrap(), Some("no".into()));
}

#[test]
fn old_entries_are_migrated_as_ha_does() {
    for case in vectors(include_str!("vectors/migrate.json"))
        .as_array()
        .unwrap()
    {
        let data = migrate(case["data"].as_object().unwrap());
        assert_eq!(Value::Object(data), case["after"], "{case}");
        assert_eq!(case["after_minor"], 5);
    }
}

// ---- the protocols ----

fn hex(text: &Value) -> Vec<u8> {
    let text = text.as_str().unwrap().as_bytes();
    let byte = |pair: &[u8]| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap();
    text.chunks(2).map(byte).collect()
}

#[test]
fn bytes_are_python_kasas() {
    use super::wire::SETUP_ACCOUNTS;
    use base64::{Engine, engine::general_purpose::STANDARD as B64};
    let v = vectors(include_str!("vectors/crypto.json"));
    let text = v["xor"]["text"].as_str().unwrap().as_bytes();
    let frame = hex(&v["xor"]["frame"]);
    assert_eq!(xor(text), frame[4..]);
    assert_eq!(unxor(&frame[4..]), text);
    assert_eq!(frame[..4], (text.len() as u32).to_be_bytes());
    for case in v["aes"].as_array().unwrap() {
        let login = super::wire::login_params(
            &super::wire::Credentials {
                username: USER.into(),
                password: PASSWORD.into(),
            },
            case["version"] == 2,
        );
        assert_eq!(B64.encode(login), case["credentials_hash"]);
    }
    for case in v["klap"].as_array().unwrap() {
        let version = match case["version"] == "v1" {
            true => Version::V1,
            false => Version::V2,
        };
        let auth = version.auth("user@example.com", "correct horse");
        assert_eq!(auth, hex(&case["auth"]));
        assert_eq!(B64.encode(&auth), case["credentials_hash"]);
        assert_eq!(version.auth("", ""), hex(&case["blank"]));
        let decode = |s| String::from_utf8(B64.decode(s).unwrap()).unwrap();
        let defaults: Vec<_> = SETUP_ACCOUNTS
            .iter()
            .map(|(u, p)| version.auth(&decode(u), &decode(p)))
            .collect();
        let expected: Vec<_> = case["defaults"]
            .as_array()
            .unwrap()
            .iter()
            .map(hex)
            .collect();
        assert_eq!(defaults, expected);
        let (local, remote) = (hex(&case["local"]), hex(&case["remote"]));
        assert_eq!(
            version.handshake1(&local, &remote, &auth)[..],
            hex(&case["handshake1"])
        );
        assert_eq!(
            version.handshake2(&local, &remote, &auth)[..],
            hex(&case["handshake2"])
        );
        let mut session = Session::new(&local, &remote, &auth);
        assert_eq!(session.seq, case["seq"]);
        for request in case["requests"].as_array().unwrap() {
            let text = request["text"].as_str().unwrap().as_bytes();
            let payload = session.encrypt(text);
            assert_eq!(payload, hex(&request["payload"]));
            assert_eq!(session.seq, request["seq"]);
            assert_eq!(session.decrypt(&payload).as_deref(), Some(text));
        }
        assert_eq!(session.decrypt(b"short"), None);
        assert_eq!(session.decrypt(&[7; 40]), None);
    }
}

/// A device on 127.0.0.1: [`Fake`] behind its protocol, answering
/// discoveries too.
struct Server {
    fake: Arc<Fake>,
    port: u16,
    protocol: String,
    /// The hash of the account it is tied to.
    auth: Vec<u8>,
    /// Handshakes finished.
    logins: Mutex<usize>,
    unbound: bool,
    keys: Mutex<Vec<String>>,
    /// Ends every session at its next request.
    expire: Mutex<bool>,
    /// Where it answers discoveries from.
    udp: tokio::net::UdpSocket,
    tasks: Mutex<Vec<tokio::task::JoinHandle<()>>>,
}

const USER: &str = "user@example.com";
const PASSWORD: &str = "correct horse";

impl Server {
    async fn start(v: &Value) -> Arc<Self> {
        // The same port for both: tried until one is free for both.
        let (tcp, udp) = loop {
            let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            if let Ok(udp) = tokio::net::UdpSocket::bind(tcp.local_addr().unwrap()).await {
                break (tcp, udp);
            }
        };
        let protocol = v["protocol"].as_str().unwrap().to_owned();
        let version = if protocol == "klap1" {
            Version::V1
        } else {
            Version::V2
        };
        let this = Arc::new(Self {
            fake: Fake::new(&v["replies"]),
            port: tcp.local_addr().unwrap().port(),
            auth: version.auth(USER, PASSWORD),
            protocol,
            logins: Mutex::default(),
            unbound: v["unbound"] == true,
            keys: Mutex::default(),
            expire: Mutex::default(),
            udp,
            tasks: Mutex::default(),
        });
        let server = this.clone();
        let task = tokio::spawn(async move {
            while let Ok((stream, _)) = tcp.accept().await {
                let server = server.clone();
                tokio::spawn(async move {
                    match server.protocol == "xor" {
                        true => server.xor(stream).await,
                        false => server.klap(stream).await,
                    }
                });
            }
        });
        let server = this.clone();
        let announce = tokio::spawn(async move {
            let mut packet = [0; 2048];
            while let Ok((_, from)) = server.udp.recv_from(&mut packet).await {
                let _ = server.udp.send_to(&server.found(), from).await;
            }
        });
        this.tasks.lock().extend([task, announce]);
        this
    }

    /// Off: nothing listens, and nothing is answered.
    fn off(&self) {
        *self.fake.away.lock() = Some(Error::Connection(String::new()));
        self.tasks.lock().drain(..).for_each(|t| t.abort());
    }

    fn found(&self) -> Vec<u8> {
        let info = |key| self.fake.replies.lock().get(key).cloned();
        if self.protocol == "xor" {
            let sysinfo = json!({"system": {"get_sysinfo": info("system.get_sysinfo")}});
            return xor(sysinfo.to_string().as_bytes());
        }
        let info = info("get_device_info")
            .or(info("system.get_sysinfo"))
            .unwrap();
        let result = json!({"error_code": 0, "result": {
            "device_type": info.get("type").unwrap_or(&info["mic_type"]), "device_model": info["model"],
            "mac": info["mac"].as_str().unwrap().replace(':', "-"),
            "mgt_encrypt_schm": {"is_support_https": false, "encrypt_type": if self.protocol.starts_with("aes") {"AES"} else {"KLAP"}, "http_port": self.port,
                                 "lv": if self.protocol.ends_with('1') { 1 } else { 2 }}}});
        [&[2][..], &[0; 15], result.to_string().as_bytes()].concat()
    }

    async fn xor(&self, mut stream: tokio::net::TcpStream) {
        while let Ok(size @ ..=9999) = stream.read_u32().await {
            let mut request = vec![0; size as usize];
            stream.read_exact(&mut request).await.unwrap();
            let request = serde_json::from_slice(&unxor(&request)).unwrap();
            let Ok(reply) = self.fake.exchange(&request) else {
                return;
            };
            stream.write_u32(reply.len() as u32).await.unwrap();
            stream.write_all(&xor(&reply)).await.unwrap();
        }
    }

    fn aes(&self, path: &str, cookie: bool, body: &[u8]) -> Vec<u8> {
        use aes::cipher::{BlockModeDecrypt, BlockModeEncrypt, KeyIvInit, block_padding::Pkcs7};
        use base64::{Engine, engine::general_purpose::STANDARD as B64};
        use rsa::pkcs8::DecodePublicKey;
        let request: Value = serde_json::from_slice(body).unwrap();
        let secret: [u8; 32] =
            std::array::from_fn(|i| if i < 16 { i as u8 } else { (i + 84) as u8 });
        let (key, iv) = secret.split_at(16);
        let result = if request["method"] == "handshake" {
            assert_eq!(path, "/app");
            let pem = request["params"]["key"].as_str().unwrap();
            self.keys.lock().push(pem.to_owned());
            let der = B64.decode(pem.lines().nth(1).unwrap()).unwrap();
            let public = rsa::PublicKey::from_public_key_der(&der).unwrap();
            let wrapped = public
                .encrypt(&mut rand10::rng(), rsa::Pkcs1v15Encrypt, &secret)
                .unwrap();
            json!({"key":B64.encode(wrapped)})
        } else {
            assert!(cookie);
            assert_eq!(request["method"], "securePassthrough");
            let bytes = B64
                .decode(request["params"]["request"].as_str().unwrap())
                .unwrap();
            let clear = cbc::Decryptor::<aes::Aes128>::new_from_slices(key, iv)
                .unwrap()
                .decrypt_padded_vec::<Pkcs7>(&bytes)
                .unwrap();
            let query: Value = serde_json::from_slice(&clear).unwrap();
            let reply = if query["method"] == "login_device" {
                assert_eq!(path, "/app");
                let vectors = vectors(include_str!("vectors/crypto.json"));
                let index = usize::from(self.protocol == "aes2");
                let hash = &vectors["aes"][index]["credentials_hash"];
                let accepted = if self.unbound {
                    let (user, password) = super::wire::SETUP_ACCOUNTS[2];
                    let decode = |s: &str| String::from_utf8(B64.decode(s).unwrap()).unwrap();
                    let account = super::wire::Credentials {
                        username: decode(user),
                        password: decode(password),
                    };
                    super::wire::login_params(&account, index == 1)
                        == query["params"].to_string().as_bytes()
                } else {
                    B64.encode(query["params"].to_string()) == *hash
                };
                if accepted {
                    *self.logins.lock() += 1;
                    json!({"error_code":0,"result":{"token":"a+b"}})
                } else {
                    json!({"error_code":-1501})
                }
            } else {
                assert_eq!(path, "/app?token=a%2Bb");
                if std::mem::take(&mut *self.expire.lock()) {
                    return br#"{"error_code":9999}"#.to_vec();
                }
                self.fake.answer(&query)
            };
            let encrypted = cbc::Encryptor::<aes::Aes128>::new_from_slices(key, iv)
                .unwrap()
                .encrypt_padded_vec::<Pkcs7>(reply.to_string().as_bytes());
            json!({"response":B64.encode(encrypted)})
        };
        json!({"error_code":0,"result":result})
            .to_string()
            .into_bytes()
    }

    async fn klap(&self, stream: tokio::net::TcpStream) {
        let version = if self.protocol == "klap1" {
            Version::V1
        } else {
            Version::V2
        };
        let mut stream = tokio::io::BufStream::new(stream);
        let (mut local, remote) = (Vec::new(), [7; 16]);
        // One session a connection; a real device goes by the cookie.
        let mut session = None;
        loop {
            use tokio::io::AsyncBufReadExt;
            let (mut path, mut size, mut cookie) = (String::new(), 0, false);
            if stream
                .fill_buf()
                .await
                .map_or(true, |b| b.first() != Some(&b'P'))
            {
                return;
            }
            loop {
                let mut line = String::new();
                if stream.read_line(&mut line).await.unwrap_or(0) == 0 {
                    return;
                }
                let line = line.trim_end();
                if let Some(rest) = line.strip_prefix("POST ") {
                    path = rest.split(' ').next().unwrap().to_owned();
                }
                match line.to_ascii_lowercase().split_once(": ") {
                    Some(("content-length", n)) => size = n.parse().unwrap(),
                    Some(("cookie", c)) => cookie = c == "tp_sessionid=abc",
                    _ => {}
                }
                if line.is_empty() {
                    break;
                }
            }
            let mut body = vec![0; size];
            stream.read_exact(&mut body).await.unwrap();
            let refused = || (403, Vec::new());
            let (status, reply) = if self.protocol.starts_with("aes") {
                (200, self.aes(&path, cookie, &body))
            } else {
                match path.split_once("?seq=") {
                    None if path == "/app/handshake1" => {
                        local = body;
                        let proof = version.handshake1(&local, &remote, &self.auth);
                        (200, [&remote[..], &proof].concat())
                    }
                    None if body == version.handshake2(&local, &remote, &self.auth) && cookie => {
                        *self.logins.lock() += 1;
                        session = Some(Session::new(&local, &remote, &self.auth));
                        (200, Vec::new())
                    }
                    Some((_, seq)) if cookie && !std::mem::take(&mut *self.expire.lock()) => {
                        match &mut session {
                            Some(session) => {
                                session.seq = seq.parse().unwrap();
                                let request = session.decrypt(&body).unwrap();
                                let request = serde_json::from_slice(&request).unwrap();
                                let Ok(reply) = self.fake.exchange(&request) else {
                                    return;
                                };
                                session.seq = session.seq.wrapping_sub(1);
                                (200, session.encrypt(&reply))
                            }
                            None => refused(),
                        }
                    }
                    _ => refused(),
                }
            };
            let ttl = if self.unbound { 60 } else { u64::MAX };
            let head = format!(
                "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nSet-Cookie: TP_SESSIONID=abc;TIMEOUT={ttl}\r\n\r\n",
                reply.len()
            );
            stream.write_all(head.as_bytes()).await.unwrap();
            stream.write_all(&reply).await.unwrap();
            stream.flush().await.unwrap();
        }
    }
}

/// Where every discovery is asked: `servers` answer, each from its own
/// port.
async fn finder(servers: &[&Arc<Server>]) -> Arc<Shared> {
    let udp = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let at = udp.local_addr().unwrap();
    let servers: Vec<_> = servers.iter().map(|s| (*s).clone()).collect();
    tokio::spawn(async move {
        let mut packet = [0; 2048];
        while let Ok((_, from)) = udp.recv_from(&mut packet).await {
            for server in &servers {
                let _ = server.udp.send_to(&server.found(), from).await;
            }
        }
    });
    Arc::new(Shared::at(at, Duration::from_millis(150)))
}

fn device(name: &str) -> Value {
    vectors(match name {
        "plug" => include_str!("vectors/plug.json"),
        "strip" => include_str!("vectors/strip.json"),
        "bulb" => include_str!("vectors/bulb.json"),
        "klap_plug" => include_str!("vectors/klap_plug.json"),
        "tapo_plug" => include_str!("vectors/tapo_plug.json"),
        name => panic!("{name}"),
    })
}

fn aes_device(protocol: &str) -> Value {
    let mut v = device("tapo_plug");
    v["protocol"] = json!(protocol);
    let vectors = vectors(include_str!("vectors/crypto.json"));
    let case = &vectors["aes"][usize::from(protocol == "aes2")];
    for stage in ["before", "data"] {
        let d = &mut v["entry"][stage];
        d["connection_parameters"]["encryption_type"] = json!("AES");
        d["connection_parameters"]["login_version"] = case["version"].clone();
        d["credentials_hash"] = case["credentials_hash"].clone();
    }
    v
}

/// Until `done`, for some seconds of real time.
async fn until(what: &str, done: impl Fn() -> bool) {
    for _ in 0..400 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("never: {what}");
}

struct Entry {
    bench: Bench,
    entries: Arc<ConfigEntries>,
    shared: Arc<Shared>,
    task: tokio::task::JoinHandle<()>,
}

impl Entry {
    /// The entry of a vector's device, at `port`, changed by `with`.
    fn start(v: &Value, port: u16, shared: Arc<Shared>, with: impl FnOnce(&mut Value)) -> Self {
        let bench = bench();
        let text = v["entry"]["before"]
            .to_string()
            .replace("19999", &port.to_string());
        let mut data: Value = serde_json::from_str(&text).unwrap();
        with(&mut data);
        let entry = json!({"entry_id": "entry", "domain": "tplink", "title": "Plug", "version": 1,
                           "minor_version": 5, "unique_id": v["entry"]["unique_id"], "data": data});
        let entry = entry.as_object().unwrap().clone();
        let entries = ConfigEntries::in_memory(&bench.hass, vec![entry.clone()]);
        let status = crate::config_entries::Status::new(entries.clone(), "entry");
        let task = super::spawn(&bench.components, entry, &shared, status);
        Self {
            bench,
            entries,
            shared,
            task,
        }
    }

    fn state(&self) -> EntryState {
        self.entries
            .runtime("entry")
            .map_or(EntryState::NotLoaded, |r| r.state)
    }

    fn reason(&self) -> String {
        self.entries
            .runtime("entry")
            .unwrap()
            .reason
            .unwrap_or_default()
            .to_string()
    }

    fn data(&self) -> Value {
        self.entries.get("entry").unwrap()["data"].clone()
    }

    async fn loaded(&self) {
        until("loaded", || self.state() == EntryState::Loaded).await;
    }
}

/// Over each protocol: set up, a command, and what the entry learns.
#[tokio::test]
async fn entries_run_over_each_protocol() {
    for (name, id) in [
        ("plug", "desk_plug"),
        ("klap_plug", "fan_plug"),
        ("tapo_plug", "washer"),
        ("aes1", "washer"),
        ("aes2", "washer"),
    ] {
        let v = if name.starts_with("aes") {
            aes_device(name)
        } else {
            device(name)
        };
        let server = Server::start(&v).await;
        let entry = Entry::start(&v, server.port, finder(&[]).await, |_| {});
        entry.loaded().await;
        let expected = v["entry"]["data"]
            .to_string()
            .replace("19999", &server.port.to_string());
        assert_eq!(
            entry.data(),
            serde_json::from_str::<Value>(&expected).unwrap(),
            "{name}"
        );
        let id = format!("switch.{id}");
        let step = &v["steps"][0];
        assert_eq!(step["call"][2]["entity_id"], id);
        assert_eq!(entry.bench.states(), map(&v["first_states"]), "{name}");
        // The device ends the session: the command gets through all the same.
        *server.expire.lock() = name != "plug";
        entry.bench.call(&step["call"]).await.unwrap();
        assert_eq!(json!(*server.fake.log.lock()), step["log"]);
        assert_eq!(*server.logins.lock(), if name == "plug" { 0 } else { 2 });
        server.fake.change(&step["replies"], false);
        let after = &step["states"][&id]["state"];
        until("changed", || {
            entry.bench.state(&id).as_deref() == after.as_str()
        })
        .await;
        entry.task.abort();
        until("no states", || entry.bench.states().is_empty()).await;
    }
}

#[tokio::test]
async fn a_reused_address_cannot_replace_the_stored_identity() {
    let mut v = device("plug");
    let server = Server::start(&v).await;
    v["entry"]["unique_id"] = json!("00:00:5e:00:53:ff");
    let entry = Entry::start(&v, server.port, finder(&[]).await, |data| {
        data["alias"] = json!("Original plug");
        data["model"] = json!("HS100");
    });
    until("retry", || entry.state() == EntryState::SetupRetry).await;
    assert!(entry.reason().contains("Unexpected device"));
    assert_eq!(entry.data()["alias"], "Original plug");
    assert_eq!(entry.data()["model"], "HS100");
    assert!(entry.bench.states().is_empty());
}

#[tokio::test]
async fn a_device_that_moved_is_found_again() {
    let v = device("tapo_plug");
    let (old, new) = (Server::start(&v).await, Server::start(&v).await);
    old.off();
    let entry = Entry::start(&v, old.port, finder(&[&new]).await, |_| {});
    entry.loaded().await;
    let data = entry.data();
    assert_eq!(data["port"], new.port);
    assert_eq!(data["connection_parameters"]["http_port"], new.port);
    assert_eq!(
        data["credentials_hash"],
        v["entry"]["data"]["credentials_hash"]
    );
}

#[tokio::test]
async fn a_device_that_is_off_is_tried_again() {
    let v = device("plug");
    let server = Server::start(&v).await;
    server.off();
    let entry = Entry::start(&v, server.port, finder(&[]).await, |_| {});
    until("retry", || entry.state() == EntryState::SetupRetry).await;
    let reason = entry.reason();
    assert!(
        reason.starts_with("Unable to communicate with the device connect: "),
        "{reason}"
    );
    assert!(entry.bench.states().is_empty());
}

/// Credentials that don't work are dropped and not told; the next login to
/// any device is tried.
#[tokio::test]
async fn an_entry_waits_for_an_account_that_works() {
    let v = device("tapo_plug");
    let server = Server::start(&v).await;
    let wrong = "d3JvbmcgaGFzaCB3cm9uZyBoYXNoIHdyb25nIGhhc2g=";
    let entry = Entry::start(&v, server.port, finder(&[]).await, |data| {
        data["credentials_hash"] = json!(wrong);
    });
    until("refused", || entry.state() == EntryState::SetupError).await;
    let reason = entry.reason();
    assert!(
        reason.starts_with("Device authentication error connect: "),
        "{reason}"
    );
    assert!(!reason.contains(wrong));
    assert_eq!(entry.data().get("credentials_hash"), None);
    entry.shared.set_account(super::wire::Credentials {
        username: USER.into(),
        password: PASSWORD.into(),
    });
    entry.loaded().await;
    assert_eq!(
        entry.data()["credentials_hash"],
        v["entry"]["data"]["credentials_hash"]
    );
    assert!(!format!("{:?}", entry.shared).contains(PASSWORD));
    assert!(!format!("{:?}", entry.shared.account()).contains(PASSWORD));
}

/// `vectors/config_flow.json`.
#[tokio::test]
async fn the_config_flow_is_has() {
    use crate::flow::schema_json;
    for case in vectors(include_str!("vectors/config_flow.json"))
        .as_array()
        .unwrap()
    {
        let name = case["name"].as_str().unwrap();
        let server = Server::start(&device(case["device"].as_str().unwrap())).await;
        // HA had no discovery here: the device says nothing either.
        server.tasks.lock().remove(1).abort();
        let mut others = Vec::new();
        for other in case["discovered"].as_array().unwrap() {
            others.push(Server::start(&device(other.as_str().unwrap())).await);
        }
        let shared = finder(&others.iter().collect::<Vec<_>>()).await;
        let bench = bench();
        let entries = ConfigEntries::in_memory(&bench.hass, Vec::new());
        let endpoints = crate::Endpoints {
            tplink: shared,
            ..Default::default()
        };
        let flows = Manager::new(
            &bench.hass,
            entries.clone(),
            bench.components.clone(),
            endpoints,
            vec![],
            None,
        );
        let flows = flows.unwrap();
        let port = server.port.to_string();
        let inputs = case["inputs"].as_array().unwrap();
        let mut replies = case["replies"].as_array().unwrap().iter();
        for _ in 0..=usize::from(case["configured"] == true) {
            let mut result = flows.init("tplink", SOURCE_USER).await.unwrap();
            let mut inputs = inputs.iter();
            for expected in replies.by_ref() {
                let expected = expected
                    .to_string()
                    .replace("19999", &port)
                    .replace("192.0.2.7", "127.0.0.1");
                let expected: Value = serde_json::from_str(&expected).unwrap();
                let flow = match result {
                    FlowResult::Options { .. } => panic!("unexpected options flow for {name}"),
                    FlowResult::Form {
                        flow_id,
                        step_id,
                        schema,
                        errors,
                        description_placeholders,
                        ..
                    } => {
                        let mut form = json!({"type": "form", "step_id": step_id, "data_schema": schema_json(schema.as_deref())});
                        if let Some(errors) = errors {
                            form["errors"] = errors
                                .into_iter()
                                .map(|(k, v)| (k.into_owned(), json!(v)))
                                .collect();
                        }
                        if let Some(p) = description_placeholders {
                            form["description_placeholders"] = json!(p);
                        }
                        assert_eq!(form, expected, "{name}");
                        flow_id
                    }
                    FlowResult::Abort { reason, .. } => {
                        assert_eq!(
                            json!({"type": "abort", "reason": reason}),
                            expected,
                            "{name}"
                        );
                        break;
                    }
                    FlowResult::CreateEntry { title, entry, .. } => {
                        assert_eq!(title, expected["title"], "{name}");
                        for key in ["data", "unique_id"] {
                            assert_eq!(entry[key], expected[key], "{name} {key}");
                        }
                        assert_eq!(
                            json!([entry["version"], entry["minor_version"]]),
                            expected["version"]
                        );
                        let id = entry["entry_id"].as_str().unwrap();
                        assert_eq!(entries.runtime(id).unwrap().state, EntryState::Loaded);
                        break;
                    }
                };
                let Some(input) = inputs.next() else { break };
                let input = input.to_string().replace("PORT", &port);
                let input: Map<String, Value> = serde_json::from_str(&input).unwrap();
                result = flows
                    .configure(&flow, Some(input.into_iter().collect()))
                    .await
                    .unwrap();
            }
        }
        assert_eq!(replies.next(), None, "{name}");
    }
}

/// Picked from what a discovery found, and logged in to: a wrong password
/// is told, and an entry that waited for an account has one.
#[tokio::test]
async fn a_found_device_is_logged_in_to() {
    let v = device("tapo_plug");
    let server = Server::start(&v).await;
    let bench = bench();
    let entries = ConfigEntries::in_memory(&bench.hass, Vec::new());
    // DHCP has assigned this plug the address of a different offline device.
    let stale = entries.new_entry(
        "tplink",
        SOURCE_USER,
        "Old plug",
        Some("00:00:5e:00:53:ff"),
        json!({"host":"127.0.0.1","port":server.port})
            .as_object()
            .unwrap()
            .clone(),
    );
    entries.add(stale);
    let endpoints = crate::Endpoints {
        tplink: finder(&[&server]).await,
        ..Default::default()
    };
    let flows = Manager::new(
        &bench.hass,
        entries.clone(),
        bench.components.clone(),
        endpoints,
        vec![],
        None,
    );
    let flows = flows.unwrap();
    let FlowResult::Form { flow_id, .. } = flows.init("tplink", SOURCE_USER).await.unwrap() else {
        panic!("no form");
    };
    let answer = async |input: Value| {
        let input = input.as_object().unwrap().clone();
        flows
            .configure(&flow_id, Some(input.into_iter().collect()))
            .await
            .unwrap()
    };
    answer(json!({"host": ""})).await;
    let shown = answer(json!({"device": "00:00:5e:00:53:10"})).await;
    assert!(matches!(shown, FlowResult::Form { step_id, .. } if step_id == "user_auth_confirm"));
    let FlowResult::Form {
        errors,
        description_placeholders,
        ..
    } = answer(json!({"username": USER, "password": "wrong one"})).await
    else {
        panic!("a wrong password was taken");
    };
    assert_eq!(
        errors,
        Some(vec![("password".into(), "invalid_auth".into())])
    );
    assert!(!format!("{description_placeholders:?}").contains("wrong one"));
    let made = answer(json!({"username": USER, "password": PASSWORD})).await;
    let FlowResult::CreateEntry { entry, .. } = made else {
        panic!("{made:?}");
    };
    // What HA keeps: the hash and not the account.
    assert_eq!(
        entry["data"]["credentials_hash"],
        v["entry"]["data"]["credentials_hash"]
    );
    assert!(!json!(entry).to_string().contains(PASSWORD));
    assert_eq!(entry["data"]["port"], server.port);
}

#[tokio::test]
async fn a_cached_account_wakes_an_entry_at_its_new_address() {
    let v = device("tapo_plug");
    let server = Server::start(&v).await;
    let bench = bench();
    let entries = ConfigEntries::in_memory(&bench.hass, Vec::new());
    let existing = entries.new_entry(
        "tplink",
        SOURCE_USER,
        "Plug",
        Some("00:00:5e:00:53:10"),
        json!({"host":"192.0.2.7","port":server.port})
            .as_object()
            .unwrap()
            .clone(),
    );
    let id = existing["entry_id"].as_str().unwrap().to_owned();
    entries.add(existing);
    crate::config_entries::Status::new(entries.clone(), &id).set(EntryState::SetupError, None);
    let shared = finder(&[&server]).await;
    shared.set_account(super::wire::Credentials {
        username: USER.into(),
        password: PASSWORD.into(),
    });
    let rx = shared.accounts();
    let flows = Manager::new(
        &bench.hass,
        entries.clone(),
        bench.components.clone(),
        crate::Endpoints {
            tplink: shared,
            ..Default::default()
        },
        vec![],
        None,
    )
    .unwrap();
    let FlowResult::Form { flow_id, .. } = flows.init("tplink", SOURCE_USER).await.unwrap() else {
        panic!("no form")
    };
    let input = json!({"host":format!("127.0.0.1:{}",server.port)});
    let result = flows
        .configure(
            &flow_id,
            Some(input.as_object().unwrap().clone().into_iter().collect()),
        )
        .await
        .unwrap();
    assert!(
        matches!(&result, FlowResult::Abort { reason, .. } if reason == "already_configured"),
        "{result:?}"
    );
    assert_eq!(entries.get(&id).unwrap()["data"]["host"], "127.0.0.1");
    assert!(rx.has_changed().unwrap());
}

#[test]
fn an_import_says_which_devices_hars_runs() {
    let entry = |family: &str, encryption: &str, https: bool| {
        let params =
            json!({"device_family": family, "encryption_type": encryption, "https": https});
        let entry = json!({"data": {"host": "192.0.2.7", "connection_parameters": params}});
        super::entry_supported(entry.as_object().unwrap())
    };
    for (family, encryption) in [
        ("IOT.SMARTPLUGSWITCH", "XOR"),
        ("IOT.SMARTBULB", "KLAP"),
        ("SMART.TAPOPLUG", "KLAP"),
        ("SMART.KASASWITCH", "KLAP"),
        ("SMART.TAPOBULB", "KLAP"),
    ] {
        assert!(entry(family, encryption, false), "{family}");
        assert_eq!(entry(family, "AES", false), family.starts_with("SMART."));
        assert!(!entry(family, "AES", true));
        assert!(!entry(family, encryption, true), "{family} https");
    }
    for family in ["SMART.TAPOHUB", "SMART.IPCAMERA", "SMART.TAPOROBOVAC"] {
        assert!(!entry(family, "KLAP", false), "{family}");
    }
    // An old entry says nothing: HA takes it for an older plug.
    let old = json!({"data": {"host": "192.0.2.7"}});
    assert!(super::entry_supported(old.as_object().unwrap()));
}

#[tokio::test(start_paused = true)]
async fn smart_paging_is_bounded_by_items_and_requests() {
    let mut v = vectors(include_str!("vectors/tapo_strip.json"));
    let bench = bench();
    for (sum, why) in [(i64::MAX, "list too large"), (200, "too many pages")] {
        v["replies"]["get_child_device_list"]["sum"] = json!(sum);
        let fake = Fake::new(&v["replies"]);
        let result = Conn::on(Link::fake(fake), true, today(&bench.hass)).await;
        assert!(matches!(result, Err(Error::Device(message)) if message.contains(why)));
    }
}

#[tokio::test(start_paused = true)]
async fn smart_devices_can_refuse_batches_but_accept_individual_queries() {
    let v = device("tapo_plug");
    for code in [-1003, -1006, -88888] {
        let bench = bench();
        let fake = Fake::new(&v["replies"]);
        *fake.batch_error.lock() = Some(code);
        let hub = bench.start(&fake, "00:00:5e:00:53:10").await.unwrap();
        assert_eq!(bench.states(), map(&v["first_states"]));
        hub.stop();
    }
}

#[tokio::test(start_paused = true)]
async fn strip_meter_failure_preserves_switches_and_recovers() {
    let v = device("strip");
    let bench = bench();
    let fake = Fake::new(&v["replies"]);
    let hub = bench.start(&fake, "00:00:5e:00:53:02").await.unwrap();
    let before = bench.states();
    let switch = "switch.bench_strip_kettle";
    let radio = "sensor.bench_strip_radio_current_consumption";
    let kettle = "sensor.bench_strip_kettle_current_consumption";
    let total = "sensor.bench_strip_current_consumption";
    let reading = "8006000000005E00530201/emeter.get_realtime";
    fake.replies.lock()[reading]["power_mw"] = json!(2500);
    *fake.first_meter_error.lock() = Some(Error::Device("meter failed".into()));
    assert_eq!(hub.refresh(true).await, Refreshed::Ok);
    assert_eq!(bench.states()[switch], before[switch]);
    assert_eq!(bench.state(radio).as_deref(), Some("2.5"));
    for id in [kettle, total] {
        assert_eq!(bench.state(id).as_deref(), Some("unavailable"));
    }
    for error in [
        Error::Timeout("late".into()),
        Error::Connection("lost".into()),
    ] {
        *fake.first_meter_error.lock() = Some(error);
        assert_eq!(hub.refresh(true).await, Refreshed::Ok);
        assert_eq!(bench.states()[switch], before[switch]);
        for id in [kettle, radio, total] {
            assert_eq!(bench.state(id).as_deref(), Some("unavailable"));
        }
        *fake.first_meter_error.lock() = None;
        fake.replies.lock()[reading]["power_mw"] = json!(0);
        assert_eq!(hub.refresh(true).await, Refreshed::Ok);
        assert_eq!(bench.states(), before);
    }
    hub.stop();
}

#[tokio::test]
async fn aes_login_is_specific_to_the_selected_device() {
    let v = aes_device("aes2");
    let server = Server::start(&v).await;
    let shared = finder(&[&server]).await;
    shared.set_account(super::wire::Credentials {
        username: USER.into(),
        password: PASSWORD.into(),
    });
    let entry = Entry::start(&v, server.port, shared.clone(), |data| {
        data.as_object_mut().unwrap().remove("credentials_hash");
    });
    until("waiting for explicit login", || {
        entry.state() == EntryState::SetupError
    })
    .await;
    assert_eq!(*server.logins.lock(), 0);
    let flows = Manager::new(
        &entry.bench.hass,
        entry.entries.clone(),
        entry.bench.components.clone(),
        crate::Endpoints {
            tplink: shared,
            ..Default::default()
        },
        vec![],
        None,
    )
    .unwrap();
    let FlowResult::Form { flow_id, .. } = flows.init("tplink", SOURCE_USER).await.unwrap() else {
        panic!("no form")
    };
    let answer = async |input: Value| {
        flows
            .configure(
                &flow_id,
                Some(input.as_object().unwrap().clone().into_iter().collect()),
            )
            .await
            .unwrap()
    };
    let form = answer(json!({"host":format!("127.0.0.1:{}",server.port)})).await;
    assert!(
        matches!(&form,FlowResult::Form{step_id,..} if step_id=="user_auth_confirm"),
        "{form:?}"
    );
    let wrong = answer(json!({"username":USER,"password":"wrong"})).await;
    assert!(
        matches!(wrong,FlowResult::Form{errors:Some(errors),..} if errors[0].1=="invalid_auth")
    );
    let result = answer(json!({"username":USER,"password":PASSWORD})).await;
    assert!(matches!(result,FlowResult::Abort{reason,..} if reason=="already_configured"));
    entry.loaded().await;
    assert_eq!(
        entry.data()["credentials_hash"],
        v["entry"]["data"]["credentials_hash"]
    );
    assert_eq!(*server.logins.lock(), 2);
    entry.task.abort();
    server.off();
}

#[tokio::test]
async fn unbound_aes_tries_setup_without_overwriting_the_imported_login() {
    for (protocol, keep) in [("aes1", false), ("aes2", true)] {
        let mut v = aes_device(protocol);
        v["unbound"] = json!(true);
        let server = Server::start(&v).await;
        let entry = Entry::start(&v, server.port, finder(&[]).await, |data| {
            if !keep {
                data.as_object_mut().unwrap().remove("credentials_hash");
            }
        });
        entry.loaded().await;
        assert_eq!(
            entry.data()["credentials_hash"],
            if keep {
                v["entry"]["data"]["credentials_hash"].clone()
            } else {
                Value::Null
            }
        );
        assert_eq!(*server.logins.lock(), 1);
        let keys = server.keys.lock();
        assert_eq!(keys.len(), 2);
        assert_eq!(keys[0], keys[1]);
        entry.task.abort();
        server.off();
    }
}

async fn add_by_address(
    bench: &Bench,
    entries: Arc<ConfigEntries>,
    shared: Arc<Shared>,
    port: u16,
) -> FlowResult {
    let flows = Manager::new(
        &bench.hass,
        entries,
        bench.components.clone(),
        crate::Endpoints {
            tplink: shared,
            ..Default::default()
        },
        vec![],
        None,
    )
    .unwrap();
    let FlowResult::Form { flow_id, .. } = flows.init("tplink", SOURCE_USER).await.unwrap() else {
        panic!("no form")
    };
    let answer = async |input: Value| {
        flows
            .configure(
                &flow_id,
                Some(input.as_object().unwrap().clone().into_iter().collect()),
            )
            .await
            .unwrap()
    };
    let form = answer(json!({"host":format!("127.0.0.1:{port}")})).await;
    assert!(
        matches!(&form,FlowResult::Form{step_id,..} if step_id=="user_auth_confirm"),
        "{form:?}"
    );
    answer(json!({"username":USER,"password":PASSWORD})).await
}

#[tokio::test]
async fn ignored_devices_can_be_added_by_address() {
    for v in [aes_device("aes2"), device("tapo_plug")] {
        let server = Server::start(&v).await;
        let bench = bench();
        let entries = ConfigEntries::in_memory(&bench.hass, vec![]);
        entries.add(entries.new_entry(
            "tplink",
            "ignore",
            "Ignored",
            Some("00:00:5e:00:53:10"),
            Map::new(),
        ));
        let result = add_by_address(&bench, entries, finder(&[&server]).await, server.port).await;
        assert!(
            matches!(result, FlowResult::CreateEntry { .. }),
            "{result:?}"
        );
        server.off();
    }
}

#[tokio::test]
async fn an_explicit_login_repairs_an_aes_entry_after_a_klap_upgrade() {
    let v = device("tapo_plug");
    let server = Server::start(&v).await;
    let old = Server::start(&aes_device("aes2")).await;
    let shared = finder(&[&server]).await;
    let entry = Entry::start(&aes_device("aes2"), old.port, shared.clone(), |data| {
        data["credentials_hash"] = json!("invalid");
    });
    until("waiting for login", || {
        entry.state() == EntryState::SetupError
    })
    .await;
    let result = add_by_address(&entry.bench, entry.entries.clone(), shared, server.port).await;
    assert!(matches!(result,FlowResult::Abort{reason,..} if reason=="already_configured"));
    entry.loaded().await;
    assert_eq!(
        entry.data()["connection_parameters"]["encryption_type"],
        "KLAP"
    );
    assert_eq!(entry.data()["port"], server.port);
    assert_eq!(
        entry.data()["credentials_hash"],
        v["entry"]["data"]["credentials_hash"]
    );
    entry.task.abort();
    server.off();
    old.off();
}

#[tokio::test(start_paused = true)]
async fn ks240_fan_loss_and_recovery_do_not_affect_the_light() {
    let v = vectors(include_str!("vectors/ks240.json"));
    let bench = bench();
    let fake = Fake::new(&v["replies"]);
    let hub = bench
        .start(&fake, v["entry"]["unique_id"].as_str().unwrap())
        .await
        .unwrap();
    let before = bench.states();
    let mut replies = v["replies"].clone();
    let fan = &mut replies["get_child_device_list"]["child_device_list"][0];
    fan.as_object_mut().unwrap().remove("fan_speed_level");
    fake.change(&replies, false);
    assert_eq!(hub.refresh(false).await, Refreshed::Ok);
    assert_eq!(bench.state("fan.hall_fan").as_deref(), Some("unavailable"));
    assert_eq!(bench.states()["light.hall_lamp"], before["light.hall_lamp"]);
    fake.change(&v["replies"], false);
    assert_eq!(hub.refresh(false).await, Refreshed::Ok);
    assert_eq!(bench.states(), before);
    hub.stop();
    assert!(bench.states().is_empty());
    let call = json!(["fan","turn_off",{"entity_id":"fan.hall_fan"}]);
    let _ = bench.call(&call).await;
    assert!(fake.log.lock().is_empty());
}

#[tokio::test]
async fn a_plug_entry_registers_fan_services_without_a_fan() {
    let v = device("plug");
    let server = Server::start(&v).await;
    let entry = Entry::start(&v, server.port, finder(&[]).await, |_| {});
    entry.loaded().await;
    assert!(
        entry
            .bench
            .hass
            .services()
            .has_service("fan", "set_percentage")
    );
    assert!(
        entry
            .bench
            .states()
            .keys()
            .all(|id| !id.starts_with("fan."))
    );
    entry.task.abort();
    server.off();
}

#[tokio::test(start_paused = true)]
async fn percentage_changes_wait_for_the_next_poll() {
    let v = vectors(include_str!("vectors/ks240.json"));
    let bench = bench();
    let fake = Fake::new(&v["replies"]);
    let hub = bench
        .start(&fake, v["entry"]["unique_id"].as_str().unwrap())
        .await
        .unwrap();
    for service in ["set_percentage", "increase_speed", "decrease_speed"] {
        let mut data = json!({"entity_id":"fan.hall_fan"});
        if service == "set_percentage" {
            data["percentage"] = json!(75);
        }
        bench.call(&json!(["fan", service, data])).await.unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(1), hub.refresh_soon.notified())
                .await
                .is_err()
        );
    }
    assert_eq!(fake.log.lock().len(), 3);
    bench
        .call(&json!(["fan","turn_off",{"entity_id":"fan.hall_fan"}]))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_millis(1), hub.refresh_soon.notified())
        .await
        .unwrap();
    hub.stop();
}
