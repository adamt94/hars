//! Persistent notifications (`components/persistent_notification`): what the
//! frontend's notification panel shows. They live in memory only, as HA's:
//! a restart starts with none.

use crate::{Hass, clock::isoformat};
use parking_lot::Mutex;
use serde_json::{Map, Value, json};
use std::sync::Arc;

/// Whether a listener still wants updates. A listener whose owner sets this
/// to `false` is dropped at the next update or subscription.
pub type Live = Arc<Mutex<bool>>;
/// Gets each `{"type": …, "notifications": {id: …}}`. `false` ends it.
pub type Listener = Box<dyn Fn(&Value) -> bool + Send + Sync>;

/// `Notification`, in HA's order of creation.
struct Notification {
    id: String,
    json: Value,
}

#[derive(Default)]
struct Store {
    all: Vec<Notification>,
    listeners: Vec<(Live, Listener)>,
}

impl Store {
    fn update(&mut self, kind: &str, changed: Map<String, Value>) {
        let update = json!({"type": kind, "notifications": changed});
        self.listeners
            .retain(|(live, tell)| *live.lock() && tell(&update));
    }
}

/// The notifications there are ([`Hass::notifications`]).
#[derive(Default)]
pub struct Notifications(Mutex<Store>);

impl Notifications {
    /// `async_create`: one with an id that is there already takes its place.
    pub fn create(&self, hass: &Hass, message: &str, title: Option<&str>, id: Option<String>) {
        // `random_uuid_hex`.
        let id = id.unwrap_or_else(|| format!("{:032x}", rand::random::<u128>()));
        let json = json!({
            "message": message,
            "notification_id": id,
            "title": title,
            "created_at": isoformat(hass.clock().now()),
        });
        let mut store = self.0.lock();
        store.update("added", Map::from_iter([(id.clone(), json.clone())]));
        match store.all.iter_mut().find(|n| n.id == id) {
            Some(there) => there.json = json,
            None => store.all.push(Notification { id, json }),
        }
    }

    /// `async_dismiss`.
    pub fn dismiss(&self, id: &str) {
        let mut store = self.0.lock();
        if let Some(at) = store.all.iter().position(|n| n.id == id) {
            let gone = store.all.remove(at);
            store.update("removed", Map::from_iter([(gone.id, gone.json)]));
        }
    }

    /// `async_dismiss_all`: listeners are told even when there were none.
    pub fn dismiss_all(&self) {
        let mut store = self.0.lock();
        let gone = std::mem::take(&mut store.all);
        store.update(
            "removed",
            gone.into_iter().map(|n| (n.id, n.json)).collect(),
        );
    }

    /// `persistent_notification/get`: oldest first.
    pub fn list(&self) -> Value {
        self.0.lock().all.iter().map(|n| n.json.clone()).collect()
    }

    /// Tell `listener` of every change from now on. The `current` update,
    /// with all there are, is returned.
    pub fn subscribe(&self, live: Live, listener: Listener) -> Value {
        let mut store = self.0.lock();
        store.listeners.retain(|(live, _)| *live.lock());
        store.listeners.push((live, listener));
        let all = store.all.iter().map(|n| (n.id.clone(), n.json.clone()));
        json!({"type": "current", "notifications": all.collect::<Map<_, _>>()})
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A subscriber that left is let go of, and one that can't be told more
    /// (a connection that is over) isn't told again.
    #[test]
    fn listeners_that_are_over_go() {
        let hass = Hass::new();
        let all = hass.notifications();
        let told = Arc::new(Mutex::new(0));
        let live = [(); 3].map(|()| Live::new(Mutex::new(true)));
        for (i, live) in live.iter().enumerate() {
            let told = told.clone();
            let hear = move |_: &Value| {
                *told.lock() += 1;
                i != 1
            };
            all.subscribe(live.clone(), Box::new(hear));
        }
        all.create(&hass, "One", None, None);
        assert_eq!(*told.lock(), 3);
        assert_eq!(all.0.lock().listeners.len(), 2);
        *live[0].lock() = false;
        all.dismiss_all();
        assert_eq!(*told.lock(), 4);
        *live[2].lock() = false;
        all.subscribe(Live::new(Mutex::new(true)), Box::new(|_| true));
        assert_eq!(all.0.lock().listeners.len(), 1);
    }
}
