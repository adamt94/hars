//! An entry's life (`async_setup_entry` and `HKDevice.async_setup`): set up
//! on Home Assistant's retry ladder, told of changes by the accessory, and
//! polled every minute in case it didn't tell.

use super::hub::{Follow, Hub, register};
use super::plan::plans;
use super::{DOMAIN, supported};
use crate::components::Components;
use crate::config_entries::{EntryState, Status};
use crate::hap::Error;
use crate::hap::client::Client;
use crate::hap::model::Id;
use crate::hap::verify::Pairing;
use ha_core::SetupGuard;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::time::Instant;

const POLL: Duration = Duration::from_secs(60);
/// `DEBOUNCE_COOLDOWN`: a poll comes this long after it is due.
const SETTLE: Duration = Duration::from_secs(10);
/// `SUBSCRIBE_COOLDOWN`.
const SUBSCRIBE: Duration = Duration::from_millis(250);

/// The accessory an entry's data is about.
pub(super) fn client(data: &Map<String, Value>) -> Option<Client> {
    let pairing = Pairing::parse(data)?;
    let host = |v: &Value| v.as_str().map(str::to_owned);
    let hosts = data.get("AccessoryIPs").and_then(Value::as_array);
    let hosts = match hosts {
        Some(all) => all.iter().filter_map(host).collect(),
        None => vec![data.get("AccessoryIP").and_then(host)?],
    };
    let port = data.get("AccessoryPort")?.as_u64()?.try_into().ok()?;
    Some(Client::new(pairing, hosts, port))
}

/// When its task ends (the entry was removed or reloaded), the entry's
/// entities go: whoever stops the task waits for that.
struct Running(Arc<Hub>);

impl Drop for Running {
    fn drop(&mut self) {
        self.0.stop();
    }
}

pub(super) async fn run(
    components: Arc<Components>,
    entry: Map<String, Value>,
    status: Status,
    ready: SetupGuard,
) {
    let mut ready = Some(ready);
    let text = |key: &str| entry.get(key).and_then(Value::as_str).unwrap_or_default();
    let (entry_id, title) = (text("entry_id"), text("title"));
    let empty = Map::new();
    let data = entry.get("data").and_then(Value::as_object);
    let data = data.unwrap_or(&empty);
    let refused = |why: String| {
        tracing::error!("homekit_controller: '{title}' isn't set up: {why}");
        status.set(EntryState::SetupError, Some(why));
    };
    if !supported(data) {
        return refused(
            "hars reaches HomeKit accessories over IP only, not over Bluetooth or Thread".into(),
        );
    }
    let pairing = data.get("AccessoryPairingID").and_then(Value::as_str);
    let pairing = pairing.unwrap_or_default();
    // `async_migrate_ble_unique_id`, which also names one without.
    if let Some((entries, id)) = status.entry() {
        let unique_id = json!(pairing.to_lowercase());
        entries.update(id, |entry| {
            let changed = entry.get("unique_id") != Some(&unique_id);
            entry.insert("unique_id".into(), unique_id);
            changed
        });
    }
    let disable_new = entry.get("pref_disable_new_entities") == Some(&json!(true));
    let mut tries = 0u32;
    loop {
        let Some(client) = client(data).map(Arc::new) else {
            return refused("The entry's pairing data is incomplete".into());
        };
        let hub: OnceLock<Running> = OnceLock::new();
        let link = client.run(|news| {
            if let Some(Running(hub)) = hub.get() {
                hub.news(news);
            }
        });
        let set_up = async {
            let mut all = client.accessories().await?;
            // The list may hold old values: some accessories only look
            // when they are asked for one.
            let readable: Vec<Id> = all
                .iter()
                .flat_map(|a| a.services.iter().map(move |s| (a.aid, s)))
                .flat_map(|(aid, s)| s.characteristics.iter().map(move |c| (aid, c)))
                .filter(|(_, c)| c.readable && !super::kinds::pressed(c.kind))
                .map(|(aid, c)| (aid, c.iid))
                .collect();
            let read = client.read(&readable).await;
            let failed = read.is_err();
            let said: HashMap<Id, _> = read.unwrap_or_default().into_iter().collect();
            for a in &mut all {
                for c in a.services.iter_mut().flat_map(|s| &mut s.characteristics) {
                    if let Some(said) = said.get(&(a.aid, c.iid)) {
                        c.change(said);
                    }
                }
            }
            let plans = plans(pairing, &all)
                .ok_or_else(|| Error::Malformed("It has more parts than can be".into()))?;
            // One entry's rows and entities are made at a time. Nothing
            // awaits under this lock.
            let _one = crate::switchbot_cloud::SETUP.lock();
            if let Some(registry) = components.registry() {
                let hass = components.hass();
                register(hass, registry, entry_id, pairing, &all, &plans, disable_new);
            }
            let made = Hub::start(&components, client.clone(), pairing, plans, disable_new);
            components.follow(entry_id, Arc::new(Follow(Arc::downgrade(&made))));
            tracing::info!(
                "homekit_controller: '{title}': {} accessories, {} entities",
                all.len(),
                made.entities()
            );
            if failed {
                made.failed();
            }
            let _ = hub.set(Running(made.clone()));
            Ok::<_, Error>(made)
        };
        let watch = async {
            let hub = set_up.await?;
            status.set(EntryState::Loaded, None);
            drop(ready.take());
            watch(&hub, &client).await;
            Ok::<_, Error>(())
        };
        let ended = tokio::select! {
            ended = watch => ended,
            () = link => Ok(()),
        };
        let Err(why) = ended else { return };
        if let Error::Auth(why) = why {
            // It was reset, or paired with something else.
            return refused(format!("The accessory refuses the pairing: {why}"));
        }
        // Home Assistant raises `ConfigEntryNotReady` without a word.
        status.set(EntryState::SetupRetry, None);
        drop(ready.take());
        let wait = (5u64 << tries.min(7)).min(600);
        tracing::info!(
            "Config entry '{title}' for {DOMAIN} integration not ready yet: {why}; Retrying in {wait} seconds"
        );
        tries += 1;
        let jitter = Duration::from_micros(rand::random_range(50_000..500_001));
        let wait = Duration::from_secs(wait) + jitter;
        components.hass().setup_retry_wait(wait).await;
        status.set(EntryState::SetupInProgress, None);
    }
}

/// Follows an accessory that is set up. Never ends.
async fn watch(hub: &Hub, client: &Client) {
    // Each minute asks for a poll, and so may a command. It comes ten
    // seconds later, or as soon as the last one is ten seconds ago.
    let mut minute = Instant::now() + POLL;
    let mut rested = Instant::now();
    let mut asked: Option<Instant> = None;
    let after = |at: Instant, rested| if at < rested { rested } else { at + SETTLE };
    let told = hub.ids(|p| p.it.events);
    let polled = hub.ids(|p| p.polled());
    // Not every accessory can tell. One that fails at being asked to is
    // only polled from then on, or asking could be what cuts it off.
    let mut tells = !told.is_empty();
    tokio::time::sleep(SUBSCRIBE).await;
    hub.connected.notify_one();
    loop {
        let due = after(minute, rested);
        let due = asked.map_or(due, |asked| asked.min(due));
        tokio::select! {
            () = hub.connected.notified(), if tells => {
                if client.connected()
                    && let Err(why) = client.subscribe(&told).await
                {
                    tracing::info!("HomeKit: {why}; it is only polled from now on");
                    tells = false;
                }
            }
            () = hub.ask.notified() => {
                asked.get_or_insert_with(|| after(Instant::now(), rested));
            }
            () = tokio::time::sleep_until(due) => {
                asked = None;
                // This one is for the minutes that are over, too.
                while minute <= Instant::now() {
                    minute += POLL;
                }
                poll(hub, client, &polled).await;
                rested = Instant::now() + SETTLE;
            }
        }
    }
}

/// `async_update`.
async fn poll(hub: &Hub, client: &Client, ids: &[Id]) {
    if ids.is_empty() {
        return hub.look();
    }
    match client.poll(ids).await {
        Ok(()) => hub.answered(),
        // Home Assistant only logs these.
        Err(Error::Malformed(why)) => tracing::warn!("HomeKit: {why}"),
        Err(why) => {
            tracing::debug!("HomeKit: {why}");
            hub.failed();
        }
    }
}
