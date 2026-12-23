//! A device's registry rows, as `CastMediaPlayerEntity` makes them on every
//! start: the device and its `media_player`.

use super::DOMAIN;
use super::hub::Hub;
use super::models::Device;
use super::status::CastType;
use ha_registry::{DeviceInfo, EntityPatch};
use serde_json::json;

/// `supported_features` before a device is reached.
const UNREACHED: i64 = 896;

pub(super) fn register(hub: &Hub, device: &Device, name: &str, cast_type: CastType, maker: &str) {
    let Some(registry) = hub.components.registry() else {
        return;
    };
    // Rows made now would be gone after a restart; it runs on those there.
    if registry.read_only().is_some() {
        return;
    }
    let entry_id = &hub.entry_id;
    let row = registry.get_or_create_device(DeviceInfo {
        config_entry_id: entry_id.clone(),
        identifiers: vec![json!([DOMAIN, device.uuid.hex()])],
        manufacturer: Some(maker.to_owned()),
        model: Some(device.model.clone()),
        name: Some(name.to_owned()),
        ..Default::default()
    });
    let patch = EntityPatch {
        capabilities: Some(Some(json!({}))),
        config_entry_id: Some(Some(entry_id.clone())),
        device_id: Some(Some(row.id.clone())),
        entity_category: Some(None),
        has_entity_name: Some(true),
        object_id_base: Some(None),
        original_device_class: Some(cast_type.is_audio().then(|| "speaker".to_owned())),
        original_icon: Some(None),
        original_name: Some(None),
        pref_disable_new: hub.disable_new,
        supported_features: Some(UNREACHED),
        translation_key: Some(None),
        unit_of_measurement: Some(None),
        ..Default::default()
    };
    let unique_id = device.uuid.to_string();
    let entity = registry.get_or_create_entity("media_player", DOMAIN, &unique_id, None, patch);
    // `EntityPlatform._async_add_entity`: an entity of a disabled device is
    // disabled with it.
    if row.disabled_by.is_some() && entity.disabled_by.is_none() {
        let disabled = EntityPatch {
            disabled_by: Some(Some("device".into())),
            ..Default::default()
        };
        registry.update_entity(&entity.entity_id, disabled);
    }
}
