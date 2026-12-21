//! MQTT sensor state shared with RestoreSensor only when expiry is enabled.
use super::entity::{Config, Platform};
use ha_core::{EntityId, Hass};
use parking_lot::Mutex;
use serde_json::{Value, json};
use smol_str::SmolStr;
use std::sync::Arc;
use std::time::Duration;

#[derive(Default)]
pub struct Sensor {
    pub value: Option<SmolStr>,
    extra: Option<Box<Extra>>,
}

#[derive(Default)]
struct Extra {
    saved: Option<Arc<Mutex<Option<SmolStr>>>>,
    reset: Option<String>,
}

impl Sensor {
    pub fn put(&mut self, value: Option<&str>) -> bool {
        if self.value.as_deref() == value {
            return false;
        }
        self.value = value.map(SmolStr::new);
        if let Some(saved) = self.extra.as_ref().and_then(|extra| extra.saved.as_ref()) {
            *saved.lock() = self.value.clone();
        }
        true
    }

    // Timestamp sensors display UTC seconds, but restore the original
    // offset and microseconds from SensorExtraStoredData.
    pub fn timestamp(&mut self, local: jiff::civil::DateTime, offset: jiff::tz::Offset) -> bool {
        let Ok(at) = offset.to_timestamp(local) else {
            return self.put(None);
        };
        if let Some(saved) = self.extra.as_ref().and_then(|extra| extra.saved.as_ref()) {
            let native = isoformat(local, Some(offset));
            *saved.lock() = Some(native.into());
        }
        let shown = at.strftime("%Y-%m-%dT%H:%M:%S+00:00").to_string();
        if self.value.as_deref() == Some(&shown) {
            return false;
        }
        self.value = Some(shown.into());
        true
    }

    pub fn configure(&mut self, hass: &Hass, id: &EntityId, cfg: &Config) {
        let Platform::Sensor {
            unit, device_class, ..
        } = &cfg.platform
        else {
            return;
        };
        if cfg.expire_after.unwrap_or_default() == 0 {
            if let Some(extra) = &mut self.extra
                && extra.saved.take().is_some()
            {
                hass.restore().unregister(hass, id.as_str());
            }
            return;
        }
        let saved = self
            .extra
            .get_or_insert_default()
            .saved
            .get_or_insert_with(|| Arc::new(Mutex::new(self.value.clone())))
            .clone();
        let unit = unit.as_deref().map(SmolStr::new);
        let kind = match device_class.as_deref() {
            Some("date") => Some("<class 'datetime.date'>"),
            Some("timestamp" | "uptime") => Some("<class 'datetime.datetime'>"),
            _ => None,
        };
        hass.restore().register(
            id.as_str(),
            Some(Arc::new(move || {
                let v = saved.lock().clone();
                let native = match (kind, v) {
                    (Some(kind), Some(s)) => json!({"__type": kind, "isoformat": s.as_str()}),
                    (_, v) => json!(v.as_deref()),
                };
                Some(json!({"native_value": native, "native_unit_of_measurement": unit.as_deref()}))
            })),
        );
    }

    pub fn restore(&mut self, hass: &Hass, id: &EntityId) -> Option<()> {
        let data = hass.restore().last_extra_data(id.as_str())?;
        data.get("native_unit_of_measurement")?;
        match data.get("native_value")? {
            Value::String(s) => self.put(Some(s)),
            Value::Null => self.put(None),
            Value::Number(n) => self.put(Some(&n.to_string())),
            Value::Object(o) => match o.get("__type")?.as_str()? {
                "<class 'datetime.datetime'>" => {
                    let (local, offset) =
                        super::client::parse_datetime(o.get("isoformat")?.as_str()?)?;
                    self.timestamp(local, offset?)
                }
                "<class 'datetime.date'>" => {
                    let date = o
                        .get("isoformat")?
                        .as_str()?
                        .parse::<jiff::civil::Date>()
                        .ok()?;
                    self.put(Some(&date.to_string()))
                }
                "<class 'decimal.Decimal'>" => self.put(Some(o.get("decimal_str")?.as_str()?)),
                _ => return None,
            },
            _ => return None,
        };
        Some(())
    }

    pub fn reset(&self) -> Option<&str> {
        self.extra.as_ref()?.reset.as_deref()
    }

    pub fn update_reset(&mut self, value: &str, topic: &str, raw: &str) -> bool {
        if value.is_empty() {
            return false;
        }
        let Some((local, offset)) = super::client::parse_datetime(value) else {
            tracing::warn!("Invalid last_reset message '{raw}' from '{topic}'");
            return false;
        };
        let iso = isoformat(local, offset);
        if self.reset() == Some(&iso) {
            return false;
        }
        self.extra.get_or_insert_default().reset = Some(iso);
        true
    }
}

fn isoformat(local: jiff::civil::DateTime, offset: Option<jiff::tz::Offset>) -> String {
    // datetime.isoformat() retains the supplied offset and uses exactly
    // six fractional digits unless the microsecond part is zero.
    let mut iso = local
        .strftime(if local.subsec_nanosecond() / 1000 == 0 {
            "%Y-%m-%dT%H:%M:%S"
        } else {
            "%Y-%m-%dT%H:%M:%S%.6f"
        })
        .to_string();
    if let Some(offset) = offset {
        use std::fmt::Write;
        let seconds = offset.seconds();
        let minutes = seconds.unsigned_abs() / 60;
        let sign = if seconds < 0 { '-' } else { '+' };
        let _ = write!(iso, "{sign}{:02}:{:02}", minutes / 60, minutes % 60);
    }
    iso
}

/// The deadline is measured from the previous state's last change, not
/// from setup, the last report, or the last restore dump.
pub fn remaining(hass: &Hass, id: &EntityId, secs: u64) -> Option<(Duration, bool)> {
    let last = hass.restore().last_state(id.as_str())?;
    let state = last["state"].as_str()?;
    if matches!(state, "unknown" | "unavailable") {
        return None;
    }
    let at = last["last_changed"]
        .as_str()?
        .parse::<jiff::Timestamp>()
        .ok()?;
    let us = i128::from(secs) * 1_000_000 + i128::from(at.as_microsecond())
        - i128::from(hass.clock().now().as_microsecond());
    if us <= 0 {
        return None;
    }
    Some((
        Duration::from_micros(u64::try_from(us).unwrap_or(u64::MAX)),
        state == "on",
    ))
}
