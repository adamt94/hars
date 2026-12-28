//! `CastMediaPlayerEntity`: a device's state and attributes, and the
//! `media_player` services.

use super::hub::{Cast, Hub};
use super::playlist;
use super::session::{Command, MEDIA_RECEIVER, of_type};
use super::status::PlayerState;
use super::uuid::Uuid;
use super::{DOMAIN, play};
use crate::light::BoxFuture;
use crate::media_player::{MediaPlayer, MediaPlayerState, PlayMedia, feature};
use crate::own_url;
use ha_core::{EntityId, Hass, ServiceError};
use ha_registry::Registries;
use serde_json::{Map, Value, json};
use std::sync::Arc;

/// `CAST_APP_ID_HOMEASSISTANT_LOVELACE`: it loops media to stay on, which
/// isn't shown.
const LOVELACE: &str = "A078F6B0";
/// `APP_IDS_UNRELIABLE_MEDIA_INFO`.
const UNRELIABLE: &str = "Netflix";
const SPLASH: &str = "https://www.home-assistant.io/images/cast/splash.png";

/// The entity's id, friendly name and icon, as the registry has them.
#[derive(Debug, PartialEq)]
pub(super) struct Ident {
    pub entity_id: EntityId,
    friendly: String,
    icon: Option<String>,
}

impl Ident {
    /// `None` if the entity is disabled.
    pub fn read(hass: &Hass, registries: &Registries, uuid: Uuid, name: &str) -> Option<Self> {
        let names = crate::naming::Names::new(hass, registries, DOMAIN);
        let (entity_id, friendly) =
            names.entity("media_player", &uuid.to_string(), &uuid.hex(), name, None)?;
        let icon = Self::row(registries, uuid).and_then(|row| row.icon.clone());
        Some(Self {
            entity_id,
            friendly,
            icon,
        })
    }

    fn row(registries: &Registries, uuid: Uuid) -> Option<&Arc<ha_registry::Entity>> {
        let unique_id = uuid.to_string();
        registries.entities.iter().find(|e| {
            e.platform == DOMAIN
                && e.unique_id.as_ref().and_then(Value::as_str) == Some(unique_id.as_str())
        })
    }

    pub fn has_row(registries: &Registries, uuid: Uuid) -> bool {
        Self::row(registries, uuid).is_some()
    }
}

impl Cast {
    fn app_id(&self) -> Option<&str> {
        self.now.as_ref()?.app_id.as_deref()
    }

    /// `state`.
    pub fn state(&self) -> Option<MediaPlayerState> {
        let status = self.status.as_ref()?;
        if status.switched_away(self.cast_type, self.ignore_cec) {
            return Some(MediaPlayerState::Off);
        }
        let app_id = self.app_id();
        if app_id == Some(LOVELACE) {
            return Some(MediaPlayerState::Playing);
        }
        Some(match self.playing().0.player_state {
            PlayerState::Playing => MediaPlayerState::Playing,
            PlayerState::Buffering => MediaPlayerState::Buffering,
            PlayerState::Paused => MediaPlayerState::Paused,
            PlayerState::Idle => MediaPlayerState::Idle,
            _ if app_id == Some(UNRELIABLE) => MediaPlayerState::Playing,
            _ if matches!(app_id, None | Some(super::status::BACKDROP)) => MediaPlayerState::Off,
            _ => MediaPlayerState::Idle,
        })
    }

    /// `supported_features`.
    pub fn supported_features(&self) -> u32 {
        use feature::*;
        let mut features = PLAY_MEDIA | TURN_OFF | TURN_ON;
        if self.status.as_ref().is_some_and(|s| !s.volume_fixed) {
            features |= VOLUME_MUTE | VOLUME_SET;
        }
        if self.app_id() != Some(LOVELACE) {
            let media = self.playing().0;
            features |= PAUSE | PLAY | STOP;
            if media.supports_queue_next() {
                features |= PREVIOUS_TRACK | NEXT_TRACK;
            }
            if media.supports_seek() {
                features |= SEEK;
            }
        }
        features
    }

    /// The state and attributes HA writes.
    pub fn shown(&self, ident: &Ident, features: u32) -> (&'static str, Map<String, Value>) {
        let mut a = Map::new();
        let state = self.state();
        let shown = match state {
            _ if !self.available => "unavailable",
            None => "unknown",
            Some(MediaPlayerState::Off) => "off",
            Some(MediaPlayerState::Playing) => "playing",
            Some(MediaPlayerState::Paused) => "paused",
            Some(MediaPlayerState::Buffering) => "buffering",
            Some(_) => "idle",
        };
        if self.available && state != Some(MediaPlayerState::Off) {
            self.playing_attributes(&mut a);
        }
        if self.cast_type.is_audio() {
            a.insert("device_class".into(), json!("speaker"));
        }
        if let Some(icon) = &ident.icon {
            a.insert("icon".into(), json!(icon));
        }
        a.insert("friendly_name".into(), json!(ident.friendly));
        a.insert("supported_features".into(), json!(features));
        (shown, a)
    }

    /// `MediaPlayerEntity.state_attributes`, when it is on.
    fn playing_attributes(&self, a: &mut Map<String, Value>) {
        let mut put = |key: &str, value: Value| {
            if !value.is_null() {
                a.insert(key.to_owned(), value);
            }
        };
        if let Some(status) = &self.status {
            put("volume_level", status.volume_level.clone());
            put("is_volume_muted", status.volume_muted.clone());
        }
        let (media, received, _) = self.playing();
        if self.app_id() != Some(LOVELACE) {
            put("media_content_id", media.content_id.clone());
            let kind = match media.metadata("metadataType").and_then(Value::as_u64) {
                Some(1) => "movie",
                Some(2) => "tvshow",
                Some(3) => "music",
                _ if self.cast_type.is_audio() => "music",
                _ => "video",
            };
            put("media_content_type", json!(kind));
            put("media_duration", media.duration.clone());
            if matches!(
                media.player_state,
                PlayerState::Playing
                    | PlayerState::Buffering
                    | PlayerState::Paused
                    | PlayerState::Idle
            ) {
                put("media_position", media.current_time.clone());
            }
            put("media_position_updated_at", json!(received));
        }
        for (key, name) in [
            ("media_title", "title"),
            ("media_artist", "artist"),
            ("media_album_name", "albumName"),
            ("media_album_artist", "albumArtist"),
            ("media_track", "track"),
            ("media_series_title", "seriesTitle"),
            ("media_season", "season"),
            ("media_episode", "episode"),
        ] {
            put(key, media.metadata(name).cloned().unwrap_or_default());
        }
        if let Some(now) = &self.now {
            put("app_id", json!(now.app_id));
            put("app_name", json!(now.app_name));
        }
        // HA's own copy of the picture is at `/api/media_player_proxy`,
        // which `hars` doesn't have: the frontend takes the other then.
        a.insert("entity_picture_local".into(), Value::Null);
        if let Some(image) = media.image() {
            a.insert("entity_picture".into(), json!(image));
        }
    }
}

/// A device's entity, for the services.
pub(super) struct Player {
    hub: Arc<Hub>,
    uuid: Uuid,
    entity_id: EntityId,
}

/// Seconds a command is given, and `quick_play`.
const COMMAND: u32 = 10;
const QUICK_PLAY: u32 = 30;

impl Player {
    pub fn new(hub: Arc<Hub>, uuid: Uuid, entity_id: EntityId) -> Self {
        Self {
            hub,
            uuid,
            entity_id,
        }
    }

    async fn send(
        &self,
        command: Command,
        method: &str,
        request: &str,
    ) -> Result<(), ServiceError> {
        self.hub
            .send(self.uuid, command, method, request, COMMAND)
            .await
    }

    /// A media command, to whichever device plays what this one shows.
    fn media<'a>(
        &'a self,
        method: &'static str,
        request: impl Into<String>,
        kind: &'static str,
        extra: Option<Value>,
    ) -> BoxFuture<'a> {
        let request = request.into();
        Box::pin(async move {
            let mut message = of_type(kind);
            if let Some(Value::Object(extra)) = extra {
                message.extend(extra);
            }
            let uuid = self.hub.with(self.uuid, |cast| cast.playing().2);
            self.hub
                .send(
                    uuid.unwrap_or(self.uuid),
                    Command::Media(message),
                    method,
                    &request,
                    COMMAND,
                )
                .await
        })
    }

    async fn quick_play(&self, app: &str, data: Map<String, Value>) -> Result<(), ServiceError> {
        let (play, request) = play::quick_play(app, data)?;
        let command = Command::Play(Box::new(play));
        self.hub
            .send(self.uuid, command, "_quick_play", &request, QUICK_PLAY)
            .await
    }

    async fn start_app(&self, app_id: &str) -> Result<(), ServiceError> {
        let request = format!("start app {app_id}");
        self.send(Command::Start(app_id.to_owned()), "_start_app", &request)
            .await
    }

    /// `play_media` with content type `cast`: the content id is JSON for an
    /// app.
    async fn play_app(&self, params: PlayMedia) -> Result<(), ServiceError> {
        let mut data = parse_app_data(&params.media_id)?;
        if let Some(metadata) = params.extra.get("metadata")
            && crate::flow::py_bool(metadata)
        {
            data.insert("metadata".into(), metadata.clone());
        }
        // Only an app to start, "generally for UX".
        if let Some(app_id) = data.remove("app_id") {
            let app_id = app_id
                .as_str()
                .map_or_else(|| app_id.to_string(), str::to_owned);
            self.start_app(&app_id).await?;
            if !data.is_empty() {
                let keys: Vec<&str> = data.keys().map(String::as_str).collect();
                tracing::warn!(
                    "Extra keys {} were ignored. Please use app_name to cast media",
                    keys.join(", ")
                );
            }
            return Ok(());
        }
        let app = data
            .remove("app_name")
            .ok_or_else(|| ServiceError::Unknown("'app_name'".into()))?;
        let app = app.as_str().map_or_else(|| app.to_string(), str::to_owned);
        self.quick_play(&app, data).await
    }

    /// `async_play_media`.
    async fn play(&self, params: PlayMedia) -> Result<(), ServiceError> {
        if params.media_id.starts_with("media-source://") {
            return Err(ServiceError::Failed(
                "hars has no media sources yet: give the media's URL".into(),
            ));
        }
        if params.media_type == DOMAIN {
            return self.play_app(params).await;
        }
        let (hass, local) = (self.hub.hass(), self.hub.at.local);
        let mut media_id = own_url::process(hass, local, &params.media_id)?;
        let mut data = Map::new();
        data.insert("media_type".into(), json!(params.media_type));
        data.extend(params.extra);
        if let Some(path) = own_url::own_path(hass, local, &media_id) {
            if path.starts_with("/api/hls/") {
                data.insert("stream_type".into(), json!("LIVE"));
                data.insert(
                    "media_info".into(),
                    json!({"hlsVideoSegmentFormat": "fmp4"}),
                );
            }
        } else if [".m3u", ".m3u8", ".pls"]
            .iter()
            .any(|end| media_id.ends_with(end))
        {
            match playlist::fetch(&media_id, self.hub.at.stand_ins).await {
                Ok(item) => {
                    if let Some(title) = item.title.filter(|t| !t.is_empty()) {
                        data.insert("metadata".into(), json!({ "title": title }));
                    }
                    media_id = item.url;
                }
                Err(playlist::Error::Supported) => {}
                // The device is given the playlist itself then.
                Err(playlist::Error::Bad(why)) => {
                    tracing::warn!(
                        "[{}] Failed to parse playlist {media_id}: {why}",
                        self.entity_id
                    );
                }
            }
        }
        data.entry("media_id").or_insert_with(|| json!(media_id));
        self.quick_play(play::DEFAULT, data).await
    }
}

/// `json.loads(media_id)`.
fn parse_app_data(text: &str) -> Result<Map<String, Value>, ServiceError> {
    serde_json::from_str(text).map_err(|e| {
        tracing::error!("Invalid JSON in media_content_id");
        ServiceError::Unknown(match text.trim_start().starts_with(['{', '[']) {
            // Python's message for the usual mistake: no JSON at all.
            false => "Expecting value: line 1 column 1 (char 0)".into(),
            true => format!("Invalid JSON in media_content_id: {e}"),
        })
    })
}

impl MediaPlayer for Player {
    fn entity_id(&self) -> &EntityId {
        &self.entity_id
    }

    fn available(&self) -> bool {
        self.hub.with(self.uuid, |c| c.available) == Some(true)
    }

    fn supported_features(&self) -> u32 {
        self.hub
            .with(self.uuid, Cast::supported_features)
            .unwrap_or_default()
    }

    fn state(&self) -> Option<MediaPlayerState> {
        self.hub.with(self.uuid, Cast::state).flatten()
    }

    fn volume_info(&self) -> (Option<f64>, f64) {
        let level = self.hub.with(self.uuid, |cast| {
            cast.status.as_ref().and_then(|s| s.volume_level.as_f64())
        });
        (level.flatten(), 0.1)
    }

    /// `turn_on`: a device is on when an app runs.
    fn turn_on(&self) -> BoxFuture<'_> {
        Box::pin(async {
            let now = self.hub.with(self.uuid, |cast| {
                let now = cast.now.as_ref();
                let idle = now.is_none_or(|s| s.is_idle(cast.cast_type, cast.ignore_cec));
                let app = now.is_some_and(|s| s.app_id.is_some());
                (idle, app, cast.cast_type.is_audio())
            });
            let Some((true, app, audio)) = now else {
                return Ok(());
            };
            if app {
                self.send(Command::Quit, "_quit_app", "quit app").await?;
            }
            if audio {
                return self.start_app(MEDIA_RECEIVER).await;
            }
            let splash = [
                ("media_id".to_owned(), json!(SPLASH)),
                ("media_type".to_owned(), json!("image/png")),
            ];
            self.quick_play(play::DEFAULT, Map::from_iter(splash)).await
        })
    }

    fn turn_off(&self) -> BoxFuture<'_> {
        Box::pin(self.send(Command::Quit, "turn_off", "quit app"))
    }

    fn set_volume_level(&self, volume: f64) -> BoxFuture<'_> {
        // `min(max(0, volume), 1)`, whose `0` is an integer.
        let level = match volume.clamp(0.0, 1.0) {
            0.0 => json!(0),
            level => json!(level),
        };
        let command = Command::Volume(json!({ "level": level }));
        Box::pin(self.send(command, "set_volume_level", "set volume"))
    }

    fn mute_volume(&self, mute: bool) -> BoxFuture<'_> {
        let command = Command::Volume(json!({ "muted": mute }));
        Box::pin(self.send(command, "mute_volume", "mute volume"))
    }

    fn media_play(&self) -> BoxFuture<'_> {
        self.media("media_play", "play", "PLAY", None)
    }

    fn media_pause(&self) -> BoxFuture<'_> {
        self.media("media_pause", "pause", "PAUSE", None)
    }

    fn media_stop(&self) -> BoxFuture<'_> {
        self.media("media_stop", "stop", "STOP", None)
    }

    fn media_next_track(&self) -> BoxFuture<'_> {
        let jump = Some(json!({"jump": 1}));
        self.media("media_next_track", "queue next", "QUEUE_UPDATE", jump)
    }

    fn media_previous_track(&self) -> BoxFuture<'_> {
        let jump = Some(json!({"jump": -1}));
        self.media("media_previous_track", "queue prev", "QUEUE_UPDATE", jump)
    }

    fn media_seek(&self, position: f64) -> BoxFuture<'_> {
        let request = format!("seek {}", ha_core::py::repr_float(position));
        let to = json!({"currentTime": position, "resumeState": "PLAYBACK_START"});
        self.media("media_seek", request, "SEEK", Some(to))
    }

    fn play_media(&self, params: PlayMedia) -> BoxFuture<'_> {
        Box::pin(self.play(params))
    }
}
