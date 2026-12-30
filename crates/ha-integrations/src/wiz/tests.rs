use super::*;
use crate::light::Profiles;
use ha_core::{EntityId, Hass};
use ha_registry::Registry;

fn fixtures() -> Value {
    serde_json::from_str(include_str!("vectors/device.json")).unwrap()
}
fn entry() -> Entry {
    let hass = Hass::new();
    let registry = Registry::in_memory(&hass, Default::default());
    let c = Components::new(&hass, registry, Profiles::default());
    let store = PluginEntityStore::builtin(DOMAIN, COMPONENTS, c, Arc::new(|_| panic!()));
    store.activate_entry("test");
    Entry {
        id: "test".into(),
        store,
    }
}

#[tokio::test(start_paused = true)]
async fn lights_sockets_scenes_and_commands_match_ha() {
    for case in fixtures().as_array().unwrap() {
        let d = Device::new(&case["config"], &case["model"]).unwrap();
        assert_eq!(d.title(), case["title"]);
        let e = entry();
        e.setup(&d, None, true).unwrap();
        let c = e.store.components();
        let rows = c.registry().unwrap().snapshot();
        let row = rows
            .entities
            .iter()
            .find(|r| r.unique_id.as_ref() == Some(&case["uid"]))
            .unwrap();
        let get = |id: &str| {
            c.hass()
                .states()
                .get(&EntityId::parse(id).unwrap())
                .unwrap()
        };
        for report in case["states"].as_array().unwrap() {
            e.publish(&d, &report[0], Some(1.25)).unwrap();
            let s = get(&row.entity_id);
            assert_eq!(s.state.as_str(), report[1].as_str().unwrap());
            if let Some(attrs) = report[2].as_object() {
                assert_eq!(s.attributes["supported_color_modes"], case["modes"]);
                if d.effects {
                    assert_eq!(s.attributes["effect_list"], case["effects"]);
                }
                for (k, v) in attrs {
                    assert_eq!(s.attributes[k], *v, "{} {k}", d.title());
                }
            }
        }
        let call = |data: Map<String, Value>| EntityCallParams {
            entry_id: e.id.clone(),
            unique_id: d.mac.clone(),
            domain: row.entity_id.split_once('.').unwrap().0.into(),
            service: "turn_on".into(),
            data,
        };
        for cmd in case["commands"].as_array().unwrap() {
            assert_eq!(
                d.command(&call(cmd[0].as_object().unwrap().clone()))
                    .unwrap(),
                cmd[1]["params"]
            );
        }
        assert_eq!(
            d.command(&EntityCallParams {
                service: "turn_off".into(),
                ..call(Map::new())
            }),
            Some(json!({"state":false}))
        );
        let power = rows
            .entities
            .iter()
            .find(|r| r.unique_id == Some(json!(format!("{}_power", d.mac))))
            .unwrap();
        assert_eq!(get(&power.entity_id).state.as_str(), "1.25");
        e.publish(
            &d,
            &json!({"state":true,"pc":3810,"speed":80,"ratio":10}),
            Some(1.25),
        )
        .unwrap();
        assert_eq!(get(&power.entity_id).state.as_str(), "3.81");
        for (enabled, key, field) in [
            (d.effects, "effect_speed", "speed"),
            (d.dual, "dual_head_ratio", "ratio"),
        ] {
            if !enabled {
                continue;
            }
            let uid = format!("{}_{key}", d.mac);
            let row = rows
                .entities
                .iter()
                .find(|r| r.unique_id == Some(json!(uid)))
                .unwrap();
            let set = EntityCallParams {
                domain: "number".into(),
                service: "set_value".into(),
                unique_id: uid,
                ..call(Map::from_iter([("value".into(), json!(42.0))]))
            };
            assert_eq!(d.command(&set), Some(json!({(field):42})));
            assert_ne!(get(&row.entity_id).state.as_str(), "unavailable");
        }
    }
}

#[tokio::test]
async fn legacy_firmware_and_peer_identity() {
    let peer = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let addr = peer.local_addr().unwrap();
    let mut case = fixtures()[1].take();
    case["config"]["drvConf"] = json!([20, 1]);
    let server = tokio::spawn(async move {
        let mut buf = [0; 512];
        for method in [
            "getSystemConfig",
            "getModelConfig",
            "getUserConfig",
            "getPilot",
            "getPower",
            "getSystemConfig",
        ] {
            let (n, src) = peer.recv_from(&mut buf).await.unwrap();
            let msg: Value = serde_json::from_slice(&buf[..n]).unwrap();
            assert_eq!(msg["method"], method);
            let mut response = json!({"method":method});
            match method {
                "getSystemConfig" => response["result"] = case["config"].clone(),
                "getModelConfig" | "getPower" => response["error"] = json!({"code":-32601}),
                "getUserConfig" => response["result"] = json!({"extRange":[2700,6500]}),
                _ => response["result"] = case["states"][1][0].clone(),
            }
            peer.send_to(br#"{"method":"other","result":{}}"#, src)
                .await
                .unwrap();
            peer.send_to(response.to_string().as_bytes(), src)
                .await
                .unwrap();
        }
    });
    let d = probe(addr, Some("0200000abcde")).await.unwrap();
    assert_eq!(d.kind, "rgbw");
    assert_eq!(d.kelvin, Some((2700, 6500)));
    let mut power = None;
    assert_eq!(
        d.refresh(addr, &mut power, true).await.unwrap()["state"],
        true
    );
    assert_eq!(power, None);
    assert!(probe(addr, Some("0200000abcdf")).await.is_err());
    server.await.unwrap();
}

#[tokio::test]
async fn udp_ignores_unrelated_replies_and_distinguishes_unsupported_from_rejected() {
    let peer = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let addr = peer.local_addr().unwrap();
    let server = async {
        let mut buf = [0; 256];
        for reply in [
            json!({"method":"getPower","error":{"code":-32601}}),
            json!({"method":"setPilot","result":{"success":false}}),
        ] {
            let (n, src) = peer.recv_from(&mut buf).await.unwrap();
            let msg: Value = serde_json::from_slice(&buf[..n]).unwrap();
            assert_eq!(msg["method"], reply["method"]);
            peer.send_to(br#"{"method":"getPilot","result":{}}"#, src)
                .await
                .unwrap();
            peer.send_to(reply.to_string().as_bytes(), src)
                .await
                .unwrap();
        }
    };
    let client = async {
        assert_eq!(
            request(addr, "getPower", Value::Null).await,
            Ok(Value::Null)
        );
        assert_eq!(
            request(addr, "setPilot", json!({"state":true})).await,
            Err(INVALID)
        );
    };
    tokio::join!(server, client);
}

#[tokio::test(start_paused = true)]
async fn imported_mac_only_device_keeps_area_and_entity_links() {
    let case = &fixtures()[0];
    let d = Device::new(&case["config"], &case["model"]).unwrap();
    let e = entry();
    let registry = e.store.components().registry().unwrap().clone();
    let original = registry.get_or_create_device(ha_registry::DeviceInfo {
        config_entry_id: e.id.clone(),
        connections: vec![json!(["mac", "02:00:00:0a:bc:de"])],
        suggested_area: Some("Studio".into()),
        name: Some("Lamp".into()),
        ..Default::default()
    });
    assert!(original.area_id.is_some());
    e.setup(&d, None, true).unwrap();
    let rows = registry.snapshot();
    assert_eq!(rows.devices.len(), 1);
    assert_eq!(rows.devices[0].area_id, original.area_id);
    assert!(rows.devices[0].identifiers.is_empty());
    assert_eq!(rows.devices[0].hw_version.as_deref(), Some("ESP01 01"));
    assert!(!rows.entities.is_empty());
    assert!(
        rows.entities
            .iter()
            .all(|row| row.device_id.as_ref() == Some(&original.id))
    );
}

#[tokio::test(start_paused = true)]
async fn loaded_socket_rechecks_identity_and_recovers_by_push() {
    let peer = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let addr = peer.local_addr().unwrap();
    let case = &fixtures()[4];
    let d = Device::new(&case["config"], &case["model"]).unwrap();
    let e = entry();
    e.setup(&d, None, false).unwrap();
    e.publish(&d, &json!({"state":false}), None).unwrap();
    let c = e.store.components();
    let push = c.wiz_push.fixture();
    let rows = c.registry().unwrap().snapshot();
    let id = EntityId::parse(
        &rows
            .entities
            .iter()
            .find(|r| r.unique_id == Some(json!(d.mac)))
            .unwrap()
            .entity_id,
    )
    .unwrap();
    let state = || c.hass().states().get(&id).unwrap().state.to_string();
    let (tx, mut rx) = mpsc::channel(1);
    let command = EntityCallParams {
        domain: "switch".into(),
        service: "turn_on".into(),
        unique_id: d.mac.clone(),
        entry_id: e.id.clone(),
        data: Map::new(),
    };
    // Keep Tokio from auto-advancing past the refresh deadline while the
    // kernel is delivering loopback datagrams. Advance time explicitly below.
    let clock = tokio::spawn(async {
        for _ in 0..10000 {
            tokio::task::yield_now().await;
        }
    });
    let task = tokio::spawn(async move { d.listen(addr, &e, &mut rx, None, true).await });
    let exchange = |method: &'static str, result: Value| {
        let peer = &peer;
        async move {
            let mut buf = [0; 512];
            let (n, src) = peer.recv_from(&mut buf).await.unwrap();
            let msg: Value = serde_json::from_slice(&buf[..n]).unwrap();
            assert_eq!(msg["method"], method);
            peer.send_to(
                json!({"method":method,"result":result})
                    .to_string()
                    .as_bytes(),
                src,
            )
            .await
            .unwrap();
        }
    };
    exchange("registration", json!({})).await;
    let (reply, done) = oneshot::channel();
    tx.send((command.clone(), reply)).await.unwrap();
    exchange("getSystemConfig", json!({"mac":"0200000abcdf"})).await;
    assert!(!done.await.unwrap());
    assert_eq!(state(), "unavailable");
    // No setPilot was sent. The next packet is the scheduled query.
    tokio::time::advance(Duration::from_secs(15)).await;
    exchange("getPilot", json!({"success":false})).await;
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    assert!(!task.is_finished());
    push(json!({"method":"syncPilot","params":{"mac":"0200000abcde","state":true}}));
    for _ in 0..20 {
        if state() == "on" {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert_eq!(state(), "on");
    let (reply, done) = oneshot::channel();
    tx.send((command.clone(), reply)).await.unwrap();
    exchange("getSystemConfig", case["config"].clone()).await;
    exchange("setPilot", json!({"success":true})).await;
    assert!(done.await.unwrap());
    tokio::time::advance(Duration::from_secs(1)).await;
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    assert_eq!(
        peer.try_recv(&mut [0; 512]).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    let (reply, done) = oneshot::channel();
    tx.send((command.clone(), reply)).await.unwrap();
    exchange("getSystemConfig", json!({"success":false})).await;
    assert!(!done.await.unwrap());
    assert_eq!(state(), "unavailable");
    // Lose the first acknowledgement, then reassign the address before
    // the retry. The replacement must receive only an identity query.
    let (reply, done) = oneshot::channel();
    tx.send((command.clone(), reply)).await.unwrap();
    exchange("getSystemConfig", case["config"].clone()).await;
    let mut buf = [0; 512];
    let (n, _) = peer.recv_from(&mut buf).await.unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&buf[..n]).unwrap()["method"],
        "setPilot"
    );
    tokio::time::advance(Duration::from_millis(751)).await;
    exchange("getSystemConfig", json!({"mac":"0200000abcdf"})).await;
    assert!(!done.await.unwrap());
    // Registration to a closed port must leave the independent route live.
    drop(peer);
    tokio::time::advance(Duration::from_secs(4)).await;
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
    push(json!({"method":"syncPilot","params":{"mac":"0200000abcde","state":false}}));
    for _ in 0..20 {
        if state() == "off" {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert_eq!(state(), "off");
    clock.abort();
    task.abort();
    let _ = task.await;
}

#[tokio::test(start_paused = true)]
async fn slow_identity_reply_reaches_the_original_probe_port() {
    let peer = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let addr = peer.local_addr().unwrap();
    let (reply, _done) = oneshot::channel();
    let clock = tokio::spawn(async {
        for _ in 0..10000 {
            tokio::task::yield_now().await;
        }
    });
    let task = tokio::spawn(async move {
        set_pilot(addr, json!({"state":true}), "0200000abcde", &reply).await
    });
    let mut buf = [0; 512];
    let (_, first) = peer.recv_from(&mut buf).await.unwrap();
    for delay in [751, 1501] {
        tokio::time::advance(Duration::from_millis(delay)).await;
        let (n, src) = peer.recv_from(&mut buf).await.unwrap();
        assert_eq!(src, first);
        assert_eq!(
            serde_json::from_slice::<Value>(&buf[..n]).unwrap()["method"],
            "getSystemConfig"
        );
    }
    tokio::time::advance(Duration::from_millis(850)).await;
    peer.send_to(
        br#"{"method":"getSystemConfig","result":{"mac":"0200000abcde"}}"#,
        first,
    )
    .await
    .unwrap();
    let (n, src) = peer.recv_from(&mut buf).await.unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&buf[..n]).unwrap()["method"],
        "setPilot"
    );
    peer.send_to(br#"{"method":"setPilot","result":{"success":true}}"#, src)
        .await
        .unwrap();
    assert_eq!(task.await.unwrap().unwrap()["success"], true);
    clock.abort();
}
