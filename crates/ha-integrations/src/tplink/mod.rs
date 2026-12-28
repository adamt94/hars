//! TP-Link Smart Home: Kasa and Tapo devices on the local network, as HA
//! 2026.6.1's `tplink` integration runs them with python-kasa 0.10.2:
//! plugs, power strips, wall switches, fans, dimmers, bulbs and light strips of
//! both families, IOT ([`iot`], older Kasa) and SMART ([`smart`], Tapo and
//! newer Kasa), over the XOR, AES and KLAP transports ([`wire`]).
//!
//! python-kasa is GPL-3.0-or-later: nothing here is taken from it. The
//! protocols were written from what devices send, and are checked against
//! what HA does with devices made up for the purpose
//! (`scripts/vectors/tplink.py`).
//!
//! The P110M's TPAP transport, newer than that python-kasa, is run by the
//! `tapo` crate ([`tpap`]).
//!
//! Not yet: AES and KLAP over HTTPS; cameras, hubs and what
//! hangs off them, vacuums, chimes and thermostats; a
//! light strip's built-in effects (they are in no reply, only in a table of
//! python-kasa's) and the `tplink.*_effect` services; the firmware
//! features. Their rows are left as HA made them.

mod config_flow;
mod connect;
mod device;
mod entry;
mod hub;
mod iot;
mod smart;
pub(crate) mod tpap;
mod wire;

#[cfg(test)]
mod tests;

pub(crate) use config_flow::HANDLER;
pub use connect::Shared;

use crate::components::Components;
use crate::config_entries::Status;
use serde_json::{Map, Value};
use std::sync::Arc;

pub const DOMAIN: &str = "tplink";
/// In the order HA sets them up.
const PLATFORMS: &[&str] = &[
    "binary_sensor",
    "button",
    "fan",
    "light",
    "number",
    "select",
    "sensor",
    "switch",
];
pub const COMPONENTS: &[&str] = &[
    DOMAIN,
    "binary_sensor",
    "button",
    "fan",
    "light",
    "number",
    "select",
    "sensor",
    "switch",
];

/// Whether an imported entry's device is one `hars` runs.
pub fn entry_supported(entry: &Map<String, Value>) -> bool {
    let params = entry
        .get("data")
        .and_then(|d| d.get("connection_parameters"));
    params
        .and_then(connect::Params::parse)
        .is_none_or(|p| p.supported())
}

/// Start an entry: at start-up, or when a config flow has made it. The
/// components exist before the entry's set-up.
pub(crate) fn spawn(
    components: &Arc<Components>,
    entry: Map<String, Value>,
    shared: &Arc<Shared>,
    status: Status,
) -> tokio::task::JoinHandle<()> {
    let _ = (
        components.buttons(),
        components.fans(),
        components.lights(),
        components.numbers(),
        components.selects(),
        components.switches(),
    );
    let (components, shared) = (components.clone(), shared.clone());
    let ready = components.hass().setup_guard();
    // Only a TPAP plug's entry has its account in a file.
    match entry
        .get("data")
        .is_some_and(|d| d.get("credential_id").is_some())
    {
        true => tokio::spawn(tpap::run(components, entry, shared, status, ready)),
        false => tokio::spawn(entry::run(components, entry, shared, status, ready)),
    }
}
