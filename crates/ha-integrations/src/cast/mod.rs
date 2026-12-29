//! The `cast` integration (`components/cast`): Google Cast devices, speakers
//! and speaker groups on the LAN as `media_player` entities, as HA 2026.6.1
//! runs them with PyChromecast 14.0.10. Devices are found with mDNS and at
//! the hosts the entry names ([`discovery`]); each has a connection
//! ([`connection`], [`session`]) that hears of every change, so nothing is
//! polled. A speaker shows and controls what its group plays ([`hub`]).
//!
//! Not yet: the options flow, `cast.show_lovelace_view`, browsing media and
//! media sources, HA's proxy for pictures (`entity_picture_local` is null),
//! signed URLs for files of `hars`'s own that need a login, and the
//! `youtube` app.

pub mod config_flow;
mod connection;
mod dial;
mod discovery;
mod entity;
mod hub;
mod mdns;
mod models;
mod play;
mod playlist;
mod proto;
mod register;
mod session;
mod status;
#[cfg(test)]
mod tests;
mod uuid;

use crate::components::Components;
use crate::config_entries::{EntryState, Status};
use crate::esphome::client::Dial;
use hub::{Follow, Hub};
use serde_json::{Map, Value};
use std::net::SocketAddrV4;
use std::sync::Arc;
use tokio::task::JoinHandle;

pub use crate::own_url::Local;
pub use dial::Ports;

pub const DOMAIN: &str = "cast";

/// What a running entry adds to `get_config`'s `components`.
pub const COMPONENTS: &[&str] = &["cast", "media_player"];

/// Where devices are found and reached, and `hars` by them: the real ones,
/// or stand-ins on 127.0.0.1 (tests, and a debug build's browser run).
#[derive(Clone)]
pub struct Where {
    pub mdns: SocketAddrV4,
    pub ports: Ports,
    /// Everything is on this machine: no other is asked or connected to,
    /// whatever the entry names or a stand-in announces.
    pub stand_ins: bool,
    /// How a device is connected to (TLS over TCP).
    pub dial: Dial,
    /// Where `hars` serves the files a device is told to play.
    pub local: Local,
}

impl Default for Where {
    fn default() -> Self {
        Self {
            mdns: crate::mdns::MDNS,
            ports: Ports::default(),
            stand_ins: false,
            dial: connection::tls(),
            local: Local::default(),
        }
    }
}

impl Where {
    fn allows(&self, host: &str) -> bool {
        !self.stand_ins
            || host
                .parse::<std::net::IpAddr>()
                .is_ok_and(|address| address.is_loopback())
    }
}

impl std::fmt::Debug for Where {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Where")
            .field("mdns", &self.mdns)
            .field("ports", &self.ports)
            .field("local", &self.local)
            .finish_non_exhaustive()
    }
}

/// When the entry's task ends, its devices' do.
struct Running(Arc<Hub>, JoinHandle<()>);

impl Drop for Running {
    fn drop(&mut self) {
        self.1.abort();
        self.0.stop();
    }
}

/// The entry. It is set up at once: devices come as they are found.
pub async fn run(
    components: Arc<Components>,
    entry: Map<String, Value>,
    at: Where,
    ready: ha_core::SetupGuard,
    status: Status,
) {
    let hub = Hub::new(components.clone(), &entry, at);
    let hosts = entry.get("data").and_then(|d| d.get("known_hosts"));
    let hosts = hosts
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    components.follow(&hub.entry_id, Arc::new(Follow(Arc::downgrade(&hub))));
    let _running = Running(
        hub.clone(),
        tokio::spawn(discovery::run(hub.clone(), hosts)),
    );
    status.set(EntryState::Loaded, None);
    ready.done();
    std::future::pending().await
}
