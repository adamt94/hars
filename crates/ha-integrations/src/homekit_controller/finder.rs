//! The HomeKit accessories on the network, as they announce themselves on
//! mDNS (`HomeKitService` and `ZeroconfController`).

use crate::mdns::{
    Browser, Event, FIRST, MDNS, PACKET, SOCKET, Service, browse as browse_for, listen, usable,
};
use parking_lot::Mutex;
use std::net::{IpAddr, SocketAddrV4};
use std::sync::{Arc, Weak};
use std::time::Duration;
use tokio::sync::{Notify, watch};
use tokio::task::AbortHandle;
use tokio::time::Instant;

const KIND: &str = "_hap._tcp.local.";
const KEYS: &[&str] = &["id", "c#", "sf", "ff", "ci"];
/// How long accessories have to answer when they are first asked for.
const WINDOW: Duration = Duration::from_secs(3);
/// While one can't be reached they are asked for again, this often.
const AGAIN: Duration = Duration::from_secs(60);

/// An integration's name, by its domain.
pub type Names = fn(&str) -> Option<&'static str>;

/// A bridge's setup code to scan.
pub(crate) struct QrCode {
    pub entry_id: String,
    pub secret: String,
    pub svg: String,
}

/// Where accessories are looked for, and who does while anyone wants to
/// know: the entries that run, and a flow.
pub struct Shared {
    mdns: SocketAddrV4,
    window: Duration,
    finder: Mutex<Weak<Finder>>,
    /// Those the bridge says made a device.
    names: Names,
    /// Whether a bridge could listen on a port.
    free: fn(u16) -> bool,
    /// The bridges' setup codes to scan, while they are shown.
    codes: Mutex<Vec<QrCode>>,
    /// The bridges that are served, for their actions.
    pub(crate) bridges: Mutex<Vec<crate::homekit::Live>>,
    pub(crate) reload: std::sync::OnceLock<crate::homekit::Reload>,
}

impl Default for Shared {
    fn default() -> Self {
        Self::at(MDNS, WINDOW)
    }
}

impl std::fmt::Debug for Shared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("homekit")
    }
}

impl Shared {
    /// With a stand-in for the mDNS group on 127.0.0.1, for tests and a
    /// debug build.
    pub fn at(mdns: SocketAddrV4, window: Duration) -> Self {
        Self {
            mdns,
            window,
            finder: Mutex::default(),
            names: |_| None,
            free: crate::homekit::is_free,
            codes: Mutex::default(),
            bridges: Mutex::default(),
            reload: std::sync::OnceLock::new(),
        }
    }

    pub fn with_names(self, names: Names) -> Self {
        Self { names, ..self }
    }

    #[cfg(test)]
    pub(crate) fn with_free(self, free: fn(u16) -> bool) -> Self {
        Self { free, ..self }
    }

    pub(crate) fn is_free(&self, port: u16) -> bool {
        (self.free)(port)
    }

    /// Shown to whoever has the secret, until it is hidden.
    pub(crate) fn show_code(&self, code: QrCode) {
        self.hide_code(&code.entry_id);
        self.codes.lock().push(code);
    }

    pub(crate) fn hide_code(&self, entry_id: &str) {
        self.codes.lock().retain(|code| code.entry_id != entry_id);
    }

    /// The picture at `/api/homekit/pairingqr?<query>`.
    pub fn code(&self, query: &str) -> Option<String> {
        let (entry_id, secret) = query.split_once('-')?;
        let codes = self.codes.lock();
        let mut all = codes.iter();
        let code = all.find(|code| code.entry_id == entry_id && code.secret == secret)?;
        Some(code.svg.clone())
    }

    /// Keeps a bridge from a reset until the guard is dropped. `Err` has
    /// what to wait for while it is at one.
    pub(crate) fn at_rest(
        &self,
        entry_id: &str,
    ) -> Result<Option<tokio::sync::OwnedMutexGuard<()>>, Arc<tokio::sync::Mutex<()>>> {
        let all = self.bridges.lock();
        let Some(live) = all.iter().find(|l| l.is_of(entry_id)) else {
            return Ok(None);
        };
        let resetting = live.resetting();
        resetting
            .clone()
            .try_lock_owned()
            .map(Some)
            .map_err(|_| resetting)
    }

    /// What `homekit.reload` does, said once.
    pub fn set_reload(&self, how: crate::homekit::Reload) {
        let _ = self.reload.set(how);
    }

    pub(crate) fn names(&self) -> Names {
        self.names
    }

    /// The mDNS group, or its stand-in.
    pub(crate) fn mdns(&self) -> SocketAddrV4 {
        self.mdns
    }

    /// Whether anyone looks for accessories.
    #[cfg(test)]
    pub(super) fn looks(&self) -> bool {
        self.finder.lock().strong_count() > 0
    }

    pub(super) fn finder(&self) -> Arc<Finder> {
        let mut known = self.finder.lock();
        if let Some(finder) = known.upgrade() {
            return finder;
        }
        let found = watch::Sender::new(Vec::new());
        let again = Arc::<Notify>::default();
        let soon = Arc::<Notify>::default();
        let run = run(self.mdns, found.clone(), again.clone(), soon.clone());
        let task = tokio::spawn(run).abort_handle();
        let finder = Arc::new(Finder {
            found,
            window: self.window,
            settled: Mutex::new(Instant::now() + self.window),
            again,
            soon,
            task,
        });
        *known = Arc::downgrade(&finder);
        finder
    }
}

/// What an accessory says of itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Description {
    pub name: String,
    /// In lower case.
    pub id: String,
    pub addresses: Vec<String>,
    pub port: u16,
    /// `c#`: goes up when what it has changes.
    pub config: i64,
    pub category: i64,
    status: i64,
    features: i64,
}

impl Description {
    /// `HomeKitService.from_service_info`. `None` for one that says too
    /// little.
    pub fn new(service: &Service) -> Option<Self> {
        let far = service.addresses.iter().filter(|a| usable(a));
        let addresses: Vec<String> = far.map(IpAddr::to_string).collect();
        // Of a key in several cases, the last counts.
        let said = |key: &str| {
            let mut all = service.text.iter().rev();
            let found = all.find(|(k, _)| k.eq_ignore_ascii_case(key));
            found.map(|(_, value)| value.as_str())
        };
        let number = |key, default| match said(key) {
            Some(text) => text.trim().parse::<i64>().ok(),
            None => Some(default),
        };
        let end = service.name.len().checked_sub(KIND.len() + 1)?;
        Some(Self {
            name: service.name.get(..end)?.to_owned(),
            id: said("id")?.to_lowercase(),
            port: service.port,
            config: number("c#", 0)?,
            category: number("ci", 1)?,
            status: number("sf", 0)?,
            features: number("ff", 0)?,
            addresses: (!addresses.is_empty()).then_some(addresses)?,
        })
    }

    /// Whether a controller has paired with it.
    pub fn paired(&self) -> bool {
        self.status & 1 == 0
    }

    /// `pair_with_auth`: whether it has Apple's authentication chip.
    pub fn with_auth(&self) -> bool {
        self.features & 1 == 1
    }

    /// `formatted_category`.
    pub fn category(&self) -> String {
        const NAMES: [&str; 33] = [
            "Other",
            "Bridge",
            "Fan",
            "Garage",
            "Lightbulb",
            "Door Lock",
            "Outlet",
            "Switch",
            "Thermostat",
            "Sensor",
            "Security System",
            "Door",
            "Window",
            "Window Covering",
            "Programmable Switch",
            "Range Extender",
            "Ip Camera",
            "Video Door Bell",
            "Air Purifier",
            "Heater",
            "Air Conditioner",
            "Humidifier",
            "Dehumidifer",
            "Apple Tv",
            "Homepod",
            "Speaker",
            "Airport",
            "Sprinkler",
            "Faucet",
            "Shower Head",
            "Television",
            "Remote",
            "Router",
        ];
        let name = |n: i64| {
            usize::try_from(n)
                .ok()?
                .checked_sub(1)
                .and_then(|n| NAMES.get(n))
        };
        if let Some(name) = name(self.category) {
            return (*name).to_owned();
        }
        // Python takes any other for flags.
        let set = (0..6)
            .map(|bit| 1 << bit)
            .filter(|n| self.category & n != 0);
        let mut names: Vec<String> = set.filter_map(name).map(|n| (*n).to_owned()).collect();
        if names.is_empty() || self.category < 0 {
            return "None".into();
        }
        let rest = self.category & !63;
        if rest != 0 {
            names.push(rest.to_string());
        }
        names.join("|")
    }
}

/// Looks for accessories for as long as someone holds it.
pub(super) struct Finder {
    found: watch::Sender<Vec<Description>>,
    /// When those that are there have had the time to say so.
    settled: Mutex<Instant>,
    window: Duration,
    /// Ask for the accessories again: one isn't where it was.
    pub again: Arc<Notify>,
    /// Ask for them now: a user waits.
    soon: Arc<Notify>,
    task: AbortHandle,
}

impl Drop for Finder {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Finder {
    /// Has the accessories asked for, unless they just were. They have
    /// until then to answer.
    fn look(&self) -> Instant {
        let mut settled = self.settled.lock();
        let now = Instant::now();
        if *settled <= now {
            *settled = now + self.window;
            self.soon.notify_one();
        }
        *settled
    }

    /// The accessories there are, in the order they were found.
    pub async fn all(&self) -> Vec<Description> {
        tokio::time::sleep_until(self.look()).await;
        self.found.borrow().clone()
    }

    /// The accessories, and whenever that changes.
    pub fn watch(&self) -> watch::Receiver<Vec<Description>> {
        self.found.subscribe()
    }

    /// `async_find`: the one of this id, which has so long to appear.
    pub async fn find(&self, id: &str, wait: Duration) -> Option<Description> {
        let mut found = self.found.subscribe();
        let is_it = |all: &Vec<Description>| all.iter().any(|d| d.id == id);
        if !is_it(&found.borrow()) {
            self.look();
        }
        let all = tokio::time::timeout(wait, found.wait_for(is_it)).await;
        all.ok()?.ok()?.iter().find(|d| d.id == id).cloned()
    }
}

/// Whether what is known changes with this news.
pub(super) fn change(all: &mut Vec<Description>, event: Event) -> bool {
    match event {
        Event::Found(service) => {
            let Some(said) = Description::new(&service) else {
                return false;
            };
            // One that was reset has another id, by the same name.
            let same = |d: &Description| d.id == said.id || d.name == said.name;
            let first = all.iter().position(same);
            if first.is_some_and(|i| all[i] == said) {
                return false;
            }
            let i = first.unwrap_or(all.len());
            all.retain(|d| !same(d));
            all.insert(i, said);
            true
        }
        Event::Lost(name) => {
            let before = all.len();
            let end = format!(".{KIND}");
            let gone = |d: &Description| {
                let rest = name.strip_prefix(&d.name);
                rest.is_some_and(|rest| rest.eq_ignore_ascii_case(&end))
            };
            all.retain(|d| !gone(d));
            all.len() != before
        }
    }
}

async fn run(
    at: SocketAddrV4,
    found: watch::Sender<Vec<Description>>,
    look: Arc<Notify>,
    soon: Arc<Notify>,
) {
    let mut browser = Browser::new(KIND, KEYS, true);
    let mut packet = vec![0; PACKET];
    let mut told = false;
    loop {
        let socket = match listen(at) {
            Ok(socket) => socket,
            Err(e) => {
                if !std::mem::replace(&mut told, true) {
                    tracing::warn!(
                        "homekit_controller: can't look for accessories with mDNS ({e}); \
                         trying again every {} s",
                        SOCKET.as_secs()
                    );
                }
                tokio::time::sleep(SOCKET).await;
                continue;
            }
        };
        let start = Instant::now();
        let mut first = FIRST.map(|wait| start + wait).into_iter().peekable();
        let mut asked = start;
        let mut again: Option<Instant> = None;
        let failed = loop {
            let now = Instant::now();
            let (query, events) = browser.tick(now);
            for event in events {
                found.send_if_modified(|all| change(all, event));
            }
            let mut browse = false;
            while first.next_if(|at| *at <= now).is_some() {
                browse = true;
            }
            if again.is_some_and(|at| at <= now) {
                again = None;
                browse = true;
                browser.doubt();
            }
            if browse {
                asked = now;
            }
            let browse = browse.then(|| browse_for(KIND));
            for query in query.into_iter().chain(browse) {
                // One that isn't sent (the network is away) is asked again
                // as the announcements age.
                if let Err(e) = socket.send_to(&query, at).await {
                    tracing::debug!("homekit_controller: mDNS query: {e}");
                }
            }
            let due = [first.peek().copied(), browser.next(), again];
            let due = due.into_iter().flatten().min();
            let sleep = async {
                match due {
                    Some(at) => tokio::time::sleep_until(at).await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                () = sleep => {}
                () = look.notified() => {
                    again.get_or_insert((asked + AGAIN).max(Instant::now()));
                }
                () = soon.notified() => {
                    let now = Instant::now();
                    first = FIRST.map(|wait| now + wait).into_iter().peekable();
                    browser.doubt();
                }
                read = socket.recv_from(&mut packet) => match read {
                    Ok((n, _)) => {
                        for event in browser.receive(&packet[..n], Instant::now()) {
                            found.send_if_modified(|all| change(all, event));
                        }
                    }
                    Err(e) => break e,
                },
            }
        };
        tracing::debug!("homekit_controller: mDNS: {failed}");
        tokio::time::sleep(SOCKET).await;
    }
}
