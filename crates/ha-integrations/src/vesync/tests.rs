//! Against what Home Assistant 2026.6.1 with pyvesync 3.4.2 did with the
//! same replies (`scripts/vectors/vesync.py` writes `vectors/`).

use super::*;
use crate::config_entries::ConfigEntries;
use crate::flow::{FlowResult, Manager, SOURCE_USER};
use crate::light::Profiles;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn vector(name: &str) -> Value {
    let text = match name {
        "setup" => include_str!("vectors/setup.json"),
        "commands" => include_str!("vectors/commands.json"),
        _ => include_str!("vectors/codes.json"),
    };
    serde_json::from_str(text).unwrap()
}

/// VeSync's cloud on 127.0.0.1, answering as the generator's does.
#[derive(Default)]
struct Cloud {
    details: Mutex<Map<String, Value>>,
    /// Requests: region, path, content type and body.
    seen: Mutex<Vec<Value>>,
    /// Refuse the password, and every command.
    refuse: Mutex<bool>,
    /// Error codes to answer with first, by the end of the path.
    first: Mutex<Vec<(&'static str, i64)>>,
    /// An error code for every command to a device.
    broken: Mutex<Option<(&'static str, i64)>>,
    logins: Mutex<u32>,
}

impl Cloud {
    fn reply(&self, region: &str, path: &str, body: &Value) -> Value {
        let ok = |result: Value| json!({"code": 0, "msg": "ok", "traceId": "0", "result": result});
        let error = |code: i64, msg: &str| json!({"code": code, "msg": msg, "result": null});
        let offline = || error(-11_300_030, "device offline");
        {
            let mut first = self.first.lock();
            if let Some(at) = first.iter().position(|(end, _)| path.ends_with(end)) {
                return error(first.remove(at).1, "not now");
            }
        }
        let refuse = *self.refuse.lock();
        if path.ends_with("authByPWDOrOTM") {
            return match refuse {
                true => error(-11_201_022, "wrong"),
                false => ok(json!({"accountID": "fake-account", "authorizeCode": "fake-code"})),
            };
        }
        if path.ends_with("loginByAuthorizeCode4Vesync") {
            let mut logins = self.logins.lock();
            let token = match *logins {
                0 | 1 => "fake-token".to_owned(),
                n => format!("fake-token-{n}"),
            };
            let mut reply = ok(json!({"accountID": "fake-account", "countryCode": "GB",
                "token": token, "bizToken": "fake-biz", "currentRegion": "EU"}));
            if region == "us" {
                reply["code"] = json!(-11_260_022);
            } else {
                *logins += 1;
            }
            return reply;
        }
        if path.ends_with("/devices") {
            let device = |cid: &str, model: &str, name: &str| {
                json!({"cid": cid, "deviceType": model, "deviceName": name,
                    "configModule": format!("module-{cid}"), "uuid": format!("uuid-{cid}")})
            };
            return ok(json!({"list": [
                device("fake-600s", "LAP-C601S-WEU", "Bedroom purifier"),
                device("fake-200s", "Core200S", "Nursery"),
                device("fake-300s", "LAP-C302S-WUSB", "Garage"),
                // Not one of ours: never asked anything.
                device("fake-plug", "ESW15-USA", "Lamp"),
            ]}));
        }
        if path.ends_with("getFirmwareUpdateInfoList") {
            let item = |cid: &Value| {
                json!({"deviceCid": cid, "firmUpdateInfos": [
                    {"currentVersion": "3.0.0", "isMainFw": false},
                    {"currentVersion": "1.0.16", "isMainFw": true}]})
            };
            let list = body["cidList"].as_array().unwrap().iter().map(item);
            return ok(json!({"cidFwInfoList": list.collect::<Vec<_>>()}));
        }
        if let Some((_, code)) = self.broken.lock().filter(|(cid, _)| body["cid"] == *cid) {
            return error(code, "not now");
        }
        let inner = match body["payload"]["method"] == "getPurifierStatus" {
            true => self.details.lock()[body["cid"].as_str().unwrap()].clone(),
            false if refuse => Value::Null,
            false => json!({}),
        };
        match inner {
            Value::Null => offline(),
            inner => ok(json!({"code": 0, "traceId": "0", "result": inner})),
        }
    }

    async fn start() -> (String, Arc<Self>) {
        let cloud = Arc::new(Self {
            details: Mutex::new(vector("setup")["details"].as_object().unwrap().clone()),
            ..Default::default()
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let served = cloud.clone();
        tokio::spawn(async move {
            loop {
                let (mut s, _) = listener.accept().await.unwrap();
                let cloud = served.clone();
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let (head, body) = loop {
                        let mut chunk = [0u8; 4096];
                        match s.read(&mut chunk).await {
                            Ok(n) if n > 0 => buf.extend_from_slice(&chunk[..n]),
                            _ => return,
                        }
                        let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") else {
                            continue;
                        };
                        if let Ok(body) = serde_json::from_slice::<Value>(&buf[end + 4..]) {
                            break (String::from_utf8_lossy(&buf[..end]).into_owned(), body);
                        }
                    };
                    let header = |name: &str| {
                        let mut all = head.lines().filter_map(|l| l.split_once(": "));
                        all.find(|(k, _)| k.eq_ignore_ascii_case(name))
                            .map(|(_, v)| v.to_owned())
                    };
                    assert!(header("user-agent").unwrap().starts_with("hars/"));
                    let path = head.split(' ').nth(1).unwrap();
                    let (region, path) = path[1..].split_once('/').unwrap();
                    let path = format!("/{path}");
                    let reply = cloud.reply(region, &path, &body).to_string();
                    cloud
                        .seen
                        .lock()
                        .push(json!({"region": region, "path": path,
                        "content_type": header("content-type"), "body": body}));
                    let head = format!(
                        "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                        reply.len()
                    );
                    let _ = s.write_all((head + &reply).as_bytes()).await;
                });
            }
        });
        (base, cloud)
    }

    /// What was sent, as the generator writes it.
    fn take(&self) -> Vec<Value> {
        let mut seen = std::mem::take(&mut *self.seen.lock());
        for request in &mut seen {
            let body = request["body"].as_object_mut().unwrap();
            for key in ["traceId", "terminalId"] {
                if let Some(v) = body.get_mut(key) {
                    assert!(v.as_str().unwrap().len() >= 10, "{key}: {v}");
                    *v = json!(format!("<{key}>"));
                }
            }
            if let Some(Value::Array(list)) = body.get_mut("cidList") {
                list.sort_by_key(Value::to_string);
            }
        }
        seen
    }
}

struct Home {
    hass: Hass,
    cloud: Arc<Cloud>,
    store: Arc<ConfigEntries>,
    registry: Arc<Registry>,
    components: Arc<Components>,
    flows: Arc<Manager>,
}

const LOGIN: [(&str, &str); 2] = [
    ("username", "user@example.com"),
    ("password", "fake-password"),
];

impl Home {
    async fn new() -> Self {
        let (base, cloud) = Cloud::start().await;
        let hass = Hass::new();
        hass.set_config(ha_core::config::CoreConfig {
            time_zone: "Europe/London".into(),
            ..Default::default()
        });
        let store = ConfigEntries::in_memory(&hass, vec![]);
        let registry = Registry::in_memory(&hass, Default::default());
        let components = Components::new(&hass, registry.clone(), Profiles::default());
        let endpoints = crate::Endpoints {
            vesync: Some(base),
            ..Default::default()
        };
        // Before the start is over, a retry waits for it instead.
        hass.start();
        let parts = (store.clone(), components.clone());
        let flows = Manager::new(&hass, parts.0, parts.1, endpoints, vec![], None).unwrap();
        Self {
            hass,
            cloud,
            store,
            registry,
            components,
            flows,
        }
    }

    async fn show(&self) -> FlowResult {
        self.flows.init(DOMAIN, SOURCE_USER).await.unwrap()
    }

    async fn answer(&self, flow_id: &str) -> FlowResult {
        let input = LOGIN.map(|(k, v)| (k.to_owned(), json!(v))).to_vec();
        self.flows.configure(flow_id, Some(input)).await.unwrap()
    }

    /// Added from the UI and running; the entry's id.
    async fn added() -> (Self, String) {
        let home = Self::new().await;
        let FlowResult::Form { flow_id, .. } = home.show().await else {
            panic!("no form");
        };
        let FlowResult::CreateEntry { entry, .. } = home.answer(&flow_id).await else {
            panic!("no entry");
        };
        let id = entry["entry_id"].as_str().unwrap().to_owned();
        (home, id)
    }

    fn states(&self) -> Value {
        let all = self.hass.states().all();
        let one = |s: &Arc<ha_core::State>| {
            let id = s.entity_id.as_str().to_owned();
            (id, json!({"state": s.state, "attributes": s.attributes}))
        };
        Value::Object(all.iter().map(one).collect())
    }

    fn state(&self, id: &str) -> String {
        self.states()[id]["state"]
            .as_str()
            .unwrap_or("-")
            .to_owned()
    }

    fn entry_state(&self, id: &str) -> EntryState {
        self.store.runtime(id).unwrap().state
    }

    /// Let the next poll or retry come now, and wait for what it brings.
    async fn pass(&self, seconds: u64, what: &str, done: impl Fn() -> bool) {
        // So that whoever reported the last state is asleep by now.
        tokio::time::sleep(Duration::from_millis(50)).await;
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(seconds)).await;
        tokio::time::resume();
        for _ in 0..500 {
            if done() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("never: {what}");
    }
}

fn form(result: FlowResult) -> (String, Value) {
    let FlowResult::Form {
        flow_id,
        step_id,
        errors,
        schema,
        ..
    } = result
    else {
        panic!("not a form: {result:?}");
    };
    assert_eq!(schema.unwrap().len(), 2);
    let errors: Map<String, Value> = errors
        .unwrap()
        .into_iter()
        .map(|(k, v)| (k.into_owned(), json!(v)))
        .collect();
    let shown = json!({"type": "form", "step_id": step_id, "errors": errors});
    (flow_id, shown)
}

#[tokio::test]
async fn adding_an_account_matches_ha() {
    let want = vector("setup");
    let home = Home::new().await;
    let (flow_id, shown) = form(home.show().await);
    assert_eq!(shown, want["shown"]);
    *home.cloud.refuse.lock() = true;
    let (_, refused) = form(home.answer(&flow_id).await);
    assert_eq!(refused, want["refused"]);
    assert_eq!(json!(home.cloud.take()), want["refused_requests"]);
    *home.cloud.refuse.lock() = false;

    let FlowResult::CreateEntry {
        title,
        version,
        minor_version,
        entry,
        runtime,
        ..
    } = home.answer(&flow_id).await
    else {
        panic!("no entry");
    };
    assert_eq!(runtime.unwrap().state, EntryState::Loaded);
    assert_eq!(
        json!({"type": "create_entry", "title": title, "data": entry["data"],
            "version": version, "minor_version": minor_version}),
        want["created"]
    );
    assert_eq!(entry["unique_id"], want["unique_id"]);

    // The same requests. HA signs in again to set up, and asks the devices
    // side by side; the generator dropped the repeats.
    let sorted = |requests: Vec<Value>| {
        let mut all: Vec<String> = requests.iter().map(Value::to_string).collect();
        all.sort();
        all.dedup();
        all
    };
    let wanted = want["requests"].as_array().unwrap().clone();
    assert_eq!(sorted(home.cloud.take()), sorted(wanted));

    assert_eq!(home.states(), want["states"]);
    let registries = home.components.registries();
    let device = |id: Option<&str>| {
        let found = registries
            .devices
            .iter()
            .find(|d| Some(d.id.as_str()) == id);
        found.unwrap().identifiers[0][1].clone()
    };
    let mut entities: Vec<Value> = registries
        .entities
        .iter()
        .map(|e| {
            let mut row = serde_json::to_value(&**e).unwrap();
            row["device"] = device(e.device_id.as_deref());
            row
        })
        .collect();
    entities.sort_by_key(|e| e["entity_id"].to_string());
    let wanted = want["entities"].as_array().unwrap();
    assert_eq!(entities.len(), wanted.len());
    for (got, want) in entities.iter().zip(wanted) {
        for (key, value) in want.as_object().unwrap() {
            assert_eq!(got[key], *value, "{} {key}", want["entity_id"]);
        }
    }
    for want in want["devices"].as_array().unwrap() {
        let rows = registries.devices.iter();
        let mut rows = rows.map(|d| serde_json::to_value(&**d).unwrap());
        let got = rows.find(|d| d["identifiers"] == want["identifiers"]);
        let got = got.unwrap();
        for (key, value) in want.as_object().unwrap() {
            assert_eq!(got[key], *value, "{} {key}", want["name"]);
        }
    }

    let (flow_id, _) = form(home.show().await);
    let FlowResult::Abort { reason, .. } = home.answer(&flow_id).await else {
        panic!("added twice");
    };
    assert_eq!(json!({"type": "abort", "reason": reason}), want["again"]);
}

/// Every status and every command, with what HA sent and showed.
#[tokio::test]
async fn states_and_commands_match_ha() {
    let want = vector("commands");
    let (base, cloud) = Cloud::start().await;
    let hass = Hass::new();
    let registry = Registry::in_memory(&hass, Default::default());
    let components = Components::new(&hass, registry, Profiles::default());
    components.fans();
    components.switches();
    let shared = Arc::new(Shared {
        hass: hass.clone(),
        api: Api::new(Some(base), LOGIN[0].1, LOGIN[1].1, "Europe/London").unwrap(),
        alive: Mutex::new(true),
    });
    let entry = json!({"entry_id": "one"}).as_object().unwrap().clone();
    let found = fetch(&shared).await.unwrap();
    let bedroom = found[0].clone();
    let entities = build(&components, &shared, &entry, found, &HashMap::new());
    let states = || -> Map<String, Value> {
        let all = hass.states().all();
        let one = |s: &Arc<ha_core::State>| {
            let value = json!({"state": s.state, "attributes": s.attributes});
            (s.entity_id.as_str().to_owned(), value)
        };
        all.iter().map(one).collect()
    };
    let start = async |name: &str| {
        let details = want["polled"][name]["details"].clone();
        cloud.details.lock().insert("fake-600s".into(), details);
        shared.refresh(&bedroom).await.unwrap();
        entities.iter().for_each(|e| e.write());
        cloud.take();
    };
    for (name, polled) in want["polled"].as_object().unwrap() {
        start(name).await;
        assert_eq!(json!(states()), polled["states"], "{name}");
    }
    let calls = want["calls"].as_array().unwrap();
    assert!(calls.len() > 100);
    for case in calls {
        let name = case["start"].as_str().unwrap();
        start(name).await;
        *cloud.refuse.lock() = case["refuse"] == true;
        let (domain, service) = case["call"].as_str().unwrap().split_once('.').unwrap();
        let data = case["data"].as_object().unwrap().clone();
        let result = hass
            .call_service(domain, service, data, None, false, None)
            .await;
        *cloud.refuse.lock() = false;
        let label = format!(
            "{name} refuse={} {} {}",
            case["refuse"], case["call"], case["data"]
        );
        match (&case["error"], result) {
            (Value::Null, Ok(_)) => {}
            (want, Err(e)) => {
                let message = want["message"].as_str().unwrap();
                assert_eq!(e.to_string(), message, "{label}");
                let refused = matches!(e, ServiceError::Failed(_));
                assert_eq!(refused, want["kind"] == "HomeAssistantError", "{label}");
            }
            (want, got) => panic!("{label}: want {want}, got {got:?}"),
        }
        let sent: Vec<Value> = cloud
            .take()
            .iter()
            .map(|r| {
                json!([
                    r["region"],
                    r["path"],
                    r["body"]["cid"],
                    r["body"]["payload"]
                ])
            })
            .collect();
        assert_eq!(json!(sent), case["requests"], "{label}");
        let mut wanted = want["polled"][name]["states"].as_object().unwrap().clone();
        wanted.extend(case["changed"].as_object().unwrap().clone());
        assert_eq!(states(), wanted, "{label}");
    }
}

#[test]
fn error_codes_are_classified_as_the_library_does() {
    for (code, known) in vector("codes").as_object().unwrap() {
        let want = match (known[0].as_str().unwrap(), known[1].as_bool().unwrap()) {
            ("auth_error", _) => Kind::Auth,
            ("token_error", _) => Kind::Token,
            ("rate_limit_error" | "server_error", _) => Kind::Busy,
            (_, false) => Kind::Offline,
            _ => Kind::Other,
        };
        assert_eq!(api::classify(code.parse().unwrap()), want, "{code}");
        // And it says the same, before what VeSync says itself.
        let said = |reply: Value| api::error(reply.as_object().unwrap()).unwrap().1;
        let text = known[2].as_str().unwrap();
        let code: i64 = code.parse().unwrap();
        assert_eq!(said(json!({"code": code, "msg": null})), text, "{code}");
        let inner = json!({"code": 0, "msg": "ok", "result": {"code": code, "msg": "why"}});
        assert_eq!(said(inner), known[3].as_str().unwrap(), "{code}");
    }
    // `parse_error_code` looks inside a reply whose own code is 0.
    let code = |v: Value| api::error_code(v.as_object().unwrap());
    assert_eq!(code(json!({"code": 0, "result": {"code": 0}})), 0);
    assert_eq!(code(json!({"code": 0, "result": {"code": -1}})), -1);
    assert_eq!(code(json!({"code": 5, "result": {"code": -1}})), 5);
    let unknown = json!({"code": -99_000_001, "msg": "odd"});
    let (_, said) = api::error(unknown.as_object().unwrap()).unwrap();
    assert_eq!(said, "Unknown error");
}

/// A poll shows what changed in the VeSync app. A token that expired is
/// renewed, and the request made again with the new one.
#[tokio::test]
async fn polls_and_renews_an_expired_token() {
    let (home, _) = Home::added().await;
    home.cloud.take();
    let fan = "fan.bedroom_purifier";
    assert_eq!(home.state(fan), "on");
    home.cloud.details.lock()["fake-600s"]["enabled"] = json!(false);
    home.cloud.first.lock().push(("bypassV2", -11_001_000));
    home.pass(61, "the poll", || home.state(fan) == "off").await;
    let tokens: Vec<Value> = home
        .cloud
        .take()
        .iter()
        .filter(|r| r["path"].as_str().unwrap().ends_with("bypassV2"))
        .map(|r| r["body"]["token"].clone())
        .collect();
    assert_eq!(tokens[..2], [json!("fake-token"), json!("fake-token-2")]);
}

/// A server error keeps the last readings, as HA does. A refused renewal
/// ends the entry, and it says why.
#[tokio::test]
async fn failures_while_running() {
    let (home, id) = Home::added().await;
    let fan = "fan.bedroom_purifier";
    home.cloud.first.lock().push(("bypassV2", -11_102_000));
    let asked = || home.cloud.first.lock().is_empty();
    home.pass(61, "the failed poll", asked).await;
    assert_eq!(home.state(fan), "on");
    assert_eq!(home.entry_state(&id), EntryState::Loaded);

    *home.cloud.refuse.lock() = true;
    home.cloud.first.lock().push(("bypassV2", -11_001_000));
    let failed = || home.entry_state(&id) == EntryState::SetupError;
    home.pass(61, "the failed login", failed).await;
    assert_eq!(home.state(fan), "unavailable");
    assert_eq!(home.state("sensor.bedroom_purifier_pm2_5"), "unavailable");

    // A reload brings everything back, though the entry wasn't loaded.
    *home.cloud.refuse.lock() = false;
    home.flows.reload(&id).await;
    let loaded = || home.entry_state(&id) == EntryState::Loaded;
    home.pass(0, "the reload", loaded).await;
    assert_eq!(home.state(fan), "on");
    assert_eq!(home.states(), vector("setup")["states"]);
}

/// Only a refused email or password ends the entry: an answer hars doesn't
/// know, at either step of signing in, is asked again at the next poll.
#[tokio::test]
async fn an_unknown_login_error_is_tried_again() {
    for step in ["authByPWDOrOTM", "loginByAuthorizeCode4Vesync"] {
        for code in [-11_000_000, -11_001_000] {
            let (home, id) = Home::added().await;
            let fan = "fan.bedroom_purifier";
            home.cloud.details.lock()["fake-600s"]["enabled"] = json!(false);
            // One for each purifier: every request of this poll fails.
            let fail = [("bypassV2", -11_001_000)].into_iter();
            let fail = fail.chain(std::iter::repeat_n((step, code), 3));
            home.cloud.first.lock().extend(fail);
            let asked = || home.cloud.first.lock().is_empty();
            home.pass(61, "the failed logins", asked).await;
            assert_eq!(home.state(fan), "on", "{step} {code}");
            assert_eq!(home.entry_state(&id), EntryState::Loaded, "{step} {code}");
            home.pass(61, "the next poll", || home.state(fan) == "off")
                .await;
        }
    }
}

/// VeSync's error for one purifier leaves the others running, and it joins
/// them when VeSync answers for it again.
#[tokio::test]
async fn one_failing_device_does_not_stop_the_others() {
    let (home, id) = Home::added().await;
    let (bedroom, nursery) = ("fan.bedroom_purifier", "fan.nursery");
    let nursery_was = home.state(nursery);
    let sensor = "sensor.bedroom_purifier_pm2_5";
    *home.cloud.broken.lock() = Some(("fake-600s", -11_102_000));
    home.flows.reload(&id).await;
    let loaded = || home.entry_state(&id) == EntryState::Loaded;
    home.pass(0, "the reload", loaded).await;
    assert_eq!(home.state(bedroom), "unavailable");
    assert_eq!(home.state(nursery), nursery_was);

    *home.cloud.broken.lock() = None;
    home.pass(61, "the recovery", || home.state(sensor) != "-")
        .await;
    assert_eq!(home.states(), vector("setup")["states"]);

    // A refused account is still the whole entry's.
    *home.cloud.broken.lock() = Some(("fake-600s", -11_201_022));
    home.flows.reload(&id).await;
    let failed = || home.entry_state(&id) == EntryState::SetupError;
    home.pass(0, "the refused reload", failed).await;
    assert_eq!(home.state(nursery), "-");
}

/// VeSync away while setting up is tried again; a wrong password is not.
#[tokio::test]
async fn setup_retries_what_may_pass() {
    for (path, code, want) in [
        ("authByPWDOrOTM", -11_102_000, EntryState::SetupRetry),
        ("/devices", -11_003_000, EntryState::SetupRetry),
        ("authByPWDOrOTM", -11_201_022, EntryState::SetupError),
    ] {
        let (home, id) = Home::added().await;
        home.cloud.first.lock().push((path, code));
        home.flows.reload(&id).await;
        let state = || home.entry_state(&id);
        home.pass(0, "the first attempt", || state() == want).await;
        assert_eq!(home.state("fan.bedroom_purifier"), "-", "{path} {code}");
        if want == EntryState::SetupRetry {
            home.pass(6, "the retry", || state() == EntryState::Loaded)
                .await;
            assert_eq!(home.state("fan.bedroom_purifier"), "on");
        }
    }
}

/// A new name or id reaches the running entity, and its services.
#[tokio::test]
async fn follows_the_registry() {
    let (home, id) = Home::added().await;
    home.components.registry_edit(|| {
        let id = "fan.bedroom_purifier";
        let (patch, follows) = (EntityPatch::default(), &crate::components::follows);
        let moved = home
            .registry
            .rename_entity(id, "fan.cleaner", &patch, follows);
        assert!(moved.is_ok());
    });
    let states = home.states();
    assert_eq!(states["fan.bedroom_purifier"], Value::Null);
    assert_eq!(states["fan.cleaner"]["state"], "on");
    let off = json!({"entity_id": "fan.cleaner"});
    let off = off.as_object().unwrap().clone();
    home.hass
        .call_service("fan", "turn_off", off, None, false, None)
        .await
        .unwrap();
    assert_eq!(home.state("fan.cleaner"), "off");
    // Removed, nothing of it stays.
    home.flows.remove_entry(&id).await;
    assert_eq!(home.states(), json!({}));
}
