//! The MQTT client (`client.py` on paho-mqtt 2.1.0) and what it feeds:
//! discovery (`discovery.py`) and the discovered entities (`entity.py`).
//!
//! One task per entry owns everything: the connection, HA's
//! subscriptions, the discovered entities and their timers. It sleeps on
//! the socket, its command channel (`mqtt.publish` and entity service
//! calls), automation subscription changes and its next deadline. Nothing
//! wakes it otherwise.
//!
//! What matches HA:
//! - **Connecting.** A clean session (clean start on MQTT 5) with the
//!   entry's client id (else a random 22-character one, kept for the
//!   client's life), keepalive, username and password, and the will. A
//!   connection lost is tried again 10 s later, then every 10 s
//!   (`RECONNECT_INTERVAL_SECONDS`); a first connection that fails is
//!   tried again at once, then every 10 s. A broker that refuses the
//!   credentials (or authorisation) is not tried again. While
//!   disconnected every entity is unavailable.
//! - **Subscriptions.** HA's, with its debounce (0.5 s until the birth
//!   message, 0.1 s after; 0.1 s for unsubscribes): a wildcard filter one
//!   `SUBSCRIBE` each, with its MQTT 5 subscription identifier (from 2,
//!   in the order subscribed, reused when released), the others together
//!   (500 at most) with identifier 1; on reconnect every topic again (the
//!   plain ones sorted), at its highest QoS. A subscription takes a
//!   retained message once per topic; a message reaches a wildcard
//!   subscription only if it carries that subscription's identifier.
//!   Packet ids count as paho's (every publish, subscribe and unsubscribe
//!   takes one, QoS 0 too).
//! - **The birth message**, once HA has started and discovery has been
//!   quiet for 5 s (`DISCOVERY_COOLDOWN`), after the debounced
//!   subscriptions; again after each reconnect.
//! - **Discovery**: the 64 subscriptions of `<prefix>/<component>/+/config`,
//!   `…/+/+/config` and `<prefix>/device/…`, in HA's order; new, changed,
//!   unchanged and empty payloads as `async_process_discovery_payload`.
//! - **`mqtt.publish`** ([`register_publish`]): HA's schema and errors;
//!   QoS 1 and 2 wait for the broker's acknowledgement (10 s at most,
//!   then a warning, as HA).
//!
//! Deliberate differences: HA's integration-discovery subscriptions
//! (`tasmota/discovery/#`, `dsmr/#`, … from other integrations'
//! manifests) aren't made, so packet ids and subscription identifiers
//! after the discovery subscriptions differ from HA's by those; a
//! `PINGREQ` goes out after `keepalive` seconds in which nothing was sent
//! or nothing received (paho sends one every `keepalive` seconds whatever
//! else was sent: its send time moves only on a ping), so `hars` pings
//! less, never later than the broker needs; the subscriptions of one
//! debounce go out without waiting for each `SUBACK` (HA waits for each
//! wildcard one before the next); only UTF-8 entity payloads are decoded (an entity's other
//! `encoding` is read as UTF-8). Dropping the last state topic on
//! rediscovery unsubscribes it. HA's MqttEntity skips subscription
//! preparation with an empty topic set and can keep the old callback.
//!
//! Known gap: while a write waits on a broker that has stopped reading
//! (up to the keepalive, then the connection is dropped), the entity
//! timers (`off_delay`, `expire_after`) and the actions' 10 s wait for an
//! acknowledgement wait with it, including that of a QoS 0 publish whose
//! write then fails (HA's starts when paho queues it).

use super::actuators::{Actuator, Operation, State as ActuatorState, Topic as ActuatorTopic};
use super::controls::Reading;
use super::discovery::{self, Dropped, Found};
use super::entity::{self, Domain, Mode, Platform};
use super::packet::{self, Incoming, Version};
use super::platforms::{self, Action, Handle, LightNative, Recent};
use super::{Config, Message};
use crate::components::Components;
use crate::config_entries::{EntryState, Status};
use ha_core::template::{Mode as TplMode, Render, Var, Vars};
use ha_core::{CoreState, EntityId, Hass, ServiceError, SetupGuard};
use ha_mqtt::bytes_literal;
pub use ha_mqtt::matches;
use serde_json::{Map, Value, json};
use smol_str::SmolStr;
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadHalf, WriteHalf};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot};
use tokio::time::{Instant, sleep_until, timeout};

/// `MQTT_TIMEOUT`: a connection attempt's time.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
pub const INITIAL_SUBSCRIBE_COOLDOWN: Duration = Duration::from_millis(500);
pub const SUBSCRIBE_COOLDOWN: Duration = Duration::from_millis(100);
pub const UNSUBSCRIBE_COOLDOWN: Duration = Duration::from_millis(100);
pub const TIMEOUT_ACK: Duration = Duration::from_secs(10);
pub const RECONNECT_INTERVAL: Duration = Duration::from_secs(10);
pub const DISCOVERY_COOLDOWN: Duration = Duration::from_secs(5);
const MAX_SUBSCRIBES_PER_CALL: usize = 500;
/// An entity timer this far off is one that never fires: 100 years.
const HORIZON: Duration = Duration::from_secs(100 * 365 * 86400);
/// `MAX_LENGTH_STATE_STATE`.
const MAX_STATE: usize = 255;
/// QoS 2 messages a broker hasn't released yet, held at most this many
/// bytes (paho holds any number); past it the broker is in breach of the
/// protocol and the connection is dropped.
pub const INCOMING_BYTES: usize = 1 << 20;
/// What a held QoS 2 message costs beyond its topic and payload: its map
/// entry, its identifiers and the two allocations' headers.
const INCOMING_ENTRY: usize =
    std::mem::size_of::<(u16, (String, Vec<u8>, bool, packet::Ids))>() + 32;
/// paho's `max_inflight_messages` (HA keeps its default): QoS 1 and 2
/// messages sent and not yet acknowledged, at most; the rest wait.
const MAX_INFLIGHT: usize = 20;
/// The topics and payloads of QoS 1 and 2 messages kept for the broker, at
/// most: past it a publish fails as paho's does when its queue is full.
/// (paho has no bound but the 65,535 packet ids.)
pub const OUTBOUND_BYTES: usize = 16 << 20;
/// `mqtt.publish` calls waiting for the client: a caller past these waits
/// its turn.
const COMMANDS: usize = 64;

/// A connection to a broker: TCP in `hars`, an in-memory pipe in tests.
pub trait Stream: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Stream for T {}

/// How a connection is opened.
pub type Dial = Arc<
    dyn Fn(String, u16) -> Pin<Box<dyn Future<Output = std::io::Result<Box<dyn Stream>>> + Send>>
        + Send
        + Sync,
>;

/// Plain TCP, as paho opens it (no Nagle: paho sets `TCP_NODELAY`).
pub fn tcp() -> Dial {
    Arc::new(|host, port| {
        Box::pin(async move {
            let stream = TcpStream::connect((host.as_str(), port)).await?;
            let _ = stream.set_nodelay(true);
            Ok(Box::new(stream) as Box<dyn Stream>)
        })
    })
}

/// Authenticate the broker inside the existing connection timeout.
pub(super) fn tls(dial: Dial, tls: ha_http::stream::Tls) -> Dial {
    Arc::new(move |host, port| {
        let open = dial(host.clone(), port);
        let tls = tls.clone();
        Box::pin(async move {
            let stream = tls.handshake(host, open.await?).await?;
            Ok(Box::new(stream) as Box<dyn Stream>)
        })
    })
}

/// A request to the client.
#[derive(Debug)]
pub enum Command {
    Publish {
        topic: String,
        payload: Vec<u8>,
        qos: u8,
        retain: bool,
        expiry: Option<u32>,
        reply: oneshot::Sender<Result<(), ServiceError>>,
    },
    /// A service call for a discovered entity.
    Entity {
        serial: u64,
        entity_id: EntityId,
        action: Action,
        reply: oneshot::Sender<Result<(), ServiceError>>,
    },
}

/// Who waits for a publish: the caller, and the entity command that
/// resumes once the publish is done (`async_publish` returned).
pub(crate) struct Reply {
    tx: oneshot::Sender<Result<(), ServiceError>>,
    then: Option<Then>,
}

/// The rest of a switch's or light's `async_turn_on`/`async_turn_off`,
/// for the entity that published (its slot and serial: one removed
/// meanwhile, or another in its slot, is left alone, as HA writes no
/// state for a removed entity).
pub(crate) struct Then {
    e: usize,
    serial: u64,
    change: Change,
}

impl Reply {
    fn plain(tx: oneshot::Sender<Result<(), ServiceError>>) -> Reply {
        Reply { tx, then: None }
    }
}

/// What an optimistic entity assumes after a command's publish, if it is
/// optimistic then (HA reads `_optimistic` after the await).
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Change {
    Climate(super::climate::Command),
    Basic(Box<super::basic::Update>),
    Notified(Box<ha_core::Context>),
    Vacuum,
    Recorded,
    Operate(Operation),
    Switch(bool),
    /// `staged`: it was optimistic when the command was sent, and took
    /// the command's attributes then (so it is written either way).
    LightOn {
        staged: bool,
    },
    LightOff,
    TemplateLight,
}

/// `try_connection` with MQTT 5: the broker takes a v5 `CONNECT` (no will,
/// keepalive 60) within 5 s. The connection is closed with a
/// `DISCONNECT`.
pub async fn try_v5(config: &Config, dial: &Dial) -> bool {
    try_connection(
        dial,
        &Probe {
            broker: &config.broker,
            port: config.port,
            version: Version::V5,
            client_id: config.client_id.as_deref(),
            username: config.username.as_deref(),
            password: config.password.as_deref(),
        },
    )
    .await
}

/// Past this, what a broker sends the connection test is not taken as a
/// `CONNACK` (one is a few bytes; MQTT 5's properties, user properties
/// among them, can make it longer, though never near this). paho has no
/// bound; `hars` keeps one so a peer can't fill memory for 5 s.
const PROBE_BYTES: usize = 64 << 10;

/// The client id paho sends for `client_id`: `None` for a random one.
/// paho makes one for MQTT 3.1 when it is given none or `""` (3.1 brokers
/// need an id); on 3.1.1 and 5 `""` is sent as it is.
pub(crate) fn client_id_for(client_id: Option<&str>, version: Version) -> Option<&str> {
    match client_id {
        Some("") if version == Version::V31 => None,
        id => id,
    }
}

/// What `try_connection` connects with (the rest is paho's defaults).
#[derive(Debug, Clone, Copy)]
pub struct Probe<'a> {
    pub broker: &'a str,
    pub port: u16,
    pub version: Version,
    /// `None`: a random one, as `MqttClientSetup` makes.
    pub client_id: Option<&'a str>,
    pub username: Option<&'a str>,
    /// Sent only with a username, as paho does.
    pub password: Option<&'a str>,
}

/// `client.py`'s `try_connection`: whether the broker takes a `CONNECT`
/// (no will, paho's keepalive of 60 s, a clean session) within
/// `MQTT_TIMEOUT` (5 s). A connection it took is closed with a
/// `DISCONNECT`; one it refused, or that never answered, is just closed.
pub async fn try_connection(dial: &Dial, probe: &Probe<'_>) -> bool {
    let attempt = async {
        let mut stream = dial(probe.broker.to_owned(), probe.port).await?;
        let random;
        let client_id = match client_id_for(probe.client_id, probe.version) {
            Some(id) => id,
            None => {
                random = super::random_client_id();
                random.as_str()
            }
        };
        let connect = packet::connect(&packet::Connect {
            version: probe.version,
            client_id,
            keepalive: 60,
            clean: true,
            will: None,
            username: probe.username,
            password: probe.password,
        });
        stream.write_all(&connect).await?;
        stream.flush().await?;
        let mut buf = Vec::with_capacity(64);
        loop {
            match packet::frame(&buf) {
                Ok(Some((first, body))) => {
                    let ok = matches!(
                        packet::parse(first, &buf[body], probe.version),
                        Ok(Incoming::ConnAck { code: 0, .. })
                    );
                    if ok {
                        let _ = stream.write_all(&packet::DISCONNECT).await;
                        let _ = stream.flush().await;
                    }
                    return Ok::<bool, std::io::Error>(ok);
                }
                // Not a `CONNACK` a broker sends: no more is read.
                Err(_) => return Ok(false),
                Ok(None) if buf.len() > PROBE_BYTES => return Ok(false),
                Ok(None) => {}
            }
            let mut chunk = [0u8; 256];
            let n = stream.read(&mut chunk).await?;
            if n == 0 {
                return Ok(false);
            }
            buf.extend_from_slice(&chunk[..n]);
        }
    };
    matches!(timeout(CONNECT_TIMEOUT, attempt).await, Ok(Ok(true)))
}

/// Who a subscription is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Owner {
    Trigger(u64),
    Discovery,
    State(usize),
    Topic(usize, ActuatorTopic),
    Availability(usize, usize),
    Attributes(usize),
}

/// One of HA's subscriptions (`Subscription`).
#[derive(Debug)]
struct Sub {
    topic: SmolStr,
    qos: u8,
    wildcard: bool,
    /// MQTT 5's subscription identifier: 1 for a plain topic.
    id: u32,
    owner: Owner,
    /// `_retained_topics`: a plain subscription takes a retained message
    /// once (until the next connection).
    got_retained: bool,
    /// And a wildcard one once per topic.
    retained_topics: HashSet<SmolStr>,
}

/// `SubscriptionID`: identifiers for wildcard filters, from 2.
#[derive(Default)]
struct SubscriptionIds {
    next: u32,
    free: Vec<u32>,
    by_topic: HashMap<SmolStr, u32>,
}

impl SubscriptionIds {
    fn get_or_generate(&mut self, topic: &SmolStr) -> u32 {
        if let Some(id) = self.by_topic.get(topic) {
            return *id;
        }
        let id = match self.free.pop() {
            Some(id) => id,
            None => {
                if self.next < 2 {
                    self.next = 2;
                }
                self.next += 1;
                self.next - 1
            }
        };
        self.by_topic.insert(topic.clone(), id);
        id
    }

    fn release(&mut self, topic: &str) {
        if let Some(id) = self.by_topic.remove(topic) {
            self.free.push(id);
        }
    }
}

/// An entity's value.
enum Native {
    Climate(Box<super::climate::State>),
    Vacuum(Box<super::vacuum::State>),
    Event(crate::event::LastEvent),
    LastAction(Option<SmolStr>, Recent),
    Select(Option<SmolStr>),
    Number(Option<Reading>),
    Sensor(super::sensor::Sensor),
    Actuator(ActuatorState),
    Binary(Option<bool>),
    Switch(Option<bool>),
    Light(Box<LightNative>),
}

/// A discovered entity that runs.
struct Ent {
    cfg: entity::Config,
    hash: (String, String),
    /// The discovery topic it came on, and its payload then.
    topic: String,
    payload: Map<String, Value>,
    entity_id: EntityId,
    registered: bool,
    /// `Entity.name`, and the friendly name it gives.
    name: Option<String>,
    friendly: Option<String>,
    native: Native,
    available: Vec<bool>,
    latest: bool,
    attrs: Option<Map<String, Value>>,
    /// `None`: no `expire_after`.
    expired: Option<bool>,
    expire_timer: Option<TimerKey>,
    off_timer: Option<TimerKey>,
    subs: Vec<usize>,
    /// The unit shown, and the one to convert a temperature to.
    unit: Option<String>,
    convert_to: Option<&'static str>,
    /// The icon shown: the user's (the row's), else the config's.
    icon: Option<String>,
    /// The entity's handle in its component.
    handle: Option<Arc<Handle>>,
    /// Current `supported_features`: only a light keeps features when its config
    /// changes (HA's `|=`).
    features: u32,
    /// A light's capabilities (its config's, with `features`).
    caps: Option<crate::light::Capabilities>,
    /// This entity among all that have had its slot.
    serial: u64,
}

type TimerKey = (Instant, u64);

/// What an entity is shown as: its id, whether it has a registry row, its
/// friendly name, unit (and a temperature's conversion) and icon.
struct Shown {
    entity_id: EntityId,
    registered: bool,
    friendly: Option<String>,
    unit: Option<String>,
    convert_to: Option<&'static str>,
    icon: Option<String>,
}

#[derive(Debug, Clone, Copy)]
enum Timer {
    Expire(usize),
    OffDelay(usize),
}

/// Where an outgoing QoS 1 or 2 message is (paho's `mqtt_ms_*`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    /// Published while disconnected: sent at the next connection.
    Unsent,
    WaitPubAck,
    WaitPubRec,
    WaitPubComp,
}

/// A QoS 1 or 2 message until the broker has it (paho's
/// `_out_messages`): kept across a reconnect and sent again then.
struct Out {
    mid: u16,
    message: Message,
    expiry: Option<u32>,
    stage: Stage,
    /// Sent before: a resend is marked `dup`.
    dup: bool,
    /// The action waiting for it, and when HA stops waiting
    /// (`TIMEOUT_ACK`: a warning, and the action succeeds).
    reply: Option<Reply>,
    deadline: Option<Instant>,
}

/// The connection.
enum Link {
    Down,
    Up {
        read: ReadHalf<Box<dyn Stream>>,
        write: WriteHalf<Box<dyn Stream>>,
        buf: Vec<u8>,
    },
}

/// The birth message's progress after a connect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Birth {
    None,
    /// Waiting for HA to start.
    WaitStart,
    /// Waiting for discovery to be quiet.
    Cooldown,
}

pub(crate) struct Client {
    dial: Dial,
    hass: Hass,
    components: Arc<Components>,
    entry_id: String,
    pref_disable_new: bool,
    config: Arc<Config>,
    client_id: String,
    link: Link,
    /// `CONNACK` taken: `MQTT.connected`.
    connected: bool,
    identifiers: bool,
    /// Don't try again (the broker refused the credentials).
    give_up: bool,
    reconnect_at: Option<Instant>,
    last_out: Instant,
    last_in: Instant,
    ping_out: bool,
    mid: u16,
    outbound: Vec<Out>,
    /// Their topics' and payloads' bytes.
    outbound_bytes: usize,
    /// Packet ids taken: the kept messages', and those of `SUBSCRIBE`s and
    /// `UNSUBSCRIBE`s not yet acknowledged (`acks_due`).
    in_use: HashSet<u16>,
    acks_due: Vec<u16>,
    /// The broker's `Receive Maximum` (MQTT 5).
    receive_maximum: u16,
    /// A frame is being written.
    writing: bool,
    /// QoS 2 messages waiting for their `PUBREL`.
    incoming: HashMap<u16, (String, Vec<u8>, bool, packet::Ids)>,
    /// Their topics' and payloads' bytes.
    incoming_bytes: usize,
    subs: Vec<Option<Sub>>,
    free_subs: Vec<usize>,
    plain: HashMap<SmolStr, Vec<usize>>,
    wildcards: Vec<usize>,
    ids: SubscriptionIds,
    max_qos: HashMap<SmolStr, u8>,
    triggers: BTreeMap<u64, (usize, Arc<ha_mqtt::Filter>)>,
    pending: Vec<(SmolStr, u8)>,
    unsubscribing: Vec<SmolStr>,
    subscribe_at: Option<Instant>,
    unsubscribe_at: Option<Instant>,
    cooldown: Duration,
    last_subscribe: Instant,
    last_discovery: Instant,
    birth: Birth,
    birth_at: Option<Instant>,
    /// The discovered entities, and those discovered disabled.
    ents: Vec<Option<Ent>>,
    free_ents: Vec<usize>,
    discovered: HashMap<(String, String), usize>,
    /// `discovery_discovered_and_disabled`: hash to (domain, unique id).
    disabled: HashMap<(String, String), (Domain, String)>,
    /// Components with a discovery `hars` doesn't run, said once each.
    unsupported: HashSet<String>,
    timers: BTreeMap<TimerKey, Timer>,
    timer_seq: u64,
    writes: Vec<usize>,
    /// A message's subscriptions' owners: kept between messages.
    scratch: Vec<Owner>,
    /// Where a handle sends its commands.
    commands: Option<mpsc::Sender<Command>>,
    /// The last entity's [`Ent::serial`].
    serial: u64,
    /// QoS 0 publishes whose write failed: paho had taken them, so HA
    /// waits for an `on_publish` that never comes until `TIMEOUT_ACK`
    /// (when, and the packet id).
    stalled: Vec<(Instant, u16, Reply)>,
}

/// Run the client for an entry, forever.
pub(crate) async fn run(
    hass: Hass,
    components: Arc<Components>,
    config: Arc<Config>,
    dial: Dial,
    ready: SetupGuard,
    status: Status,
) {
    let (tx, rx) = mpsc::channel(COMMANDS);
    register_publish(&hass, tx.clone());
    let mut client = Client::new(hass, components, config, dial);
    client.commands = Some(tx);
    client.start_discovery();
    // `async_setup_entry` waits for the first try only: the reconnect loop
    // runs on its own.
    client.connect().await;
    status.set(EntryState::Loaded, None);
    ready.done();
    if client.reconnect_at.is_some() && !client.give_up {
        // `_reconnect_loop`'s first pass: at once.
        client.connect().await;
    }
    client.serve(rx).await;
}

impl Client {
    pub(crate) fn new(
        hass: Hass,
        components: Arc<Components>,
        config: Arc<Config>,
        dial: Dial,
    ) -> Client {
        let now = Instant::now();
        Client {
            dial,
            client_id: client_id_for(config.client_id.as_deref(), config.version)
                .map_or_else(super::random_client_id, str::to_owned),
            hass,
            components,
            entry_id: config.entry_id.clone(),
            pref_disable_new: config.pref_disable_new,
            config,
            link: Link::Down,
            connected: false,
            identifiers: false,
            give_up: false,
            reconnect_at: None,
            last_out: now,
            last_in: now,
            ping_out: false,
            mid: 0,
            outbound: Vec::new(),
            outbound_bytes: 0,
            in_use: HashSet::new(),
            acks_due: Vec::new(),
            receive_maximum: u16::MAX,
            writing: false,
            incoming: HashMap::new(),
            incoming_bytes: 0,
            subs: Vec::new(),
            free_subs: Vec::new(),
            plain: HashMap::new(),
            wildcards: Vec::new(),
            ids: SubscriptionIds::default(),
            max_qos: HashMap::new(),
            triggers: BTreeMap::new(),
            pending: Vec::new(),
            unsubscribing: Vec::new(),
            subscribe_at: None,
            unsubscribe_at: None,
            cooldown: INITIAL_SUBSCRIBE_COOLDOWN,
            last_subscribe: now,
            last_discovery: now,
            birth: Birth::None,
            birth_at: None,
            ents: Vec::new(),
            free_ents: Vec::new(),
            discovered: HashMap::new(),
            disabled: HashMap::new(),
            unsupported: HashSet::new(),
            timers: BTreeMap::new(),
            timer_seq: 0,
            writes: Vec::new(),
            scratch: Vec::new(),
            commands: None,
            serial: 0,
            stalled: Vec::new(),
        }
    }

    fn version(&self) -> Version {
        self.config.version
    }

    /// paho's `_mid_generate`: the next id, whoever has it (a QoS 0
    /// publish's goes nowhere).
    fn bump_mid(&mut self) -> u16 {
        self.mid = if self.mid == 65535 { 1 } else { self.mid + 1 };
        self.mid
    }

    /// The next id no message or subscription in flight has, taken; `None`
    /// when all 65,535 are (paho's `MQTT_ERR_QUEUE_SIZE`).
    fn take_mid(&mut self) -> Option<u16> {
        for _ in 0..65535 {
            let mid = self.bump_mid();
            if self.in_use.insert(mid) {
                return Some(mid);
            }
        }
        None
    }

    /// An id for a `SUBSCRIBE` or `UNSUBSCRIBE`, held until its
    /// acknowledgement or the connection's end.
    fn ack_mid(&mut self) -> Option<u16> {
        let mid = self.take_mid()?;
        self.acks_due.push(mid);
        Some(mid)
    }

    /// QoS 1 and 2 messages the broker may have unacknowledged now.
    fn inflight_limit(&self) -> usize {
        MAX_INFLIGHT.min(usize::from(self.receive_maximum))
    }

    // ------------------------------------------------------------ the wire

    /// Write `bytes`, waiting at most the keepalive (60 s without one) for
    /// a broker that doesn't read: then the connection is given up, as
    /// paho's keepalive check gives it up.
    async fn send(&mut self, bytes: &[u8]) -> bool {
        let limit = Duration::from_secs(match self.config.keepalive {
            0 => 60,
            k => u64::from(k),
        });
        let Link::Up { write, .. } = &mut self.link else {
            return false;
        };
        // Marked while a frame is on its way: one cut off (the task
        // aborted) can't be followed by a `DISCONNECT`.
        self.writing = true;
        // tokio-rustls can buffer a complete frame under backpressure.
        // Flush it inside the same deadline before waiting for a reply.
        let wrote = timeout(limit, async {
            write.write_all(bytes).await?;
            write.flush().await
        })
        .await;
        self.writing = false;
        match wrote {
            Ok(Ok(())) => {}
            Ok(Err(_)) => {
                self.lost().await;
                return false;
            }
            Err(_) => {
                tracing::warn!("Error returned from MQTT server: The connection was lost.");
                self.lost().await;
                return false;
            }
        }
        self.last_out = Instant::now();
        true
    }

    /// `connect`/`reconnect`: open the socket and send `CONNECT`. The
    /// `CONNACK` comes through [`Client::serve`].
    async fn connect(&mut self) {
        self.reconnect_at = None;
        let config = self.config.clone();
        let attempt = timeout(
            CONNECT_TIMEOUT,
            (self.dial)(config.broker.clone(), config.port),
        )
        .await;
        let stream = match attempt {
            Ok(Ok(stream)) => stream,
            Ok(Err(e)) => {
                tracing::error!("Failed to connect to MQTT server due to exception: {e}");
                self.reconnect_at = Some(Instant::now() + RECONNECT_INTERVAL);
                return;
            }
            Err(_) => {
                tracing::error!("Failed to connect to MQTT server due to exception: timed out");
                self.reconnect_at = Some(Instant::now() + RECONNECT_INTERVAL);
                return;
            }
        };
        let (read, write) = tokio::io::split(stream);
        self.link = Link::Up {
            read,
            write,
            buf: Vec::new(),
        };
        let will = config.will.as_ref().map(|w| packet::Will {
            topic: &w.topic,
            payload: &w.payload,
            qos: w.qos,
            retain: w.retain,
        });
        let connect = packet::connect(&packet::Connect {
            version: config.version,
            client_id: &self.client_id,
            keepalive: config.keepalive,
            clean: true,
            will,
            username: config.username.as_deref(),
            password: config.password.as_deref(),
        });
        let now = Instant::now();
        self.last_in = now;
        self.ping_out = false;
        if self.send(&connect).await {
            self.last_out = now;
        }
    }

    /// The connection is gone (`_async_on_socket_close`,
    /// `_async_mqtt_on_disconnect`).
    async fn lost(&mut self) {
        self.link = Link::Down;
        self.birth = Birth::None;
        self.birth_at = None;
        self.subscribe_at = None;
        self.ping_out = false;
        // A clean session: QoS 2 messages waiting for their release go, and
        // so do the subscriptions' acknowledgements.
        self.incoming.clear();
        for mid in self.acks_due.drain(..) {
            self.in_use.remove(&mid);
        }
        self.receive_maximum = u16::MAX;
        self.incoming_bytes = 0;
        if !self.give_up && self.reconnect_at.is_none() {
            self.reconnect_at = Some(Instant::now() + RECONNECT_INTERVAL);
        }
        // Waiting publishes keep their timeout, as HA's futures do.
        if self.connected {
            self.connected = false;
            tracing::debug!(
                "Disconnected from MQTT server {}:{} (Unspecified error)",
                self.config.broker,
                self.config.port
            );
            if !matches!(
                self.hass.core_state(),
                CoreState::Stopping | CoreState::FinalWrite | CoreState::Stopped
            ) {
                self.write_all_entities();
            }
        }
    }

    /// The next thing to do.
    fn deadline(&self) -> Option<Instant> {
        let mut next: Option<Instant> = None;
        let mut at = |t: Option<Instant>| {
            if let Some(t) = t {
                next = Some(next.map_or(t, |n| n.min(t)));
            }
        };
        at(self.reconnect_at.filter(|_| !self.give_up));
        if matches!(self.link, Link::Up { .. }) && self.config.keepalive > 0 {
            let k = Duration::from_secs(u64::from(self.config.keepalive));
            at(Some(self.last_out.min(self.last_in) + k));
        }
        at(self.subscribe_at);
        at(self.unsubscribe_at);
        at(self.birth_at);
        at(self.timers.keys().next().map(|k| k.0));
        at(self.outbound.iter().filter_map(|o| o.deadline).min());
        at(self.stalled.iter().map(|s| s.0).min());
        next
    }

    /// Sleep on the socket, the commands and the next deadline.
    async fn serve(&mut self, mut rx: mpsc::Receiver<Command>) {
        let hass = self.hass.clone();
        let mut triggers = self.components.mqtt.watch();
        self.sync_triggers(&triggers.borrow_and_update());
        loop {
            let deadline = self.deadline();
            let wait_start = self.birth == Birth::WaitStart;
            let mut chunk = [0u8; 4096];
            let read = async {
                match &mut self.link {
                    Link::Up { read, .. } => read.read(&mut chunk).await,
                    Link::Down => std::future::pending().await,
                }
            };
            tokio::select! {
                _ = triggers.changed() => self.sync_triggers(&triggers.borrow_and_update()),
                cmd = rx.recv() => match cmd {
                    Some(cmd) => self.command(cmd).await,
                    None => return,
                },
                n = read => {
                    match n {
                        Ok(0) | Err(_) => {
                            tracing::warn!(
                                "Error returned from MQTT server: The connection was lost."
                            );
                            self.lost().await;
                        }
                        Ok(n) => {
                            if let Link::Up { buf, .. } = &mut self.link {
                                buf.extend_from_slice(&chunk[..n]);
                            }
                            self.read_packets().await;
                        }
                    }
                }
                () = hass.wait_started(), if wait_start => {
                    self.birth = Birth::Cooldown;
                    self.reset_cooldown();
                }
                () = sleep_until(deadline.unwrap_or_else(Instant::now)), if deadline.is_some() => {
                    self.due().await;
                }
            }
        }
    }

    async fn read_packets(&mut self) {
        loop {
            let Link::Up { buf, .. } = &mut self.link else {
                return;
            };
            let mut taken = std::mem::take(buf);
            // A QoS 2 message past what may be held is refused from its
            // header, before its body is read in.
            if taken.first().is_some_and(|b| b & 0xF6 == 0x34)
                && packet::needed(&taken)
                    .is_some_and(|n| self.incoming_bytes + INCOMING_ENTRY + n > INCOMING_BYTES)
            {
                tracing::warn!(
                    "Error returned from MQTT server: A network protocol error occurred when \
                     communicating with the broker."
                );
                self.lost().await;
                return;
            }
            let framed = packet::frame(&taken);
            let (first, body) = match framed {
                Ok(Some(f)) => f,
                Ok(None) => {
                    if let Link::Up { buf, .. } = &mut self.link {
                        *buf = taken;
                    }
                    return;
                }
                Err(e) => {
                    tracing::warn!("Error returned from MQTT server: {e}");
                    self.lost().await;
                    return;
                }
            };
            let end = body.end;
            self.last_in = Instant::now();
            let parsed = packet::parse(first, &taken[body.clone()], self.version());
            match parsed {
                Ok(p) => self.packet(p).await,
                Err(e) => {
                    tracing::warn!("Error returned from MQTT server: {e}");
                    self.lost().await;
                    return;
                }
            }
            taken.drain(..end);
            if let Link::Up { buf, .. } = &mut self.link {
                // Anything read meanwhile came after.
                taken.extend_from_slice(buf);
                // Don't hold a large message's buffer while idle.
                if taken.is_empty() && taken.capacity() > 64 * 1024 {
                    taken = Vec::new();
                }
                *buf = taken;
            } else {
                return;
            }
        }
    }

    async fn packet(&mut self, p: Incoming<'_>) {
        match p {
            Incoming::ConnAck {
                code,
                no_identifiers,
                receive_maximum,
            } => {
                self.receive_maximum = receive_maximum;
                self.connack(code, no_identifiers).await
            }
            Incoming::Publish(p) => {
                let topic = p.topic;
                match p.qos {
                    0 => {
                        self.message(topic, p.payload, p.qos, p.retain, &p.identifiers)
                            .await
                    }
                    1 => {
                        self.message(topic, p.payload, p.qos, p.retain, &p.identifiers)
                            .await;
                        if let Some(id) = p.packet_id {
                            self.send(&packet::ack(packet::PUBACK, id)).await;
                        }
                    }
                    _ => {
                        // Delivered at its `PUBREL`, as paho does.
                        if let Some(id) = p.packet_id {
                            if let Ok(t) = std::str::from_utf8(topic) {
                                let size = held(t, p.payload, &p.identifiers);
                                if let Some((t, b, _, ids)) = self.incoming.insert(
                                    id,
                                    (t.to_owned(), p.payload.to_vec(), p.retain, p.identifiers),
                                ) {
                                    self.incoming_bytes -= held(&t, &b, &ids);
                                }
                                self.incoming_bytes += size;
                                if self.incoming_bytes > INCOMING_BYTES {
                                    tracing::warn!(
                                        "Error returned from MQTT server: A network protocol \
                                         error occurred when communicating with the broker."
                                    );
                                    self.lost().await;
                                    return;
                                }
                            }
                            self.send(&packet::ack(packet::PUBREC, id)).await;
                        }
                    }
                }
            }
            Incoming::PubRel(id) => {
                if let Some((topic, payload, retain, ids)) = self.incoming.remove(&id) {
                    self.incoming_bytes -= held(&topic, &payload, &ids);
                    self.message(topic.as_bytes(), &payload, 2, retain, &ids)
                        .await;
                }
                self.send(&packet::ack(packet::PUBCOMP, id)).await;
            }
            Incoming::PubAck(id) => {
                self.acked(id, Stage::WaitPubAck);
                self.fill().await;
            }
            Incoming::PubComp(id) => {
                self.acked(id, Stage::WaitPubComp);
                self.fill().await;
            }
            Incoming::PubRec(id) => {
                if let Some(o) = self
                    .outbound
                    .iter_mut()
                    .find(|o| o.mid == id && o.stage == Stage::WaitPubRec)
                {
                    o.stage = Stage::WaitPubComp;
                }
                self.send(&packet::ack(packet::PUBREL, id)).await;
            }
            Incoming::SubAck(id) | Incoming::UnsubAck(id) => {
                if let Some(i) = self.acks_due.iter().position(|m| *m == id) {
                    self.acks_due.swap_remove(i);
                    self.in_use.remove(&id);
                    self.id_freed();
                }
            }
            Incoming::PingResp => self.ping_out = false,
            Incoming::Disconnect => self.lost().await,
        }
    }

    /// The broker has message `id`, if it is at `stage` (a `PUBACK` for a
    /// QoS 2 message, or a `PUBCOMP` before its `PUBREC`, isn't one).
    fn acked(&mut self, id: u16, stage: Stage) {
        let Some(i) = self
            .outbound
            .iter()
            .position(|o| o.mid == id && o.stage == stage)
        else {
            return;
        };
        let o = self.outbound.remove(i);
        self.in_use.remove(&o.mid);
        self.id_freed();
        self.outbound_bytes -= o.message.topic.len() + o.message.payload.len();
        if let Some(reply) = o.reply {
            self.done(reply);
        }
    }

    /// A publish is done: an optimistic entity takes what it assumes, then
    /// the caller hears.
    fn done(&mut self, reply: Reply) {
        if let Some(then) = reply.then {
            self.assume(then);
        }
        let _ = reply.tx.send(Ok(()));
    }

    /// A packet id is free again: subscriptions that waited for one go at
    /// the next debounce.
    fn id_freed(&mut self) {
        if !self.pending.is_empty() && self.subscribe_at.is_none() {
            self.schedule_subscribe();
        }
    }

    /// `_update_inflight`: kept messages go out in order while fewer than
    /// the limit are unacknowledged.
    async fn fill(&mut self) {
        if !self.connected {
            return;
        }
        let v = self.version();
        let mut inflight = self
            .outbound
            .iter()
            .filter(|o| o.stage != Stage::Unsent)
            .count();
        for i in 0..self.outbound.len() {
            if inflight >= self.inflight_limit() {
                return;
            }
            let o = &mut self.outbound[i];
            if o.stage != Stage::Unsent {
                continue;
            }
            o.stage = match o.message.qos {
                1 => Stage::WaitPubAck,
                _ => Stage::WaitPubRec,
            };
            inflight += 1;
            let bytes = packet::publish(
                v,
                &packet::Out {
                    topic: &o.message.topic,
                    payload: &o.message.payload,
                    qos: o.message.qos,
                    retain: o.message.retain,
                    dup: o.dup,
                    packet_id: o.mid,
                    expiry: o.expiry,
                },
            );
            if !self.send(&bytes).await {
                return;
            }
        }
    }

    /// `_messages_reconnect_reset_out` and `_handle_connack`: on a clean
    /// session every QoS 1 and 2 message the broker hasn't got is
    /// published again, marked `dup` if it was sent before.
    async fn resend(&mut self) {
        for o in &mut self.outbound {
            o.dup |= o.stage != Stage::Unsent;
            o.stage = Stage::Unsent;
        }
        self.fill().await;
    }

    /// `_async_mqtt_on_connect`.
    async fn connack(&mut self, code: u8, no_identifiers: bool) {
        let v5 = self.version().is_v5();
        if v5 && no_identifiers {
            tracing::warn!(
                "Your MQTT broker reports it does not support Subscription Identifiers, see \
                 https://docs.oasis-open.org/mqtt/mqtt/v5.0/os/mqtt-v5.0-os.html#_Toc3901092. \
                 Please use a supported MQTT broker"
            );
        }
        self.identifiers = v5 && !no_identifiers;
        if code != 0 {
            let (name, auth) = refusal(code, v5);
            if auth {
                self.give_up = true;
            }
            tracing::error!("Unable to connect to the MQTT broker: {name}");
            self.link = Link::Down;
            if !self.give_up {
                self.reconnect_at = Some(Instant::now() + RECONNECT_INTERVAL);
            }
            return;
        }
        self.connected = true;
        tracing::debug!(
            "Connected to MQTT server {}:{} (Success)",
            self.config.broker,
            self.config.port
        );
        self.resend().await;
        self.write_all_entities();
        self.queue_resubscribe();
        self.schedule_subscribe();
        if self.config.birth.is_some() {
            self.birth = match self.hass.core_state() {
                CoreState::Running => {
                    self.reset_cooldown();
                    Birth::Cooldown
                }
                _ => Birth::WaitStart,
            };
        }
    }

    /// `_discovery_cooldown`'s start: 5 s from now, moved by discovery
    /// and subscriptions.
    fn reset_cooldown(&mut self) {
        let now = Instant::now();
        self.last_discovery = now;
        self.last_subscribe = now;
        self.birth_at = Some(now + DISCOVERY_COOLDOWN);
    }

    async fn due(&mut self) {
        let now = Instant::now();
        if self.reconnect_at.is_some_and(|t| t <= now) && !self.give_up {
            self.reconnect_at = None;
            if !self.connected {
                self.connect().await;
            }
            if self.reconnect_at.is_none() && !matches!(self.link, Link::Up { .. }) {
                self.reconnect_at = Some(now + RECONNECT_INTERVAL);
            }
        }
        if matches!(self.link, Link::Up { .. }) && self.config.keepalive > 0 {
            let k = Duration::from_secs(u64::from(self.config.keepalive));
            if self.last_out.min(self.last_in) + k <= now {
                if self.connected && !self.ping_out {
                    if self.send(&packet::PINGREQ).await {
                        self.ping_out = true;
                        self.last_out = now;
                        self.last_in = now;
                    }
                } else {
                    tracing::warn!("Error returned from MQTT server: The connection was lost.");
                    self.lost().await;
                }
            }
        }
        if self.unsubscribe_at.is_some_and(|t| t <= now) {
            self.unsubscribe_at = None;
            self.perform_unsubscribes().await;
        }
        if self.subscribe_at.is_some_and(|t| t <= now) {
            self.subscribe_at = None;
            self.perform_subscriptions().await;
        }
        if self.birth == Birth::Cooldown && self.birth_at.is_some_and(|t| t <= now) {
            // Moved on by discovery or subscriptions since?
            let pending = !self.pending.is_empty();
            let last = self
                .last_discovery
                .max(if pending { now } else { self.last_subscribe });
            if last + DISCOVERY_COOLDOWN > now {
                self.birth_at = Some(last + DISCOVERY_COOLDOWN);
            } else {
                self.birth_at = None;
                self.birth = Birth::None;
                self.subscribe_at = None;
                self.perform_subscriptions().await;
                self.cooldown = SUBSCRIBE_COOLDOWN;
                if let Some(birth) = self.config.birth.clone() {
                    let _ = self.publish(&birth, None, None).await;
                    tracing::info!("MQTT client initialized, birth message sent");
                }
            }
        }
        while let Some((&key, &timer)) = self.timers.iter().next() {
            if key.0 > now {
                break;
            }
            self.timers.remove(&key);
            self.timer(timer, key);
        }
        self.flush_writes();
        // `_async_wait_for_mid_or_raise`: HA stops waiting (the message
        // stays with paho until the broker has it).
        let mut late = Vec::new();
        for o in &mut self.outbound {
            if o.deadline.is_some_and(|d| d <= now) {
                o.deadline = None;
                tracing::warn!(
                    "No ACK from MQTT server in {} seconds (mid: {})",
                    TIMEOUT_ACK.as_secs(),
                    o.mid
                );
                if let Some(reply) = o.reply.take() {
                    late.push(reply);
                }
            }
        }
        let mut i = 0;
        while i < self.stalled.len() {
            if self.stalled[i].0 <= now {
                let (_, mid, reply) = self.stalled.swap_remove(i);
                tracing::warn!(
                    "No ACK from MQTT server in {} seconds (mid: {mid})",
                    TIMEOUT_ACK.as_secs()
                );
                late.push(reply);
            } else {
                i += 1;
            }
        }
        for reply in late {
            self.done(reply);
        }
    }

    // ------------------------------------------------------------ publishing

    async fn command(&mut self, cmd: Command) {
        match cmd {
            Command::Publish {
                topic,
                payload,
                qos,
                retain,
                expiry,
                reply,
            } => {
                if expiry.is_some()
                    && let Some(err) = self.expiry_refused(&topic)
                {
                    let _ = reply.send(Err(err));
                    return;
                }
                let m = Message {
                    topic,
                    payload,
                    qos,
                    retain,
                };
                if let Err(e) = self.publish(&m, expiry, Some(Reply::plain(reply))).await {
                    tracing::debug!("{e}");
                }
            }
            Command::Entity {
                serial,
                entity_id,
                action,
                reply,
            } => self.entity_command(entity_id, serial, action, reply).await,
        }
    }

    /// `async_publish` with a message expiry interval on a protocol
    /// without one.
    fn expiry_refused(&self, topic: &str) -> Option<ServiceError> {
        if self.version().is_v5() {
            return None;
        }
        let mut p = Map::new();
        p.insert("topic".into(), json!(topic));
        p.insert("protocol".into(), json!(self.version().as_str()));
        let message = format!(
            "Publishing to topic {topic} with a Message Expiry Interval is not supported for \
             protocol version {}",
            self.version().as_str()
        );
        Some(ServiceError::validation(
            super::DOMAIN,
            "mqtt_message_expiry_interval_not_supported",
            Some(p),
            message,
        ))
    }

    /// Publish with the entity's QoS and retain settings. Optimistic
    /// selects and numbers write after rendering, before the publish.
    /// Switches and lights finish their update after the acknowledgement.
    async fn entity_command(
        &mut self,
        entity_id: EntityId,
        serial: u64,
        action: Action,
        reply: oneshot::Sender<Result<(), ServiceError>>,
    ) {
        let Some(e) = self
            .ents
            .iter()
            .position(|x| x.as_ref().is_some_and(|x| x.serial == serial))
        else {
            let _ = reply.send(Err(ServiceError::Failed(format!(
                "{entity_id} is not running"
            ))));
            return;
        };
        let Some(ent) = self.ent(e) else { return };
        let cfg = ent.cfg.clone();
        let optimistic = cfg.optimistic();
        if matches!(action, Action::Operate(Operation::AssumeFanOn, _)) {
            if optimistic
                && let Some(Some(ent)) = self.ents.get_mut(e)
                && let (Platform::Actuator(a), Native::Actuator(state)) =
                    (&ent.cfg.platform, &mut ent.native)
                && a.assume(state, &Operation::AssumeFanOn, true, ent.cfg.optimistic)
            {
                self.write(e);
            }
            let _ = reply.send(Ok(()));
            return;
        }
        let mut vacuum = None;
        let topic = match (&action, &cfg.platform) {
            (Action::Climate(cmd), Platform::Climate(c)) => {
                if let Some(Some(Ent {
                    native: Native::Climate(s),
                    ..
                })) = self.ents.get_mut(e)
                {
                    s.stage(c, cfg.optimistic, cmd);
                }
                c.channel(cmd).topic.clone()
            }
            (Action::Basic(plan, cmd), Platform::Light(l)) => {
                if !Arc::ptr_eq(plan, l) {
                    let _ = reply.send(Err(ServiceError::Failed(format!(
                        "{entity_id} was reconfigured"
                    ))));
                    return;
                }
                let Some(cmd) = cmd else {
                    self.assume(Then {
                        e,
                        serial,
                        change: Change::LightOn { staged: false },
                    });
                    let _ = reply.send(Ok(()));
                    return;
                };
                match cmd.field {
                    super::basic::Field::Power => cfg.command_topic.clone(),
                    field => cfg
                        .basic()
                        .and_then(|b| b.channel(field))
                        .and_then(|c| c.command.clone()),
                }
            }
            (Action::Vacuum(cmd), Platform::Vacuum(v)) => {
                let Some((topic, payload)) = v.publish(cmd, cfg.command_topic.as_deref()) else {
                    let _ = reply.send(Ok(()));
                    return;
                };
                let change = match cmd {
                    super::vacuum::Command::Speed(_) | super::vacuum::Command::Custom(_) => {
                        Change::Recorded
                    }
                    _ => Change::Vacuum,
                };
                vacuum = Some((encode_action(&cfg, payload), change));
                Some(topic.to_owned())
            }
            (Action::Operate(Operation::SetPosition(_), _), Platform::Actuator(a)) => {
                match a.as_ref() {
                    Actuator::Cover(c) => c.set_position_topic.clone(),
                    _ => None,
                }
            }
            (
                Action::Operate(
                    Operation::OpenTilt
                    | Operation::CloseTilt
                    | Operation::StopTilt
                    | Operation::SetTiltPosition(_),
                    _,
                ),
                Platform::Actuator(a),
            ) => match a.as_ref() {
                Actuator::Cover(c) => c.tilt_command_topic.clone(),
                _ => None,
            },
            (Action::Operate(Operation::SetPercentage(_), _), Platform::Actuator(a)) => {
                match a.as_ref() {
                    Actuator::Fan(f) => f.percentage_command_topic.clone(),
                    _ => None,
                }
            }
            (Action::Operate(Operation::SetPresetMode(_), _), Platform::Actuator(a)) => {
                match a.as_ref() {
                    Actuator::Fan(f) => f.preset_mode_command_topic.clone(),
                    _ => None,
                }
            }
            (Action::Operate(Operation::Oscillate(_), _), Platform::Actuator(a)) => {
                match a.as_ref() {
                    Actuator::Fan(f) => f.oscillation_command_topic.clone(),
                    _ => None,
                }
            }
            (Action::Operate(Operation::SetDirection(_), _), Platform::Actuator(a)) => {
                match a.as_ref() {
                    Actuator::Fan(f) => f.direction_command_topic.clone(),
                    _ => None,
                }
            }
            _ => cfg.command_topic.clone(),
        };
        if topic.is_none() && !matches!(action, Action::Climate(..)) {
            let _ = reply.send(Err(ServiceError::Failed(format!(
                "{entity_id} has no command topic"
            ))));
            return;
        };
        let made: Result<(Option<Vec<u8>>, Change), ServiceError> = match (action, cfg.light()) {
            (Action::Climate(cmd), _) => {
                let Platform::Climate(c) = &cfg.platform else {
                    return;
                };
                let channel = c.channel(&cmd);
                let payload = c.payload(&cmd);
                let value = match cmd {
                    super::climate::Command::Target(t) => Var::float(t),
                    _ => Var::str(&payload),
                };
                self.render_command_template(e, channel.template.clone(), value, &payload, None)
                    .await
                    .map(|p| (p, Change::Climate(cmd)))
            }
            (Action::Vacuum(_), _) => Ok(vacuum.expect("vacuum command resolved above")),
            (Action::Notify(data), _) => {
                let (message, context) = *data;
                self.command_payload(e, &message, None, None)
                    .await
                    .map(|p| (p, Change::Notified(Box::new(context))))
            }
            (Action::Record(record), _) => {
                // ButtonEntity and Scene write before rendering or publishing,
                // including when the command fails.
                let (at, context) = *record;
                let at = at.unwrap_or_else(|| ha_core::isoformat(self.hass.clock().now()));
                if let Some(Some(ent)) = self.ents.get_mut(e) {
                    ent.native = Native::LastAction(
                        Some(at.into()),
                        Recent::new(self.hass.clock(), context),
                    );
                }
                self.write(e);
                match &cfg.platform {
                    Platform::Button { payload, .. } => self
                        .command_payload(e, payload, None, None)
                        .await
                        .map(|p| (p, Change::Recorded)),
                    Platform::Scene { payload } => payload
                        .as_ref()
                        .map(|p| (encode_action(&cfg, p), Change::Recorded))
                        .ok_or_else(|| ServiceError::Unknown("'payload_on'".into())),
                    _ => return,
                }
            }
            (Action::Select(option, context), _) => {
                let Platform::Select(options) = &cfg.platform else {
                    return;
                };
                // Discovery may have replaced the options since service validation.
                if !options.iter().any(|o| o == option.as_str()) {
                    let _ = reply.send(Err(ServiceError::Failed(format!(
                        "Invalid option for {entity_id}: {option}"
                    ))));
                    return;
                }
                let result = self.command_payload(e, &option, None, None).await;
                if optimistic && result.is_ok() {
                    self.ents[e].as_mut().unwrap().native = Native::Select(Some(option));
                    self.write_with_context(e, context.map(|c| *c));
                }
                result.map(|p| (p, Change::Recorded))
            }
            (Action::SetValue(value, context), _) => {
                let Platform::Number(n) = &cfg.platform else {
                    return;
                };
                let (min, max) = n.bounds();
                if !(min..=max).contains(&value) {
                    let _ = reply.send(Err(ServiceError::Failed(format!(
                        "Invalid value for {entity_id}: {value}"
                    ))));
                    return;
                }
                let native = n.command(value);
                let result = self
                    .command_payload(e, &native.text(), Some(native), None)
                    .await;
                if optimistic && result.is_ok() {
                    self.ents[e].as_mut().unwrap().native = Native::Number(Some(native));
                    self.write_with_context(e, context.map(|c| *c));
                }
                result.map(|p| (p, Change::Recorded))
            }
            (Action::Operate(op, code), _) => {
                let Platform::Actuator(a) = &cfg.platform else {
                    return;
                };
                match (a.as_ref(), op) {
                    (Actuator::Cover(c), Operation::SetPosition(pct)) => {
                        let ranged = c.position_to_ranged(pct);
                        let mut extra = Vars::new();
                        extra.insert("position".into(), Var::int(i64::from(pct)));
                        c.template_vars(&mut extra);
                        self.render_command_template(
                            e,
                            c.set_position_template.clone(),
                            Var::int(ranged),
                            &ranged.to_string(),
                            Some(extra),
                        )
                        .await
                        .map(|p| (p, Change::Operate(Operation::SetPosition(pct))))
                    }
                    (
                        Actuator::Cover(c),
                        op @ (Operation::OpenTilt
                        | Operation::CloseTilt
                        | Operation::SetTiltPosition(_)),
                    ) => {
                        let (ranged, tilt_pos) = match op {
                            Operation::OpenTilt => (c.tilt_opened_value, c.tilt_opened_value),
                            Operation::CloseTilt => (c.tilt_closed_value, c.tilt_closed_value),
                            Operation::SetTiltPosition(pct) => {
                                (c.tilt_to_ranged(pct), i64::from(pct))
                            }
                            _ => unreachable!(),
                        };
                        let mut extra = Vars::new();
                        extra.insert("tilt_position".into(), Var::int(tilt_pos));
                        c.template_vars(&mut extra);
                        self.render_command_template(
                            e,
                            c.tilt_command_template.clone(),
                            Var::int(ranged),
                            &ranged.to_string(),
                            Some(extra),
                        )
                        .await
                        .map(|p| (p, Change::Operate(op)))
                    }
                    (Actuator::Cover(c), op @ Operation::StopTilt) => {
                        let bytes = match c.payload_stop_tilt.as_deref() {
                            Some(p) => encode_action(&cfg, p),
                            None => Some(Vec::new()),
                        };
                        Ok((bytes, Change::Operate(op)))
                    }
                    (Actuator::Fan(f), Operation::SetPercentage(pct)) => {
                        let ranged = f.percentage_to_ranged(pct);
                        self.render_command_template(
                            e,
                            f.percentage_command_template.clone(),
                            Var::int(ranged),
                            &ranged.to_string(),
                            None,
                        )
                        .await
                        .map(|p| (p, Change::Operate(Operation::SetPercentage(pct))))
                    }
                    (Actuator::Fan(f), Operation::SetPresetMode(pm)) => self
                        .render_command_template(
                            e,
                            f.preset_mode_command_template.clone(),
                            Var::str(pm.as_str()),
                            pm.as_str(),
                            None,
                        )
                        .await
                        .map(|p| (p, Change::Operate(Operation::SetPresetMode(pm)))),
                    (Actuator::Fan(f), Operation::Oscillate(osc)) => {
                        let payload = if osc {
                            &f.payload_oscillation_on
                        } else {
                            &f.payload_oscillation_off
                        };
                        self.render_command_template(
                            e,
                            f.oscillation_command_template.clone(),
                            Var::str(payload),
                            payload,
                            None,
                        )
                        .await
                        .map(|p| (p, Change::Operate(Operation::Oscillate(osc))))
                    }
                    (Actuator::Fan(f), Operation::SetDirection(dir)) => self
                        .render_command_template(
                            e,
                            f.direction_command_template.clone(),
                            Var::str(dir.as_str()),
                            dir.as_str(),
                            None,
                        )
                        .await
                        .map(|p| (p, Change::Operate(Operation::SetDirection(dir)))),
                    (_, op) => {
                        let Some(payload) = a.payload(&op) else {
                            let _ = reply.send(Err(ServiceError::Failed(format!(
                                "Command no longer supported by {entity_id}"
                            ))));
                            return;
                        };
                        self.command_payload(e, payload, None, code.as_deref())
                            .await
                            .map(|p| (p, Change::Operate(op)))
                    }
                }
            }
            (Action::Switch(on), _) => {
                let Platform::Switch {
                    payload_on,
                    payload_off,
                    ..
                } = &cfg.platform
                else {
                    return;
                };
                let value = if on { payload_on } else { payload_off };
                self.command_payload(e, value, None, None)
                    .await
                    .map(|p| (p, Change::Switch(on)))
            }
            (Action::Basic(_, Some(cmd)), Some(_)) => {
                let cmd = *cmd;
                let template = cfg
                    .basic()
                    .and_then(|b| b.channel(cmd.field))
                    .and_then(|c| c.command_template.clone());
                let value = cmd.number.map_or_else(|| Var::str(&cmd.payload), Var::int);
                self.render_command_template(e, template, value, &cmd.payload, cmd.extra)
                    .await
                    .map(|payload| (payload, Change::Basic(Box::new(cmd.update))))
            }
            (action @ (Action::LightOn(_) | Action::LightOff(_)), Some(l))
                if let Some(t) = l.templates() =>
            {
                let (template, on, transition) = match &action {
                    Action::LightOn(p) => (&t.on, Some(p.as_ref()), p.transition),
                    Action::LightOff(p) => (&t.off, None, p.transition),
                    _ => unreachable!(),
                };
                let Some(Some(ent)) = self.ents.get_mut(e) else {
                    return;
                };
                let Native::Light(n) = &mut ent.native else {
                    return;
                };
                let vars = t.command(l, n, optimistic, on, transition);
                if optimistic && let Some(h) = &ent.handle {
                    h.stage(n.state(l));
                }
                self.render_command_template(
                    e,
                    Some(template.clone()),
                    Var::none(),
                    "None",
                    Some(vars),
                )
                .await
                .map(|payload| (payload, Change::TemplateLight))
            }
            (Action::LightOn(params), Some(l)) => {
                platforms::light_on(l, &params).map(|(p, patch)| {
                    // An optimistic light takes the command's attributes
                    // before it publishes (written once that is done), and
                    // the next call reads them (`should_update`: only if
                    // there were any).
                    let staged = optimistic && !patch.is_empty();
                    if staged
                        && let Some(Some(ent)) = self.ents.get_mut(e)
                        && let Native::Light(n) = &mut ent.native
                    {
                        patch.stage(n);
                        if let Some(h) = &ent.handle {
                            h.stage(n.state(l));
                        }
                    }
                    (Some(p.into_bytes()), Change::LightOn { staged })
                })
            }
            (Action::LightOff(params), Some(l)) => Ok((
                match l.basic() {
                    Some(b) => encode_action(&cfg, b.off()),
                    None => Some(platforms::light_off(l, &params).into_bytes()),
                },
                Change::LightOff,
            )),
            _ => return,
        };
        let (payload, change) = match made {
            Ok(m) => m,
            Err(err) => {
                let _ = reply.send(Err(err));
                return;
            }
        };
        let (Some(topic), Some(payload)) = (topic, payload) else {
            // A climate field with no command topic still runs its template.
            // HA logs an encoding error and returns success without sending.
            if matches!(
                change,
                Change::Climate(_) | Change::Notified(_) | Change::Basic(_) | Change::TemplateLight
            ) {
                self.assume(Then { e, serial, change });
            }
            let _ = reply.send(Ok(()));
            return;
        };
        if cfg.expiry.is_some()
            && let Some(err) = self.expiry_refused(&topic)
        {
            let _ = reply.send(Err(err));
            return;
        }
        let m = Message {
            topic,
            payload,
            qos: cfg.qos,
            retain: cfg.retain,
        };
        let reply = Reply {
            tx: reply,
            then: Some(Then { e, serial, change }),
        };
        if let Err(e) = self.publish(&m, cfg.expiry, Some(reply)).await {
            tracing::debug!("{e}");
        }
    }

    /// `MqttCommandTemplate.async_render`: `value` through the entity's
    /// command template, if it has one.
    async fn command_payload(
        &mut self,
        e: usize,
        value: &str,
        number: Option<Reading>,
        code: Option<&str>,
    ) -> Result<Option<Vec<u8>>, ServiceError> {
        let ent = self.ent(e).expect("command has a live entity");
        let template = ent.cfg.command_template.clone();
        let mut extra = None;
        if ent.cfg.domain == Domain::Lock && template.is_some() {
            let mut vars = Vars::new();
            vars.insert("code".into(), code.map_or_else(Var::none, Var::str));
            extra = Some(vars);
        }
        let value_var = number.map_or_else(|| Var::str(value), Reading::var);
        self.render_command_template(e, template, value_var, value, extra)
            .await
    }

    async fn render_command_template(
        &mut self,
        e: usize,
        template: Option<Arc<ha_core::template::Template>>,
        value_var: Var,
        value_text: &str,
        extra: Option<Vars>,
    ) -> Result<Option<Vec<u8>>, ServiceError> {
        let ent = self.ent(e).expect("command has a live entity");
        let Some(template) = template else {
            return Ok(encode_action(&ent.cfg, value_text));
        };
        let mut vars = Vars::new();
        vars.insert("value".into(), value_var);
        vars.insert("entity_id".into(), Var::str(ent.entity_id.as_str()));
        vars.insert(
            "name".into(),
            ent.name.as_deref().map_or_else(Var::none, Var::str),
        );
        vars.insert(
            "this".into(),
            Var::opt_state(self.hass.states().get(&ent.entity_id).as_ref()),
        );
        if let Some(extra) = extra {
            for (k, v) in extra {
                vars.insert(k, v);
            }
        }
        let home = ha_core::template::Home::new(self.hass.clone());
        let source = template.clone();
        let rendered = ha_core::template::run::run(move || {
            source.render_vars(Some(&home), &vars, TplMode::Lenient, false)
        })
        .await;
        let Some(r) = rendered else {
            return Err(ServiceError::Failed(
                "Could not render the command template".into(),
            ));
        };
        for (_, line) in &r.log {
            tracing::warn!("{line}");
        }
        match r.result {
            Ok(out) => {
                let text = out.as_text().unwrap_or_default();
                // `convert_outgoing_mqtt_payload`.
                Ok(bytes_literal(text).or_else(|| encode_action(&ent.cfg, text)))
            }
            Err(err) => {
                let mut p = Map::new();
                // MqttCommandTemplateException wraps HA's TemplateError.
                // Python exceptions retain their own class in its text.
                let error = err.0.strip_prefix("TemplateError: ").unwrap_or(&err.0);
                p.insert("error".into(), json!(error));
                p.insert("entity_id".into(), json!(ent.entity_id.as_str()));
                p.insert("command_template".into(), json!(template.source()));
                Err(ServiceError::validation(
                    super::DOMAIN,
                    "command_template_error",
                    Some(p),
                    format!(
                        "TemplateError: {error} rendering template for entity '{}', template: '{}' and payload: \
                         {value_text}",
                        ent.entity_id,
                        template.source()
                    ),
                ))
            }
        }
    }

    /// An optimistic entity takes what a command it published assumes,
    /// and is written (`async_write_ha_state`).
    fn assume(&mut self, then: Then) {
        let Then { e, serial, change } = then;
        let Some(Some(ent)) = self.ents.get_mut(e) else {
            return;
        };
        if ent.serial != serial {
            return;
        }
        let optimistic = ent.cfg.optimistic();
        let cfg_optimistic = ent.cfg.optimistic;
        let write = match (&ent.cfg.platform, &mut ent.native, change) {
            (Platform::Notify, native, Change::Notified(context)) => {
                let clock = self.hass.clock();
                *native = Native::LastAction(
                    Some(ha_core::isoformat(clock.now()).into()),
                    Recent::new(clock, *context),
                );
                true
            }
            (Platform::Climate(c), Native::Climate(s), Change::Climate(cmd)) => {
                s.finish(c, cfg_optimistic, cmd)
            }
            (Platform::Vacuum(_), _, Change::Vacuum) => true,
            (Platform::Actuator(a), Native::Actuator(state), Change::Operate(op)) => {
                a.assume(state, &op, optimistic, cfg_optimistic)
            }
            (_, Native::Switch(on), Change::Switch(to)) if optimistic => {
                *on = Some(to);
                true
            }
            (Platform::Light(l), Native::Light(n), Change::Basic(update)) => {
                l.basic().is_some_and(|b| b.apply(n, *update, optimistic))
            }
            (_, Native::Light(_), Change::TemplateLight) => optimistic,
            (_, Native::Light(n), Change::LightOn { staged }) => {
                if optimistic {
                    n.on = Some(true);
                }
                optimistic || staged
            }
            (_, Native::Light(n), Change::LightOff) if optimistic => {
                n.on = Some(false);
                true
            }
            _ => false,
        };
        if write {
            self.write(e);
        }
    }

    /// `MQTT.async_publish`. With `reply`, the answer goes there once the
    /// broker has it (QoS 0: once sent).
    async fn publish(
        &mut self,
        m: &Message,
        expiry: Option<u32>,
        reply: Option<Reply>,
    ) -> Result<(), String> {
        let fail = |reply: Option<Reply>, why: &str| {
            // `_async_wait_for_mid_or_raise`'s `mqtt_broker_error`.
            let message = format!("Error talking to MQTT: {}", why.trim_end_matches('.'));
            if let Some(reply) = reply {
                let mut p = Map::new();
                p.insert("error_message".into(), json!(why));
                let _ = reply.tx.send(Err(ServiceError::translated(
                    super::DOMAIN,
                    "mqtt_broker_error",
                    Some(p),
                    message.clone(),
                )));
            }
            Err(message)
        };
        // A lock's command template can contain a user-supplied code.
        let log_payload = || {
            if matches!(
                reply
                    .as_ref()
                    .and_then(|r| r.then.as_ref())
                    .map(|t| &t.change),
                Some(Change::Operate(
                    Operation::Lock | Operation::Unlock | Operation::Release
                ))
            ) {
                std::borrow::Cow::Borrowed("<redacted>")
            } else {
                String::from_utf8_lossy(&m.payload)
            }
        };
        if m.qos == 0 {
            let mid = self.bump_mid();
            tracing::debug!(
                "Transmitting{} message on {}: '{}', mid: {mid}, qos: 0",
                if m.retain { " retained" } else { "" },
                m.topic,
                log_payload(),
            );
            if !self.connected {
                return fail(reply, "The client is not currently connected.");
            }
            let bytes = packet::publish(
                self.version(),
                &packet::Out {
                    topic: &m.topic,
                    payload: &m.payload,
                    qos: 0,
                    retain: m.retain,
                    dup: false,
                    packet_id: mid,
                    expiry,
                },
            );
            let sent_at = Instant::now();
            let sent = self.send(&bytes).await;
            if let Some(reply) = reply {
                match sent {
                    true => self.done(reply),
                    // paho queued it (`MQTT_ERR_SUCCESS`) and never wrote
                    // it: no `on_publish`, so HA waits out `TIMEOUT_ACK`.
                    false => self.stalled.push((sent_at + TIMEOUT_ACK, mid, reply)),
                }
            }
            return Ok(());
        }
        // paho's `MQTT_ERR_QUEUE_SIZE`: its packet id is taken (every one
        // is), or the kept messages are as large as they may be.
        let size = m.topic.len() + m.payload.len();
        if self.outbound_bytes + size > OUTBOUND_BYTES {
            return fail(reply, "Message queue full.");
        }
        let Some(mid) = self.take_mid() else {
            return fail(reply, "Message queue full.");
        };
        tracing::debug!(
            "Transmitting{} message on {}: '{}', mid: {mid}, qos: {}",
            if m.retain { " retained" } else { "" },
            m.topic,
            log_payload(),
            m.qos
        );
        self.outbound_bytes += size;
        // Kept until the broker has it: sent now if fewer than the limit
        // are unacknowledged, else when one is; a connection lost on the
        // way sends it again. paho keeps one published while disconnected
        // too, and answers that it isn't connected.
        let (reply, refused) = match self.connected {
            true => (reply, None),
            false => (None, reply),
        };
        self.outbound.push(Out {
            mid,
            message: m.clone(),
            expiry,
            stage: Stage::Unsent,
            dup: false,
            deadline: reply.as_ref().map(|_| Instant::now() + TIMEOUT_ACK),
            reply,
        });
        if !self.connected {
            return fail(refused, "The client is not currently connected.");
        }
        self.fill().await;
        Ok(())
    }

    // ------------------------------------------------------------ subscriptions

    // Keep unchanged subscriptions (and their retained-message history)
    // across automation reloads. The same table survives a broker reconnect.
    fn sync_triggers(&mut self, wanted: &ha_mqtt::Filters) {
        let removed: Vec<_> = self
            .triggers
            .keys()
            .filter(|id| !wanted.contains_key(id))
            .copied()
            .collect();
        for id in removed {
            if let Some((i, _)) = self.triggers.remove(&id) {
                self.unsubscribe(i);
            }
        }
        for (&id, filter) in wanted {
            if !self.triggers.contains_key(&id) {
                let i = self.subscribe(&filter.topic, filter.qos, Owner::Trigger(id));
                self.triggers.insert(id, (i, filter.clone()));
            }
        }
    }

    /// `async_subscribe`: track it, and ask the broker if connected.
    fn subscribe(&mut self, topic: &str, qos: u8, owner: Owner) -> usize {
        let topic = SmolStr::new(topic);
        let wildcard = topic.contains(['+', '#']);
        let id = if wildcard {
            self.ids.get_or_generate(&topic)
        } else {
            1
        };
        let sub = Sub {
            topic: topic.clone(),
            qos,
            wildcard,
            id,
            owner,
            got_retained: false,
            retained_topics: HashSet::new(),
        };
        let i = match self.free_subs.pop() {
            Some(i) => {
                self.subs[i] = Some(sub);
                i
            }
            None => {
                self.subs.push(Some(sub));
                self.subs.len() - 1
            }
        };
        if wildcard {
            self.wildcards.push(i);
        } else {
            self.plain.entry(topic.clone()).or_default().push(i);
        }
        if self.connected {
            self.queue(&[(topic, qos)]);
            self.schedule_subscribe();
        }
        i
    }

    /// `_async_queue_subscriptions`.
    fn queue(&mut self, topics: &[(SmolStr, u8)]) {
        for (topic, qos) in topics {
            let max = self.max_qos.entry(topic.clone()).or_insert(0);
            if *max < *qos {
                *max = *qos;
            }
            let max = *max;
            match self.pending.iter_mut().find(|(t, _)| t == topic) {
                Some(p) => p.1 = max,
                None => self.pending.push((topic.clone(), max)),
            }
            self.unsubscribing.retain(|t| t != topic);
        }
    }

    /// `EnsureJobAfterCooldown.async_schedule`.
    fn schedule_subscribe(&mut self) {
        let at = Instant::now() + self.cooldown;
        self.subscribe_at = Some(self.subscribe_at.map_or(at, |t| t.max(at)));
    }

    /// `_async_queue_resubscribe`: every topic again, at its highest QoS,
    /// sorted.
    fn queue_resubscribe(&mut self) {
        self.max_qos.clear();
        for sub in self.subs.iter_mut().flatten() {
            sub.got_retained = false;
            sub.retained_topics = HashSet::new();
        }
        let mut topics: Vec<(SmolStr, u8)> = Vec::new();
        for sub in self.subs.iter().flatten() {
            match topics.iter_mut().find(|(t, _)| *t == sub.topic) {
                Some(t) => t.1 = t.1.max(sub.qos),
                None => topics.push((sub.topic.clone(), sub.qos)),
            }
        }
        topics.sort_by(|a, b| a.0.cmp(&b.0));
        self.queue(&topics);
    }

    /// `_async_perform_subscriptions`.
    async fn perform_subscriptions(&mut self) {
        if self.pending.is_empty() || !self.connected {
            return;
        }
        let mut pending = std::mem::take(&mut self.pending);
        // The wildcard ones first, one by one, in the order subscribed.
        let mut wild: Vec<(SmolStr, u8, u32)> = Vec::new();
        for &i in &self.wildcards {
            let Some(sub) = &self.subs[i] else { continue };
            if let Some(at) = pending.iter().position(|(t, _)| *t == sub.topic) {
                let (t, q) = pending.remove(at);
                wild.push((t, q, sub.id));
            }
        }
        let v = self.version();
        // With no packet id free, what is left stays pending, and goes
        // once an acknowledgement frees one ([`Client::id_freed`]).
        let mut wild = wild.into_iter();
        while let Some((topic, qos, id)) = wild.next() {
            let Some(mid) = self.ack_mid() else {
                tracing::error!("Error talking to MQTT: Message queue full");
                let mut rest: Vec<(SmolStr, u8)> = std::iter::once((topic, qos))
                    .chain(wild.map(|(t, q, _)| (t, q)))
                    .collect();
                rest.append(&mut pending);
                rest.append(&mut self.pending);
                self.pending = rest;
                return;
            };
            let bytes = packet::subscribe(
                v,
                mid,
                &[(topic.as_str(), qos)],
                self.identifiers.then_some(id),
            );
            tracing::debug!("Subscribing with mid: {mid} to topic {topic} with qos: {qos}");
            self.last_subscribe = Instant::now();
            if !self.send(&bytes).await {
                return;
            }
        }
        let mut start = 0;
        while start < pending.len() {
            let Some(mid) = self.ack_mid() else {
                tracing::error!("Error talking to MQTT: Message queue full");
                let mut rest = pending.split_off(start);
                rest.append(&mut self.pending);
                self.pending = rest;
                return;
            };
            let end = (start + MAX_SUBSCRIBES_PER_CALL).min(pending.len());
            let topics: Vec<(&str, u8)> = pending[start..end]
                .iter()
                .map(|(t, q)| (t.as_str(), *q))
                .collect();
            let bytes = packet::subscribe(v, mid, &topics, self.identifiers.then_some(1));
            tracing::debug!("Subscribing with mid: {mid} to topics with qos: {topics:?}");
            self.last_subscribe = Instant::now();
            if !self.send(&bytes).await {
                return;
            }
            start = end;
        }
    }

    /// `_async_remove` and `_async_unsubscribe`.
    fn unsubscribe(&mut self, i: usize) {
        let Some(sub) = self.subs[i].take() else {
            return;
        };
        self.free_subs.push(i);
        if sub.wildcard {
            self.wildcards.retain(|&w| w != i);
        } else if let Some(list) = self.plain.get_mut(&sub.topic) {
            list.retain(|&p| p != i);
            if list.is_empty() {
                self.plain.remove(&sub.topic);
            }
        }
        if !self.connected {
            return;
        }
        let still: Vec<u8> = self
            .subs
            .iter()
            .flatten()
            .filter(|s| s.topic == sub.topic)
            .map(|s| s.qos)
            .collect();
        if !still.is_empty() {
            if self.max_qos.get(&sub.topic).copied().unwrap_or(0) == 0 {
                return;
            }
            self.max_qos
                .insert(sub.topic.clone(), still.into_iter().max().unwrap_or(0));
            return;
        }
        self.max_qos.remove(&sub.topic);
        self.pending.retain(|(t, _)| *t != sub.topic);
        if !self.unsubscribing.contains(&sub.topic) {
            self.unsubscribing.push(sub.topic.clone());
        }
        let at = Instant::now() + UNSUBSCRIBE_COOLDOWN;
        self.unsubscribe_at = Some(self.unsubscribe_at.map_or(at, |t| t.max(at)));
    }

    /// `_async_perform_unsubscribes`.
    async fn perform_unsubscribes(&mut self) {
        if self.unsubscribing.is_empty() {
            return;
        }
        let topics = std::mem::take(&mut self.unsubscribing);
        // Disconnected: nothing to tell the broker (a clean session; the
        // next connection subscribes only what is wanted then), and no id
        // to take.
        if !self.connected {
            for t in &topics {
                self.ids.release(t);
            }
            return;
        }
        let v = self.version();
        for chunk in topics.chunks(MAX_SUBSCRIBES_PER_CALL) {
            let Some(mid) = self.ack_mid() else {
                tracing::error!("Error talking to MQTT: Message queue full");
                break;
            };
            let list: Vec<&str> = chunk.iter().map(SmolStr::as_str).collect();
            let bytes = packet::unsubscribe(v, mid, &list);
            if !self.send(&bytes).await {
                break;
            }
        }
        for t in &topics {
            self.ids.release(t);
        }
    }

    // ------------------------------------------------------------ messages

    /// `_async_mqtt_on_message`: every matching subscription's callback,
    /// then the entities' state writes.
    async fn message(
        &mut self,
        topic: &[u8],
        payload: &[u8],
        qos: u8,
        retain: bool,
        ids: &packet::Ids,
    ) {
        let Ok(topic) = std::str::from_utf8(topic) else {
            tracing::warn!(
                "Skipping received{} message on invalid topic {:?}",
                if retain { " retained" } else { "" },
                topic
            );
            return;
        };
        let filter_ids = self.identifiers && !ids.as_slice().is_empty();
        let ids = ids.as_slice();
        // The owners of the subscriptions it reaches, in a buffer kept
        // between messages (`_matching_subscriptions`). A retained message
        // reaches a subscription once per topic (`_retained_topics`).
        let mut owners = std::mem::take(&mut self.scratch);
        owners.clear();
        let take = |sub: &mut Sub| -> bool {
            if !retain {
                return true;
            }
            if !sub.wildcard {
                return !std::mem::replace(&mut sub.got_retained, true);
            }
            sub.retained_topics.insert(SmolStr::new(topic))
        };
        if let Some(list) = self.plain.get(topic)
            && !(filter_ids && !ids.contains(&1))
        {
            for &i in list {
                if let Some(sub) = &mut self.subs[i]
                    && take(sub)
                {
                    owners.push(sub.owner);
                }
            }
        }
        for &i in &self.wildcards {
            if let Some(sub) = &mut self.subs[i]
                && matches(&sub.topic, topic)
                && !(filter_ids && !ids.contains(&sub.id))
                && take(sub)
            {
                owners.push(sub.owner);
            }
        }
        if retain {
            // MqttEvent._event_received ignores replay before rendering. Other
            // callbacks (including availability on this topic) still run.
            owners.retain(|o| !matches!(o, Owner::State(e) if self.ent(*e).is_some_and(|ent| ent.cfg.domain == Domain::Event)));
        }
        // Trigger encodings are independent of the entities on this topic.
        if !self.triggers.is_empty() {
            for owner in &owners {
                if let Owner::Trigger(id) = owner
                    && let Some((_, filter)) = self.triggers.get(id)
                {
                    trigger_message(&self.hass, filter, topic, payload, qos).await;
                }
            }
            owners.retain(|o| !matches!(o, Owner::Trigger(_)));
        }
        if owners.is_empty() {
            self.scratch = owners;
            return;
        }
        let Ok(text) = std::str::from_utf8(payload) else {
            warn_decode(topic, payload, "utf-8");
            self.scratch = owners;
            return;
        };
        // Discovery first: it doesn't share topics with entities.
        let mut entities = false;
        for &owner in &owners {
            match owner {
                Owner::Discovery => self.discovery_message(topic, text),
                _ => entities = true,
            }
        }
        if entities {
            owners.retain(|o| *o != Owner::Discovery);
            self.entity_messages(topic, payload, text, &owners).await;
        }
        self.scratch = owners;
        self.flush_writes();
    }

    /// Every entity callback for one message: templates rendered together
    /// on a render thread, then applied in order.
    async fn entity_messages(&mut self, topic: &str, raw: &[u8], text: &str, owners: &[Owner]) {
        // No template: nothing to render, nothing to set up for it.
        let templated = |o: &Owner| match *o {
            Owner::State(e) => self.ent(e).is_some_and(|e| {
                e.cfg.value_template.is_some()
                    || e.cfg.reset_template.is_some()
                    || e.cfg.report_templates().is_some()
            }),
            Owner::Topic(e, kind) => self
                .ent(e)
                .is_some_and(|e| topic_template(&e.cfg, kind).is_some()),
            Owner::Availability(e, a) => self
                .ent(e)
                .and_then(|e| e.cfg.availability.get(a))
                .is_some_and(|a| a.template.is_some()),
            Owner::Attributes(e) => self
                .ent(e)
                .is_some_and(|e| e.cfg.attributes_template.is_some()),
            Owner::Discovery | Owner::Trigger(_) => false,
        };
        if !owners.iter().any(templated) {
            for owner in owners {
                self.callback(*owner, topic, raw, text, None, None);
            }
            return;
        }
        let mut jobs = Vec::new();
        let mut scheduled = Vec::with_capacity(owners.len());
        let mut value_json: Option<Option<Var>> = None;
        for owner in owners {
            let template = match *owner {
                Owner::State(e) => self.ent(e).and_then(|e| e.cfg.value_template.clone()),
                Owner::Topic(e, kind) => self.ent(e).and_then(|e| topic_template(&e.cfg, kind)),
                Owner::Availability(e, a) => self
                    .ent(e)
                    .and_then(|e| e.cfg.availability.get(a))
                    .and_then(|a| a.template.clone()),
                Owner::Attributes(e) => self.ent(e).and_then(|e| e.cfg.attributes_template.clone()),
                Owner::Discovery | Owner::Trigger(_) => None,
            };
            let reset = match *owner {
                Owner::State(e) => self.ent(e).and_then(|ent| ent.cfg.reset_template.clone()),
                _ => None,
            };
            let light = match *owner {
                Owner::State(e) => self
                    .ent(e)
                    .and_then(|ent| ent.cfg.report_templates())
                    .cloned(),
                _ => None,
            };
            if template.is_none() && reset.is_none() && light.is_none() {
                scheduled.push(false);
                continue;
            };
            let e = match *owner {
                Owner::State(e)
                | Owner::Topic(e, _)
                | Owner::Availability(e, _)
                | Owner::Attributes(e) => e,
                Owner::Discovery | Owner::Trigger(_) => unreachable!("handled above"),
            };
            let json = value_json
                .get_or_insert_with(|| {
                    serde_json::from_str::<Value>(text)
                        .ok()
                        .map(|v| Var::json(&v))
                })
                .clone();
            let Some(ent) = self.ent(e) else {
                scheduled.push(false);
                continue;
            };
            let mut vars = Vars::new();
            if let Owner::Topic(_, ActuatorTopic::CoverPosition | ActuatorTopic::CoverTilt) = *owner
                && let Platform::Actuator(a) = &ent.cfg.platform
                && let Actuator::Cover(c) = a.as_ref()
            {
                c.template_vars(&mut vars);
            }
            vars.insert("entity_id".into(), Var::str(ent.entity_id.as_str()));
            vars.insert(
                "name".into(),
                ent.name.as_deref().map_or_else(Var::none, Var::str),
            );
            vars.insert(
                "this".into(),
                Var::opt_state(self.hass.states().get(&ent.entity_id).as_ref()),
            );
            vars.insert("value".into(), Var::str(text));
            if let Some(json) = json {
                vars.insert("value_json".into(), json);
            }
            scheduled.push(true);
            jobs.push((template, reset, light, vars));
        }
        let home = ha_core::template::Home::new(self.hass.clone());
        let mut rendered = ha_core::template::run::run(move || {
            jobs.into_iter()
                .map(|(value, reset, light, vars)| {
                    let render = |t: &Arc<ha_core::template::Template>| {
                        t.render_vars(Some(&home), &vars, TplMode::Lenient, false)
                    };
                    let fields = light
                        .as_ref()
                        .and_then(|l| l.templates())
                        .map(|t| t.fields().map(render).collect::<Vec<_>>());
                    (
                        value.as_ref().map(render),
                        reset.as_ref().map(render),
                        fields,
                    )
                })
                .collect::<Vec<_>>()
        })
        .await
        .unwrap_or_default()
        .into_iter();
        for (owner, scheduled) in owners.iter().zip(scheduled) {
            if !scheduled {
                self.callback(*owner, topic, raw, text, None, None);
                continue;
            }
            let Some((render, reset, fields)) = rendered.next() else {
                // Never substitute a raw payload when the render thread failed.
                tracing::error!("Could not render the template for a message on {topic}");
                continue;
            };
            if let (Owner::State(e), Some(fields)) = (*owner, fields) {
                if let Some(Some(ent)) = self.ents.get_mut(e)
                    && let Native::Light(n) = &mut ent.native
                    && let Some(l) = ent.cfg.light()
                    && let Some(t) = l.templates()
                    && t.report(l, n, topic, text, &fields)
                {
                    self.writes.retain(|&w| w != e);
                    self.writes.push(e);
                }
            } else {
                self.callback(*owner, topic, raw, text, render, reset);
            }
        }
    }

    fn ent(&self, i: usize) -> Option<&Ent> {
        self.ents.get(i).and_then(Option::as_ref)
    }

    /// `available`.
    fn available(&self, e: &Ent) -> bool {
        if !self.connected
            && !matches!(
                self.hass.core_state(),
                CoreState::Stopping | CoreState::FinalWrite | CoreState::Stopped
            )
        {
            return false;
        }
        let topics = e.available.is_empty()
            || match e.cfg.mode {
                Mode::All => e.available.iter().all(|a| *a),
                Mode::Any => e.available.iter().any(|a| *a),
                Mode::Latest => e.latest,
            };
        topics && e.expired != Some(true)
    }

    /// One callback (`_message_callback`): the message, then a state
    /// write if what the callback tracks changed.
    fn callback(
        &mut self,
        owner: Owner,
        topic: &str,
        raw: &[u8],
        text: &str,
        render: Option<Render>,
        reset: Option<Render>,
    ) {
        let e = match owner {
            Owner::State(e)
            | Owner::Topic(e, _)
            | Owner::Availability(e, _)
            | Owner::Attributes(e) => e,
            Owner::Discovery | Owner::Trigger(_) => return,
        };
        let Some(ent) = self.ents.get(e).and_then(Option::as_ref) else {
            return;
        };
        let force = ent.cfg.force_update;
        let default = matches!(owner, Owner::Topic(_, ActuatorTopic::Light(_)))
            || (matches!(ent.cfg.domain, Domain::Sensor | Domain::Event)
                && matches!(owner, Owner::State(_)));
        // A state message makes an `expire_after` value fresh before its
        // template is rendered.
        let mut changed = matches!(owner, Owner::State(_)) && self.fresh(e);
        let Some(ent) = self.ents.get(e).and_then(Option::as_ref) else {
            return;
        };
        // `Some(None)`: the message is ignored (what the callback tracks
        // is still compared); `None`: an error, logged, and no write.
        let value: Option<Option<Cow<'_, str>>> = match render {
            None => Some(Some(Cow::Borrowed(text))),
            Some(r) => {
                for (_, line) in &r.log {
                    tracing::warn!("{line}");
                }
                let topic_tpl = match owner {
                    Owner::Topic(_, kind) => topic_template(&ent.cfg, kind),
                    _ => None,
                };
                let source = match owner {
                    Owner::State(_) => ent.cfg.value_template.as_ref(),
                    Owner::Topic(_, _) => topic_tpl.as_ref(),
                    Owner::Availability(_, a) => ent
                        .cfg
                        .availability
                        .get(a)
                        .and_then(|a| a.template.as_ref()),
                    Owner::Attributes(_) => ent.cfg.attributes_template.as_ref(),
                    Owner::Discovery | Owner::Trigger(_) => None,
                }
                .map_or("", |t| t.source());
                match r.result {
                    Ok(out) => Some(Some(Cow::Owned(
                        out.as_text().unwrap_or_default().to_owned(),
                    ))),
                    Err(err) if jinja_error(&err.0) => match default {
                        // `PayloadSentinel.DEFAULT`: the message is
                        // ignored.
                        true => Some(None),
                        false => {
                            tracing::error!(
                                "Error parsing value: {} (value: {text}, template: {source})",
                                err.0.split_once(": ").map_or(err.0.as_str(), |(_, m)| m)
                            );
                            Some(Some(Cow::Borrowed(text)))
                        }
                    },
                    Err(err) => {
                        tracing::warn!(
                            "{} rendering template for entity '{}', template: \
                             '{source}'{} and payload: {text}",
                            err.0,
                            ent.entity_id,
                            if default {
                                ", default value: default"
                            } else {
                                ""
                            }
                        );
                        None
                    }
                }
            }
        };
        let Some(value) = value else {
            return;
        };
        changed |= match (owner, value) {
            (Owner::State(_), Some(value)) => self.on_state(e, topic, raw, &value),
            (Owner::Topic(_, kind), Some(value)) => self.on_topic(e, kind, topic, text, &value),
            (Owner::Availability(_, a), Some(value)) => self.on_availability(e, a, &value),
            (Owner::Attributes(_), Some(value)) => self.on_attributes(e, &value),
            _ => false,
        };
        if let Some(reset) = reset
            && let Some(Some(ent)) = self.ents.get_mut(e)
            && let Native::Sensor(sensor) = &mut ent.native
        {
            for (_, line) in &reset.log {
                tracing::warn!("{line}");
            }
            match reset.result {
                Ok(out) => {
                    changed |= sensor.update_reset(out.as_text().unwrap_or_default(), topic, text)
                }
                Err(err) => tracing::warn!("{} rendering last_reset for {}", err.0, ent.entity_id),
            }
        }
        if changed || force {
            self.writes.retain(|&w| w != e);
            self.writes.push(e);
        }
    }

    /// A timer `after` from now; `None` for one past [`HORIZON`], which
    /// never comes due (`cv.positive_int` has no bound, and a deadline near
    /// the end of `Instant`'s range would panic in tokio's rounding).
    fn set_timer(&mut self, after: Duration, timer: Timer) -> Option<TimerKey> {
        if after > HORIZON {
            return None;
        }
        let at = Instant::now().checked_add(after)?;
        self.timer_seq += 1;
        let key = (at, self.timer_seq);
        self.timers.insert(key, timer);
        Some(key)
    }

    fn timer(&mut self, timer: Timer, key: TimerKey) {
        match timer {
            Timer::Expire(e) => {
                if let Some(Some(ent)) = self.ents.get_mut(e)
                    && ent.expire_timer == Some(key)
                {
                    ent.expire_timer = None;
                    ent.expired = Some(true);
                    self.writes.push(e);
                }
            }
            Timer::OffDelay(e) => {
                if let Some(Some(ent)) = self.ents.get_mut(e)
                    && ent.off_timer == Some(key)
                {
                    ent.off_timer = None;
                    ent.native = Native::Binary(Some(false));
                    self.writes.push(e);
                }
            }
        }
    }

    /// `expire_after`: a state message makes the value fresh, and its
    /// timer starts again. True if it had expired.
    fn fresh(&mut self, e: usize) -> bool {
        let Some(ent) = self.ents.get(e).and_then(Option::as_ref) else {
            return false;
        };
        let Some(after) = ent.cfg.expire_after.filter(|a| *a > 0) else {
            return false;
        };
        if let Some(k) = ent.expire_timer {
            self.timers.remove(&k);
        }
        let key = self.set_timer(Duration::from_secs(after), Timer::Expire(e));
        let Some(Some(ent)) = self.ents.get_mut(e) else {
            return false;
        };
        ent.expire_timer = key;
        ent.expired.replace(false) != Some(false)
    }

    /// A state message's value (`_update_state`, `_state_message_received`).
    /// True if the value changed.
    fn on_state(&mut self, e: usize, topic: &str, raw: &[u8], value: &str) -> bool {
        let Some(Some(ent)) = self.ents.get_mut(e) else {
            return false;
        };
        match &ent.cfg.platform {
            Platform::Event { types, .. } => {
                if matches!(value, "" | "None" | "{}") {
                    return false;
                }
                let Ok(mut attrs) = serde_json::from_str::<Map<String, Value>>(value) else {
                    tracing::warn!("No valid JSON event payload detected on topic {topic}");
                    return false;
                };
                let Some(kind) = attrs.remove("event_type") else {
                    tracing::warn!("Missing event_type on topic {topic}");
                    return false;
                };
                let Native::Event(last) = &mut ent.native else {
                    return false;
                };
                if !last.trigger(
                    &self.hass,
                    types,
                    &ha_core::py::str_json(&kind),
                    Some(attrs),
                ) {
                    tracing::warn!("Invalid event type for {} on topic {topic}", ent.entity_id);
                    return false;
                }
                true
            }
            Platform::Sensor {
                device_class,
                state_class,
                unit,
                precision,
                options,
                ..
            } => {
                let Native::Sensor(sensor) = &mut ent.native else {
                    return false;
                };
                if value == "None" {
                    sensor.put(None)
                } else if entity::numeric_expected(
                    device_class.as_deref(),
                    state_class.as_deref(),
                    unit.as_deref(),
                    *precision,
                ) {
                    if value.is_empty() {
                        tracing::debug!("Ignore empty state from '{topic}'");
                        false
                    } else {
                        sensor.put(Some(value))
                    }
                } else if let Some(o) = options
                    && !o.iter().any(|x| x == value)
                {
                    tracing::warn!(
                        "Ignoring invalid option received on topic '{topic}', got '{value}', \
                         allowed: {}",
                        o.join(", ")
                    );
                    false
                } else if matches!(device_class.as_deref(), None | Some("enum")) {
                    if value.chars().count() > MAX_STATE {
                        tracing::warn!(
                            "Cannot update state for entity {} after processing payload on \
                             topic {topic}. The requested state ({}) exceeds the maximum \
                             allowed length ({MAX_STATE}). Fall back to unknown, failed \
                             state: {}",
                            ent.entity_id,
                            value.chars().count(),
                            value.chars().take(8192).collect::<String>()
                        );
                        tracing::warn!("Invalid state message '{value}' from '{topic}'");
                        sensor.put(None)
                    } else {
                        sensor.put(Some(value))
                    }
                } else {
                    // `timestamp` and `date`: `dt_util.parse_datetime`,
                    // then a date in the payload's own offset, or the time
                    // in UTC.
                    let date = device_class.as_deref() == Some("date");
                    match parse_datetime(value) {
                        Some((local, _)) if date => sensor.put(Some(&local.date().to_string())),
                        Some((local, Some(offset))) => sensor.timestamp(local, offset),
                        Some((_, None)) => {
                            tracing::error!(
                                "Invalid datetime: {} provides state '{value}', which is \
                                 missing timezone information",
                                ent.entity_id
                            );
                            false
                        }
                        None => {
                            tracing::warn!("Invalid state message '{value}' from '{topic}'");
                            sensor.put(None)
                        }
                    }
                }
            }
            Platform::BinarySensor {
                payload_on,
                payload_off,
                off_delay,
                ..
            } => {
                let payload = ha_core::py::strip(value);
                if payload.is_empty() {
                    tracing::debug!(
                        "Empty template output for entity: {} with state topic: {topic}. \
                         Payload: '{}'",
                        ent.entity_id,
                        String::from_utf8_lossy(raw)
                    );
                    return false;
                }
                let on = if value == payload_on {
                    Some(true)
                } else if value == payload_off {
                    Some(false)
                } else if value == "None" {
                    None
                } else {
                    tracing::info!(
                        "No matching payload found for entity: {} with state topic: {topic}. \
                         Payload: '{}'{}",
                        ent.entity_id,
                        String::from_utf8_lossy(raw),
                        match &ent.cfg.value_template {
                            Some(t) => format!(
                                ", template output: '{value}', with value template '{}'",
                                t.source()
                            ),
                            None => String::new(),
                        }
                    );
                    return false;
                };
                let changed = !matches!(ent.native, Native::Binary(old) if old == on);
                ent.native = Native::Binary(on);
                let off_delay = *off_delay;
                let old = ent.off_timer.take();
                if let Some(k) = old {
                    self.timers.remove(&k);
                }
                if on == Some(true)
                    && let Some(delay) = off_delay
                {
                    let key = self.set_timer(Duration::from_secs(delay), Timer::OffDelay(e));
                    if let Some(Some(ent)) = self.ents.get_mut(e) {
                        ent.off_timer = key;
                    }
                }
                changed
            }
            Platform::Actuator(a) => {
                let Native::Actuator(state) = &mut ent.native else {
                    return false;
                };
                a.report(state, value)
            }
            Platform::Select(options) => {
                if value.trim().is_empty() {
                    return false;
                }
                let next = if value.eq_ignore_ascii_case("none") {
                    None
                } else if options.iter().any(|o| o == value) {
                    Some(value)
                } else {
                    tracing::error!(
                        "Invalid option for {}: '{value}' (valid options: {})",
                        ent.entity_id,
                        ha_core::py::str_json(&json!(options.as_ref()))
                    );
                    return false;
                };
                if matches!(&ent.native, Native::Select(old) if old.as_deref() == next) {
                    return false;
                }
                ent.native = Native::Select(next.map(SmolStr::new));
                true
            }
            Platform::Number(n) => {
                let Some(next) = n.report(&ent.entity_id, value) else {
                    return false;
                };
                let Native::Number(old) = &mut ent.native else {
                    return false;
                };
                if *old == next {
                    return false;
                }
                let changed = !old.zip(next).is_some_and(|(a, b)| a.same_value(b));
                *old = next;
                if !changed && let Some(h) = &ent.handle {
                    h.update_reading(next);
                }
                changed
            }
            Platform::Vacuum(_) => match &mut ent.native {
                Native::Vacuum(state) => state.update(value),
                _ => false,
            },
            Platform::Climate(_)
            | Platform::Notify
            | Platform::Button { .. }
            | Platform::Scene { .. } => false,
            // `_state_message_received`: a payload the map doesn't have is ignored.
            Platform::Switch { .. } => match platforms::switch_value(&ent.cfg.platform, value) {
                Some(on) => {
                    let changed = !matches!(ent.native, Native::Switch(old) if old == on);
                    ent.native = Native::Switch(on);
                    changed
                }
                None => false,
            },
            Platform::Light(l) => {
                let Native::Light(n) = &mut ent.native else {
                    return false;
                };
                match &l.schema {
                    entity::LightSchema::Basic(b) => b.power(n, value),
                    // No field templates, just the raw power report.
                    entity::LightSchema::Template(t) => t.report(l, n, topic, value, &[]),
                    entity::LightSchema::Json => platforms::light_message(
                        n,
                        l,
                        ent.features,
                        ent.entity_id.as_str(),
                        topic,
                        value,
                    ),
                }
            }
        }
    }

    fn on_topic(
        &mut self,
        e: usize,
        kind: ActuatorTopic,
        topic: &str,
        raw: &str,
        value: &str,
    ) -> bool {
        let Some(Some(ent)) = self.ents.get_mut(e) else {
            return false;
        };
        if let (ActuatorTopic::Climate(field), Platform::Climate(c), Native::Climate(s)) =
            (kind, &ent.cfg.platform, &mut ent.native)
        {
            return s.update(c, field, value);
        }
        if let (ActuatorTopic::Light(field), Platform::Light(l), Native::Light(n)) =
            (kind, &ent.cfg.platform, &mut ent.native)
        {
            return l.basic().is_some_and(|b| b.report(n, l, field, value));
        }
        let (Platform::Actuator(a), Native::Actuator(state)) = (&ent.cfg.platform, &mut ent.native)
        else {
            return false;
        };
        a.report_topic(state, kind, topic, raw, value)
    }

    fn on_availability(&mut self, e: usize, a: usize, value: &str) -> bool {
        let Some(ent) = self.ent(e) else {
            return false;
        };
        let before = self.available(ent);
        let Some(Some(ent)) = self.ents.get_mut(e) else {
            return false;
        };
        let Some(conf) = ent.cfg.availability.get(a) else {
            return false;
        };
        if value == conf.available {
            ent.available[a] = true;
            ent.latest = true;
        } else if value == conf.not_available {
            ent.available[a] = false;
            ent.latest = false;
        }
        let Some(ent) = self.ent(e) else {
            return false;
        };
        before != self.available(ent)
    }

    fn on_attributes(&mut self, e: usize, value: &str) -> bool {
        let Some(Some(ent)) = self.ents.get_mut(e) else {
            return false;
        };
        match serde_json::from_str::<Value>(value) {
            Err(_) => {
                tracing::warn!("Erroneous JSON: {value}");
                false
            }
            Ok(Value::Object(m)) => {
                let domain = ent.cfg.domain;
                let filtered: Map<String, Value> = m
                    .into_iter()
                    .filter(|(k, _)| !entity::attribute_blocked(domain, k))
                    .collect();
                let changed = ent.attrs.as_ref() != Some(&filtered);
                ent.attrs = Some(filtered);
                changed
            }
            Ok(_) => {
                tracing::warn!("JSON result was not a dictionary");
                false
            }
        }
    }

    /// `process_write_state_requests`: each entity once, the last asked
    /// first (`popitem`).
    fn flush_writes(&mut self) {
        while let Some(e) = self.writes.pop() {
            self.write(e);
        }
    }

    fn write_all_entities(&mut self) {
        for e in 0..self.ents.len() {
            if self.ents[e].is_some() {
                self.write(e);
            }
        }
    }

    /// `async_write_ha_state`.
    fn write(&mut self, e: usize) {
        self.write_with_context(e, None);
    }

    fn write_with_context(&mut self, e: usize, caller: Option<ha_core::Context>) {
        let Some(Some(ent)) = self.ents.get_mut(e) else {
            return;
        };
        // Entity._async_write_ha_state syncs capabilities when units change.
        // Snapshot the display unit once for limits, setpoint and reading.
        if let (Platform::Climate(c), Native::Climate(s)) = (&ent.cfg.platform, &mut ent.native) {
            let unit = c.system_unit();
            if std::mem::replace(&mut s.display_unit, unit) != unit
                && ent.registered
                && let Some(registry) = self.components.registry()
            {
                registry.update_entity(
                    ent.entity_id.as_str(),
                    ha_registry::EntityPatch {
                        capabilities: Some(Some(Value::Object(c.capabilities(unit)))),
                        ..Default::default()
                    },
                );
            }
        }
        let mut context = match &mut ent.native {
            Native::LastAction(_, recent) => recent.get(self.hass.clock()),
            _ => None,
        };
        let Some(ent) = self.ent(e) else { return };
        let available = self.available(ent);
        let on = match &ent.native {
            Native::Binary(on) | Native::Switch(on) => *on,
            Native::Light(n) => n.on,
            Native::Climate(_)
            | Native::Vacuum(_)
            | Native::Actuator(_)
            | Native::Event(_)
            | Native::Sensor(_)
            | Native::Select(_)
            | Native::Number(_)
            | Native::LastAction(..) => None,
        };
        let state = match (available, &ent.native) {
            (false, _) => Ok("unavailable".to_owned()),
            (true, Native::Climate(s)) => Ok(s.mode.as_deref().unwrap_or("unknown").to_owned()),
            (true, Native::Vacuum(s)) => Ok(s.activity.as_deref().unwrap_or("unknown").to_owned()),
            (true, Native::Event(last)) => Ok(last.state()),
            (true, Native::LastAction(at, _)) => Ok(at.as_deref().unwrap_or("unknown").to_owned()),
            (true, Native::Actuator(s)) => Ok(s.name().to_owned()),
            (true, Native::Select(current)) => {
                let Platform::Select(options) = &ent.cfg.platform else {
                    return;
                };
                Ok(current
                    .as_deref()
                    .filter(|v| options.iter().any(|o| o == v))
                    .unwrap_or("unknown")
                    .to_owned())
            }
            (true, Native::Number(value)) => {
                let Platform::Number(n) = &ent.cfg.platform else {
                    return;
                };
                Ok(value.map_or_else(|| "unknown".into(), |v| n.state(v)))
            }
            (true, Native::Sensor(s)) => match &s.value {
                None => Ok("unknown".to_owned()),
                Some(v) => sensor_state(ent, v),
            },
            (true, _) => Ok(match on {
                None => "unknown",
                Some(true) => "on",
                Some(false) => "off",
            }
            .to_owned()),
        };
        let state = match state {
            Ok(s) => s,
            Err(err) => {
                tracing::error!(
                    "Value error while updating state of {}, topic: '{}': {err}",
                    ent.entity_id,
                    ent.cfg.state_topic.as_deref().unwrap_or("None")
                );
                return;
            }
        };
        // A light's capability and state attributes, as the `light`
        // component makes them.
        let light = match (&ent.native, ent.cfg.light(), &ent.caps) {
            (Native::Light(n), Some(l), Some(caps)) => Some((caps, n.state(l))),
            _ => None,
        };
        let mut a = match &light {
            Some((caps, s)) => crate::light::attributes(caps, s, available),
            None if let (Platform::Climate(c), Native::Climate(s)) =
                (&ent.cfg.platform, &ent.native) =>
            {
                c.capabilities(s.display_unit)
            }
            None => ent.cfg.capabilities().unwrap_or_default(),
        };
        if available
            && let Native::Sensor(s) = &ent.native
            && let Some(reset) = s.reset()
        {
            a.insert("last_reset".into(), json!(reset));
        }
        if available && let Native::Event(last) = &ent.native {
            last.attributes(&mut a);
        }
        if available && let Some(attrs) = &ent.attrs {
            for (k, v) in attrs {
                a.insert(k.clone(), v.clone());
            }
        }
        if let Some(unit) = &ent.unit {
            a.insert("unit_of_measurement".into(), json!(unit));
        }
        // `assumed_state`: an optimistic entity.
        if ent.cfg.optimistic() {
            a.insert("assumed_state".into(), json!(true));
        }
        if let Some(dc) = ent.cfg.device_class() {
            a.insert("device_class".into(), json!(dc));
        }
        if let Some(p) = &ent.cfg.entity_picture {
            a.insert("entity_picture".into(), json!(p));
        }
        if let Some(icon) = &ent.icon {
            a.insert("icon".into(), json!(icon));
        }
        if let Some(f) = ent.friendly.as_ref().filter(|f| !f.is_empty()) {
            a.insert("friendly_name".into(), json!(f));
        }
        if available
            && let (Platform::Actuator(config), Native::Actuator(state)) =
                (&ent.cfg.platform, &ent.native)
        {
            config.attributes(state, ent.features, &mut a);
        }
        if available
            && let (Platform::Climate(c), Native::Climate(s)) = (&ent.cfg.platform, &ent.native)
        {
            c.attributes(s, &mut a);
        }
        if available
            && ent.features & crate::vacuum::feature::FAN_SPEED != 0
            && let Native::Vacuum(s) = &ent.native
        {
            a.insert("fan_speed".into(), s.speed.clone().unwrap_or(Value::Null));
        }
        if matches!(
            ent.cfg.platform,
            Platform::Climate(_)
                | Platform::Notify
                | Platform::Vacuum(_)
                | Platform::Light(_)
                | Platform::Actuator(_)
        ) {
            a.insert("supported_features".into(), json!(ent.features));
        }
        if let Some(h) = &ent.handle {
            match (&ent.cfg.platform, &ent.native) {
                (Platform::Actuator(config), Native::Actuator(state)) => {
                    context = h.set_actuator(
                        available,
                        config.clone(),
                        state.clone(),
                        ent.features,
                        self.hass.clock(),
                    );
                }
                (Platform::Climate(c), Native::Climate(s)) => {
                    h.set_climate(available, c, s.mode.clone())
                }
                (Platform::Vacuum(_), _) => h.set_vacuum(available, ent.features),
                (Platform::Select(o), Native::Select(current)) => {
                    context = h.set_select(available, o.clone(), current.clone(), self.hass.clock())
                }
                (Platform::Number(n), Native::Number(v)) => {
                    context = h.set_number(available, n.clone(), *v, self.hass.clock())
                }
                _ => h.set(
                    available,
                    on == Some(true),
                    light
                        .zip(ent.cfg.light())
                        .map(|((caps, s), l)| (caps, s, l)),
                ),
            }
        }
        match ent.cfg.force_update {
            true => {
                self.hass
                    .set_state_forced(ent.entity_id.clone(), state, a, None);
            }
            false => {
                self.hass.set_state_with_context(
                    ent.entity_id.clone(),
                    state,
                    a,
                    caller.or(context),
                );
            }
        }
    }

    // ------------------------------------------------------------ discovery

    /// `discovery.async_start`'s subscriptions.
    fn start_discovery(&mut self) {
        if !self.config.discovery {
            return;
        }
        let prefix = self.config.prefix.clone();
        let qos = self.config.discovery_qos;
        for c in super::tables::SUPPORTED_COMPONENTS {
            self.subscribe(&format!("{prefix}/{c}/+/config"), qos, Owner::Discovery);
        }
        for c in super::tables::SUPPORTED_COMPONENTS {
            self.subscribe(&format!("{prefix}/{c}/+/+/config"), qos, Owner::Discovery);
        }
        self.subscribe(&format!("{prefix}/device/+/config"), qos, Owner::Discovery);
        self.subscribe(
            &format!("{prefix}/device/+/+/config"),
            qos,
            Owner::Discovery,
        );
        self.last_discovery = Instant::now();
    }

    /// `async_discovery_message_received`.
    fn discovery_message(&mut self, topic: &str, payload: &str) {
        self.last_discovery = Instant::now();
        let parsed = match discovery::parse_topic(&self.config.prefix, topic) {
            Ok(Some(t)) => t,
            Ok(None) => return,
            Err(discovery::IllegalTopic) => {
                tracing::warn!(
                    "Received message on illegal discovery topic '{topic}'. The topic contains \
                     non allowed characters. For more information see \
                     https://www.home-assistant.io/integrations/mqtt/#discovery-topic"
                );
                return;
            }
        };
        let found = if parsed.component == "device" {
            let already: Vec<(String, String)> = self.discovered.keys().cloned().collect();
            discovery::device(
                parsed.node_id.as_deref(),
                &parsed.object_id,
                payload,
                already.iter().map(|(c, i)| (c.as_str(), i.as_str())),
            )
        } else {
            discovery::component(
                &parsed.component,
                parsed.node_id.as_deref(),
                &parsed.object_id,
                payload,
            )
            .map(|f| vec![f])
        };
        match found {
            Ok(found) => {
                for f in found {
                    self.process(f, topic);
                }
            }
            Err(Dropped::Warn(w)) => tracing::warn!("{w}"),
            Err(Dropped::Quiet) => {}
        }
    }

    /// `async_process_discovery_payload`.
    fn process(&mut self, f: Found, topic: &str) {
        let hash = (f.component.clone(), f.discovery_id.clone());
        let Some(domain) = Domain::of(&f.component) else {
            if !f.payload.is_empty() && self.unsupported.insert(f.component.clone()) {
                tracing::info!(
                    "hars does not run MQTT discovered {} entities yet: {} {}",
                    f.component,
                    f.component,
                    f.discovery_id
                );
            }
            return;
        };
        if let Some(&e) = self.discovered.get(&hash) {
            self.update(e, f, topic);
            return;
        }
        if f.payload.is_empty() {
            // A disabled entity's row and device go.
            if let Some((domain, unique_id)) = self.disabled.remove(&hash)
                && let Some(registry) = self.components.registry()
                && let Some(row) =
                    registry.entity_by_unique_id(domain.as_str(), super::DOMAIN, &unique_id)
            {
                registry.remove_entity(&row.entity_id);
                self.cleanup_device(row.device_id.as_deref());
            }
            return;
        }
        tracing::debug!("Found new component: {} {}", f.component, f.discovery_id);
        let cfg = match entity::Config::parse(domain, &f.payload) {
            Ok(cfg) => cfg,
            Err(err) => {
                let message = Value::Object(f.payload.clone());
                tracing::error!(
                    "Error '{err}' when processing MQTT discovery message topic: '{topic}', \
                     message: '{message}'"
                );
                return;
            }
        };
        self.add(cfg, hash, topic, f.payload);
    }

    /// The entity is new: its registry rows, its subscriptions, its first
    /// state (`_async_add_entity`, `async_added_to_hass`).
    fn add(
        &mut self,
        cfg: entity::Config,
        hash: (String, String),
        topic: &str,
        payload: Map<String, Value>,
    ) {
        if cfg.device.as_ref().is_some_and(|d| d.name.is_none()) {
            let got = Value::Object(payload.clone());
            tracing::info!(
                "MQTT device information always needs to include a name, got {got}, if device \
                 information is shared between multiple entities, the device name must be \
                 included in each entity's device configuration"
            );
        }
        // A unique id another running entity has: HA's platform refuses it.
        if let (Some(unique_id), Some(registry)) = (&cfg.unique_id, self.components.registry())
            && let Some(row) =
                registry.entity_by_unique_id(cfg.domain.as_str(), super::DOMAIN, unique_id)
            && self
                .ents
                .iter()
                .flatten()
                .any(|x| x.entity_id.as_str() == row.entity_id)
        {
            tracing::error!(
                "Platform mqtt does not generate unique IDs. ID {unique_id} already exists - \
                 ignoring {}",
                row.entity_id
            );
            return;
        }
        let cfg = with_system_unit(cfg, &self.hass, None);
        let name = cfg.entity_name();
        let Some(Shown {
            entity_id,
            registered,
            friendly,
            unit,
            convert_to,
            icon,
        }) = self.register(&cfg, &name, &hash)
        else {
            return;
        };
        if cfg.domain == Domain::Sensor && cfg.entity_category.as_deref() == Some("config") {
            tracing::error!(
                "Entity {entity_id} cannot be added as the entity category is set to config"
            );
            return;
        }
        let native = match (cfg.domain, cfg.light()) {
            (Domain::Event, _) => {
                Native::Event(crate::event::LastEvent::register(&self.hass, &entity_id))
            }
            (Domain::Sensor, _) => Native::Sensor(Default::default()),
            (Domain::BinarySensor, _) => Native::Binary(None),
            (Domain::Climate, _) => {
                let Platform::Climate(c) = &cfg.platform else {
                    return;
                };
                let mut state = Box::<super::climate::State>::default();
                state.configure(c, cfg.optimistic);
                Native::Climate(state)
            }
            (Domain::Vacuum, _) => Native::Vacuum(Box::default()),
            (Domain::Notify | Domain::Button | Domain::Scene, _) => Native::LastAction(
                self.hass
                    .restore()
                    .last_state(entity_id.as_str())
                    .as_ref()
                    .and_then(|s| s["state"].as_str())
                    .filter(|s| !matches!(*s, "unavailable" | "unknown"))
                    .map(SmolStr::new),
                Recent::default(),
            ),
            (Domain::Lock | Domain::Cover | Domain::Fan, _) => {
                let Platform::Actuator(a) = &cfg.platform else {
                    return;
                };
                Native::Actuator(a.initial(cfg.optimistic()))
            }
            (Domain::Number, _) => Native::Number(None),
            (Domain::Select, _) => Native::Select(None),
            (Domain::Switch, _) => Native::Switch(None),
            (Domain::Light, Some(l)) => Native::Light(Box::new(LightNative::new(l))),
            (Domain::Light, None) => return,
        };
        let expired = cfg.expire_after.filter(|a| *a > 0).map(|_| true);
        self.serial += 1;
        let handle = match (cfg.domain.commands(), &self.commands) {
            (true, Some(tx)) => Some(Arc::new(Handle::new(
                entity_id.clone(),
                self.serial,
                tx.clone(),
            ))),
            _ => None,
        };
        let ent = Ent {
            serial: self.serial,
            features: cfg.supported_features(),
            caps: cfg.light_caps(cfg.supported_features()),
            handle,
            available: vec![false; cfg.availability.len()],
            latest: false,
            hash: hash.clone(),
            topic: topic.to_owned(),
            payload,
            entity_id,
            registered,
            name,
            friendly,
            native,
            attrs: None,
            expired,
            expire_timer: None,
            off_timer: None,
            subs: Vec::new(),
            unit,
            convert_to,
            icon,
            cfg,
        };
        let e = match self.free_ents.pop() {
            Some(e) => {
                self.ents[e] = Some(ent);
                e
            }
            None => {
                self.ents.push(Some(ent));
                self.ents.len() - 1
            }
        };
        self.discovered.insert(hash, e);
        self.subscribe_entity(e);
        self.configure_expiry(e, true);
        if let Some(ent) = self.ent(e)
            && ent.cfg.domain.commands()
        {
            // `RestoreEntity`: its state is kept across a restart.
            if !matches!(
                ent.native,
                Native::Climate(_) | Native::Actuator(_) | Native::Vacuum(_)
            ) {
                let extra = ent
                    .handle
                    .clone()
                    .filter(|_| ent.cfg.domain == Domain::Number)
                    .map(|h| Arc::new(move || h.extra()) as ha_core::restore::ExtraData);
                self.hass.restore().register(ent.entity_id.as_str(), extra);
            }
            if let Some(h) = ent.handle.clone() {
                match ent.cfg.domain {
                    Domain::Climate => {
                        if let (Platform::Climate(c), Native::Climate(s)) =
                            (&ent.cfg.platform, &ent.native)
                        {
                            h.set_climate(self.available(ent), c, s.mode.clone());
                        }
                        self.components.climates().add(h)
                    }
                    Domain::Vacuum => self.components.vacuums().add(h),
                    Domain::Notify => self.components.notifiers().add(h),
                    Domain::Lock => self.components.locks().add(h),
                    Domain::Cover => self.components.covers().add(h),
                    Domain::Fan => self.components.fans().add(h),
                    Domain::Number => self.components.numbers().add(h),
                    Domain::Select => self.components.selects().add(h),
                    Domain::Button => self.components.buttons().add(h),
                    Domain::Scene => self.components.scenes().add(h),
                    Domain::Light => self.components.lights().add(h),
                    _ => self.components.switches().add(h),
                }
            }
            self.restore(e);
        }
        self.write(e);
    }

    /// Register native data for future dumps. Only initial setup calls
    /// mqtt_async_added_to_hass, never a discovery config update.
    fn configure_expiry(&mut self, e: usize, initial: bool) {
        let Some(Some(ent)) = self.ents.get_mut(e) else {
            return;
        };
        match &mut ent.native {
            Native::Sensor(s) => s.configure(&self.hass, &ent.entity_id, &ent.cfg),
            Native::Binary(_) if ent.expired.is_some() => {
                self.hass.restore().register(ent.entity_id.as_str(), None)
            }
            Native::Binary(_) if !initial => self
                .hass
                .restore()
                .unregister(&self.hass, ent.entity_id.as_str()),
            _ => return,
        }
        if !initial || ent.expire_timer.is_some() {
            return;
        }
        let Some(secs) = ent.cfg.expire_after.filter(|s| *s > 0) else {
            return;
        };
        let Some((remaining, on)) = super::sensor::remaining(&self.hass, &ent.entity_id, secs)
        else {
            return;
        };
        match &mut ent.native {
            Native::Sensor(s) => {
                if s.restore(&self.hass, &ent.entity_id).is_none() {
                    return;
                }
            }
            Native::Binary(value) => *value = Some(on),
            _ => return,
        }
        ent.expired = Some(false);
        let timer = self.set_timer(remaining, Timer::Expire(e));
        self.ents[e].as_mut().unwrap().expire_timer = timer;
    }

    /// `_subscribe_topics`' restore: an optimistic entity takes
    /// its state from the last run (what `core.restore_state` had at
    /// start, or what it had when it was last removed).
    fn restore(&mut self, e: usize) {
        let Some(ent) = self.ent(e) else { return };
        if matches!(
            ent.native,
            Native::Climate(_) | Native::Actuator(_) | Native::Vacuum(_)
        ) || (!ent.cfg.optimistic() && ent.cfg.basic().is_none())
        {
            return;
        }
        let Some(last) = self.hass.restore().last_state(ent.entity_id.as_str()) else {
            return;
        };
        let Some(Some(ent)) = self.ents.get_mut(e) else {
            return;
        };
        match &mut ent.native {
            Native::Select(current) => *current = last["state"].as_str().map(SmolStr::new),
            Native::Number(value) => {
                if let Some(restored) = self
                    .hass
                    .restore()
                    .last_extra_data(ent.entity_id.as_str())
                    .as_ref()
                    .and_then(Reading::restored)
                {
                    *value = restored;
                }
            }
            Native::Switch(on) => {
                if let Some(was) = platforms::restore_switch(&last) {
                    *on = Some(was);
                }
            }
            Native::Light(n) => {
                if let Some(l) = ent.cfg.light() {
                    match &l.schema {
                        entity::LightSchema::Basic(b) => {
                            b.restore(n, &last, ent.cfg.state_topic.is_none())
                        }
                        entity::LightSchema::Template(_) => {
                            super::template_light::restore(n, l, &last)
                        }
                        entity::LightSchema::Json => platforms::restore_light(n, &last),
                    }
                }
            }
            _ => {}
        }
    }

    /// An entity's subscriptions, in HA's order: availability, JSON
    /// attributes, then platform topics.
    fn subscribe_entity(&mut self, e: usize) {
        let Some(ent) = self.ent(e) else { return };
        let qos = ent.cfg.qos;
        let wanted = wanted_topics(e, &ent.cfg);
        let mut subs = Vec::with_capacity(wanted.len());
        for (topic, owner) in wanted {
            subs.push(self.subscribe(&topic, qos, owner));
        }
        if let Some(Some(ent)) = self.ents.get_mut(e) {
            ent.subs = subs;
        }
    }

    /// A message for a discovered entity: removed, changed or the same.
    fn update(&mut self, e: usize, f: Found, topic: &str) {
        let Some(ent) = self.ent(e) else { return };
        if ent.topic != topic {
            tracing::warn!(
                "Received a conflicting MQTT discovery message for entity {}; the entity was \
                 previously discovered on topic {}; the conflicting discovery message was \
                 received on topic {topic}; for documentation on migration to device schema or \
                 rollback to discovery schema, visit https://www.home-assistant.io/integrations/\
                 mqtt/#migration-from-single-component-to-device-based-discovery",
                ent.entity_id,
                ent.topic
            );
            return;
        }
        if f.payload.is_empty() {
            tracing::info!("Removing component: {}", ent.entity_id);
            self.remove(e);
            return;
        }
        if ent.payload == f.payload {
            tracing::debug!("Ignoring unchanged update for: {}", ent.entity_id);
            return;
        }
        tracing::info!("Updating component: {}", ent.entity_id);
        let cfg = match entity::Config::parse(ent.cfg.domain, &f.payload) {
            Ok(cfg) => cfg,
            Err(err) => {
                let message = Value::Object(f.payload.clone());
                tracing::error!(
                    "Error '{err}' when processing MQTT discovery message topic: '{topic}', \
                     message: '{message}'"
                );
                return;
            }
        };
        let cfg = with_system_unit(cfg, &self.hass, Some(&ent.cfg.platform));
        let name = cfg.entity_name();
        let hash = ent.hash.clone();
        let entity_id = ent.entity_id.clone();
        let registered = ent.registered;
        let old_subs = ent.subs.clone();
        let features = if cfg
            .light()
            .is_some_and(|l| matches!(l.schema, entity::LightSchema::Json))
        {
            ent.features | cfg.supported_features()
        } else {
            cfg.supported_features()
        };
        // The device (`device_info_discovery_update`) and the row's names
        // and capabilities (what a state write syncs).
        let shown = self.refresh_rows(&cfg, &name, &entity_id, registered, features);
        let Some(Some(ent)) = self.ents.get_mut(e) else {
            return;
        };
        // `_availability_prepare_subscribe_topics`: a topic kept keeps
        // what it said.
        let mut available = vec![false; cfg.availability.len()];
        for (i, a) in cfg.availability.iter().enumerate() {
            if let Some(j) = ent.cfg.availability.iter().position(|o| o.topic == a.topic) {
                available[i] = ent.available[j];
            }
        }
        ent.available = available;
        ent.expired = cfg.expire_after.filter(|a| *a > 0).map(|_| true);
        ent.payload = f.payload;
        ent.name = name;
        ent.friendly = shown.friendly;
        ent.unit = shown.unit;
        ent.convert_to = shown.convert_to;
        ent.icon = shown.icon;
        ent.features = features;
        ent.caps = cfg.light_caps(features);
        // `_setup_from_config`: a light's colour mode starts again.
        if let (Native::Light(n), Some(l)) = (&mut ent.native, cfg.light()) {
            n.mode = l.initial_mode;
        }
        if let Native::Actuator(ActuatorState::Lock { locked, .. }) = &mut ent.native
            && cfg.optimistic()
        {
            *locked = Some(false);
        }
        if let (
            Native::Actuator(ActuatorState::Cover {
                tilt_optimistic, ..
            }),
            Platform::Actuator(a),
        ) = (&mut ent.native, &cfg.platform)
            && let Actuator::Cover(c) = a.as_ref()
        {
            *tilt_optimistic = c.initial_tilt_optimistic();
        }
        if let (Platform::Climate(c), Native::Climate(s)) = (&cfg.platform, &mut ent.native) {
            s.configure(c, cfg.optimistic);
            // An in-flight set_temperature may still be waiting for the
            // mode ACK. Its second publish and late optimistic writes must
            // never cross into a different topic or temperature unit.
            if let Some(tx) = &self.commands {
                self.serial += 1;
                ent.serial = self.serial;
                let h = Arc::new(Handle::new(ent.entity_id.clone(), ent.serial, tx.clone()));
                h.set_climate(false, c, s.mode.clone());
                ent.handle = Some(h.clone());
                self.components.climates().add(h);
            }
        }
        // EntitySubscription._should_resubscribe compares encoding as well
        // as topic and QoS, even when the last availability value is kept.
        let same_encoding = ent.cfg.encoding == cfg.encoding;
        ent.cfg = cfg;
        let _ = hash;
        let kept: Vec<usize> = old_subs;
        let wanted = wanted_topics(e, &ent.cfg);
        let qos = ent.cfg.qos;
        let mut subs = Vec::new();
        let mut unused: Vec<usize> = kept;
        let mut osc_resubscribed = false;
        for (topic, owner) in wanted {
            let same = unused.iter().position(|&s| {
                self.subs[s].as_ref().is_some_and(|x| {
                    same_encoding
                        && x.topic == topic.as_str()
                        && x.qos == qos
                        && same_role(x.owner, owner)
                })
            });
            match same {
                Some(at) => {
                    let s = unused.remove(at);
                    if let Some(sub) = &mut self.subs[s] {
                        sub.owner = owner;
                    }
                    subs.push(s);
                }
                None => {
                    if matches!(owner, Owner::Topic(_, ActuatorTopic::FanOscillation)) {
                        osc_resubscribed = true;
                    }
                    subs.push(self.subscribe(&topic, qos, owner));
                }
            }
        }
        for s in unused {
            self.unsubscribe(s);
        }
        if let Some(Some(ent)) = self.ents.get_mut(e) {
            ent.subs = subs;
            if osc_resubscribed
                && let Native::Actuator(ActuatorState::Fan { oscillating, .. }) = &mut ent.native
            {
                *oscillating = Some(false);
            }
        }
        self.configure_expiry(e, false);
        self.restore(e);
        self.write(e);
    }

    /// The entity goes, with its state, its row and (if nothing else of it
    /// is left) its device's link to the entry.
    fn remove(&mut self, e: usize) {
        let Some(ent) = self.ents.get_mut(e).and_then(Option::take) else {
            return;
        };
        self.free_ents.push(e);
        self.discovered.remove(&ent.hash);
        for k in [ent.expire_timer, ent.off_timer].into_iter().flatten() {
            self.timers.remove(&k);
        }
        for s in ent.subs.iter().copied() {
            self.unsubscribe(s);
        }
        self.writes.retain(|&w| w != e);
        self.release(&ent);
        if ent.registered
            && let Some(registry) = self.components.registry()
        {
            let device = registry
                .snapshot()
                .entities
                .iter()
                .find(|r| r.entity_id == ent.entity_id.as_str())
                .and_then(|r| r.device_id.clone());
            registry.remove_entity(ent.entity_id.as_str());
            self.cleanup_device(device.as_deref());
        }
        self.hass.remove_state(&ent.entity_id);
    }

    /// An entity leaves its component, and its state is kept for
    /// restore (`async_restore_entity_removed`): before the state goes.
    fn release(&self, ent: &Ent) {
        if !ent.cfg.domain.commands() && ent.cfg.domain != Domain::Event && ent.expired.is_none() {
            return;
        }
        if ent.handle.is_some() {
            match ent.cfg.domain {
                Domain::Climate => self.components.climates().remove(&ent.entity_id),
                Domain::Vacuum => self.components.vacuums().remove(&ent.entity_id),
                Domain::Notify => self.components.notifiers().remove(&ent.entity_id),
                Domain::Lock => self.components.locks().remove(&ent.entity_id),
                Domain::Cover => self.components.covers().remove(&ent.entity_id),
                Domain::Fan => self.components.fans().remove(&ent.entity_id),
                Domain::Number => self.components.numbers().remove(&ent.entity_id),
                Domain::Select => self.components.selects().remove(&ent.entity_id),
                Domain::Button => self.components.buttons().remove(&ent.entity_id),
                Domain::Scene => self.components.scenes().remove(&ent.entity_id),
                Domain::Light => self.components.lights().remove(&ent.entity_id),
                _ => self.components.switches().remove(&ent.entity_id),
            }
        }
        if matches!(
            ent.native,
            Native::Climate(_) | Native::Actuator(_) | Native::Vacuum(_)
        ) {
            return;
        }
        self.hass
            .restore()
            .unregister(&self.hass, ent.entity_id.as_str());
    }

    /// `async_cleanup_device_registry`: the entry leaves a device with no
    /// enabled entities.
    fn cleanup_device(&self, device_id: Option<&str>) {
        let (Some(device_id), Some(registry)) = (device_id, self.components.registry()) else {
            return;
        };
        let r = registry.snapshot();
        let in_use = r
            .entities
            .iter()
            .any(|row| row.device_id.as_deref() == Some(device_id) && row.disabled_by.is_none());
        if !in_use {
            registry.remove_device_entry(device_id, &self.entry_id);
        }
    }

    /// The registry rows of a new entity, and its id, whether it has a
    /// row, its friendly name and unit. `None`: it doesn't run (its row is
    /// disabled).
    fn register(
        &mut self,
        cfg: &entity::Config,
        name: &Option<String>,
        hash: &(String, String),
    ) -> Option<Shown> {
        let domain = cfg.domain.as_str();
        let registry = self.components.registry().cloned();
        let entry_id = self.entry_id.clone();
        if let (Some(registry), Some(d)) = (&registry, &cfg.device)
            && let Some(via) = &d.via_device
        {
            // `ensure_via_device_exists`.
            let via_id = json!([super::DOMAIN, via]);
            if !registry
                .snapshot()
                .devices
                .iter()
                .any(|x| x.identifiers.contains(&via_id))
            {
                registry.get_or_create_device(ha_registry::DeviceInfo {
                    config_entry_id: entry_id.clone(),
                    identifiers: vec![via_id],
                    typed: true,
                    ..Default::default()
                });
            }
        }
        // `default_entity_id`: the id it asks for, made free in the state
        // machine (`async_generate_entity_id`).
        let asked = cfg.default_entity_id.as_ref().map(|d| {
            let object_id = d.split_once('.').map_or(d.as_str(), |(_, o)| o);
            let base = format!("{domain}.{}", ha_components::slugify(object_id));
            free_in_states(&self.hass, &base)
        });
        let (unit, convert_to) = display_unit(&self.hass, cfg, None);
        let (Some(unique_id), Some(registry)) = (&cfg.unique_id, registry) else {
            // No unique id: no row. The id from the name.
            let id = match asked {
                Some(id) => id,
                None => {
                    let object_id = name.clone().unwrap_or_else(|| "Unnamed Device".into());
                    let r = self.components.registries();
                    ha_registry::available_entity_id(
                        &r,
                        &self.hass,
                        domain,
                        &ha_components::slugify(&object_id),
                    )
                }
            };
            return Some(Shown {
                entity_id: EntityId::parse(&id).ok()?,
                registered: false,
                friendly: name.clone(),
                unit,
                convert_to,
                icon: cfg.icon.clone(),
            });
        };
        let device = cfg
            .device
            .as_ref()
            .map(|d| registry.get_or_create_device(device_info(&entry_id, &self.config.title, d)));
        let existing = registry.entity_by_unique_id(domain, super::DOMAIN, unique_id);
        if !cfg.enabled_by_default && existing.as_ref().is_none_or(|r| r.disabled_by.is_some()) {
            self.disabled
                .insert(hash.clone(), (cfg.domain, unique_id.clone()));
        }
        let (unit, _) = display_unit(&self.hass, cfg, existing.as_deref());
        let patch = ha_registry::EntityPatch {
            capabilities: Some(cfg.capabilities().map(Value::Object)),
            config_entry_id: Some(Some(entry_id.clone())),
            device_id: Some(device.as_ref().map(|d| d.id.clone())),
            entity_category: Some(cfg.entity_category.clone()),
            has_entity_name: Some(true),
            object_id_base: Some(if asked.is_some() { None } else { name.clone() }),
            suggested_object_id: asked.as_ref().map(|id| {
                Some(
                    id.split_once('.')
                        .map_or(id.as_str(), |(_, o)| o)
                        .to_owned(),
                )
            }),
            original_device_class: Some(cfg.device_class().map(str::to_owned)),
            original_icon: Some(cfg.icon.clone()),
            original_name: Some(name.clone()),
            supported_features: Some(i64::from(cfg.supported_features())),
            translation_key: Some(None),
            unit_of_measurement: Some(unit.clone()),
            pref_disable_new: self.pref_disable_new,
            ..Default::default()
        };
        let disabled_by = (!cfg.enabled_by_default).then(|| "integration".to_owned());
        let mut row =
            registry.get_or_create_entity(domain, super::DOMAIN, unique_id, disabled_by, patch);
        if device.as_ref().is_some_and(|d| d.disabled_by.is_some()) && row.disabled_by.is_none() {
            registry.update_entity(
                &row.entity_id,
                ha_registry::EntityPatch {
                    disabled_by: Some(Some("device".into())),
                    ..Default::default()
                },
            );
            row = registry.entity_by_unique_id(domain, super::DOMAIN, unique_id)?;
        }
        if row.disabled_by.is_some() {
            tracing::debug!("Not adding entity {} because it's disabled", row.entity_id);
            return None;
        }
        self.sync_precision(cfg, &row.entity_id);
        let (unit, convert_to) = display_unit(&self.hass, cfg, Some(&row));
        let friendly = friendly_name(&registry.snapshot(), &row, name.as_deref());
        Some(Shown {
            entity_id: EntityId::parse(&row.entity_id).ok()?,
            registered: true,
            friendly,
            unit,
            convert_to,
            icon: row.icon.clone().or_else(|| cfg.icon.clone()),
        })
    }

    /// `_update_suggested_precision`.
    fn sync_precision(&self, cfg: &entity::Config, entity_id: &str) {
        let Platform::Sensor {
            device_class,
            unit,
            precision,
            ..
        } = &cfg.platform
        else {
            return;
        };
        let Some(registry) = self.components.registry() else {
            return;
        };
        let r = registry.snapshot();
        let Some(row) = r.entities.iter().find(|x| x.entity_id == entity_id) else {
            return;
        };
        let p = entity::display_precision(device_class.as_deref(), unit.as_deref(), *precision);
        let options = match p {
            Some(p) => crate::sensor::with_precision(row, p as i64),
            None => {
                let mut options = row.options.object();
                let removed = match options.get_mut("sensor").and_then(Value::as_object_mut) {
                    Some(s) => s.remove("suggested_display_precision").is_some(),
                    None => false,
                };
                removed.then_some(Value::Object(options))
            }
        };
        if let Some(options) = options {
            registry.update_entity(
                entity_id,
                ha_registry::EntityPatch {
                    options: Some(options),
                    ..Default::default()
                },
            );
        }
    }

    /// A changed config's registry work: the device, the row's names and
    /// capabilities. The friendly name and unit after.
    fn refresh_rows(
        &self,
        cfg: &entity::Config,
        name: &Option<String>,
        entity_id: &EntityId,
        registered: bool,
        features: u32,
    ) -> Shown {
        let registry = match (registered, self.components.registry()) {
            (true, Some(r)) => r.clone(),
            _ => {
                let (unit, convert_to) = display_unit(&self.hass, cfg, None);
                return Shown {
                    entity_id: entity_id.clone(),
                    registered,
                    friendly: name.clone(),
                    unit,
                    convert_to,
                    icon: cfg.icon.clone(),
                };
            }
        };
        if let Some(d) = &cfg.device {
            if let Some(via) = &d.via_device {
                let via_id = json!([super::DOMAIN, via]);
                if !registry
                    .snapshot()
                    .devices
                    .iter()
                    .any(|x| x.identifiers.contains(&via_id))
                {
                    registry.get_or_create_device(ha_registry::DeviceInfo {
                        config_entry_id: self.entry_id.clone(),
                        identifiers: vec![via_id],
                        typed: true,
                        ..Default::default()
                    });
                }
            }
            registry.get_or_create_device(device_info(&self.entry_id, &self.config.title, d));
        }
        registry.update_entity(
            entity_id.as_str(),
            ha_registry::EntityPatch {
                capabilities: Some(cfg.capabilities_with(features).map(Value::Object)),
                original_device_class: Some(cfg.device_class().map(str::to_owned)),
                original_name: Some(name.clone()),
                supported_features: Some(i64::from(features)),
                ..Default::default()
            },
        );
        let r = registry.snapshot();
        let row = r
            .entities
            .iter()
            .find(|x| x.entity_id == entity_id.as_str());
        let (unit, convert_to) = display_unit(&self.hass, cfg, row.map(|x| &**x));
        let friendly = row.and_then(|row| friendly_name(&r, row, name.as_deref()));
        let icon = row
            .and_then(|x| x.icon.clone())
            .or_else(|| cfg.icon.clone());
        Shown {
            entity_id: entity_id.clone(),
            registered,
            friendly,
            unit,
            convert_to,
            icon,
        }
    }
}

/// The entry's task ends: aborted when the entry is removed, or dropped
/// with the runtime at stop. A removal is HA's `async_unload_entry`: the
/// entities go with their states, and the client disconnects cleanly (a
/// `DISCONNECT`, written on a task of its own, as `Drop` can't wait), so
/// the broker doesn't publish the will. At stop HA leaves both: the
/// states are the last ones, and the will tells the broker it went.
impl Drop for Client {
    fn drop(&mut self) {
        if self.hass.core_state() != CoreState::Running {
            return;
        }
        for ent in self.ents.iter().flatten() {
            self.release(ent);
            self.hass.remove_state(&ent.entity_id);
        }
        // Only between frames (one cut off would take it in), and for a
        // second at most; otherwise the connection just closes.
        if self.writing {
            return;
        }
        if let (Link::Up { mut write, .. }, Ok(rt)) = (
            std::mem::replace(&mut self.link, Link::Down),
            tokio::runtime::Handle::try_current(),
        ) {
            rt.spawn(async move {
                let bye = async {
                    write.write_all(&packet::DISCONNECT).await?;
                    write.shutdown().await
                };
                let _ = timeout(Duration::from_secs(1), bye).await;
            });
        }
    }
}

/// What a held QoS 2 message costs: its entry, topic, payload and the
/// subscription identifiers that spilled to the heap.
fn held(topic: &str, payload: &[u8], ids: &packet::Ids) -> usize {
    INCOMING_ENTRY + topic.len() + payload.len() + ids.heap_bytes()
}

fn warn_decode(topic: &str, payload: &[u8], encoding: &str) {
    tracing::warn!(
        "Can't decode payload {:?} on {topic} with encoding {encoding}",
        String::from_utf8_lossy(&payload[..payload.len().min(8192)])
    );
}

/// `mqtt/trigger.py`: the value template filters the message, but the
/// automation always gets the original payload and the packet's own QoS.
async fn trigger_message(hass: &Hass, filter: &ha_mqtt::Filter, topic: &str, raw: &[u8], qos: u8) {
    use ha_mqtt::{Encoding, Payload};
    let text = match filter.encoding {
        Encoding::Raw => None,
        Encoding::Latin1 if !raw.is_ascii() => Some(Cow::Owned(
            raw.iter().copied().map(char::from).collect::<String>(),
        )),
        Encoding::Ascii if !raw.is_ascii() => return warn_decode(topic, raw, "ascii"),
        _ => {
            let Ok(s) = std::str::from_utf8(raw) else {
                return warn_decode(topic, raw, "utf-8");
            };
            Some(Cow::Borrowed(s))
        }
    };
    let wanted = filter.payload.as_ref();
    if let Some(wanted) = wanted
        && filter.value_template.is_none()
    {
        let matches = match (wanted, text.as_deref()) {
            (Payload::Bytes(bytes), None) => !raw.is_empty() && bytes == raw,
            (Payload::Text(wanted), Some(s)) => !s.is_empty() && s == wanted,
            _ => false,
        };
        if !matches {
            return;
        }
    }
    let payload = text.as_deref().map_or_else(|| Var::bytes(raw), Var::str);
    let json = serde_json::from_slice::<Value>(text.as_deref().map_or(raw, str::as_bytes))
        .ok()
        .map(|v| Var::json(&v));
    if let (Some(wanted), Some(template)) = (wanted, &filter.value_template) {
        let Payload::Text(wanted) = wanted else {
            return;
        };
        if wanted.is_empty() {
            return;
        }
        let mut vars = Vars::new();
        vars.insert("value".into(), payload.clone());
        if let Some(v) = &json {
            vars.insert("value_json".into(), v.clone());
        }
        let home = ha_core::template::Home::new(hass.clone());
        let tpl = template.clone();
        let Some(render) = ha_core::template::run::run(move || {
            tpl.render_vars(Some(&home), &vars, TplMode::Lenient, false)
        })
        .await
        else {
            return;
        };
        for (_, line) in render.log {
            tracing::warn!("{line}");
        }
        match render.result {
            Ok(value) if value.as_text() == Some(wanted) => {}
            Err(err) if !jinja_error(&err.0) => {
                tracing::warn!(
                    "{} rendering template, template: '{}', default value: default and payload: {}",
                    err.0,
                    template.source(),
                    text.unwrap_or_else(|| String::from_utf8_lossy(&raw[..raw.len().min(8192)]))
                );
                return;
            }
            // A mismatch or Jinja's PayloadSentinel.DEFAULT.
            _ => return,
        }
    }
    if let Some(callback) = filter.callback.upgrade() {
        callback(topic, payload, json, qos);
    }
}

/// Template attached to an extra actuator topic subscription.
fn topic_template(
    cfg: &entity::Config,
    kind: ActuatorTopic,
) -> Option<Arc<ha_core::template::Template>> {
    if let (ActuatorTopic::Climate(field), Platform::Climate(c)) = (kind, &cfg.platform) {
        return c
            .report(field)
            .template
            .as_ref()
            .or(cfg.value_template.as_ref())
            .cloned();
    }
    if let ActuatorTopic::Light(field) = kind {
        return cfg.basic()?.channel(field)?.value_template.clone();
    }
    let Platform::Actuator(a) = &cfg.platform else {
        return None;
    };
    match (a.as_ref(), kind) {
        (Actuator::Cover(c), ActuatorTopic::CoverPosition) => c.position_template.clone(),
        (Actuator::Cover(c), ActuatorTopic::CoverTilt) => c.tilt_status_template.clone(),
        (Actuator::Fan(f), ActuatorTopic::FanPercentage) => f.percentage_value_template.clone(),
        (Actuator::Fan(f), ActuatorTopic::FanPresetMode) => f.preset_mode_value_template.clone(),
        (Actuator::Fan(f), ActuatorTopic::FanOscillation) => f.oscillation_value_template.clone(),
        (Actuator::Fan(f), ActuatorTopic::FanDirection) => f.direction_value_template.clone(),
        _ => None,
    }
}

/// All topics an entity subscribes to, in HA's `_prepare_subscribe_topics` order.
fn wanted_topics(e: usize, cfg: &entity::Config) -> Vec<(String, Owner)> {
    let mut wanted = Vec::new();
    for (a, av) in cfg.availability.iter().enumerate() {
        wanted.push((av.topic.clone(), Owner::Availability(e, a)));
    }
    if let Some(t) = &cfg.attributes_topic {
        wanted.push((t.clone(), Owner::Attributes(e)));
    }
    if let Platform::Climate(c) = &cfg.platform {
        for (field, topic) in c.topics() {
            wanted.push((
                topic.clone(),
                Owner::Topic(e, ActuatorTopic::Climate(field)),
            ));
        }
    }
    if let Platform::Actuator(a) = &cfg.platform {
        match a.as_ref() {
            Actuator::Cover(c) => {
                if let Some(t) = &c.position_topic {
                    wanted.push((t.clone(), Owner::Topic(e, ActuatorTopic::CoverPosition)));
                }
                if let Some(t) = &cfg.state_topic {
                    wanted.push((t.clone(), Owner::State(e)));
                }
                if let Some(t) = &c.tilt_status_topic {
                    wanted.push((t.clone(), Owner::Topic(e, ActuatorTopic::CoverTilt)));
                }
                return wanted;
            }
            Actuator::Fan(f) => {
                if let Some(t) = &cfg.state_topic {
                    wanted.push((t.clone(), Owner::State(e)));
                }
                if let Some(t) = &f.percentage_state_topic {
                    wanted.push((t.clone(), Owner::Topic(e, ActuatorTopic::FanPercentage)));
                }
                if let Some(t) = &f.preset_mode_state_topic {
                    wanted.push((t.clone(), Owner::Topic(e, ActuatorTopic::FanPresetMode)));
                }
                if let Some(t) = &f.oscillation_state_topic {
                    wanted.push((t.clone(), Owner::Topic(e, ActuatorTopic::FanOscillation)));
                }
                if let Some(t) = &f.direction_state_topic {
                    wanted.push((t.clone(), Owner::Topic(e, ActuatorTopic::FanDirection)));
                }
                return wanted;
            }
            _ => {}
        }
    }
    if let Some(t) = &cfg.state_topic {
        wanted.push((t.clone(), Owner::State(e)));
    }
    if let Some(b) = cfg.basic() {
        for c in &b.channels {
            if let Some(t) = &c.state {
                wanted.push((t.clone(), Owner::Topic(e, ActuatorTopic::Light(c.field))));
            }
        }
    }
    wanted
}

/// Whether two owners are the same kind of subscription for an entity.
fn same_role(a: Owner, b: Owner) -> bool {
    matches!(
        (a, b),
        (Owner::State(_), Owner::State(_))
            | (Owner::Attributes(_), Owner::Attributes(_))
            | (Owner::Availability(..), Owner::Availability(..))
    ) || matches!((a, b), (Owner::Topic(_, ka), Owner::Topic(_, kb)) if ka == kb)
}

/// `async_generate_entity_id(…, current_ids=None, hass)`: `base`, or with
/// `_2`, `_3`, … while the state machine has it.
fn free_in_states(hass: &Hass, base: &str) -> String {
    let taken = |id: &str| EntityId::parse(id).is_ok_and(|id| hass.states().get(&id).is_some());
    if !taken(base) {
        return base.to_owned();
    }
    (2..)
        .map(|n| format!("{base}_{n}"))
        .find(|id| !taken(id))
        .unwrap_or_else(|| base.to_owned())
}

/// `device_info_from_specifications`, as the registry takes it.
fn device_info(entry_id: &str, title: &str, d: &entity::Device) -> ha_registry::DeviceInfo {
    ha_registry::DeviceInfo {
        config_entry_id: entry_id.to_owned(),
        identifiers: d
            .identifiers
            .iter()
            .map(|i| json!([super::DOMAIN, i]))
            .collect(),
        connections: d.connections.iter().map(|(t, v)| json!([t, v])).collect(),
        manufacturer: d.manufacturer.clone(),
        model: d.model.clone(),
        model_id: d.model_id.clone(),
        name: d.name.clone(),
        sw_version: d.sw_version.clone(),
        hw_version: d.hw_version.clone(),
        serial_number: d.serial_number.clone(),
        configuration_url: d.configuration_url.clone(),
        via_device: d.via_device.as_ref().map(|v| json!([super::DOMAIN, v])),
        suggested_area: d.suggested_area.clone(),
        entry_title: Some(title.to_owned()),
        typed: true,
        ..Default::default()
    }
}

/// `async_get_full_entity_name`: the user's name, else the device's name
/// and the entity's.
fn friendly_name(
    r: &ha_registry::Registries,
    row: &ha_registry::Entity,
    original: Option<&str>,
) -> Option<String> {
    if let Some(user) = &row.name {
        return Some(user.clone());
    }
    let device = row
        .device_id
        .as_deref()
        .and_then(|id| r.devices.iter().find(|d| d.id == id))
        .and_then(|d| d.display_name());
    let full: Vec<&str> = [device, original]
        .into_iter()
        .flatten()
        .filter(|p| !p.is_empty())
        .collect();
    (!full.is_empty()).then(|| full.join(" "))
}

fn with_system_unit(
    mut cfg: entity::Config,
    hass: &Hass,
    previous: Option<&Platform>,
) -> entity::Config {
    if let Platform::Climate(c) = &mut cfg.platform {
        let c = Arc::get_mut(c).expect("fresh discovery config");
        c.setup_units(hass);
        if let Some(Platform::Climate(old)) = previous {
            c.keep_overrides(old);
        }
    }
    if let Platform::Number(n) = &mut cfg.platform
        && n.device_class.as_deref() == Some("temperature")
        && let Some(unit @ ("°C" | "°F")) = n.unit.as_deref()
    {
        let to = crate::sensor::system_unit(hass);
        if unit != to {
            Arc::make_mut(n).convert_to = Some(to);
        }
    }
    cfg
}

/// The unit a sensor shows, and what a temperature is converted to: a
/// temperature in °C, °F or K follows the row's options, else the unit
/// system (HA's legacy temperature conversion).
fn display_unit(
    hass: &Hass,
    cfg: &entity::Config,
    row: Option<&ha_registry::Entity>,
) -> (Option<String>, Option<&'static str>) {
    if let Platform::Number(n) = &cfg.platform {
        return (
            n.convert_to.map(str::to_owned).or_else(|| n.unit.clone()),
            None,
        );
    }
    let Platform::Sensor {
        device_class, unit, ..
    } = &cfg.platform
    else {
        return (None, None);
    };
    if device_class.as_deref() == Some("temperature")
        && let Some(native) = unit.as_deref().filter(|u| matches!(*u, "°C" | "°F" | "K"))
    {
        let shown = crate::sensor::state_unit(hass, row);
        let to = (shown != native).then_some(shown);
        return (Some(shown.to_owned()), to);
    }
    (unit.clone(), None)
}

/// The sensor component's `state` for a value: a number checked (and a
/// temperature converted) where one is expected.
fn sensor_state(ent: &Ent, value: &str) -> Result<String, String> {
    let Platform::Sensor {
        device_class,
        state_class,
        unit,
        precision,
        options,
        ..
    } = &ent.cfg.platform
    else {
        return Ok(value.to_owned());
    };
    let dc = device_class.as_deref();
    if options.is_some() || dc == Some("enum") {
        if dc != Some("enum") {
            return Err(format!(
                "Sensor {} is providing enum options, but is missing the enum device class",
                ent.entity_id
            ));
        }
        return Ok(value.to_owned());
    }
    if !entity::numeric_expected(dc, state_class.as_deref(), unit.as_deref(), *precision) {
        return Ok(value.to_owned());
    }
    let number = if !value.contains('.') && !value.contains('e') {
        crate::num::py_int_str(value)
            .map(|i| i as f64)
            .or_else(|| crate::num::py_float_str(value))
    } else {
        crate::num::py_float_str(value)
    };
    let py_none = |s: &Option<String>| s.as_deref().map_or("None".to_owned(), |s| s.to_owned());
    let Some(number) = number else {
        return Err(format!(
            "Sensor {} has device class '{}', state class '{}' unit '{}' and suggested \
             precision '{}' thus indicating it has a numeric value; however, it has the \
             non-numeric value: '{value}' (<class 'str'>)",
            ent.entity_id,
            py_none(device_class),
            py_none(state_class),
            py_none(&ent.unit),
            precision.map_or("None".to_owned(), |p| p.to_string()),
        ));
    };
    if !number.is_finite() {
        return Err(format!(
            "Sensor {} has device class '{}', state class '{}' unit '{}' and suggested \
             precision '{}' thus indicating it has a numeric value; however, it has the \
             non-finite value: '{}'",
            ent.entity_id,
            py_none(device_class),
            py_none(state_class),
            py_none(&ent.unit),
            precision.map_or("None".to_owned(), |p| p.to_string()),
            ha_core::py::repr_float(number)
        ));
    }
    if let (Some(to), Some(from)) = (ent.convert_to, unit.as_deref()) {
        let celsius = match from {
            "°F" => (number - 32.0) / 1.8,
            "K" => number - 273.15,
            _ => number,
        };
        return Ok(ha_core::py::repr_float(crate::sensor::from_celsius(
            celsius, to,
        )));
    }
    Ok(value.to_owned())
}

/// `dt_util.parse_datetime`: the time as written, and its offset if it
/// has one.
pub(super) fn parse_datetime(s: &str) -> Option<(jiff::civil::DateTime, Option<jiff::tz::Offset>)> {
    let pieces = jiff::fmt::temporal::Pieces::parse(s.trim()).ok()?;
    let time = pieces.time().unwrap_or(jiff::civil::Time::midnight());
    Some((
        pieces.date().to_datetime(time),
        pieces.offset().map(|o| o.to_numeric_offset()),
    ))
}

/// Whether a template error is one of Jinja's (`jinja2.TemplateError`),
/// which a value template's caller handles, rather than another
/// exception (`ValueError`, …).
pub(super) fn jinja_error(message: &str) -> bool {
    let class = message.split_once(':').map_or(message, |(c, _)| c);
    matches!(
        class,
        "UndefinedError"
            | "TemplateSyntaxError"
            | "TemplateAssertionError"
            | "TemplateRuntimeError"
            | "TemplateError"
            | "SecurityError"
    )
}

/// The reason paho names for a refused `CONNACK`, and whether it is one
/// that stops HA trying (bad credentials or not authorised).
fn refusal(code: u8, v5: bool) -> (&'static str, bool) {
    if v5 {
        return match code {
            0x80 => ("Unspecified error", false),
            0x81 => ("Malformed packet", false),
            0x82 => ("Protocol error", false),
            0x83 => ("Implementation specific error", false),
            0x84 => ("Unsupported protocol version", false),
            0x85 => ("Client identifier not valid", false),
            0x86 => ("Bad user name or password", true),
            0x87 => ("Not authorized", true),
            0x88 => ("Server unavailable", false),
            0x89 => ("Server busy", false),
            0x8A => ("Banned", false),
            0x8C => ("Bad authentication method", true),
            0x18 => ("Continue authentication", true),
            0x19 => ("Re-authenticate", true),
            1 => ("Unsupported protocol version", false),
            _ => ("Unspecified error", false),
        };
    }
    match code {
        1 => ("Unsupported protocol version", false),
        2 => ("Client identifier not valid", false),
        3 => ("Server unavailable", false),
        4 => ("Bad user name or password", true),
        5 => ("Not authorized", true),
        _ => ("Unspecified error", false),
    }
}

/// `mqtt.publish`, registered once: HA's schema
/// (`MQTT_PUBLISH_SCHEMA`), handed to the client.
pub fn register_publish(hass: &Hass, tx: mpsc::Sender<Command>) {
    use ha_core::{Kind, Schema, SupportsResponse};
    let schema = Schema::new()
        .pre_validate(publish_pre_validate)
        .required("topic", Kind::Any)
        .optional("payload", Kind::Any)
        .optional("evaluate_payload", Kind::Boolean)
        .optional("qos", Kind::Any)
        .optional("retain", Kind::Boolean)
        .optional("message_expiry_interval", Kind::Any);
    hass.services().register_with_schema(
        super::DOMAIN,
        "publish",
        Some(schema),
        SupportsResponse::None,
        move |call| {
            let tx = tx.clone();
            async move {
                let data = &call.data;
                // `cv.string`'s value, as the schema checked it.
                let topic = data
                    .get("topic")
                    .and_then(|t| entity::cv_string(t).ok())
                    .unwrap_or_default();
                let mut payload = match data.get("payload") {
                    None | Some(Value::Null) => Vec::new(),
                    Some(v) => entity::cv_string(v).unwrap_or_default().into_bytes(),
                };
                if data.get("evaluate_payload").and_then(Value::as_bool) == Some(true)
                    && let Ok(text) = std::str::from_utf8(&payload)
                    && let Some(bytes) = bytes_literal(text)
                {
                    payload = bytes;
                }
                let qos = data.get("qos").and_then(qos_of).unwrap_or(0);
                let retain = data.get("retain").and_then(Value::as_bool).unwrap_or(false);
                let expiry = match data.get("message_expiry_interval") {
                    None => None,
                    Some(v) => Some(period(v).ok_or_else(|| {
                        ServiceError::Invalid(
                            "expected a dictionary for dictionary value @ \
                             data['message_expiry_interval']"
                                .into(),
                        )
                    })?),
                };
                let (reply, rx) = oneshot::channel();
                let cmd = Command::Publish {
                    topic,
                    payload,
                    qos,
                    retain,
                    expiry,
                    reply,
                };
                if tx.send(cmd).await.is_err() {
                    return Err(ServiceError::Failed("MQTT is not running".into()));
                }
                rx.await
                    .unwrap_or_else(|_| Err(ServiceError::Failed("MQTT is not running".into())))?;
                Ok(None)
            }
        },
    );
}

/// `valid_qos_schema`: `vol.All(vol.Coerce(int), vol.In([0, 1, 2]))`.
fn qos_of(v: &Value) -> Option<u8> {
    let n = match v {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f.trunc() as i64)),
        Value::String(s) => crate::num::py_int_str(s).and_then(|i| i64::try_from(i).ok()),
        Value::Bool(b) => Some(i64::from(*b)),
        _ => None,
    }?;
    (0..=2).contains(&n).then_some(n as u8)
}

/// The checks voluptuous makes before the fields: the topic and the QoS.
fn publish_pre_validate(
    data: &ha_core::ServiceData,
) -> Result<Option<ha_core::ServiceData>, ServiceError> {
    let invalid = |key: &str, why: &str| {
        Err(ServiceError::Invalid(format!(
            "{why} for dictionary value @ data['{key}']"
        )))
    };
    for (key, v) in data {
        match key.as_str() {
            "topic" => {
                let Ok(topic) = entity::cv_string(v) else {
                    return invalid("topic", "expected str");
                };
                if let Err(e) = entity::valid_publish_topic(&topic) {
                    return invalid("topic", &e);
                }
            }
            "qos" => {
                let coerced = match v {
                    Value::String(s) => crate::num::py_int_str(s).is_some(),
                    Value::Number(_) | Value::Bool(_) => true,
                    _ => false,
                };
                if !coerced {
                    return invalid("qos", "expected int");
                }
                if qos_of(v).is_none() {
                    return invalid("qos", "value must be one of [0, 1, 2]");
                }
            }
            "payload" if !v.is_null() && entity::cv_string(v).is_err() => {
                return invalid("payload", "expected str");
            }
            _ => {}
        }
    }
    Ok(None)
}

/// `cv.positive_time_period_dict`, in whole seconds: each value as
/// `vol.Coerce(float)` takes it (a number, a bool or a numeric string),
/// and at least one key.
pub(crate) fn period(v: &Value) -> Option<u32> {
    let Value::Object(m) = v else {
        return None;
    };
    if m.is_empty() {
        return None;
    }
    // CPython's C `timedelta(**value)` (`delta_new`/`accum`): each value's
    // whole part times its unit in exact integer microseconds, its
    // fraction times the unit in floating point (the whole of that added
    // too, the rest left over), and the leftover rounded half to even once.
    // In C's order: milliseconds, seconds, minutes, hours, days.
    const UNITS: [(&str, i64); 5] = [
        ("milliseconds", 1_000),
        ("seconds", 1_000_000),
        ("minutes", 60_000_000),
        ("hours", 3_600_000_000),
        ("days", 86_400_000_000),
    ];
    let mut values = [0.0_f64; 5];
    for (k, v) in m {
        let i = UNITS.iter().position(|(u, _)| u == k)?;
        let n = match v {
            Value::Number(n) => n.as_f64()?,
            Value::Bool(b) => f64::from(u8::from(*b)),
            Value::String(s) => crate::num::py_float_str(s)?,
            _ => return None,
        };
        // Not finite, or far past what an expiry can be (HA's would
        // overflow or fail the range below).
        if !n.is_finite() || n.abs() > 1e18 {
            return None;
        }
        values[i] = n;
    }
    let mut us: i128 = 0;
    let mut leftover = 0.0_f64;
    for (n, (_, factor)) in values.into_iter().zip(UNITS) {
        us += n.trunc() as i128 * i128::from(factor);
        let part = n.fract() * factor as f64;
        us += part.trunc() as i128;
        leftover += part.fract();
    }
    if leftover != 0.0 {
        // C's `round` (half away from zero), then the halfway case to even.
        let mut whole = leftover.round();
        if (whole - leftover).abs() == 0.5 {
            let odd = (us & 1) as f64;
            whole = 2.0 * ((leftover + odd) * 0.5).round() - odd;
        }
        us += whole as i128;
    }
    // `positive_timedelta`, then `int(td.total_seconds())` (the
    // microseconds over 10**6, correctly rounded, truncated); MQTT 5's
    // four-byte interval at most.
    if !(0..=i128::from(u32::MAX) * 1_000_000 + 999_999).contains(&us) {
        return None;
    }
    let total = (us as f64 / 1e6).trunc();
    (total <= f64::from(u32::MAX)).then_some(total as u32)
}

/// client.async_publish encodes text only. A bytes literal from a command
/// template bypasses the codec. Older switch commands still use UTF-8.
fn encode_action(cfg: &entity::Config, text: &str) -> Option<Vec<u8>> {
    let encoding = cfg.encoding.as_str();
    if cfg.domain == Domain::Switch
        || encoding.eq_ignore_ascii_case("utf-8")
        || encoding.eq_ignore_ascii_case("utf8")
    {
        return Some(text.as_bytes().to_vec());
    }
    let topic = cfg.command_topic.as_deref().unwrap_or_default();
    // A lock command template may have interpolated the caller's code.
    let shown = if cfg.domain == Domain::Lock {
        "<redacted>"
    } else {
        text
    };
    if encoding.is_empty() {
        tracing::error!(
            "Can't pass-through payload for publishing {shown} on {topic} with no encoding set, need 'bytes' got <class 'str'>"
        );
        return None;
    }
    // encodings.normalize_encoding collapses non-alphanumeric runs to
    // underscores and preserves dots. Removing separators changes aliases.
    let mut key = String::with_capacity(encoding.len());
    let mut separator = false;
    for c in encoding.chars() {
        if c.is_ascii_alphanumeric() || c == '.' {
            if separator && !key.is_empty() {
                key.push('_');
            }
            key.push(c.to_ascii_lowercase());
            separator = false;
        } else {
            separator = true;
        }
    }
    let aliases = super::tables::COMMAND_CODECS;
    let lookup = |name: &str| {
        aliases
            .binary_search_by_key(&name, |&(k, _)| k)
            .ok()
            .map(|i| aliases[i].1)
    };
    let codec = lookup(&key).or_else(|| {
        // Python retries dotted names only in its alias table, not as
        // module names (so iso8859.1 is valid but utf.8 is not).
        if !key.contains('.') {
            return None;
        }
        let alias = key.replace('.', "_");
        lookup(&alias).filter(|&canonical| canonical != alias)
    });
    let encoded = match codec {
        Some("utf_8") => Some(text.as_bytes().to_vec()),
        Some("ascii") if text.is_ascii() => Some(text.as_bytes().to_vec()),
        Some("latin_1") => text.chars().map(|c| u8::try_from(c).ok()).collect(),
        _ => None,
    };
    if encoded.is_none() {
        tracing::error!(
            "Can't encode payload for publishing {shown} on {topic} with encoding {encoding}"
        );
    }
    encoded
}

#[cfg(test)]
mod unit {
    use super::*;

    #[test]
    fn filters_match_as_paho() {
        assert!(matches(
            "homeassistant/sensor/+/config",
            "homeassistant/sensor/a/config"
        ));
        assert!(!matches(
            "homeassistant/sensor/+/config",
            "homeassistant/sensor/a/b/config"
        ));
        assert!(matches("a/#", "a"));
        assert!(matches("a/#", "a/b/c"));
        assert!(!matches("#", "$SYS/x"));
        assert!(!matches("+/x", "$SYS/x"));
        assert!(matches("a/+", "a/"));
    }

    #[test]
    fn bytes_literals_are_pythons() {
        assert_eq!(bytes_literal(r"b'\x01\x02'"), Some(vec![1, 2]));
        assert_eq!(bytes_literal(r#"b"a\n""#), Some(b"a\n".to_vec()));
        assert_eq!(bytes_literal("hello"), None);
    }

    /// After a wrap, the ids of messages still in flight are passed over.
    #[tokio::test]
    async fn packet_ids_in_flight_are_not_taken_again() {
        let hass = Hass::new();
        let components = crate::components::Components::new(
            &hass,
            Arc::new(ha_registry::Registries::default()),
            crate::light::Profiles::default(),
        );
        let entry = json!({"entry_id": "e", "data": {"broker": "b"}});
        let config = Config::of(entry.as_object().unwrap()).unwrap();
        let mut client = Client::new(hass, components, Arc::new(config), tcp());
        client.mid = 65534;
        client.in_use.extend([65535, 1]);
        for mid in [65535, 1] {
            client.outbound.push(Out {
                mid,
                message: Message {
                    topic: "t".into(),
                    payload: Vec::new(),
                    qos: 1,
                    retain: false,
                },
                expiry: None,
                stage: Stage::WaitPubAck,
                dup: false,
                reply: None,
                deadline: None,
            });
        }
        assert_eq!(client.take_mid(), Some(2));
        // Every one taken: none, at once.
        client.in_use.extend(1..=65535);
        assert_eq!(client.take_mid(), None);
    }

    fn client() -> Client {
        let hass = Hass::new();
        let components = crate::components::Components::new(
            &hass,
            Arc::new(ha_registry::Registries::default()),
            crate::light::Profiles::default(),
        );
        let entry = json!({"entry_id": "e", "data": {"broker": "b"}});
        let config = Config::of(entry.as_object().unwrap()).unwrap();
        Client::new(hass, components, Arc::new(config), tcp())
    }

    #[tokio::test(start_paused = true)]
    async fn an_expired_context_stays_expired_after_a_clock_correction() {
        let start = jiff::Timestamp::UNIX_EPOCH;
        let simulated = ha_core::SimulatedClock::new(start);
        let clock = simulated.clock();
        let mut action = Recent::new(&clock, ha_core::Context::at(start));
        tokio::time::advance(Duration::from_secs(6)).await;
        assert!(action.get(&clock).is_none());
        simulated.jump_to(start);
        assert!(action.get(&clock).is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn queued_press_cannot_reach_a_replacement_button() {
        use crate::button::Button;
        let mut client = client();
        client.connected = true;
        let (tx, mut rx) = mpsc::channel(1);
        client.commands = Some(tx);
        let topic = "homeassistant/button/reset/config";
        client.discovery_message(topic, r#"{"name":"Reset","cmd_t":"first"}"#);
        let old = client.ent(0).unwrap().handle.clone().unwrap();
        let call = old.press(
            ha_core::isoformat(client.hass.clock().now()),
            &ha_core::Context::new(),
        );
        tokio::pin!(call);
        let command = tokio::select! {
            cmd = rx.recv() => cmd.unwrap(),
            _ = &mut call => panic!("press finished before dispatch"),
        };
        client.discovery_message(topic, "");
        client.discovery_message(topic, r#"{"name":"Reset","cmd_t":"second"}"#);
        assert_eq!(client.ent(0).unwrap().entity_id, *old.entity_id());
        client.command(command).await;
        assert!(call.await.unwrap_err().to_string().contains("not running"));
        assert_eq!(
            client.hass.states().get(old.entity_id()).unwrap().state,
            "unknown"
        );
    }

    /// Past 100 years an entity timer is never set, wherever `Instant`'s
    /// range ends on the platform.
    #[tokio::test]
    async fn timers_past_the_horizon_are_never_set() {
        let mut client = client();
        let year = 365 * 86400;
        assert!(
            client
                .set_timer(Duration::from_secs(99 * year), Timer::Expire(0))
                .is_some()
        );
        assert!(
            client
                .set_timer(Duration::from_secs(101 * year), Timer::Expire(0))
                .is_none()
        );
    }

    /// A `SUBSCRIBE`'s packet id stays taken until its `SUBACK` (or the
    /// connection's end): after a wrap a publish doesn't take it.
    #[tokio::test]
    async fn subscribe_ids_stay_taken_until_acknowledged() {
        let (ours, _theirs) = tokio::io::duplex(1 << 16);
        let slot = Arc::new(parking_lot::Mutex::new(Some(ours)));
        let dial: Dial = Arc::new(move |_, _| {
            let stream = slot.lock().take();
            Box::pin(async move { Ok(Box::new(stream.unwrap()) as Box<dyn Stream>) })
        });
        let mut client = client();
        client.dial = dial;
        client.connect().await;
        client.connected = true;
        client.subscribe("a/+", 0, Owner::Discovery);
        client.perform_subscriptions().await;
        assert_eq!(client.mid, 1);
        client.mid = 65535;
        assert_eq!(client.take_mid(), Some(2));
        // Its `SUBACK` frees it.
        client.packet(Incoming::SubAck(1)).await;
        client.mid = 65535;
        assert_eq!(client.take_mid(), Some(1));
    }

    /// Every packet id taken: a QoS 1 publish fails as paho's does
    /// (`MQTT_ERR_QUEUE_SIZE`), at once.
    #[tokio::test]
    async fn a_publish_with_every_packet_id_taken_fails() {
        let mut client = client();
        client.connected = true;
        client.in_use.extend(1..=65535);
        let (tx, rx) = oneshot::channel();
        let m = Message {
            topic: "t".into(),
            payload: Vec::new(),
            qos: 1,
            retain: false,
        };
        assert!(
            client
                .publish(&m, None, Some(Reply::plain(tx)))
                .await
                .is_err()
        );
        assert_eq!(
            rx.await.unwrap().unwrap_err().to_string(),
            "Error talking to MQTT: Message queue full"
        );
    }

    /// An unsubscribe that comes due while disconnected takes no packet
    /// id (the next connection subscribes only what is wanted then).
    #[tokio::test]
    async fn an_unsubscribe_while_disconnected_takes_no_id() {
        let mut client = client();
        client.unsubscribing.push(SmolStr::new("gone/state"));
        client.perform_unsubscribes().await;
        assert!(client.acks_due.is_empty());
        assert!(client.in_use.is_empty());
        assert!(client.unsubscribing.is_empty());
    }

    /// Subscriptions that find every packet id taken stay pending, and are
    /// tried again once an acknowledgement frees one.
    #[tokio::test]
    async fn subscriptions_wait_for_a_free_id() {
        let (ours, _theirs) = tokio::io::duplex(1 << 16);
        let slot = Arc::new(parking_lot::Mutex::new(Some(ours)));
        let dial: Dial = Arc::new(move |_, _| {
            let stream = slot.lock().take();
            Box::pin(async move { Ok(Box::new(stream.unwrap()) as Box<dyn Stream>) })
        });
        let mut client = client();
        client.dial = dial;
        client.connect().await;
        client.connected = true;
        client.in_use.extend(1..=65535);
        client.outbound.push(Out {
            mid: 5,
            message: Message {
                topic: "t".into(),
                payload: Vec::new(),
                qos: 1,
                retain: false,
            },
            expiry: None,
            stage: Stage::WaitPubAck,
            dup: false,
            reply: None,
            deadline: None,
        });
        client.outbound_bytes = 1;
        client.subscribe("a/+", 0, Owner::Discovery);
        client.subscribe("b", 0, Owner::Discovery);
        client.subscribe_at = None;
        client.perform_subscriptions().await;
        assert_eq!(client.pending.len(), 2);
        client.packet(Incoming::PubAck(5)).await;
        assert!(client.subscribe_at.is_some());
        client.perform_subscriptions().await;
        assert_eq!(client.acks_due, [5]);
        assert_eq!(client.pending.len(), 1);
    }

    /// A QoS 0 publish whose write fails isn't refused (paho queued it,
    /// `MQTT_ERR_SUCCESS`) and never gets its `on_publish`: HA waits out
    /// `TIMEOUT_ACK`, warns, and the call ends without an error.
    #[tokio::test(start_paused = true)]
    async fn a_qos_0_publish_whose_write_fails_waits_out_the_ack_timeout() {
        let (ours, theirs) = tokio::io::duplex(1 << 16);
        let slot = Arc::new(parking_lot::Mutex::new(Some(ours)));
        let dial: Dial = Arc::new(move |_, _| {
            let stream = slot.lock().take();
            Box::pin(async move {
                stream
                    .map(|s| Box::new(s) as Box<dyn Stream>)
                    .ok_or_else(|| std::io::ErrorKind::ConnectionRefused.into())
            })
        });
        let mut client = client();
        client.dial = dial;
        client.connect().await;
        client.connected = true;
        drop(theirs);
        let (tx, mut rx) = oneshot::channel();
        let m = Message {
            topic: "t".into(),
            payload: b"x".to_vec(),
            qos: 0,
            retain: false,
        };
        assert!(
            client
                .publish(&m, None, Some(Reply::plain(tx)))
                .await
                .is_ok()
        );
        assert!(!client.connected);
        assert!(rx.try_recv().is_err());
        tokio::time::advance(Duration::from_secs(9)).await;
        client.due().await;
        assert!(rx.try_recv().is_err());
        tokio::time::advance(Duration::from_secs(1)).await;
        client.due().await;
        assert!(rx.try_recv().unwrap().is_ok());
        assert!(client.stalled.is_empty());
    }

    #[test]
    fn periods_are_seconds() {
        assert_eq!(period(&json!({"minutes": 1, "seconds": 5})), Some(65));
        assert_eq!(period(&json!(5)), None);
        // `vol.Coerce(float)` takes strings and bools; `{}` has no key.
        assert_eq!(period(&json!({"seconds": "30"})), Some(30));
        assert_eq!(
            period(&json!({"minutes": " 1.5 ", "seconds": true})),
            Some(91)
        );
        assert_eq!(period(&json!({"seconds": "x"})), None);
        // `timedelta` rounds to microseconds after taking the whole part
        // out (each from CPython 3.14).
        assert_eq!(period(&json!({"seconds": "0.9999996"})), Some(1));
        assert_eq!(period(&json!({"seconds": 1.4999995})), Some(1));
        assert_eq!(period(&json!({"seconds": 0.9999994})), Some(0));
        assert_eq!(period(&json!({"milliseconds": 999.9995})), Some(1));
        assert_eq!(period(&json!({"minutes": "0.0166666666"})), Some(1));
        // Each unit in microseconds on its own, as C's `timedelta` (HA
        // 2026.6.1 in its venv: 61, 43201, 3600).
        assert_eq!(
            period(&json!({"minutes": 1, "seconds": "1.9999995"})),
            Some(61)
        );
        assert_eq!(
            period(&json!({"days": 0.5, "seconds": 1.4999995})),
            Some(43201)
        );
        assert_eq!(
            period(&json!({"hours": 1, "milliseconds": 0.4999})),
            Some(3600)
        );
        // MQTT 5's largest interval is valid; one more isn't.
        assert_eq!(period(&json!({"seconds": 4294967295u64})), Some(u32::MAX));
        assert_eq!(period(&json!({"seconds": 4294967296u64})), None);
        assert_eq!(period(&json!({"seconds": -1})), None);
        assert_eq!(period(&json!({})), None);
    }
}
