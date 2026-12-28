//! `climate` and `media_player` against `vectors/climate.json` and
//! `vectors/media_player.json`: the device's messages, the commands and the
//! replies are the bytes HA 2026.6.1's run sent and got.

use super::super::reconnect_delay;
use super::*;
use ha_core::{EntityId, ServiceError};
use ha_registry::EntityPatch;

/// A platform's vectors, and the id of its state.
struct Platform(&'static str, u32);

const CLIMATE: Platform = Platform(
    include_str!("../vectors/climate.json"),
    msg::CLIMATE_STATE_RESPONSE,
);
const MEDIA_PLAYER: Platform = Platform(
    include_str!("../vectors/media_player.json"),
    msg::MEDIA_PLAYER_STATE_RESPONSE,
);

pub(super) fn bytes(hex: &Value) -> Vec<u8> {
    let hex = hex.as_str().unwrap();
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect()
}

pub(super) fn packets(list: &Value) -> Vec<Packet> {
    list.as_array()
        .unwrap()
        .iter()
        .map(|p| (p[0].as_u64().unwrap() as u32, bytes(&p[1])))
        .collect()
}

/// Wait until every expected entity has its state and attributes, then
/// assert, so a mismatch is shown.
async fn states_become(hass: &Hass, expected: &Map<String, Value>, label: &str) {
    yield_until(|| {
        expected.iter().all(|(eid, exp)| {
            hass.states()
                .get(&EntityId::parse(eid).unwrap())
                .is_some_and(|s| {
                    s.state.as_str() == exp["state"].as_str().unwrap()
                        && &s.attributes == exp["attributes"].as_object().unwrap()
                })
        })
    })
    .await;
    assert_states_match(hass, expected, label);
}

fn assert_error_matches(err: ServiceError, exp: &Value, label: &str) {
    let message = err.to_string();
    let (ServiceError::Validation(raised) | ServiceError::Translated(raised)) = err else {
        panic!("{label}: untranslated error {err:?}");
    };
    assert_eq!(
        raised.domain.as_str(),
        exp["translation_domain"].as_str().unwrap(),
        "{label}: translation domain"
    );
    assert_eq!(
        raised.key.as_str(),
        exp["translation_key"].as_str().unwrap(),
        "{label}: translation key"
    );
    assert_eq!(
        raised.placeholders.map_or(Value::Null, Value::Object),
        exp["translation_placeholders"],
        "{label}: placeholders"
    );
    assert_eq!(
        message,
        exp["message"].as_str().unwrap(),
        "{label}: message"
    );
}

async fn replay(Platform(vectors, state): Platform, name: &str) {
    let vectors: Value = serde_json::from_str(vectors).unwrap();
    let v = &vectors[name];

    let hass = Hass::new();
    let mut config = (*hass.config()).clone();
    config.internal_url = Some("http://192.0.2.5:8123".into());
    config.unit_system_v2 = v["units"].as_str().unwrap().into();
    hass.set_config(config);
    let registry = Registry::in_memory(&hass, Registries::default());
    let components = Components::new(&hass, registry.clone(), Profiles::default());

    let mut node = minimal_node("node", "Node", "AA:BB:CC:DD:EE:FF", false, None, "");
    node.api_minor = v["api_minor"].as_u64().unwrap() as u32;
    node.device_info_pb = bytes(&v["device_info"]);
    node.entities = packets(&v["entities"]);
    node.initial_states = packets(&v["states"]);
    let dial = FakeNode::dialer(HashMap::from([(6053, node.clone())]));

    let entry = json!({
        "entry_id": "esp-climate",
        "domain": DOMAIN,
        "title": "Node",
        "version": 1,
        "minor_version": 1,
        "data": {"host": "127.0.0.1", "port": 6053},
    });
    let task = tokio::spawn(run(
        components.clone(),
        entry.as_object().unwrap().clone(),
        None,
        dial,
        hass.setup_guard(),
        Status::none(),
    ));

    let initial = v["initial_states"].as_object().unwrap();
    states_become(&hass, initial, "initial_states").await;

    let snapshot = registry.snapshot();
    let rows = v["registries"]["entities"].as_array().unwrap();
    assert_eq!(snapshot.entities.len(), rows.len());
    for exp in rows {
        let eid = exp["entity_id"].as_str().unwrap();
        let row = snapshot
            .entities
            .iter()
            .find(|e| e.entity_id == eid)
            .unwrap_or_else(|| panic!("missing row {eid}"));
        assert_eq!(
            row.unique_id.as_ref().and_then(Value::as_str),
            exp["unique_id"].as_str()
        );
        assert_eq!(row.original_name.as_deref(), exp["original_name"].as_str());
        assert_eq!(row.original_icon.as_deref(), exp["original_icon"].as_str());
        assert_eq!(
            row.translation_key.as_deref(),
            exp["translation_key"].as_str()
        );
        assert_eq!(row.supported_features, exp["supported_features"], "{eid}");
        assert_eq!(
            row.original_device_class.as_deref(),
            exp["original_device_class"].as_str()
        );
        let capabilities = row.capabilities.as_ref().map(|c| c.value());
        assert_eq!(
            capabilities.unwrap_or_default(),
            exp["capabilities"],
            "capabilities of {eid}"
        );
    }

    let updates = packets(&v["updates"]);
    if !updates.is_empty() {
        for (mid, payload) in updates {
            node.push(mid, payload);
        }
        let after = v["after_updates"].as_object().unwrap();
        states_become(&hass, after, "after_updates").await;
    }

    for step in v["service_calls"].as_array().unwrap() {
        let call = &step["call"];
        let service = call["service"].as_str().unwrap();
        let data = call["data"].as_object().unwrap().clone();
        let eid = call["data"]["entity_id"].as_str().unwrap().to_owned();
        let label = format!("{name}: {service} {}", call["data"]);
        node.commands.lock().clear();

        let result = hass
            .call_service(
                call["domain"].as_str().unwrap(),
                service,
                data,
                None,
                false,
                None,
            )
            .await;
        let expected = step["commands"].as_array().unwrap();
        match step.get("error") {
            Some(error) => {
                let err = result.expect_err(&label);
                assert_error_matches(err, error, &label);
                assert!(expected.is_empty());
            }
            None => {
                result.unwrap_or_else(|e| panic!("{label}: {e:?}"));
                assert_eq!(expected.len(), 1, "{label}");
                let message = expected[0]["msg_id"].as_u64().unwrap() as u32;
                yield_until(|| !node.commands.lock().is_empty()).await;
                let sent = node.commands.lock().clone();
                assert_eq!(
                    sent,
                    [(message, bytes(&expected[0]["payload"]))],
                    "{label}: command"
                );
                node.push(state, bytes(&expected[0]["reply"]));
            }
        }
        let mut one = Map::new();
        one.insert(eid, step["entity_state"].clone());
        states_become(&hass, &one, &label).await;
        // An error sends nothing, however long the loop has had since.
        if step.get("error").is_some() {
            assert!(node.commands.lock().is_empty(), "{label}: command sent");
        }
    }

    node.reject.store(true, Ordering::Release);
    node.drop_active();
    let gone = v["after_disconnect"].as_object().unwrap();
    states_become(&hass, gone, "after_disconnect").await;

    // Back online, a thermostat shows nothing new until it reports: the towel
    // rail never does, so it must not pass through `unknown`.
    node.reject.store(false, Ordering::Release);
    tokio::time::advance(reconnect_delay(3)).await;
    let back = v["after_reconnect"].as_object().unwrap();
    states_become(&hass, back, "after_reconnect").await;

    // Entry removal takes the entities out of the component too.
    task.abort();
    let _ = task.await;
    for eid in gone.keys() {
        let id = EntityId::parse(eid).unwrap();
        assert!(hass.states().get(&id).is_none(), "{eid} kept its state");
    }
}

#[tokio::test(start_paused = true)]
async fn climate_matches_ha_vectors() {
    replay(CLIMATE, "metric").await;
}

#[tokio::test(start_paused = true)]
async fn climate_in_fahrenheit_matches_ha_vectors() {
    replay(CLIMATE, "us_customary").await;
}

#[tokio::test(start_paused = true)]
async fn climate_on_an_old_api_matches_ha_vectors() {
    replay(CLIMATE, "legacy_api").await;
}

#[tokio::test(start_paused = true)]
async fn media_player_matches_ha_vectors() {
    replay(MEDIA_PLAYER, "current").await;
}

#[tokio::test(start_paused = true)]
async fn media_player_on_an_old_api_matches_ha_vectors() {
    replay(MEDIA_PLAYER, "legacy_api").await;
}

/// Media the node could not be told of, or could not open: the caller gets a
/// reason, the node no command, and the connection stays.
#[tokio::test(start_paused = true)]
async fn media_the_node_cannot_play_is_refused() {
    let vectors: Value = serde_json::from_str(MEDIA_PLAYER.0).unwrap();
    let v = &vectors["current"];
    let mut node = minimal_node("node", "Node", "AA:BB:CC:DD:EE:FF", false, None, "");
    node.entities = packets(&v["entities"]);
    let rig = super::actions::Rig::start(node, &v["device_info"], None);
    rig.subscribed(1).await;
    let play = |url: String| {
        let data = json!({"entity_id": "media_player.patio_chime", "media_content_type": "music",
                          "media_content_id": url});
        let data = data.as_object().unwrap().clone();
        rig.hass
            .call_service("media_player", "play_media", data, None, false, None)
    };
    let url = |len: usize| {
        let host = "http://192.0.2.9/";
        format!("{host}{}", "a".repeat(len - host.len()))
    };
    for (media, why) in [
        ("media-source://tts/a".to_owned(), "media sources"),
        (String::new(), "empty"),
        (url(65_536), "too long"),
        (url(65_510), "too long"),
    ] {
        let err = play(media).await.unwrap_err().to_string();
        assert!(err.contains(why), "{err}");
    }
    // As long as fits, on the same connection.
    let longest = url(65_535 - 20 - 32);
    play(longest.clone()).await.unwrap();
    yield_until(|| !rig.node.commands.lock().is_empty()).await;
    let sent = rig.node.commands.lock().clone();
    assert_eq!(sent.len(), 1);
    let url = longest.as_bytes();
    assert!(sent[0].1.windows(url.len()).any(|part| part == url));
}

/// The device class the user chose stays in the state.
#[tokio::test(start_paused = true)]
async fn the_users_device_class_is_shown() {
    let vectors: Value = serde_json::from_str(MEDIA_PLAYER.0).unwrap();
    let v = &vectors["current"];
    let hass = Hass::new();
    let registry = Registry::in_memory(&hass, Registries::default());
    let eid = EntityId::parse("media_player.patio_chime").unwrap();
    let mut node = minimal_node("node", "Node", "AA:BB:CC:DD:EE:FF", false, None, "");
    node.device_info_pb = bytes(&v["device_info"]);
    node.entities = packets(&v["entities"]);
    let shown = || {
        let state = hass.states().get(&eid)?;
        Some(state.attributes["device_class"].clone())
    };
    for class in ["speaker", "receiver"] {
        let entry = json!({"entry_id": "esp", "domain": DOMAIN, "title": "Node", "version": 1,
                           "minor_version": 1, "data": {"host": "127.0.0.1", "port": 6053}});
        let task = tokio::spawn(run(
            Components::new(&hass, registry.clone(), Profiles::default()),
            entry.as_object().unwrap().clone(),
            None,
            FakeNode::dialer(HashMap::from([(6053, node.clone())])),
            hass.setup_guard(),
            Status::none(),
        ));
        yield_until(|| shown().is_some_and(|c| c == class)).await;
        assert_eq!(shown().unwrap(), class);
        task.abort();
        let _ = task.await;
        let chosen = EntityPatch {
            device_class: Some(Some("receiver".into())),
            ..Default::default()
        };
        registry.update_entity(eid.as_str(), chosen);
    }
}
