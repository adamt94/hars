//! What an accessory says of itself (`HomeAccessory.__init__`,
//! `_async_set_device_info_attributes`), in forms Apple Home takes.

use super::kinds::Config;
use crate::hap::served::{Accessory, Numbers};
use ha_core::State;
use ha_core::py::str_json;
use ha_registry::Registries;

const MANUFACTURER: &str = "Home Assistant";
/// `MAX_NAME_LENGTH`, and that of the others.
const LONGEST: usize = 64;
/// `INVALID_END_CHARS`.
const ENDS: [char; 3] = ['-', '_', ' '];

fn cut(text: &str) -> String {
    text.chars().take(LONGEST).collect()
}

/// `cleanup_name_for_homekit`.
pub(super) fn clean(name: &str) -> String {
    let plain = name.chars().map(|c| match c {
        '\0' | '\n' | '\r' | '"' | '_' => ' ',
        '!' | '$' | '%' | '(' | ')' | '*' | '+' | '/' | ':' | ';' | '<' | '=' | '>' | '?' | '@'
        | '[' | '\\' | ']' | '^' | '`' | '{' | '|' | '}' | '~' | '\x7f' => '-',
        c => c,
    });
    let plain: String = plain.collect();
    let name = cut(plain.trim_start_matches(ENDS));
    name.trim_end_matches(ENDS).to_owned()
}

/// `format_version`: up to three numbers with dots between them.
pub(super) fn version(version: &str) -> Option<String> {
    let kept = |c: char| match c {
        '-' | ' ' => Some('.'),
        c if c.is_ascii_digit() || c == '.' => Some(c),
        _ => None,
    };
    let kept: String = version.chars().filter_map(kept).collect();
    let mut rest = kept.trim_start_matches('.');
    let mut parts = Vec::new();
    while parts.len() < 3 {
        let end = rest.find('.').unwrap_or(rest.len());
        if end == 0 {
            break;
        }
        let number = rest[..end].parse().unwrap_or(u128::MAX);
        parts.push(number.min(u128::from(u32::MAX)).to_string());
        rest = rest.get(end + 1..).unwrap_or_default();
    }
    let version = parts.join(".");
    // `0` and `0.0` say nothing; `0.0.0` isn't a number.
    let zero = parts.len() < 3 && version.parse() == Ok(0.0);
    (!version.is_empty() && !zero).then_some(version)
}

/// `str.title()`.
fn title(text: &str) -> String {
    let mut start = true;
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match start {
            true => out.extend(c.to_uppercase()),
            false => out.extend(c.to_lowercase()),
        }
        start = !c.is_alphabetic();
    }
    out
}

/// What the entity's device, or else its integration, is.
pub(super) fn describe(
    config: &mut Config,
    entity_id: &str,
    registries: &Registries,
    domain_of: &dyn Fn(&str) -> Option<String>,
    name_of: &dyn Fn(&str) -> Option<String>,
) {
    let Some(row) = registries
        .entities
        .iter()
        .find(|e| e.entity_id == entity_id)
    else {
        return;
    };
    let device = row.device_id.as_ref();
    let device = device.and_then(|id| registries.devices.iter().find(|d| d.id == *id));
    if let Some(device) = device {
        for (key, value) in [
            ("manufacturer", &device.manufacturer),
            ("model", &device.model),
            ("sw_version", &device.sw_version),
            ("hw_version", &device.hw_version),
        ] {
            if let Some(value) = value.as_ref().filter(|v| !v.is_empty()) {
                config.insert(key.into(), value.clone().into());
            }
        }
        if let Some(domain) = device.config_entries.first().and_then(|e| domain_of(e)) {
            config.insert("platform".into(), domain.into());
        }
    }
    if !config.contains_key("manufacturer") {
        let name = name_of(&row.platform);
        let name = name.unwrap_or_else(|| row.platform.clone());
        config.insert("platform".into(), name.into());
    }
}

/// Fills in the accessory's information service.
pub(super) fn introduce(
    accessory: &mut Accessory,
    numbers: &mut dyn Numbers,
    entity_id: &str,
    config: &Config,
) {
    let given = |key: &str| config.get(key).filter(|v| !v.is_null()).map(str_json);
    let domain = entity_id
        .split('.')
        .next()
        .unwrap_or_default()
        .replace('_', " ");
    let manufacturer = given("manufacturer").map(String::from).unwrap_or_else(|| {
        title(&match given("platform") {
            Some(integration) => integration.replace('_', " "),
            None => format!("{MANUFACTURER} {domain}"),
        })
    });
    let model = given("model").map_or_else(|| title(&domain), String::from);
    let firmware = given("sw_version").and_then(|v| version(&v));
    let firmware = firmware.unwrap_or_else(own_version);
    let hardware = given("hw_version").and_then(|v| version(&v));
    let about = [
        &cut(&manufacturer),
        &cut(&model),
        &cut(entity_id),
        &cut(&firmware),
        &hardware.map(|v| cut(&v)).unwrap_or_default(),
    ];
    accessory.introduce(numbers, about.map(String::as_str));
}

fn own_version() -> String {
    version("2026.6.1").unwrap_or_default()
}

/// The bridge itself (`HomeBridge`).
pub(super) fn bridge(accessory: &mut Accessory, numbers: &mut dyn Numbers) {
    let version = own_version();
    accessory.introduce(
        numbers,
        [MANUFACTURER, "Bridge", "homekit.bridge", &version, ""],
    );
}

/// `accessory_friendly_name`: the entry's title, and the accessory's name if
/// that says more.
pub(super) fn friendly(title: &str, name: &str) -> String {
    let (lower, own) = (title.to_lowercase(), name.to_lowercase());
    if lower.starts_with(&own) {
        title.to_owned()
    } else if own.starts_with(&lower) {
        name.to_owned()
    } else {
        format!("{title} ({name})")
    }
}

/// `State.name`.
pub(super) fn name(state: &State) -> String {
    let name = state.attributes.get("friendly_name").map(str_json);
    match name.filter(|n| !n.is_empty() && n != "None") {
        Some(name) => name.into_owned(),
        None => state.entity_id.object_id().replace('_', " "),
    }
}
