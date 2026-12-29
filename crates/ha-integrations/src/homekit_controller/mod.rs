//! HomeKit Device: accessories made for Apple Home, paired with Home
//! Assistant instead, as its 2026.6.1 `homekit_controller` integration runs
//! them with aiohomekit 3.2.20 (Apache-2.0). The protocol is
//! [`crate::hap`].
//!
//! Entries made by Home Assistant run on the keys they hold. Of what an
//! accessory has, all but cameras and alarms are entities: [`kinds`] and
//! [`plan`] say which, [`hub`] runs them and [`platforms`] has what the
//! larger ones show and do.
//!
//! [`config_flow`] pairs with an accessory from Settings, and [`finder`]
//! knows where accessories are: an entry follows its own, and reads what it
//! has again when it says that this changed.
//!
//! Not yet: cameras and alarms (their rows are left as Home
//! Assistant made them); accessories on Bluetooth and Thread. The identifiers
//! that Home Assistant itself gave up in 2022 are not migrated: it does
//! that when it last starts before an import.

pub(crate) mod config_flow;
mod entry;
mod finder;
mod hub;
mod kinds;
mod plan;
mod platforms;

#[cfg(test)]
mod flow_tests;
#[cfg(test)]
mod tests;

use crate::components::Components;
use crate::config_entries::Status;
use crate::hap::client::Client;
use crate::hap::verify::Pairing;
pub(crate) use config_flow::{HANDLER, Unclaimed};
pub(crate) use finder::QrCode;
pub use finder::{Names, Shared};
use serde_json::{Map, Value};
use std::sync::Arc;

pub const DOMAIN: &str = "homekit_controller";
/// `IDENTIFIER_ACCESSORY_ID`: the domain of its devices' identifiers.
const ACCESSORY_ID: &str = "homekit_controller:accessory-id";
const PLATFORMS: &[&str] = &[
    "binary_sensor",
    "button",
    "climate",
    "cover",
    "event",
    "fan",
    "humidifier",
    "light",
    "lock",
    "media_player",
    "number",
    "select",
    "sensor",
    "switch",
];
pub const COMPONENTS: &[&str] = &[
    DOMAIN,
    "binary_sensor",
    "button",
    "climate",
    "cover",
    "event",
    "fan",
    "humidifier",
    "light",
    "lock",
    "media_player",
    "number",
    "select",
    "sensor",
    "switch",
];

/// Whether the accessory is reached over IP.
fn supported(data: &Map<String, Value>) -> bool {
    let connection = data.get("Connection").and_then(Value::as_str);
    connection.is_none_or(|c| c == "IP")
}

/// Whether an imported entry's accessory is one `hars` runs.
pub fn entry_supported(entry: &Map<String, Value>) -> bool {
    entry
        .get("data")
        .and_then(Value::as_object)
        .is_none_or(supported)
}

/// Start an entry. The components exist before its set-up.
pub(crate) fn spawn(
    components: &Arc<Components>,
    entry: Map<String, Value>,
    shared: &Shared,
    status: Status,
) -> tokio::task::JoinHandle<()> {
    let _ = (
        components.buttons(),
        components.climates(),
        components.covers(),
        components.fans(),
        components.humidifiers(),
        components.lights(),
        components.locks(),
        components.media_players(),
        components.numbers(),
        components.selects(),
        components.switches(),
    );
    let ready = components.hass().setup_guard();
    let finder = supported(
        entry
            .get("data")
            .and_then(Value::as_object)
            .unwrap_or(&Map::new()),
    )
    .then(|| shared.finder());
    tokio::spawn(entry::run(components.clone(), entry, status, ready, finder))
}

/// `async_remove_entry`: the accessory forgets the pairing, and can be
/// paired again.
pub(crate) async fn unpair(entry: &Map<String, Value>) {
    let Some(data) = entry.get("data").and_then(Value::as_object) else {
        return;
    };
    if supported(data) {
        let title = entry.get("title").and_then(Value::as_str);
        forget(data, title.unwrap_or_default()).await;
    }
}

/// Ends the pairing with these keys.
async fn forget(data: &Map<String, Value>, title: &str) {
    let Some(pairing) = Pairing::parse(data) else {
        return;
    };
    let client = Client::new(pairing, Arc::new(config_flow::place(data)));
    let done = tokio::select! {
        done = client.unpair() => done,
        () = client.run(&|_| {}) => return,
    };
    if let Err(why) = done {
        tracing::warn!(
            "Accessory {title} was removed from hars but could not be unpaired ({why}). \
             It may need resetting before you can use it with HomeKit again"
        );
    }
}
