//! The SMART family: Tapo and newer Kasa devices, which answer
//! `{"method":…,"params":…}` over KLAP v2. What a device can do is in its
//! component list; a strip's sockets are asked through `control_child`.

use super::device::{Arg, Dev, Kind, Light, LightOp, Since, Val, missing};
use super::wire::{Error, Link};
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use serde_json::{Map, Value, json};
use std::time::Duration;
use tokio::time::Instant;

const NOW: Duration = Duration::ZERO;
const MINUTE: Duration = Duration::from_secs(60);
const HOUR: Duration = Duration::from_secs(3600);
const DAY: Duration = Duration::from_secs(86_400);

/// Queries sent together: a device's replies are limited in size.
const BATCH: usize = 5;
/// Codes of a session that ended or a device too busy: ask again.
pub(super) const AGAIN: [i64; 6] = [1002, 1112, -1001, 9999, -40401, -40413];
/// Codes of credentials that don't fit.
pub(super) const AUTH: [i64; 6] = [-1501, 1111, -1005, 1100, 1003, -40412];

/// A query sent on updates, and its last reply.
struct Poll {
    method: &'static str,
    params: Option<Value>,
    every: Duration,
    due: Option<Instant>,
    errors: u32,
    /// Whether it ever succeeded.
    seen: bool,
    value: Option<Value>,
}

/// The device, or one of its children.
struct Part {
    /// A child's `device_id`.
    child: Option<String>,
    components: Vec<(String, i64)>,
    info: Value,
    polls: Vec<Poll>,
}

pub struct Smart {
    /// The device first, then its children.
    parts: Vec<Part>,
    batch: usize,
    terminal: String,
    since: Since,
}

fn int(v: &Value, key: &str) -> Option<i64> {
    v.get(key).and_then(Value::as_i64)
}

fn flag(v: &Value, key: &str) -> Option<bool> {
    match v.get(key)? {
        Value::Bool(b) => Some(*b),
        v => v.as_i64().map(|n| n != 0),
    }
}

fn text<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}

fn decoded(v: &Value, key: &str) -> Option<String> {
    let raw = B64.decode(text(v, key)?).ok()?;
    String::from_utf8(raw).ok().filter(|s| !s.is_empty())
}

fn components(v: &Value) -> Vec<(String, i64)> {
    let all = v["component_list"].as_array().into_iter().flatten();
    all.filter_map(|c| Some((text(c, "id")?.to_owned(), int(c, "ver_code").unwrap_or(1))))
        .collect()
}

/// The list in a reply that comes in pages.
fn list(v: &mut Value) -> Option<&mut Vec<Value>> {
    v.as_object_mut()?
        .values_mut()
        .find_map(Value::as_array_mut)
}

fn failed(method: &str, code: i64) -> Error {
    Error::Device(format!("{method} failed with error {code}"))
}

impl Part {
    fn version(&self, component: &str) -> Option<i64> {
        self.components
            .iter()
            .find(|(id, _)| id == component)
            .map(|(_, v)| *v)
    }

    fn has(&self, component: &str) -> bool {
        self.version(component).is_some()
    }

    fn poll(&self, method: &str) -> Option<&Poll> {
        self.polls.iter().find(|p| p.method == method)
    }

    fn value(&self, method: &str) -> &Value {
        self.poll(method)
            .and_then(|p| p.value.as_ref())
            .unwrap_or(&Value::Null)
    }

    /// What `of` makes of a query's reply, for a device that should answer
    /// it.
    fn feature(&self, method: &str, of: impl FnOnce(&Value) -> Option<Val>) -> Option<Val> {
        let value = self.poll(method)?.value.as_ref();
        Some(value.and_then(of).unwrap_or(Val::Gone))
    }

    /// The same for a number: with no reply yet it has no range, so HA
    /// makes no entity of it.
    fn number(&self, method: &str, of: impl FnOnce(&Value) -> Option<Val>) -> Option<Val> {
        self.poll(method).filter(|p| p.seen)?;
        self.feature(method, of)
    }

    fn kind(&self) -> Kind {
        let family = text(&self.info, "type").unwrap_or_default();
        if self.child.is_some() {
            return match text(&self.info, "category").unwrap_or_default() {
                "plug.powerstrip.sub-plug" => Kind::Plug,
                "subg.plugswitch.switch" => Kind::WallSwitch,
                "kasa.switch.outlet.sub-fan" => Kind::Fan,
                "kasa.switch.outlet.sub-dimmer" => Kind::Dimmer,
                _ => Kind::Other,
            };
        }
        let is = |s: &str| family.contains(s);
        let parent = self.has("child_device");
        if is("HUB") {
            Kind::Other
        } else if is("PLUG") {
            if parent { Kind::Strip } else { Kind::Plug }
        } else if self.has("light_strip") {
            Kind::LightStrip
        } else if is("SWITCH") && parent {
            Kind::WallSwitch
        } else if self.has("dimmer_calibration") {
            Kind::Dimmer
        } else if self.has("brightness") {
            Kind::Bulb
        } else if is("SWITCH") {
            Kind::WallSwitch
        } else {
            Kind::Other
        }
    }

    /// The queries for what this device has.
    fn plan(&mut self) {
        let mut polls = Vec::new();
        let mut add = |method, params, every| {
            polls.push(Poll {
                method,
                params,
                every,
                due: None,
                errors: 0,
                seen: false,
                value: None,
            });
        };
        let from_start = || Some(json!({"start_index": 0}));
        let root = self.child.is_none();
        let info = |key: &str| self.info.get(key).is_some();
        if root {
            add("get_device_info", None, NOW);
            if self.has("time") {
                add("get_device_time", None, NOW);
            }
            if self.has("child_device") {
                add("get_child_device_list", from_start(), NOW);
            }
            if self.has("cloud_connect") {
                add("get_connect_cloud_state", None, MINUTE);
            }
            if self.version("firmware") > Some(1) {
                add("get_auto_update_info", None, DAY);
            }
        }
        if self.has("auto_off") && info("auto_off_status") {
            add("get_auto_off_config", from_start(), NOW);
        }
        if self.has("energy_monitoring") && info("device_on") {
            add("get_energy_usage", None, NOW);
            if self.version("energy_monitoring") > Some(1) {
                add("get_emeter_data", None, NOW);
                add("get_current_power", None, NOW);
            }
        }
        if self.has("power_protection") && info("power_protection_status") {
            add("get_protection_power", Some(json!({})), NOW);
            add("get_max_power", Some(json!({})), NOW);
        }
        if self.has("led") {
            add("get_led_info", None, HOUR);
        }
        if self.has("on_off_gradually") && info("brightness") && !self.fades_in_info() {
            add("get_on_off_gradually_info", None, MINUTE);
        }
        if self.has("preset") && info("device_on") && !info("preset_state") {
            let params = from_start().filter(|_| self.version("preset") >= Some(3));
            add("get_preset_rules", params, MINUTE);
        }
        if self.has("light_effect") {
            add("get_dynamic_light_effect_rules", from_start(), DAY);
        }
        if self.has("button_and_led") {
            add("getChildLockInfo", None, NOW);
        }
        self.polls = polls;
    }

    /// Whether the fades are in the device's info, not in a query's reply.
    fn fades_in_info(&self) -> bool {
        [
            "gradually_on_mode",
            "gradually_off_mode",
            "fade_on_time",
            "fade_off_time",
        ]
        .iter()
        .all(|key| self.info.get(key).is_some())
    }

    fn take(&mut self, method: &str, reply: Result<Value, i64>, at: Instant) {
        let Some(poll) = self.polls.iter_mut().find(|p| p.method == method) else {
            return;
        };
        match reply {
            Ok(value) => {
                poll.errors = 0;
                poll.seen = true;
                poll.value = Some(value);
                poll.due = Some(at + poll.every);
            }
            // Left alone a while, and in the end for good.
            Err(code) => {
                poll.errors += 1;
                poll.value = None;
                tracing::debug!("tplink: {method} failed with error {code}");
                poll.due = Some(match poll.errors {
                    0..=10 => at + Duration::from_secs(30) * poll.errors,
                    _ => at + DAY * 365,
                });
            }
        }
    }

    /// The active effect's rule, its names as they are shown.
    fn rules(&self) -> Vec<Map<String, Value>> {
        let reply = self.value("get_dynamic_light_effect_rules");
        let rules = reply["rule_list"].as_array().into_iter().flatten();
        let named = rules.filter_map(|rule| {
            let mut rule = rule.as_object()?.clone();
            let id = rule.get("id").and_then(Value::as_str).unwrap_or_default();
            // The two that come with a bulb have no name of their own.
            let name = match decoded(&Value::Object(rule.clone()), "scene_name") {
                Some(name) => name,
                None if id == "L1" => "Party".into(),
                None if id == "L2" => "Relax".into(),
                None => id.to_owned(),
            };
            rule.insert("scene_name".into(), json!(name));
            Some(rule)
        });
        named.collect()
    }

    fn active_rule(&self) -> Option<Map<String, Value>> {
        let reply = self.value("get_dynamic_light_effect_rules");
        let id = reply
            .get("current_rule_id")
            .filter(|_| flag(reply, "enable") == Some(true))?;
        self.rules().into_iter().find(|r| r.get("id") == Some(id))
    }

    fn light(&self) -> Option<Light> {
        let info = &self.info;
        let light = ["brightness", "color", "color_temperature"];
        // A KS240 itself claims what only its dimmer has.
        if !light.iter().any(|c| self.has(c)) || self.info.get("device_on").is_none() {
            return None;
        }
        let on = flag(info, "device_on") == Some(true);
        let range = info["color_temp_range"].as_array();
        let range = range.and_then(|r| Some((r.first()?.as_i64()?, r.get(1)?.as_i64()?)));
        let kelvin = Some(range.unwrap_or((2500, 6500)))
            .filter(|(min, max)| self.has("color_temperature") && min != max);
        let mut light = Light {
            on,
            brightness: int(info, "brightness").filter(|_| self.has("brightness")),
            kelvin,
            color_temp: int(info, "color_temp").filter(|_| kelvin.is_some()),
            hs: self.has("color").then(|| {
                let of = |key| int(info, key).unwrap_or_default();
                (of("hue"), of("saturation"))
            }),
            ..Default::default()
        };
        if self
            .poll("get_dynamic_light_effect_rules")
            .is_some_and(|p| p.seen)
        {
            light.has_effects = true;
            let name = |r: &Map<String, Value>| {
                r.get("scene_name")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            };
            let names = self.rules().iter().filter_map(name).collect::<Vec<_>>();
            light.effects = Some(std::iter::once("Off".to_owned()).chain(names).collect());
            if let Some(rule) = self.active_rule() {
                light.effect = name(&rule);
                let first = &rule.get("color_status_list").unwrap_or(&Value::Null)[0][0];
                light.brightness = first.as_i64().or(light.brightness);
            }
        } else if self.has("light_strip_lighting_effect") {
            light.has_effects = true;
            if let Some(effect) = self.strip_effect() {
                light.effect = effect
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                light.brightness = int(&info["lighting_effect"], "brightness").or(light.brightness);
            }
        }
        Some(light)
    }

    /// A light strip's built-in effect, while one runs.
    fn strip_effect(&self) -> Option<&Map<String, Value>> {
        let effect = self.info.get("lighting_effect")?;
        // One that was never set up has "softAP" enabled, which is none.
        let real = text(effect, "id").is_some_and(|id| !id.is_empty())
            || flag(effect, "custom") == Some(true);
        effect
            .as_object()
            .filter(|_| real && flag(effect, "enable") == Some(true))
    }

    /// The presets: their names and what sets each.
    fn presets(&self) -> Vec<(String, Map<String, Value>)> {
        let states = self.info.get("preset_state");
        let reply = self.value("get_preset_rules");
        let states = states
            .or_else(|| reply.get("states"))
            .and_then(Value::as_array);
        if let Some(states) = states.filter(|s| !s.is_empty()) {
            // Without a brightness it is an effect's.
            let states = states.iter().filter(|s| int(s, "brightness").is_some());
            let named = states.enumerate().map(|(i, state)| {
                let keys = ["brightness", "color_temp", "hue", "saturation"];
                let set = keys
                    .iter()
                    .filter_map(|k| Some(((*k).to_owned(), json!(int(state, k)?))));
                (format!("Light preset {}", i + 1), set.collect())
            });
            return named.collect();
        }
        let levels = reply["brightness"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate();
        let named = levels.map(|(i, level)| {
            let state = Map::from_iter([("brightness".to_owned(), level.clone())]);
            (format!("Brightness preset {}", i + 1), state)
        });
        named.collect()
    }

    fn features(&self, time: jiff::Timestamp, since: Val) -> Vec<(&'static str, Val)> {
        let info = &self.info;
        let mut out = vec![("reboot", Val::Action)];
        let mut add = |key, value: Option<Val>| out.extend(value.map(|v| (key, v)));
        add("state", flag(info, "device_on").map(Val::Bool));
        if self.has("fan_control")
            && let Some(on) = flag(info, "device_on")
            && let Some(level) = int(info, "fan_speed_level").filter(|n| (0..=4).contains(n))
        {
            let speed = if on { level } else { 0 };
            add("fan", Some(Val::Int(speed)));
        }
        add("rssi", int(info, "rssi").map(Val::Int));
        add("signal_level", int(info, "signal_level").map(Val::Int));
        add(
            "ssid",
            info.get("ssid")
                .map(|_| Val::Text(decoded(info, "ssid").unwrap_or_else(|| "No SSID".into()))),
        );
        add("on_since", info.get("on_time").map(|_| since));
        let hot = text(info, "overheat_status").map(|s| s != "normal");
        add(
            "overheated",
            hot.or_else(|| flag(info, "overheated")).map(Val::Bool),
        );
        add(
            "child_lock",
            flag(info, "child_protection")
                .filter(|_| self.has("child_protection"))
                .map(Val::Bool),
        );
        add(
            "child_lock",
            self.feature("getChildLockInfo", |r| {
                flag(r, "child_lock_status").map(Val::Bool)
            }),
        );
        add(
            "fan_sleep_mode",
            flag(info, "fan_sleep_mode_on")
                .filter(|_| self.has("fan_control"))
                .map(Val::Bool),
        );
        add(
            "device_time",
            self.feature("get_device_time", |_| Some(Val::Time(time))),
        );
        // Off too while the device can't tell.
        let cloud = self.poll("get_connect_cloud_state");
        let linked = |p: &Poll| p.value.as_ref().and_then(|r| int(r, "status")) == Some(0);
        add("cloud_connection", cloud.map(|p| Val::Bool(linked(p))));
        add(
            "auto_update_enabled",
            self.feature("get_auto_update_info", |r| flag(r, "enable").map(Val::Bool)),
        );
        add(
            "auto_off_enabled",
            self.feature("get_auto_off_config", |r| flag(r, "enable").map(Val::Bool)),
        );
        // HA's number has no range of its own: Python's `2 ** 16`.
        add(
            "auto_off_minutes",
            self.number("get_auto_off_config", |r| {
                Some(Val::Number(int(r, "delay_min")?, 65_536))
            }),
        );
        add(
            "auto_off_at",
            self.poll("get_auto_off_config").map(|_| {
                let left = int(info, "auto_off_remain_time")
                    .filter(|_| text(info, "auto_off_status") == Some("on"));
                let at =
                    left.and_then(|s| time.checked_add(jiff::SignedDuration::from_secs(s)).ok());
                at.map_or(Val::Unknown, Val::Time)
            }),
        );
        add(
            "led",
            self.feature("get_led_info", |r| {
                text(r, "led_rule").map(|rule| Val::Bool(rule != "never"))
            }),
        );
        add(
            "overloaded",
            self.poll("get_protection_power")
                .map(|_| Val::Bool(text(info, "power_protection_status") == Some("overloaded"))),
        );
        let max = int(self.value("get_max_power"), "max_power");
        add(
            "power_protection_threshold",
            self.number("get_protection_power", |r| {
                let on = flag(r, "enabled")?;
                Some(Val::Number(
                    if on { int(r, "protection_power")? } else { 0 },
                    max?,
                ))
            }),
        );
        self.fades(&mut add);
        self.energy(&mut add);
        if let Some(l) = self.light() {
            let known = self.info.get("preset_state").is_some()
                || self.poll("get_preset_rules").is_some_and(|p| p.seen);
            if self.has("preset") && known {
                let presets = self.presets();
                let same = |p: &Map<String, Value>| {
                    let is = |key, v: Option<i64>| p.get(key).and_then(Value::as_i64) == v;
                    is("brightness", l.brightness)
                        && (l.kelvin.is_none() || is("color_temp", l.color_temp))
                        && l.hs
                            .is_none_or(|(h, s)| is("hue", Some(h)) && is("saturation", Some(s)))
                };
                let chosen = presets
                    .iter()
                    .position(|(_, p)| same(p))
                    .map_or(0, |i| i + 1);
                let names = presets.into_iter().map(|(name, _)| name);
                let options = std::iter::once("Not set".to_owned()).chain(names).collect();
                add("light_preset", Some(Val::Choice(chosen, options)));
            }
        }
        out
    }

    fn fades(&self, add: &mut impl FnMut(&'static str, Option<Val>)) {
        const REPLY: &str = "get_on_off_gradually_info";
        if self.version("on_off_gradually") == Some(1) {
            let on = self.feature(REPLY, |r| flag(r, "enable").map(Val::Bool));
            return add("smooth_transitions", on);
        }
        for (key, state, mode, time, max) in [
            (
                "smooth_transition_on",
                "on_state",
                "gradually_on_mode",
                "fade_on_time",
                "max_fade_on_time",
            ),
            (
                "smooth_transition_off",
                "off_state",
                "gradually_off_mode",
                "fade_off_time",
                "max_fade_off_time",
            ),
        ] {
            let number = |on: Option<bool>, seconds: Option<i64>, max: Option<i64>| {
                let seconds = if on? { seconds? } else { 0 };
                Some(Val::Number(seconds, max.unwrap_or(60)))
            };
            let info = &self.info;
            add(
                key,
                match self.has("on_off_gradually") && self.fades_in_info() {
                    true => number(flag(info, mode), int(info, time), int(info, max)),
                    false => self.number(REPLY, |r| {
                        let s = &r[state];
                        number(
                            flag(s, "enable"),
                            int(s, "duration"),
                            int(s, "max_duration"),
                        )
                    }),
                },
            );
        }
    }

    fn energy(&self, add: &mut impl FnMut(&'static str, Option<Val>)) {
        // One failed query of the three, with another that works, is a
        // device that hasn't it.
        let seen = |method| self.poll(method).is_some_and(|p| p.seen);
        let (usage, meter) = ("get_energy_usage", "get_emeter_data");
        if !seen(usage) && !seen(meter) && !seen("get_current_power") {
            return;
        }
        let answered = [usage, meter, "get_current_power"]
            .iter()
            .any(|m| self.poll(m).is_some_and(|p| p.value.is_some()));
        let milli = |method: &str, key: &str| {
            let n = self.value(method).get(key)?.as_f64()?;
            Some(Val::Float(n / 1000.0))
        };
        let or = |v: Option<Val>| match (v, answered) {
            (_, false) => Some(Val::Gone),
            (v, true) => Some(v.unwrap_or(Val::Unknown)),
        };
        let watts = || int(self.value("get_current_power"), "current_power").map(Val::Int);
        add(
            "current_consumption",
            or(milli(usage, "current_power")
                .or_else(|| milli(meter, "power_mw"))
                .or_else(watts)),
        );
        add("consumption_today", or(milli(usage, "today_energy")));
        add("consumption_this_month", or(milli(usage, "month_energy")));
        if seen(meter) {
            let volts = milli(meter, "voltage_mv");
            if volts.is_some() || self.value(meter).is_null() {
                add("voltage", or(volts));
                add("current", or(milli(meter, "current_ma")));
            }
        }
    }
}

impl Smart {
    /// One request. `Ok(Err(code))` is the device's own error.
    async fn ask(
        &self,
        link: &mut Link,
        child: Option<&str>,
        method: &str,
        params: Option<Value>,
    ) -> Result<Result<Value, i64>, Error> {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
        let stamp = now.map_or(0, |d| d.as_millis() as u64);
        let mut request = match child {
            None => json!({"method": method}),
            Some(id) => json!({"method": "control_child", "params": {
                "device_id": id, "requestData": {"method": method}}}),
        };
        if let Some(params) = params {
            let at = match child {
                None => &mut request,
                Some(_) => &mut request["params"]["requestData"],
            };
            at["params"] = params;
        }
        request["request_time_milis"] = json!(stamp);
        request["terminal_uuid"] = json!(self.terminal);
        let mut tries = 0;
        loop {
            let mut reply = link.send(&request).await?;
            let mut code = int(&reply, "error_code").unwrap_or_default();
            if code == 0 && child.is_some() {
                reply = reply
                    .pointer_mut("/result/responseData")
                    .map(Value::take)
                    .ok_or_else(|| Error::Device("missing child response".into()))?;
                code = int(&reply, "error_code").unwrap_or_default();
            }
            match code {
                0 if reply.is_object() => return Ok(Ok(reply["result"].take())),
                0 => return Err(Error::Device("invalid SMART reply".into())),
                c if AUTH.contains(&c) => {
                    return Err(Error::Auth(format!(
                        "{} refused {method}: error {c}",
                        link.host()
                    )));
                }
                c if AGAIN.contains(&c) && tries < 3 => {
                    link.reset();
                    tries += 1;
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
                c => return Ok(Err(c)),
            }
        }
    }

    /// Several queries, as few requests as the device takes them in; a
    /// list that comes in pages is whole.
    async fn query(
        &mut self,
        link: &mut Link,
        child: Option<&str>,
        queries: &[(&'static str, Option<Value>)],
    ) -> Result<Vec<Result<Value, i64>>, Error> {
        let mut out = Vec::with_capacity(queries.len());
        while out.len() < queries.len() {
            let left = &queries[out.len()..];
            let some = &left[..left.len().min(self.batch)];
            if let [(method, params)] = some {
                out.push(self.ask(link, child, method, params.clone()).await?);
                continue;
            }
            let requests = some.iter().map(|(method, params)| match params {
                Some(params) => json!({"method": method, "params": params}),
                None => json!({"method": method}),
            });
            let params = json!({"requests": requests.collect::<Vec<_>>()});
            let mut reply = match self
                .ask(link, child, "multipleRequest", Some(params))
                .await?
            {
                Ok(reply) => reply,
                // Some firmware rejects the batch with an unknown code
                // but accepts all the same queries individually. A busy
                // device that exhausted its retries keeps batching.
                Err(code) if !AGAIN.contains(&code) => {
                    self.batch = 1;
                    continue;
                }
                Err(code) => return Err(failed("multipleRequest", code)),
            };
            for (method, params) in some {
                let replies = reply
                    .get_mut("responses")
                    .and_then(Value::as_array_mut)
                    .into_iter()
                    .flatten();
                let mut found = replies.filter(|r| r["method"] == *method);
                out.push(match found.next() {
                    Some(r) => match int(r, "error_code").unwrap_or_default() {
                        0 => Ok(r["result"].take()),
                        code => Err(code),
                    },
                    // Left out when the reply would be too long.
                    None => self.ask(link, child, method, params.clone()).await?,
                });
            }
        }
        for ((method, _), reply) in queries.iter().zip(&mut out) {
            let Ok(reply) = reply else { continue };
            let Some(sum) = int(reply, "sum") else {
                continue;
            };
            // A device supplies both the count and the page. Do not let
            // inconsistent metadata keep a setup or refresh running forever.
            let Some(all) = list(reply) else { continue };
            if sum > 256 || all.len() > 256 {
                return Err(Error::Device(format!("{method} list too large")));
            }
            let mut pages = 1;
            loop {
                let have = all.len();
                if have as i64 >= sum {
                    break;
                }
                if pages >= 32 {
                    return Err(Error::Device(format!("{method} too many pages")));
                }
                pages += 1;
                let from = Some(json!({"start_index": have}));
                let Ok(mut more) = self.ask(link, child, method, from).await? else {
                    break;
                };
                let Some(more) = list(&mut more).filter(|m| !m.is_empty()) else {
                    break;
                };
                if have + more.len() > 256 {
                    return Err(Error::Device(format!("{method} list too large")));
                }
                all.append(more);
            }
        }
        Ok(out)
    }

    pub async fn connect(link: &mut Link) -> Result<Self, Error> {
        let mut this = Self {
            parts: Vec::new(),
            batch: BATCH,
            terminal: format!("{:032x}", rand::random::<u128>()),
            since: Since::default(),
        };
        let start = [("component_nego", None), ("get_device_info", None)];
        let mut replies = this.query(link, None, &start).await?.into_iter();
        let mut next = |method| match replies.next() {
            Some(Ok(reply)) => Ok(reply),
            Some(Err(code)) => Err(failed(method, code)),
            None => Err(failed(method, 0)),
        };
        let root = Part {
            child: None,
            components: components(&next("component_nego")?),
            info: next("get_device_info")?,
            polls: Vec::new(),
        };
        let parent = root.has("child_device");
        if root.kind() == Kind::Other {
            let family = text(&root.info, "type").unwrap_or_default();
            return Err(Error::Unsupported(format!(
                "hars doesn't run a {family:?} device"
            )));
        }
        this.parts.push(root);
        if parent {
            let from_start = || Some(json!({"start_index": 0}));
            let lists = [
                ("get_child_device_component_list", from_start()),
                ("get_child_device_list", from_start()),
            ];
            let mut replies = this.query(link, None, &lists).await?;
            let infos = replies.pop().and_then(Result::ok).unwrap_or_default();
            let parts = replies.pop().and_then(Result::ok).unwrap_or_default();
            for info in infos["child_device_list"].as_array().into_iter().flatten() {
                let Some(id) = text(info, "device_id") else {
                    continue;
                };
                let mut all = parts["child_component_list"]
                    .as_array()
                    .into_iter()
                    .flatten();
                let its = all.find(|c| text(c, "device_id") == Some(id));
                this.parts.push(Part {
                    child: Some(id.to_owned()),
                    components: its.map(components).unwrap_or_default(),
                    info: info.clone(),
                    polls: Vec::new(),
                });
            }
        }
        for part in &mut this.parts {
            part.plan();
        }
        Ok(this)
    }

    pub async fn update(&mut self, link: &mut Link) -> Result<(), Error> {
        for i in 0..self.parts.len() {
            let now = Instant::now();
            let part = &self.parts[i];
            let due = part
                .polls
                .iter()
                .filter(|p| p.due.is_none_or(|at| at <= now));
            // The third way to a power reading, for a device without the
            // others.
            let power = |p: &&Poll| {
                p.method != "get_current_power"
                    || !p.seen
                    || (part
                        .value("get_energy_usage")
                        .get("current_power")
                        .is_none()
                        && part.value("get_emeter_data").get("power_mw").is_none())
            };
            let queries: Vec<_> = due
                .filter(power)
                .map(|p| (p.method, p.params.clone()))
                .collect();
            if queries.is_empty() {
                continue;
            }
            let child = part.child.clone();
            let replies = self.query(link, child.as_deref(), &queries).await?;
            for ((method, _), reply) in queries.into_iter().zip(replies) {
                match (method, reply) {
                    ("get_device_info", Ok(info)) => {
                        self.parts[i].info = info;
                        self.parts[i].take(method, Ok(Value::Null), now);
                    }
                    ("get_child_device_list", Ok(reply)) => {
                        for info in reply["child_device_list"].as_array().into_iter().flatten() {
                            let id = text(info, "device_id");
                            let mut all = self.parts.iter_mut().skip(1);
                            if let Some(part) = all.find(|p| p.child.as_deref() == id) {
                                part.info = info.clone();
                            }
                        }
                        self.parts[i].take(method, Ok(Value::Null), now);
                    }
                    ("get_device_info" | "get_child_device_list", Err(code)) => {
                        return Err(failed(method, code));
                    }
                    (method, reply) => self.parts[i].take(method, reply, now),
                }
            }
        }
        Ok(())
    }

    pub fn devices(&mut self, now: jiff::Timestamp) -> Vec<Dev> {
        let time = int(self.parts[0].value("get_device_time"), "timestamp");
        let time = time
            .and_then(|t| jiff::Timestamp::from_second(t).ok())
            .unwrap_or(now);
        let since = &mut self.since;
        let parts = self.parts.iter().map(|part| {
            let info = &part.info;
            let owned = |key: &str| text(info, key).unwrap_or_default().to_owned();
            let id = owned("device_id");
            let on = flag(info, "device_on") == Some(true);
            let since = since.at(&id, time, int(info, "on_time").filter(|_| on));
            let mac = owned("mac");
            Dev {
                alias: decoded(info, "nickname"),
                mac: match mac.contains(['-', ':']) {
                    true => mac.replace('-', ":"),
                    false => ha_registry::format_mac(&mac),
                },
                model: owned("model")
                    .split('(')
                    .next()
                    .unwrap_or_default()
                    .to_owned(),
                sw: owned("fw_ver"),
                hw: owned("hw_ver"),
                kind: part.kind(),
                features: part.features(time, since),
                light: part.light(),
                id,
            }
        });
        parts.collect()
    }

    /// A command. What `then` reads is asked for again on the next update,
    /// however long its interval.
    async fn call(
        &mut self,
        link: &mut Link,
        part: usize,
        method: &str,
        params: Value,
        then: &str,
    ) -> Result<(), Error> {
        let child = self.parts[part].child.clone();
        let on = params["enable"] == true;
        let reply = self
            .ask(link, child.as_deref(), method, Some(params))
            .await?;
        reply.map_err(|code| failed(method, code))?;
        if let Some(poll) = self.parts[part].polls.iter_mut().find(|p| p.method == then) {
            poll.due = None;
            // An effect that was stopped isn't stopped again by what else
            // the same service call sends.
            if method == "set_dynamic_light_effect_rule_enable"
                && let Some(value) = &mut poll.value
            {
                value["enable"] = json!(on);
            }
        }
        Ok(())
    }

    pub async fn set(
        &mut self,
        link: &mut Link,
        child: Option<usize>,
        key: &str,
        arg: Arg,
    ) -> Result<(), Error> {
        let i = child.map_or(0, |c| c + 1);
        let part = self.parts.get(i).ok_or_else(|| missing("this child"))?;
        // A setting is sent whole: what it is now, with the change.
        let with = |query: &str, changes: Value| {
            let mut all = part.value(query).as_object().cloned().unwrap_or_default();
            if let Value::Object(changes) = changes {
                all.extend(changes);
            }
            Value::Object(all)
        };
        let (method, params, then) = match (key, arg) {
            ("fan", Arg::Int(0)) => ("set_device_info", json!({"device_on":false}), ""),
            ("fan", Arg::Int(level @ 1..=4)) => (
                "set_device_info",
                json!({"device_on":true,"fan_speed_level":level}),
                "",
            ),
            ("state", Arg::Bool(on)) => ("set_device_info", json!({"device_on": on}), ""),
            ("led", Arg::Bool(on)) => {
                let rule = if on { "always" } else { "never" };
                (
                    "set_led_info",
                    with("get_led_info", json!({"led_rule": rule})),
                    "get_led_info",
                )
            }
            ("auto_off_enabled", Arg::Bool(on)) => {
                let delay = &part.value("get_auto_off_config")["delay_min"];
                (
                    "set_auto_off_config",
                    json!({"enable": on, "delay_min": delay}),
                    "",
                )
            }
            ("auto_off_minutes", Arg::Int(minutes)) => {
                let on = &part.value("get_auto_off_config")["enable"];
                (
                    "set_auto_off_config",
                    json!({"enable": on, "delay_min": minutes}),
                    "",
                )
            }
            ("auto_update_enabled", Arg::Bool(on)) => {
                let query = "get_auto_update_info";
                (
                    "set_auto_update_info",
                    with(query, json!({"enable": on})),
                    query,
                )
            }
            ("child_lock", Arg::Bool(on)) => match part.has("child_protection") {
                true => ("set_child_protection", json!({"enable": on}), ""),
                false => ("setChildLockInfo", json!({"child_lock_status": on}), ""),
            },
            ("fan_sleep_mode", Arg::Bool(on)) => {
                ("set_device_info", json!({"fan_sleep_mode_on": on}), "")
            }
            ("power_protection_threshold", Arg::Int(watts)) => {
                let query = "get_protection_power";
                let changes = match watts {
                    0 => json!({"enabled": false}),
                    _ => json!({"enabled": true, "protection_power": watts}),
                };
                ("set_protection_power", with(query, changes), "")
            }
            ("smooth_transitions", Arg::Bool(on)) => {
                let query = "get_on_off_gradually_info";
                ("set_on_off_gradually_info", json!({"enable": on}), query)
            }
            ("smooth_transition_on" | "smooth_transition_off", Arg::Int(seconds)) => {
                let query = "get_on_off_gradually_info";
                let (state, time) = match key {
                    "smooth_transition_on" => ("on_state", "fade_on_time"),
                    _ => ("off_state", "fade_off_time"),
                };
                let old = int(&part.value(query)[state], "duration");
                let old = old.or_else(|| int(&part.info, time)).unwrap_or_default();
                let to = json!({
                    "enable": seconds > 0,
                    "duration": if seconds > 0 { seconds } else { old },
                });
                ("set_on_off_gradually_info", json!({state: to}), query)
            }
            ("reboot", Arg::Press) => ("device_reboot", json!({"delay": 1}), ""),
            ("light_preset", Arg::Option(n)) => {
                let mut state = match n.checked_sub(1) {
                    Some(n) => {
                        let preset = part.presets().into_iter().nth(n);
                        preset.ok_or_else(|| missing("this preset"))?.1
                    }
                    None => Map::from_iter([("brightness".to_owned(), json!(100))]),
                };
                if n == 0 && part.has("color") {
                    state.extend([
                        ("hue".to_owned(), json!(0)),
                        ("saturation".into(), json!(0)),
                    ]);
                }
                state.insert("device_on".into(), json!(true));
                ("set_device_info", Value::Object(state), "")
            }
            _ => return Err(missing(key)),
        };
        self.call(link, i, method, params, then).await
    }

    /// Start the effect of `rule` or change it, at a brightness.
    async fn effect(
        &mut self,
        link: &mut Link,
        i: usize,
        mut rule: Map<String, Value>,
        brightness: i64,
    ) -> Result<(), Error> {
        for colour in rule
            .get_mut("color_status_list")
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
        {
            if let Some(level) = colour.get_mut(0) {
                *level = json!(brightness);
            }
        }
        let query = "get_dynamic_light_effect_rules";
        self.call(
            link,
            i,
            "edit_dynamic_light_effect_rule",
            Value::Object(rule),
            query,
        )
        .await
    }

    pub async fn light_op(
        &mut self,
        link: &mut Link,
        child: Option<usize>,
        op: LightOp,
    ) -> Result<(), Error> {
        const RULES: &str = "get_dynamic_light_effect_rules";
        const ENABLE: &str = "set_dynamic_light_effect_rule_enable";
        let i = child.map_or(0, |c| c + 1);
        let part = self.parts.get(i).ok_or_else(|| missing("this child"))?;
        let mut state = Map::new();
        let mut put = |key: &str, v: Option<i64>| {
            if let Some(v) = v {
                state.insert(key.into(), json!(v));
            }
        };
        match op {
            LightOp::Off { transition } => {
                put("transition", transition);
                state.insert("device_on".into(), json!(false));
            }
            LightOp::On {
                brightness: Some(0),
                ..
            } => {
                state.insert("device_on".into(), json!(false));
            }
            // While an effect runs its own brightness counts.
            LightOp::On {
                brightness: Some(b),
                ..
            } => {
                if let Some(rule) = part.active_rule() {
                    return self.effect(link, i, rule, b).await;
                }
                if part.strip_effect().is_some() {
                    let args = json!({"brightness": b, "bAdjusted": true});
                    return self.call(link, i, "set_lighting_effect", args, "").await;
                }
                put("brightness", Some(b));
            }
            LightOp::On {
                brightness: None,
                transition,
            } => {
                put("transition", transition);
                state.insert("device_on".into(), json!(true));
            }
            LightOp::Kelvin {
                kelvin, brightness, ..
            } => {
                put("color_temp", Some(kelvin));
                put("brightness", brightness);
                // HA stops the effect first, here only.
                if part.active_rule().is_some() {
                    self.call(link, i, ENABLE, json!({"enable": false}), RULES)
                        .await?;
                } else if let Some(mut effect) = part.strip_effect().cloned() {
                    effect.insert("enable".into(), json!(0));
                    let args = Value::Object(effect);
                    self.call(link, i, "set_lighting_effect", args, "").await?;
                }
            }
            LightOp::Color {
                hue,
                saturation,
                brightness,
                ..
            } => {
                put("color_temp", Some(0));
                put("hue", Some(hue));
                put("saturation", Some(saturation));
                put("brightness", brightness);
            }
            LightOp::Effect { name: None, .. } => {
                return self
                    .call(link, i, ENABLE, json!({"enable": false}), RULES)
                    .await;
            }
            LightOp::Effect {
                name: Some(name),
                brightness,
            } => {
                let mut rules = part.rules().into_iter();
                let rule = rules.find(|r| r.get("scene_name") == Some(&json!(name)));
                let rule = rule.ok_or_else(|| missing("this effect"))?;
                let now = part.light().and_then(|l| l.brightness);
                let id = rule.get("id").cloned();
                self.effect(link, i, rule, brightness.or(now).unwrap_or(100))
                    .await?;
                let args = json!({"enable": true, "id": id});
                return self.call(link, i, ENABLE, args, RULES).await;
            }
        }
        self.call(link, i, "set_device_info", Value::Object(state), "")
            .await
    }
}
