//! `components/esphome/media_player.py` (Home Assistant 2026.6.1).
//!
//! HA has `ffmpeg` convert what it plays to a format the node lists. hars has
//! no `ffmpeg`, so the node is given the media's own URL, as HA does with
//! `bypass_proxy`.

use super::client::Command;
use super::entity::{Link, fix_f32};
use super::proto::{MediaPlayerCommand, MediaPlayerInfo, MediaPlayerState};
use crate::light::BoxFuture;
use crate::media_player::{MediaPlayer, MediaPlayerState as State, PlayMedia, feature};
use crate::own_url;
use ha_core::{Attributes, EntityId, Hass, ServiceError};
use parking_lot::Mutex;
use serde_json::json;
use std::sync::Arc;

/// `MediaPlayerCommand` in `api.proto`.
mod command {
    pub const PLAY: u32 = 0;
    pub const PAUSE: u32 = 1;
    pub const STOP: u32 = 2;
    pub const MUTE: u32 = 3;
    pub const UNMUTE: u32 = 4;
    pub const TURN_ON: u32 = 12;
    pub const TURN_OFF: u32 = 13;
}

/// Every feature `aioesphomeapi` knows; their bits are HA's.
const KNOWN: u32 = feature::PAUSE
    | feature::SEEK
    | feature::VOLUME_SET
    | feature::VOLUME_MUTE
    | feature::PREVIOUS_TRACK
    | feature::NEXT_TRACK
    | feature::TURN_ON
    | feature::TURN_OFF
    | feature::PLAY_MEDIA
    | feature::VOLUME_STEP
    | feature::SELECT_SOURCE
    | feature::STOP
    | feature::CLEAR_PLAYLIST
    | feature::PLAY
    | feature::SHUFFLE_SET
    | feature::SELECT_SOUND_MODE
    | feature::BROWSE_MEDIA
    | feature::REPEAT_SET
    | feature::GROUPING
    | feature::MEDIA_ANNOUNCE
    | feature::MEDIA_ENQUEUE
    | feature::SEARCH_MEDIA;

/// `feature_flags_compat`.
pub(super) fn features(info: &MediaPlayerInfo, api_version: (u32, u32)) -> u32 {
    if api_version >= (1, 11) {
        return info.feature_flags & KNOWN;
    }
    let mut flags = feature::PLAY_MEDIA
        | feature::BROWSE_MEDIA
        | feature::STOP
        | feature::VOLUME_SET
        | feature::VOLUME_MUTE
        | feature::MEDIA_ANNOUNCE;
    if info.supports_pause {
        flags |= feature::PAUSE | feature::PLAY;
    }
    flags
}

fn state_of(wire: u32) -> Option<(State, &'static str)> {
    Some(match wire {
        1 => (State::Idle, "idle"),
        2 => (State::Playing, "playing"),
        3 => (State::Paused, "paused"),
        5 => (State::Off, "off"),
        6 => (State::On, "on"),
        // `NONE` and `ANNOUNCING`. HA has no state for them and stops at
        // the message with an error; nodes report `PLAYING` to announce.
        _ => return None,
    })
}

pub(super) struct MediaPlayerHandle {
    pub entity_id: EntityId,
    friendly_name: String,
    icon: Option<String>,
    device_class: Option<String>,
    key: u32,
    device_id: u32,
    features: u32,
    hass: Hass,
    /// Where hars serves its files.
    local: own_url::Local,
    link: Arc<Link>,
    pub last: Mutex<Option<MediaPlayerState>>,
}

impl MediaPlayerHandle {
    pub fn new(
        entity_id: EntityId,
        friendly_name: String,
        icon: Option<String>,
        device_class: Option<String>,
        info: &MediaPlayerInfo,
        api_version: (u32, u32),
        (hass, local): (Hass, own_url::Local),
        link: Arc<Link>,
    ) -> Self {
        Self {
            entity_id,
            friendly_name,
            icon,
            device_class,
            key: info.key,
            device_id: info.device_id,
            features: features(info, api_version),
            hass,
            local,
            link,
            last: Mutex::new(None),
        }
    }

    pub fn write(&self) {
        let mut a = Attributes::new();
        if self.link.is_available() && self.features & feature::GROUPING != 0 {
            // `aioesphomeapi` knows no groups.
            a.insert("group_members".into(), json!(null));
        }
        let state = if !self.link.is_available() {
            "unavailable"
        } else if let Some(last) = &*self.last.lock() {
            let state = state_of(last.state);
            if !matches!(state, Some((State::Off, _))) {
                if last.volume.is_finite() {
                    a.insert("volume_level".into(), json!(fix_f32(last.volume)));
                }
                a.insert("is_volume_muted".into(), json!(last.muted));
            }
            state.map_or("unknown", |(_, name)| name)
        } else {
            "unknown"
        };
        a.insert(
            "device_class".into(),
            json!(self.device_class.as_deref().unwrap_or("speaker")),
        );
        if let Some(icon) = &self.icon {
            a.insert("icon".into(), json!(icon));
        }
        a.insert("friendly_name".into(), json!(self.friendly_name));
        a.insert("supported_features".into(), json!(self.features));
        self.hass.set_state(self.entity_id.clone(), state, a);
    }

    fn send<'a>(&self, command: MediaPlayerCommand) -> BoxFuture<'a> {
        let res = self.link.send(Command::MediaPlayer(MediaPlayerCommand {
            key: self.key,
            device_id: self.device_id,
            ..command
        }));
        Box::pin(async move { res })
    }

    fn command<'a>(&self, command: u32) -> BoxFuture<'a> {
        self.send(MediaPlayerCommand {
            command: Some(command),
            ..Default::default()
        })
    }

    /// The URL the node is to fetch.
    fn media_url(&self, media_id: &str) -> Result<String, ServiceError> {
        if media_id.starts_with("media-source://") {
            return Err(ServiceError::Failed(
                "hars has no media sources yet: give the media's URL".into(),
            ));
        }
        own_url::process(&self.hass, self.local, media_id)
    }
}

impl MediaPlayer for MediaPlayerHandle {
    fn entity_id(&self) -> &EntityId {
        &self.entity_id
    }

    fn available(&self) -> bool {
        self.link.is_available()
    }

    fn supported_features(&self) -> u32 {
        self.features
    }

    fn state(&self) -> Option<State> {
        let wire = self.last.lock().as_ref()?.state;
        state_of(wire).map(|(state, _)| state)
    }

    fn volume_info(&self) -> (Option<f64>, f64) {
        let level = self.last.lock().as_ref().map(|s| s.volume);
        (level.filter(|v| v.is_finite()).map(fix_f32), 0.1)
    }

    fn turn_on(&self) -> BoxFuture<'_> {
        self.command(command::TURN_ON)
    }

    fn turn_off(&self) -> BoxFuture<'_> {
        self.command(command::TURN_OFF)
    }

    fn set_volume_level(&self, volume: f64) -> BoxFuture<'_> {
        self.send(MediaPlayerCommand {
            volume: Some(volume as f32),
            ..Default::default()
        })
    }

    fn mute_volume(&self, mute: bool) -> BoxFuture<'_> {
        self.command(if mute { command::MUTE } else { command::UNMUTE })
    }

    fn media_play(&self) -> BoxFuture<'_> {
        self.command(command::PLAY)
    }

    fn media_pause(&self) -> BoxFuture<'_> {
        self.command(command::PAUSE)
    }

    fn media_stop(&self) -> BoxFuture<'_> {
        self.command(command::STOP)
    }

    fn play_media(&self, params: PlayMedia) -> BoxFuture<'_> {
        match self.media_url(&params.media_id) {
            Ok(url) => self.send(MediaPlayerCommand {
                media_url: Some(url),
                announcement: params.announce,
                ..Default::default()
            }),
            Err(e) => Box::pin(async { Err(e) }),
        }
    }
}
