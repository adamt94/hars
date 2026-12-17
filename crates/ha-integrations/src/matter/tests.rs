use super::*;
use crate::light::Profiles;
use ha_core::Hass;
use ha_registry::Registry;

#[tokio::test]
async fn cluster_discovery_matches_ha_and_removal_detaches_adapters() {
    let hass = Hass::new();
    let registry = Registry::in_memory(&hass, Default::default());
    let components = Components::new(&hass, registry.clone(), Profiles::default());
    let store = PluginEntityStore::matter(components, Arc::new(|_| panic!("unexpected command")));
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
            json!({"1/29/0":[{"0":257}],"1/6/0":true,"1/8/0":150}),
            "turn_on",
            json!({"brightness":180}),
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
            json!({"1/514/0":1,"1/514/2":30,"1/514/3":30}),
            "turn_off",
            json!({}),
            "1/514/2",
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
        if !service.is_empty() {
            let call = EntityCallParams {
                entry_id: "test".into(),
                unique_id: uid.into(),
                domain: domain.into(),
                service: service.into(),
                data: data.as_object().unwrap().clone(),
            };
            let request = nodes.command(call).unwrap();
            let args = &request["args"];
            assert_eq!(
                args.get("command_name").unwrap_or(&args["attribute_path"]),
                command
            );
        }
        nodes
            .event(json!({"event":"node_removed","data":7}))
            .unwrap();
        assert!(hass.states().get(&id).is_none());
    }
}
