//! Keep the entire wall clock even when a helper exposes only one part.
//! Editing its capabilities can reveal the previously hidden part again.
use super::{Helper, Item};
use ha_core::template::parse_datetime;
use ha_core::{Attributes, Hass, Kind, Range, Schema, ServiceCall, ServiceError};
use jiff::{
    Timestamp,
    civil::{Date, DateTime, Time},
    tz::TimeZone,
};
use serde_json::{Value, json};

pub(super) fn fields(data: &mut Attributes) -> Result<(), String> {
    let schema = Schema::new()
        .optional("name", Kind::String)
        .optional("icon", Kind::String)
        .optional("initial", Kind::String)
        .optional("has_date", Kind::Boolean)
        .optional("has_time", Kind::Boolean);
    if let Some(fields) = schema.validate(data).map_err(|e| match e {
        ServiceError::Invalid(s) => s,
        _ => e.to_string(),
    })? {
        *data = fields;
    }
    for flag in ["has_date", "has_time"] {
        data.entry(flag).or_insert(Value::Bool(false));
    }
    Ok(())
}

fn date(s: &str) -> Option<Date> {
    let mut parts = s.split('-');
    let year = parts.next()?;
    if year.len() != 4 || year == "0000" {
        return None;
    }
    let d = Date::new(
        year.parse().ok()?,
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
    )
    .ok()?;
    parts.next().is_none().then_some(d)
}
fn time(s: &str) -> Option<Time> {
    let mut parts = s.split(':');
    Time::new(
        parts.next()?.trim().parse().ok()?,
        parts.next()?.trim().parse().ok()?,
        parts.next().unwrap_or("0").trim().parse().ok()?,
        0,
    )
    .ok()
}
fn parse(s: &str, flags: &Attributes, today: Date, tz: &TimeZone) -> Option<DateTime> {
    match (flags["has_date"] == true, flags["has_time"] == true) {
        (true, true) => {
            let (dt, absolute) = parse_datetime(s)?;
            let local = absolute.map_or(dt, |t| t.to_zoned(tz.clone()).datetime());
            (local.year() > 0).then_some(local)
        }
        (true, false) => Some(date(s)?.at(0, 0, 0, 0)),
        _ => Some(today.to_datetime(time(s)?)),
    }
}

pub(super) fn validate(data: &Attributes, initial: Option<&Value>) -> Result<(), String> {
    if data["has_date"] != true && data["has_time"] != true {
        return Err("Entity needs at least a date or a time".into());
    }
    if let Some(v) = initial
        && !v
            .as_str()
            .is_some_and(|s| s.is_empty() || parse(s, data, Date::ZERO, &TimeZone::UTC).is_some())
    {
        return Err("Invalid initial value".into());
    }
    Ok(())
}
fn zone(hass: &Hass) -> TimeZone {
    TimeZone::get(&hass.config().time_zone).unwrap_or(TimeZone::UTC)
}
pub(super) fn start(hass: &Hass, item: &Item, restore: Option<&str>) -> String {
    let tz = zone(hass);
    let today = hass.clock().now().to_zoned(tz.clone()).date();
    if item.extra["has_date"] == true
        && item.extra["has_time"] == true
        && let Some(t) = item
            .initial
            .as_ref()
            .and_then(Value::as_str)
            .and_then(|v| parse_datetime(v)?.1)
    {
        return instant(t, tz);
    }
    // HA leaves the very first midnight naive. Its timestamp is host
    // local, even if the configured HA zone differs.
    if restore.is_none()
        && item
            .initial
            .as_ref()
            .and_then(Value::as_str)
            .is_none_or(str::is_empty)
    {
        let system = TimeZone::system();
        if let Ok(t) = system.to_timestamp(today.at(0, 0, 0, 0)) {
            return instant(t, system);
        }
    }
    let dt = item
        .initial
        .as_ref()
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .or(restore)
        .and_then(|s| parse(s, &item.extra, today, &tz))
        .unwrap_or_else(|| today.at(0, 0, 0, 0));
    format!("{} {}", dt.date(), dt.time())
}

// Retain the offset internally for absolute instants. During a fall-back
// transition the same wall clock represents two distinct timestamps.
fn instant(t: Timestamp, tz: TimeZone) -> String {
    let z = t.to_zoned(tz);
    format!("{} {}{}", z.date(), z.time(), z.offset())
}

pub(super) fn display<'a>(s: &'a str, a: &Attributes) -> &'a str {
    if a["has_date"] != true {
        &s[11..19]
    } else if a["has_time"] != true {
        &s[..10]
    } else {
        &s[..19]
    }
}

pub(super) fn attributes(hass: &Hass, s: &str, a: &mut Attributes) {
    let dt: DateTime = s.parse().expect("canonical helper datetime");
    let date = a["has_date"] == true;
    let time = a["has_time"] == true;
    if date {
        a.insert("year".into(), json!(dt.year()));
        a.insert("month".into(), json!(dt.month()));
        a.insert("day".into(), json!(dt.day()));
    }
    if time {
        a.insert("hour".into(), json!(dt.hour()));
        a.insert("minute".into(), json!(dt.minute()));
        a.insert("second".into(), json!(dt.second()));
    }
    let stamp = if !date {
        json!(i32::from(dt.hour()) * 3600 + i32::from(dt.minute()) * 60 + i32::from(dt.second()))
    } else {
        let (wall, tz) = if time {
            (dt, zone(hass))
        } else {
            (dt.date().at(0, 0, 0, 0), TimeZone::system())
        };
        let instant = if time {
            s.parse::<Timestamp>().ok()
        } else {
            None
        };
        json!(
            instant
                .or_else(|| tz.to_timestamp(wall).ok())
                .map(|t| t.as_microsecond() as f64 / 1e6)
        )
    };
    a.insert("timestamp".into(), stamp);
}
// datetime.date() and datetime.time() discard an explicit offset for
// service calls. An offset on an initial value is converted instead.
fn wall_time(s: &str) -> Option<DateTime> {
    Some(parse_datetime(s)?.0)
}

pub(super) fn schema() -> Schema {
    Schema::entity_service()
        .optional("date", Kind::String)
        .optional("time", Kind::String)
        .optional("datetime", Kind::String)
        .optional("timestamp", Kind::Float(Range::ANY))
        .pre_validate(|data| {
            let count = usize::from(data.contains_key("date") || data.contains_key("time"))
                + usize::from(data.contains_key("datetime"))
                + usize::from(data.contains_key("timestamp"));
            for key in ["date", "time", "datetime"] {
                if let Some(value) = data.get(key) {
                    let s = value.as_str().unwrap_or_default();
                    let reason = match key {
                        "date" if date(s).is_none() => "Could not parse date".into(),
                        "time" if time(s).is_none() => format!("Invalid time specified: {s}"),
                        "datetime" if wall_time(s).is_none() => {
                            format!("Invalid datetime specified: {s}")
                        }
                        _ => continue,
                    };
                    return Err(ServiceError::Invalid(format!(
                        "{reason} for dictionary value @ data['{key}']"
                    )));
                }
            }
            if count == 0 {
                return Err(ServiceError::Invalid(
                    "must contain at least one of date, time, datetime, timestamp.".into(),
                ));
            }
            if count > 1 {
                let keys = [
                    "entity_id",
                    "device_id",
                    "area_id",
                    "floor_id",
                    "label_id",
                    "date",
                    "time",
                    "datetime",
                    "timestamp",
                ]
                .into_iter()
                .filter(|k| data.contains_key(*k))
                .collect::<Vec<_>>();
                return Err(ServiceError::Invalid(format!(
                    "Cannot use together: {}",
                    keys.join(", ")
                )));
            }
            Ok(None)
        })
}
pub(super) fn description() -> Value {
    json!({
"date":{"example":"\"2019-04-20\"","selector":{"text":{"multiline":false,"multiple":false}}},
"time":{"example":"\"05:04:20\"","selector":{"time":{}}},
"datetime":{"example":"\"2019-04-20 05:04:20\"","selector":{"text":{"multiline":false,"multiple":false}}},
"timestamp":{"selector":{"number":{"min":0.0,"max":i64::MAX as f64,"mode":"box","step":1.0}}}})
}
pub(super) fn apply(
    hass: &Hass,
    helper: &mut Helper,
    call: &ServiceCall,
) -> Result<String, ServiceError> {
    let data = &call.data;
    let invalid = || ServiceError::Invalid("Invalid date or time".into());
    let current: DateTime = helper.value.parse().map_err(|_| invalid())?;
    let full = if let Some(n) = data.get("timestamp").and_then(Value::as_f64) {
        let stamp = Timestamp::from_microsecond((n * 1e6).round() as i64).map_err(|_| invalid())?;
        let tz = zone(hass);
        let wall = stamp.to_zoned(tz.clone()).datetime();
        if wall.year() < 1 {
            return Err(invalid());
        }
        if helper.attrs["has_date"] == true && helper.attrs["has_time"] == true {
            let next = instant(stamp, tz);
            attributes(hass, &next, &mut helper.attrs);
            return Ok(next);
        }
        Some(wall)
    } else if let Some(s) = data.get("datetime").and_then(Value::as_str) {
        Some(wall_time(s).ok_or_else(invalid)?)
    } else {
        None
    };
    if full.is_some_and(|dt| dt.year() < 1) {
        return Err(invalid());
    }
    let mut day = full.map(|dt| dt.date());
    let mut clock = full.map(|dt| dt.time());
    if let Some(s) = data.get("date").and_then(Value::as_str) {
        day = Some(date(s).ok_or_else(invalid)?)
    }
    if let Some(s) = data.get("time").and_then(Value::as_str) {
        clock = Some(time(s).ok_or_else(invalid)?)
    }
    if helper.attrs["has_date"] != true {
        day = None
    }
    if helper.attrs["has_time"] != true {
        clock = None
    }
    if day.is_none() && clock.is_none() {
        return Err(ServiceError::Invalid("Nothing to set".into()));
    }
    let next = day
        .unwrap_or(current.date())
        .to_datetime(clock.unwrap_or(current.time()));
    // Python's time() carries fold through a date-only write.
    let tz = zone(hass);
    let previous = tz.to_ambiguous_timestamp(current);
    let next = if clock.is_none()
        && matches!(previous.offset(), jiff::tz::AmbiguousOffset::Fold { .. })
        && previous.later().ok() == helper.value.parse::<Timestamp>().ok()
        && let Ok(t) = tz.to_ambiguous_timestamp(next).later()
    {
        instant(t, tz)
    } else {
        format!("{} {}", next.date(), next.time())
    };
    attributes(hass, &next, &mut helper.attrs);
    Ok(next)
}
