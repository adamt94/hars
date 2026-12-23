//! What a Cast device says of itself: `CastStatus` (its app and volume) and
//! `MediaStatus` (what the app plays), as PyChromecast's receiver and media
//! controllers read them. Numbers and texts the entity shows are kept as
//! the JSON they came as, so an attribute is what HA's is (`0` and `0.0`).

use serde_json::{Map, Value, json};
use smol_str::SmolStr;

/// `IDLE_APP_ID`: the home screen.
pub const BACKDROP: &str = "E8C28D3C";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CastType {
    /// It has a screen.
    Cast,
    Audio,
    Group,
}

impl CastType {
    pub fn is_audio(self) -> bool {
        matches!(self, Self::Audio | Self::Group)
    }
}

/// `CastStatus`.
#[derive(Debug, Clone, PartialEq)]
pub struct CastStatus {
    pub active_input: Option<bool>,
    pub volume_level: Value,
    pub volume_muted: Value,
    pub volume_fixed: bool,
    pub app_id: Option<SmolStr>,
    pub app_name: Option<String>,
    pub namespaces: Vec<String>,
    pub session_id: Option<String>,
    pub transport_id: Option<String>,
}

fn text(map: &Value, key: &str) -> Option<String> {
    map.get(key).and_then(Value::as_str).map(str::to_owned)
}

impl CastStatus {
    /// `ReceiverController._parse_status`.
    pub fn parse(data: &Map<String, Value>) -> Self {
        let none = Value::Null;
        let status = data.get("status").unwrap_or(&none);
        let volume = status.get("volume").unwrap_or(&none);
        let app = status
            .get("applications")
            .and_then(|a| a.get(0))
            .unwrap_or(&none);
        Self {
            active_input: status.get("isActiveInput").and_then(Value::as_bool),
            volume_level: volume.get("level").cloned().unwrap_or(json!(1.0)),
            volume_muted: volume.get("muted").cloned().unwrap_or(json!(false)),
            volume_fixed: volume.get("controlType").and_then(Value::as_str) == Some("fixed"),
            app_id: app.get("appId").and_then(Value::as_str).map(SmolStr::new),
            app_name: text(app, "displayName"),
            namespaces: app
                .get("namespaces")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|n| text(n, "name"))
                .collect(),
            session_id: text(app, "sessionId"),
            transport_id: text(app, "transportId"),
        }
    }

    /// `Chromecast.is_idle`, for a device that has said how it is: nothing
    /// but the home screen runs, or the TV shows another input.
    pub fn is_idle(&self, cast_type: CastType, ignore_cec: bool) -> bool {
        matches!(self.app_id.as_deref(), None | Some(BACKDROP))
            || self.switched_away(cast_type, ignore_cec)
    }

    /// The TV shows another input, or is off.
    pub fn switched_away(&self, cast_type: CastType, ignore_cec: bool) -> bool {
        cast_type == CastType::Cast && !ignore_cec && self.active_input == Some(false)
    }
}

/// `CMD_SUPPORT_SEEK` and `CMD_SUPPORT_QUEUE_NEXT`.
const SEEK: u64 = 2;
const QUEUE_NEXT: u64 = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PlayerState {
    Playing,
    Buffering,
    Paused,
    Idle,
    #[default]
    Unknown,
    Other,
}

/// `MediaStatus`: what is played, updated with each message's part of it.
#[derive(Debug, Clone, PartialEq)]
pub struct MediaStatus {
    pub current_time: Value,
    pub content_id: Value,
    pub duration: Value,
    pub idle_reason: Option<String>,
    pub media_session_id: Value,
    pub player_state: PlayerState,
    commands: u64,
    metadata: Map<String, Value>,
}

impl Default for MediaStatus {
    fn default() -> Self {
        Self {
            current_time: json!(0.0),
            content_id: Value::Null,
            duration: Value::Null,
            idle_reason: None,
            media_session_id: Value::Null,
            player_state: PlayerState::Unknown,
            commands: 0,
            metadata: Map::new(),
        }
    }
}

impl MediaStatus {
    /// `MediaStatus.update`: a message has only what changed, but for the
    /// idle reason, which is gone when it isn't sent.
    pub fn update(&mut self, data: &Map<String, Value>) {
        let Some(status) = data.get("status").and_then(|s| s.get(0)) else {
            return;
        };
        let filled = |media: Option<&Value>| {
            media
                .and_then(Value::as_object)
                .filter(|m| !m.is_empty())
                .cloned()
        };
        let media = filled(status.get("media"))
            .or_else(|| filled(status.get("extendedStatus").and_then(|e| e.get("media"))))
            .unwrap_or_default();
        let take = |field: &mut Value, new: Option<&Value>| {
            if let Some(new) = new {
                *field = new.clone();
            }
        };
        take(&mut self.current_time, status.get("currentTime"));
        take(&mut self.content_id, media.get("contentId"));
        take(&mut self.duration, media.get("duration"));
        take(&mut self.media_session_id, status.get("mediaSessionId"));
        self.idle_reason = text(status, "idleReason");
        if let Some(state) = status.get("playerState") {
            self.player_state = match state.as_str() {
                Some("PLAYING") => PlayerState::Playing,
                Some("BUFFERING") => PlayerState::Buffering,
                Some("PAUSED") => PlayerState::Paused,
                Some("IDLE") => PlayerState::Idle,
                Some("UNKNOWN") => PlayerState::Unknown,
                _ => PlayerState::Other,
            };
        }
        if let Some(commands) = status.get("supportedMediaCommands") {
            self.commands = commands.as_u64().unwrap_or_default();
        }
        if let Some(metadata) = media.get("metadata") {
            self.metadata = metadata.as_object().cloned().unwrap_or_default();
        }
    }

    pub fn is_unknown(&self) -> bool {
        self.player_state == PlayerState::Unknown
    }

    pub fn supports_seek(&self) -> bool {
        self.commands & SEEK != 0
    }

    pub fn supports_queue_next(&self) -> bool {
        self.commands & QUEUE_NEXT != 0
    }

    pub fn metadata(&self, key: &str) -> Option<&Value> {
        self.metadata.get(key).filter(|v| !v.is_null())
    }

    /// The first image's URL.
    pub fn image(&self) -> Option<&str> {
        self.metadata
            .get("images")
            .and_then(|i| i.get(0))
            .and_then(|i| i.get("url"))
            .and_then(Value::as_str)
            .filter(|url| !url.is_empty())
    }
}
