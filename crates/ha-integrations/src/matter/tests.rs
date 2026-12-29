use super::*;
use crate::light::Profiles;
use ha_core::Hass;
use ha_registry::Registry;

#[tokio::test]
async fn cluster_discovery_matches_ha_and_removal_detaches_adapters() {
    let hass = Hass::new();
    let registry = Registry::in_memory(&hass, Default::default());
    let components = Components::new(&hass, registry.clone(), Profiles::default());
    let store = PluginEntityStore::builtin(
        DOMAIN,
        COMPONENTS,
        components,
        Arc::new(|_| panic!("unexpected command")),
    );
    store.activate_entry("test");
    let entry = Entry {
        id: "test".into(),
        store,
    };
    let mut nodes = entities::Nodes::new(42, &entry);
    let expected: Value = serde_json::from_str(include_str!("vectors/setup.json")).unwrap();
    for (domain, attrs, service, data, command) in [
        (
            "switch",
            json!({"1/29/0":[{"0":266}],"1/6/0":true}),
            "turn_off",
            json!({}),
            "Off",
        ),
        (
            "light",
            json!({"1/29/0":[{"0":257}],"1/6/0":true,"1/8/0":254,"0/40/2":4107,"0/40/4":8475,"0/40/8":"v1.0","0/40/10":"v1.0"}),
            "turn_on",
            json!({"brightness":1,"transition":2}),
            "MoveToLevelWithOnOff",
        ),
        ("sensor", json!({"1/1026/0":2100}), "", json!({}), ""),
        ("binary_sensor", json!({"1/1030/0":1}), "", json!({}), ""),
        ("button", json!({"1/3/1":1}), "press", json!({}), "Identify"),
        (
            "climate",
            json!({"1/513/0":2000,"1/513/28":4,"1/513/18":2100}),
            "set_temperature",
            json!({"temperature":20.5}),
            "1/513/18",
        ),
        (
            "cover",
            json!({"1/258/0":0,"1/258/10":1}),
            "open_cover",
            json!({}),
            "UpOrOpen",
        ),
        (
            "fan",
            json!({"1/6/0":true,"1/514/0":1,"1/514/2":30,"1/514/3":30}),
            "turn_off",
            json!({}),
            "1/514/0",
        ),
        (
            "lock",
            json!({"1/257/0":1}),
            "unlock",
            json!({}),
            "UnlockDoor",
        ),
        (
            "select",
            json!({"1/80/3":1,"1/80/2":[{"0":"Test","1":1}]}),
            "select_option",
            json!({"option":"Test"}),
            "ChangeToMode",
        ),
        (
            "number",
            json!({"1/8/17":50}),
            "set_value",
            json!({"value":100}),
            "1/8/17",
        ),
        (
            "vacuum",
            json!({"1/84/1":1,"1/97/4":1}),
            "pause",
            json!({}),
            "Pause",
        ),
    ] {
        nodes.event(json!({"event":"node_added","data":{"node_id":7,"available":true,"attributes":attrs}})).unwrap();
        let uid = expected["ids"][domain].as_str().unwrap();
        let rows = registry.snapshot();
        let row = rows
            .entities
            .iter()
            .find(|r| r.unique_id.as_ref().and_then(Value::as_str) == Some(uid))
            .unwrap_or_else(|| panic!("{domain}"));
        let id = ha_core::EntityId::parse(&row.entity_id).unwrap();
        assert!(hass.states().get(&id).is_some(), "{domain}");
        if domain == "lock" {
            for raw in 0..4 {
                nodes
                    .event(json!({"event":"attribute_updated","data":[7,"1/257/0",raw]}))
                    .unwrap();
                assert_eq!(
                    expected["reports"]["lock"][raw],
                    hass.states().get(&id).unwrap().state.as_str()
                );
            }
        }
        if domain == "fan" {
            nodes
                .event(json!({"event":"attribute_updated","data":[7,"1/6/0",false]}))
                .unwrap();
            let state = hass.states().get(&id).unwrap();
            assert_eq!(
                expected["reports"]["fan"],
                json!([state.state.as_str(), state.attributes["percentage"]])
            );
        }
        if !service.is_empty() {
            let call = EntityCallParams {
                entry_id: "test".into(),
                unique_id: uid.into(),
                domain: domain.into(),
                service: service.into(),
                data: data.as_object().unwrap().clone(),
            };
            if domain == "fan" {
                nodes
                    .event(json!({"event":"attribute_updated","data":[7,"1/514/3",0]}))
                    .unwrap();
                let mut on = call.clone();
                on.service = "turn_on".into();
                assert_eq!(nodes.command(on).unwrap()["args"]["value"], 30);
            }
            let request = nodes.command(call).unwrap();
            let args = &request["args"];
            if domain == "light" {
                assert_eq!(args["payload"]["level"], expected["level"]);
                assert_eq!(args["payload"]["transitionTime"], 0);
                assert_eq!(
                    hass.states().get(&id).unwrap().attributes["brightness"],
                    expected["brightness"]
                );
            }
            assert_eq!(
                args.get("command_name").unwrap_or(&args["attribute_path"]),
                command
            );
        }
        nodes
            .event(json!({"event":"node_removed","data":7}))
            .unwrap();
        assert!(hass.states().get(&id).is_none());
        assert!(registry.snapshot().entities.is_empty());
        assert!(registry.snapshot().devices.is_empty());
    }
    nodes
        .add(json!({"node_id":7,"available":true,"attributes":{
            "3/29/0":[{"0":14}],"3/29/3":[1,2],"2/29/0":[{"0":19}],"2/29/3":[1],
            "2/57/5":"Bridge child","2/57/17":true,"1/1026/0":2200
        }}))
        .unwrap();
    assert_eq!(
        registry.snapshot().entities[0].unique_id.as_ref(),
        Some(&expected["child"])
    );
    nodes
        .event(json!({"event":"attribute_updated","data":[7,"2/57/17",false]}))
        .unwrap();
    let id = ha_core::EntityId::parse("sensor.bridge_child_temperature").unwrap();
    assert_eq!(
        hass.states().get(&id).unwrap().state.as_str(),
        "unavailable"
    );
    nodes
        .event(json!({"event":"endpoint_removed","data":{"node_id":7,"endpoint_id":2}}))
        .unwrap();
    assert!(hass.states().get(&id).is_none());
    assert!(registry.snapshot().devices.is_empty());
    assert!(registry.snapshot().entities.is_empty());
}
