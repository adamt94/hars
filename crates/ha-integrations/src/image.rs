//! Push images and rotating proxy credentials (HA 2026.6.1
//! components/image/__init__.py). Only the latest frame lives outside state.
use ha_core::{Attributes, EntityId, Hass};
use parking_lot::Mutex;
use serde_json::json;
use std::{collections::HashMap, sync::Arc, time::Duration};
use tokio::task::AbortHandle;

#[derive(Clone)]
pub struct Frame {
    pub mime: &'static str,
    pub bytes: Arc<[u8]>,
}

struct Image {
    attrs: Attributes,
    state: String,
    token: String,
    previous: Option<String>,
    frame: Option<Frame>,
}

fn token() -> String {
    let [hi, lo] = rand::random::<[u128; 2]>();
    if hi == 0 {
        format!("{lo:x}")
    } else {
        format!("{hi:x}{lo:032x}")
    }
}

impl Image {
    fn write(&self, hass: &Hass, id: &EntityId) {
        let mut attrs = self.attrs.clone();
        if self.state != "unavailable" {
            attrs.insert("access_token".into(), json!(self.token));
        }
        attrs.insert(
            "entity_picture".into(),
            json!(format!("/api/image_proxy/{}?token={}", id, self.token)),
        );
        hass.set_state(id.clone(), self.state.as_str(), attrs);
    }
}

#[derive(Default)]
struct Store {
    images: HashMap<EntityId, Image>,
    timer: Option<AbortHandle>,
}

#[derive(Default)]
pub struct Images(Mutex<Store>);

pub enum Lookup {
    Unauthorized,
    Missing,
    Empty,
    Ready(Frame),
}

impl Images {
    pub fn register(self: &Arc<Self>, hass: &Hass, id: &EntityId, attrs: Attributes) {
        let mut store = self.0.lock();
        if store.timer.is_none() {
            let weak = Arc::downgrade(self);
            let hass = hass.clone();
            let period = Duration::from_secs(300);
            let first = hass.clock().instant() + period;
            store.timer = Some(
                tokio::spawn(async move {
                    let mut timer = tokio::time::interval_at(first, period);
                    loop {
                        timer.tick().await;
                        let Some(images) = weak.upgrade() else { break };
                        for (id, image) in &mut images.0.lock().images {
                            image.previous = Some(std::mem::replace(&mut image.token, token()));
                            image.write(&hass, id);
                        }
                    }
                })
                .abort_handle(),
            );
        }
        let image = store.images.entry(id.clone()).or_insert_with(|| Image {
            attrs: Attributes::new(),
            state: "unknown".into(),
            token: token(),
            previous: None,
            frame: None,
        });
        image.attrs = attrs;
        image.write(hass, id);
    }

    pub fn remove(&self, id: &EntityId) {
        let mut store = self.0.lock();
        store.images.remove(id);
        if store.images.is_empty()
            && let Some(timer) = store.timer.take()
        {
            timer.abort();
        }
    }

    pub fn update(&self, hass: &Hass, id: &EntityId, frame: Option<Frame>) {
        if let Some(image) = self.0.lock().images.get_mut(id) {
            image.state = if frame.is_some() {
                ha_core::isoformat(hass.clock().now())
            } else {
                "unavailable".into()
            };
            image.frame = frame;
            image.write(hass, id);
        }
    }

    /// Authorize and snapshot under one lock so a token cannot cross a reload.
    pub fn lookup(&self, id: &EntityId, bearer: bool, query: Option<&str>) -> Lookup {
        let store = self.0.lock();
        let Some(image) = store.images.get(id) else {
            return if bearer {
                Lookup::Missing
            } else {
                Lookup::Unauthorized
            };
        };
        if !bearer
            && !query.is_some_and(|t| t == image.token || Some(t) == image.previous.as_deref())
        {
            return Lookup::Unauthorized;
        }
        image.frame.clone().map_or(Lookup::Empty, Lookup::Ready)
    }
}
