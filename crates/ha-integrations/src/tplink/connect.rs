//! From an address to a device: `connection_parameters`, the family that
//! speaks there, and discovery (`Discover.discover` and
//! `Discover.try_connect_all` in python-kasa 0.10.2).

use super::device::{Arg, Dev, LightOp};
use super::iot::Iot;
use super::smart::Smart;
use super::wire::{Credentials, Error, Link, Version, decode_hash, unxor, xor};
use serde_json::{Map, Value, json};
use std::net::{Ipv4Addr, SocketAddr};
use std::time::Duration;
use tokio::net::UdpSocket;
use tokio::sync::watch;
use tokio::time::Instant;

const XOR_PORT: u16 = 9999;
const HTTP_PORT: u16 = 80;
/// Where devices that speak KLAP (or AES, or TPAP) answer a discovery.
const NEWER_PORT: u16 = 20002;
/// What asks them to: no public key, as only its reply's plain part is read.
const NEWER_QUERY: [u8; 16] = [2, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0x46, 0x3c, 0xb5, 0xd3];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Encryption {
    Xor,
    Klap,
    Aes,
    /// Newer than python-kasa 0.10.2: a P110M's, which `super::tpap` runs.
    Tpap,
}

impl Encryption {
    fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "XOR" => Self::Xor,
            "KLAP" => Self::Klap,
            "AES" => Self::Aes,
            "TPAP" => Self::Tpap,
            _ => return None,
        })
    }

    fn name(self) -> &'static str {
        match self {
            Self::Xor => "XOR",
            Self::Klap => "KLAP",
            Self::Aes => "AES",
            Self::Tpap => "TPAP",
        }
    }
}

/// `connection_parameters`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Params {
    pub family: String,
    pub encryption: Encryption,
    pub https: bool,
    pub login_version: Option<i64>,
    pub http_port: Option<u16>,
}

impl Default for Params {
    /// `DeviceConfig`'s, for an entry with none (or with none that can be
    /// read).
    fn default() -> Self {
        Self::of("IOT.SMARTPLUGSWITCH", Encryption::Xor)
    }
}

impl Params {
    pub fn of(family: &str, encryption: Encryption) -> Self {
        Self {
            family: family.to_owned(),
            encryption,
            https: false,
            login_version: (encryption != Encryption::Xor).then_some(2),
            http_port: None,
        }
    }

    pub fn parse(v: &Value) -> Option<Self> {
        let family = v.get("device_family")?.as_str()?;
        (family.starts_with("IOT.") || family.starts_with("SMART.")).then_some(())?;
        Some(Self {
            family: family.to_owned(),
            encryption: Encryption::parse(v.get("encryption_type")?.as_str()?)?,
            https: v.get("https").and_then(Value::as_bool) == Some(true),
            login_version: v.get("login_version").and_then(Value::as_i64),
            http_port: v
                .get("http_port")
                .and_then(Value::as_u64)
                .and_then(|p| p.try_into().ok()),
        })
    }

    pub fn json(&self) -> Value {
        let mut out = json!({
            "device_family": self.family,
            "encryption_type": self.encryption.name(),
            "https": self.https,
        });
        if let Some(version) = self.login_version {
            out["login_version"] = json!(version);
        }
        if let Some(port) = self.http_port {
            out["http_port"] = json!(port);
        }
        out
    }

    pub fn aes(&self) -> bool {
        self.encryption == Encryption::Aes
    }

    pub fn uses_http(&self) -> bool {
        self.encryption != Encryption::Xor
    }

    fn smart(&self) -> bool {
        self.family.starts_with("SMART.")
    }

    /// Whether the same transport, with the same `credentials_hash`,
    /// reaches the device.
    pub fn same_transport(&self, other: &Self) -> bool {
        self.smart() == other.smart()
            && self.encryption == other.encryption
            && self.https == other.https
    }

    /// Whether `hars` runs what is at the other end.
    pub fn supported(&self) -> bool {
        self.link("", None, None).is_ok()
    }

    /// The hash of an account for this device's transport.
    pub fn auth(&self, account: &Credentials) -> Vec<u8> {
        if self.aes() {
            return super::wire::login_params(account, self.login_version == Some(2));
        }
        self.version().auth(&account.username, &account.password)
    }

    fn version(&self) -> Version {
        match self.smart() {
            true => Version::V2,
            false => Version::V1,
        }
    }

    fn link(&self, host: &str, port: Option<u16>, auth: Option<Vec<u8>>) -> Result<Link, Error> {
        let none = |what: &str| Err(Error::Unsupported(format!("hars doesn't speak {what} yet")));
        match (self.encryption, self.smart()) {
            _ if ["CAMERA", "DOORBELL", "ROBOVAC", "HUB", "CHIME"]
                .iter()
                .any(|kind| self.family.contains(kind)) =>
            {
                Err(Error::Unsupported(format!(
                    "hars doesn't run {} devices yet",
                    self.family
                )))
            }
            _ if self.https => none(&format!("{} over HTTPS", self.encryption.name())),
            (Encryption::Xor, false) => Ok(Link::xor(host, port.unwrap_or(XOR_PORT))),
            (Encryption::Aes, true) => {
                let port = port.or(self.http_port).unwrap_or(HTTP_PORT);
                Ok(Link::aes(host, port, auth, self.login_version == Some(2)))
            }
            (Encryption::Klap, _) => {
                let port = port.or(self.http_port).unwrap_or(HTTP_PORT);
                Ok(Link::klap(host, port, self.version(), auth))
            }
            (encryption, _) => none(&format!("{} to this device", encryption.name())),
        }
    }
}

enum Family {
    Iot(Box<Iot>),
    Smart(Smart),
}

/// What an entity asks of its device.
#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    Set(&'static str, Arg),
    Light(Vec<LightOp>),
}

/// A device that has answered, and how to reach it.
pub struct Conn {
    link: Link,
    family: Family,
}

impl Conn {
    /// `Device.connect`: what the device is, and its first readings
    /// (`sockets`: those of an older strip's sockets too).
    pub async fn open(
        params: &Params,
        host: &str,
        port: Option<u16>,
        auth: Option<Vec<u8>>,
        today: jiff::civil::Date,
    ) -> Result<Self, Error> {
        Self::on(params.link(host, port, auth)?, params.smart(), today).await
    }

    pub async fn on(mut link: Link, smart: bool, today: jiff::civil::Date) -> Result<Self, Error> {
        let family = match smart {
            true => Family::Smart(Smart::connect(&mut link).await?),
            false => Family::Iot(Iot::connect(&mut link).await?.into()),
        };
        let mut conn = Self { link, family };
        conn.update(today, true).await?;
        Ok(conn)
    }

    pub async fn update(&mut self, today: jiff::civil::Date, sockets: bool) -> Result<(), Error> {
        match &mut self.family {
            Family::Iot(iot) => iot.update(&mut self.link, today, sockets).await,
            Family::Smart(smart) => smart.update(&mut self.link).await,
        }
    }

    pub fn devices(&mut self, now: jiff::Timestamp) -> Vec<Dev> {
        match &mut self.family {
            Family::Iot(iot) => iot.devices(now),
            Family::Smart(smart) => smart.devices(now),
        }
    }

    pub async fn run(&mut self, child: Option<usize>, command: Command) -> Result<(), Error> {
        let link = &mut self.link;
        match (command, &mut self.family) {
            (Command::Set(key, arg), Family::Iot(iot)) => iot.set(link, child, key, arg).await,
            (Command::Set(key, arg), Family::Smart(smart)) => {
                smart.set(link, child, key, arg).await
            }
            (Command::Light(ops), Family::Iot(iot)) => {
                for op in ops {
                    iot.light_op(link, op).await?;
                }
                Ok(())
            }
            (Command::Light(ops), Family::Smart(smart)) => {
                for op in ops {
                    smart.light_op(link, child, op).await?;
                }
                Ok(())
            }
        }
    }

    pub fn credentials_hash(&self) -> Option<String> {
        self.link.credentials_hash()
    }
}

/// `try_connect_all`: whatever answers at an address that no discovery
/// said anything of. Without an account only the oldest protocol can.
pub async fn try_all(
    host: &str,
    port: Option<u16>,
    account: Option<&Credentials>,
    today: jiff::civil::Date,
) -> Option<(Params, Conn)> {
    let klap = [
        Params::of("SMART.TAPOPLUG", Encryption::Klap),
        Params::of("IOT.SMARTPLUGSWITCH", Encryption::Klap),
    ];
    let klap = klap.into_iter().filter(|_| account.is_some());
    for mut params in klap.chain([Params::default()]) {
        let auth = account
            .filter(|_| params.uses_http())
            .map(|a| params.auth(a));
        let Ok(link) = params.link(host, port, auth) else {
            continue;
        };
        match Conn::on(link.once(), params.smart(), today).await {
            Ok(conn) => {
                if let Family::Iot(iot) = &conn.family
                    && iot.bulb()
                {
                    params.family = "IOT.SMARTBULB".into();
                }
                return Some((params, conn));
            }
            Err(e) => tracing::debug!("tplink: {host} doesn't take {params:?}: {e}"),
        }
    }
    None
}

/// What every `tplink` entry and flow shares.
pub struct Shared {
    /// The account of the last successful login (HA's
    /// `hass.data[DOMAIN][CONF_AUTHENTICATION]`): in memory only.
    /// Entries that wait for one hear of it.
    account: watch::Sender<Option<Credentials>>,
    /// A stand-in on 127.0.0.1 that answers every discovery, for tests and
    /// a debug build: nothing is broadcast then.
    stand_in: Option<SocketAddr>,
    /// `DISCOVERY_TIMEOUT`.
    window: Duration,
}

impl std::fmt::Debug for Shared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("tplink")
    }
}

impl Default for Shared {
    fn default() -> Self {
        Self {
            account: watch::Sender::new(None),
            stand_in: None,
            window: Duration::from_secs(5),
        }
    }
}

impl Shared {
    /// Every discovery asks `stand_in`, on 127.0.0.1, instead.
    pub fn at(stand_in: SocketAddr, window: Duration) -> Self {
        Self {
            stand_in: Some(stand_in),
            window,
            ..Self::default()
        }
    }

    pub fn account(&self) -> Option<Credentials> {
        self.account.borrow().clone()
    }

    pub fn set_account(&self, account: Credentials) {
        self.account.send_replace(Some(account));
    }

    /// Wake entries after a successful address change without overwriting
    /// an account another flow may have supplied in the meantime.
    pub fn retry_account(&self) {
        self.account.send_if_modified(|account| account.is_some());
    }

    pub fn entry_repaired(&self) {
        self.account.send_modify(|_| {});
    }

    /// Hears of accounts set from now on.
    pub fn accounts(&self) -> watch::Receiver<Option<Credentials>> {
        self.account.subscribe()
    }

    /// The hashes to try for an entry: the account's, then its own.
    pub fn auths(&self, params: &Params, hash: Option<&str>) -> Vec<Option<Vec<u8>>> {
        // AES cannot authenticate a device before sending the login.
        // Never offer it an account supplied for a different device.
        if params.aes() {
            return vec![hash.and_then(decode_hash)];
        }
        let account = self.account().map(|a| params.auth(&a));
        let mut all: Vec<_> = account
            .into_iter()
            .chain(hash.and_then(decode_hash))
            .collect();
        all.dedup();
        let mut all: Vec<_> = all.into_iter().map(Some).collect();
        if all.is_empty() || !params.uses_http() {
            all = vec![None];
        }
        all
    }
}

/// A device that answered a discovery.
#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    /// Where the answer came from; what it says of that isn't trusted.
    pub host: String,
    /// The port, if it isn't the protocol's own.
    pub port: Option<u16>,
    pub mac: String,
    pub alias: Option<String>,
    pub model: String,
    pub params: Params,
}

impl Found {
    fn parse(packet: &[u8], newer: bool) -> Option<Self> {
        let reply: Value = match newer {
            true => serde_json::from_slice(packet.get(16..)?).ok()?,
            false => serde_json::from_slice(&unxor(packet)).ok()?,
        };
        let text = |v: &Value, key: &str| v.get(key).and_then(Value::as_str).map(str::to_owned);
        let (info, model, params) = match newer {
            true => {
                let info = &reply["result"];
                let scheme = &info["mgt_encrypt_schm"];
                let versions = info["encrypt_type"].as_array().into_iter().flatten();
                let versions = versions.filter_map(|v| v.as_str()?.parse().ok());
                let encryption = scheme.get("encrypt_type").and_then(Value::as_str);
                // What python-kasa 0.10.2 doesn't know is newer than it.
                let encryption = encryption.and_then(Encryption::parse);
                let encryption = encryption.unwrap_or(Encryption::Tpap);
                let params = Params {
                    family: text(info, "device_type")?,
                    encryption,
                    https: scheme["is_support_https"] == true,
                    login_version: scheme["lv"]
                        .as_i64()
                        .filter(|v| *v != 0)
                        .or_else(|| versions.max()),
                    http_port: scheme["http_port"].as_u64().and_then(|p| p.try_into().ok()),
                };
                (info, text(info, "device_model")?, params)
            }
            false => {
                let info = &reply["system"]["get_sysinfo"];
                let family = text(info, "mic_type").or_else(|| text(info, "type"))?;
                (
                    info,
                    text(info, "model")?,
                    Params::of(&family, Encryption::Xor),
                )
            }
        };
        let mac = text(info, "mac").or_else(|| text(info, "mic_mac"))?;
        let mac = ha_registry::format_mac(&mac);
        let valid = mac.len() == 17
            && mac
                .split(':')
                .all(|b| b.len() == 2 && b.bytes().all(|b| b.is_ascii_hexdigit()));
        valid.then(|| Self {
            host: String::new(),
            port: None,
            mac,
            alias: text(info, "alias").filter(|a| !a.is_empty()),
            model: model.split('(').next().unwrap_or_default().to_owned(),
            params,
        })
    }

    /// Whether the TPAP plug's own code runs it.
    pub fn tpap(&self) -> bool {
        self.model == "P110M" && self.params.family == "SMART.TAPOPLUG" && !self.params.supported()
    }

    /// What the picker calls it.
    pub fn label(&self) -> String {
        let alias = match &self.alias {
            Some(alias) => alias.clone(),
            None => {
                let mac: String = self.mac.split(':').collect();
                mac[mac.len().saturating_sub(4)..].to_uppercase()
            }
        };
        format!("{alias} {} ({}) {}", self.model, self.host, self.mac)
    }
}

/// Ask for devices, 3 times in 5 s: all of them on the network
/// (`target: None`), or the one at an address. Ends once `last` says so of
/// one that answered.
pub async fn discover(
    shared: &Shared,
    target: Option<(Ipv4Addr, Option<u16>)>,
    last: impl Fn(&Found) -> bool,
) -> Vec<Found> {
    let mut found: Vec<Found> = Vec::new();
    let address = target.map_or(Ipv4Addr::BROADCAST, |(ip, _)| ip);
    let port = target.and_then(|(_, port)| port);
    let old = (address, port.unwrap_or(XOR_PORT)).into();
    let newer = (address, NEWER_PORT).into();
    let (old, newer): (SocketAddr, SocketAddr) = match (shared.stand_in, port) {
        // A stand-in's port is given: nothing else is asked.
        (Some(_), Some(_)) => (old, old),
        (Some(at), None) => (at, at),
        (None, _) => (old, newer),
    };
    let from = match shared.stand_in {
        Some(_) => Ipv4Addr::LOCALHOST,
        None => Ipv4Addr::UNSPECIFIED,
    };
    let Ok(socket) = UdpSocket::bind((from, 0)).await else {
        return found;
    };
    if target.is_none() && shared.stand_in.is_none() && socket.set_broadcast(true).is_err() {
        return found;
    }
    let hello = xor(br#"{"system":{"get_sysinfo":{}}}"#);
    let mut packet = [0; 4096];
    let start = Instant::now();
    for n in 1..=3 {
        let sent = socket.send_to(&hello, old).await;
        let sent = socket.send_to(&NEWER_QUERY, newer).await.or(sent);
        if let Err(e) = sent {
            tracing::debug!("tplink: can't ask for devices: {e}");
            return found;
        }
        let until = start + shared.window * n / 3;
        while let Ok(reply) = tokio::time::timeout_at(until, socket.recv_from(&mut packet)).await {
            // An address with nothing there can refuse the packet.
            let Ok((size, from)) = reply else { continue };
            let packet = &packet[..size];
            let is_newer = packet.first() == Some(&2) || from.port() == NEWER_PORT;
            let Some(mut device) = Found::parse(packet, is_newer) else {
                continue;
            };
            if target.is_some_and(|(ip, _)| from.ip() != ip) {
                continue;
            }
            device.host = from.ip().to_string();
            device.port = shared.stand_in.map(|_| from.port()).or(port);
            if found.iter().any(|f| f.mac == device.mac) {
                continue;
            }
            let done = target.is_some() || last(&device);
            found.push(device);
            // No home has so many: something else answers.
            if done || found.len() == 256 {
                return found;
            }
        }
    }
    found
}

/// `aes_keys` and the like stay as they are; the learnt values change.
pub fn updated(data: &Map<String, Value>, changes: Vec<(&str, Value)>) -> Map<String, Value> {
    let mut data = data.clone();
    data.extend(changes.into_iter().map(|(k, v)| (k.to_owned(), v)));
    data
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_login_version_falls_back_to_advertised_versions() {
        let mut reply = json!({"result":{"device_type":"SMART.TAPOPLUG","device_model":"P100","mac":"00:00:5e:00:53:10","encrypt_type":["1","2"],"mgt_encrypt_schm":{"encrypt_type":"AES","lv":0}}});
        for (lv, expected) in [(0, 2), (1, 1), (3, 3)] {
            reply["result"]["mgt_encrypt_schm"]["lv"] = json!(lv);
            let packet = [&[0; 16][..], reply.to_string().as_bytes()].concat();
            let params = Found::parse(&packet, true).unwrap().params;
            assert_eq!(params.login_version, Some(expected));
            assert!(params.supported());
            let auth = params.auth(&Credentials {
                username: String::new(),
                password: String::new(),
            });
            let login: Value = serde_json::from_slice(&auth).unwrap();
            assert_eq!(login.get("password2").is_some(), expected == 2);
        }
    }
}
