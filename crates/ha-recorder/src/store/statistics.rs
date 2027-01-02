//! HA sensor/recorder.py and recorder/statistics.py. While a segment is
//! live we can compile any five-minute window directly. Before unlinking,
//! keep a sparse hourly summary with both edges so a restart in the middle
//! of an hour doesn't introduce a reset or lose a time-weighted sample.
use super::{ReadDicts, Rec, Segment, Store, format};
use ha_core::storage::write_atomic;
use jiff::{Timestamp, ToSpan, tz::TimeZone};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
};

type Series = BTreeMap<String, Stream>;
#[derive(Serialize, Deserialize, Default)]
struct Stream {
    unit: Option<String>,
    class: Option<String>,
    kind: String,
    name: Option<String>,
    bins: BTreeMap<i64, Bin>,
}

// Times in seconds, independently of the configured calendar zone.
#[derive(Serialize, Deserialize, Clone, Default)]
struct Bin {
    first: f64,
    last: f64,
    initial: Option<f64>,
    value: Option<f64>,
    min: Option<f64>,
    max: Option<f64>,
    integral: f64,
    weight: f64,
    delta: f64,
    reset: Option<i64>,
    initial_reset: Option<i64>,
}

impl Bin {
    fn sample(at: f64, v: Option<f64>, reset: Option<i64>) -> Self {
        Self {
            first: at,
            last: at,
            initial: v,
            value: v,
            min: v,
            max: v,
            reset,
            initial_reset: reset,
            ..Self::default()
        }
    }
    fn extend(&mut self, until: f64) {
        if let Some(v) = self.value {
            let secs = (until - self.last).max(0.);
            self.integral += secs * v;
            self.weight += secs;
        }
        self.last = until;
    }
    fn join(&mut self, next: &Self, kind: &str) {
        self.extend(next.first);
        if let (Some(a), Some(b)) = (self.value, next.initial) {
            self.delta += match kind {
                "total_increasing" if b < 0.9 * a => b,
                "total" if next.initial_reset.is_some() && self.reset != next.initial_reset => b,
                "total" | "total_increasing" => b - a,
                _ => 0.,
            };
        }
        self.delta += next.delta;
        self.last = next.last;
        self.integral += next.integral;
        self.weight += next.weight;
        self.value = next.value;
        self.reset = next.reset;
        if let Some(v) = next.min {
            self.min = Some(self.min.map_or(v, |m| m.min(v)))
        }
        if let Some(v) = next.max {
            self.max = Some(self.max.map_or(v, |m| m.max(v)))
        }
    }
}
fn add(s: &mut Stream, start: i64, b: Bin) {
    s.bins
        .entry(start)
        .and_modify(|prev| prev.join(&b, &s.kind))
        .or_insert(b);
}

fn ingest(data: &mut Series, r: Rec<'_>, width: i64, ids: &[Value]) {
    let Rec::State(r) = r else { return };
    if !r.entity_id.starts_with("sensor.") || !wanted(ids, r.entity_id) {
        return;
    }
    let at = r.ts as f64 / 1e6;
    let start = r.ts.div_euclid(width * 1_000_000) * width;
    let v = r.state.parse::<f64>().ok().filter(|v| v.is_finite());
    if v.is_none() && data.contains_key(r.entity_id) {
        if let Some(s) = data.get_mut(r.entity_id)
            && s.kind == "measurement"
        {
            add(s, start, Bin::sample(at, None, None));
        }
        return;
    }
    if !r.attributes.contains("\"state_class\"") {
        return;
    }
    let Ok(attrs) = serde_json::from_str::<Value>(r.attributes) else {
        return;
    };
    let Some(kind @ ("total" | "total_increasing" | "measurement")) = attrs["state_class"].as_str()
    else {
        return;
    };
    if (v.is_none() && kind != "measurement")
        || (kind == "total_increasing" && v.is_some_and(|v| v < 0.))
    {
        return;
    }
    let unit = attrs["unit_of_measurement"].as_str();
    let class = unit.and_then(|u| conversions().class(attrs["device_class"].as_str(), u));
    let s = data.entry(r.entity_id.into()).or_insert_with(|| Stream {
        unit: unit.map(String::from),
        class: class.map(String::from),
        kind: kind.into(),
        ..Stream::default()
    });
    if s.kind != kind {
        return;
    }
    let v = if s.unit.as_deref() == unit {
        v
    } else {
        let Some(f) = conversions().factors(s.class.as_deref(), unit, s.unit.as_deref()) else {
            return;
        };
        v.map(|v| convert_value(v, f)).filter(|v| v.is_finite())
    };
    let reset = attrs["last_reset"]
        .as_str()
        .and_then(|r| r.parse::<Timestamp>().ok())
        .map(|t| t.as_millisecond());
    add(s, start, Bin::sample(at, v, reset));
}

pub(super) fn archives(dir: &Path) -> io::Result<Vec<(u64, PathBuf)>> {
    let mut files: Vec<_> = fs::read_dir(dir)?
        .filter_map(|e| {
            let p = e.ok()?.path();
            if p.extension()? != "hourly" {
                return None;
            }
            Some((p.file_stem()?.to_str()?.parse().ok()?, p))
        })
        .collect();
    files.sort_unstable();
    Ok(files)
}
pub(super) fn archive(seg: &Segment) -> io::Result<()> {
    if !seg.entities.iter().any(|s| s.starts_with("sensor.")) {
        return Ok(());
    }
    let bytes = fs::read(&seg.path)?;
    let mut data = Series::new();
    let mut dicts = ReadDicts::default();
    let mut valid = true;
    let end = format::frames(&bytes, |payload| {
        valid = dicts.decode(seg.base, payload, |r| ingest(&mut data, r, 3600, &[]));
        valid
    });
    if !valid || end != bytes.len() {
        return Err(io::Error::other(
            "cannot summarize malformed recorder segment",
        ));
    }
    if !data.is_empty() {
        write_atomic(
            &seg.path.with_extension("hourly"),
            &serde_json::to_vec(&data)?,
            true,
        )?
    }
    Ok(())
}

fn wanted(ids: &[Value], id: &str) -> bool {
    ids.is_empty() || ids.iter().any(|v| v == id)
}
// Reduce all archived history before the requested range to a single
// carry per statistic. Metadata queries need no historical bins at all.
fn merge(data: &mut Series, src: Series, ids: &[Value], before: i64, until: i64) {
    for (id, mut s) in src {
        if !wanted(ids, &id) {
            continue;
        }
        let bins = std::mem::take(&mut s.bins);
        let dst = data.entry(id).or_insert_with(|| Stream {
            unit: s.unit.clone(),
            kind: s.kind.clone(),
            class: s.class.clone(),
            name: s.name.take(),
            ..Stream::default()
        });
        if dst.kind != s.kind {
            continue;
        }
        let factors = if dst.unit == s.unit {
            None
        } else {
            let Some(f) =
                conversions().factors(dst.class.as_deref(), s.unit.as_deref(), dst.unit.as_deref())
            else {
                continue;
            };
            Some(f)
        };
        for (t, mut b) in bins {
            if t >= until {
                break;
            }
            if let Some(f) = factors {
                let convert = |v| convert_value(v, f);
                b.initial = b.initial.map(convert);
                b.value = b.value.map(convert);
                b.min = b.min.map(convert);
                b.max = b.max.map(convert);
                if b.weight > 0. {
                    b.integral = convert(b.integral / b.weight) * b.weight;
                }
                b.delta = convert(b.delta) - convert(0.);
            }
            add(dst, if t < before { i64::MIN } else { t }, b)
        }
    }
}

impl Store {
    /// Import deltas at their actual settlement times. Re-reading a window
    /// replaces only those slots, including corrections, never adds them twice.
    pub fn import_intervals(
        &self,
        id: &str,
        name: &str,
        unit: &str,
        values: &[(i64, f64)],
    ) -> io::Result<()> {
        let _guard = self.shared.statistics.lock();
        let mut days = BTreeMap::<i64, Vec<_>>::new();
        for &(t, v) in values {
            if v.is_finite() {
                days.entry(t.div_euclid(86400)).or_default().push((t, v))
            }
        }
        for (day, values) in days {
            let path = self.dir.join(format!("{day}.external"));
            let mut data: Series = match fs::read(&path) {
                Ok(bytes) => serde_json::from_slice(&bytes)?,
                Err(e) if e.kind() == io::ErrorKind::NotFound => Series::new(),
                Err(e) => return Err(e),
            };
            let stream = data.entry(id.into()).or_insert_with(|| Stream {
                unit: Some(unit.into()),
                class: (unit == "kWh").then(|| "energy".into()),
                kind: "external".into(),
                name: Some(name.into()),
                ..Stream::default()
            });
            let mut dirty = false;
            for (t, v) in values {
                if stream.bins.get(&t).is_none_or(|b| b.delta != v) {
                    stream.bins.insert(
                        t,
                        Bin {
                            delta: v,
                            ..Bin::sample(t as f64, None, None)
                        },
                    );
                    dirty = true;
                }
            }
            if dirty {
                write_atomic(&path, &serde_json::to_vec(&data)?, true)?
            }
        }
        Ok(())
    }

    /// Blocking. Pin live files and enumerate archived files in the same
    /// critical section as unlink so a rollover cannot count a segment twice.
    pub fn statistics(
        &self,
        msg: &Value,
        from: i64,
        to: i64,
        now: i64,
        tz: &TimeZone,
    ) -> io::Result<Value> {
        let ids = msg["statistic_ids"]
            .as_array()
            .map_or(&[][..], Vec::as_slice);
        let short = msg["period"] == "5minute";
        let sensors = ids.is_empty()
            || ids
                .iter()
                .any(|v| v.as_str().is_some_and(|s| s.starts_with("sensor.")));
        let imported = !short
            && (ids.is_empty()
                || ids
                    .iter()
                    .any(|v| v.as_str().is_some_and(|s| s.contains(':'))));
        let mut earliest = i64::MAX;
        let mut data = Series::new();
        let (pinned, files, external) = {
            let _guard = self.shared.statistics.lock();
            if short {
                earliest = self
                    .shared
                    .segments
                    .read()
                    .iter()
                    .map(|s| s.min.div_euclid(300_000_000) * 300)
                    .min()
                    .unwrap_or(now);
            }
            let pinned = self.pick(|s| {
                s.entities
                    .iter()
                    .any(|e| e.starts_with("sensor.") && wanted(ids, e))
            });
            let files = if sensors {
                archives(&self.dir)?
            } else {
                vec![]
            };
            let external = fs::read_dir(&self.dir)?
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| p.extension().is_some_and(|s| s == "external"))
                .collect::<Vec<_>>();
            (pinned, files, external)
        };
        let from = if short { from.max(earliest) } else { from };
        let (before, until) = match msg["period"].as_str() {
            None => (0, i64::MIN),
            Some("hour" | "5minute") => (from, to),
            Some(period) => (bounds(from, period, tz)?.0, bounds(to, period, tz)?.1),
        };
        for (seq, p) in files {
            if !pinned.iter().any(|s| s.seq == seq) {
                merge(
                    &mut data,
                    serde_json::from_slice(&fs::read(p)?)?,
                    ids,
                    before,
                    until,
                )
            }
        }
        for seg in pinned {
            seg.scan(&mut |r| ingest(&mut data, r, if short { 300 } else { 3600 }, ids))
        }
        for p in external.into_iter().filter(|_| imported) {
            merge(
                &mut data,
                serde_json::from_slice(&fs::read(p)?)?,
                ids,
                before,
                until,
            )
        }
        if msg["period"].is_null() {
            let filter = msg["statistic_type"].as_str();
            let mut metadata = Vec::new();
            for (id, s) in data {
                let mean = s.kind == "measurement";
                if filter.is_some_and(|f| (f == "mean") != mean) {
                    continue;
                }
                let source = id.split_once(':').map_or("recorder", |p| p.0);
                metadata.push(json!({
                    "statistic_id":id, "source":source, "name":s.name,
                    "display_unit_of_measurement":s.unit,
                    "statistics_unit_of_measurement":s.unit,
                    "unit_class":s.class, "has_sum":!mean,
                    "has_mean":mean, "mean_type":u8::from(mean)
                }));
            }
            return Ok(Value::Array(metadata));
        }
        let mut result = serde_json::Map::new();
        for (id, s) in data {
            let rows = s.rows(msg, from, to, now, tz)?;
            if !rows.is_empty() {
                result.insert(id, Value::Array(rows));
            }
        }
        Ok(Value::Object(result))
    }
}

fn bounds(t: i64, period: &str, tz: &TimeZone) -> io::Result<(i64, i64)> {
    let width = match period {
        "5minute" => 300,
        "hour" => 3600,
        _ => 0,
    };
    if width > 0 {
        let start = t.div_euclid(width).saturating_mul(width);
        return Ok((start, start + width));
    }
    let local = Timestamp::from_second(t)
        .map_err(io::Error::other)?
        .to_zoned(tz.clone());
    let d = local.date();
    let (start, step) = match period {
        "week" => (
            d.checked_sub((d.weekday().to_monday_one_offset() - 1).days())
                .map_err(io::Error::other)?,
            7.days(),
        ),
        "month" => (d.first_of_month(), 1.month()),
        "year" => (d.first_of_year(), 1.year()),
        _ => (d, 1.day()),
    };
    let at = |d: jiff::civil::Date| {
        d.at(0, 0, 0, 0)
            .to_zoned(tz.clone())
            .map(|v| v.timestamp().as_second())
            .map_err(io::Error::other)
    };
    Ok((
        at(start)?,
        at(start.checked_add(step).map_err(io::Error::other)?)?,
    ))
}

// Generated by scripts/vectors/statistic_conversions.py. Speed uses m/s
// as the common unit because Beaufort is a rounded, nonlinear scale.
#[derive(Clone, Copy, Deserialize)]
enum Factor {
    Affine(f64, f64),
    Reciprocal(f64),
    Beaufort,
}
#[derive(Deserialize)]
struct Conversions {
    device: BTreeMap<String, String>,
    unit: BTreeMap<String, String>,
    classes: BTreeMap<String, BTreeMap<String, Factor>>,
}
fn conversions() -> &'static Conversions {
    static TABLE: std::sync::OnceLock<Conversions> = std::sync::OnceLock::new();
    TABLE.get_or_init(|| {
        serde_json::from_str(include_str!("conversions.json")).expect("generated unit table")
    })
}
impl Conversions {
    fn class(&self, device: Option<&str>, unit: &str) -> Option<&str> {
        device
            .and_then(|d| self.device.get(d))
            .filter(|c| self.classes.get(*c).is_some_and(|m| m.contains_key(unit)))
            .or_else(|| self.unit.get(unit))
            .map(String::as_str)
    }
    fn factors(
        &self,
        class: Option<&str>,
        source: Option<&str>,
        target: Option<&str>,
    ) -> Option<(Factor, Factor)> {
        let units = self.classes.get(class?)?;
        Some((*units.get(source?)?, *units.get(target?)?))
    }
}
fn convert_value(v: f64, (source, target): (Factor, Factor)) -> f64 {
    // homeassistant/util/unit_conversion.py, SpeedConverter.
    let base = match source {
        Factor::Affine(scale, offset) => v * scale + offset,
        Factor::Reciprocal(scale) => scale / v,
        Factor::Beaufort => 0.836 * v.powf(1.5),
    };
    match target {
        Factor::Affine(scale, offset) => (base - offset) / scale,
        Factor::Reciprocal(scale) => scale / base,
        Factor::Beaufort => (base / 0.836).powi(2).cbrt().round_ties_even(),
    }
}

impl Stream {
    fn rows(
        self,
        msg: &Value,
        from: i64,
        to: i64,
        now: i64,
        tz: &TimeZone,
    ) -> io::Result<Vec<Value>> {
        let period = msg["period"].as_str().unwrap_or("hour");
        let width = if period == "5minute" { 300 } else { 3600 };
        let calendar = !matches!(period, "hour" | "5minute");
        let from = if calendar {
            bounds(from, period, tz)?.0
        } else {
            from
        };
        let to = if calendar {
            bounds(to, period, tz)?.1
        } else {
            to
        };
        let mean = self.kind == "measurement";
        let external = self.kind == "external";
        let selected = |k: &str| {
            msg["types"]
                .as_array()
                .is_none_or(|a| a.iter().any(|v| v == k))
        };
        let target = self.class.as_deref().and_then(|c| msg["units"][c].as_str());
        let factors = target
            .filter(|t| Some(*t) != self.unit.as_deref())
            .and_then(|t| {
                conversions().factors(self.class.as_deref(), self.unit.as_deref(), Some(t))
            });
        let convert = |v| factors.map_or(v, |f| convert_value(v, f));
        let mut groups = BTreeMap::<(i64, i64), Bin>::new();
        let mut previous = None::<Bin>;
        let mut base = 0.;
        let mut first = None;
        for (t, b) in self.bins {
            if t >= to || t >= now {
                break;
            }
            let start = t.div_euclid(width).saturating_mul(width);
            if start < from {
                let mut p = previous
                    .take()
                    .unwrap_or_else(|| Bin::sample(b.first, None, None));
                p.join(&b, &self.kind);
                base += p.delta;
                previous = Some(Bin::sample(b.last, b.value, b.reset));
                continue;
            }
            if !external && start + width > now {
                break;
            }
            first.get_or_insert(start);
            let key = bounds(t, period, tz)?;
            groups
                .entry(key)
                .and_modify(|p| p.join(&b, &self.kind))
                .or_insert(b);
        }
        // A quiet sensor has no state_changed events. Carry its last valid
        // reading through closed periods without waking an idle recorder.
        if !external {
            let mut cursor = if previous.is_some() {
                from
            } else {
                first.unwrap_or(to)
            };
            let end = to.min(now.div_euclid(width) * width);
            if !calendar && (end.saturating_sub(cursor) / width) > 100_000 {
                return Err(io::Error::other("statistics range too large"));
            }
            while cursor < end {
                let key = bounds(cursor, period, tz)?;
                if key.0 >= from {
                    groups
                        .entry(key)
                        .or_insert_with(|| Bin::sample(key.1 as f64, None, None));
                }
                if groups.len() > 100_000 {
                    return Err(io::Error::other("statistics range too large"));
                }
                cursor = key.1;
            }
        }
        let mut rows = Vec::new();
        for ((start, end), mut b) in groups {
            let stop = end.min(now.div_euclid(width) * width);
            if let Some(p) = previous.take() {
                let mut whole = Bin::sample(start as f64, p.value, p.reset);
                if b.first == start as f64 {
                    whole.min = None;
                    whole.max = None;
                }
                if b.initial.is_none() && b.min.is_none() && b.first == end as f64 {
                    whole.extend(stop as f64);
                } else {
                    whole.join(&b, &self.kind);
                }
                b = whole;
            }
            if !external {
                b.extend(stop as f64)
            }
            previous = Some(Bin::sample(b.last, b.value, b.reset));
            if mean && b.weight == 0. || !mean && !external && b.value.is_none() {
                continue;
            }
            let mut row = json!({"start":start*1000,"end":end*1000});
            if mean {
                for (key, val) in [
                    ("min", b.min),
                    ("max", b.max),
                    ("mean", Some(b.integral / b.weight)),
                ] {
                    if selected(key) {
                        row[key] = json!(val.map(convert));
                    }
                }
            } else {
                base += b.delta;
                if selected("change") {
                    row["change"] = json!(convert(b.delta))
                }
                if selected("sum") {
                    row["sum"] = json!(convert(base))
                }
                if selected("state") {
                    row["state"] = json!(b.value.map(convert))
                }
                if selected("last_reset") {
                    row["last_reset"] = json!(b.reset)
                }
            }
            rows.push(row);
        }
        Ok(rows)
    }
}
