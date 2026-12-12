use super::*;

#[test]
fn identities_match_home_assistant() {
    let v: Value = serde_json::from_str(include_str!("vectors/identity.json")).unwrap();
    assert_eq!(mac("02-00-00-00-00-AA").unwrap(), v["mac"]);
    assert_eq!(mac("12:34"), None);
    for (suffix, key, _) in FEATURES {
        let key = if key.is_empty() { "state" } else { key };
        assert_eq!(
            unique_id(v["device_id"].as_str().unwrap(), suffix),
            v["entities"][key]
        );
    }
}

#[tokio::test(start_paused = true)]
async fn commands_wait_for_the_active_session() {
    let hass = Hass::new();
    let id = EntityId::parse("switch.test_plug").unwrap();
    let (tx, mut rx) = mpsc::channel(1);
    let relay = Relay {
        hass: hass.clone(),
        id: id.clone(),
        tx,
    };
    assert!(!relay.available());
    hass.set_state(id.clone(), "off", Map::new());
    assert!(relay.available());
    assert!(!relay.is_on());
    let (result, ()) = tokio::join!(relay.turn(true), async {
        let cmd = rx.recv().await.unwrap();
        assert!(cmd.on);
        assert!(!relay.is_on());
        hass.set_state(id, "on", Map::new());
        cmd.reply.send(true).unwrap();
    });
    result.unwrap();
    assert!(relay.is_on());
    drop(rx);
    assert!(!relay.available());
    assert!(relay.turn(false).await.is_err());
}

#[tokio::test(start_paused = true)]
async fn credentials_are_private_and_removed_with_the_entry() {
    let dir = std::env::temp_dir().join(format!("hars-plug-{:032x}", rand::random::<u128>()));
    std::fs::create_dir_all(dir.join(".storage")).unwrap();
    let entries = ConfigEntries::load(&Hass::new(), &dir);
    assert!(secret_path(&entries, "../../auth").is_none());
    let key = save(
        &entries,
        Credentials {
            username: "example".into(),
            password: "fixture".into(),
        },
    )
    .await
    .unwrap();
    let path = secret_path(&entries, &key).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    }
    let saved: Credentials = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(saved.password, "fixture");
    let entry = json!({"data":{"credential_id":key}});
    forget(&entries, entry.as_object().unwrap()).await;
    assert!(!path.exists());
    std::fs::remove_dir_all(dir).unwrap();
}
