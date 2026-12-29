//! HA components/sonos/services.py and media_player.py queue actions. Only the opted-in Sonos host owns
//! these handlers. Use the same admission guard as standard entity calls.

use super::{CALL_TIMEOUT, EntityCallParams, PluginHost};
use ha_core::{Hass, Kind, Range, Schema, ServiceError, SupportsResponse};
use serde_json::{Map, Value, json};
use std::sync::Arc;

const SERVICES: [&str; 3] = ["play_queue", "remove_from_queue", "get_queue"];

pub(super) fn register(host: &Arc<PluginHost>, hass: &Hass) {
    for name in SERVICES {
        let read = name == "get_queue";
        let mut schema = Schema::entity_service();
        if !read {
            schema = schema.optional(
                "queue_position",
                Kind::Int(Range {
                    min: Some(0.),
                    max: None,
                }),
            );
        }
        let weak = Arc::downgrade(host);
        hass.services().register_described(
            "sonos",
            name,
            schema,
            if read {
                SupportsResponse::Only
            } else {
                SupportsResponse::None
            },
            move || describe(read),
            move |call| {
                let host = weak.upgrade();
                async move {
                    let host = host.ok_or_else(stopped)?;
                    let targets = host
                        .entity_store()
                        .ok_or_else(stopped)?
                        .queue_targets(&call)?;
                    let mut response = Map::new();
                    // Bound accumulated metadata across all players, not just
                    // each individual 256 KiB transport frame.
                    let mut remaining = 4 * 1024 * 1024usize;
                    for (id, params) in targets {
                        if read {
                            let tracks = tokio::time::timeout(
                                CALL_TIMEOUT,
                                queue(&host, params, &mut remaining),
                            )
                            .await
                            .map_err(|_| {
                                ServiceError::Failed("Sonos queue read timed out".into())
                            })??;
                            response.insert(id.to_string(), tracks);
                        } else {
                            host.call_entity(&params).await?.ok_or_else(stopped)?;
                        }
                    }
                    if read && response.is_empty() {
                        return Err(ServiceError::Failed(
                            "Service call requested response data but did not match any entities"
                                .into(),
                        ));
                    }
                    Ok(read.then_some(response))
                }
            },
        );
    }
}

fn describe(read: bool) -> Value {
    let mut desc =
        json!({"target":{"entity":{"integration":"sonos","domain":"media_player"}},"fields":{}});
    if !read {
        desc["fields"]["queue_position"] =
            json!({"selector":{"number":{"min":0,"max":10000,"mode":"box"}}});
    }
    desc
}

fn stopped() -> ServiceError {
    ServiceError::Failed("Sonos plugin stopped".into())
}

// Page across the bounded stdio frames. Never return a mix of different
// coordinators or queue revisions if another controller changes the queue.
async fn queue(
    host: &Arc<PluginHost>,
    mut params: EntityCallParams,
    remaining: &mut usize,
) -> Result<Value, ServiceError> {
    #[derive(serde::Deserialize)]
    struct Page {
        tracks: Vec<Value>,
        total: usize,
        revision: String,
    }
    let mut tracks = Vec::new();
    let mut snapshot = None;
    let invalid = || ServiceError::Failed("Invalid or changed Sonos queue".into());
    for _ in 0..1024 {
        params.data.insert("start".into(), json!(tracks.len()));
        let result = host.call_entity(&params).await?.ok_or_else(stopped)?;
        let page: Page = serde_json::from_value(result).map_err(|_| invalid())?;
        if snapshot
            .as_ref()
            .is_some_and(|(total, revision)| *total != page.total || revision != &page.revision)
            || tracks.len() + page.tracks.len() > page.total
            || (page.tracks.is_empty() && tracks.len() != page.total)
        {
            return Err(invalid());
        }
        if page.tracks.len() > 64 {
            return Err(invalid());
        }
        for track in &page.tracks {
            let fields = track.as_object().ok_or_else(invalid)?;
            let mut bytes = 128;
            for (key, value) in fields {
                if !matches!(
                    key.as_str(),
                    "media_title" | "media_album_name" | "media_artist" | "media_content_id"
                ) {
                    return Err(invalid());
                }
                if !value.is_null() {
                    bytes += value.as_str().ok_or_else(invalid)?.len();
                }
            }
            *remaining = remaining
                .checked_sub(bytes)
                .ok_or_else(|| ServiceError::Failed("Sonos queue response too large".into()))?;
        }
        tracks.extend(page.tracks);
        if tracks.len() == page.total {
            return Ok(Value::Array(tracks));
        }
        snapshot = Some((page.total, page.revision));
    }
    Err(invalid())
}

pub(super) fn unregister(hass: &Hass) {
    for name in SERVICES {
        hass.services().remove("sonos", name);
    }
}
