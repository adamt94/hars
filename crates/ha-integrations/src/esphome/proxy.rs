//! A node as a Bluetooth scanner (`esphome/bluetooth.py` on `bleak-esphome`
//! 3.9.1): what it hears goes to [`crate::bluetooth`].
//!
//! HA has a node send advertisements for as long as it is connected; `hars`
//! only while something needs them, and never in shadow mode, as a node
//! sends them to one client. Not used: nodes older than ESPHome 2023.6,
//! which don't send the advertisements as they are.

use super::client::Command;
use super::proto::{DecodeError, Decoder, DeviceInfoResponse, Encoder, msg};
use crate::bluetooth::{Bluetooth, Scanner};
use crate::config_entries::ConfigEntries;
use serde_json::{Map, Value};
use std::sync::Arc;
use std::time::Duration;
use tokio::time::Instant;

pub const MODE_OPTION: &str = "bluetooth_scanning_mode";
/// `BluetoothScanningMode`, as the options form lists them.
pub const MODES: &[&str] = &["auto", "active", "passive"];
pub const DEFAULT_MODE: &str = "auto";

/// `BluetoothProxyFeature`.
const ACTIVE_CONNECTIONS: u32 = 1 << 1;
const RAW_ADVERTISEMENTS: u32 = 1 << 5;
const STATE_AND_MODE: u32 = 1 << 6;

/// habluetooth's `AutoScanScheduler`: when a node in `auto` first asks
/// devices for the rest of what they say (their names), for how long, and
/// how often.
const FIRST_SWEEP: Duration = Duration::from_secs(240);
const SWEEP: Duration = Duration::from_secs(15);
const SWEEP_EVERY: Duration = Duration::from_secs(12 * 60 * 60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Auto,
    Active,
    Passive,
}

impl Mode {
    /// The entry's option, if it has a valid one.
    fn saved(entry: &Map<String, Value>) -> Option<Self> {
        match entry.get("options")?.get(MODE_OPTION)?.as_str()? {
            "auto" => Some(Self::Auto),
            "active" => Some(Self::Active),
            "passive" => Some(Self::Passive),
            other => {
                tracing::warn!("esphome: unknown scanning mode {other}");
                None
            }
        }
    }
}

/// `bluetooth_proxy_feature_flags_compat`, as far as it is used here. An old
/// node says its features by a version.
fn features(api: (u32, u32), info: &DeviceInfoResponse) -> u32 {
    if api < (1, 9) {
        return 0;
    }
    info.bluetooth_proxy_feature_flags
}

pub struct Proxy {
    scanner: Scanner,
    entries: Option<Arc<ConfigEntries>>,
    entry_id: String,
    /// The mode can be set.
    modes: bool,
    mode: Mode,
    /// The entry has no mode: it gets one from what the node says.
    unsaved: bool,
    listening: bool,
    /// Whether the node was last told to scan actively.
    active: Option<bool>,
    sweeping: bool,
    /// When a sweep starts or ends.
    pub timer: Option<Instant>,
}

impl Proxy {
    /// `async_connect_scanner`. `None` if the node is no Bluetooth proxy.
    pub fn new(
        bluetooth: &Arc<Bluetooth>,
        entries: Option<&Arc<ConfigEntries>>,
        entry_id: &str,
        api: (u32, u32),
        info: &DeviceInfoResponse,
    ) -> Option<Self> {
        let features = features(api, info);
        if features & RAW_ADVERTISEMENTS == 0 {
            if features != 0 || info.legacy_bluetooth_proxy_version != 0 {
                tracing::warn!(
                    "{}: its ESPHome is too old for hars to use its Bluetooth proxy",
                    info.name
                );
            }
            return None;
        }
        let source = match info.bluetooth_mac_address.as_str() {
            "" => &info.mac_address,
            address => address,
        };
        let modes = features & STATE_AND_MODE != 0;
        let connectable = features & ACTIVE_CONNECTIONS != 0;
        let scanner = bluetooth.join(source, connectable, modes, Instant::now())?;
        let entry = entries.and_then(|e| e.get(entry_id));
        let mode = entry.as_ref().and_then(Mode::saved);
        Some(Self {
            scanner,
            entries: entries.cloned(),
            entry_id: entry_id.to_owned(),
            modes,
            mode: mode.unwrap_or(Mode::Auto),
            unsaved: mode.is_none(),
            listening: false,
            active: None,
            sweeping: false,
            timer: None,
        })
    }

    /// Resolves when something else is wanted of it.
    pub async fn changed(&mut self) {
        if self.scanner.want.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
    }

    /// What to send the node, so that it does what is wanted now.
    pub fn settle(&mut self, now: Instant) -> Vec<Command> {
        let want = *self.scanner.want.borrow_and_update();
        let mut out = Vec::new();
        if want.listen != self.listening {
            self.listening = want.listen;
            let was_active = self.active == Some(true);
            (self.sweeping, self.active, self.timer) = (false, None, None);
            if want.listen {
                let mut raw = Vec::new();
                Encoder::new(&mut raw).u32_field(1, 1);
                out.push(Command::Packet(
                    msg::SUBSCRIBE_BLUETOOTH_ADVERTISEMENTS,
                    raw,
                ));
            } else {
                // ESPHome's `unsubscribe_api_connection` leaves the firmware's
                // scan mode unchanged, so restore passive before unsubscribing
                // when an automatic active window was open.
                if self.modes && self.mode == Mode::Auto && was_active {
                    let mut mode = Vec::new();
                    Encoder::new(&mut mode).u32_field(1, 0);
                    out.push(Command::Packet(msg::BLUETOOTH_SCANNER_SET_MODE, mode));
                }
                let stop = msg::UNSUBSCRIBE_BLUETOOTH_ADVERTISEMENTS;
                out.push(Command::Packet(stop, Vec::new()));
            }
        }
        if !self.listening || !self.modes {
            return out;
        }
        if self.mode != Mode::Auto {
            (self.sweeping, self.timer) = (false, None);
        } else if self.timer.is_none() {
            self.timer = Some(now + FIRST_SWEEP);
        } else if self.timer.is_some_and(|at| at <= now) {
            self.sweeping = !self.sweeping;
            let next = if self.sweeping { SWEEP } else { SWEEP_EVERY };
            self.timer = Some(now + next);
        }
        let active = match self.mode {
            Mode::Auto => self.sweeping || want.look,
            mode => mode == Mode::Active,
        };
        if self.active != Some(active) {
            self.active = Some(active);
            let mut mode = Vec::new();
            Encoder::new(&mut mode).u32_field(1, active.into());
            out.push(Command::Packet(msg::BLUETOOTH_SCANNER_SET_MODE, mode));
        }
        out
    }

    /// Whether the message is for it, which it then has read.
    pub fn takes(&mut self, mid: u32, data: &[u8]) -> Result<bool, DecodeError> {
        match mid {
            msg::BLUETOOTH_RAW_ADVERTISEMENTS => {
                let now = Instant::now();
                let mut d = Decoder::new(data);
                while let Some((field, wire)) = d.next_tag()? {
                    match (field, wire) {
                        (1, 2) => self.heard(d.read_bytes()?, now)?,
                        _ => d.skip(wire)?,
                    }
                }
            }
            msg::BLUETOOTH_SCANNER_STATE => self.state(data)?,
            _ => return Ok(false),
        }
        Ok(true)
    }

    fn heard(&self, data: &[u8], now: Instant) -> Result<(), DecodeError> {
        let (mut address, mut rssi, mut raw): (u64, i32, &[u8]) = (0, 0, &[]);
        let mut d = Decoder::new(data);
        while let Some((field, wire)) = d.next_tag()? {
            match (field, wire) {
                (1, 0) => address = d.read_varint()?,
                (2, 0) => {
                    // `sint32`.
                    let v = d.read_varint()? as u32;
                    rssi = (v >> 1) as i32 ^ -((v & 1) as i32);
                }
                (4, 2) => raw = d.read_bytes()?,
                _ => d.skip(wire)?,
            }
        }
        self.scanner.heard(address, rssi, raw, now);
        Ok(())
    }

    /// `_migrate`: an entry without the option gets it from how the node is
    /// configured. The mode is as it was, unless that is passive.
    fn state(&mut self, data: &[u8]) -> Result<(), DecodeError> {
        if !std::mem::take(&mut self.unsaved) {
            return Ok(());
        }
        let mut configured = 0;
        let mut d = Decoder::new(data);
        while let Some((field, wire)) = d.next_tag()? {
            match (field, wire) {
                (3, 0) => configured = d.read_u32()?,
                _ => d.skip(wire)?,
            }
        }
        let name = if configured == 0 {
            self.mode = Mode::Passive;
            "passive"
        } else {
            DEFAULT_MODE
        };
        if let Some(entries) = &self.entries {
            entries.update(&self.entry_id, |entry| {
                let options = entry
                    .entry("options")
                    .or_insert_with(|| Value::Object(Map::new()));
                let Some(options) = options.as_object_mut() else {
                    return false;
                };
                options.insert(MODE_OPTION.into(), name.into());
                true
            });
        }
        Ok(())
    }
}
