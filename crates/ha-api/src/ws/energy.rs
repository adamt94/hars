//! Energy preferences used by HA's built-in panel and settings wizard.
use super::{Conn, Invalid, only_keys};
use ha_core::storage::Store;
use serde_json::{Map, Value, json};
use std::collections::HashSet;

const KEYS: &[&str] = &[
    "energy_sources",
    "device_consumption",
    "device_consumption_water",
];
const PRICES: &[&str] = &["stat_cost", "entity_energy_price", "number_energy_price"];
const EXPORT: &[&str] = &[
    "stat_compensation",
    "entity_energy_price_export",
    "number_energy_price_export",
];

fn normalize(msg: &mut Value) -> Result<(), Invalid> {
    let mut seen = HashSet::new();
    for &key in KEYS {
        let Some(items) = msg.get_mut(key) else {
            continue;
        };
        for item in items.as_array_mut().ok_or("expected list")? {
            let map = item.as_object_mut().ok_or("expected dictionary")?;
            let kind = if key == "energy_sources" {
                map.get("type")
                    .and_then(Value::as_str)
                    .ok_or("missing type")?
                    .to_owned()
            } else {
                "device".into()
            };
            let fields: &[&str] = match kind.as_str() {
                "grid" if key == "energy_sources" => &[
                    "stat_energy_from",
                    "stat_energy_to",
                    "power_config",
                    "cost_adjustment_day",
                ],
                "solar" => &["stat_energy_from", "config_entry_solar_forecast"],
                "battery" => &[
                    "stat_energy_from",
                    "stat_energy_to",
                    "power_config",
                    "stat_soc",
                ],
                "gas" | "water" => &["stat_energy_from"],
                "device" if key != "energy_sources" => &["stat_consumption", "included_in_stat"],
                _ => return Err("invalid source type".into()),
            };
            let grid = kind == "grid";
            for (k, v) in map.iter_mut() {
                let k = k.as_str();
                if matches!(k, "stat_rate" | "name") || (k == "type" && kind != "device") {
                    if !v.is_string() {
                        return Err("expected string".into());
                    }
                    continue;
                }
                let price = (matches!(kind.as_str(), "grid" | "gas" | "water")
                    && PRICES.contains(&k))
                    || (grid && EXPORT.contains(&k));
                if !fields.contains(&k) && !price {
                    return Err(format!("unexpected field {k}"));
                }
                if v.is_null()
                    && (price
                        || grid && k.starts_with("stat_")
                        || k == "config_entry_solar_forecast")
                {
                    continue;
                }
                if k.starts_with("number_") || k == "cost_adjustment_day" {
                    let n = v
                        .as_f64()
                        .or_else(|| v.as_str()?.parse().ok())
                        .filter(|n| n.is_finite())
                        .ok_or("expected number")?;
                    *v = json!(n);
                } else if k == "power_config" {
                    let power = v.as_object().ok_or("expected power configuration")?;
                    if !(power.len() == 1
                        && (power.contains_key("stat_rate")
                            || power.contains_key("stat_rate_inverted"))
                        || power.len() == 2
                            && power.contains_key("stat_rate_from")
                            && power.contains_key("stat_rate_to"))
                        || !power.values().all(Value::is_string)
                    {
                        return Err("invalid power configuration".into());
                    }
                } else if k == "config_entry_solar_forecast" {
                    if !v.as_array().is_some_and(|a| a.iter().all(Value::is_string)) {
                        return Err("expected forecast list".into());
                    }
                } else if !v.is_string() {
                    return Err("expected string".into());
                }
            }
            if let Some(power) = map.get("power_config") {
                let rate = power
                    .get("stat_rate")
                    .and_then(Value::as_str)
                    .ok_or("select a direct power sensor")?
                    .to_owned();
                map.insert("stat_rate".into(), Value::String(rate));
            }
            if grid {
                if !map.contains_key("cost_adjustment_day")
                    || ![
                        "stat_energy_from",
                        "stat_energy_to",
                        "stat_rate",
                        "power_config",
                    ]
                    .iter()
                    .any(|k| map.get(*k).is_some_and(|v| !v.is_null()))
                {
                    return Err("grid needs a meter or power sensor and daily adjustment".into());
                }
                for k in PRICES
                    .iter()
                    .chain(EXPORT)
                    .copied()
                    .chain(["stat_energy_from", "stat_energy_to"])
                {
                    map.entry(k).or_insert(Value::Null);
                }
                for k in ["stat_energy_from", "stat_energy_to", "stat_rate"] {
                    if let Some(s) = map.get(k).and_then(Value::as_str)
                        && !seen.insert((k, s.to_owned()))
                    {
                        return Err("duplicate grid statistic".into());
                    }
                }
            } else if !map.contains_key(fields[0])
                || kind == "battery" && !map.contains_key("stat_energy_to")
            {
                return Err("missing statistic".into());
            }
            for (stat, prices) in [("stat_energy_from", PRICES), ("stat_energy_to", EXPORT)] {
                let count = prices[1..]
                    .iter()
                    .filter(|k| map.get(**k).is_some_and(|v| !v.is_null()))
                    .count();
                if count > 1
                    || count > 0
                        && map
                            .get(stat)
                            .and_then(Value::as_str)
                            .is_some_and(|s| s.contains(':'))
                {
                    return Err("invalid price source".into());
                }
                if count > 0 {
                    return Err("Choose an existing total cost statistic for price tracking".into());
                }
            }
        }
    }
    Ok(())
}

fn validate(prefs: &Value, metadata: &Value) -> Value {
    let ids: HashSet<_> = metadata
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| m["statistic_id"].as_str())
        .collect();
    let mut result = json!({});
    for &key in KEYS {
        let mut rows = vec![];
        for item in prefs[key].as_array().into_iter().flatten() {
            let missing: Vec<_> = item
                .as_object()
                .into_iter()
                .flatten()
                .filter(|(k, _)| k.starts_with("stat_"))
                .filter_map(|(_, v)| v.as_str())
                .filter(|s| !ids.contains(s))
                .map(|s| json!([s, null]))
                .collect();
            let issues = if missing.is_empty() {
                json!([])
            } else {
                json!([{"type":"statistics_not_defined","affected_entities":missing,"translation_placeholders":null}])
            };
            rows.push(issues);
        }
        result[key] = json!(rows);
    }
    result
}

pub(super) fn dispatch(
    conn: &mut Conn,
    id: u64,
    ty: &str,
    msg: &Map<String, Value>,
) -> Option<Result<(), Invalid>> {
    if !ty.starts_with("energy/") {
        return None;
    }
    let recorder = conn.shared.config.recorder.clone()?;
    let save = ty == "energy/save_prefs";
    if save && conn.principal.permission != ha_auth::Permission::Admin {
        conn.out.error(json!(id), "unauthorized", "Unauthorized");
        return Some(Ok(()));
    }
    if let Err(e) = only_keys(msg, if save { KEYS } else { &[] }) {
        return Some(Err(e));
    }
    match ty {
        "energy/info" => {
            conn.out
                .result(id, json!({"cost_sensors":{},"solar_forecast_domains":[]}));
            return Some(Ok(()));
        }
        "energy/solar_forecast" => {
            conn.out.result(id, json!({}));
            return Some(Ok(()));
        }
        "energy/save_prefs" | "energy/get_prefs" | "energy/validate" => {}
        _ => return None,
    }
    let mut update = Value::Object(msg.clone());
    if save && let Err(e) = normalize(&mut update) {
        return Some(Err(e));
    }
    let check = ty == "energy/validate";
    let dir = conn.shared.config.storage.clone();
    let out = conn.out.clone();
    super::recorder::read_after_sync(conn, check.then(|| recorder.clone()), move || {
        let run = || -> std::io::Result<Option<Value>> {
            static LOCK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());
            let guard = LOCK.lock();
            let dir = dir.ok_or_else(|| std::io::Error::other("no storage"))?;
            let store = Store::new(&dir, "energy", 1, 3, false);
            let old = store
                .load_with_minor::<Value>()
                .map_err(std::io::Error::other)?;
            if old.is_none() && !save && !check {
                return Ok(None);
            }
            let mut data = match old {
                Some((v, 3)) if v.is_object() => v,
                Some(_) => return Err(std::io::Error::other("unsupported energy storage version")),
                None => {
                    json!({"energy_sources":[],"device_consumption":[],"device_consumption_water":[]})
                }
            };
            if save {
                for &k in KEYS {
                    if let Some(v) = update.get(k) {
                        data[k] = v.clone()
                    }
                }
                store.save(&data)?;
            }
            drop(guard);
            if check {
                let metadata =
                    recorder
                        .store()
                        .statistics(&json!({}), 0, 0, 0, &jiff::tz::TimeZone::UTC)?;
                data = validate(&data, &metadata);
            }
            Ok(Some(data))
        };
        match run() {
            Ok(Some(data)) => out.result(id, data),
            Ok(None) => out.error(json!(id), "not_found", "No prefs"),
            Err(e) => {
                tracing::error!("energy preferences: {e}");
                out.error(json!(id), "unknown_error", "Energy storage error")
            }
        };
    });
    Some(Ok(()))
}
