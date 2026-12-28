//! The flows of an entry that exists (reauthentication, reconfigure and
//! options) and a node's log, against vectors of HA 2026.6.1's run.

use super::super::logs;
use super::*;
use crate::flow::{SOURCE_REAUTH, SOURCE_USER};

/// The devices of the vector script, by the port the vectors name.
fn devices() -> HashMap<u16, FakeNode> {
    let node = |name: &str, last: &str, psk: Option<&str>, password: &str| {
        let title = match name {
            "plain-node" => "Plain Node",
            "enc-node" => "Enc Node",
            "pw-node" => "Pw Node",
            _ => "Other Node",
        };
        let mac = format!("AA:BB:CC:DD:EE:{last}");
        let psk = psk.map(|psk| noise::decode_psk(psk).unwrap());
        minimal_node(name, title, &mac, !password.is_empty(), psk, password)
    };
    HashMap::from([
        (6051, node("plain-node", "11", None, "")),
        (6052, node("enc-node", "12", Some(TEST_PSK), "")),
        (6053, node("pw-node", "13", None, "secret-password")),
        (6054, node("other-node", "14", None, "")),
        (6055, node("plain-node", "15", None, "")),
    ])
}

/// The vectors with our ports.
fn vectors() -> Value {
    let mut text = include_str!("../vectors/entry_flows.json").to_owned();
    for (name, port) in [
        ("plain", "6051"),
        ("enc", "6052"),
        ("pw", "6053"),
        ("other", "6054"),
        ("twin", "6055"),
    ] {
        text = text.replace(&format!("\"<port_{name}>\""), port);
    }
    serde_json::from_str(&text).unwrap()
}

fn manager(
    hass: &Hass,
    nodes: HashMap<u16, FakeNode>,
    stored: Vec<Map<String, Value>>,
) -> (Arc<Manager>, Arc<ConfigEntries>) {
    let registry = Registry::in_memory(hass, Registries::default());
    let components = Components::new(hass, registry, Profiles::default());
    let entries = ConfigEntries::in_memory(hass, stored);
    let endpoints = Endpoints {
        esphome: FakeNode::dialer(nodes),
        ..Endpoints::default()
    };
    let flows = Manager::new(
        hass,
        entries.clone(),
        components,
        endpoints,
        Vec::new(),
        None,
    );
    (flows.unwrap(), entries)
}

fn stored(entry: &Value, id: &str) -> Map<String, Value> {
    let mut entry = entry.as_object().unwrap().clone();
    for (key, value) in [("entry_id", id), ("domain", DOMAIN), ("source", "user")] {
        entry.insert(key.into(), value.into());
    }
    entry.insert("version".into(), json!(1));
    entry.insert("minor_version".into(), json!(1));
    entry
}

/// A reply as the vectors have it, its flow's id and its handler.
fn reply(result: FlowResult) -> (Value, String, String) {
    match result {
        FlowResult::Form {
            flow_id,
            handler,
            step_id,
            schema,
            errors,
            description_placeholders,
        } => {
            let errors = errors.map(|e| e.into_iter().collect::<HashMap<_, _>>());
            let shown = json!({
                "type": "form",
                "data_schema": crate::flow::schema_json(schema.as_deref()),
                "errors": errors,
                "description_placeholders": description_placeholders,
                "last_step": null,
                "preview": null,
                "step_id": step_id,
            });
            (shown, flow_id, handler.into())
        }
        FlowResult::Abort {
            flow_id,
            handler,
            reason,
            description_placeholders,
            ..
        } => {
            let shown = json!({
                "type": "abort",
                "reason": reason,
                "description_placeholders": description_placeholders,
            });
            (shown, flow_id, handler.into())
        }
        FlowResult::Options { flow_id, handler } => {
            let shown = json!({
                "type": "create_entry",
                "description": null,
                "description_placeholders": null,
                "title": "",
            });
            (shown, flow_id, handler)
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn flows_of_an_entry_match_ha_vectors() {
    for (name, v) in vectors().as_object().unwrap() {
        let hass = Hass::new();
        let rows = v["entries"].as_array().unwrap().iter().enumerate();
        let rows = rows.map(|(i, e)| stored(e, &format!("e{i}"))).collect();
        let (flows, entries) = manager(&hass, devices(), rows);
        let source = v["source"].as_str().unwrap();
        let reauth = source == SOURCE_REAUTH;
        let mut result = match source {
            "options" => flows.init_options("e0").await,
            "reconfigure" => flows.init_reconfigure(DOMAIN, "e0".into()).await,
            _ => flows.init_reauth("e0").await,
        };
        let handler = if source == "options" { "e0" } else { DOMAIN };
        let mut answers = v["answers"].as_array().unwrap().iter();
        for (i, want) in v["replies"].as_array().unwrap().iter().enumerate() {
            let (got, flow_id, of) = reply(result.unwrap());
            assert_eq!(got, *want, "{name} {i}");
            assert_eq!(of, handler, "{name} {i}");
            let shown = flows.progress();
            if want["type"] == "form" && reauth {
                assert_eq!(shown.len(), 1, "{name} {i}");
                let context = &shown[0]["context"];
                assert_eq!(context["source"], SOURCE_REAUTH);
                assert_eq!(context["entry_id"], "e0");
                assert_eq!(
                    context["title_placeholders"], v["title_placeholders"][i],
                    "{name} {i}"
                );
            } else {
                assert_eq!(shown, Vec::<Value>::new(), "{name} {i}");
            }
            let Some(answer) = answers.next() else { break };
            let answer = answer.as_object().unwrap().clone();
            result = flows
                .configure(&flow_id, Some(answer.into_iter().collect()))
                .await;
        }
        assert_eq!(flows.in_progress(), 0, "{name}");
        for (i, want) in v["after"].as_array().unwrap().iter().enumerate() {
            let got = entries.get(&format!("e{i}")).unwrap();
            for key in ["data", "options", "title", "unique_id"] {
                assert_eq!(got[key], want[key], "{name}: {key} of {i}");
            }
        }
    }
}

/// A Bluetooth option an imported entry has isn't on the form, and stays.
#[tokio::test]
async fn saving_the_options_keeps_what_the_form_lacks() {
    let hass = Hass::new();
    let vectors = vectors();
    let mut entry = stored(&vectors["options_new"]["entries"][0], "e0");
    entry["options"]["bluetooth_scanning_mode"] = json!("active");
    let (flows, entries) = manager(&hass, devices(), vec![entry]);
    let (_, id, _) = reply(flows.init_options("e0").await.unwrap());
    let answer = vec![
        ("allow_service_calls".into(), json!(true)),
        ("subscribe_logs".into(), json!(true)),
    ];
    flows.configure(&id, Some(answer)).await.unwrap();
    assert_eq!(
        entries.get("e0").unwrap()["options"],
        json!({"allow_service_calls": true, "subscribe_logs": true,
               "bluetooth_scanning_mode": "active"})
    );
}

/// A running entry whose node wants another key asks the user, once, and
/// connects when it has the key. No other flow drops it, and reloading or
/// removing the entry ends it.
#[tokio::test]
async fn a_refused_key_asks_the_user_and_the_answer_connects() {
    let hass = Hass::new();
    let vectors = vectors();
    let entry = stored(&vectors["reauth_key"]["entries"][0], "e0");
    let nodes = devices();
    let node = nodes[&6052].clone();
    let (flows, entries) = manager(&hass, nodes, Vec::new());
    flows.run_entry(entry);
    yield_until(|| flows.progress().len() == 1).await;
    let shown = flows.progress();
    assert_eq!(shown[0]["step_id"], "reauth_confirm");
    entries.reauth.lock().request("e0".into());
    let reconfigure = flows.init_reconfigure(DOMAIN, "e0".into()).await;
    let (_, reconfigure, _) = reply(reconfigure.unwrap());
    flows.init(DOMAIN, SOURCE_USER).await.unwrap();
    assert_eq!(flows.progress(), shown);

    // A reload ends it, and one that is refused again asks again, but not
    // while the user is changing the entry.
    flows.reload("e0").await;
    for _ in 0..500 {
        tokio::task::yield_now().await;
    }
    assert_eq!(flows.progress(), Vec::<Value>::new());
    flows.abort(&reconfigure).unwrap();
    flows.reload("e0").await;
    yield_until(|| {
        flows
            .progress()
            .iter()
            .any(|p| p["flow_id"] != shown[0]["flow_id"])
    })
    .await;
    let shown = flows.progress();
    assert_eq!(shown.len(), 1);

    let id = shown[0]["flow_id"].as_str().unwrap();
    assert_eq!(*node.sent.lock(), []);
    let answer = vec![("noise_psk".into(), json!(TEST_PSK))];
    let done = flows.configure(id, Some(answer)).await.unwrap();
    assert_eq!(reply(done).0["reason"], "reauth_successful");
    yield_until(|| {
        let sent = node.sent.lock();
        sent.iter()
            .any(|(mid, _)| *mid == msg::SUBSCRIBE_HOME_ASSISTANT_STATES_REQUEST)
    })
    .await;
    assert_eq!(flows.progress(), Vec::<Value>::new());
}

/// Another node with a key at the entry's address is none of its business,
/// and a shadow asks nobody.
#[tokio::test]
async fn a_strange_node_or_a_shadow_asks_for_no_key() {
    let vectors = vectors();
    for shadow in [false, true] {
        let hass = Hass::new();
        if shadow {
            hass.set_shadow();
        }
        let scenario = if shadow {
            "reauth_key"
        } else {
            "reauth_other_device"
        };
        let entry = stored(&vectors[scenario]["entries"][0], "e0");
        let (flows, entries) = manager(&hass, devices(), Vec::new());
        flows.run_entry(entry);
        yield_until(|| {
            let state = entries.runtime("e0").map(|r| r.state);
            state == Some(crate::config_entries::EntryState::Loaded)
        })
        .await;
        for _ in 0..200 {
            tokio::task::yield_now().await;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(flows.in_progress(), 0, "shadow: {shadow}");
    }
}

#[test]
fn log_lines_match_ha_vectors() {
    let vectors: Vec<(String, Vec<String>)> =
        serde_json::from_str(include_str!("../vectors/logs.json")).unwrap();
    for (message, lines) in vectors {
        assert_eq!(logs::lines(&message), lines, "{message:?}");
    }
}

/// The node's log is asked for only with the option, and before its
/// entities, as it may tell of them.
#[tokio::test(start_paused = true)]
async fn the_log_is_subscribed_to_with_the_option() {
    for wanted in [false, true] {
        let mut node = devices().remove(&6051).unwrap();
        let mut line = Vec::new();
        let mut e = Encoder::new(&mut line);
        e.u32_field(1, 1);
        e.str_field(3, "[E][app:1]: Oh no");
        node.initial_states = vec![(msg::SUBSCRIBE_LOGS_RESPONSE, line)];
        let info: Value = serde_json::from_str(include_str!("../vectors/actions.json")).unwrap();
        let info = &info["calls"]["device_info"];
        let options = json!({"subscribe_logs": wanted});
        let rig = super::actions::Rig::start(node, info, Some(options));
        rig.subscribed(1).await;
        let sent = rig.take_sent();
        let asked = sent
            .iter()
            .filter(|(mid, _)| *mid == msg::SUBSCRIBE_LOGS_REQUEST)
            .count();
        assert_eq!(asked, usize::from(wanted));
        assert_eq!(rig.node.connects.load(Ordering::Acquire), 1);
    }
}
