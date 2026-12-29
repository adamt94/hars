//! Persistent notifications (`components/persistent_notification`): what the
//! frontend's notification panel shows. They live in memory only, as HA's:
//! a restart starts with none.

use crate::{
    Hass,
    clock::isoformat,
    py::{class_json, eq_json},
};
use parking_lot::Mutex;
use serde_json::{Map, Value, json};
use std::sync::Arc;

/// Whether a listener still wants updates. A listener whose owner sets this
/// to `false` is dropped at the next update or subscription.
/// It is held while the listener is told, so nothing is told after that.
pub type Live = Arc<Mutex<bool>>;
/// Gets each `{"type": …, "notifications": {id: …}}`. `false` ends it.
pub type Listener = Box<dyn Fn(&Value) -> bool + Send + Sync>;

/// `Notification`, in HA's order of creation.
struct Notification {
    /// The dict's key: `notify` takes an id as it is, so 5 isn't "5".
    id: Value,
    json: Value,
}

/// An id as a JSON key.
fn key(id: &Value) -> String {
    id.as_str().map_or_else(|| id.to_string(), str::to_owned)
}

#[derive(Default)]
struct Store {
    all: Vec<Notification>,
    listeners: Vec<(Live, Listener)>,
}

impl Store {
    fn update(&mut self, kind: &str, changed: Map<String, Value>) {
        let update = json!({"type": kind, "notifications": changed});
        self.listeners.retain(|(live, tell)| {
            let live = live.lock();
            *live && tell(&update)
        });
    }
}

/// The notifications there are ([`Hass::notifications`]).
#[derive(Default)]
pub struct Notifications(Mutex<Store>);

impl Notifications {
    /// `async_create`: one with an id that is there already takes its place.
    /// `Err` is Python's, for an id that can't be a dict's key.
    pub fn create(
        &self,
        hass: &Hass,
        message: &str,
        title: Option<&str>,
        id: Option<Value>,
    ) -> Result<(), String> {
        let id = match id {
            // `random_uuid_hex`.
            None | Some(Value::Null) => format!("{:032x}", rand::random::<u128>()).into(),
            Some(id @ (Value::Array(_) | Value::Object(_))) => {
                let class = class_json(&id);
                let class = &class[8..class.len() - 2];
                return Err(format!(
                    "cannot use '{class}' as a dict key (unhashable type: '{class}')"
                ));
            }
            Some(id) => id,
        };
        let json = json!({
            "message": message,
            "notification_id": id,
            "title": title,
            "created_at": isoformat(hass.clock().now()),
        });
        let mut store = self.0.lock();
        store.update("added", Map::from_iter([(key(&id), json.clone())]));
        match store.all.iter_mut().find(|n| eq_json(&n.id, &id)) {
            Some(there) => there.json = json,
            None => store.all.push(Notification { id, json }),
        }
        Ok(())
    }

    /// `async_dismiss`.
    pub fn dismiss(&self, id: &str) {
        let mut store = self.0.lock();
        if let Some(at) = store.all.iter().position(|n| n.id == id) {
            let gone = store.all.remove(at);
            store.update("removed", Map::from_iter([(key(&gone.id), gone.json)]));
        }
    }

    /// `async_dismiss_all`: listeners are told even when there were none.
    pub fn dismiss_all(&self) {
        let mut store = self.0.lock();
        let gone = std::mem::take(&mut store.all);
        store.update(
            "removed",
            gone.into_iter().map(|n| (key(&n.id), n.json)).collect(),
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
        let all = store.all.iter().map(|n| (key(&n.id), n.json.clone()));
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
        all.create(&hass, "One", None, None).unwrap();
        assert_eq!(*told.lock(), 3);
        assert_eq!(all.0.lock().listeners.len(), 2);
        *live[0].lock() = false;
        all.dismiss_all();
        assert_eq!(*told.lock(), 4);
        *live[2].lock() = false;
        all.subscribe(Live::new(Mutex::new(true)), Box::new(|_| true));
        assert_eq!(all.0.lock().listeners.len(), 1);
    }

    /// Whoever takes `live` to end a subscription waits for an update that
    /// is on its way, so none comes after its answer.
    #[test]
    fn live_is_held_while_a_listener_is_told() {
        let hass = Hass::new();
        let live = Live::new(Mutex::new(true));
        let (held, told) = (live.clone(), Arc::new(Mutex::new(None)));
        let told_ = told.clone();
        let hear = move |_: &Value| {
            *told_.lock() = Some(held.is_locked());
            true
        };
        hass.notifications().subscribe(live, Box::new(hear));
        hass.notifications().dismiss_all();
        assert_eq!(*told.lock(), Some(true));
    }
}
