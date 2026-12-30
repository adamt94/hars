//! HA components/zwave_js/cover.py — Barrier Operator and Multilevel Switch.
use super::{
    EntityCallParams, Entry, OFFLINE, Result,
    entities::{endpoint, value_id},
};
use crate::{cover::feature, plugin::protocol::EntityUpsertParams};
use serde_json::{Map, Value, json};

pub(super) fn barrier_state(value: &Value) -> Option<String> {
    Some(
        match value.as_u64()? {
            0 => "closed",
            252 => "closing",
            253 => return None,
            254 => "opening",
            _ => "open",
        }
        .into(),
    )
}

pub(super) struct Motor {
    min: i32,
    max: i32,
    current: Option<i32>,
    target: Option<i32>,
    stop: Option<Value>,
    tracks_motion: bool,
    moving: Option<&'static str>,
    pending: Option<(u64, Option<i32>)>,
}

fn position(value: &Value) -> Option<i32> {
    i32::try_from(value.as_i64()?).ok()
}

impl Motor {
    pub fn new(values: &[Value], v: &Value, params: &mut EntityUpsertParams) -> Option<Self> {
        let ep = endpoint(v)?;
        // The more specific Window Covering CC takes priority on this endpoint.
        if values.iter().any(|x| {
            endpoint(x) == Some(ep)
                && x["commandClass"] == 106
                && x["property"] == "currentValue"
                && matches!(x["propertyKey"].as_u64(), Some(0..=23))
        }) {
            return None;
        }
        let find = |property: &str| {
            values.iter().find(|x| {
                endpoint(x) == Some(ep)
                    && x["commandClass"] == 38
                    && x["property"] == property
                    && x["propertyKey"] == v["propertyKey"]
            })
        };
        let stop = ["Open", "Up", "On"].into_iter().find_map(find);
        let min = position(&v["metadata"]["min"]).unwrap_or(0);
        let max = position(&v["metadata"]["max"]).unwrap_or(99);
        if max <= min {
            return None;
        }
        params.device_class = Some("window".into());
        params.supported_features = feature::OPEN | feature::CLOSE | feature::SET_POSITION;
        if stop.is_some() {
            params.supported_features |= feature::STOP;
        }
        Some(Self {
            min,
            max,
            current: position(&v["value"]),
            target: find("targetValue").and_then(|x| position(&x["value"])),
            stop: stop
                .filter(|x| x["metadata"]["writeable"] != false)
                .map(value_id),
            tracks_motion: v["ccVersion"].as_u64().is_some_and(|n| n >= 4),
            moving: None,
            pending: None,
        })
    }

    pub fn prepare<'a>(
        &'a mut self,
        call: &EntityCallParams,
        seq: u64,
        target: Option<&'a Value>,
    ) -> Option<(&'a Value, Value)> {
        let goal = match call.service.as_str() {
            "open_cover" => Some(self.max),
            "close_cover" => Some(self.min),
            "set_cover_position" => {
                let pct = call.data.get("position")?.as_f64()?.clamp(0., 100.);
                Some(((pct / 100. * self.range()).round_ties_even() + f64::from(self.min)) as i32)
            }
            "stop_cover" => None,
            _ => return None,
        };
        let result = match goal {
            Some(p) => (target?, json!(p)),
            None => (self.stop.as_ref()?, json!(false)),
        };
        self.pending = Some((seq, goal));
        Some(result)
    }

    fn range(&self) -> f64 {
        f64::from(self.max) - f64::from(self.min)
    }

    pub fn unavailable(&mut self) {
        self.pending = None;
        self.moving = None;
    }

    pub fn report(&mut self, target: bool, value: &Value) {
        if target {
            self.target = position(value)
        } else {
            self.current = position(value)
        }
        if self.current.is_some() && self.current == self.target {
            self.moving = None;
        }
    }

    pub fn completed(&mut self, seq: u64, status: Option<u64>) -> bool {
        let Some((id, goal)) = self.pending else {
            return false;
        };
        if id != seq {
            return false;
        }
        self.pending = None;
        // v1–3 devices do not report targets, so moving would stick forever.
        match (goal, status, self.current) {
            (None, Some(254 | 255), _) => self.moving = None,
            (Some(to), Some(1 | 254), Some(from)) if self.tracks_motion && from != to => {
                self.moving = Some(if to > from { "opening" } else { "closing" });
            }
            _ => return false,
        }
        true
    }

    pub fn publish(&self, entry: &Entry, uid: &str) -> Result<()> {
        let mut attrs = Map::new();
        let state = if let Some(pos) = self.current {
            let percent = ((f64::from(pos) - f64::from(self.min)) / self.range() * 100.)
                .round_ties_even() as i64;
            attrs.insert("current_position".into(), json!(percent));
            if pos == self.min { "closed" } else { "open" }
        } else {
            "unknown"
        };
        entry
            .store
            .publish(&entry.id, uid, self.moving.unwrap_or(state).into(), attrs)
            .map_err(|_| OFFLINE)
    }
}
