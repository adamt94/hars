//! A node as a Bluetooth proxy: a fake one hears a BTHome sensor. The
//! messages are as `aioesphomeapi` 45.3.1 has them.

use super::*;
use crate::bluetooth::advert::uuid;
use crate::bluetooth::{Inbox, Listener, parse_address};
use crate::flow::SOURCE_USER;
use ha_core::EntityId;

const KITCHEN: &str = "A4:C1:38:8D:18:B2";
const SOURCE: &str = "AA:BB:CC:DD:EE:03";
/// Passive scans, connections, raw advertisements, state and mode.
const FEATURES: u32 = 1 | 2 | 32 | 64;
const SUBSCRIBE: Packet = (msg::SUBSCRIBE_BLUETOOTH_ADVERTISEMENTS, Vec::new());

/// `SubscribeBluetoothLEAdvertisementsRequest(flags=1)`.
fn subscribe() -> Packet {
    (SUBSCRIBE.0, vec![8, 1])
}

fn unsubscribe() -> Packet {
    (msg::UNSUBSCRIBE_BLUETOOTH_ADVERTISEMENTS, Vec::new())
}

fn set_mode(active: bool) -> Packet {
    let mode = if active { vec![8, 1] } else { Vec::new() };
    (msg::BLUETOOTH_SCANNER_SET_MODE, mode)
}

struct Listen;

impl Listener for Listen {
    fn heard(&self, inbox: &Inbox) {
        while inbox.take().is_some() {}
    }
}

struct Rig {
    hass: Hass,
    entries: Arc<ConfigEntries>,
    components: Arc<Components>,
    node: FakeNode,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Rig {
    async fn start(features: u32, legacy: u32, options: Value, shadow: bool) -> Self {
        let hass = Hass::new();
        if shadow {
            hass.set_shadow();
        }
        let mut node = minimal_node("proxy", "Proxy", "AA:BB:CC:DD:EE:01", false, None, "");
        let mut e = Encoder::new(&mut node.device_info_pb);
        e.u32_field(11, legacy);
        e.u32_field(15, features);
        e.str_field(18, SOURCE);
        let registry = Registry::in_memory(&hass, Registries::default());
        let components = Components::new(&hass, registry, Profiles::default());
        let entry = json!({
            "entry_id": "e0", "domain": DOMAIN, "title": "Proxy", "version": 1,
            "minor_version": 1, "unique_id": "aa:bb:cc:dd:ee:01", "options": options,
            "data": {"host": "127.0.0.1", "port": 6053, "device_name": "proxy"},
        });
        let entry = entry.as_object().unwrap().clone();
        let entries = ConfigEntries::in_memory(&hass, vec![entry.clone()]);
        let task = tokio::spawn(run(
            components.clone(),
            entry,
            Some(entries.clone()),
            FakeNode::dialer(HashMap::from([(6053, node.clone())])),
            hass.setup_guard(),
            Status::none(),
        ));
        let rig = Self {
            hass,
            entries,
            components,
            node,
            task,
        };
        rig.connected(1).await;
        rig
    }

    /// Wait for the session's `times`th start.
    async fn connected(&self, times: usize) {
        let last = |(mid, _): &&Packet| {
            // In shadow mode there is less to ask for.
            *mid == msg::SUBSCRIBE_HOME_ASSISTANT_STATES_REQUEST
        };
        if !self.hass.is_shadow() {
            yield_until(|| self.node.sent.lock().iter().filter(last).count() >= times).await;
        }
        settle().await;
    }

    /// What the node was told of Bluetooth since it was last asked.
    async fn told(&self) -> Vec<Packet> {
        settle().await;
        let mut sent = self.node.sent.lock();
        let all = std::mem::take(&mut *sent).into_iter();
        let (told, rest) = all
            .partition(|(mid, _)| [subscribe().0, unsubscribe().0, set_mode(true).0].contains(mid));
        *sent = rest;
        told
    }

    fn follow(&self) -> crate::bluetooth::Following {
        let address = parse_address(KITCHEN).unwrap();
        self.components.bluetooth.follow(address, &Arc::new(Listen))
    }

    /// `BluetoothScannerStateResponse`: running, in the mode it has.
    async fn says_configured(&self, active: bool) {
        let mut state = Vec::new();
        let mut e = Encoder::new(&mut state);
        e.u32_field(1, 2);
        e.u32_field(3, active.into());
        self.node.push(msg::BLUETOOTH_SCANNER_STATE, state);
        settle().await;
    }

    fn options(&self) -> Value {
        self.entries.get("e0").unwrap()["options"].clone()
    }
}

async fn settle() {
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
}

/// `BluetoothLERawAdvertisementsResponse` of two devices.
fn advertisements(raw: &[u8]) -> Vec<u8> {
    let mut all = Vec::new();
    for (address, rssi) in [("A4:C1:38:00:00:09", 1_u32), (KITCHEN, 119)] {
        let mut one = vec![8];
        Encoder::new(&mut one).write_varint(parse_address(address).unwrap());
        let mut e = Encoder::new(&mut one);
        // `sint32`: -1 and -60.
        e.u32_field(2, rssi);
        e.u32_field(3, 1);
        e.item(4, raw);
        push_submsg(&mut all, 1, &one);
    }
    all
}

/// BTHome: 25.06 °C.
const RAW: &[u8] = &[0x07, 0x16, 0xd2, 0xfc, 0x40, 0x02, 0xca, 0x09];

#[tokio::test(start_paused = true)]
async fn a_node_tells_of_a_bthome_sensor() {
    let rig = Rig::start(FEATURES, 0, json!({}), false).await;
    // HA saves the address too.
    let data = rig.entries.get("e0").unwrap()["data"].clone();
    assert_eq!(data["bluetooth_mac_address"], SOURCE);
    assert_eq!(rig.told().await, []);
    let entry = json!({
        "entry_id": "b0", "domain": "bthome", "title": "Kitchen", "version": 1,
        "minor_version": 1, "unique_id": KITCHEN, "data": {}, "options": {},
    });
    let entry = entry.as_object().unwrap().clone();
    let bthome = crate::spawn_bthome(&rig.components, entry, Status::none());
    assert_eq!(rig.told().await, [subscribe(), set_mode(false)]);
    let push = |raw: &[u8]| {
        let all = advertisements(raw);
        rig.node.push(msg::BLUETOOTH_RAW_ADVERTISEMENTS, all);
    };
    push(RAW);
    settle().await;
    let id = EntityId::parse("sensor.bthome_sensor_18b2_temperature").unwrap();
    let shown = || rig.hass.states().get(&id).unwrap().state.to_string();
    assert_eq!(shown(), "25.06");
    let last = rig
        .components
        .bluetooth
        .last(parse_address(KITCHEN).unwrap());
    let last = last.unwrap();
    assert_eq!((last.rssi, last.source.as_str()), (-60, SOURCE));
    assert_eq!(last.service_data[0].0, uuid(0xfcd2));
    // Nobody follows the other.
    push(&RAW[..7]);
    settle().await;
    assert_eq!(shown(), "25.06");
    bthome.abort();
    assert_eq!(rig.told().await, [unsubscribe()]);
}

#[tokio::test(start_paused = true)]
async fn a_node_in_auto_asks_for_names_now_and_then() {
    let options = json!({"bluetooth_scanning_mode": "auto"});
    let rig = Rig::start(FEATURES, 0, options, false).await;
    let following = rig.follow();
    assert_eq!(rig.told().await, [subscribe(), set_mode(false)]);
    let after = async |seconds: u64| {
        tokio::time::sleep(Duration::from_secs(seconds)).await;
        rig.told().await
    };
    assert_eq!(after(239).await, []);
    assert_eq!(after(2).await, [set_mode(true)]);
    assert_eq!(after(15).await, [set_mode(false)]);
    assert_eq!(after(12 * 60 * 60 - 5).await, []);
    assert_eq!(after(10).await, [set_mode(true)]);
    drop(following);
    // Dropping during an automatic active sweep restores passive before unsubscribing.
    assert_eq!(rig.told().await, [set_mode(false), unsubscribe()]);
    assert_eq!(after(24 * 60 * 60).await, []);
}

#[tokio::test(start_paused = true)]
async fn a_node_scans_actively_while_a_flow_looks() {
    for (mode, expected_start, expected_stop) in [
        ("auto", true, vec![set_mode(false), unsubscribe()]),
        ("active", true, vec![unsubscribe()]),
        ("passive", false, vec![unsubscribe()]),
    ] {
        let options = json!({"bluetooth_scanning_mode": mode});
        let rig = Rig::start(FEATURES, 0, options, false).await;
        let bluetooth = rig.components.bluetooth.clone();
        let look = tokio::spawn(async move { bluetooth.look().await });
        assert_eq!(
            rig.told().await,
            [subscribe(), set_mode(expected_start)],
            "{mode}"
        );
        rig.node
            .push(msg::BLUETOOTH_RAW_ADVERTISEMENTS, advertisements(RAW));
        assert_eq!(look.await.unwrap().len(), 2);
        assert_eq!(rig.told().await, expected_stop, "{mode}");
    }
}

#[tokio::test(start_paused = true)]
async fn an_entry_takes_the_nodes_mode_over() {
    let kept = json!({"allow_service_calls": true});
    for (active, mode) in [(true, "auto"), (false, "passive")] {
        let rig = Rig::start(FEATURES, 0, kept.clone(), false).await;
        let _following = rig.follow();
        settle().await;
        rig.says_configured(active).await;
        let expected = json!({"allow_service_calls": true, "bluetooth_scanning_mode": mode});
        assert_eq!(rig.options(), expected);
        // Only once: a user can choose another.
        rig.says_configured(!active).await;
        assert_eq!(rig.options(), expected);
        rig.told().await;
        tokio::time::sleep(Duration::from_secs(250)).await;
        let sweeps = if active { vec![set_mode(true)] } else { vec![] };
        assert_eq!(rig.told().await, sweeps, "{mode}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_node_that_reconnects_is_asked_again() {
    let rig = Rig::start(FEATURES, 0, json!({}), false).await;
    let _following = rig.follow();
    assert_eq!(rig.told().await, [subscribe(), set_mode(false)]);
    rig.node.drop_active();
    yield_until(|| !rig.components.bluetooth.has_modes(SOURCE)).await;
    tokio::time::sleep(Duration::from_secs(5)).await;
    rig.connected(2).await;
    assert!(rig.components.bluetooth.has_modes(SOURCE));
    assert_eq!(rig.told().await, [subscribe(), set_mode(false)]);
}

#[tokio::test(start_paused = true)]
async fn nodes_that_are_no_proxies_and_shadows_are_not_asked() {
    let none = json!({});
    for (features, legacy, shadow) in [
        (0, 0, false),
        // Only parsed advertisements, before ESPHome 2023.6.
        (1 | 2, 5, false),
        (FEATURES, 0, true),
    ] {
        let rig = Rig::start(features, legacy, none.clone(), shadow).await;
        let _following = rig.follow();
        assert_eq!(rig.told().await, [], "{features} {shadow}");
        assert!(rig.components.bluetooth.look().await.is_empty());
    }
    // One whose mode can't be set isn't told any.
    let rig = Rig::start(1 | 32, 0, none, false).await;
    let _following = rig.follow();
    assert_eq!(rig.told().await, [subscribe()]);
    tokio::time::sleep(Duration::from_secs(300)).await;
    assert_eq!(rig.told().await, []);
}

/// The options offer the mode of a node that is there and has one.
#[tokio::test(start_paused = true)]
async fn the_options_offer_the_scanning_mode() {
    for (features, offered) in [(FEATURES, true), (1 | 32, false)] {
        let rig = Rig::start(features, 0, json!({}), false).await;
        let flows = Manager::new(
            &rig.hass,
            rig.entries.clone(),
            rig.components.clone(),
            Endpoints::default(),
            Vec::new(),
            None,
        );
        let flows = flows.unwrap();
        assert!(flows.init(DOMAIN, SOURCE_USER).await.is_ok());
        let form = flows.init_options("e0").await.unwrap();
        let FlowResult::Form { schema, .. } = form else {
            panic!("{form:?}");
        };
        let schema = crate::flow::schema_json(schema.as_deref());
        let mode = json!({
            "name": "bluetooth_scanning_mode", "required": true, "default": "auto",
            "selector": {"select": {
                "options": ["auto", "active", "passive"], "mode": "dropdown",
                "translation_key": "bluetooth_scanning_mode", "custom_value": false,
                "multiple": false, "sort": false,
            }},
        });
        assert_eq!(schema.as_array().unwrap().get(2), offered.then_some(&mode));
    }
}
