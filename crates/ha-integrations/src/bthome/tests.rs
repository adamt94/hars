//! Against what bthome-ble 3.23.2 and Home Assistant's `bthome` made of the
//! same advertisements: `vectors.json` comes from
//! `scripts/vectors/bluetooth.py`.

use super::*;
use crate::bluetooth::Scanner;
use crate::bluetooth::tests::unhex;
use crate::flow::{FlowResult, Manager, SOURCE_USER, schema_json};
use ha_core::{EntityId, Hass};
use ha_registry::{Registries, Registry};
use std::collections::BTreeMap;
use std::time::Duration;

const PROXY: &str = "AA:00:00:00:00:01";
const ADDRESS: &str = "A4:C1:38:8D:18:B2";

fn vectors() -> Value {
    serde_json::from_str(include_str!("vectors.json")).unwrap()
}

/// `raw` as service data in an advertisement, after a name.
fn advert(name: Option<&str>, uuid: &str, data: &[u8]) -> Vec<u8> {
    let mut raw = Vec::new();
    if let Some(name) = name {
        raw.extend([name.len() as u8 + 1, 9]);
        raw.extend(name.as_bytes());
    }
    let short = u16::from_str_radix(&uuid[4..8], 16).unwrap();
    raw.extend([data.len() as u8 + 3, 0x16]);
    raw.extend(short.to_le_bytes());
    raw.extend(data);
    raw
}

#[derive(Default)]
struct Last(Mutex<Option<Arc<Info>>>);

impl Listener for Last {
    fn heard(&self, inbox: &Inbox) {
        while let Some(info) = inbox.take() {
            *self.0.lock() = Some(info);
        }
    }
}

#[test]
fn devices_are_read_as_by_bthome_ble() {
    let start = tokio::time::Instant::now();
    for (title, plan) in vectors()["parsing"].as_object().unwrap() {
        let key = plan["key"].as_str().map(|k| parser::parse_key(k).unwrap());
        let mut parser = Parser::new(key.as_ref());
        for (n, step) in plan["steps"].as_array().unwrap().iter().enumerate() {
            let (sent, expected) = (&step[0], &step[1]);
            let text = |i: usize| sent[i].as_str().unwrap();
            let bluetooth = Arc::<Bluetooth>::default();
            let proxy = bluetooth.join(PROXY, false, false, start).unwrap();
            let address = parse_address(text(1)).unwrap();
            let last = Arc::<Last>::default();
            let _following = bluetooth.follow(address, &last);
            let name = Some(text(2)).filter(|n| *n != text(1) && !n.is_empty());
            let raw = advert(name, text(3), &unhex(text(4)));
            let at = start + Duration::from_secs_f64(sent[0].as_f64().unwrap());
            proxy.heard(address, -60, &raw, at);
            let info = last.0.lock().take().unwrap();
            let update = parser.update(&info);
            if let Some(error) = expected.as_str() {
                // HA logs the exception and has no update.
                assert!(
                    update.readings.is_empty(),
                    "{title} {n}: {error}: {update:?}"
                );
                continue;
            }
            let readings = |binary: bool| {
                let all = update.readings.iter().filter(|r| r.binary == binary);
                let one = |r: &Reading| {
                    let unit = Some(r.unit).filter(|u| !u.is_empty());
                    let v = match binary {
                        true => r.value.clone(),
                        false => json!([r.class, unit, r.value]),
                    };
                    (r.key.to_string(), v)
                };
                Value::Object(all.map(one).collect())
            };
            let events = update.events.iter();
            let events = events.map(|e| (e.key.to_string(), json!([e.kind, e.properties])));
            let device = parser.device.as_ref();
            let told = json!({
                "title": device.map(|d| &d.name),
                "device": device.map(|d| json!([d.name, d.model, d.manufacturer, d.sw_version])),
                "sensors": readings(false),
                "binary": readings(true),
                "events": Value::Object(events.collect()),
                "encrypted": parser.encrypted,
                "verified": parser.verified,
                "downgrade": parser.downgrade,
                "sleepy": parser.sleepy,
            });
            assert_eq!(told, *expected, "{title}, step {n}: {sent}");
        }
    }
}

struct Home {
    hass: Hass,
    registry: Arc<Registry>,
    entries: Arc<ConfigEntries>,
    components: Arc<Components>,
    proxy: Scanner,
    fired: tokio::sync::broadcast::Receiver<Arc<Event>>,
    task: tokio::task::JoinHandle<()>,
    /// It has asked for a key.
    asked: bool,
}

impl Drop for Home {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn entry(data: &Value) -> Map<String, Value> {
    let entry = json!({
        "entry_id": "bthome1", "domain": DOMAIN, "title": "Test", "version": 1,
        "minor_version": 1, "unique_id": ADDRESS, "data": data,
    });
    entry.as_object().unwrap().clone()
}

async fn settle() {
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
}

impl Home {
    async fn start(data: &Value, us: bool, registries: Registries, stored: Option<&Value>) -> Self {
        let hass = Hass::new();
        if us {
            let mut config = (*hass.config()).clone();
            config.unit_system_v2 = "us_customary".into();
            hass.set_config(config);
        }
        let registry = Registry::in_memory(&hass, registries);
        let entry = entry(data);
        let entries = ConfigEntries::in_memory(&hass, vec![entry.clone()]);
        let components = Components::new(&hass, registry.clone(), Default::default());
        let bluetooth = components.bluetooth.clone();
        if let Some(stored) = stored {
            bluetooth.restore.stopped(&hass, "bthome1", stored.clone());
        }
        let now = tokio::time::Instant::now();
        let proxy = bluetooth.join(PROXY, false, false, now).unwrap();
        let status = Status::new(entries.clone(), "bthome1");
        let fired = hass.bus().subscribe();
        let ready = hass.setup_guard();
        let task = tokio::spawn(run(components.clone(), entry, ready, status));
        settle().await;
        Self {
            hass,
            registry,
            entries,
            components,
            proxy,
            fired,
            task,
            asked: false,
        }
    }

    async fn stop(&mut self) -> Value {
        self.task.abort();
        settle().await;
        let restore = &self.components.bluetooth.restore;
        restore.take(&self.hass, None, "bthome1").await.unwrap()
    }

    async fn send(&self, raw: &[u8]) {
        let address = parse_address(ADDRESS).unwrap();
        self.proxy
            .heard(address, -60, raw, tokio::time::Instant::now());
        settle().await;
    }

    fn shown(&self, id: &str) -> String {
        let state = self.hass.states().get(&EntityId::parse(id).unwrap());
        state.map_or("none".into(), |s| s.state.to_string())
    }

    /// As the script's `look`.
    fn look(&mut self) -> Value {
        let registries = self.registry.snapshot();
        let sorted = |v: &[Value]| {
            let mut v = v.to_vec();
            v.sort_by_key(Value::to_string);
            v
        };
        let device = |d: &Arc<ha_registry::Device>| {
            json!({"identifiers": sorted(&d.identifiers), "connections": sorted(&d.connections),
                   "name": d.name, "manufacturer": d.manufacturer, "model": d.model,
                   "sw_version": d.sw_version})
        };
        let row = |e: &Arc<ha_registry::Entity>| {
            let v = serde_json::to_value(&**e).unwrap();
            let mut out = Map::new();
            for key in [
                "entity_id",
                "unique_id",
                "original_name",
                "original_device_class",
                "unit_of_measurement",
                "capabilities",
                "entity_category",
                "translation_key",
                "supported_features",
                "has_entity_name",
                "disabled_by",
                "options",
            ] {
                out.insert(key.into(), v[key].clone());
            }
            Value::Object(out)
        };
        let mut rows: Vec<Value> = registries.entities.iter().map(row).collect();
        rows.sort_by_key(|r| r["entity_id"].to_string());
        let mut states = BTreeMap::new();
        for s in self.hass.states().all() {
            let mut state = s.state.to_string();
            if s.entity_id.domain() == "event" && state != "unknown" && state != "unavailable" {
                state = "a time".into();
            }
            states.insert(s.entity_id.to_string(), json!([state, s.attributes]));
        }
        let mut events = Vec::new();
        while let Ok(event) = self.fired.try_recv() {
            if let EventKind::Custom { name, data } = &event.kind
                && *name == "bthome_ble_event"
            {
                let mut data = data.clone();
                let device = data.as_object_mut().unwrap().remove("device_id");
                assert_eq!(device, Some(json!(registries.devices[0].id)));
                events.push(data);
            }
        }
        let mut data = self.entries.list().unwrap()[0]["data"].clone();
        if let Some(known) = data.get_mut("known_events") {
            known.as_array_mut().unwrap().sort_by_key(Value::to_string);
        }
        self.asked |= self.entries.reauth.lock().take("bthome1");
        json!({"devices": registries.devices.iter().map(device).collect::<Vec<_>>(),
               "rows": rows, "states": states, "events": events, "entry": data,
               "flows": vec!["reauth"; self.asked.into()]})
    }
}

/// Where two values differ, with numbers equal as Python's are.
fn differ(at: &str, a: &Value, b: &Value, out: &mut Vec<String>) {
    match (a, b) {
        (Value::Object(x), Value::Object(y)) => {
            let keys: std::collections::BTreeSet<_> = x.keys().chain(y.keys()).collect();
            for k in keys {
                let none = json!("(nothing)");
                let (a, b) = (x.get(k).unwrap_or(&none), y.get(k).unwrap_or(&none));
                differ(&format!("{at}.{k}"), a, b, out);
            }
        }
        (Value::Array(x), Value::Array(y)) if x.len() == y.len() => {
            for (i, (a, b)) in x.iter().zip(y).enumerate() {
                differ(&format!("{at}[{i}]"), a, b, out);
            }
        }
        _ if a == b => {}
        _ => out.push(format!("{at}: {a} for {b}")),
    }
}

#[tokio::test(start_paused = true)]
async fn entries_do_as_in_home_assistant() {
    let mut wrong = Vec::new();
    for (title, plan) in vectors()["entries"].as_object().unwrap() {
        let us = plan["us"] == true;
        let mut home = Home::start(&plan["data"], us, Registries::default(), None).await;
        for (n, step) in plan["steps"].as_array().unwrap().iter().enumerate() {
            tokio::time::advance(Duration::from_secs(10)).await;
            match step[0].as_str().unwrap() {
                "none" => {}
                "gone" => tokio::time::sleep(Duration::from_secs(1000)).await,
                "restart" => {
                    let stored = home.stop().await;
                    differ(title, &stored, &plan["stored"]["bthome1"], &mut wrong);
                    let data = home.entries.list().unwrap()[0]["data"].clone();
                    let registries = (*home.registry.snapshot()).clone();
                    home = Home::start(&data, us, registries, Some(&stored)).await;
                }
                raw => home.send(&unhex(raw)).await,
            }
            let seen = home.look();
            if !step[1].is_null() {
                differ(&format!("{title} {n}"), &seen, &step[1], &mut wrong);
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "{} differ\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

const HUMID: &[u8] = &[0x08, 0x16, 0xd2, 0xfc, 0x40, 0x02, 0xca, 0x09, 0x00];
const TEMPERATURE: &str = "sensor.bthome_sensor_18b2_temperature";

#[tokio::test(start_paused = true)]
async fn a_device_comes_and_goes() {
    let none = Registries::default();
    let home = Home::start(&json!({}), false, none, None).await;
    home.send(HUMID).await;
    assert_eq!(home.shown(TEMPERATURE), "25.06");
    tokio::time::sleep(Duration::from_secs(899)).await;
    assert_eq!(home.shown(TEMPERATURE), "25.06");
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(home.shown(TEMPERATURE), "unavailable");
    home.send(HUMID).await;
    assert_eq!(home.shown(TEMPERATURE), "25.06");
    // It is watched again.
    tokio::time::sleep(Duration::from_secs(901)).await;
    assert_eq!(home.shown(TEMPERATURE), "unavailable");
}

#[tokio::test(start_paused = true)]
async fn a_renamed_entity_is_written_under_its_new_id() {
    let none = Registries::default();
    let home = Home::start(&json!({}), false, none, None).await;
    home.send(HUMID).await;
    let follows = &crate::components::follows;
    let rename = || {
        let registry = &home.registry;
        registry.rename_entity(TEMPERATURE, "sensor.porch", &Default::default(), follows)
    };
    assert!(home.components.registry_edit(rename).is_ok());
    settle().await;
    assert_eq!(home.shown(TEMPERATURE), "none");
    assert_eq!(home.shown("sensor.porch"), "25.06");
    let mut colder = HUMID.to_vec();
    colder[6] = 0xcb;
    home.send(&colder).await;
    assert_eq!(home.shown("sensor.porch"), "25.07");
}

#[tokio::test(start_paused = true)]
async fn nothing_is_written_after_the_entry_stopped() {
    let none = Registries::default();
    let mut home = Home::start(&json!({}), false, none, None).await;
    home.send(HUMID).await;
    home.stop().await;
    let mut colder = HUMID.to_vec();
    colder[6] = 0xcb;
    home.send(&colder).await;
    assert_eq!(home.shown(TEMPERATURE), "25.06");
    assert!(!home.proxy.want.borrow().listen);
}

#[tokio::test(start_paused = true)]
async fn a_wrong_key_is_a_setup_error() {
    let data = json!({"bindkey": "not a key"});
    let home = Home::start(&data, false, Registries::default(), None).await;
    let state = home.entries.runtime("bthome1").unwrap().state;
    assert_eq!(state, EntryState::SetupError);
}

fn told(result: &FlowResult) -> Value {
    match result {
        FlowResult::Form {
            step_id,
            schema,
            errors,
            description_placeholders,
            ..
        } => {
            let mut told = json!({"type": "form", "step_id": step_id,
                                  "data_schema": schema_json(schema.as_deref())});
            if step_id == "get_encryption_key" {
                let errors = errors.iter().flatten();
                let errors = errors.map(|(k, v)| (k.to_string(), json!(v)));
                told["errors"] = Value::Object(errors.collect());
                told["description_placeholders"] = json!(description_placeholders);
            }
            told
        }
        FlowResult::Abort { reason, .. } => json!({"type": "abort", "reason": reason}),
        FlowResult::CreateEntry { title, entry, .. } => {
            json!({"type": "create_entry", "title": title, "data": entry["data"]})
        }
        other => panic!("{other:?}"),
    }
}

fn manager(home: &Home) -> Arc<Manager> {
    let (hass, entries) = (&home.hass, home.entries.clone());
    let components = home.components.clone();
    Manager::new(
        hass,
        entries,
        components,
        Default::default(),
        Vec::new(),
        None,
    )
    .unwrap()
}

async fn answer(flows: &Arc<Manager>, flow: &FlowResult, input: &Value) -> FlowResult {
    let FlowResult::Form { flow_id, .. } = flow else {
        panic!("no form: {flow:?}");
    };
    let input = input.as_object().unwrap().clone().into_iter().collect();
    flows.configure(flow_id, Some(input)).await.unwrap()
}

#[tokio::test(start_paused = true)]
async fn devices_are_added_as_in_home_assistant() {
    for (title, plan) in vectors()["flow"].as_object().unwrap() {
        let hass = Hass::new();
        let registry = Registry::in_memory(&hass, Default::default());
        let entries = ConfigEntries::in_memory(&hass, Vec::new());
        let components = Components::new(&hass, registry, Default::default());
        let now = tokio::time::Instant::now();
        let proxy = components.bluetooth.join(PROXY, false, false, now).unwrap();
        let ends = Default::default();
        let flows = Manager::new(&hass, entries.clone(), components, ends, Vec::new(), None);
        let flows = flows.unwrap();
        let looking = tokio::spawn({
            let flows = flows.clone();
            async move { flows.init(DOMAIN, SOURCE_USER).await.unwrap() }
        });
        settle().await;
        for advert in plan["adverts"].as_array().unwrap() {
            let address = parse_address(advert[0].as_str().unwrap()).unwrap();
            let raw = unhex(advert[1].as_str().unwrap());
            proxy.heard(address, -60, &raw, tokio::time::Instant::now());
        }
        let mut result = looking.await.unwrap();
        let mut replies = vec![told(&result)];
        for input in plan["answers"].as_array().unwrap() {
            result = answer(&flows, &result, input).await;
            replies.push(told(&result));
        }
        assert_eq!(json!(replies), plan["replies"], "{title}");
    }
}

#[tokio::test(start_paused = true)]
async fn an_entry_gets_another_key() {
    let plan = &vectors()["entries"]["encrypted, no key"];
    let home = Home::start(&json!({}), false, Registries::default(), None).await;
    home.send(&unhex(plan["steps"][0][0].as_str().unwrap()))
        .await;
    let flows = manager(&home);
    settle().await;
    let asked = flows.progress();
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0]["context"]["source"], "reauth");
    let form = flows.configure(asked[0]["flow_id"].as_str().unwrap(), None);
    let form = form.await.unwrap();
    assert_eq!(told(&form)["step_id"], "get_encryption_key");
    let key = vectors()["entries"]["encrypted"]["data"]["bindkey"].clone();
    let done = answer(&flows, &form, &json!({"bindkey": key})).await;
    assert_eq!(
        told(&done),
        json!({"type": "abort", "reason": "reauth_successful"})
    );
    assert_eq!(home.entries.list().unwrap()[0]["data"]["bindkey"], key);
}

#[tokio::test]
async fn last_readings_are_kept_in_home_assistants_file() {
    let dir = std::env::temp_dir().join(format!("hars-bthome-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let hass = Hass::new();
    let plan = &vectors()["entries"]["sensor"];
    let path = dir.join(".storage");
    std::fs::create_dir_all(&path).unwrap();
    let path = path.join("bluetooth.passive_update_processor");
    let file = json!({"version": 1, "minor_version": 1,
                      "key": "bluetooth.passive_update_processor", "data": plan["stored"]});
    std::fs::write(&path, file.to_string()).unwrap();

    struct Fixed(Value);
    impl Keeps for Fixed {
        fn stored(&self) -> Value {
            self.0.clone()
        }
    }
    let bluetooth = Bluetooth::default();
    let restore = &bluetooth.restore;
    let at = Some(dir.clone());
    let had = restore.take(&hass, at, "bthome1").await.unwrap();
    assert_eq!(had, plan["stored"]["bthome1"]);
    let fixed: Arc<dyn Keeps> = Arc::new(Fixed(json!({"new": 1})));
    restore.add("bthome1", Arc::downgrade(&fixed));
    // An entry stops before the last write.
    hass.begin_stop();
    restore.stopped(&hass, "bthome1", json!({"last": 1}));
    hass.finish_stop().await;
    let written: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(written["data"], json!({"bthome1": {"last": 1}}));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_device_with_learned_interval_becomes_unavailable_on_time() {
    let home = Home::start(&json!({}), false, Registries::default(), None).await;
    // Sixteen identical advertisements 10 seconds apart teach a 10 s interval
    // (expiry = 150 + 195 = 345 s, not the 900 s fallback).
    for i in 0..16 {
        if i > 0 {
            tokio::time::sleep(Duration::from_secs(10)).await;
        }
        home.send(HUMID).await;
    }
    assert_eq!(home.shown(TEMPERATURE), "25.06");
    tokio::time::sleep(Duration::from_secs(194)).await;
    assert_eq!(home.shown(TEMPERATURE), "25.06");
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(home.shown(TEMPERATURE), "unavailable");
}

#[tokio::test(start_paused = true)]
async fn replayed_encrypted_events_stay_blocked_after_auth_failures() {
    // Encrypted BTHome v2 button press (0x3a 0x01) for ADDRESS + KEY at counter
    // 200, followed by two wrong-key frames at counters 201 and 202.
    let plan = &vectors()["entries"]["encrypted"];
    let btn_200 = unhex("0e16d2fc412db7c80000008d9700c7");
    let bad_201 = unhex("0e16d2fc410ee7c9000000ab43ff14");
    let bad_202 = unhex("0e16d2fc41786eca00000065821b39");
    let mut home = Home::start(&plan["data"], false, Registries::default(), None).await;

    // Counter 200 is accepted and fires one button press event.
    home.send(&btn_200).await;
    let first = home.look();
    assert_eq!(first["events"].as_array().unwrap().len(), 1);
    assert_eq!(first["events"][0]["event_type"], "press");
    assert!(first["flows"].as_array().unwrap().is_empty());

    // Advance past REPEATS and send two bad packets to clear `verified`.
    tokio::time::sleep(Duration::from_secs(10)).await;
    home.send(&bad_201).await;
    home.send(&bad_202).await;
    let after_fail = home.look();
    assert!(after_fail["events"].as_array().unwrap().is_empty());
    assert_eq!(after_fail["flows"], json!(["reauth"]));

    // Replaying the previously authenticated button press must remain blocked
    // (no second event fired) even though `verified` was cleared.
    tokio::time::sleep(Duration::from_secs(10)).await;
    home.send(&btn_200).await;
    let replayed = home.look();
    assert!(replayed["events"].as_array().unwrap().is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_dismissed_reauth_flow_reopens_on_next_failed_advertisement() {
    let plan = &vectors()["entries"]["encrypted, no key"];
    let sealed = unhex(plan["steps"][0][0].as_str().unwrap());
    let home = Home::start(&json!({}), false, Registries::default(), None).await;
    let flows = manager(&home);
    home.send(&sealed).await;
    settle().await;
    let asked = flows.progress();
    assert_eq!(asked.len(), 1);
    let flow_id = asked[0]["flow_id"].as_str().unwrap().to_owned();
    // Dismissing the reauth flow removes it; a later failed packet reopens one.
    flows.abort(&flow_id).unwrap();
    assert!(flows.progress().is_empty());
    // Send a different encrypted packet (different counter/bytes) so Bluetooth
    // manager delivers it as new data.
    let other = unhex(
        vectors()["entries"]["encrypted"]["steps"][2][0]
            .as_str()
            .unwrap(),
    );
    home.send(&other).await;
    settle().await;
    let reopened = flows.progress();
    assert_eq!(reopened.len(), 1);
    assert_eq!(reopened[0]["context"]["source"], "reauth");
    assert_ne!(reopened[0]["flow_id"].as_str().unwrap(), flow_id);
}

#[tokio::test(start_paused = true)]
async fn advertisements_during_shutdown_are_ignored() {
    let mut home = Home::start(&json!({}), false, Registries::default(), None).await;
    home.send(HUMID).await;
    assert_eq!(home.shown(TEMPERATURE), "25.06");
    let button = unhex(
        vectors()["entries"]["button"]["steps"][0][0]
            .as_str()
            .unwrap(),
    );

    // During `Stopping` (after `begin_stop`).
    home.hass.begin_stop();
    home.send(&button).await;
    let seen = home.look();
    assert_eq!(home.shown(TEMPERATURE), "25.06");
    assert!(seen["events"].as_array().unwrap().is_empty());
    assert_eq!(seen["entry"], json!({}));

    // Also during `homeassistant_close`, when `CoreState` transitions to `NotRunning`.
    let saw_not_running = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = saw_not_running.clone();
    let hass_close = home.hass.clone();
    let bt = home.components.bluetooth.clone();
    let close_button = button.clone();
    home.hass.on_close("late-ble", move || async move {
        assert_eq!(hass_close.core_state(), ha_core::CoreState::NotRunning);
        assert!(hass_close.is_stopping());
        flag.store(true, std::sync::atomic::Ordering::Release);
        let proxy = bt
            .join(
                "AA:00:00:00:00:99",
                false,
                false,
                tokio::time::Instant::now(),
            )
            .unwrap();
        proxy.heard(
            parse_address(ADDRESS).unwrap(),
            -50,
            &close_button,
            tokio::time::Instant::now(),
        );
    });
    home.hass.finish_stop().await;
    assert!(saw_not_running.load(std::sync::atomic::Ordering::Acquire));
    let seen = home.look();
    assert_eq!(home.shown(TEMPERATURE), "25.06");
    assert!(seen["events"].as_array().unwrap().is_empty());
    assert_eq!(seen["entry"], json!({}));
}

#[tokio::test(start_paused = true)]
async fn mixed_version_advertisements_keep_service_order() {
    let mut home = Home::start(&json!({}), false, Registries::default(), None).await;
    // 1. BTHome v2 temperature 25.06 °C (service 0xfcd2).
    home.send(HUMID).await;
    assert_eq!(home.shown(TEMPERATURE), "25.06");
    assert!(home.look()["events"].as_array().unwrap().is_empty());

    // 2. BTHome v1 button press (service 0x181c: length=2, obj=0x3a, press=0x01).
    let v1_button = advert(
        None,
        "0000181c-0000-1000-8000-00805f9b34fb",
        &[0x02, 0x3a, 0x01],
    );
    home.send(&v1_button).await;

    // 3. Updated BTHome v2 temperature 25.07 °C (service 0xfcd2). Updating the
    //    existing 0xfcd2 service must preserve its insertion order ahead of
    //    0x181c so the temperature updates and no stale v1 button is emitted.
    let mut warmer = HUMID.to_vec();
    warmer[6] = 0xcb;
    home.send(&warmer).await;
    let seen = home.look();
    assert_eq!(home.shown(TEMPERATURE), "25.07");
    assert!(seen["events"].as_array().unwrap().is_empty());
}
