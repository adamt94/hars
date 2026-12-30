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
        known: Default::default(),
    }
}

#[test]
fn firmware_host_identity_and_modes() {
    assert_eq!(host("http://ribbon.local:88/path").unwrap(), "ribbon.local");
    assert!(host("ribbon.local/foo").is_err());
    assert!(host("someone@ribbon").is_err());
    assert_eq!(mac(" 0200.0000.0001 ").unwrap(), "020000000001");
    assert!(validate_catalog(&json!({"effects":vec!["fx";513]})).is_err());
    let cases = fixtures();
    let mut raw = cases["cases"][0]["raw"].clone();
    assert!(Device::parse(String::new(), raw.clone(), Some("02:00:00:00:00:01")).is_ok());
    assert!(matches!(
        Device::parse(String::new(), raw.clone(), Some("020000000002")),
        Err("unique_id_mismatch")
    ));
    raw["info"]["ver"] = json!("0.13.3");
    assert!(matches!(
        Device::parse(String::new(), raw, None),
        Err("unsupported_version")
    ));
    for (bits, expected) in cases["modes"].as_object().unwrap() {
        assert_eq!(json!(entities::modes(bits.parse().unwrap())), *expected);
    }
}

#[tokio::test(start_paused = true)]
async fn ha_platforms_and_ordered_requests() {
    for case in fixtures()["cases"].as_array().unwrap() {
        let mut d = Device::parse(String::new(), case["raw"].clone(), None).unwrap();
        d.keep = case["keep"] == true;
        let mut e = entry();
        e.setup(&d).unwrap();
        let c = e.store.components();
        let rows = c.registry().unwrap().snapshot();
        let state = |uid: &Value| {
            let row = rows
                .entities
                .iter()
                .find(|r| r.unique_id.as_ref() == Some(uid))
                .unwrap();
            c.hass()
                .states()
                .get(&EntityId::parse(&row.entity_id).unwrap())
                .unwrap()
        };
        for light in case["lights"].as_array().unwrap() {
            let s = state(&light[0]);
            assert_eq!(s.state.as_str(), light[1].as_str().unwrap());
            for (key, value) in light[2].as_object().unwrap() {
                assert_eq!(s.attributes[key], *value, "{key}");
            }
            assert_eq!(s.attributes["supported_features"], light[3]);
            if !light[4].is_null() {
                assert_eq!(s.attributes["effect_list"], light[4]);
            }
        }
        for (uid, v) in case["sensors"].as_object().unwrap() {
            assert_eq!(
                state(&json!(uid)).state.as_str(),
                v.as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| v.to_string())
            );
        }
        for a in case["actions"].as_array().unwrap() {
            let row = rows
                .entities
                .iter()
                .find(|r| r.unique_id.as_ref() == Some(&a[0]))
                .unwrap();
            let call = EntityCallParams {
                entry_id: e.id.clone(),
                unique_id: a[0].as_str().unwrap().into(),
                domain: row.entity_id.split_once('.').unwrap().0.into(),
                service: a[1]
                    .as_str()
                    .unwrap()
                    .replace("set_native_value", "set_value"),
                data: a[2].as_object().unwrap().clone(),
            };
            if call.domain == "button" {
                assert_eq!(a[3][0][0], "/reset");
                continue;
            }
            let writes = d.commands(&call).unwrap();
            assert_eq!(
                json!(writes),
                Value::Array(
                    a[3].as_array()
                        .unwrap()
                        .iter()
                        .map(|v| v[1].clone())
                        .collect()
                )
            );
        }
    }
}

#[tokio::test(start_paused = true)]
async fn push_resizes_strip_and_rejects_different_controller() {
    let cases = fixtures();
    let mut d = Device::parse(String::new(), cases["cases"][0]["raw"].clone(), None).unwrap();
    let mut e = entry();
    e.setup(&d).unwrap();
    let c = e.store.components();
    let get = |name: &str| c.hass().states().get(&EntityId::parse(name).unwrap());
    assert!(get("light.ribbon_main").is_none());
    d.update(cases["cases"][2]["raw"].clone()).await.unwrap();
    e.publish(&d, false).unwrap();
    assert_eq!(
        get("light.ribbon_segment_2").unwrap().attributes["color_mode"],
        "color_temp"
    );
    assert_eq!(get("light.ribbon_main").unwrap().state.as_str(), "on");
    d.update(cases["cases"][0]["raw"].clone()).await.unwrap();
    e.publish(&d, false).unwrap();
    assert_eq!(
        get("light.ribbon_segment_2").unwrap().state.as_str(),
        "unavailable"
    );
    assert_eq!(
        get("light.ribbon_main").unwrap().state.as_str(),
        "unavailable"
    );
    assert_eq!(
        d.update(json!({"info":{"mac":"020000000002"}})).await,
        Err("unique_id_mismatch")
    );
}
