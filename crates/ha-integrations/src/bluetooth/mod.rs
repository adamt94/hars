//! What Bluetooth LE devices advertise, as HA 2026.6.1's `bluetooth`
//! component (habluetooth 6.8.1) hears it: every scanner's advertisements
//! merged per device, the nearest scanner's kept, and passed on when what
//! they say changed.
//!
//! The scanners are ESPHome Bluetooth proxies. HA listens to all of them all
//! the time; `hars` asks a proxy for advertisements only while an entry
//! needs a device or a config flow looks for one ([`Want`]), and parses only
//! those of devices somebody follows, or that an integration here could add.
//!
//! Where `hars` differs from HA, on purpose:
//! - A device is unavailable at the moment HA's rules say it is gone; HA
//!   looks every five minutes.
//! - A device that isn't set up is not discovered by itself: a config flow
//!   looks for it ([`Bluetooth::look`]).
//! - The computer's own adapter (BlueZ) isn't used. Its imported entry says
//!   so; one of a proxy, which HA makes, has nothing to do and is loaded.
//! - The Bluetooth panel and its commands are not there.

pub mod advert;
pub(crate) mod ccm;
pub(crate) mod passive;
#[cfg(test)]
pub(crate) mod tests;

use crate::config_entries::{EntryState, Status};
use advert::{Data, Uuid};
use ha_core::Hass;
use parking_lot::Mutex;
use serde_json::{Map, Value};
use smol_str::{SmolStr, format_smolstr};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Weak};
use std::time::Duration;
use tokio::sync::{Notify, watch};
use tokio::time::Instant;

pub const DOMAIN: &str = "bluetooth";

/// `CONNECTABLE_FALLBACK_MAXIMUM_STALE_ADVERTISEMENT_SECONDS`: how long a
/// scanner remembers a device, whether it can connect or not.
const REMEMBERED: Duration = Duration::from_secs(195);
/// `FALLBACK_MAXIMUM_STALE_ADVERTISEMENT_SECONDS`.
const STALE: Duration = Duration::from_secs(900);
/// `TRACKER_BUFFERING_WOBBLE_SECONDS`.
const WOBBLE: Duration = Duration::from_secs(5);
/// `ADVERTISING_TIMES_NEEDED`.
const TIMES_NEEDED: usize = 16;
/// `ADV_RSSI_SWITCH_THRESHOLD` and `NO_RSSI_VALUE`.
const RSSI_SWITCH: i32 = 16;
const NO_RSSI: i32 = -127;
/// How long a config flow listens before it lists what there is.
pub const LOOK: Duration = Duration::from_secs(10);
/// The most devices kept that nobody follows.
const MAX_STRANGERS: usize = 64;

/// `A4:C1:38:8D:18:B2`.
pub fn address_text(address: u64) -> SmolStr {
    let b = address.to_be_bytes();
    format_smolstr!(
        "{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}",
        b[2],
        b[3],
        b[4],
        b[5],
        b[6],
        b[7]
    )
}

/// The address in `A4:C1:38:8D:18:B2`.
pub fn parse_address(text: &str) -> Option<u64> {
    let mut parts = text.split(':');
    let mut address = 0;
    for _ in 0..6 {
        let part = parts.next().filter(|p| p.len() == 2)?;
        address = address << 8 | u64::from(u8::from_str_radix(part, 16).ok()?);
    }
    parts.next().is_none().then_some(address)
}

/// `BluetoothServiceInfoBleak`: a device as it last advertised.
#[derive(Debug, Clone)]
pub struct Info {
    pub address: u64,
    /// Its name, else its address.
    pub name: SmolStr,
    /// Whether it has said its name.
    named: bool,
    pub source: SmolStr,
    pub connectable: bool,
    pub rssi: i32,
    pub uuids: Arc<Vec<Uuid>>,
    pub service_data: Arc<Data<Uuid>>,
    pub manufacturer_data: Arc<Data<u16>>,
    pub time: Instant,
    raw: Arc<[u8]>,
}

impl Info {
    fn same_data(&self, other: &Self) -> bool {
        // In whatever order it came.
        fn same<K: PartialEq>(a: &Arc<Data<K>>, b: &Arc<Data<K>>) -> bool {
            Arc::ptr_eq(a, b) || a.len() == b.len() && a.iter().all(|one| b.contains(one))
        }
        same(&self.manufacturer_data, &other.manufacturer_data)
            && same(&self.service_data, &other.service_data)
            && self.uuids == other.uuids
            && self.name == other.name
    }
}

/// How often a device advertises (`AdvertisementTracker`).
#[derive(Default)]
struct Interval {
    source: SmolStr,
    /// When it did, until there are enough to tell.
    times: Vec<Instant>,
    learned: Option<Duration>,
}

impl Interval {
    /// Record an accepted advertisement timestamp. Returns `true` when the
    /// advertising interval transitions from unknown to learned (which can
    /// shorten the device's staleness deadline).
    fn collect(&mut self, info: &Info) -> bool {
        if self.source != info.source {
            *self = Self {
                source: info.source.clone(),
                ..Self::default()
            };
        }
        if self.learned.is_some() {
            return false;
        }
        self.times.push(info.time);
        if self.times.len() == TIMES_NEEDED {
            let gaps = self.times.windows(2);
            self.learned = gaps.map(|w| w[1].saturating_duration_since(w[0])).max();
            self.times = Vec::new();
            return self.learned.is_some_and(|d| !d.is_zero());
        }
        false
    }

    /// How long after its last advertisement a device is stale.
    fn stale(&self) -> Duration {
        match self.learned {
            Some(interval) if !interval.is_zero() => interval + WOBBLE,
            _ => STALE,
        }
    }
}

/// A device that has been heard.
#[derive(Default)]
struct Seen {
    /// What each scanner last heard of it.
    heard: Vec<Arc<Info>>,
    /// The nearest scanner's (`_all_history`), and the nearest of those that
    /// can connect (`_connectable_history`).
    best: Option<Arc<Info>>,
    connectable: Option<Arc<Info>>,
    /// `_name_cache`.
    name: Option<SmolStr>,
    interval: Interval,
}

struct ScannerRow {
    source: SmolStr,
    connectable: bool,
    modes: bool,
}

/// What the scanners should do.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Want {
    /// Send advertisements.
    pub listen: bool,
    /// A config flow is looking: ask devices for their names too.
    pub look: bool,
}

/// Who follows a device. `heard` runs on the scanner's task, with no lock of
/// the manager's held.
pub(crate) trait Listener: Send + Sync {
    fn heard(&self, inbox: &Inbox);
}

/// The advertisements a [`Listener`] has yet to take, in the order they were
/// heard. Take them with the listener's own lock held.
#[derive(Default)]
pub(crate) struct Inbox {
    waiting: Mutex<VecDeque<Arc<Info>>>,
    /// A scanner left, so the device may be gone sooner.
    pub moved: Notify,
}

impl Inbox {
    pub fn take(&self) -> Option<Arc<Info>> {
        self.waiting.lock().pop_front()
    }
}

struct Follower {
    address: u64,
    inbox: Arc<Inbox>,
    listener: Weak<dyn Listener>,
}

#[derive(Default)]
struct State {
    scanners: Vec<ScannerRow>,
    seen: HashMap<u64, Seen>,
    followers: Vec<Follower>,
    /// Config flows looking.
    looking: usize,
    /// Since when the scanners have been listening.
    since: Option<Instant>,
}

/// The manager: one per `hars`.
#[derive(Default)]
pub struct Bluetooth {
    state: Mutex<State>,
    want: watch::Sender<Want>,
    pub(crate) restore: passive::Restore,
}

/// Keeps a scanner registered.
pub struct Scanner {
    bluetooth: Arc<Bluetooth>,
    source: SmolStr,
    pub want: watch::Receiver<Want>,
}

impl Scanner {
    /// `_async_on_raw_advertisement`.
    pub fn heard(&self, address: u64, rssi: i32, raw: &[u8], now: Instant) {
        self.bluetooth.heard(&self.source, address, rssi, raw, now);
    }
}

impl Drop for Scanner {
    fn drop(&mut self) {
        self.bluetooth.leave(&self.source);
    }
}

/// Keeps a device followed.
pub(crate) struct Following {
    bluetooth: Arc<Bluetooth>,
    address: u64,
    pub inbox: Arc<Inbox>,
}

impl Following {
    /// [`Bluetooth::gone_at`], as of now.
    pub fn gone_at(&self) -> Option<Instant> {
        self.bluetooth.gone_at(self.address, Instant::now())
    }
}

impl Drop for Following {
    fn drop(&mut self) {
        let mut state = self.bluetooth.state.lock();
        state
            .followers
            .retain(|f| !Arc::ptr_eq(&f.inbox, &self.inbox));
        self.bluetooth.settle(&mut state);
    }
}

struct Looking<'a>(&'a Bluetooth);

impl Drop for Looking<'_> {
    fn drop(&mut self) {
        let mut state = self.0.state.lock();
        state.looking -= 1;
        self.0.settle(&mut state);
    }
}

impl Bluetooth {
    /// `async_register_scanner`: a scanner by its address, until it is
    /// dropped. `None` if one with that address is there already. `modes`:
    /// it can be told whether to scan actively.
    pub fn join(
        self: &Arc<Self>,
        source: &str,
        connectable: bool,
        modes: bool,
        now: Instant,
    ) -> Option<Scanner> {
        let mut state = self.state.lock();
        if state.scanners.iter().any(|s| s.source == source) {
            return None;
        }
        if state.scanners.is_empty() && self.want.borrow().listen {
            state.since = Some(now);
        }
        let source = SmolStr::new(source);
        state.scanners.push(ScannerRow {
            source: source.clone(),
            connectable,
            modes,
        });
        Some(Scanner {
            bluetooth: self.clone(),
            source,
            want: self.want.subscribe(),
        })
    }

    /// Whether there is a scanner with this address whose mode can be set.
    pub fn has_modes(&self, source: &str) -> bool {
        let state = self.state.lock();
        let mut scanners = state.scanners.iter();
        scanners.any(|s| s.modes && s.source.eq_ignore_ascii_case(source))
    }

    fn leave(&self, source: &str) {
        let mut state = self.state.lock();
        state.scanners.retain(|s| s.source != source);
        for seen in state.seen.values_mut() {
            if seen.interval.source == source {
                seen.interval = Interval::default();
            }
        }
        for f in &state.followers {
            f.inbox.moved.notify_one();
        }
    }

    /// Tell the scanners what is wanted now.
    fn settle(&self, state: &mut State) {
        let want = Want {
            listen: state.looking > 0 || !state.followers.is_empty(),
            look: state.looking > 0,
        };
        let was = *self.want.borrow();
        if was == want {
            return;
        }
        if want.listen != was.listen {
            state.since = want.listen.then(Instant::now);
            // The silence until now says nothing of the devices.
            for seen in state.seen.values_mut() {
                seen.interval.times = Vec::new();
            }
        }
        self.want.send_replace(want);
    }

    /// `async_register_callback`: have `listener` told of what the device
    /// advertises, first of what was heard last.
    pub(crate) fn follow(
        self: &Arc<Self>,
        address: u64,
        listener: &Arc<impl Listener + 'static>,
    ) -> Following {
        let inbox = Arc::<Inbox>::default();
        {
            let mut state = self.state.lock();
            if let Some(best) = state.seen.get(&address).and_then(|s| s.best.clone()) {
                inbox.waiting.lock().push_back(best);
            }
            let weak: Weak<dyn Listener> = Arc::<_>::downgrade(&(listener.clone() as _));
            state.followers.push(Follower {
                address,
                inbox: inbox.clone(),
                listener: weak,
            });
            self.settle(&mut state);
        }
        listener.heard(&inbox);
        Following {
            bluetooth: self.clone(),
            address,
            inbox,
        }
    }

    /// `async_last_service_info`.
    pub fn last(&self, address: u64) -> Option<Arc<Info>> {
        self.state.lock().seen.get(&address)?.best.clone()
    }

    /// For a config flow: listen for [`LOOK`], unless that has been done
    /// already, and list what was heard.
    pub async fn look(&self) -> Vec<Arc<Info>> {
        let (_looking, until) = {
            let mut state = self.state.lock();
            if state.scanners.is_empty() {
                return Vec::new();
            }
            state.looking += 1;
            self.settle(&mut state);
            let since = state.since.unwrap_or_else(Instant::now);
            (Looking(self), since + LOOK)
        };
        tokio::time::sleep_until(until).await;
        let (state, now) = (self.state.lock(), Instant::now());
        let best = state.seen.values().filter_map(|s| s.best.clone());
        let mut found: Vec<_> = best.filter(|i| now < i.time + STALE).collect();
        found.sort_by_key(|i| i.address);
        found
    }

    /// When the device will be gone if nothing more is heard of it
    /// (`_async_check_unavailable`), or `None` if it is.
    fn gone_at(&self, address: u64, now: Instant) -> Option<Instant> {
        let mut state = self.state.lock();
        let State { scanners, seen, .. } = &mut *state;
        let device = seen.get(&address)?;
        let best = device.best.as_ref()?;
        let remembered = device.heard.iter().filter_map(|info| {
            let on = scanners.iter().any(|s| s.source == info.source);
            on.then_some(info.time + REMEMBERED)
        });
        let at = remembered
            .chain([best.time + device.interval.stale()])
            .max()?;
        if at <= now {
            seen.remove(&address);
            return None;
        }
        Some(at)
    }

    fn heard(&self, source: &SmolStr, address: u64, rssi: i32, raw: &[u8], now: Instant) {
        let mut state = self.state.lock();
        let State {
            scanners,
            seen,
            followers,
            ..
        } = &mut *state;
        let Some(scanner) = scanners.iter().find(|s| s.source == *source) else {
            return;
        };
        if !seen.contains_key(&address) && !followers.iter().any(|f| f.address == address) {
            if !advert::has_service_data(raw, addable) {
                return;
            }
            let strangers = seen
                .iter()
                .filter(|(a, _)| !followers.iter().any(|f| f.address == **a));
            let times = strangers.map(|(a, s)| (s.best.as_ref().map(|i| i.time), *a));
            let times: Vec<_> = times.collect();
            if times.len() >= MAX_STRANGERS
                && let Some((_, oldest)) = times.into_iter().min()
            {
                seen.remove(&oldest);
            }
        }
        let device = seen.entry(address).or_default();
        let info = device.merge(scanner, address, rssi, raw, now);
        let (accepted, learned) = device.accept(info, scanners);
        if learned {
            for f in followers.iter().filter(|f| f.address == address) {
                f.inbox.moved.notify_one();
            }
        }
        let Some(info) = accepted else {
            return;
        };
        let mut told = Vec::new();
        for f in followers.iter().filter(|f| f.address == address) {
            f.inbox.waiting.lock().push_back(info.clone());
            told.push((f.listener.clone(), f.inbox.clone()));
        }
        drop(state);
        for (listener, inbox) in told {
            if let Some(listener) = listener.upgrade() {
                listener.heard(&inbox);
            }
        }
    }
}

/// The services of devices an integration here can add.
fn addable(uuid: Uuid) -> bool {
    crate::bthome::parser::is_service(uuid)
}

impl Seen {
    /// `_async_on_advertisement_internal`: what the scanner now knows of the
    /// device, as BlueZ merges it.
    fn merge(
        &mut self,
        scanner: &ScannerRow,
        address: u64,
        rssi: i32,
        raw: &[u8],
        now: Instant,
    ) -> Info {
        let known = self.heard.iter().position(|i| i.source == scanner.source);
        // The scanner forgets a device it hasn't heard for a while.
        let fresh = |i: &usize| now <= self.heard[*i].time + REMEMBERED;
        let old = known.filter(fresh).map(|i| self.heard[i].clone());
        let info = match old {
            Some(old) if *old.raw == *raw => Info {
                rssi,
                time: now,
                connectable: scanner.connectable,
                ..(*old).clone()
            },
            old => {
                let (name, parts) = advert::parse(raw);
                let name = name.filter(|n| !n.is_empty()).map(SmolStr::from);
                let had = old.as_ref().filter(|o| o.named).map(|o| o.name.clone());
                let name = match (had, name) {
                    // Python's `len`: characters.
                    (Some(had), Some(name)) if had.chars().count() > name.chars().count() => {
                        Some(had)
                    }
                    (had, name) => name.or(had),
                };
                let (uuids, service_data, manufacturer_data) = match &old {
                    None => (
                        Arc::new(advert::merge_uuids(&[], &parts.uuids).unwrap_or(parts.uuids)),
                        Arc::new(
                            advert::merge(&[], &parts.service_data).unwrap_or(parts.service_data),
                        ),
                        Arc::new(
                            advert::merge(&[], &parts.manufacturer_data)
                                .unwrap_or(parts.manufacturer_data),
                        ),
                    ),
                    Some(old) => (
                        advert::merge_uuids(&old.uuids, &parts.uuids)
                            .map_or_else(|| old.uuids.clone(), Arc::new),
                        advert::merge(&old.service_data, &parts.service_data)
                            .map_or_else(|| old.service_data.clone(), Arc::new),
                        advert::merge(&old.manufacturer_data, &parts.manufacturer_data)
                            .map_or_else(|| old.manufacturer_data.clone(), Arc::new),
                    ),
                };
                Info {
                    address,
                    named: name.is_some(),
                    name: name.unwrap_or_else(|| address_text(address)),
                    source: scanner.source.clone(),
                    connectable: scanner.connectable,
                    rssi,
                    uuids,
                    service_data,
                    manufacturer_data,
                    time: now,
                    raw: raw.into(),
                }
            }
        };
        let mut info = info;
        // An Apple device's chatter goes no further, its name neither.
        if !chatter(&info) {
            self.settle_name(&mut info);
        }
        let shared = Arc::new(info.clone());
        match known {
            Some(i) => self.heard[i] = shared,
            None => self.heard.push(shared),
        }
        info
    }

    /// `_handle_name_cache_miss`: every scanner calls the device by the best
    /// name one of them heard.
    fn settle_name(&mut self, info: &mut Info) {
        let own = info.named && info.name != address_text(info.address);
        match (&self.name, own) {
            (Some(_), false) => {}
            (None, false) => return,
            (None, true) => {
                self.name = Some(info.name.clone());
                return;
            }
            (Some(cached), true) => {
                // The longer of two that begin the same; else the new one.
                let (old, new) = (cached.to_lowercase(), info.name.to_lowercase());
                let (old_len, new_len) = (old.chars().count(), new.chars().count());
                let keep = match new_len.cmp(&old_len) {
                    std::cmp::Ordering::Greater => false,
                    std::cmp::Ordering::Less => old.starts_with(&new),
                    std::cmp::Ordering::Equal => old == new,
                };
                if !keep {
                    self.name = Some(info.name.clone());
                }
            }
        }
        if let Some(name) = &self.name {
            info.name = name.clone();
            info.named = true;
        }
    }

    /// `_should_keep_previous_adv`: whether what another scanner heard
    /// stands.
    fn keep(&self, old: &Info, new: &Info, scanners: &[ScannerRow]) -> bool {
        let rssi = |i: &Info| if i.rssi == 0 { NO_RSSI } else { i.rssi };
        new.source != old.source
            && scanners.iter().any(|s| s.source == old.source)
            && new.time.saturating_duration_since(old.time) <= self.interval.stale()
            && rssi(new) - RSSI_SWITCH <= rssi(old)
    }

    /// `_scanner_adv_received`: the advertisement to pass on, if it says
    /// anything new, and whether the device's advertising interval was just
    /// learned (shortening its staleness deadline).
    fn accept(&mut self, info: Info, scanners: &[ScannerRow]) -> (Option<Arc<Info>>, bool) {
        if chatter(&info) {
            return (None, false);
        }
        let info = Arc::new(info);
        let old = self.best.clone();
        let old_connectable = self.connectable.clone().filter(|_| info.connectable);
        if let Some(old) = &old
            && self.keep(old, &info, scanners)
        {
            let kept = |c: &Arc<Info>| Arc::ptr_eq(c, old) || self.keep(c, &info, scanners);
            if info.connectable && !old_connectable.as_ref().is_some_and(kept) {
                self.connectable = Some(info);
            }
            return (None, false);
        }
        if info.connectable {
            self.connectable = Some(info.clone());
        }
        self.best = Some(info.clone());
        let learned = self.interval.collect(&info);
        let first = info.connectable && old_connectable.is_none();
        let new = first || old.is_none_or(|old| !info.same_data(&old));
        (new.then_some(info), learned)
    }
}

/// Apple devices' chatter: up to a third of the traffic of a home.
fn chatter(info: &Info) -> bool {
    /// iBeacon, HomeKit, HomeKit notifications, device id, Find My.
    const KEPT: [u8; 5] = [0x02, 0x06, 0x11, 0x10, 0x12];
    info.service_data.is_empty()
        && matches!(&info.manufacturer_data[..], [(0x4c, data)]
            if data.first().is_some_and(|b| !KEPT.contains(b)))
}

/// Whether an imported `bluetooth` entry is of a proxy, not of an adapter of
/// the computer.
pub fn entry_supported(entry: &Map<String, Value>) -> bool {
    let data = entry.get("data");
    data.is_some_and(|d| d.get("source_config_entry_id").is_some())
}

/// Set up an imported `bluetooth` entry. HA has one for each adapter and
/// for each proxy; those of the proxies need nothing here.
pub(crate) fn spawn(
    hass: &Hass,
    entry: &Map<String, Value>,
    status: Status,
) -> tokio::task::JoinHandle<()> {
    let ready = hass.setup_guard();
    let proxy = entry_supported(entry);
    tokio::spawn(async move {
        if proxy {
            status.set(EntryState::Loaded, None);
        } else {
            let why = "hars can't use this computer's Bluetooth adapter; \
                       use an ESPHome Bluetooth proxy";
            tracing::warn!("{why}");
            status.set(EntryState::SetupError, Some(why.into()));
        }
        drop(ready);
    })
}
