//! The IOT family: Kasa plugs, strips, switches, dimmers, bulbs and light
//! strips, which answer `{"module":{"method":{…}}}` over XOR or KLAP v1.

use super::device::{Arg, Dev, Kind, Light, LightOp, Since, Val, missing};
use super::wire::{Error, Link};
use serde_json::{Map, Value, json};

const SYS: &str = "system";
const PIR: &str = "smartlife.iot.PIR";
const DIMMER: &str = "smartlife.iot.dimmer";
const STRIP_EFFECT: &str = "smartlife.iot.lighting_effect";

/// White ranges in kelvin by model; TP-Link's data sheets.
const KELVIN: [(&str, (i64, i64)); 10] = [
    ("LB130", (2500, 9000)),
    ("LB120", (2700, 6500)),
    ("LB230", (2500, 9000)),
    ("KB130", (2500, 9000)),
    ("KL130", (2500, 9000)),
    ("KL125", (2500, 6500)),
    ("KL135", (2500, 9000)),
    ("KL120(EU)", (2700, 6500)),
    ("KL120(US)", (2700, 5000)),
    ("KL430", (2500, 9000)),
];

/// A module the device may not have: asked for until it says so.
#[derive(Debug, Default)]
enum Module {
    #[default]
    Untried,
    Absent,
    /// Its last replies by method; `None` for a failed query.
    Has(Option<Value>),
}

impl Module {
    fn wanted(&self) -> bool {
        !matches!(self, Self::Absent)
    }

    fn take(&mut self, reply: Option<Value>) {
        // `{"err_code": -1}` in place of the methods: no such module.
        let refused = |r: &Value| {
            r.get("err_code")
                .and_then(Value::as_i64)
                .is_some_and(|c| c != 0)
        };
        let reply = reply.filter(|r| r.is_object() && !refused(r));
        *self = match (reply, &self) {
            (None, Self::Untried) => Self::Absent,
            (reply, _) => Self::Has(reply),
        };
    }

    /// A method's reply, `Some(None)` if the module's last query failed.
    fn get(&self, method: &str) -> Option<Option<&Value>> {
        match self {
            Self::Has(reply) => Some(reply.as_ref().and_then(|r| r.get(method))),
            _ => None,
        }
    }
}

/// The energy readings of a device or socket.
#[derive(Debug, Clone, Default)]
struct Energy {
    power: Option<Val>,
    voltage: Option<Val>,
    current: Option<Val>,
    today: Option<Val>,
    month: Option<Val>,
    total: Option<Val>,
}

fn number(v: &Value) -> Option<Val> {
    match v.as_i64() {
        Some(n) => Some(Val::Int(n)),
        None => v.as_f64().map(Val::Float),
    }
}

fn float(v: &Option<Val>) -> Option<f64> {
    match v {
        Some(Val::Int(n)) => Some(*n as f64),
        Some(Val::Float(f)) => Some(*f),
        _ => None,
    }
}

/// `power`, or `power_mw` in thousandths, by the device's firmware.
fn scaled(reply: &Value, key: &str, milli: &str) -> Option<Val> {
    reply.get(key).and_then(number).or_else(|| {
        let n = reply.get(milli)?.as_f64()?;
        Some(Val::Float(n / 1000.0))
    })
}

impl Energy {
    /// `emeter`'s three replies, for the day of the month and month given.
    fn of(reply: &Value, day: i64, month: i64) -> Self {
        let now = &reply["get_realtime"];
        let spent = |method: &str, list: &str, key: &str, n: i64| {
            let entries = reply.get(method)?.get(list)?.as_array()?;
            let entry = entries.iter().find(|e| e[key].as_i64() == Some(n));
            Some(match entry {
                Some(e) => scaled(e, "energy", "energy_wh")?,
                None => Val::Float(0.0),
            })
        };
        Self {
            power: scaled(now, "power", "power_mw"),
            voltage: scaled(now, "voltage", "voltage_mv"),
            current: scaled(now, "current", "current_ma"),
            total: scaled(now, "total", "total_wh"),
            today: spent("get_daystat", "day_list", "day", day),
            month: spent("get_monthstat", "month_list", "month", month),
        }
    }

    /// A strip's: its sockets' together, and their mean voltage.
    fn sum(all: &[Self]) -> Self {
        let sum = |f: fn(&Self) -> &Option<Val>| {
            let values: Vec<f64> = all.iter().filter_map(|e| float(f(e))).collect();
            (!values.is_empty()).then(|| Val::Float(values.iter().sum()))
        };
        let volts: Vec<f64> = all.iter().filter_map(|e| float(&e.voltage)).collect();
        let mean = volts.iter().sum::<f64>() / volts.len().max(1) as f64;
        Self {
            power: sum(|e| &e.power),
            current: sum(|e| &e.current),
            today: sum(|e| &e.today),
            month: sum(|e| &e.month),
            total: sum(|e| &e.total),
            voltage: (!volts.is_empty()).then(|| Val::Float((mean * 1000.0).trunc() / 1000.0)),
        }
    }
}

pub struct Iot {
    kind: Kind,
    sys: Value,
    /// The features found at set-up: they stay, with or without a value.
    meters: bool,
    volts: bool,
    totals: bool,
    energy: Option<Energy>,
    /// By socket.
    sockets: Vec<Option<Energy>>,
    cloud: Module,
    pir: Module,
    since: Since,
}

fn int(v: &Value, key: &str) -> Option<i64> {
    v.get(key).and_then(Value::as_i64)
}

fn text<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}

fn kind(sys: &Value) -> Result<Kind, Error> {
    let name = text(sys, "dev_name").unwrap_or_default();
    let family = text(sys, "type")
        .or_else(|| text(sys, "mic_type"))
        .unwrap_or_default();
    let family = family.to_ascii_lowercase();
    Ok(if name.contains("Dimmer") {
        Kind::Dimmer
    } else if family.contains("smartplug") {
        match (
            sys.get("children"),
            name.to_ascii_lowercase().contains("light"),
        ) {
            (Some(_), _) => Kind::Strip,
            (None, true) => Kind::WallSwitch,
            (None, false) => Kind::Plug,
        }
    } else if family.contains("smartbulb") {
        match sys.get("length") {
            Some(_) => Kind::LightStrip,
            None => Kind::Bulb,
        }
    } else {
        return Err(Error::Unsupported(format!(
            "hars doesn't run a {family:?} device"
        )));
    })
}

/// The one reply in `{module: {method: reply}}`, if it isn't an error.
fn reply(mut all: Value, module: &str, method: &str) -> Result<Value, Error> {
    let failed =
        |code: &Value| Error::Device(format!("{module}.{method} failed with error {code}"));
    let mut of = all.get_mut(module).map(Value::take).unwrap_or_default();
    if let Some(code) = of.get("err_code").filter(|c| c.as_i64() != Some(0)) {
        return Err(failed(code));
    }
    let reply = of.get_mut(method).map(Value::take).unwrap_or_default();
    match reply.get("err_code").filter(|c| c.as_i64() != Some(0)) {
        Some(code) => Err(failed(code)),
        None if reply.is_null() => Err(Error::Device(format!("No reply to {module}.{method}"))),
        None => Ok(reply),
    }
}

impl Iot {
    pub async fn connect(link: &mut Link) -> Result<Self, Error> {
        let all = link.send(&json!({SYS: {"get_sysinfo": {}}})).await?;
        let sys = reply(all, SYS, "get_sysinfo")?;
        let kind = kind(&sys)?;
        let bulb = matches!(kind, Kind::Bulb | Kind::LightStrip);
        let meters =
            bulb || text(&sys, "feature").is_some_and(|f| f.split(':').any(|f| f == "ENE"));
        // Only a dimmer or a wall switch has a motion sensor.
        let pir = match kind {
            Kind::Dimmer | Kind::WallSwitch => Module::Untried,
            _ => Module::Absent,
        };
        Ok(Self {
            kind,
            sys,
            meters,
            volts: false,
            totals: false,
            energy: None,
            sockets: Vec::new(),
            cloud: Module::Untried,
            pir,
            since: Since::default(),
        })
    }

    pub fn bulb(&self) -> bool {
        matches!(self.kind, Kind::Bulb | Kind::LightStrip)
    }

    fn cloud_module(&self) -> &'static str {
        match self.bulb() {
            true => "smartlife.iot.common.cloud",
            false => "cnCloud",
        }
    }

    fn children(&self) -> &[Value] {
        self.sys["children"].as_array().map_or(&[], Vec::as_slice)
    }

    /// Ask the device for everything its entities show, `sockets` too if
    /// so told: HA asks each of a strip's sockets for its energy every
    /// minute only. `today` is the user's date.
    pub async fn update(
        &mut self,
        link: &mut Link,
        today: jiff::civil::Date,
        sockets: bool,
    ) -> Result<(), Error> {
        let (year, month) = (today.year(), today.month());
        let meter = json!({
            "get_realtime": {},
            "get_daystat": {"year": year, "month": month},
            "get_monthstat": {"year": year},
        });
        let readings = |reply: Option<Value>| {
            let reply = reply.filter(|r| r.get("get_realtime").is_some());
            reply.map(|r| Energy::of(&r, today.day().into(), month.into()))
        };
        let strip = self.kind == Kind::Strip;
        let cloud = self.cloud_module();
        let mut query = Map::from_iter([(SYS.to_owned(), json!({"get_sysinfo": {}}))]);
        if self.cloud.wanted() {
            query.insert(cloud.into(), json!({"get_info": {}}));
        }
        if self.pir.wanted() {
            query.insert(PIR.into(), json!({"get_config": {}}));
        }
        // A bulb's replies are limited to 4 KB, a plug's to 16.
        let apart = self.bulb();
        if self.meters && !strip && !apart {
            query.insert("emeter".into(), meter.clone());
        }
        let mut all = link.send(&Value::Object(query)).await?;
        let mut take = |module: &str| all.get_mut(module).map(Value::take);
        if self.cloud.wanted() {
            self.cloud.take(take(cloud));
        }
        if self.pir.wanted() {
            self.pir.take(take(PIR));
        }
        if self.meters && !strip {
            let reply = match apart {
                true => {
                    let module = "smartlife.iot.common.emeter";
                    let mut all = link.send(&json!({module: meter})).await?;
                    all.get_mut(module).map(Value::take)
                }
                false => take("emeter"),
            };
            self.energy = readings(reply);
        }
        self.sys = reply(all, SYS, "get_sysinfo")?;
        if strip {
            let ids: Vec<Value> = self.children().iter().map(|c| c["id"].clone()).collect();
            let initial = self.sockets.is_empty();
            self.sockets.resize(ids.len(), None);
            if self.meters && sockets {
                for (i, id) in ids.into_iter().enumerate() {
                    let query = json!({"context": {"child_ids": [id]}, "emeter": meter});
                    let mut all = match link.send(&query).await {
                        Ok(reply) => reply,
                        Err(e @ Error::Auth(_)) => return Err(e),
                        Err(e) if initial => return Err(e),
                        Err(Error::Device(_)) => {
                            self.sockets[i] = None;
                            continue;
                        }
                        Err(_) => {
                            // Don't repeat a lost connection's retries for
                            // every socket or publish their stale readings.
                            self.sockets[i..].fill(None);
                            break;
                        }
                    };
                    self.sockets[i] = readings(all.get_mut("emeter").map(Value::take));
                }
            }
            let known: Vec<Energy> = self.sockets.iter().flatten().cloned().collect();
            self.energy = (!known.is_empty() && known.len() == self.sockets.len())
                .then(|| Energy::sum(&known));
        }
        if let Some(e) = &self.energy {
            self.volts |= e.voltage.is_some();
            self.totals |= e.total.is_some();
        }
        Ok(())
    }

    fn energy_features(&self, energy: Option<&Energy>, out: &mut Vec<(&'static str, Val)>) {
        if !self.meters {
            return;
        }
        let mut add = |key, of: fn(&Energy) -> &Option<Val>| {
            let value = energy.map_or(Val::Gone, |e| of(e).clone().unwrap_or(Val::Unknown));
            out.push((key, value));
        };
        add("current_consumption", |e| &e.power);
        add("consumption_today", |e| &e.today);
        add("consumption_this_month", |e| &e.month);
        if self.totals {
            add("consumption_total", |e| &e.total);
        }
        if self.volts {
            add("voltage", |e| &e.voltage);
            add("current", |e| &e.current);
        }
    }

    /// Now's light state; an off bulb keeps what it comes on with apart.
    fn light_state(&self) -> (bool, &Value) {
        let state = &self.sys["light_state"];
        match int(state, "on_off") {
            Some(0) => (false, state.get("dft_on_state").unwrap_or(state)),
            _ => (true, state),
        }
    }

    fn light(&self) -> Option<Light> {
        let sys = &self.sys;
        if self.kind == Kind::Dimmer {
            return Some(Light {
                on: int(sys, "relay_state") == Some(1),
                brightness: int(sys, "brightness"),
                ..Default::default()
            });
        }
        if !self.bulb() {
            return None;
        }
        let (on, state) = self.light_state();
        let has = |key: &str| int(sys, key) == Some(1);
        let model = text(sys, "model").unwrap_or_default();
        let kelvin = || {
            let known = KELVIN.iter().find(|(m, _)| model.starts_with(m));
            known.map_or((2700, 5000), |(_, range)| *range)
        };
        let temp = has("is_variable_color_temp");
        Some(Light {
            on,
            brightness: int(state, "brightness"),
            kelvin: temp.then(kelvin),
            color_temp: int(state, "color_temp").filter(|_| temp),
            hs: has("is_color").then(|| {
                let of = |key| int(state, key).unwrap_or_default();
                (of("hue"), of("saturation"))
            }),
            has_effects: self.kind == Kind::LightStrip,
            effect: Some(&sys["lighting_effect_state"])
                .filter(|e| int(e, "enable") == Some(1))
                .map(|e| text(e, "name").unwrap_or_default().to_owned()),
            ..Default::default()
        })
    }

    /// The presets: an option's name, and what sets it. One with an `id`
    /// is an effect's.
    fn presets(&self) -> Vec<(String, &Map<String, Value>)> {
        let all = self.sys["preferred_state"]
            .as_array()
            .map_or(&[][..], Vec::as_slice);
        let named = all.iter().enumerate().filter_map(|(i, p)| {
            let preset = p.as_object().filter(|p| !p.contains_key("id"))?;
            Some((format!("Light preset {}", i + 1), preset))
        });
        named.collect()
    }

    /// The device and its sockets. `now` is taken for the device's own
    /// time, which HA asks it for.
    pub fn devices(&mut self, now: jiff::Timestamp) -> Vec<Dev> {
        let now = jiff::Timestamp::from_second(now.as_second()).unwrap_or(now);
        let sys = &self.sys;
        let owned = |key: &str| text(sys, key).unwrap_or_default().to_owned();
        let alias = |v: &Value| {
            text(v, "alias")
                .filter(|a| !a.is_empty())
                .map(str::to_owned)
        };
        let mac = text(sys, "mac")
            .or_else(|| text(sys, "mic_mac"))
            .unwrap_or_default();
        let mac = match mac.contains([':', '-']) {
            true => mac.replace('-', ":"),
            false => ha_registry::format_mac(mac),
        };
        let full = owned("model");
        let model = full.split('(').next().unwrap_or_default().to_owned();
        let strip = self.kind == Kind::Strip;

        // The field and not `children()`: `since` is written meanwhile.
        let children = sys["children"].as_array().map_or(&[][..], Vec::as_slice);
        let mut sockets = Vec::new();
        let mut earliest: Option<jiff::Timestamp> = None;
        for (i, child) in children.iter().enumerate() {
            let id = format!("{mac}_{}", text(child, "id").unwrap_or_default());
            let on = int(child, "state") == Some(1);
            let mut features = vec![("state", Val::Bool(on))];
            let on_for = int(child, "on_time").filter(|_| on);
            let since = self.since.at(&id, now, on_for);
            if let Val::Time(t) = since {
                earliest = Some(earliest.map_or(t, |e| e.min(t)));
            }
            features.push(("on_since", since));
            let energy = self.sockets.get(i).and_then(Option::as_ref);
            self.energy_features(energy, &mut features);
            sockets.push(Dev {
                id,
                mac: mac.clone(),
                alias: alias(child),
                model: format!("Socket for {full}"),
                sw: owned("sw_ver"),
                hw: owned("hw_ver"),
                kind: Kind::Socket,
                features,
                light: None,
            });
        }

        let light = self.light();
        let on = match strip {
            true => sockets
                .iter()
                .any(|s| s.get("state") == Some(&Val::Bool(true))),
            false => light
                .as_ref()
                .map_or(int(sys, "relay_state") == Some(1), |l| l.on),
        };
        let mut features = vec![("state", Val::Bool(on)), ("reboot", Val::Action)];
        if let Some(rssi) = int(sys, "rssi") {
            features.push(("rssi", Val::Int(rssi)));
        }
        if let Some(off) = int(sys, "led_off") {
            features.push(("led", Val::Bool(off == 0)));
        }
        if strip {
            features.push(("on_since", earliest.map_or(Val::Unknown, Val::Time)));
        } else if let Some(on_for) = int(sys, "on_time") {
            features.push(("on_since", self.since.at(&mac, now, on.then_some(on_for))));
        }
        let flag = |module: &Module, method, key| {
            let reply = module.get(method)?;
            let value = reply.and_then(|r| int(r, key));
            Some(value.map_or(Val::Gone, |v| Val::Bool(v != 0)))
        };
        if let Some(cloud) = flag(&self.cloud, "get_info", "cld_connection") {
            features.push(("cloud_connection", cloud));
        }
        if let Some(pir) = flag(&self.pir, "get_config", "enable") {
            features.push(("pir_enabled", pir));
        }
        self.energy_features(self.energy.as_ref(), &mut features);
        if let Some(l) = light.as_ref().filter(|_| self.bulb()) {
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
            features.push(("light_preset", Val::Choice(chosen, options)));
        }
        let root = Dev {
            id: mac.clone(),
            alias: alias(sys),
            model,
            sw: owned("sw_ver"),
            hw: owned("hw_ver"),
            mac,
            kind: self.kind,
            features,
            light,
        };
        std::iter::once(root).chain(sockets).collect()
    }

    async fn call(
        &self,
        link: &mut Link,
        socket: Option<&Value>,
        module: &str,
        method: &str,
        args: Value,
    ) -> Result<Value, Error> {
        let mut query = Map::from_iter([(module.to_owned(), json!({method: args}))]);
        if let Some(id) = socket {
            query.insert("context".into(), json!({"child_ids": [id]}));
        }
        reply(link.send(&Value::Object(query)).await?, module, method)
    }

    /// Set a feature of the device, or of its socket `child`.
    pub async fn set(
        &mut self,
        link: &mut Link,
        child: Option<usize>,
        key: &str,
        arg: Arg,
    ) -> Result<(), Error> {
        let relay = |on: bool| json!({"state": i64::from(on)});
        match (key, arg, child) {
            ("state", Arg::Bool(on), Some(i)) => {
                let id = self.children().get(i).map(|c| c["id"].clone());
                let id = id.ok_or_else(|| missing("this socket"))?;
                self.call(link, Some(&id), SYS, "set_relay_state", relay(on))
                    .await?;
            }
            // Each socket that isn't so yet.
            ("state", Arg::Bool(on), None) if self.kind == Kind::Strip => {
                let differs = |c: &&Value| (int(c, "state") == Some(1)) != on;
                let ids = self
                    .children()
                    .iter()
                    .filter(differs)
                    .map(|c| c["id"].clone());
                for id in ids.collect::<Vec<_>>() {
                    self.call(link, Some(&id), SYS, "set_relay_state", relay(on))
                        .await?;
                }
            }
            ("state", Arg::Bool(on), None) => {
                self.call(link, None, SYS, "set_relay_state", relay(on))
                    .await?;
            }
            ("led", Arg::Bool(on), None) => {
                let args = json!({"off": i64::from(!on)});
                self.call(link, None, SYS, "set_led_off", args).await?;
            }
            ("pir_enabled", Arg::Bool(on), None) => {
                let args = json!({"enable": i64::from(on)});
                self.call(link, None, PIR, "set_enable", args).await?;
            }
            ("reboot", Arg::Press, None) => {
                self.call(link, None, SYS, "reboot", json!({"delay": 1}))
                    .await?;
            }
            ("light_preset", Arg::Option(i), None) => {
                let mut state = match i.checked_sub(1) {
                    Some(i) => {
                        let presets = self.presets();
                        let (_, preset) = presets.get(i).ok_or_else(|| missing("this preset"))?;
                        (*preset).clone()
                    }
                    None => Map::from_iter([("brightness".to_owned(), json!(100))]),
                };
                if i == 0 && self.light().is_some_and(|l| l.hs.is_some()) {
                    state.extend([
                        ("hue".to_owned(), json!(0)),
                        ("saturation".into(), json!(0)),
                    ]);
                }
                state.retain(|_, v| !v.is_null());
                self.light_command(link, state).await?;
            }
            _ => return Err(missing(key)),
        }
        Ok(())
    }

    /// `transition_light_state`: a state without a colour, temperature or
    /// brightness brings back what the bulb was last.
    async fn light_command(
        &self,
        link: &mut Link,
        mut state: Map<String, Value>,
    ) -> Result<(), Error> {
        let kept = |(k, v): (&String, &Value)| {
            k == "transition_period" || (k == "on_off" && v.as_i64() == Some(1))
        };
        state.entry("on_off").or_insert(json!(1));
        let last = state.iter().all(kept);
        state.insert("ignore_default".into(), json!(i64::from(!last)));
        let (service, method) = match self.kind {
            Kind::LightStrip => ("smartlife.iot.lightStrip", "set_light_state"),
            _ => (
                "smartlife.iot.smartbulb.lightingservice",
                "transition_light_state",
            ),
        };
        self.call(link, None, service, method, Value::Object(state))
            .await?;
        Ok(())
    }

    pub async fn light_op(&mut self, link: &mut Link, op: LightOp) -> Result<(), Error> {
        if self.kind == Kind::Dimmer {
            // It has no transition of 0.
            let (brightness, ms) = match op {
                LightOp::On {
                    brightness,
                    transition,
                } => {
                    let b = brightness.or(int(&self.sys, "brightness")).unwrap_or(100);
                    (b, transition.unwrap_or(1))
                }
                LightOp::Off {
                    transition: Some(t),
                } => (0, t),
                LightOp::Off { transition: None } => {
                    return self.set(link, None, "state", Arg::Bool(false)).await;
                }
                _ => return Err(missing("a colour")),
            };
            let args = json!({"brightness": brightness, "duration": ms.max(1)});
            self.call(link, None, DIMMER, "set_dimmer_transition", args)
                .await?;
            return Ok(());
        }
        let mut state = Map::new();
        let mut put = |key: &str, v: Option<i64>| {
            if let Some(v) = v {
                state.insert(key.into(), json!(v));
            }
        };
        match op {
            LightOp::Off { transition }
            | LightOp::On {
                brightness: Some(0),
                transition,
            } => {
                put("on_off", Some(0));
                put("transition_period", transition);
            }
            LightOp::On {
                brightness,
                transition,
            } => {
                put("brightness", brightness);
                put("transition_period", transition);
            }
            LightOp::Kelvin {
                kelvin,
                brightness,
                transition,
            } => {
                put("color_temp", Some(kelvin));
                put("brightness", brightness);
                put("transition_period", transition);
                // HA stops a strip's effect first, here only.
                let effect = &self.sys["lighting_effect_state"];
                if int(effect, "enable") == Some(1)
                    && let Some(mut off) = effect.as_object().cloned()
                {
                    off.insert("enable".into(), json!(0));
                    let args = Value::Object(off);
                    self.call(link, None, STRIP_EFFECT, "set_lighting_effect", args)
                        .await?;
                }
            }
            LightOp::Color {
                hue,
                saturation,
                brightness,
                transition,
            } => {
                put("hue", Some(hue));
                put("saturation", Some(saturation));
                put("color_temp", Some(0));
                put("brightness", brightness);
                put("transition_period", transition);
            }
            LightOp::Effect { .. } => return Err(missing("this effect")),
        }
        self.light_command(link, state).await
    }
}
