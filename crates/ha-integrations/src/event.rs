//! Home Assistant's `components/event/__init__.py` (EventEntity). The state
//! is the last occurrence, even for two consecutive events of the same type.
//! Only the extra data is shared with the restore writer.

use ha_core::{Attributes, EntityId, Hass};
use parking_lot::Mutex;
use serde_json::json;
use smol_str::SmolStr;
use std::sync::Arc;

pub const DEVICE_CLASSES: &[&str] = &["button", "doorbell", "motion"];

#[derive(Default)]
struct Extra {
    kind: Option<SmolStr>,
    attributes: Option<Attributes>,
}

pub struct LastEvent {
    at: Option<jiff::Timestamp>,
    extra: Arc<Mutex<Extra>>,
}

impl LastEvent {
    pub fn register(hass: &Hass, id: &EntityId) -> Self {
        let (at, data) = Self::kept(hass, id).unwrap_or_default();
        Self::new(hass, id, at, data)
    }

    /// The entity is added again under another id: it keeps its last event
    /// unless one was kept under that id.
    #[cfg(feature = "homekit")]
    pub fn moved(self, hass: &Hass, id: &EntityId) -> Self {
        let kept = Self::kept(hass, id);
        let (at, data) = kept.unwrap_or_else(|| (self.at, std::mem::take(&mut self.extra.lock())));
        Self::new(hass, id, at, data)
    }

    /// What was stored under an id.
    fn kept(hass: &Hass, id: &EntityId) -> Option<(Option<jiff::Timestamp>, Extra)> {
        let restore = hass.restore();
        let extra = restore.last_extra_data(id.as_str())?;
        let data = Extra {
            kind: extra.get("last_event_type")?.as_str().map(SmolStr::new),
            attributes: extra.get("last_event_attributes")?.as_object().cloned(),
        };
        let state = restore.last_state(id.as_str())?;
        let at = state["state"].as_str().and_then(|s| s.parse().ok());
        Some((at, data))
    }

    fn new(hass: &Hass, id: &EntityId, at: Option<jiff::Timestamp>, data: Extra) -> Self {
        let extra = Arc::new(Mutex::new(data));
        let saved = extra.clone();
        hass.restore().register(
            id.as_str(),
            Some(Arc::new(move || {
                let data = saved.lock();
                Some(
                    json!({"last_event_type": data.kind, "last_event_attributes": data.attributes}),
                )
            })),
        );
        Self { at, extra }
    }

    pub fn trigger(
        &mut self,
        hass: &Hass,
        types: &[String],
        kind: &str,
        attributes: Option<Attributes>,
    ) -> bool {
        if !types.iter().any(|t| t == kind) {
            return false;
        }
        self.at = Some(hass.clock().now());
        *self.extra.lock() = Extra {
            kind: Some(SmolStr::new(kind)),
            attributes,
        };
        true
    }

    pub fn state(&self) -> String {
        self.at.map_or_else(
            || "unknown".into(),
            |t| t.strftime("%Y-%m-%dT%H:%M:%S%.3f+00:00").to_string(),
        )
    }

    pub fn attributes(&self, out: &mut Attributes) {
        let data = self.extra.lock();
        out.insert("event_type".into(), json!(data.kind));
        if let Some(attrs) = &data.attributes {
            out.extend(attrs.clone());
        }
    }
}
