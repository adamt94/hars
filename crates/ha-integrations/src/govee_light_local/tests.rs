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
        assert_eq!(
            rows.entities[0].translation_key.as_deref(),
            Some("govee_light")
        );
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
        sockets: vec![UdpSocket::bind((ip, 0)).await.unwrap()],
        command_port: peer.local_addr().unwrap().port(),
    };
    let mut devices = Devices::new();
    let mut scan = json!({"cmd":"scan","data":{"device":ID,"sku":"H6004","ip":"192.0.2.4"}});
    e.handle(&lan, &mut devices, (0, ip), &scan).await;
    assert!(devices.is_empty());
    scan["data"]["ip"] = Value::Null;
    e.handle(&lan, &mut devices, (0, ip), &scan).await;
    let mut buf = [0; 256];
    let n = peer.recv(&mut buf).await.unwrap();
    assert_eq!(&buf[..n], STATUS);
    let c = e.store.components();
    let rows = c.registry().unwrap().snapshot();
    let id = EntityId::parse(&rows.entities[0].entity_id).unwrap();
    let state = || c.hass().states().get(&id).unwrap().state.to_string();
    let mut report = json!({"cmd":"devStatus","data":{"onOff":1,"brightness":51,"color":{"r":80,"g":121,"b":202},"colorTemInKelvin":0}});
    e.handle(
        &lan,
        &mut devices,
        (0, Ipv4Addr::new(127, 0, 0, 2)),
        &report,
    )
    .await;
    assert_eq!(state(), "off");
    e.handle(&lan, &mut devices, (0, ip), &report).await;
    assert_eq!(state(), "on");
    report["data"]["onOff"] = json!(0);
    report["data"]["brightness"] = json!(101);
    e.handle(&lan, &mut devices, (0, ip), &report).await;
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
    e.handle(&lan, &mut devices, (0, ip), &scan).await;
    assert_eq!(state(), "unavailable");
    assert!(e.control(&lan, &mut devices, call()).await.is_none());
    scan["data"]["device"] = json!(ID);
    e.handle(&lan, &mut devices, (0, ip), &scan).await;
    assert_eq!(state(), "off");
    assert_eq!(c.registry().unwrap().snapshot().entities.len(), 2);
}

// Linux provides the entire 127/8 range without provisioning aliases.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn excluded_interface_cannot_create_or_move_a_light() {
    let enabled = Ipv4Addr::LOCALHOST;
    let excluded = Ipv4Addr::new(127, 0, 0, 2);
    let src = Ipv4Addr::new(127, 0, 0, 3);
    let moved = Ipv4Addr::new(127, 0, 0, 4);
    let peer = UdpSocket::bind((src, 0)).await.unwrap();
    let other = UdpSocket::bind((moved, 0)).await.unwrap();
    let mut lan = Lan::bind(vec![enabled], 0, false).await.unwrap();
    lan.command_port = peer.local_addr().unwrap().port();
    let port = lan.sockets[0].local_addr().unwrap().port();
    let packet = json!({"msg":{"cmd":"scan","data":{"device":ID,"sku":"H6004"}}}).to_string();
    let e = entry();
    let mut devices = Devices::new();
    let mut buf = [0; 512];
    for (from, expected) in [(&peer, src), (&other, moved)] {
        // Packets to the excluded address must not reach the receive queue.
        other
            .send_to(packet.as_bytes(), (excluded, port))
            .await
            .unwrap();
        peer.send_to(packet.as_bytes(), (excluded, port))
            .await
            .unwrap();
        from.send_to(packet.as_bytes(), (enabled, port))
            .await
            .unwrap();
        let (n, i, ip) = tokio::time::timeout(Duration::from_secs(2), lan.recv(&mut buf))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(ip, expected);
        let msg: Value = serde_json::from_slice(&buf[..n]).unwrap();
        e.handle(&lan, &mut devices, (i, ip), &msg["msg"]).await;
        assert_eq!(devices[ID].route, Some((0, expected)));
        assert_eq!(devices.len(), 1);
        assert_eq!(
            lan.sockets[0].try_recv(&mut buf).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
    }
}

#[tokio::test(start_paused = true)]
async fn expired_fingerprints_free_capacity_and_keep_registry_identity() {
    let ip = Ipv4Addr::LOCALHOST;
    let peer = UdpSocket::bind((ip, 0)).await.unwrap();
    let lan = Lan {
        sockets: vec![UdpSocket::bind((ip, 0)).await.unwrap()],
        command_port: peer.local_addr().unwrap().port(),
    };
    let e = entry();
    let c = e.store.components();
    let mut devices = Devices::new();
    let scan = |id: &str| json!({"cmd":"scan","data":{"device":id,"sku":"H6004"}});
    e.handle(&lan, &mut devices, (0, ip), &scan(ID)).await;
    let original = c.registry().unwrap().snapshot().entities[0].id.clone();
    for i in 1..512 {
        devices.insert(
            format!("{i:016x}"),
            Device {
                route: Some((0, ip)),
                seen: Instant::now(),
                flags: 0,
                state: State::default(),
                available: false,
            },
        );
    }
    let entity_id =
        EntityId::parse(&c.registry().unwrap().snapshot().entities[0].entity_id).unwrap();
    let new_id = "02:00:00:00:00:00:00:02";
    // Another fingerprint on the same route cannot force early eviction.
    e.handle(&lan, &mut devices, (0, ip), &scan(new_id)).await;
    assert!(!devices.contains_key(new_id));
    assert_eq!(devices[ID].route, None);
    let call = EntityCallParams {
        domain: "light".into(),
        entry_id: e.id.clone(),
        unique_id: ID.into(),
        service: "turn_on".into(),
        data: Map::new(),
    };
    assert!(e.control(&lan, &mut devices, call).await.is_none());
    let report = json!({"cmd":"devStatus","data":{"onOff":1,"brightness":51,"color":{"r":80,"g":121,"b":202},"colorTemInKelvin":0}});
    e.handle(&lan, &mut devices, (0, ip), &report).await;
    assert_eq!(
        c.hass().states().get(&entity_id).unwrap().state.as_str(),
        "unavailable"
    );
    tokio::time::advance(TIMEOUT).await;
    e.handle(
        &lan,
        &mut devices,
        (0, Ipv4Addr::new(127, 0, 0, 2)),
        &scan(new_id),
    )
    .await;
    assert_eq!(devices.len(), 1);
    assert!(devices.contains_key(new_id));
    assert_eq!(
        c.hass().states().get(&entity_id).unwrap().state.as_str(),
        "unavailable"
    );
    drop(e);
    assert_eq!(
        c.hass().states().get(&entity_id).unwrap().state.as_str(),
        "unavailable"
    );
    let store = PluginEntityStore::builtin(DOMAIN, COMPONENTS, c.clone(), Arc::new(|_| panic!()));
    store.activate_entry("test");
    let e = Entry {
        id: "test".into(),
        store,
    };
    let mut devices = Devices::new();
    e.handle(&lan, &mut devices, (0, ip), &scan(ID)).await;
    let rows = c.registry().unwrap().snapshot();
    assert_eq!(rows.entities.len(), 2);
    assert!(
        rows.entities
            .iter()
            .any(|r| r.id == original && r.unique_id == Some(json!(ID)))
    );
}

#[test]
fn fallback_enables_whole_adapters_including_ipv6_qualified_ones() {
    let link = Ipv4Addr::new(169, 254, 1, 2);
    let normal = Ipv4Addr::new(192, 0, 2, 1);
    let addresses = [
        ("a", IpAddr::V4(link)),
        ("a", "2001:db8::1".parse().unwrap()),
        ("b", IpAddr::V4(normal)),
    ];
    assert_eq!(enabled_ips(&addresses, &[], None), [link, normal]);
    assert_eq!(enabled_ips(&addresses, &[], Some(normal.into())), [normal]);
    assert_eq!(
        enabled_ips(&addresses, &["a".into()], Some(normal.into())),
        [link]
    );
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn confirmation_tolerates_an_occupied_address_but_setup_retries() {
    let occupied = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let port = occupied.local_addr().unwrap().port();
    let ips = vec![Ipv4Addr::new(127, 0, 0, 2), Ipv4Addr::LOCALHOST];
    assert!(Lan::bind(ips.clone(), port, false).await.is_err());
    let lan = Lan::bind(ips, port, true).await.unwrap();
    assert_eq!(lan.sockets.len(), 1);
}

#[tokio::test(start_paused = true)]
async fn reload_keeps_offline_registry_placeholder_without_rediscovery() {
    let e = entry();
    let c = e.store.components();
    let flags = e.add(ID, "H6004").unwrap();
    e.publish(ID, flags, State::default());
    let id = EntityId::parse(&c.registry().unwrap().snapshot().entities[0].entity_id).unwrap();
    drop(e);
    let offline = c.hass().states().get(&id).unwrap();
    assert_eq!(offline.state.as_str(), "unavailable");
    assert_eq!(offline.attributes["restored"], true);
    let store = PluginEntityStore::builtin(DOMAIN, COMPONENTS, c.clone(), Arc::new(|_| panic!()));
    store.activate_entry("test");
    drop(Entry {
        id: "test".into(),
        store,
    });
    assert!(Arc::ptr_eq(&offline, &c.hass().states().get(&id).unwrap()));
}
