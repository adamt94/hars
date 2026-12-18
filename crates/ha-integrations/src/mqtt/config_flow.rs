//! MQTT's config flow (`components/mqtt/config_flow.py`, `FlowHandler`):
//! the `user` step goes straight to `broker` (HA offers its Mosquitto
//! add-on first only on a Supervisor install), whose form is
//! `async_get_broker_settings`'s, and whose answer is tested with
//! `client.py`'s `try_connection` before the entry is made (version 2.1,
//! titled with the broker's address). `mqtt` allows one entry
//! (`single_config_entry`).
//!
//! HA's own quirks are kept: a test that fails shows the form again with
//! `cannot_connect` and no fields (HA returns before it builds them), so
//! the next answer with fields is refused and an empty one brings them
//! back; a broker left out gets "expected str" (its default is `None`).
//!
//! Where `hars` differs from HA, on purpose:
//! - Advanced broker verification offers Off and Auto. Custom CA uploads,
//!   client certificates, insecure TLS and WebSockets are omitted.
//! - Only flows a user starts: no Supervisor add-on, discovery,
//!   reconfigure, reauth, options or subentry (MQTT device) flow, and an
//!   entry says so (`supports_options` and the rest are false).

use super::DOMAIN;
use super::client::{self, Probe};
use super::packet::Version;
use crate::flow::{Cx, DefaultVal, Field, Flow, Handler, Selector, Step, StepFuture};
use serde_json::{Map, Value, json};
use std::borrow::Cow;

/// `FlowHandler` (`VERSION = 2`, `MINOR_VERSION = 1`).
pub static HANDLER: Handler = Handler {
    domain: DOMAIN,
    class: "FlowHandler",
    version: 2,
    minor_version: 1,
    steps: &["user", "broker"],
    single_config_entry: true,
    new: || Box::new(MqttFlow),
};

/// `DEFAULT_PORT`, `DEFAULT_KEEPALIVE` and `DEFAULT_PROTOCOL`.
const DEFAULT_PORT: i64 = 1883;
const DEFAULT_KEEPALIVE: i64 = 60;
const DEFAULT_PROTOCOL: &str = "5";

/// `SUPPORTED_PROTOCOLS`, as `PROTOCOL_SELECTOR` lists them.
const PROTOCOLS: &[&str] = &["5", "3.1.1", "3.1"];

const TEXT: Selector = Selector::Text { password: false };
const PASSWORD: Selector = Selector::Text { password: true };
/// `PORT_SELECTOR`.
const PORT: Selector = Selector::Number {
    min: Some(1.0),
    max: Some(65535.0),
    step: Some(1.0),
    unit: None,
    int: true,
};
/// `KEEPALIVE_SELECTOR`.
const KEEPALIVE: Selector = Selector::Number {
    min: Some(15.0),
    max: None,
    step: None,
    unit: Some("sec"),
    int: true,
};

/// The flow keeps nothing between its steps: each form is built from the
/// answer it follows, as HA's is.
struct MqttFlow;

impl Flow for MqttFlow {
    fn step<'a>(
        &'a mut self,
        cx: &'a mut Cx<'_>,
        step_id: &'a str,
        input: Option<Map<String, Value>>,
    ) -> StepFuture<'a> {
        Box::pin(async move {
            match step_id {
                // `async_step_user`: `async_step_broker()`, with no answer.
                "user" => broker(cx, None).await,
                _ => broker(cx, input).await,
            }
        })
    }
}

/// `async_step_broker` (not reconfiguring) with `async_get_broker_settings`.
async fn broker(cx: &Cx<'_>, input: Option<Map<String, Value>>) -> Step {
    // `if user_input:`: an empty answer is no answer.
    let input = input.filter(|i| !i.is_empty());
    let mut advanced = false;
    let (broker, port, username, password);
    match &input {
        Some(input) => {
            advanced = input.get("advanced_options") == Some(&Value::Bool(true));
            if !advanced {
                let data = broker_data(input);
                if test(&cx.endpoints.mqtt, &data).await {
                    let title = data
                        .get("broker")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned();
                    return Step::CreateEntry {
                        title,
                        data,
                        options: None,
                    };
                }
                return Step::form("broker", Vec::new(), Some("cannot_connect"));
            }
            broker = input.get("broker").and_then(Value::as_str);
            port = input
                .get("port")
                .and_then(Value::as_i64)
                .unwrap_or(DEFAULT_PORT);
            username = input.get("username").cloned();
            password = input.get("password").cloned();
        }
        None => {
            (broker, port, username, password) = (None, DEFAULT_PORT, None, None);
        }
    }
    // The answer, as an update of the current settings (there are none
    // outside a reconfigure).
    let current = input.as_ref();
    let get = |key: &str| current.and_then(|c| c.get(key));
    let client_id = get("client_id").cloned();
    let keepalive = get("keepalive")
        .cloned()
        .unwrap_or(json!(DEFAULT_KEEPALIVE));
    let protocol = get("protocol").cloned().unwrap_or(json!(DEFAULT_PROTOCOL));
    advanced |= client_id.as_ref().is_some_and(crate::flow::py_bool)
        || keepalive.as_f64() != Some(DEFAULT_KEEPALIVE as f64);
    let broker = match broker {
        Some(b) => DefaultVal::Str(Cow::Owned(b.to_owned())),
        None => DefaultVal::Null,
    };
    let mut fields = vec![
        Field::required_selector("broker", TEXT, broker),
        Field::required_selector("port", PORT, DefaultVal::Int(port)),
        Field::optional_selector(
            "protocol",
            Selector::Select {
                options: PROTOCOLS,
                translation_key: None,
            },
            Some(protocol),
        ),
        Field::optional_selector("username", TEXT, Some(username.unwrap_or(Value::Null))),
        Field::optional_selector("password", PASSWORD, Some(password.unwrap_or(Value::Null))),
    ];
    if advanced {
        fields.push(Field::optional_selector(
            "client_id",
            TEXT,
            Some(client_id.unwrap_or(Value::Null)),
        ));
        fields.push(Field::optional_selector(
            "keepalive",
            KEEPALIVE,
            Some(keepalive),
        ));
        fields.push(Field {
            default: Some(DefaultVal::Str(Cow::Borrowed("off"))),
            ..Field::optional_selector(
                "set_ca_cert",
                Selector::Select {
                    options: &["off", "auto"],
                    translation_key: Some("set_ca_cert"),
                },
                None,
            )
        });
    } else {
        fields.push(Field::optional_selector(
            "advanced_options",
            Selector::Boolean,
            None,
        ));
    }
    Step::form("broker", fields, None)
}

/// `_async_validate_broker_settings`: only the resulting certificate
/// setting belongs in the entry. Probe with exactly what setup will read.
fn broker_data(input: &Map<String, Value>) -> Map<String, Value> {
    let mut data = Map::new();
    data.insert("protocol".into(), json!(DEFAULT_PROTOCOL));
    data.extend(input.clone());
    if let Some(mode) = data.remove("set_ca_cert")
        && mode == "auto"
    {
        data.insert("certificate".into(), mode);
    }
    data
}

/// `try_connection(validated_user_input)`.
async fn test(dial: &client::Dial, data: &Map<String, Value>) -> bool {
    let str_of = |k: &str| data.get(k).and_then(Value::as_str);
    let Some(broker) = str_of("broker") else {
        return false;
    };
    let Some(port) = data
        .get("port")
        .and_then(Value::as_u64)
        .and_then(|p| u16::try_from(p).ok())
    else {
        return false;
    };
    // `MqttClientSetup`: 3.1 and 5 by name, anything else 3.1.1.
    let version = match str_of("protocol") {
        Some("3.1") => Version::V31,
        Some("5") => Version::V5,
        _ => Version::V311,
    };
    let probe = Probe {
        broker,
        port,
        version,
        client_id: str_of("client_id"),
        username: str_of("username"),
        password: str_of("password"),
    };
    let secured = (str_of("certificate") == Some("auto"))
        .then(|| client::tls(dial.clone(), ha_http::stream::Tls::mozilla()));
    client::try_connection(secured.as_ref().unwrap_or(dial), &probe).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn broker_form_and_probe_match_ha() {
        let cases: Vec<Value> =
            serde_json::from_str(include_str!("vectors/transport.json")).unwrap();
        for case in cases {
            let Some(form) = case["form"].as_object() else {
                continue;
            };
            let data = broker_data(form);
            assert_eq!(data, *case["data"].as_object().unwrap());

            // Close on the first byte. A failed TLS handshake must never
            // trigger a second, plaintext attempt.
            let (dial, mut rx) = crate::mqtt::tests::capture_first_byte();
            assert!(!test(&dial, &data).await);
            drop(dial);
            assert_eq!(json!(rx.recv().await), case["first_byte"]);
            assert_eq!(rx.recv().await, None);
        }
    }
}
