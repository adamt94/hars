use super::*;
use serde_json::{Map, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

fn vectors() -> Value {
    serde_json::from_str(include_str!("../vectors/coiot.json")).unwrap()
}

#[test]
fn firmware_selects_the_description_transport() {
    let v = vectors();
    for case in v["firmware"].as_array().unwrap() {
        assert_eq!(
            description_source(case[0].as_str().unwrap(), case[1].as_str().unwrap()).is_some(),
            case[2]
        );
    }
    assert_eq!(v["legacy_request"], "d");
    assert_eq!(
        description_source("SHSW-25", "20210301-000000/v1.9"),
        Some(DescriptionSource::Coiot)
    );
    assert_eq!(
        description_source("SHSW-25", "20210302-000000/v1.10"),
        Some(DescriptionSource::Http)
    );
    assert_eq!(description_source("SHSW-25", "unknown"), None);
}

#[test]
fn bad_description_never_returns_partial_blocks() {
    let v = vectors();
    for (field, key) in [
        ("blk", "I"),
        ("blk", "D"),
        ("sen", "I"),
        ("sen", "D"),
        ("sen", "L"),
    ] {
        let mut data = v["description"].clone();
        data[field][1].as_object_mut().unwrap().remove(key);
        assert!(blocks(&data).is_err());
    }
    let mut data = v["description"].clone();
    data["sen"][2]["D"] = json!("output");
    assert!(blocks(&data).is_err());
    data["sen"][2]["L"] = json!(vec![1; 1025]);
    assert!(matches!(blocks(&data), Err(RpcError::StatusLimit)));
}

async fn mock_device(auth: bool) -> (Device, TcpListener) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut device = Device::new(Ipv4Addr::LOCALHOST, auth.then_some(("example", "test"))).unwrap();
    device
        .address
        .set_port(listener.local_addr().unwrap().port());
    (device, listener)
}

async fn respond(listener: &TcpListener, request: &Value, auth: bool, status: u16, data: Value) {
    let (stream, _) = listener.accept().await.unwrap();
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).await.unwrap();
    assert_eq!(
        line,
        format!(
            "{} {} HTTP/1.1\r\n",
            request[0].as_str().unwrap().to_uppercase(),
            request[1].as_str().unwrap()
        )
    );
    let mut authorized = false;
    loop {
        line.clear();
        assert_ne!(reader.read_line(&mut line).await.unwrap(), 0);
        if line == "\r\n" {
            break;
        }
        if line.to_ascii_lowercase().starts_with("authorization:") {
            assert_eq!(
                line.split_once(": ").unwrap().1.trim(),
                format!(
                    "Basic {}",
                    base64::engine::general_purpose::STANDARD.encode("example:test")
                )
            );
            authorized = true;
        }
    }
    assert_eq!(authorized, auth);
    let body = data.to_string();
    let response = format!(
        "HTTP/1.1 {status} Test\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    reader
        .get_mut()
        .write_all(response.as_bytes())
        .await
        .unwrap();
}

#[tokio::test]
async fn http_matches_block_device_and_relay_uses_actual_result() {
    let v = vectors();
    let (device, listener) = mock_device(true).await;
    let server = async {
        for (request, data) in v["http"].as_array().unwrap().iter().zip([
            json!({"name":"Test"}),
            json!({"uptime":42}),
            v["description"].clone(),
            json!({"ison":false}),
            json!({"ison":true}),
            json!({}),
        ]) {
            respond(&listener, request, true, 200, data).await;
        }
    };
    let client = async {
        assert_eq!(device.settings().await.unwrap()["name"], "Test");
        assert_eq!(device.status().await.unwrap()["uptime"], 42);
        let result = device.description().await.unwrap();
        let actual: Vec<_> = result
            .into_iter()
            .map(|block| {
                let map: Map<_, _> = block
                    .sensors
                    .into_iter()
                    .map(|(key, id)| (key.to_string(), json!(id)))
                    .collect();
                json!([block.description.as_str(), map])
            })
            .collect();
        assert_eq!(v["blocks"], json!(actual));
        assert!(!device.relay(1, true).await.unwrap());
        assert!(device.relay(0, false).await.unwrap());
        device.reboot().await.unwrap();
    };
    tokio::join!(client, server);
}

#[tokio::test]
async fn retries_a_dropped_connection_but_never_retries_unauthorized() {
    let (device, listener) = mock_device(false).await;
    let server = async {
        drop(listener.accept().await.unwrap());
        respond(&listener, &vectors()["http"][0], false, 401, json!({})).await;
    };
    let (response, ()) = tokio::join!(device.settings(), server);
    assert!(matches!(response, Err(RpcError::InvalidAuth)));
    assert!(matches!(
        Device::new(Ipv4Addr::LOCALHOST, Some(("bad:user", ""))),
        Err(RpcError::InvalidAuth)
    ));
}

#[tokio::test]
async fn truncated_reboot_response_does_not_replay_the_command() {
    let (device, listener) = mock_device(false).await;
    let server = async {
        let (stream, _) = listener.accept().await.unwrap();
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        assert_eq!(line, "GET /reboot HTTP/1.1\r\n");
        while !line.ends_with("\r\n\r\n") {
            assert_ne!(reader.read_line(&mut line).await.unwrap(), 0);
        }
        reader
            .get_mut()
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 20\r\n\r\n{")
            .await
            .unwrap();
        drop(reader);
        listener.accept().await.unwrap();
    };
    tokio::select! {
        _ = server => panic!("reboot was sent twice"),
        result = device.reboot() => assert!(matches!(result, Err(RpcError::Connect(_)))),
    }
}

#[tokio::test]
async fn dense_status_is_rejected_before_retention() {
    let (device, listener) = mock_device(false).await;
    let server = async {
        respond(
            &listener,
            &vectors()["http"][1],
            false,
            200,
            json!({"dense":vec![0; 20000]}),
        )
        .await;
    };
    let (response, ()) = tokio::join!(device.status(), server);
    assert!(matches!(response, Err(RpcError::StatusLimit)));
}
