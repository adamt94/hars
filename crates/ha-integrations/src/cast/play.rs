//! `quick_play`: what PyChromecast sends to play something with one of the
//! apps it knows, from the arguments a `play_media` call gives.

use super::session::{MEDIA_RECEIVER, NS_MEDIA, Play, of_type};
use crate::flow::py_bool;
use ha_core::ServiceError;
use serde_json::{Map, Value, json};

const SUPLA: &str = "urn:x-cast:fi.ruutu.chromecast";

/// The app HA plays a URL with.
pub const DEFAULT: &str = "default_media_receiver";

/// The apps whose message is the media receiver's, by HA's name for them.
const MEDIA_APPS: &[(&str, &str)] = &[
    ("bubbleupnp", "3927FA74"),
    (DEFAULT, MEDIA_RECEIVER),
    ("homeassistant_media", "B45F4572"),
    ("nrkradio", "A49874B1"),
    ("nrktv", "3AEDF8D1"),
    ("shaka", "07AEE832"),
];

/// The arguments of a call, each taken once.
struct Args(Map<String, Value>);

impl Args {
    fn take(&mut self, key: &str) -> Option<Value> {
        self.0.remove(key)
    }

    fn or(&mut self, key: &str, default: impl Into<Value>) -> Value {
        self.take(key).unwrap_or_else(|| default.into())
    }

    /// A value Python takes as true.
    fn truthy(&mut self, key: &str) -> Option<Value> {
        self.take(key).filter(py_bool)
    }

    fn dict(&mut self, key: &str) -> Option<Map<String, Value>> {
        match self.take(key) {
            Some(Value::Object(map)) => Some(map),
            _ => None,
        }
    }

    /// Python's error for an argument the method doesn't have.
    fn done(self, method: &str) -> Result<(), ServiceError> {
        match self.0.keys().next() {
            None => Ok(()),
            Some(key) => Err(ServiceError::Unknown(format!(
                "{method}() got an unexpected keyword argument '{key}'"
            ))),
        }
    }
}

/// A value in an f-string.
fn shown(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// `quick_play(cast, app_name, data)`: the message, and the request's name
/// for its errors.
pub fn quick_play(name: &str, data: Map<String, Value>) -> Result<(Play, String), ServiceError> {
    let mut args = Args(data);
    let media_app = |app_id| Play {
        app_id,
        namespace: NS_MEDIA,
        message: Map::new(),
        enqueue: false,
        answered: true,
    };
    let (mut play, class) = match name {
        "bbciplayer" => (media_app("5E81F6DB"), "BbcIplayerController"),
        "bbcsounds" => (media_app("D350F6A9"), "BbcSoundsController"),
        "supla" => (
            Play {
                namespace: SUPLA,
                answered: false,
                ..media_app("A41B766D")
            },
            "SuplaController",
        ),
        "yleareena" => (media_app("A9BCCB7C"), "YleAreenaController"),
        "youtube" => {
            return Err(ServiceError::Failed(
                "hars can't play with the youtube app yet".into(),
            ));
        }
        _ => match MEDIA_APPS.iter().find(|(app, _)| *app == name) {
            Some((_, app_id)) => (media_app(app_id), "BaseMediaPlayer"),
            None => {
                return Err(ServiceError::translated(
                    super::DOMAIN,
                    "app_not_supported",
                    Some(Map::from_iter([("app_name".to_owned(), json!(name))])),
                    format!("App {name} is not supported"),
                ));
            }
        },
    };
    let media_id = args.take("media_id").ok_or_else(|| {
        ServiceError::Unknown(format!(
            "{class}.quick_play() missing 1 required keyword-only argument: 'media_id'"
        ))
    })?;
    let id = shown(&media_id);
    let request = match name {
        "supla" => {
            let is_live = args.or("is_live", false);
            args.done("SuplaController.play_media")?;
            play.message = match json!({
                "type": "load", "mediaId": media_id, "currentTime": 0, "isLive": is_live,
                "isAtLiveMoment": false, "bookToken": "", "sample": true, "fw_site": "Supla",
                "Sanoma_adkv": "", "prerollAdsPlayed": true, "supla": true,
                "nextInSequenceList": 0, "playbackRate": 1, "env": "prod",
            }) {
                Value::Object(message) => message,
                _ => Map::new(),
            };
            format!("supla quick play {id}")
        }
        "yleareena" => {
            play.message = of_type("LOAD");
            let media = json!({
                "streamType": args.or("stream_type", "BUFFERED"),
                "customData": {
                    "mediaInfo": {"entryId": media_id},
                    "audioLanguage": args.or("audio_lang", ""),
                    "textLanguage": args.or("text_lang", "off"),
                },
            });
            let message = &mut play.message;
            message.insert("media".into(), media);
            message.insert("currentTime".into(), args.or("current_time", 0));
            message.insert("autoplay".into(), args.or("autoplay", true));
            message.insert("customData".into(), json!({}));
            message.insert(
                "textTrackStyle".into(),
                json!({"foregroundColor": "#FFFFFFFF", "backgroundColor": "#000000FF",
                       "fontScale": 1, "fontFamily": "sans-serif"}),
            );
            args.done("YleAreenaController.play_areena_media")?;
            format!("yleareena quick play {id}")
        }
        _ => {
            if class != "BaseMediaPlayer" {
                bbc(&mut args, name == "bbciplayer")?;
            }
            media_message(&mut play, args, media_id)?;
            format!("quick play {id}")
        }
    };
    Ok((play, request))
}

/// `BbcSoundsController.quick_play` and `BbcIplayerController.quick_play`:
/// the arguments they give the media player's.
fn bbc(args: &mut Args, iplayer: bool) -> Result<(), ServiceError> {
    let is_live = args.take("is_live").is_some_and(|v| py_bool(&v));
    let mut metadata = args.dict("metadata").unwrap_or_else(|| {
        Map::from_iter([
            ("metadataType".to_owned(), json!(0)),
            ("title".to_owned(), json!("")),
        ])
    });
    let mut given = vec![
        ("media_type", Value::Null),
        (
            "stream_type",
            json!(if is_live { "LIVE" } else { "BUFFERED" }),
        ),
    ];
    if iplayer {
        let subtitle = metadata.remove("subtitle").unwrap_or_else(|| json!(""));
        given.push((
            "media_info",
            json!({"customData": {"secondary_title": subtitle}}),
        ));
    }
    given.push(("metadata", Value::Object(metadata)));
    for (key, value) in given {
        if args.0.insert(key.to_owned(), value).is_some() {
            return Err(ServiceError::Unknown(format!(
                "BaseMediaPlayer.quick_play() got multiple values for keyword argument '{key}'"
            )));
        }
    }
    Ok(())
}

/// `BaseMediaPlayer._send_start_play_media`.
fn media_message(play: &mut Play, mut args: Args, media_id: Value) -> Result<(), ServiceError> {
    let content_type = args.or("media_type", "video/mp4");
    let title = args.truthy("title");
    let thumb = args.truthy("thumb");
    let current_time = args.take("current_time").filter(|t| !t.is_null());
    let autoplay = args.or("autoplay", true);
    let stream_type = args.or("stream_type", "LIVE");
    let mut metadata = args.dict("metadata").unwrap_or_default();
    let subtitles = args.truthy("subtitles");
    let language = args.or("subtitles_lang", "en-US");
    let mime = args.or("subtitles_mime", "text/vtt");
    let subtitle_id = args.or("subtitle_id", 1);
    let enqueue = args.truthy("enqueue").is_some();
    let mut media_info = args.dict("media_info").unwrap_or_default();
    args.done("BaseMediaPlayer.play_media")?;

    if let Some(Value::Object(own)) = media_info.remove("metadata") {
        metadata = own;
    }
    if let Some(title) = title {
        metadata.insert("title".into(), title);
    }
    if let Some(thumb) = thumb {
        metadata.insert("thumb".into(), thumb.clone());
        let images = metadata.entry("images").or_insert_with(|| json!([]));
        if let Value::Array(images) = images {
            images.push(json!({ "url": thumb }));
        }
    }
    if !metadata.is_empty() {
        metadata.entry("metadataType").or_insert_with(|| json!(0));
    }
    let mut media = Map::new();
    media.insert("contentId".into(), media_id);
    media.insert("streamType".into(), stream_type);
    media.insert("contentType".into(), content_type);
    media.insert("metadata".into(), Value::Object(metadata));
    media.extend(media_info);
    let active = subtitles.is_some().then(|| json!([subtitle_id]));
    if let Some(subtitles) = subtitles {
        let name = format!("{} - {} Subtitle", shown(&language), shown(&subtitle_id));
        media.insert(
            "tracks".into(),
            json!([{"trackId": subtitle_id, "trackContentId": subtitles, "language": language,
                    "subtype": "SUBTITLES", "type": "TEXT", "trackContentType": mime,
                    "name": name}]),
        );
        media.insert(
            "textTrackStyle".into(),
            json!({"backgroundColor": "#FFFFFF00", "edgeType": "OUTLINE",
                   "edgeColor": "#000000FF"}),
        );
    }
    let mut message = if enqueue {
        let mut message = of_type("QUEUE_INSERT");
        message.insert(
            "items".into(),
            json!([{"media": media, "autoplay": true, "startTime": 0, "preloadTime": 0}]),
        );
        message
    } else {
        let mut message = of_type("LOAD");
        message.insert("media".into(), Value::Object(media));
        message
    };
    if let Some(time) = current_time {
        message.insert("currentTime".into(), time);
    }
    message.insert("autoplay".into(), autoplay);
    message.insert("customData".into(), json!({}));
    if let Some(active) = active {
        message.insert("activeTrackIds".into(), active);
    }
    play.message = message;
    play.enqueue = enqueue;
    Ok(())
}
