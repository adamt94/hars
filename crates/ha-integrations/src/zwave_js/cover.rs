//! HA components/zwave_js/cover.py — Barrier Operator, Multilevel Switch and Window Covering.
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

struct Window {
    lift: bool,
    set_position: bool,
    down: Option<Value>,
    tilt: Option<Tilt>,
}

struct Tilt {
    key: u64,
    current: Option<i32>,
    target: Option<Value>,
    stop: Option<Value>,
}

#[derive(Clone, Copy)]
enum Action {
    Stop,
    Move(i32),
    Start(bool),
}

pub(super) struct Motor {
    window: Option<Box<Window>>,
    min: i32,
    max: i32,
    current: Option<i32>,
    target: Option<i32>,
    stop: Option<Value>,
    tracks_motion: bool,
    moving: Option<&'static str>,
    pending: Option<(u64, Action)>,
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
            window: None,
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

    pub fn window(values: &[Value], v: &Value, params: &mut EntityUpsertParams) -> Option<Self> {
        let ep = endpoint(v)?;
        let key = v["propertyKey"].as_u64().filter(|k| *k <= 23)?;
        let local = |x: &Value| endpoint(x) == Some(ep) && x["commandClass"] == 106;
        let is_tilt = |k: u64| matches!(k, 10 | 11 | 22 | 23);
        let lift = !is_tilt(key);
        let current = |x: &Value| local(x) && x["property"] == "currentValue";
        if !lift
            && values.iter().any(|x| {
                current(x)
                    && x["propertyKey"]
                        .as_u64()
                        .is_some_and(|k| k <= 23 && !is_tilt(k))
            })
        {
            return None;
        }
        let find = |property: &str, k: u64| {
            values
                .iter()
                .find(|x| local(x) && x["property"] == property && x["propertyKey"] == k)
        };
        let writable = |x: &&Value| x["metadata"]["writeable"] != false;
        let up = find("levelChangeUp", key);
        let set_position = lift && key % 2 == 1;
        if lift {
            params.supported_features = feature::OPEN | feature::CLOSE;
            if set_position {
                params.supported_features |= feature::SET_POSITION;
            }
            if up.is_some() {
                params.supported_features |= feature::STOP;
            }
        }
        let slats = if lift {
            [10, 11, 22, 23]
                .into_iter()
                .find_map(|k| find("currentValue", k))
        } else {
            Some(v)
        };
        let tilt = slats.map(|x| {
            let key = x["propertyKey"].as_u64().expect("matched numeric slat key");
            let stop = find("levelChangeUp", key);
            params.supported_features |= feature::OPEN_TILT | feature::CLOSE_TILT;
            if key % 2 == 1 {
                params.supported_features |= feature::SET_TILT_POSITION;
            }
            if stop.is_some() {
                params.supported_features |= feature::STOP_TILT;
            }
            Tilt {
                key,
                current: position(&x["value"]),
                target: find("targetValue", key).filter(writable).map(value_id),
                stop: stop.filter(writable).map(value_id),
            }
        });
        let label = [lift.then_some(v), slats]
            .into_iter()
            .flatten()
            .filter_map(|x| x["propertyKeyName"].as_str())
            .map(|s| s.strip_suffix(" (no position)").unwrap_or(s))
            .collect::<Vec<_>>()
            .join(" ");
        params.name = Some(label);
        params.device_class = Some("window".into());
        let min = position(&v["metadata"]["min"]).unwrap_or(0);
        let max = position(&v["metadata"]["max"]).unwrap_or(99);
        if lift && min >= max {
            return None;
        }
        Some(Self {
            min,
            max,
            current: lift.then(|| position(&v["value"])).flatten(),
            target: find("targetValue", key).and_then(|x| position(&x["value"])),
            stop: up.filter(writable).map(value_id),
            window: Some(Box::new(Window {
                lift,
                set_position,
                down: find("levelChangeDown", key).filter(writable).map(value_id),
                tilt,
            })),
            tracks_motion: true,
            moving: None,
            pending: None,
        })
    }

    pub fn tilt_report(&mut self, args: &Value, value: &Value) -> bool {
        let Some(tilt) = self.window.as_mut().and_then(|w| w.tilt.as_mut()) else {
            return false;
        };
        if args["commandClass"] != 106
            || args["property"] != "currentValue"
            || args["propertyKey"] != tilt.key
        {
            return false;
        }
        tilt.current = position(value);
        true
    }

    pub fn prepare<'a>(
        &'a mut self,
        call: &EntityCallParams,
        seq: u64,
        target: Option<&'a Value>,
    ) -> Option<(&'a Value, Value)> {
        if let Some(window) = &self.window {
            if let Some(t) = &window.tilt {
                match call.service.as_str() {
                    "open_cover_tilt" => return Some((t.target.as_ref()?, json!(50))),
                    "close_cover_tilt" => return Some((t.target.as_ref()?, json!(0))),
                    "stop_cover_tilt" => return Some((t.stop.as_ref()?, json!(false))),
                    "set_cover_tilt_position" if t.key % 2 == 1 => {
                        let pct = call.data.get("tilt_position")?.as_f64()?.clamp(0., 100.);
                        return Some((
                            t.target.as_ref()?,
                            json!((pct / 100. * 99.).round_ties_even() as i32),
                        ));
                    }
                    _ => (),
                }
            }
            if !window.lift {
                return None;
            }
            match call.service.as_str() {
                "open_cover" | "close_cover" => {
                    let open = call.service == "open_cover";
                    let key = if open {
                        self.stop.as_ref()?
                    } else {
                        window.down.as_ref()?
                    };
                    let limit = if open { self.max } else { self.min };
                    let already = self.current == Some(limit) && self.target == Some(limit);
                    self.pending =
                        (window.set_position && !already).then_some((seq, Action::Start(open)));
                    return Some((key, json!(true)));
                }
                "set_cover_position" if !window.set_position => return None,
                _ => (),
            }
        }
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
        self.pending = Some((seq, goal.map_or(Action::Stop, Action::Move)));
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
        if self.window.as_ref().is_some_and(|w| !w.lift) {
            return;
        }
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
            (Action::Start(open), Some(1 | 254 | 255), _) => {
                self.moving = Some(if open { "opening" } else { "closing" })
            }
            (Action::Stop, Some(254 | 255), _) => self.moving = None,
            (Action::Move(to), Some(1 | 254), Some(from)) if self.tracks_motion && from != to => {
                self.moving = Some(if to > from { "opening" } else { "closing" });
            }
            _ => return false,
        }
        true
    }

    pub fn publish(&self, entry: &Entry, uid: &str) -> Result<()> {
        let mut attrs = Map::new();
        if let Some(raw) = self
            .window
            .as_ref()
            .and_then(|w| w.tilt.as_ref())
            .and_then(|t| t.current)
        {
            attrs.insert(
                "current_tilt_position".into(),
                json!((f64::from(raw) / 99. * 100.).round_ties_even() as i64),
            );
        }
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
