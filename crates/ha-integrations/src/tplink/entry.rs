//! An entry's life (`async_setup_entry` and `DataUpdateCoordinator`): set
//! up on HA's retry ladder, polled every 5 s while an entity listens, and
//! looked for on the network when it can't be reached.

use super::DOMAIN;
use super::connect::{Conn, Found, Params, Shared, discover, updated};
use super::device::Dev;
use super::hub::{Follow, Hub, Refreshed, register, stranger, today};
use super::wire::Error;
use crate::components::Components;
use crate::config_entries::{EntryState, Status};
use ha_core::SetupGuard;
use serde_json::{Map, Value, json};
use std::sync::Arc;
use std::time::Duration;
use tokio::time::Instant;

const POLL: Duration = Duration::from_secs(5);
/// An older strip's sockets, asked one by one, tell their energy less often.
const SOCKETS: Duration = Duration::from_secs(60);
/// `REQUEST_REFRESH_DELAY`: a device takes a moment to show a change.
const SETTLE: Duration = Duration::from_millis(350);
const DISCOVERY_INTERVAL: Duration = Duration::from_secs(15 * 60);
/// `CONF_CONFIG_ENTRY_MINOR_VERSION`.
const MINOR: u64 = 5;

/// `async_migrate_entry`'s changes of an entry's data, from minor version 3
/// on.
pub(super) fn migrate(data: &Map<String, Value>) -> Map<String, Value> {
    let mut data = data.clone();
    if let Some(Value::Object(mut config)) = data.remove("device_config") {
        for (old, new) in [
            ("credentials_hash", "credentials_hash"),
            ("connection_type", "connection_parameters"),
            ("uses_http", "uses_http"),
        ] {
            if let Some(value) = config.remove(old).filter(|v| !v.is_null()) {
                data.insert(new.to_owned(), value);
            }
        }
    }
    data
}

/// An entry of an older version, brought up to date in the store; `Err`
/// for one only HA can bring up.
fn bring_up(
    components: &Components,
    entry: &Map<String, Value>,
    status: &Status,
) -> Result<(), String> {
    let minor = entry
        .get("minor_version")
        .and_then(Value::as_u64)
        .unwrap_or(1);
    if minor >= MINOR {
        return Ok(());
    }
    if minor < 3 {
        // A strip and its sockets were one device; HA's step to 1.3 parts
        // them.
        let entry_id = entry
            .get("entry_id")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let merged = components.registries().devices.iter().any(|d| {
            let ours = d.identifiers.iter().filter(|i| i[0] == DOMAIN).count();
            ours > 1 && d.config_entries.iter().any(|e| e == entry_id)
        });
        if merged {
            return Err(
                "This entry is of an old version: start Home Assistant 2026.6.1 on this \
                        configuration once, then import it again"
                    .into(),
            );
        }
    }
    if let Some((entries, id)) = status.entry() {
        entries.update(id, |entry| {
            if let Some(Value::Object(data)) = entry.get_mut("data") {
                *data = migrate(data);
            }
            entry.insert("minor_version".into(), json!(MINOR));
            true
        });
    }
    Ok(())
}

/// What a set-up needs of the entry's data.
struct Target {
    host: String,
    port: Option<u16>,
    params: Params,
    hash: Option<String>,
}

impl Target {
    fn of(data: &Map<String, Value>) -> Option<Self> {
        let text = |key: &str| data.get(key).and_then(Value::as_str).map(str::to_owned);
        let host = text("host")?;
        let params = data.get("connection_parameters").filter(|p| !p.is_null());
        let params = params.map(|p| (p, Params::parse(p)));
        if let Some((given, None)) = &params {
            tracing::warn!("Invalid connection parameters dict for {host}: {given}");
        }
        Some(Self {
            host,
            port: data
                .get("port")
                .and_then(Value::as_u64)
                .and_then(|p| p.try_into().ok()),
            params: params.and_then(|(_, p)| p).unwrap_or_default(),
            hash: text("credentials_hash"),
        })
    }

    /// `Device.connect`, with the account of the last login if there was
    /// one, then with the entry's own hash.
    async fn open(&self, components: &Components, shared: &Shared) -> Result<Conn, Error> {
        let today = today(components.hass());
        let mut result = Err(Error::Auth(String::new()));
        for auth in shared.auths(&self.params, self.hash.as_deref()) {
            result = Conn::open(&self.params, &self.host, self.port, auth, today).await;
            if !matches!(result, Err(Error::Auth(_))) {
                break;
            }
        }
        result
    }
}

/// When its task ends (the entry was removed or reloaded), the entry's
/// entities go: whoever stops the task waits for that.
struct Running(Arc<Hub>);

impl Drop for Running {
    fn drop(&mut self) {
        self.0.stop();
    }
}

/// The device this entry runs: let go when the task ends.
struct Runs<'a> {
    components: &'a Components,
    device: &'a str,
    entry_id: &'a str,
    ours: bool,
}

impl Drop for Runs<'_> {
    fn drop(&mut self) {
        if self.ours {
            self.components.let_go(self.device, self.entry_id);
        }
    }
}

/// The search for a device that can't be reached: at once, then every
/// 15 min.
pub(super) struct Search {
    pub next: Instant,
    pub enabled: bool,
}

impl Search {
    async fn find(&mut self, shared: &Shared, mac: &str) -> Option<Found> {
        if !self.enabled || Instant::now() < self.next {
            return None;
        }
        let found = discover(shared, None, |f| f.mac == mac).await;
        // Only once it is done: one cut short by a retry isn't counted.
        self.next = Instant::now() + DISCOVERY_INTERVAL;
        found.into_iter().find(|f| f.mac == mac)
    }
}

pub(super) async fn run(
    components: Arc<Components>,
    entry: Map<String, Value>,
    shared: Arc<Shared>,
    status: Status,
    ready: SetupGuard,
) {
    let mut ready = Some(ready);
    let text = |key: &str| entry.get(key).and_then(Value::as_str).unwrap_or_default();
    let flag = |key: &str| entry.get(key).and_then(Value::as_bool) == Some(true);
    let (entry_id, title, unique_id) = (text("entry_id"), text("title"), text("unique_id"));
    if let Err(why) = bring_up(&components, &entry, &status) {
        tracing::error!("tplink: '{title}' isn't set up: {why}");
        status.set(EntryState::SetupError, Some(why));
        return;
    }
    let given = entry
        .get("data")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let given = migrate(&given);
    // A flow, or a set-up before this one, may have changed it.
    let data = || {
        let now = status.entry().and_then(|(entries, id)| entries.get(id));
        let now = now.and_then(|mut e| e.remove("data"));
        match now {
            Some(Value::Object(data)) => data,
            _ => given.clone(),
        }
    };
    let save = |data: Map<String, Value>| {
        if let Some((entries, id)) = status.entry() {
            entries.update_data(id, data);
        }
    };
    let mut runs = Runs {
        components: &components,
        device: unique_id,
        entry_id,
        ours: false,
    };
    let mut search = Search {
        next: Instant::now(),
        enabled: true,
    };
    let mut tries = 0u32;
    let mut accounts = shared.accounts();
    loop {
        // Before the account is looked at, so that none is missed.
        accounts.mark_unchanged();
        let Some(target) = Target::of(&data()) else {
            tracing::error!("tplink: '{title}' has no host");
            status.set(EntryState::SetupError, None);
            return;
        };
        search.enabled = !target.params.aes();
        let host = target.host.clone();
        let opened = match target.open(&components, &shared).await {
            Ok(mut conn) => {
                let devs = conn.devices(components.hass().clock().now());
                match stranger(&host, unique_id, &devs) {
                    None => {
                        learn(&data(), &conn, &devs[0]).map(&save);
                        Ok((conn, devs))
                    }
                    Some(why) => Err(Error::Connection(why)),
                }
            }
            Err(Error::Auth(why)) => Err(Error::Auth(format!(
                "Device authentication error connect: {why}"
            ))),
            Err(Error::Unsupported(why)) => Err(Error::Unsupported(why)),
            Err(e) => Err(Error::Connection(format!(
                "Unable to communicate with the device connect: {e}"
            ))),
        };
        let (conn, devs) = match opened {
            Ok(opened) => opened,
            Err(Error::Unsupported(why)) => {
                tracing::error!("tplink: '{title}' isn't set up: {why}");
                status.set(EntryState::SetupError, Some(why));
                return;
            }
            Err(Error::Auth(why)) => {
                tracing::error!(
                    "Config entry '{title}' for tplink integration could not authenticate: {why}"
                );
                // A hash that doesn't work isn't tried again.
                let mut data = data();
                if data.remove("credentials_hash").is_some() {
                    save(data);
                }
                status.set(EntryState::SetupError, Some(why));
                drop(ready.take());
                // `hars` has no re-authentication flow: a login in any
                // other `tplink` flow is tried here too.
                let _ = accounts.changed().await;
                status.set(EntryState::SetupInProgress, None);
                continue;
            }
            Err(e) => {
                status.set(EntryState::SetupRetry, Some(e.to_string()));
                drop(ready.take());
                let wait = (5u64 << tries.min(7)).min(600);
                tracing::info!(
                    "Config entry '{title}' for tplink integration not ready yet: {e}; Retrying in {wait} seconds"
                );
                tries += 1;
                let jitter = Duration::from_micros(rand::random_range(50_000..500_001));
                let elsewhere = async {
                    match search.find(&shared, unique_id).await {
                        Some(found) if moved(&data(), &found) => found,
                        _ => std::future::pending().await,
                    }
                };
                tokio::select! {
                    () = components.hass().setup_retry_wait(Duration::from_secs(wait) + jitter) => {}
                    found = elsewhere => save(follow(&data(), &found)),
                }
                status.set(EntryState::SetupInProgress, None);
                continue;
            }
        };
        tries = 0;
        let hub = {
            // One entry's rows and entities are made at a time. Nothing
            // awaits under this lock.
            let _one = crate::switchbot_cloud::SETUP.lock();
            if !runs.ours && !components.run_device(unique_id, entry_id) {
                tracing::error!(
                    "Platform tplink does not generate unique IDs: another entry runs {unique_id} already; ignoring the entities of '{title}'"
                );
                None
            } else {
                runs.ours = true;
                if let Some(registry) = components.registry() {
                    register(registry, entry_id, &devs, flag("pref_disable_new_entities"));
                }
                let hub = Hub::start(&components, &host, unique_id, conn, devs);
                components.follow(entry_id, Arc::new(Follow(Arc::downgrade(&hub))));
                Some(Running(hub))
            }
        };
        status.set(EntryState::Loaded, None);
        drop(ready.take());
        let Some(Running(hub)) = &hub else {
            // It waits, holding nothing: a reload tries again.
            return std::future::pending().await;
        };
        let polling = !flag("pref_disable_polling");
        if let Some(why) = watch(hub, polling, &shared, &mut search, unique_id, &data, &save).await
        {
            // The entry goes on asking for an account; its entities stay,
            // unavailable.
            let why = format!("Device authentication error update: {why}");
            status.set(EntryState::SetupError, Some(why));
            let _ = accounts.changed().await;
        }
        status.set(EntryState::SetupInProgress, None);
    }
}

/// The entry's data with what the device says of itself, if that is new.
fn learn(data: &Map<String, Value>, conn: &Conn, dev: &Dev) -> Option<Map<String, Value>> {
    let mut changes = vec![("alias", json!(dev.alias)), ("model", json!(dev.model))];
    if let Some(hash) = conn.credentials_hash() {
        changes.push(("credentials_hash", json!(hash)));
    }
    let new = updated(data, changes);
    (new != *data).then_some(new)
}

/// Whether a device was found elsewhere than its entry says, or speaks
/// something else now.
fn moved(data: &Map<String, Value>, found: &Found) -> bool {
    follow(data, found) != *data
}

/// The entry's data for where a device was found.
fn follow(data: &Map<String, Value>, found: &Found) -> Map<String, Value> {
    let old = Target::of(data);
    // A discovery datagram must never redirect an AES login.
    if old.as_ref().is_some_and(|old| old.params.aes()) || found.params.aes() {
        return data.clone();
    }
    let mut changes = vec![("host", json!(found.host))];
    if let Some(port) = found.port {
        changes.push(("port", json!(port)));
    }
    let mut data = data.clone();
    let same = |old: &Target| {
        old.params.same_transport(&found.params) && {
            let port = |p: &Params| p.http_port.unwrap_or(80);
            !old.params.uses_http() || port(&old.params) == port(&found.params)
        }
    };
    if !old.as_ref().is_some_and(same) {
        changes.push(("connection_parameters", found.params.json()));
        changes.push(("uses_http", json!(found.params.uses_http())));
        // Another transport has another hash.
        if !old.is_some_and(|old| old.params.same_transport(&found.params)) {
            data.remove("credentials_hash");
        }
    }
    updated(&data, changes)
}

/// The coordinator: a refresh 5 s after each, or in a moment after a
/// command. Ends when the device must be set up again, with why if it
/// wants another account.
pub(super) async fn watch(
    hub: &Hub,
    polling: bool,
    shared: &Shared,
    search: &mut Search,
    mac: &str,
    data: &(dyn Fn() -> Map<String, Value> + Sync),
    save: &(dyn Fn(Map<String, Value>) + Sync),
) -> Option<String> {
    // HA's timers fall on whole seconds, and this much after.
    let base = Instant::now();
    let after = Duration::from_micros(rand::random_range(50_000..500_001));
    let next = || base + Duration::from_secs(base.elapsed().as_secs()) + after + POLL;
    let polling = polling && hub.listened();
    let mut poll_at = next();
    let mut soon: Option<Instant> = None;
    let mut sockets_at = Instant::now() + SOCKETS;
    loop {
        tokio::select! {
            () = tokio::time::sleep_until(poll_at), if polling => {}
            () = tokio::time::sleep_until(soon.unwrap_or(poll_at)), if soon.is_some() => {}
            () = hub.refresh_soon.notified() => {
                soon.get_or_insert(Instant::now() + SETTLE);
                continue;
            }
        }
        soon = None;
        let sockets = Instant::now() >= sockets_at;
        match hub.refresh(sockets).await {
            Refreshed::Ok => {
                if sockets {
                    sockets_at = Instant::now() + SOCKETS;
                }
            }
            Refreshed::Failed(_) => {
                if let Some(found) = search.find(shared, mac).await
                    && moved(&data(), &found)
                {
                    tracing::info!("tplink: {mac} is at {} now", found.host);
                    save(follow(&data(), &found));
                    return None;
                }
            }
            Refreshed::Auth(why) => return Some(why),
            Refreshed::Changed => return None,
        }
        poll_at = next();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn disabled_address_tracking_skips_the_discovery_window() {
        let shared = Shared::at(([127, 0, 0, 1], 9).into(), Duration::from_secs(5));
        let now = Instant::now();
        let mut search = Search {
            next: now,
            enabled: false,
        };
        assert!(search.find(&shared, "00:00:5e:00:53:10").await.is_none());
        assert_eq!(search.next, now);
        assert_eq!(now.elapsed(), Duration::ZERO);
    }
}
