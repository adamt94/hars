use super::*;
use crate::light::Profiles;
use ha_core::{EntityId, Hass};
use ha_registry::Registry;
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
const ID: &str = "02:00:00:00:00:00:00:01";
#[tokio::test(start_paused = true)]
async fn reports_modes_and_service_packets_match_ha() {
    let cases: Vec<Value> = serde_json::from_str(include_str!("vectors/device.json")).unwrap();
    for case in cases {
        let e = entry();
        let sku = case["sku"].as_str().unwrap();
        let flags = e.add(ID, sku).unwrap();
        let c = e.store.components();
        let rows = c.registry().unwrap().snapshot();
        assert_eq!(rows.entities[0].unique_id, Some(json!(ID)));
        let id = EntityId::parse(&rows.entities[0].entity_id).unwrap();
        let mut s = State::default();
        for report in case["reports"].as_array().unwrap() {
            s.report(&report[0]).unwrap();
            e.publish(ID, flags, s);
            let actual = c.hass().states().get(&id).unwrap();
            assert_eq!(actual.state.as_str(), report[1].as_str().unwrap());
            assert_eq!(actual.attributes["supported_color_modes"], case["modes"]);
            for (key, v) in report[2].as_object().unwrap() {
                assert_eq!(&actual.attributes[key], v, "{sku} {key}");
            }
        }
        for action in case["actions"].as_array().unwrap() {
            let packets = s
                .command(flags, "turn_on", action[0].as_object().unwrap())
                .unwrap();
            assert_eq!(json!(packets), action[1], "{sku}");
        }
        assert_eq!(
            json!(s.command(flags, "turn_off", &Map::new()).unwrap()),
            json!([{"msg":{"cmd":"turn","data":{"value":0}}}])
        );
    }
}
#[tokio::test(start_paused = true)]
async fn discovery_tracks_address_changes_and_ignores_untrusted_status() {
    let e = entry();
    let ip = Ipv4Addr::LOCALHOST;
    let peer = UdpSocket::bind((ip, 0)).await.unwrap();
    let lan = Lan {
        socket: UdpSocket::bind((ip, 0)).await.unwrap(),
        interfaces: vec![],
        command_port: peer.local_addr().unwrap().port(),
    };
    let mut devices = Devices::new();
    let mut scan = json!({"cmd":"scan","data":{"device":ID,"sku":"H6004","ip":"192.0.2.4"}});
    e.handle(&lan, &mut devices, ip, &scan).await;
    assert!(devices.is_empty());
    scan["data"]["ip"] = Value::Null;
    e.handle(&lan, &mut devices, ip, &scan).await;
    let mut buf = [0; 256];
    let n = peer.recv(&mut buf).await.unwrap();
    assert_eq!(&buf[..n], STATUS);
    let c = e.store.components();
    let rows = c.registry().unwrap().snapshot();
    let id = EntityId::parse(&rows.entities[0].entity_id).unwrap();
    let state = || c.hass().states().get(&id).unwrap().state.to_string();
    let mut report = json!({"cmd":"devStatus","data":{"onOff":1,"brightness":51,"color":{"r":80,"g":121,"b":202},"colorTemInKelvin":0}});
    e.handle(&lan, &mut devices, Ipv4Addr::new(127, 0, 0, 2), &report)
        .await;
    assert_eq!(state(), "off");
    e.handle(&lan, &mut devices, ip, &report).await;
    assert_eq!(state(), "on");
    report["data"]["onOff"] = json!(0);
    report["data"]["brightness"] = json!(101);
    e.handle(&lan, &mut devices, ip, &report).await;
    assert_eq!(state(), "on");
    let call = || EntityCallParams {
        domain: "light".into(),
        entry_id: e.id.clone(),
        unique_id: ID.into(),
        service: "turn_off".into(),
        data: Map::new(),
    };
    e.control(&lan, &mut devices, call()).await.unwrap();
    let n = peer.recv(&mut buf).await.unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&buf[..n]).unwrap()["msg"]["cmd"],
        "turn"
    );
    assert_eq!(state(), "off");
    tokio::time::advance(TIMEOUT).await;
    assert!(e.control(&lan, &mut devices, call()).await.is_none());
    scan["data"]["device"] = json!("02:00:00:00:00:00:00:02");
    e.handle(&lan, &mut devices, ip, &scan).await;
    assert_eq!(state(), "unavailable");
    assert!(e.control(&lan, &mut devices, call()).await.is_none());
    scan["data"]["device"] = json!(ID);
    e.handle(&lan, &mut devices, ip, &scan).await;
    assert_eq!(state(), "off");
    assert_eq!(c.registry().unwrap().snapshot().entities.len(), 2);
}
