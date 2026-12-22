//! One in-memory MQTT connection shared by the allocation test and Criterion.
//! A batch ends with a changed value so the reader can tell it has drained.

use ha_core::{EntityId, Hass};
use ha_integrations::mqtt;
use serde_json::json;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn publish(out: &mut Vec<u8>, topic: &str, payload: &[u8]) {
    let len = 2 + topic.len() + 1 + payload.len();
    out.push(0x30);
    let mut n = len;
    loop {
        let b = (n % 128) as u8;
        n /= 128;
        out.push(if n > 0 { b | 0x80 } else { b });
        if n == 0 {
            break;
        }
    }
    out.extend_from_slice(&(topic.len() as u16).to_be_bytes());
    out.extend_from_slice(topic.as_bytes());
    out.push(0); // MQTT 5: no properties.
    out.extend_from_slice(payload);
}

pub struct Feed {
    _trigger: Option<ha_mqtt::Subscription>,
    hass: Hass,
    id: EntityId,
    write: tokio::io::WriteHalf<tokio::io::DuplexStream>,
    batches: [Vec<u8>; 2],
    next: usize,
    attr: Option<&'static str>,
    states: [&'static str; 2],
}

impl Feed {
    pub async fn new(domain: &str, n: usize) -> Self {
        let hass = Hass::new();
        hass.start();
        let registry = ha_registry::Registry::in_memory(&hass, Default::default());
        let components = ha_integrations::components::Components::new(
            &hass,
            registry,
            ha_integrations::light::Profiles::default(),
        );
        // An automation listening to this sensor's topic wants a different
        // payload. Rejecting a report must not allocate or parse JSON.
        let trigger = (domain == "trigger_filter").then(|| {
            components
                .mqtt
                .listen(
                    "s/state".into(),
                    0,
                    ha_mqtt::Encoding::Utf8,
                    Some("alarm".into()),
                    None,
                    Arc::new(|_, _, _, _| panic!("unexpected match")),
                )
                .unwrap()
        });
        let (ours, theirs) = tokio::io::duplex(1 << 20);
        let slot = Arc::new(parking_lot::Mutex::new(Some(theirs)));
        let dial: mqtt::client::Dial = Arc::new(move |_, _| {
            let stream = slot.lock().take();
            Box::pin(async move {
                stream
                    .map(|s| Box::new(s) as Box<dyn mqtt::client::Stream>)
                    .ok_or_else(|| std::io::ErrorKind::ConnectionRefused.into())
            })
        });
        let entry = json!({"entry_id": "e", "domain": "mqtt", "title": "b", "version": 2,
                       "minor_version": 1, "options": {},
                       "data": {"broker": "b", "port": 1883, "protocol": "5"}});
        tokio::spawn(mqtt::run(
            components,
            entry.as_object().unwrap().clone(),
            None,
            dial,
            hass.setup_guard(),
            ha_integrations::config_entries::Status::none(),
        ));
        let (mut read, mut write) = tokio::io::split(ours);
        // The broker: take whatever comes, answer the CONNECT.
        let mut first = [0u8; 1];
        read.read_exact(&mut first).await.unwrap();
        tokio::spawn(async move {
            let mut sink = vec![0u8; 1 << 16];
            while read.read(&mut sink).await.is_ok_and(|n| n > 0) {}
        });
        write.write_all(&[0x20, 3, 0, 0, 0]).await.unwrap();
        let mut out = Vec::new();
        let entity_domain = match domain {
            "trigger_filter" => "sensor",
            "cover_position" => "cover",
            "fan_percentage" => "fan",
            "light_brightness" | "light_template" | "light_template_raw" => "light",
            _ => domain,
        };
        let config = match domain {
            "climate" => json!({"mode_state_topic":"s/state","uniq_id":"s1","name":"S"}),
            "light_template" => {
                json!({"schema":"template","cmd_t":"s/set","stat_t":"s/state","cmd_on_tpl":"on",
                    "cmd_off_tpl":"off","stat_tpl":"on","bri_tpl":"{{ value }}","uniq_id":"s1","name":"S"})
            }
            "light_template_raw" => {
                json!({"schema":"template","cmd_t":"s/set","stat_t":"s/state","cmd_on_tpl":"on",
                    "cmd_off_tpl":"off","uniq_id":"s1","name":"S"})
            }
            "light_brightness" => {
                json!({"cmd_t":"s/set","stat_t":"s/power","bri_cmd_t":"s/level","bri_stat_t":"s/state","uniq_id":"s1","name":"S"})
            }
            "cover_position" => {
                json!({"pos_t":"s/state","set_pos_t":"s/set","uniq_id":"s1","name":"S"})
            }
            "fan_percentage" => {
                json!({"cmd_t":"s/set","pct_cmd_t":"s/pct_set","pct_stat_t":"s/state","uniq_id":"s1","name":"S"})
            }
            _ => {
                json!({"stat_t":"s/state","uniq_id":"s1","name":"S",
                "cmd_t":"s/set","options":["1","2"]})
            }
        };
        let mut config = config.as_object().unwrap().clone();
        if domain != "select" {
            config.remove("options");
        }
        let (keys, states, payloads, attr) = match domain {
            "climate" => (
                ["", ""],
                ["heat", "cool"],
                [b"heat".as_slice(), b"cool"],
                None,
            ),
            "lock" => (
                ["state_locked", "state_unlocked"],
                ["locked", "unlocked"],
                [b"1".as_slice(), b"2"],
                None,
            ),
            "cover" => (
                ["state_open", "state_closed"],
                ["open", "closed"],
                [b"1".as_slice(), b"2"],
                None,
            ),
            "cover_position" => (
                ["", ""],
                ["closed", "open"],
                [b"0".as_slice(), b"100"],
                None,
            ),
            "fan" => (
                ["payload_on", "payload_off"],
                ["on", "off"],
                [b"1".as_slice(), b"2"],
                None,
            ),
            "light_template_raw" => (["", ""], ["on", "off"], [b"on".as_slice(), b"off"], None),
            "light_brightness" | "light_template" => (
                ["", ""],
                ["50", "100"],
                [b"50".as_slice(), b"100"],
                Some("brightness"),
            ),
            "fan_percentage" => (
                ["", ""],
                ["50", "100"],
                [b"50".as_slice(), b"100"],
                Some("percentage"),
            ),
            _ => (["", ""], ["1", "2"], [b"1".as_slice(), b"2"], None),
        };
        if !keys[0].is_empty() {
            config.insert(keys[0].into(), json!("1"));
            config.insert(keys[1].into(), json!("2"));
        }
        publish(
            &mut out,
            &format!("homeassistant/{entity_domain}/s/config"),
            &serde_json::to_vec(&config).unwrap(),
        );
        if domain == "light_brightness" {
            publish(&mut out, "s/power", b"ON");
        }
        publish(&mut out, "s/state", payloads[0]);
        write.write_all(&out).await.unwrap();
        let batch = |value: &[u8], end: &[u8]| {
            let mut bytes = Vec::with_capacity((n + 1) * (12 + value.len()));
            for _ in 0..n {
                publish(&mut bytes, "s/state", value);
            }
            publish(&mut bytes, "s/state", end);
            bytes
        };
        let feed = Self {
            _trigger: trigger,
            hass,
            id: EntityId::parse(&format!("{entity_domain}.s")).unwrap(),
            write,
            batches: [
                batch(payloads[0], payloads[1]),
                batch(payloads[1], payloads[0]),
            ],
            next: 0,
            attr,
            states,
        };
        feed.wait(states[0]).await;
        feed
    }

    async fn wait(&self, want: &str) {
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while !self.hass.states().get(&self.id).is_some_and(|s| {
                if let Some(attr) = self.attr {
                    s.attributes
                        .get(attr)
                        .and_then(serde_json::Value::as_u64)
                        .is_some_and(|v| v.to_string() == want)
                } else {
                    s.state == want
                }
            }) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("MQTT batch did not reach the entity");
    }

    pub async fn send(&mut self) {
        self.write
            .write_all(&self.batches[self.next])
            .await
            .unwrap();
        self.wait(self.states[self.next ^ 1]).await;
        self.next ^= 1;
    }
}
