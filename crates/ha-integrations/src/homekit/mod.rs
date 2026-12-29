//! HomeKit Bridge: Home Assistant's entities in Apple Home, as its 2026.6.1
//! `homekit` integration serves them with HAP-python 5.0.0 (Apache-2.0).
//! The protocol is [`crate::hap`].
//!
//! An entry that Home Assistant made keeps its pairings: its keys, and the
//! numbers its accessories are known by ([`ids`]), are read from its files
//! and kept there. [`bridge`] has the accessories, [`kinds`] what each does,
//! with a file for each of the larger ones, [`about`] what it says of
//! itself, and [`server`] talks to the controllers.
//!
//! [`config_flow`] adds one in Settings, and [`qr`] draws its setup code.
//! [`actions`] are what automations can do with the bridges.
//!
//! Not yet: cameras (they are left out, with their numbers kept); buttons of
//! devices; `homekit` in `configuration.yaml`.

mod about;
mod actions;
mod alarm;
mod bridge;
mod climate;
pub(crate) mod config_flow;
mod cover;
mod fan;
#[cfg(test)]
mod flow_tests;
mod humidifier;
mod ids;
mod kinds;
mod light;
mod media;
mod qr;
mod server;
#[cfg(test)]
mod tests;

use crate::components::Components;
use crate::config_entries::{ConfigEntries, EntryState, Status};
use crate::hap::announce::{self, Said};
use crate::homekit_controller::{QrCode, Shared};
use actions::Listed;
pub(crate) use actions::Live;
pub use actions::Reload;
use base64::Engine;
use bridge::Bridge;
pub(crate) use config_flow::is_free;
use ha_core::{Hass, SetupGuard};
use ha_registry::{DeviceInfo, Registries, format_mac};
use serde_json::{Map, Value, json};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::watch;

pub const DOMAIN: &str = "homekit";
pub const COMPONENTS: &[&str] = &[DOMAIN];

/// The installation's own id, part of the host name that is announced.
pub const UUID_KEY: &str = "core.uuid";
/// `DEFAULT_PORT`.
const PORT: u16 = 21063;
/// The port may still be the bridge's own from before it was reloaded.
const BINDS: u32 = 10;
/// `BRIDGE_SERIAL_NUMBER`.
const SERIAL: &str = "homekit.bridge";
/// `CONFIG_OPTIONS`: a YAML entry has them in its data.
const OPTIONS: [&str; 4] = ["filter", "entity_config", "mode", "devices"];

/// An entry's integration, by its id.
type DomainOf = dyn Fn(&str) -> Option<String> + Send + Sync;

/// Start an entry.
pub(crate) fn spawn(
    components: &Arc<Components>,
    entry: Map<String, Value>,
    shared: &Arc<Shared>,
    status: Status,
) -> tokio::task::JoinHandle<()> {
    let ready = components.hass().setup_guard();
    actions::register(components, shared);
    let (components, shared) = (components.clone(), shared.clone());
    tokio::spawn(async move {
        if let Err(why) = run(&components, entry, &shared, &status, ready).await {
            tracing::error!("homekit: {why}");
        }
    })
}

/// `_async_import_options_from_data_if_missing`.
fn import_options(entries: &ConfigEntries, entry_id: &str) {
    entries.update(entry_id, |entry| {
        let mut moved = Vec::new();
        if let Some(data) = entry.get("data").and_then(Value::as_object) {
            let options = entry.get("options").and_then(Value::as_object);
            let missing = |key: &&&str| options.is_none_or(|o| !o.contains_key(**key));
            for key in OPTIONS.iter().filter(missing) {
                if let Some(value) = data.get(*key) {
                    moved.push((*key, value.clone()));
                }
            }
        }
        for (key, value) in &moved {
            if let Some(data) = entry.get_mut("data").and_then(Value::as_object_mut) {
                data.remove(*key);
            }
            let options = entry.entry("options").or_insert_with(|| json!({}));
            if let Some(options) = options.as_object_mut() {
                options.insert((*key).into(), value.clone());
            }
        }
        !moved.is_empty()
    });
}

/// The installation's own id (`instance_id.async_get`), made if there is
/// none.
fn instance_id(config_dir: &Path) -> String {
    let _one = bridge::FILES.lock();
    let store = ha_core::storage::Store::new(config_dir, UUID_KEY, 1, 1, true);
    let known = store.load::<Value>().ok().flatten();
    let known = known.and_then(|v| Some(v.get("uuid")?.as_str()?.to_owned()));
    known.unwrap_or_else(|| {
        let id = {
            // `uuid.uuid4()`.
            let random = rand::random::<u128>() & !(0xf << 76) & !(0x3 << 62);
            format!("{:032x}", random | 4 << 76 | 2 << 62)
        };
        // A file that can't be read isn't written over.
        if !store.path().exists()
            && let Err(e) = store.save(&json!({"uuid": id}))
        {
            tracing::error!("saving {}: {e}", store.path().display());
        }
        id
    })
}

/// The addresses under `key`: one, or a list. One that can't be used isn't
/// left out: without it the bridge might listen everywhere.
fn addresses(data: &Value, key: &str) -> Result<Vec<SocketAddr>, String> {
    let all = match data.get(key) {
        Some(Value::Array(all)) => all.as_slice(),
        Some(Value::Null) | None => &[],
        Some(one) => std::slice::from_ref(one),
    };
    let read = |one: &Value| {
        let text = one.as_str()?;
        if let Ok(address) = text.parse::<IpAddr>() {
            return Some(SocketAddr::new(address, 0));
        }
        // With the interface it is on, which the system knows the number
        // of. A name isn't looked up.
        let (address, _) = text.split_once('%')?;
        address.parse::<Ipv6Addr>().ok()?;
        let mut found = (text, 0).to_socket_addrs().ok()?;
        // macOS says 0 for one that isn't there.
        found.find(|a| matches!(a, SocketAddr::V6(a) if a.scope_id() != 0))
    };
    let all = all.iter().map(|one| {
        let why = || format!("{key} {one} is no address of this machine");
        read(one).ok_or_else(why)
    });
    all.collect()
}

/// The port is its own, but nobody can connect yet.
fn take(at: SocketAddr) -> std::io::Result<socket2::Socket> {
    use socket2::{Domain, Socket, Type};
    let socket = Socket::new(Domain::for_address(at), Type::STREAM, None)?;
    if at.is_ipv6() {
        // IPv4 has a listener of its own.
        socket.set_only_v6(true)?;
    }
    #[cfg(unix)]
    socket.set_reuse_address(true)?;
    socket.set_nonblocking(true)?;
    socket.bind(&at.into())?;
    Ok(socket)
}

fn listen(at: SocketAddr) -> std::io::Result<TcpListener> {
    let socket = take(at)?;
    socket.listen(128)?;
    TcpListener::from_std(socket.into())
}

async fn bind(at: SocketAddr) -> Result<TcpListener, String> {
    let mut tries = 1;
    loop {
        match listen(at) {
            Ok(listener) => return Ok(listener),
            Err(e) if tries == BINDS => {
                return Err(format!("Port {} can't be used: {e}", at.port()));
            }
            Err(_) => tries += 1,
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// `AccessoryMDNSServiceInfo`.
fn said(bridge: &Bridge, host: &str, addresses: &[IpAddr], port: u16) -> Said {
    let (category, name) = bridge.face();
    let mut plain = String::with_capacity(name.len());
    for c in name.chars() {
        match c {
            c if c.is_ascii_alphanumeric() || c == '-' => plain.push(c),
            _ if plain.ends_with(' ') => {}
            _ => plain.push(' '),
        }
    }
    let name = plain.trim_matches([' ', '-']);
    let of = bridge.host.lock();
    let digits: String = of.mac.chars().filter(|c| *c != ':').collect();
    let hash = format!("{}{}", of.setup_id, of.mac);
    let hash = ring::digest::digest(&ring::digest::SHA512, hash.as_bytes());
    let hash = base64::engine::general_purpose::STANDARD.encode(&hash.as_ref()[..4]);
    Said {
        name: format!("{name} {}", &digits[digits.len().saturating_sub(6)..]),
        host: host.to_owned(),
        addresses: addresses.to_vec(),
        port,
        text: vec![
            format!("md={name}"),
            "pv=1.1".into(),
            format!("id={}", of.mac),
            format!("c#={}", of.version),
            "s#=1".into(),
            "ff=0".into(),
            format!("ci={category}"),
            format!("sf={}", u8::from(!of.paired())),
            format!("sh={hash}"),
        ],
    }
}

/// The pairing code, among the user's notifications while it is wanted.
struct Code<'a> {
    hass: &'a Hass,
    entry_id: &'a str,
    shared: &'a Shared,
    shown: bool,
}

impl Code<'_> {
    /// `async_show_setup_message` and `async_dismiss_setup_message`.
    fn show(&mut self, bridge: &Bridge) {
        let code = {
            let host = bridge.host.lock();
            (!host.paired()).then(|| (host.code.clone(), host.setup_id.clone()))
        };
        if code.is_some() == self.shown {
            return;
        }
        self.shown = code.is_some();
        let all = self.hass.notifications();
        let Some(code) = code else {
            all.dismiss(self.entry_id);
            self.shared.hide_code(self.entry_id);
            return;
        };
        let (code, setup_id) = code;
        let (category, name) = bridge.face();
        let name = about::friendly(&bridge.wanted.title, &name);
        let svg = qr::uri(category, &code, &setup_id).and_then(|uri| qr::svg(&uri));
        let (scan, image) = match svg {
            Some(svg) => {
                let secret = format!(
                    "{:032x}{:032x}",
                    rand::random::<u128>(),
                    rand::random::<u128>()
                );
                let id = self.entry_id;
                let image = format!("![image](/api/homekit/pairingqr?{id}-{secret})");
                self.shared.show_code(QrCode {
                    entry_id: id.to_owned(),
                    secret,
                    svg,
                });
                ("scan the QR code or ", image)
            }
            // Its setup id isn't one that can be said in one.
            None => ("", String::new()),
        };
        let message = format!(
            "To set up {name} in the Home App, {scan}enter the following code:\n### {code}\n{image}"
        );
        let id = Some(self.entry_id.into());
        // Its id is a text, which any can be.
        let _ = all.create(self.hass, &message, Some("HomeKit Pairing"), id);
    }
}

impl Drop for Code<'_> {
    fn drop(&mut self) {
        if self.shown {
            self.hass.notifications().dismiss(self.entry_id);
            self.shared.hide_code(self.entry_id);
        }
    }
}

/// `_async_register_bridge`: with it, `homekit_controller` knows the bridge
/// for its own.
fn register(components: &Components, bridge: &Bridge) {
    let Some(registry) = components.registry() else {
        return;
    };
    let entry_id = bridge.entry_id.as_str();
    let mac = format_mac(&bridge.host.lock().mac);
    let connection = json!(["mac", mac]);
    let identifier = json!([DOMAIN, entry_id, SERIAL]);
    let old: Vec<_> = registry
        .snapshot()
        .devices
        .iter()
        .filter(|d| d.config_entries.iter().any(|e| e == entry_id))
        .filter(|d| !d.identifiers.contains(&identifier) || !d.connections.contains(&connection))
        .map(|d| d.id.clone())
        .collect();
    for id in old {
        registry.remove_device_entry(&id, entry_id);
    }
    registry.get_or_create_device(DeviceInfo {
        config_entry_id: entry_id.to_owned(),
        identifiers: vec![identifier],
        connections: vec![connection],
        entry_type: Some("service".into()),
        manufacturer: Some("Home Assistant".into()),
        model: Some(bridge.model().into()),
        name: Some(about::friendly(&bridge.wanted.title, &bridge.face().1)),
        typed: true,
        ..DeviceInfo::default()
    });
}

/// `Err` says why it isn't served.
async fn run(
    components: &Arc<Components>,
    mut entry: Map<String, Value>,
    shared: &Shared,
    status: &Status,
    ready: SetupGuard,
) -> Result<(), String> {
    let hass = components.hass();
    if let Some((entries, id)) = status.entry() {
        import_options(entries, id);
        entry = entries.get(id).unwrap_or(entry);
    }
    let wanted = bridge::Wanted::parse(&entry).map_err(|why| {
        status.set(EntryState::SetupError, None);
        format!("the filter of a bridge isn't valid: {why}")
    })?;
    let id = entry.get("entry_id").and_then(Value::as_str);
    let id = id.unwrap_or_default().to_owned();
    status.set(EntryState::Loaded, None);
    drop(ready);
    if hass.is_shadow() {
        // Home Assistant is serving it.
        return Ok(());
    }
    let dir = status.entry().and_then(|(entries, _)| entries.config_dir());
    let dir: PathBuf = dir.ok_or("It has nowhere to keep its keys")?;
    hass.wait_started().await;

    let mut changes = hass.subscribe_state_changes();
    let states = std::mem::take(&mut changes.snapshot);
    let entries = status.entry().map(|(entries, _)| entries.clone());
    let domain_of = move |id: &str| {
        let entry = entries.as_ref()?.get(id)?;
        entry.get("domain")?.as_str().map(str::to_owned)
    };
    let domain_of: Arc<DomainOf> = Arc::new(domain_of);
    let registries: Arc<Registries> = components.registries();
    let (of, inner, names) = (domain_of.clone(), hass.clone(), shared.names());
    let data = Value::Object(entry.clone())["data"].take();
    let running = Arc::new(AtomicBool::new(true));
    let _running = bridge::Running(running.clone());
    let built = tokio::task::spawn_blocking(move || {
        let host = format!("{}-hap.local.", instance_id(&dir));
        let bridge = Bridge::load(&inner, wanted, id, dir, names, running)?;
        let any = bridge.build(&states, &registries, &*of);
        Ok::<_, String>((Arc::new(bridge), host, any))
    });
    let (bridge, host, any) = built.await.map_err(|e| e.to_string())??;
    if !any {
        return Ok(());
    }
    register(components, &bridge);

    let mdns = shared.mdns();
    let port = data.get("port").and_then(Value::as_u64);
    let port = port.and_then(|p| u16::try_from(p).ok()).unwrap_or(PORT);
    let mut at = addresses(&data, "ip_address")?;
    let mut known = addresses(&data, "advertise_ip")?;
    if !mdns.ip().is_multicast() {
        // A debug build with a stand-in keeps to the machine.
        at.retain(|a| a.ip().is_loopback());
        if at.is_empty() {
            at = vec![(Ipv4Addr::LOCALHOST, 0).into()];
        }
    }
    let mut serving = tokio::task::JoinSet::new();
    if at.is_empty() {
        // `_DEFAULT_BIND`. Not every machine has IPv6.
        at = vec![(Ipv4Addr::UNSPECIFIED, 0).into()];
        let six = SocketAddr::from((Ipv6Addr::UNSPECIFIED, port));
        match listen(six) {
            Ok(listener) => _ = serving.spawn(server::serve(bridge.clone(), listener)),
            Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => at.push(six),
            Err(e) => tracing::debug!("homekit: no IPv6: {e}"),
        }
    }
    // Where it says it is: as it is told to, or where it listens.
    if known.is_empty() {
        known.clone_from(&at);
    }
    let known: Vec<IpAddr> = known.iter().map(SocketAddr::ip).collect();
    for mut address in at {
        address.set_port(port);
        let listener = bind(address).await?;
        serving.spawn(server::serve(bridge.clone(), listener));
    }
    bridge.count();
    let _ = bridge.save().await;
    let what = watch::Sender::new(said(&bridge, &host, &known, port));
    serving.spawn(announce::run(mdns, what.subscribe()));
    let entry_id = bridge.entry_id.clone();
    let mut code = Code {
        hass,
        entry_id: &entry_id,
        shared,
        shown: false,
    };
    code.show(&bridge);
    let live = Live {
        bridge: bridge.clone(),
        components: components.clone(),
        domain_of: domain_of.clone(),
    };
    let _listed = Listed::new(shared, live);

    loop {
        let due = bridge.next_due();
        tokio::select! {
            event = changes.recv() => {
                let Some(event) = event else { return Ok(()) };
                let Some(again) = bridge.state_changed(&event) else {
                    continue;
                };
                let (this, of) = (bridge.clone(), domain_of.clone());
                let registries = components.registries();
                let renewed = tokio::task::spawn_blocking(move || {
                    this.renew(&again, &registries, &*of);
                    this.count()
                });
                if renewed.await.unwrap_or(false) {
                    bridge.save();
                    what.send_replace(said(&bridge, &host, &known, port));
                }
            }
            () = async { tokio::time::sleep_until(due.unwrap_or_else(tokio::time::Instant::now)).await },
                if due.is_some() => bridge.run_due(),
            () = bridge.sooner.notified() => {}
            () = bridge.changed.notified() => {
                what.send_replace(said(&bridge, &host, &known, port));
                if bridge.show_again.swap(false, Ordering::AcqRel) {
                    code.shown = false;
                }
                code.show(&bridge);
            }
        }
    }
}

/// `async_remove_entry`: its files go with it.
pub(crate) async fn forget(entries: &ConfigEntries, entry_id: &str) {
    let Some(dir) = entries.config_dir() else {
        return;
    };
    let entry_id = entry_id.to_owned();
    let _ = tokio::task::spawn_blocking(move || remove_files(&dir, &entry_id)).await;
}

/// Its bridge was stopped, but may still be writing.
fn remove_files(dir: &Path, entry_id: &str) {
    let _one = bridge::FILES.lock();
    let files = [
        bridge::state_file(dir, entry_id),
        ids::aid_store(dir, entry_id).path().to_owned(),
        ids::iid_store(dir, entry_id).path().to_owned(),
    ];
    for file in files {
        match std::fs::remove_file(&file) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                tracing::warn!("removing {}: {e}", file.display());
            }
            _ => {}
        }
    }
}

/// What a store that belongs to an entry is: whether it is for the user
/// alone, and its version. `None` for any other.
pub fn store(key: &str) -> Option<(bool, u32)> {
    match key.strip_prefix("homekit.")?.rsplit_once('.')? {
        // It has the keys, and no version.
        (_, "state") => Some((true, 1)),
        (_, "aids") => Some((false, 1)),
        (_, "iids") => Some((false, 2)),
        _ => None,
    }
}

/// Whether the bridge could start on its store `key` in `config`. For
/// `hars import`, before it replaces anything.
pub fn check_store(config: &Path, key: &str) -> bool {
    let of = key
        .strip_prefix("homekit.")
        .and_then(|k| k.rsplit_once('.'));
    let Some((entry_id, what)) = of else {
        return true;
    };
    match what {
        "state" => std::fs::read(bridge::state_file(config, entry_id))
            .ok()
            .and_then(|file| serde_json::from_slice(&file).ok())
            .is_some_and(|file| crate::hap::host::Host::load(&file).is_some()),
        "aids" => ids::Aids::load(&ids::aid_store(config, entry_id)).is_ok(),
        "iids" => ids::Iids::open(config, entry_id).is_ok(),
        _ => true,
    }
}
