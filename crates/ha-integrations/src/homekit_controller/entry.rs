//! An entry's life (`async_setup_entry` and `HKDevice.async_setup`): set up
//! on Home Assistant's retry ladder, told of changes by the accessory, and
//! polled every minute in case it didn't tell.

use super::config_flow::{place, whereabouts};
use super::finder::Finder;
use super::hub::{Follow, Hub, register};
use super::plan::plans;
use super::{DOMAIN, supported};
use crate::components::Components;
use crate::config_entries::{EntryState, Status};
use crate::hap::Error;
use crate::hap::client::{Client, Place};
use crate::hap::model::Id;
use crate::hap::verify::Pairing;
use ha_core::SetupGuard;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::watch;
use tokio::time::Instant;

/// Less than any `c#`: whatever is said first is news. Home Assistant asks
/// again then too, as what was read may be older.
const UNHEARD: i64 = -1;
const POLL: Duration = Duration::from_secs(60);
/// `DEBOUNCE_COOLDOWN`: a poll comes this long after it is due.
const SETTLE: Duration = Duration::from_secs(10);
/// `SUBSCRIBE_COOLDOWN`.
const SUBSCRIBE: Duration = Duration::from_millis(250);

/// When its task ends (the entry was removed or reloaded), the entry's
/// entities go: whoever stops the task waits for that.
struct Running(Arc<Hub>);

impl Drop for Running {
    fn drop(&mut self) {
        self.0.stop();
    }
}

/// Keeps to where the accessory says it is. Home Assistant writes that into
/// the entry's data unless the accessory says it isn't paired with anyone.
///
/// `config` is the highest `c#` it said, which goes up when what it has
/// changes.
async fn follow(
    finder: &Finder,
    id: &str,
    place: &Place,
    status: &Status,
    config: &watch::Sender<i64>,
) {
    let mut found = finder.watch();
    loop {
        let said = {
            let all = found.borrow_and_update();
            all.iter().find(|d| d.id == id).cloned()
        };
        if let Some(said) = said {
            place.moves(&said.addresses, said.port);
            config.send_if_modified(|config| {
                let more = said.config > *config;
                *config = said.config.max(*config);
                more
            });
            if let Some((entries, entry_id)) = status.entry()
                && said.paired()
            {
                entries.update(entry_id, |entry| {
                    let data = entry.get_mut("data").and_then(Value::as_object_mut);
                    data.is_some_and(|data| {
                        let mut changed = false;
                        for (key, value) in whereabouts(&said) {
                            if data.get(key) != Some(&value) {
                                data.insert(key.into(), value);
                                changed = true;
                            }
                        }
                        changed
                    })
                });
            }
        }
        loop {
            tokio::select! {
                more = found.changed() => match more {
                    Ok(()) => break,
                    Err(_) => return std::future::pending().await,
                },
                // Its announcement may have been lost.
                () = place.missed() => finder.again.notify_one(),
            }
        }
    }
}

pub(super) async fn run(
    components: Arc<Components>,
    entry: Map<String, Value>,
    status: Status,
    ready: SetupGuard,
    finder: Option<Arc<Finder>>,
) {
    let data = entry.get("data").and_then(Value::as_object);
    let text = |key| data.and_then(|d| d.get(key)).and_then(Value::as_str);
    let id = text("AccessoryPairingID")
        .unwrap_or_default()
        .to_lowercase();
    let place = Arc::new(data.map_or_else(|| Place::new(Vec::new(), 0), place));
    let config = watch::Sender::new(UNHEARD);
    let follow = async {
        match &finder {
            Some(finder) => follow(finder, &id, &place, &status, &config).await,
            None => std::future::pending().await,
        }
    };
    tokio::select! {
        () = follow => {}
        () = live(components, &entry, &status, ready, &place, &config) => {}
    }
}

/// Reads what the accessory has and sets its entities up, or changes those
/// there are to match.
async fn read_and_set_up(
    hub: &Arc<Hub>,
    components: &Arc<Components>,
    client: &Client,
    entry_id: &str,
    pairing: &str,
    disable_new: bool,
) -> Result<(), Error> {
    // Polls wait: what one says is of the accessory as it was, or as it is.
    let _polling = hub.polling.lock().await;
    let mut platforms = hub.platforms();
    let first = platforms.is_empty();
    // So do commands: they are for what has the number that they go to.
    let topology = hub.topology.write().await;
    let mut all = client.accessories().await?;
    // The list may hold old values: some accessories only look when they
    // are asked for one. Later, a poll follows.
    let mut failed = false;
    if first {
        let readable = all
            .iter()
            .flat_map(|a| a.services.iter().map(move |s| (a.aid, s)))
            .flat_map(|(aid, s)| s.characteristics.iter().map(move |c| (aid, c)))
            .filter(|(_, c)| c.readable && !super::kinds::pressed(c.kind))
            .map(|(aid, c)| (aid, c.iid));
        let readable: Vec<Id> = readable.collect();
        let read = client.read(&readable).await;
        failed = read.is_err();
        let said: HashMap<Id, _> = read.unwrap_or_default().into_iter().collect();
        for a in &mut all {
            for c in a.services.iter_mut().flat_map(|s| &mut s.characteristics) {
                if let Some(said) = said.get(&(a.aid, c.iid)) {
                    c.change(said);
                }
            }
        }
    }
    let plans = plans(pairing, &all, &mut platforms)
        .ok_or_else(|| Error::Malformed("It has more parts than can be".into()))?;
    {
        // One entry's rows and entities are made at a time. Nothing awaits
        // under this lock.
        let _one = crate::switchbot_cloud::SETUP.lock();
        hub.retire(&plans);
        if let Some(registry) = components.registry() {
            let hass = components.hass();
            register(hass, registry, entry_id, pairing, &all, &plans, disable_new);
        }
        let aids = all.iter().map(|a| a.aid).collect();
        hub.adopt(aids, platforms, plans, disable_new);
        components.follow(entry_id, Arc::new(Follow(Arc::downgrade(hub))));
    }
    drop(topology);
    if !first {
        hub.changed.notify_one();
        ask(hub, client).await;
        hub.reveal();
    } else if failed {
        hub.failed();
    }
    Ok(())
}

/// [`read_and_set_up`], after which the news is for whom it was if that came
/// to nothing.
async fn load(
    hub: &Arc<Hub>,
    components: &Arc<Components>,
    client: &Client,
    entry_id: &str,
    pairing: &str,
    disable_new: bool,
) -> Result<(), Error> {
    let done = read_and_set_up(hub, components, client, entry_id, pairing, disable_new).await;
    if done.is_err() {
        hub.release();
    }
    done
}

async fn live(
    components: Arc<Components>,
    entry: &Map<String, Value>,
    status: &Status,
    ready: SetupGuard,
    place: &Arc<Place>,
    config: &watch::Sender<i64>,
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
        let Some(keys) = Pairing::parse(data).filter(|_| !place.now().0.is_empty()) else {
            return refused("The entry's pairing data is incomplete".into());
        };
        let client = Arc::new(Client::new(keys, place.clone()));
        let hub = Hub::new(&components, client.clone(), pairing);
        let _running = Running(hub.clone());
        let tell = |news| hub.news(news);
        let link = client.run(&tell);
        let load = || load(&hub, &components, &client, entry_id, pairing, disable_new);
        let mut config = config.subscribe();
        let runs = async {
            let mut read = *config.borrow_and_update();
            load().await?;
            tracing::info!(
                "homekit_controller: '{title}': {} accessories, {} entities",
                hub.accessories(),
                hub.entities()
            );
            status.set(EntryState::Loaded, None);
            drop(ready.take());
            // `async_update_new_accessories_state`, while it is polled as
            // ever.
            let changes = async {
                let mut told = false;
                while let Ok(said) = config.wait_for(|said| *said > read).await.map(|said| *said) {
                    match load().await {
                        Ok(()) => (read, told) = (said, false),
                        Err(why) => {
                            if !std::mem::replace(&mut told, true) {
                                tracing::warn!(
                                    "homekit_controller: '{title}' has changed, but: {why}"
                                );
                            }
                            tokio::time::sleep(POLL).await;
                        }
                    }
                }
            };
            tokio::select! {
                () = changes => {}
                () = poll_and_subscribe(&hub, &client) => {}
            }
            Ok::<_, Error>(())
        };
        let ended = tokio::select! {
            ended = runs => ended,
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
        // Home Assistant sets it up once more when it is found elsewhere.
        tokio::select! {
            () = components.hass().setup_retry_wait(wait) => {}
            () = place.moved() => {}
        }
        status.set(EntryState::SetupInProgress, None);
    }
}

/// When to poll: `Debouncer`, which Home Assistant asks every minute and
/// for a command. A poll comes ten seconds after it is asked for, or, soon
/// after another, when that is ten seconds ago. What is due while one runs
/// is dropped.
struct Polls {
    /// The next minute that asks for one.
    minute: Instant,
    timer: Option<Instant>,
    /// Whether to poll when the timer goes off.
    wanted: bool,
    running: bool,
}

impl Polls {
    fn new(now: Instant) -> Self {
        Self {
            minute: now + POLL,
            timer: None,
            wanted: false,
            running: false,
        }
    }

    fn want(&mut self, at: Instant) {
        self.wanted = true;
        self.timer.get_or_insert(at + SETTLE);
    }

    /// Catches up with the time. Whether a poll starts.
    fn pass(&mut self, now: Instant) -> bool {
        loop {
            match self.timer.filter(|timer| *timer <= now) {
                Some(timer) if timer <= self.minute => {
                    self.timer = None;
                    if std::mem::take(&mut self.wanted) && !self.running {
                        self.running = true;
                        return true;
                    }
                }
                _ if self.minute <= now => {
                    self.want(self.minute);
                    self.minute += POLL;
                }
                _ => return false,
            }
        }
    }

    fn done(&mut self, now: Instant) {
        self.running = false;
        self.timer = Some(now + SETTLE);
    }

    /// When the next poll is, unless one is asked for sooner: there is no
    /// need to wake for the minute itself.
    fn next(&self) -> Instant {
        match self.timer {
            Some(timer) if self.wanted || timer > self.minute => timer,
            _ => self.minute + SETTLE,
        }
    }
}

/// Follows an accessory that is set up. Never ends.
async fn poll_and_subscribe(hub: &Hub, client: &Client) {
    let mut polls = Polls::new(Instant::now());
    let mut told = hub.ids(|p| p.it.events);
    let mut running: Option<Pin<Box<dyn Future<Output = ()> + Send + '_>>> = None;
    // Not every accessory can tell. One that fails at being asked to is
    // only polled from then on, or asking could be what cuts it off.
    let mut tells = true;
    tokio::time::sleep(SUBSCRIBE).await;
    hub.connected.notify_one();
    loop {
        let run = async {
            match running.as_mut() {
                Some(poll) => poll.await,
                None => std::future::pending().await,
            }
        };
        let starts = tokio::select! {
            () = hub.connected.notified(), if tells && !polls.running => {
                if client.connected()
                    && !told.is_empty()
                    && let Err(why) = client.subscribe(&told).await
                {
                    tracing::info!("HomeKit: {why}; it is only polled from now on");
                    tells = false;
                }
                false
            }
            // Asked for at once if it is connected.
            () = hub.changed.notified() => {
                told = hub.ids(|p| p.it.events);
                hub.connected.notify_one();
                false
            }
            () = hub.ask.notified() => {
                let now = Instant::now();
                let starts = polls.pass(now);
                polls.want(now);
                starts
            }
            () = tokio::time::sleep_until(polls.next()), if !polls.running => {
                polls.pass(Instant::now())
            }
            () = run => {
                let now = Instant::now();
                polls.pass(now);
                polls.done(now);
                running = None;
                false
            }
        };
        if starts {
            running = Some(Box::pin(poll(hub, client)));
        }
    }
}

/// `async_update`.
pub(super) async fn poll(hub: &Hub, client: &Client) {
    let before = hub.polls();
    let _polling = hub.polling.lock().await;
    // One that ran meanwhile will do.
    if hub.polls() == before {
        ask(hub, client).await;
    }
}

/// A poll, by who holds `Hub::polling`.
async fn ask(hub: &Hub, client: &Client) {
    let ids = hub.ids(|p| p.polled());
    let done = match ids.is_empty() {
        true => None,
        false => Some(client.poll(&ids).await),
    };
    hub.count_poll();
    match done {
        None => hub.look(),
        Some(Ok(())) => hub.answered(),
        // Home Assistant only logs these.
        Some(Err(Error::Malformed(why))) => tracing::warn!("HomeKit: {why}"),
        Some(Err(why)) => {
            tracing::debug!("HomeKit: {why}");
            hub.failed();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The seconds at which polls start that take so long, of an accessory
    /// that is also asked for one at these seconds.
    fn polls(asks: &[u64], takes: u64, until: u64) -> Vec<u64> {
        let from = Instant::now();
        let at = |s: u64| from + Duration::from_secs(s);
        let (mut polls, mut started) = (Polls::new(from), Vec::new());
        for now in 1..=until {
            if polls.running && started.last().is_some_and(|s| s + takes == now) {
                polls.pass(at(now));
                polls.done(at(now));
            }
            let mut starts = polls.pass(at(now));
            if asks.contains(&now) {
                polls.want(at(now));
                starts |= polls.pass(at(now));
            }
            if starts {
                started.push(now);
            }
            assert!(polls.running || polls.next() > at(now));
        }
        started
    }

    #[test]
    fn polls_come_when_home_assistant_s_do() {
        let cases: Value = serde_json::from_str(include_str!("vectors/polls.json")).unwrap();
        for case in cases.as_array().unwrap() {
            let asks = case["asks"].as_array().unwrap().iter();
            let asks: Vec<u64> = asks.filter_map(Value::as_u64).collect();
            let started = polls(&asks, case["takes"].as_u64().unwrap(), 199);
            assert_eq!(json!(started), case["polls"], "{case}");
        }
    }
}
