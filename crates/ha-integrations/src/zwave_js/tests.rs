use super::*;
use crate::light::Profiles;
use ha_core::Hass;
use ha_registry::Registry;
use tokio_tungstenite::tungstenite::protocol::Role;

fn entry() -> Entry {
    let hass = Hass::new();
    let registry = Registry::in_memory(&hass, Default::default());
    let components = Components::new(&hass, registry, Profiles::default());
    let store = PluginEntityStore::builtin(DOMAIN, COMPONENTS, components, Arc::new(|_| panic!()));
    store.activate_entry("test");
    Entry {
        id: "test".into(),
        store,
    }
}

fn call(id: u16) -> EntityCallParams {
    EntityCallParams {
        entry_id: "test".into(),
        unique_id: format!("42.{id}-37-0-currentValue"),
        domain: "switch".into(),
        service: "turn_on".into(),
        data: Map::new(),
    }
}

#[tokio::test(start_paused = true)]
async fn slow_node_does_not_block_other_nodes_or_disconnect() {
    let entry = entry();
    let mut nodes = entities::Nodes::new(42, &entry);
    for id in 1..=4 {
        let mut values = vec![json!({"commandClass":37,"property":"currentValue","value":false})];
        if id != 3 {
            values.push(
                json!({"commandClass":37,"property":"targetValue","metadata":{"writeable":id!=4}}),
            );
        }
        nodes
            .add(json!({"nodeId":id,"ready":true,"values":values}))
            .unwrap();
    }
    let (local, remote) = tokio::io::duplex(4096);
    let mut client = Socket::from_raw_socket(Box::new(local), Role::Client, None).await;
    let mut peer = Socket::from_raw_socket(Box::new(remote), Role::Server, None).await;
    let (tx, mut rx) = mpsc::channel::<Call>(16);
    let send = |id| {
        let (reply, done) = oneshot::channel();
        tx.try_send((call(id), reply)).unwrap();
        done
    };
    let server = async {
        let first = send(1);
        assert_eq!(
            crate::json_socket::read(&mut peer).await.unwrap()["nodeId"],
            1
        );
        let second = send(2);
        let msg = crate::json_socket::read(&mut peer).await.unwrap();
        assert_eq!(msg["nodeId"], 2);
        peer.send(Message::text(json!({"type":"result","messageId":msg["messageId"],"success":true,"result":{"result":{"status":2}}}).to_string())).await.unwrap();
        assert!(second.await.unwrap());
        assert!(timeout(LIMIT, first).await.is_err());
        assert!(send(3).await.unwrap());
        assert!(send(4).await.is_err());
        let third = send(1);
        crate::json_socket::read(&mut peer).await.unwrap();
        peer.send(Message::text(
            r#"{"type":"event","event":{"source":"node","nodeId":1,"event":"sleep"}}"#,
        ))
        .await
        .unwrap();
        assert!(third.await.unwrap());
        assert!(send(1).await.unwrap());
        peer.send(Message::text(
            r#"{"type":"event","event":{"source":"driver","event":"driver ready"}}"#,
        ))
        .await
        .unwrap();
    };
    let ((), result) = tokio::join!(server, listen(&mut client, &mut nodes, &mut rx));
    assert_eq!(result, Err(OFFLINE));
    assert_eq!(
        entry
            .store
            .components()
            .registry()
            .unwrap()
            .snapshot()
            .devices
            .len(),
        4
    );
    nodes.reconcile(&[1, 2, 3].into());
    assert_eq!(
        entry
            .store
            .components()
            .registry()
            .unwrap()
            .snapshot()
            .devices
            .len(),
        3
    );
}

#[tokio::test]
async fn strips_use_ha_endpoint_names() {
    let fixtures: Value = serde_json::from_str(include_str!("vectors/setup.json")).unwrap();
    for case in fixtures["strips"].as_array().unwrap() {
        let entry = entry();
        let mut nodes = entities::Nodes::new(42, &entry);
        let values:Vec<_>=case["endpoints"].as_array().unwrap().iter().map(|ep|json!({"commandClass":37,"property":"currentValue","endpoint":ep,"value":true})).collect();
        nodes
            .add(json!({"nodeId":7,"name":"Strip","ready":true,"values":values}))
            .unwrap();
        let rows = entry.store.components().registry().unwrap().snapshot();
        for (i, name) in case["names"].as_array().unwrap().iter().enumerate() {
            let suffix = name.as_str().unwrap();
            let id = if suffix.is_empty() {
                "switch.strip".into()
            } else {
                format!("switch.strip_{}", case["endpoints"][i])
            };
            let row = rows
                .entities
                .iter()
                .find(|row| row.entity_id == id)
                .unwrap();
            assert_eq!(row.original_name.as_deref().unwrap_or_default(), suffix);
        }
    }
}

#[tokio::test(start_paused = true)]
async fn group_larger_than_queue_reaches_server_before_any_reply() {
    let entry = entry();
    let mut nodes = entities::Nodes::new(42, &entry);
    for id in 1..=32 {
        nodes
            .add(json!({"nodeId":id,"ready":true,"values":[
                {"commandClass":37,"property":"currentValue","value":false},
                {"commandClass":37,"property":"targetValue"}
            ]}))
            .unwrap();
    }
    let (local, remote) = tokio::io::duplex(4096);
    let mut client = Socket::from_raw_socket(Box::new(local), Role::Client, None).await;
    let mut peer = Socket::from_raw_socket(Box::new(remote), Role::Server, None).await;
    let (tx, mut rx) = mpsc::channel::<Call>(16);
    let group = crate::light::join_all((1..=32).map(|id| dispatch(Some(tx.clone()), call(id))));
    let server = async {
        let mut requests = std::collections::BTreeMap::new();
        for _ in 0..32 {
            let mut msg = crate::json_socket::read(&mut peer).await.unwrap();
            requests.insert(msg["nodeId"].as_u64().unwrap(), msg["messageId"].take());
        }
        assert!(requests.keys().copied().eq(1..=32));
        for id in requests.into_values().rev() {
            let result = json!({"type":"result","messageId":id,"success":true});
            peer.send(Message::text(result.to_string())).await.unwrap();
        }
    };
    tokio::select! {
        result=listen(&mut client,&mut nodes,&mut rx)=>panic!("unexpected disconnect: {result:?}"),
        batch=timeout(LIMIT,async{tokio::join!(group,server)})=>{
            let (results,())=batch.expect("all switches must reach the server");
            assert!(results.iter().all(std::result::Result::is_ok));
        }
    }
}
