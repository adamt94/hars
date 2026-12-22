//! Replay HA's MQTT trigger callbacks through the real broker client and
//! automation engine. A duplex pipe replaces the socket and time is paused.
#![cfg(feature = "mqtt")]

use ha_automation::Automations;
use ha_core::{Hass, SupportsResponse};
use ha_integrations::mqtt::{self, packet};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};
use tokio::time::{Duration, sleep};

fn vectors() -> Value {
    serde_json::from_str(include_str!("vectors/mqtt_triggers.json")).unwrap()
}

fn automation(config: &Value, variables: &Value) -> Value {
    let mut trigger = config.clone();
    trigger["platform"] = json!("mqtt");
    let data = if config["encoding"] == "" {
        json!({"raw":"{{ trigger.payload | list }}"})
    } else {
        json!({"seen":"{{ trigger }}"})
    };
    json!({"alias":"Test", "trigger_variables":variables, "triggers":[trigger],
        "actions":[{"action":"demo.record","data":data}]})
}

#[test]
fn invalid_mqtt_triggers_match_ha() {
    for case in vectors()["errors"].as_array().unwrap() {
        let item = automation(&case["config"], &json!({}));
        assert_eq!(
            ha_automation::config::parse(&item).unwrap_err(),
            case["error"]
        );
    }
}

// The render permits used to pause an in-flight trigger are process-wide.
static TESTS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct Home {
    hass: Hass,
    autos: Automations,
    topics: Arc<mqtt::Topics>,
    broker: DuplexStream,
    calls: tokio::sync::mpsc::UnboundedReceiver<Arc<serde_json::Map<String, Value>>>,
}

async fn start(items: &[Value]) -> Home {
    let hass = Hass::with_clock(
        ha_core::SimulatedClock::new("2026-06-01T12:00:00Z".parse().unwrap()).clock(),
    );
    let components = ha_integrations::components::Components::new(
        &hass,
        ha_registry::Registry::in_memory(&hass, Default::default()),
        Default::default(),
    );
    let (tx, calls) = tokio::sync::mpsc::unbounded_channel();
    hass.services()
        .register("demo", "record", SupportsResponse::None, move |call| {
            let _ = tx.send(call.data);
            async { Ok(None) }
        });
    let topics = components.mqtt.clone();
    let autos = Automations::setup(&hass, &Default::default(), items).await;
    autos.set_mqtt(topics.clone());
    hass.start();
    autos.started();
    let (mut broker, client) = tokio::io::duplex(1 << 16);
    let client = Mutex::new(Some(client));
    let dial: mqtt::client::Dial = Arc::new(move |_, _| {
        let socket = client.lock().unwrap().take().unwrap();
        Box::pin(async move { Ok(Box::new(socket) as Box<dyn mqtt::client::Stream>) })
    });
    let entry = json!({"entry_id":"e","domain":"mqtt","version":2,"minor_version":1,
        "data":{"broker":"b","port":1883,"protocol":"5","discovery":false}});
    tokio::spawn(mqtt::run(
        components,
        entry.as_object().unwrap().clone(),
        None,
        dial,
        hass.setup_guard(),
        ha_integrations::config_entries::Status::none(),
    ));
    assert_eq!(broker.read_u8().await.unwrap(), 0x10);
    broker.write_all(&[0x20, 3, 0, 0, 0]).await.unwrap();
    hass.setups_done().await;
    sleep(Duration::from_secs(1)).await;
    Home {
        hass,
        autos,
        topics,
        broker,
        calls,
    }
}

impl Home {
    async fn send(&mut self, topic: &str, payload: &[u8], qos: u8) {
        let packet = packet::publish(
            packet::Version::V5,
            &packet::Out {
                topic,
                payload,
                qos,
                packet_id: 1,
                expiry: None,
                retain: false,
                dup: false,
            },
        );
        self.broker.write_all(&packet).await.unwrap();
        if qos == 2 {
            self.broker.write_all(&[0x62, 2, 0, 1]).await.unwrap();
        }
        sleep(Duration::from_millis(200)).await;
    }
}

#[tokio::test(start_paused = true)]
async fn mqtt_triggers_match_ha() {
    let _guard = TESTS.lock().await;
    for case in vectors()["cases"].as_array().unwrap() {
        let mut home = start(&[automation(&case["config"], &case["variables"])]).await;
        let topics = home.topics.watch();
        {
            let filters = topics.borrow();
            let filter = filters.values().next().unwrap();
            assert_eq!(filter.topic, case["topic"]);
            assert_eq!(json!(filter.qos), case["qos"]);
        }
        for msg in case["messages"].as_array().unwrap() {
            let raw: Vec<u8> = serde_json::from_value(msg["raw"].clone()).unwrap();
            home.send(
                msg["topic"].as_str().unwrap(),
                &raw,
                msg["qos"].as_u64().unwrap() as u8,
            )
            .await;
            let mut seen = Vec::new();
            while let Ok(data) = home.calls.try_recv() {
                seen.push(Value::Object((*data).clone()));
            }
            let expected = msg["fired"]
                .as_array()
                .unwrap()
                .iter()
                .map(|event| {
                    if case["config"]["encoding"] == "" {
                        json!({"raw":event["payload"]})
                    } else {
                        json!({"seen":event})
                    }
                })
                .collect::<Vec<_>>();
            assert_eq!(seen, expected, "{msg}");
        }
    }
}

#[tokio::test(start_paused = true)]
async fn wait_and_reload_detach_only_their_own_triggers() {
    let _guard = TESTS.lock().await;
    let mut home = start(&[json!({"id":"pair","alias":"Pair",
        "triggers":[{"trigger":"mqtt","topic":"go"}],
        "actions":[{"wait_for_trigger":[{"trigger":"mqtt","topic":"{{ trigger.payload }}","payload":"ready"}]},
                   {"action":"demo.record","data":{"seen":"{{ wait.trigger.topic }}"}}]})]).await;
    let topics = home.topics.watch();
    home.send("go", b"answer", 0).await;
    assert_eq!(topics.borrow().len(), 2);
    home.send("answer", b"busy", 0).await;
    assert!(home.calls.try_recv().is_err());
    home.send("answer", b"ready", 0).await;
    assert_eq!(home.calls.try_recv().unwrap()["seen"], "answer");
    assert_eq!(topics.borrow().len(), 1);
    let old = topics.borrow().values().next().unwrap().clone();
    home.autos
        .set_loader(Arc::new(|| Box::pin(async { Ok(vec![]) })));
    home.autos
        .reload(None, &ha_core::Context::new())
        .await
        .unwrap();
    assert!(topics.borrow().is_empty());
    assert!(old.callback.upgrade().is_none());
    home.send("go", b"answer", 0).await;
    assert!(home.calls.try_recv().is_err());
    assert!(
        home.hass
            .states()
            .get(&ha_core::EntityId::parse("automation.pair").unwrap())
            .is_none()
    );
}

#[tokio::test(start_paused = true)]
async fn reenable_does_not_deliver_an_old_message_still_rendering() {
    let _guard = TESTS.lock().await;
    let mut home = start(&[automation(
        &json!({"topic":"hall","payload":"OPEN",
        "value_template":"{{ value | upper }}"}),
        &json!({}),
    )])
    .await;
    let permits = ha_core::template::run::take_all_renders().await;
    home.send("hall", b"open", 0).await;
    assert_eq!(ha_core::template::run::in_flight(), 1);
    for action in ["turn_off", "turn_on"] {
        home.hass
            .call_service(
                "automation",
                action,
                json!({"entity_id":"automation.test"})
                    .as_object()
                    .unwrap()
                    .clone(),
                None,
                false,
                None,
            )
            .await
            .unwrap();
    }
    drop(permits);
    sleep(Duration::from_secs(1)).await;
    assert_eq!(ha_core::template::run::in_flight(), 0);
    assert!(home.calls.try_recv().is_err());
    home.send("hall", b"open", 0).await;
    assert_eq!(home.calls.try_recv().unwrap()["seen"]["payload"], "open");
}

#[tokio::test(start_paused = true)]
async fn trigger_decode_and_value_errors_warn_and_skip_only_that_message() {
    use std::io::Write;
    #[derive(Clone, Default)]
    struct Log(Arc<Mutex<Vec<u8>>>);
    impl Write for Log {
        fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
            Write::write(&mut *self.0.lock().unwrap(), data)
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let _guard = TESTS.lock().await;
    let log = Log::default();
    let writer = log.clone();
    let _logs = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .with_max_level(tracing::Level::WARN)
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish(),
    );
    let mut home = start(&[json!({"alias":"Readings",
        "triggers":[{"trigger":"mqtt","topic":"temperature","payload":"5",
                     "value_template":"{{ value | int }}"},
                    {"trigger":"mqtt","topic":"status","encoding":"ascii"}],
        "actions":[{"action":"demo.record","data":{"seen":"{{ trigger.topic }}"}}]})])
    .await;
    home.send("temperature", b"abc", 0).await;
    home.send("temperature", b"\xff", 0).await;
    home.send("status", "°".as_bytes(), 0).await;
    assert!(home.calls.try_recv().is_err());
    home.send("temperature", b"5", 0).await;
    assert_eq!(home.calls.try_recv().unwrap()["seen"], "temperature");
    let messages = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
    for expected in [
        "on temperature with encoding utf-8",
        "on status with encoding ascii",
        "ValueError:",
        "template: '{{ value | int }}'",
    ] {
        assert!(
            messages.contains(expected),
            "{expected} missing from {messages}"
        );
    }
}
