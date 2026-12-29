//! Media players (`type_media_players.py`), televisions and receivers, and
//! remotes with activities (`type_remotes.py`).

use super::about::clean;
use super::kinds::{Act, Config, Desk, Thing, features, truthy};
use crate::hap::served::{Accessory, At, Num, Numbers};
use ha_core::{EventKind, State};
use serde_json::{Value, json};

/// `MAXIMUM_SOURCES`.
const MOST: usize = 90;

const PAUSE: u64 = 1;
const VOLUME_SET: u64 = 4;
const VOLUME_MUTE: u64 = 8;
const TURN_ON: u64 = 128;
const TURN_OFF: u64 = 256;
const VOLUME_STEP: u64 = 1024;
const SELECT_SOURCE: u64 = 2048;
const STOP: u64 = 4096;
const PLAY: u64 = 16384;
/// Of a remote.
const ACTIVITY: u64 = 4;

/// `MEDIA_PLAYER_OFF_STATES`, the other way round.
fn is_on(state: &str) -> bool {
    !matches!(state, "off" | "unknown" | "standby" | "None")
}

fn muted(state: &State) -> bool {
    state.attributes.get("is_volume_muted").is_some_and(truthy)
}

/// What a player's switches do: the option's name and Apple's.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Does {
    Power,
    PlayPause,
    PlayStop,
    Mute,
}

const ALL: [(Does, &str, &str, u64); 4] = [
    (Does::Power, "on_off", "Power", TURN_ON | TURN_OFF),
    (Does::PlayPause, "play_pause", "Play-Pause", PLAY | PAUSE),
    (Does::PlayStop, "play_stop", "Play-Stop", PLAY | STOP),
    (Does::Mute, "toggle_mute", "Mute", VOLUME_MUTE),
];

/// The names in `feature_list`: Home Assistant keeps them as the keys of an
/// object.
fn listed(config: &Config) -> Option<Vec<&str>> {
    match config.get("feature_list")? {
        Value::Object(all) => Some(all.keys().map(String::as_str).collect()),
        Value::Array(all) => Some(all.iter().filter_map(Value::as_str).collect()),
        _ => Some(Vec::new()),
    }
}

/// `validate_media_player_features`.
pub(super) fn plays(state: &State, config: &Config) -> bool {
    let can = |feature: &str| {
        let known = ALL.iter().find(|(_, name, ..)| *name == feature);
        known.is_some_and(|(.., of)| features(state) & of != 0)
    };
    let fine = ALL.iter().any(|(_, name, ..)| can(name))
        && listed(config).unwrap_or_default().into_iter().all(can);
    if !fine {
        tracing::error!(
            "{} does not support the media_player features",
            state.entity_id
        );
    }
    fine
}

pub(super) struct Player(Vec<(Does, At)>);

impl Player {
    pub fn new(
        desk: &mut Desk<'_>,
        numbers: &mut dyn Numbers,
        state: &State,
        config: &Config,
    ) -> Self {
        let listed = listed(config);
        let a = &mut *desk.accessory;
        let mut switches = Vec::new();
        for (does, option, name, of) in ALL {
            let there = match &listed {
                Some(listed) => listed.contains(&option),
                None => features(state) & of != 0,
            };
            if there {
                let service = a.add(numbers, "Switch", option, &["ConfiguredName", "Name"]);
                let whole = clean(&format!("{} {name}", a.name));
                a.init(a.find(service, "Name"), whole);
                a.init(a.find(service, "ConfiguredName"), name);
                switches.push((does, a.find(service, "On")));
            }
        }
        Self(switches)
    }
}

impl Thing for Player {
    fn update(&mut self, desk: &mut Desk<'_>, state: &State) {
        for (does, at) in &self.0 {
            let on = match does {
                Does::Power => is_on(&state.state),
                Does::PlayPause | Does::PlayStop => state.state == "playing",
                Does::Mute => muted(state),
            };
            desk.accessory.set(*at, on);
        }
    }

    fn written(&mut self, desk: &mut Desk<'_>, at: At, value: &Value) {
        let Some((does, _)) = self.0.iter().find(|(_, there)| *there == at) else {
            return;
        };
        let on = truthy(value);
        let service = match does {
            Does::Power if on => "turn_on",
            Does::Power => "turn_off",
            Does::PlayPause | Does::PlayStop if on => "media_play",
            Does::PlayPause => "media_pause",
            Does::PlayStop => "media_stop",
            Does::Mute => return mute(desk, value),
        };
        desk.act("media_player", service);
    }
}

fn mute(desk: &mut Desk<'_>, value: &Value) {
    let data = json!({"entity_id": desk.entity, "is_volume_muted": value});
    desk.call("media_player", "volume_mute", data, Value::Null);
}

/// `REMOTE_KEYS`.
fn key(value: &Value) -> Option<&'static str> {
    Some(match value.as_i64()? {
        0 => "rewind",
        1 => "fast_forward",
        2 => "next_track",
        3 => "previous_track",
        4 => "arrow_up",
        5 => "arrow_down",
        6 => "arrow_left",
        7 => "arrow_right",
        8 => "select",
        9 => "back",
        10 => "exit",
        11 => "play_pause",
        15 => "information",
        _ => return None,
    })
}

struct Speaker {
    mute: At,
    step: At,
    volume: Option<At>,
}

/// A television, a receiver or a remote with activities.
pub(super) struct Television {
    active: At,
    key: At,
    input: At,
    /// It is a media player, not a remote.
    player: bool,
    /// It could play and pause when the accessory was made.
    plays: bool,
    /// The inputs it is shown with, by the names Apple Home gets.
    sources: Vec<String>,
    /// The list of its inputs that `names` is of.
    list: Vec<Value>,
    /// The inputs it had last, and what each is called in the house.
    names: Vec<(String, String)>,
    speaker: Option<Speaker>,
}

impl Television {
    pub fn new(desk: &mut Desk<'_>, numbers: &mut dyn Numbers, state: &State) -> Self {
        let player = state.entity_id.domain() == "media_player";
        let has = |feature| features(state) & feature != 0;
        let a = &mut *desk.accessory;
        let service = a.add(numbers, "Television", "", &["RemoteKey"]);
        a.lead(service);
        let mut this = Self {
            active: a.find(service, "Active"),
            key: a.find(service, "RemoteKey"),
            input: a.find(service, "ActiveIdentifier"),
            player,
            plays: player && has(PLAY | PAUSE),
            list: Vec::new(),
            sources: Vec::new(),
            names: Vec::new(),
            speaker: None,
        };
        if has(if player { SELECT_SOURCE } else { ACTIVITY }) {
            this.look(state);
            let names = this.names.iter().map(|(name, _)| name.clone());
            this.sources = names.take(MOST).collect();
            if this.names.len() > MOST {
                tracing::warn!(
                    "{}: Reached maximum number of sources ({MOST})",
                    state.entity_id
                );
            }
        }
        a.init(a.find(service, "ConfiguredName"), a.name.clone());
        a.init(a.find(service, "SleepDiscoveryMode"), true);
        for (index, source) in this.sources.iter().enumerate() {
            let input = a.add(numbers, "InputSource", source, &["Identifier", "Name"]);
            a.link(service, input);
            let hdmi = source.to_lowercase().contains("hdmi");
            let mut init = |name, value: Value| a.init(a.find(input, name), value);
            init("ConfiguredName", source.as_str().into());
            init("Name", source.as_str().into());
            init("Identifier", index.into());
            init("IsConfigured", true.into());
            init("InputSourceType", if hdmi { 3 } else { 0 }.into());
        }
        if player && has(VOLUME_MUTE | VOLUME_STEP) {
            this.speaker = Some(Speaker::new(a, numbers, service, has(VOLUME_SET)));
        }
        this
    }

    /// `_get_mapped_sources`.
    fn look(&mut self, state: &State) {
        let key = match self.player {
            true => "source_list",
            false => "activity_list",
        };
        let all = state.attributes.get(key).and_then(Value::as_array);
        let all = all.map(Vec::as_slice).unwrap_or_default();
        if all.is_empty() || self.list == all {
            return;
        }
        self.list = all.to_vec();
        self.names.clear();
        for source in all.iter().filter_map(Value::as_str) {
            let name = clean(source);
            match self.names.iter_mut().find(|(there, _)| *there == name) {
                Some((_, last)) => source.clone_into(last),
                None => self.names.push((name, source.to_owned())),
            }
        }
    }

    /// `_async_update_input_state`.
    fn show_input(&mut self, a: &mut Accessory, state: &State) {
        if self.sources.is_empty() {
            return;
        }
        let key = match self.player {
            true => "source",
            false => "current_activity",
        };
        let source = state.attributes.get(key).and_then(Value::as_str);
        let source = source.map_or_else(|| "None".to_owned(), clean);
        if let Some(index) = self.sources.iter().position(|s| *s == source) {
            a.set(self.input, index);
            return;
        }
        self.look(state);
        // One that it has now, but wasn't made with, isn't shown.
        let there = self.names.iter().position(|(name, _)| *name == source);
        if there.is_none_or(|index| index >= MOST) {
            a.set(self.input, 0);
        }
    }

    /// `set_remote_key`.
    fn press(&self, desk: &mut Desk<'_>, value: &Value) {
        let Some(key) = key(value) else {
            tracing::warn!("{}: Unhandled key press for {value}", desk.entity);
            return;
        };
        if key == "play_pause" && self.plays {
            let Some(state) = desk.hass.states().get(desk.entity) else {
                desk.failed = true;
                return;
            };
            let service = match state.state.as_str() {
                "playing" => "media_pause",
                "paused" => "media_play",
                _ => "media_play_pause",
            };
            desk.act("media_player", service);
            return;
        }
        // For automations.
        let pressed = EventKind::Custom {
            name: "homekit_tv_remote_key_pressed".into(),
            data: json!({"key_name": key, "entity_id": desk.entity}),
        };
        desk.calls.push(Act::Fire(pressed));
    }
}

impl Speaker {
    fn new(a: &mut Accessory, numbers: &mut dyn Numbers, to: u16, sets: bool) -> Self {
        let mut more = vec!["Name", "Active", "VolumeControlType", "VolumeSelector"];
        if sets {
            more.push("Volume");
        }
        let service = a.add(numbers, "TelevisionSpeaker", "", &more);
        a.link(to, service);
        a.init(a.find(service, "Name"), format!("{} Volume", a.name));
        a.init(a.find(service, "Active"), 1);
        a.init(
            a.find(service, "VolumeControlType"),
            if sets { 1 } else { 2 },
        );
        Self {
            mute: a.find(service, "Mute"),
            step: a.find(service, "VolumeSelector"),
            volume: sets.then(|| a.find(service, "Volume")),
        }
    }
}

impl Thing for Television {
    fn update(&mut self, desk: &mut Desk<'_>, state: &State) {
        let a = &mut *desk.accessory;
        let on = match self.player {
            true => is_on(&state.state),
            false => state.state == "on",
        };
        a.set(self.active, i64::from(on));
        if let Some(speaker) = &self.speaker {
            a.set(speaker.mute, muted(state));
        }
        self.show_input(a, state);
    }

    fn written(&mut self, desk: &mut Desk<'_>, at: At, value: &Value) {
        let domain = if self.player {
            "media_player"
        } else {
            "remote"
        };
        if at == self.active {
            let on = truthy(value);
            desk.act(domain, if on { "turn_on" } else { "turn_off" });
        } else if at == self.key {
            self.press(desk, value);
        } else if at == self.input {
            let index = Num::of(value).map_or(0.0, Num::float) as usize;
            let source = self.sources.get(index);
            let name = source.and_then(|s| self.names.iter().find(|(name, _)| name == s));
            let Some((_, name)) = name else { return };
            let (service, key) = match self.player {
                true => ("select_source", "source"),
                false => ("turn_on", "activity"),
            };
            let data = json!({"entity_id": desk.entity, key: name});
            desk.call(domain, service, data, Value::Null);
        } else if let Some(speaker) = &self.speaker {
            if at == speaker.mute {
                mute(desk, value);
            } else if at == speaker.step {
                let down = truthy(value);
                desk.act(domain, if down { "volume_down" } else { "volume_up" });
            } else if Some(at) == speaker.volume {
                let data = json!({"entity_id": desk.entity, "volume_level": value});
                desk.call(domain, "volume_set", data, Value::Null);
            }
        }
    }

    fn reshapes(&self) -> &'static [&'static str] {
        match self.player {
            true => &["source_list"],
            false => &["activity_list"],
        }
    }
}
