//! MQTT state vacuum (components/mqtt/vacuum.py). Cleaning commands,
//! fan speed and custom commands can each have their own publish topic.
use super::entity::{cv_string, list, valid_publish_topic};
use crate::vacuum::feature as f;
use serde_json::{Map, Value, json};
use smol_str::SmolStr;

#[derive(Debug)]
pub struct Config {
    pub features: u32,
    speeds: Vec<String>,
    fan_topic: Option<String>,
    custom_topic: Option<String>,
    payloads: [String; 6],
}

#[derive(Debug)]
pub enum Command {
    Start,
    Pause,
    Stop,
    Return,
    Spot,
    Locate,
    Speed(SmolStr),
    Custom(String),
}

impl Config {
    pub fn parse(p: &Map<String, Value>) -> Result<Self, String> {
        let topic = |key: &str| -> Result<Option<String>, String> {
            let topic = p.get(key).map(cv_string).transpose()?;
            if let Some(t) = &topic {
                valid_publish_topic(t)?;
            }
            Ok(topic)
        };
        if topic("clean_segments_command_topic")?.is_some()
            && p.get("unique_id")
                .and_then(Value::as_str)
                .is_none_or(str::is_empty)
        {
            return Err(
                "Option `clean_segments_command_topic` requires `unique_id` to be configured"
                    .into(),
            );
        }
        let mut features = f::STATE;
        if let Some(v) = p.get("supported_features") {
            for name in list(v) {
                features |= match name.as_str() {
                    Some("start") => f::START,
                    Some("pause") => f::PAUSE,
                    Some("stop") => f::STOP,
                    Some("return_home") => f::RETURN_HOME,
                    Some("clean_spot") => f::CLEAN_SPOT,
                    Some("locate") => f::LOCATE,
                    Some("fan_speed") => f::FAN_SPEED,
                    Some("send_command") => f::SEND_COMMAND,
                    Some("status") => f::STATUS,
                    _ => return Err(format!("invalid vacuum feature {name}")),
                };
            }
        } else {
            features |= f::START | f::STOP | f::RETURN_HOME | f::CLEAN_SPOT;
        }
        let payload = |name: &str| {
            p.get(&format!("payload_{name}"))
                .map_or_else(|| Ok(name.to_owned()), cv_string)
        };
        Ok(Self {
            features,
            speeds: p
                .get("fan_speed_list")
                .map(list)
                .unwrap_or_default()
                .into_iter()
                .map(cv_string)
                .collect::<Result<_, _>>()?,
            fan_topic: topic("set_fan_speed_topic")?,
            custom_topic: topic("send_command_topic")?,
            payloads: [
                payload("start")?,
                payload("pause")?,
                payload("stop")?,
                payload("return_to_base")?,
                payload("clean_spot")?,
                payload("locate")?,
            ],
        })
    }

    pub fn capabilities(&self) -> Option<Map<String, Value>> {
        (self.features & f::FAN_SPEED != 0)
            .then(|| Map::from_iter([("fan_speed_list".into(), json!(self.speeds))]))
    }

    pub fn publish<'a>(
        &'a self,
        cmd: &'a Command,
        topic: Option<&'a str>,
    ) -> Option<(&'a str, &'a str)> {
        let index = match cmd {
            Command::Start => 0,
            Command::Pause => 1,
            Command::Stop => 2,
            Command::Return => 3,
            Command::Spot => 4,
            Command::Locate => 5,
            Command::Speed(speed) => {
                return (self.features & f::FAN_SPEED != 0
                    && self.speeds.iter().any(|s| s == speed))
                .then_some((self.fan_topic.as_deref()?, speed));
            }
            Command::Custom(payload) => {
                return (self.features & f::SEND_COMMAND != 0)
                    .then_some((self.custom_topic.as_deref()?, payload));
            }
        };
        Some((topic?, &self.payloads[index]))
    }
}

impl Command {
    pub fn custom(command: &str, params: Option<Value>) -> Self {
        let Some(Value::Object(mut params)) = params else {
            return Self::Custom(command.to_owned());
        };
        // Preserve HA's command-first wire order even with a sorted JSON map.
        let command = params.remove("command").unwrap_or_else(|| json!(command));
        let mut payload = format!("{{\"command\":{command}");
        if !params.is_empty() {
            payload.push(',');
            payload.push_str(&Value::Object(params).to_string()[1..]);
        } else {
            payload.push('}');
        }
        Self::Custom(payload)
    }
}

#[derive(Default)]
pub struct State {
    pub activity: Option<SmolStr>,
    pub speed: Option<Value>,
}

impl State {
    pub fn update(&mut self, payload: &str) -> bool {
        let Ok(mut report) = serde_json::from_str::<Map<String, Value>>(payload) else {
            return false;
        };
        let activity = match report.get("state") {
            Some(Value::Null) => None,
            Some(Value::String(s))
                if matches!(
                    s.as_str(),
                    "idle" | "docked" | "error" | "paused" | "returning" | "cleaning"
                ) =>
            {
                Some(SmolStr::new(s))
            }
            _ => self.activity.clone(),
        };
        let mut changed = self.activity != activity;
        self.activity = activity;
        if let Some(speed) = report
            .remove("fan_speed")
            .or_else(|| self.speed.is_none().then(|| json!(0)))
        {
            changed |= self.speed.as_ref() != Some(&speed);
            self.speed = Some(speed);
        }
        changed
    }
}
