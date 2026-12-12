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
    let (key, guard) = save(
        &entries,
        Credentials {
            username: "example".into(),
            password: "fixture".into(),
        },
    )
    .await
    .unwrap();
    guard.commit();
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

#[tokio::test(start_paused = true)]
async fn meter_only_plug_still_reports_watts() {
    let values = poll_energy(
        true,
        async { Err(tapo::Error::DeviceNotFound) },
        async {
            Ok(tapo::responses::EnergyMeterDataResult {
                power_mw: 12345,
                current_ma: 0,
                voltage_mv: 0,
                energy_wh: 0,
                energy_mwh: 0,
            })
        },
        async { panic!("meter supplied power") },
    )
    .await;
    assert_eq!(values, [Some("12.345".into()), None, None]);
    let values = poll_energy(
        true,
        async {
            Ok(serde_json::from_value(json!({
       "local_time":"2026-01-01 01:00:00","current_power":0,"today_energy":250,"month_energy":3140,
       "today_runtime":10,"month_runtime":20}))
            .unwrap())
        },
        async { panic!("usage supplied power") },
        async { panic!("usage supplied power") },
    )
    .await;
    assert_eq!(
        values,
        [Some("0.0".into()), Some("0.25".into()), Some("3.14".into())]
    );
}

#[test]
fn recover_only_a_different_address_for_the_same_plug() {
    let old = Ipv4Addr::new(192, 0, 2, 1);
    let new = Ipv4Addr::new(192, 0, 2, 2);
    let found = [("other".into(), old), ("plug".into(), new)];
    assert_eq!(moved(&found, "plug", old), Some(new));
    assert_eq!(moved(&found, "plug", new), None);
    assert_eq!(moved(&found, "absent", old), None);
}

#[test]
fn a_cancelled_flow_does_not_keep_credentials() {
    let dir = std::env::temp_dir().join(format!("hars-cancel-{:032x}", rand::random::<u128>()));
    std::fs::create_dir_all(dir.join(".storage")).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    let path = runtime.block_on(async {
        let entries = ConfigEntries::load(&Hass::new(), &dir);
        let (key, pending) = save(
            &entries,
            Credentials {
                username: "example".into(),
                password: "fixture".into(),
            },
        )
        .await
        .unwrap();
        let path = secret_path(&entries, &key).unwrap();
        assert!(path.exists());
        // Keep the request alive until the runtime cancels its tasks.
        tokio::spawn(async move {
            let _pending = pending;
            std::future::pending::<()>().await;
        });
        tokio::task::yield_now().await;
        assert!(path.exists());
        path
    });
    // Shutdown joins blocking jobs, including the cancelled write's cleanup.
    drop(runtime);
    assert!(!path.exists());
    std::fs::remove_dir_all(dir).unwrap();
}
