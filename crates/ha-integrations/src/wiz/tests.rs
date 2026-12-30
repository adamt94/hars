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
