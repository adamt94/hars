//! HA components/zwave_js/helpers.py and zwave-js-server-python 0.71.0 client.py.
//! A manual probe reads only the greeting. Setup negotiates a schema before
//! requesting the snapshot, so the stream cannot miss intervening reports.
use crate::json_socket::{self, OFFLINE, Result, Socket, read};
use futures_util::SinkExt;
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::Duration;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Version {
    pub home_id: u32,
    #[serde(default)]
    min_schema_version: u32,
    #[serde(default)]
    max_schema_version: u32,
    #[serde(rename = "serverVersion")]
    _server: String,
    #[serde(rename = "driverVersion")]
    _driver: String,
}

pub(super) async fn connect(url: &str) -> Result<(Socket, Version)> {
    timeout(Duration::from_secs(10), async {
        let mut ws = json_socket::open_bounded(url, 64 << 20).await?;
        let info = serde_json::from_value(read(&mut ws).await?).map_err(|_| OFFLINE)?;
        Ok((ws, info))
    })
    .await
    .map_err(|_| OFFLINE)?
}

async fn request(ws: &mut Socket, msg: Value) -> Result<Value> {
    ws.send(Message::text(msg.to_string()))
        .await
        .map_err(|_| OFFLINE)?;
    let mut response = read(ws).await?;
    if response["messageId"] != msg["messageId"] || response["success"] != true {
        return Err(OFFLINE);
    }
    Ok(response["result"].take())
}

pub(super) async fn subscribe(
    url: &str,
    expected: Option<&str>,
) -> Result<(Socket, u32, Vec<Value>)> {
    let (ws, info) = connect(url).await?;
    if expected.is_some_and(|id| id.parse::<u32>() != Ok(info.home_id)) {
        return Err("wrong_home");
    }
    let schema = info.max_schema_version.min(48);
    if schema < 47 || schema < info.min_schema_version {
        return Err("invalid_server_version");
    }
    timeout(
        Duration::from_secs(60),
        initialize(ws, info.home_id, schema),
    )
    .await
    .map_err(|_| OFFLINE)?
}

async fn initialize(mut ws: Socket, home: u32, schema: u32) -> Result<(Socket, u32, Vec<Value>)> {
    request(&mut ws,json!({"command":"initialize","messageId":"initialize","schemaVersion":schema,
        "additionalUserAgentComponents":{"zwave-js-server-python":"0.71.0","HomeAssistant":"2026.6.1"}})).await?;
    request(
        &mut ws,
        json!({"command":"driver.get_log_config","messageId":"get-initial-log-config"}),
    )
    .await?;
    let mut result = request(
        &mut ws,
        json!({"command":"start_listening","messageId":"start-listening"}),
    )
    .await?;
    let Value::Array(nodes) = result["state"]["nodes"].take() else {
        return Err(OFFLINE);
    };
    Ok((ws, home, nodes))
}

// Client.connect uses aiohttp heartbeat=55. Any inbound frame resets
// the deadline. A silent connection gets half the interval to respond.
const HEARTBEAT: Duration = Duration::from_secs(55);
pub(super) async fn receive(ws: &mut Socket) -> Result<Value> {
    loop {
        let msg = match timeout(HEARTBEAT, json_socket::frame(ws)).await {
            Ok(frame) => frame?,
            Err(_) => timeout(HEARTBEAT / 2, async {
                ws.send(Message::Ping(Default::default()))
                    .await
                    .map_err(|_| OFFLINE)?;
                json_socket::frame(ws).await
            })
            .await
            .map_err(|_| OFFLINE)??,
        };
        if let Some(msg) = msg {
            return Ok(msg);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::StreamExt;
    use tokio_tungstenite::accept_async;

    #[tokio::test(start_paused = true)]
    async fn silent_server_is_probed_then_disconnected() {
        use tokio_tungstenite::{WebSocketStream, tungstenite::protocol::Role};
        let (local, remote) = tokio::io::duplex(256);
        let mut client = Socket::from_raw_socket(Box::new(local), Role::Client, None).await;
        let mut peer = WebSocketStream::from_raw_socket(remote, Role::Server, None).await;
        let start = tokio::time::Instant::now();
        let server = async {
            assert!(matches!(peer.next().await, Some(Ok(Message::Ping(_)))));
            assert_eq!(start.elapsed(), HEARTBEAT);
            peer.flush().await.unwrap();
            assert!(matches!(peer.next().await, Some(Ok(Message::Ping(_)))));
            assert_eq!(start.elapsed(), HEARTBEAT * 2);
        };
        let ((), result) = tokio::join!(server, receive(&mut client));
        assert_eq!(result, Err(OFFLINE));
        assert_eq!(start.elapsed(), HEARTBEAT * 2 + HEARTBEAT / 2);
    }

    #[tokio::test]
    async fn negotiate_and_reject_mismatched_network_before_initializing() {
        let vectors: Value = serde_json::from_str(include_str!("vectors/setup.json")).unwrap();
        for (index, maximum, minimum, home, error) in [
            (0usize, 47, 1, "42", None),
            (1, 48, 1, "42", None),
            (2, 49, 1, "42", None),
            (0, 46, 1, "42", Some("invalid_server_version")),
            (2, 49, 49, "42", Some("invalid_server_version")),
            (1, 48, 1, "43", Some("wrong_home")),
        ] {
            let session = &vectors["sessions"][index];
            let mut greeting = session["greeting"].clone();
            greeting["maxSchemaVersion"] = json!(maximum);
            greeting["minSchemaVersion"] = json!(minimum);
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("ws://{}", listener.local_addr().unwrap());
            let peer = async {
                let mut ws = accept_async(listener.accept().await.unwrap().0)
                    .await
                    .unwrap();
                ws.send(Message::text(greeting.to_string())).await.unwrap();
                if error.is_some() {
                    assert!(!matches!(ws.next().await, Some(Ok(Message::Text(_)))));
                    return;
                }
                for expected in session["requests"].as_array().unwrap() {
                    let frame = ws.next().await.unwrap().unwrap();
                    assert_eq!(
                        &serde_json::from_str::<Value>(frame.to_text().unwrap()).unwrap(),
                        expected
                    );
                    let mut result = json!({"state":{"nodes":[]}});
                    if maximum == 49 && expected["command"] == "start_listening" {
                        result["state"]["nodes"] =
                            json!([{"nodeId":1,"metadata":"x".repeat(8<<20)}]);
                    }
                    ws.send(Message::text(
                        json!({"messageId":expected["messageId"],"success":true,"result":result})
                            .to_string(),
                    ))
                    .await
                    .unwrap();
                }
            };
            let ((), result) = tokio::join!(peer, subscribe(&url, Some(home)));
            assert_eq!(result.err(), error);
        }
    }
}
