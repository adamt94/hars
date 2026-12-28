//! Device and entity registry setup for `esphome`, mirroring
//! `components/esphome/manager.py::_async_setup_device_registry` and
//! `components/esphome/entity.py` / `entry_data.py::build_device_unique_id`.

use super::DOMAIN;
use super::proto::{self, DeviceInfoResponse, EntityInfo};
use ha_core::Hass;
use ha_registry::{Device, DeviceInfo, Entity, EntityPatch, Registry};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;

/// HA's `build_device_unique_id(mac, entity_info)`:
/// `{mac}-{entity_type}-{object_id}`, plus `@{device_id}` for sub-devices.
pub fn unique_id(mac: &str, info: &EntityInfo) -> String {
    let base = format!("{mac}-{}-{}", info.unique_type_name(), info.object_id());
    match info.device_id() {
        0 => base,
        id => format!("{base}@{id}"),
    }
}

/// Valid HA icon (`cv.icon`: `domain:name`, non-empty on both sides).
pub fn valid_icon(icon: &str) -> Option<String> {
    let (prefix, rest) = icon.split_once(':')?;
    if !prefix.is_empty() && !rest.is_empty() {
        Some(icon.to_owned())
    } else {
        None
    }
}

/// Valid HA `CoverDeviceClass` (`try_parse_enum(CoverDeviceClass, ...)`).
pub fn valid_cover_device_class(dc: &str) -> Option<&'static str> {
    match dc {
        "awning" => Some("awning"),
        "blind" => Some("blind"),
        "curtain" => Some("curtain"),
        "damper" => Some("damper"),
        "door" => Some("door"),
        "garage" => Some("garage"),
        "gate" => Some("gate"),
        "shade" => Some("shade"),
        "shutter" => Some("shutter"),
        "window" => Some("window"),
        _ => None,
    }
}

/// Registered devices for one ESPHome config entry: main device and any
/// sub-devices keyed by their `device_id`.
pub struct RegisteredDevices {
    pub main: Arc<Device>,
    pub sub: HashMap<u32, Arc<Device>>,
}

impl RegisteredDevices {
    pub fn for_entity(&self, device_id: u32) -> &Arc<Device> {
        if device_id == 0 {
            &self.main
        } else {
            self.sub.get(&device_id).unwrap_or(&self.main)
        }
    }

    pub fn display_name(&self, device_id: u32) -> &str {
        let dev = self.for_entity(device_id);
        dev.name_by_user
            .as_deref()
            .filter(|n| !n.is_empty())
            .or(dev.name.as_deref())
            .unwrap_or("")
    }
}

/// Register/update the main ESPHome device and all sub-devices in the device
/// registry, removing any stale devices that no longer exist on the node.
pub fn setup_devices(
    registry: &Registry,
    entry_id: &str,
    host: &str,
    info: &DeviceInfoResponse,
) -> RegisteredDevices {
    let formatted_mac = ha_registry::format_mac(&info.mac_address);
    let main_conn = json!(["mac", formatted_mac]);

    let (manufacturer, model, sw_version) = device_metadata(info);
    let configuration_url = if info.webserver_port > 0 {
        let h = if host.contains(':') {
            format!("[{host}]")
        } else {
            host.to_owned()
        };
        Some(format!("http://{h}:{}", info.webserver_port))
    } else {
        None
    };
    let suggested_area = info
        .area
        .as_ref()
        .map(|a| a.name.as_str())
        .filter(|s| !s.is_empty())
        .or_else(|| (!info.suggested_area.is_empty()).then_some(info.suggested_area.as_str()))
        .map(str::to_owned);

    let main_name = if !info.friendly_name.is_empty() {
        info.friendly_name.clone()
    } else {
        info.name.clone()
    };

    // Remove devices belonging to this config entry that are no longer valid.
    let valid_sub_ids: Vec<Value> = info
        .devices
        .iter()
        .map(|d| json!([DOMAIN, format!("{}_{}", info.mac_address, d.device_id)]))
        .collect();
    let stale: Vec<String> = registry
        .snapshot()
        .devices
        .iter()
        .filter(|d| d.config_entries.iter().any(|e| e == entry_id))
        .filter(|d| {
            !d.connections.contains(&main_conn)
                && !d.identifiers.iter().any(|i| valid_sub_ids.contains(i))
        })
        .map(|d| d.id.clone())
        .collect();
    for id in stale {
        registry.remove_device_entry(&id, entry_id);
    }

    let main = registry.get_or_create_device(DeviceInfo {
        config_entry_id: entry_id.to_owned(),
        connections: vec![main_conn],
        name: Some(main_name.clone()),
        manufacturer: Some(manufacturer.clone()),
        model: model.clone(),
        sw_version: sw_version.clone(),
        configuration_url,
        suggested_area,
        ..Default::default()
    });

    let mut areas_by_id: HashMap<u32, &str> = info
        .areas
        .iter()
        .map(|a| (a.area_id, a.name.as_str()))
        .collect();
    if let Some(area) = &info.area {
        areas_by_id.insert(area.area_id, area.name.as_str());
    }

    let mut sub = HashMap::with_capacity(info.devices.len());
    for sd in &info.devices {
        let sub_area = areas_by_id
            .get(&sd.area_id)
            .copied()
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let sub_name = if !sd.name.is_empty() {
            sd.name.clone()
        } else {
            main.name.clone().unwrap_or_else(|| main_name.clone())
        };
        let dev = registry.get_or_create_device(DeviceInfo {
            config_entry_id: entry_id.to_owned(),
            identifiers: vec![json!([
                DOMAIN,
                format!("{}_{}", info.mac_address, sd.device_id)
            ])],
            name: Some(sub_name),
            manufacturer: Some(manufacturer.clone()),
            model: model.clone(),
            sw_version: sw_version.clone(),
            suggested_area: sub_area,
            via_device_id: Some(main.id.clone()),
            ..Default::default()
        });
        sub.insert(sd.device_id, dev);
    }

    RegisteredDevices { main, sub }
}

fn device_metadata(info: &DeviceInfoResponse) -> (String, Option<String>, Option<String>) {
    let mut sw_version = info.esphome_version.clone();
    if !info.compilation_time.is_empty() {
        sw_version = format!("{sw_version} ({})", info.compilation_time);
    }
    let mut manufacturer = if info.manufacturer.is_empty() {
        "espressif".to_owned()
    } else {
        info.manufacturer.clone()
    };
    let mut model = (!info.model.is_empty()).then(|| info.model.clone());
    if !info.project_name.is_empty()
        && let Some((mfg, mdl)) = info.project_name.split_once('.')
    {
        manufacturer = mfg.to_owned();
        model = Some(mdl.to_owned());
        sw_version = format!(
            "{} (ESPHome {})",
            info.project_version, info.esphome_version
        );
    }
    let sw = (!sw_version.is_empty()).then_some(sw_version);
    (manufacturer, model, sw)
}

/// Register or update one ESPHome entity in the entity registry and return
/// its row.
#[allow(clippy::too_many_arguments)] // HA's own inputs, one each.
pub fn setup_entity(
    hass: &Hass,
    registry: &Registry,
    entry_id: &str,
    pref_disable_new: bool,
    device_info: &DeviceInfoResponse,
    devices: &RegisteredDevices,
    info: &EntityInfo,
    api_version: (u32, u32),
) -> Arc<Entity> {
    let domain = info.ha_domain();
    let uid = unique_id(&device_info.mac_address, info);
    let dev = devices.for_entity(info.device_id());
    let orig_name = (!info.name().is_empty()).then(|| info.name().to_owned());
    let orig_icon = valid_icon(info.icon());
    let category = proto::entity_category_str(info.entity_category()).map(str::to_owned);
    let disabled_by = info.disabled_by_default().then(|| "integration".to_owned());

    let (device_class, unit, precision) = match info {
        EntityInfo::Sensor(s) => {
            let dc = (!s.device_class.is_empty()).then(|| s.device_class.clone());
            let is_temp = dc.as_deref() == Some("temperature")
                && matches!(s.unit_of_measurement.as_str(), "°C" | "°F" | "K");
            let u = if is_temp {
                let existing = registry.entity_by_unique_id(domain, DOMAIN, &uid);
                let reg = crate::sensor::when_registered(hass, existing.as_deref());
                Some(reg.unit.to_owned())
            } else {
                (!s.unit_of_measurement.is_empty()).then(|| s.unit_of_measurement.clone())
            };
            (dc, u, Some(i64::from(s.accuracy_decimals)))
        }
        EntityInfo::TextSensor(s) => (
            (!s.device_class.is_empty()).then(|| s.device_class.clone()),
            None,
            None,
        ),
        EntityInfo::BinarySensor(s) => (
            (!s.device_class.is_empty()).then(|| s.device_class.clone()),
            None,
            None,
        ),
        EntityInfo::Switch(s) => (
            (!s.device_class.is_empty()).then(|| s.device_class.clone()),
            None,
            None,
        ),
        EntityInfo::Event(s) => (
            crate::event::DEVICE_CLASSES
                .contains(&s.device_class.as_str())
                .then(|| s.device_class.clone()),
            None,
            None,
        ),
        EntityInfo::Button(s) => (
            (!s.device_class.is_empty()).then(|| s.device_class.clone()),
            None,
            None,
        ),
        EntityInfo::Number(s) => (
            (!s.device_class.is_empty()).then(|| s.device_class.clone()),
            (!s.unit_of_measurement.is_empty()).then(|| s.unit_of_measurement.clone()),
            None,
        ),
        EntityInfo::Cover(s) => (
            valid_cover_device_class(&s.device_class).map(str::to_owned),
            None,
            None,
        ),
        EntityInfo::MediaPlayer(_) => (Some("speaker".to_owned()), None, None),
        EntityInfo::Select(_)
        | EntityInfo::Light(_)
        | EntityInfo::Fan(_)
        | EntityInfo::Lock(_)
        | EntityInfo::Climate(_) => (None, None, None),
    };

    let mut patch = EntityPatch {
        config_entry_id: Some(Some(entry_id.to_owned())),
        device_id: Some(Some(dev.id.clone())),
        entity_category: Some(category),
        has_entity_name: Some(true),
        object_id_base: Some(orig_name.clone()),
        original_device_class: Some(device_class),
        original_icon: Some(orig_icon),
        original_name: Some(orig_name),
        unit_of_measurement: Some(unit),
        pref_disable_new,
        ..Default::default()
    };

    if let EntityInfo::Event(s) = info {
        patch.capabilities = Some(Some(json!({"event_types": s.event_types})));
    }
    // What a restored (`unavailable`) thermostat card needs.
    if let EntityInfo::Climate(s) = info {
        let spec = super::climate::Spec::new(s.clone(), api_version);
        let capabilities = spec.capabilities(crate::sensor::system_unit(hass));
        patch.capabilities = Some(Some(Value::Object(capabilities)));
        patch.supported_features = Some(i64::from(spec.features));
        patch.translation_key = Some(Some("climate".to_owned()));
    }

    if let EntityInfo::MediaPlayer(s) = info {
        let features = super::media_player::features(s, api_version);
        patch.supported_features = Some(i64::from(features));
        patch.capabilities = Some(Some(json!({})));
    }

    // Keep temperature unit options on unit-system change (`sensor.private`).
    if let EntityInfo::Sensor(s) = info
        && s.device_class == "temperature"
        && matches!(s.unit_of_measurement.as_str(), "°C" | "°F" | "K")
    {
        let existing = registry.entity_by_unique_id(domain, DOMAIN, &uid);
        if let Some(opts) = crate::sensor::when_registered(hass, existing.as_deref()).options {
            patch.options = Some(opts);
        }
    }

    let mut row = registry.get_or_create_entity(domain, DOMAIN, &uid, disabled_by, patch);

    // HA only writes `suggested_display_precision` for enabled sensors.
    if let Some(prec) = precision
        && row.disabled_by.is_none()
        && let Some(opts) = crate::sensor::with_precision(&row, prec)
    {
        registry.update_entity(
            &row.entity_id,
            EntityPatch {
                options: Some(opts),
                ..Default::default()
            },
        );
        if let Some(updated) = registry.entity_by_unique_id(domain, DOMAIN, &uid) {
            row = updated;
        }
    }

    row
}
