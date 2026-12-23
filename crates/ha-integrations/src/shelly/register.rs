//! Device, sub-device, and entity registry helpers for Shelly RPC devices,
//! mirroring `components/shelly/coordinator.py` and `components/shelly/utils.py`.

use super::DOMAIN;
use super::models;
use super::rpc::{self, InitSnapshot};
use ha_core::Hass;
use ha_registry::{Device, DeviceInfo, Entity, EntityPatch, Registry};
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::sync::Arc;

/// `components/shelly/const.py::All_LIGHT_TYPES`.
/// Note: HA 2026.6.1 intentionally omits `rgbcct` from this tuple.
pub const ALL_LIGHT_TYPES: &[&str] = &["cct", "light", "rgb", "rgbw"];

/// Split `"component:id"` into `(has_id, component, id_str)` (`get_rpc_key`).
pub fn split_rpc_key(key: &str) -> (bool, &str, &str) {
    match key.split_once(':') {
        Some((comp, id)) => (true, comp, id),
        None => (false, key, key),
    }
}

/// Numeric id of `"component:id"`, if present (`get_rpc_key_id`).
pub fn rpc_key_id(key: &str) -> Option<u32> {
    let (has_id, _, id) = split_rpc_key(key);
    has_id.then(|| id.parse().ok()).flatten()
}

/// `get_rpc_key_normalized` (Pro EM50 and Pro 3EM).
pub fn normalize_rpc_key(key: &str) -> String {
    key.replace("em1data", "em1").replace("emdata", "em")
}

/// `get_rpc_key_instances`: find matching component keys in `status`.
pub fn key_instances(status: &Map<String, Value>, key: &str, all_lights: bool) -> Vec<String> {
    if status.contains_key(key) {
        return vec![key.to_owned()];
    }
    let effective = if key == "switch" && status.contains_key("cover:0") {
        "cover"
    } else {
        key
    };
    let mut keys: Vec<String> = if all_lights && ALL_LIGHT_TYPES.contains(&effective) {
        status
            .keys()
            .filter(|k| ALL_LIGHT_TYPES.iter().any(|t| k.starts_with(t)))
            .cloned()
            .collect()
    } else {
        let prefix = format!("{effective}:");
        status
            .keys()
            .filter(|k| k.starts_with(&prefix))
            .cloned()
            .collect()
    };
    keys.sort();
    keys
}

/// `get_rpc_number_of_channels` across both `config` and `status` so a partial
/// status snapshot omitting one channel never collapses a multi-channel
/// device's sub-device topology or channel naming onto the main device.
pub fn num_channels(
    config: &Map<String, Value>,
    status: &Map<String, Value>,
    component: &str,
) -> usize {
    let mut keys = key_instances(status, component, true);
    for k in key_instances(config, component, true) {
        if !keys.contains(&k) {
            keys.push(k);
        }
    }
    keys.len()
}

/// `get_rpc_custom_name`.
pub fn custom_name<'a>(config: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    if key == "em:0" {
        return None;
    }
    config
        .get(key)
        .and_then(|v| v.get("name"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

/// `get_rpc_channel_name`.
pub fn channel_name(
    config: &Map<String, Value>,
    status: &Map<String, Value>,
    key: &str,
) -> Option<String> {
    if key.contains("blutrv") {
        return None;
    }
    let (_, component, component_id) = split_rpc_key(key);
    if let Some(custom) = custom_name(config, key) {
        if matches!(
            component,
            "boolean" | "button" | "enum" | "number" | "text" | "input" | "presencezone" | "script"
        ) {
            return Some(custom.to_owned());
        }
        return (num_channels(config, status, component) == 1).then(|| custom.to_owned());
    }
    if matches!(
        component,
        "boolean" | "button" | "enum" | "number" | "text" | "input"
    ) {
        let mut chars = component.chars();
        let titled = match chars.next() {
            Some(c) => format!("{}{}", c.to_uppercase(), chars.as_str()),
            None => String::new(),
        };
        return Some(format!("{titled} {component_id}"));
    }
    None
}

/// `get_rpc_sub_device_name`.
pub fn sub_device_name(
    device_name: &str,
    config: &Map<String, Value>,
    key: &str,
    emeter_phase: Option<&str>,
) -> String {
    if key != "em:0"
        && let Some(name) = custom_name(config, key)
    {
        return name.to_owned();
    }
    let norm = normalize_rpc_key(key);
    let (_, component, component_id) = split_rpc_key(&norm);
    match component {
        "cct" | "rgb" | "rgbw" => {
            format!(
                "{device_name} {} light {component_id}",
                component.to_uppercase()
            )
        }
        "em1" => format!("{device_name} Energy Meter {component_id}"),
        "em" if emeter_phase.is_some() => {
            format!("{device_name} Phase {}", emeter_phase.unwrap_or_default())
        }
        "switch" => format!("{device_name} Output {component_id}"),
        _ => {
            let mut chars = component.chars();
            let titled = match chars.next() {
                Some(c) => format!("{}{}", c.to_uppercase(), chars.as_str()),
                None => String::new(),
            };
            format!("{device_name} {titled} {component_id}")
        }
    }
}

/// `is_rpc_channel_type_light`.
pub fn is_channel_type_light(config: &Map<String, Value>, channel: u32) -> bool {
    config
        .get("sys")
        .and_then(|s| s.get("ui_data"))
        .and_then(|u| u.get("consumption_types"))
        .and_then(Value::as_array)
        .and_then(|arr| arr.get(channel as usize))
        .and_then(Value::as_str)
        .is_some_and(|s| s.to_ascii_lowercase().starts_with("light"))
}

/// `is_rpc_thermostat_internal_actuator`.
pub fn is_thermostat_internal_actuator(status: &Map<String, Value>) -> bool {
    status
        .get("sys")
        .and_then(|s| s.get("relay_in_thermostat"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

/// `is_rpc_exclude_from_relay`.
pub fn is_exclude_from_relay(
    config: &Map<String, Value>,
    status: &Map<String, Value>,
    key: &str,
) -> bool {
    if is_thermostat_internal_actuator(status) {
        return true;
    }
    rpc_key_id(key).is_some_and(|ch| is_channel_type_light(config, ch))
}

/// `is_rpc_momentary_input`.
pub fn is_momentary_input(config: &Map<String, Value>, key: &str) -> bool {
    config
        .get(key)
        .and_then(|v| v.get("type"))
        .and_then(Value::as_str)
        == Some("button")
}

/// `is_rpc_wifi_stations_disabled`.
pub fn is_wifi_stations_disabled(config: &Map<String, Value>, key: &str) -> bool {
    let Some(wifi) = config.get(key) else {
        return true;
    };
    let sta = wifi
        .get("sta")
        .and_then(|s| s.get("enable"))
        .and_then(Value::as_bool)
        == Some(true);
    let sta1 = wifi
        .get("sta1")
        .and_then(|s| s.get("enable"))
        .and_then(Value::as_bool)
        == Some(true);
    !(sta || sta1)
}

/// Registered devices (main + optional per-channel / per-phase sub-devices) for
/// one Shelly config entry.
pub struct RegisteredDevices {
    pub main: Arc<Device>,
    pub sub: HashMap<String, Arc<Device>>,
    pub model: String,
    pub model_name: Option<String>,
    pub configuration_url: String,
    pub device_name: String,
    pub mac: String,
    pub suggested_area: Option<String>,
}

impl RegisteredDevices {
    pub fn setup(
        registry: &Registry,
        entry_id: &str,
        host: &str,
        port: u16,
        stable_mac: &str,
        snap: &InitSnapshot,
    ) -> Self {
        let mac = stable_mac.to_owned();
        let formatted_mac = ha_registry::format_mac(&mac);
        let device_name = snap.device_name();
        let model = snap.model().to_owned();
        let model_name = snap
            .xmod_model_name()
            .map(str::to_owned)
            .or_else(|| models::model_name(&model).map(str::to_owned));
        let configuration_url = format!("http://{}:{port}", rpc::format_host(host));
        let sw_version =
            (!snap.firmware_version().is_empty()).then(|| snap.firmware_version().to_owned());

        let main = registry.get_or_create_device(DeviceInfo {
            config_entry_id: entry_id.to_owned(),
            identifiers: vec![json!([DOMAIN, mac])],
            connections: vec![json!(["mac", formatted_mac])],
            name: Some(device_name.clone()),
            manufacturer: Some("Shelly".to_owned()),
            model: model_name.clone(),
            model_id: (!model.is_empty()).then(|| model.clone()),
            sw_version,
            hw_version: Some(format!("gen{}", snap.generation())),
            configuration_url: Some(configuration_url.clone()),
            ..Default::default()
        });

        // Mirror HA 2026.6.1 `ShellyRpcCoordinator`: use the main device's
        // assigned area name as `suggested_area` when creating sub-devices.
        let suggested_area = main.area_id.as_deref().and_then(|aid| {
            registry
                .snapshot()
                .areas
                .iter()
                .find(|a| a.id == aid)
                .map(|a| a.name.clone())
        });

        Self {
            main,
            sub: HashMap::new(),
            model,
            model_name,
            configuration_url,
            device_name,
            mac,
            suggested_area,
        }
    }

    /// Resolve or create the device (main or sub-device) for `(key, emeter_phase)`,
    /// matching `get_rpc_device_info` in `components/shelly/utils.py`.
    pub fn for_key(
        &mut self,
        registry: &Registry,
        entry_id: &str,
        config: &Map<String, Value>,
        status: &Map<String, Value>,
        key: Option<&str>,
        emeter_phase: Option<&str>,
    ) -> Arc<Device> {
        let Some(raw_key) = key else {
            return self.main.clone();
        };
        let norm = normalize_rpc_key(raw_key);
        let (has_id, component, _) = split_rpc_key(&norm);

        let sub_id = if let Some(phase) = emeter_phase {
            format!("{}-{norm}-{}", self.mac, phase.to_ascii_lowercase())
        } else if has_id
            && matches!(
                component,
                "cct" | "light" | "rgb" | "rgbw" | "cover" | "em1" | "switch"
            )
            && num_channels(config, status, component) >= 2
        {
            format!("{}-{norm}", self.mac)
        } else {
            return self.main.clone();
        };

        if let Some(existing) = self.sub.get(&sub_id) {
            return existing.clone();
        }

        let name = sub_device_name(&self.device_name, config, &norm, emeter_phase);
        let dev = registry.get_or_create_device(DeviceInfo {
            config_entry_id: entry_id.to_owned(),
            identifiers: vec![json!([DOMAIN, sub_id])],
            name: Some(name),
            manufacturer: Some("Shelly".to_owned()),
            model: self.model_name.clone(),
            model_id: (!self.model.is_empty()).then(|| self.model.clone()),
            configuration_url: Some(self.configuration_url.clone()),
            via_device_id: Some(self.main.id.clone()),
            suggested_area: self.suggested_area.clone(),
            ..Default::default()
        });
        self.sub.insert(sub_id, dev.clone());
        dev
    }

    pub fn display_name(dev: &Device) -> &str {
        dev.name_by_user
            .as_deref()
            .filter(|n| !n.is_empty())
            .or(dev.name.as_deref())
            .unwrap_or("")
    }
}

/// Parameters for registering one Shelly entity in the entity registry.
pub struct EntitySpec<'a> {
    pub domain: &'a str,
    pub unique_id: String,
    pub device: Arc<Device>,
    pub original_name: Option<String>,
    pub device_class: Option<&'a str>,
    pub entity_category: Option<&'a str>,
    pub unit: Option<&'a str>,
    pub suggested_unit: Option<&'a str>,
    pub precision: Option<i64>,
    pub disabled_by_default: bool,
    pub translation_key: Option<String>,
    pub capabilities: Option<Value>,
}

/// Register or update a Shelly entity in the entity registry, applying HA's
/// `sensor` unit/precision options (`sensor.private`, `suggested_display_precision`).
pub fn register_entity(
    hass: &Hass,
    registry: &Registry,
    entry_id: &str,
    pref_disable_new: bool,
    spec: EntitySpec<'_>,
) -> Arc<Entity> {
    let disabled_by = spec.disabled_by_default.then(|| "integration".to_owned());

    // Determine unit and options for temperature or suggested-unit sensors.
    let mut unit = spec.unit.map(str::to_owned);
    let mut initial_options: Option<Value> = None;

    if spec.domain == "sensor"
        && spec.device_class == Some("temperature")
        && spec.unit == Some("°C")
    {
        let existing = registry.entity_by_unique_id(spec.domain, DOMAIN, &spec.unique_id);
        let reg = crate::sensor::when_registered(hass, existing.as_deref());
        unit = Some(reg.unit.to_owned());
        initial_options = reg.options;
    } else if spec.domain == "sensor"
        && let Some(suggested) = spec.suggested_unit
    {
        let existing = registry.entity_by_unique_id(spec.domain, DOMAIN, &spec.unique_id);
        let user_unit = existing.as_ref().and_then(|r| {
            r.options
                .object()
                .get("sensor")
                .and_then(|s| s.get("unit_of_measurement"))
                .and_then(Value::as_str)
                .map(str::to_owned)
        });
        unit = Some(user_unit.unwrap_or_else(|| suggested.to_owned()));
        let mut opts = existing
            .as_ref()
            .map(|r| r.options.object())
            .unwrap_or_default();
        if !opts.contains_key("sensor.private") {
            opts.insert(
                "sensor.private".into(),
                json!({"suggested_unit_of_measurement": suggested}),
            );
            initial_options = Some(Value::Object(opts));
        }
    }

    let patch = EntityPatch {
        config_entry_id: Some(Some(entry_id.to_owned())),
        device_id: Some(Some(spec.device.id.clone())),
        entity_category: Some(spec.entity_category.map(str::to_owned)),
        has_entity_name: Some(true),
        object_id_base: Some(spec.original_name.clone()),
        original_device_class: Some(spec.device_class.map(str::to_owned)),
        original_name: Some(spec.original_name),
        translation_key: Some(spec.translation_key),
        unit_of_measurement: Some(unit),
        capabilities: spec.capabilities.map(Some),
        options: initial_options,
        pref_disable_new,
        ..Default::default()
    };

    let mut row =
        registry.get_or_create_entity(spec.domain, DOMAIN, &spec.unique_id, disabled_by, patch);

    if let Some(prec) = spec.precision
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
        if let Some(updated) = registry.entity_by_unique_id(spec.domain, DOMAIN, &spec.unique_id) {
            row = updated;
        }
    }

    row
}

/// Build the HA `friendly_name` for a `has_entity_name = true` entity.
pub fn friendly_name(device: &Device, row: &Entity) -> String {
    let dev_name = RegisteredDevices::display_name(device);
    let entity_name = row
        .name
        .as_deref()
        .filter(|n| !n.is_empty())
        .or(row.original_name.as_deref());
    match (dev_name.is_empty(), entity_name) {
        (_, None) => dev_name.to_owned(),
        (true, Some(e)) => e.to_owned(),
        (false, Some(e)) => format!("{dev_name} {e}"),
    }
}
