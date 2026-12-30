//! What a BTHome device advertises (`bthome_ble/parser.py` 3.23.2): format
//! versions 1 and 2, encrypted or not. `objects.txt` is the library's table
//! of object ids; `scripts/vectors/bluetooth.py` makes and describes it.
//!
//! Deliberate security difference from `bthome-ble` 3.23.2: once an encrypted
//! packet has been authenticated, replay protection (`counter <= self.counter`
//! for `counter >= 100`) remains active even after subsequent authentication
//! failures clear `verified` to prompt reauthentication, preventing an attacker
//! from replaying an earlier authenticated button or command advertisement by
//! injecting two bogus frames first.

use crate::bluetooth::advert::{Uuid, uuid};
use crate::bluetooth::ccm::{self, Key};
use crate::bluetooth::passive::{Event, Reading};
use crate::bluetooth::{Info, address_text};
use crate::num::round;
use serde_json::{Map, Value, json};
use smol_str::{SmolStr, format_smolstr};
use std::sync::Arc;
use std::time::Duration;

const V1: Uuid = uuid(0x181c);
const V1_ENCRYPTED: Uuid = uuid(0x181e);
const V2: Uuid = uuid(0xfcd2);

const OBJECTS: &str = include_str!("objects.txt");

/// Whether data of this service is BTHome's.
pub fn is_service(uuid: Uuid) -> bool {
    [V1, V1_ENCRYPTED, V2].contains(&uuid)
}

/// A line of the table.
#[derive(Clone, Copy)]
struct Object {
    /// `?` before a binary sensor's class, `!` before an event's.
    class: &'static str,
    unit: &'static str,
    kind: u8,
    size: usize,
    factor: &'static str,
}

fn object(id: u8) -> Option<Object> {
    let line = OBJECTS.lines().nth(id.into())?;
    let mut cells = line.split('|');
    Some(Object {
        class: cells.next().filter(|c| !c.is_empty())?,
        unit: cells.next()?,
        kind: *cells.next()?.as_bytes().first()?,
        size: cells.next()?.parse().ok()?,
        factor: cells.next()?,
    })
}

/// A whole number of `v` times the object's factor, rounded as the library
/// does: to the place of the factor's first digit. An integer factor keeps
/// it an integer.
fn scaled(v: i128, factor: &str) -> Option<Value> {
    if factor == "1" {
        return i64::try_from(v).ok().map(Value::from);
    }
    Some(json!(round(
        v as f64 * factor.parse::<f64>().ok()?,
        places(factor)
    )))
}

/// `-int(f"{factor:e}".split("e")[-1])`.
fn places(factor: &str) -> usize {
    match factor.split_once("e-") {
        Some((_, places)) => places.parse().unwrap_or(0),
        None => factor.split_once('.').map_or(0, |(_, digits)| {
            1 + digits.bytes().take_while(|b| *b == b'0').count()
        }),
    }
}

fn unsigned(data: &[u8]) -> Option<i128> {
    let mut b = [0; 16];
    b.get_mut(..data.len().min(17))?.copy_from_slice(data);
    i128::try_from(u128::from_le_bytes(b)).ok()
}

fn signed(data: &[u8]) -> Option<i128> {
    let v = unsigned(data)?;
    let bits = data.len() as u32 * 8;
    let negative = data.last().is_some_and(|b| b & 0x80 != 0);
    Some(if negative { v - (1_i128 << bits) } else { v })
}

/// A number of 2, 4 or 8 bytes.
fn float(data: &[u8]) -> Option<f64> {
    let v = match data.len() {
        2 => {
            let bits = u16::from_le_bytes(data.try_into().ok()?);
            let exponent = i32::from(bits >> 10 & 0x1f);
            let fraction = f64::from(bits & 0x3ff) / 1024.0;
            let v = match exponent {
                0 => fraction * 2_f64.powi(-14),
                31 => return None,
                _ => (1.0 + fraction) * 2_f64.powi(exponent - 15),
            };
            if bits >> 15 == 1 { -v } else { v }
        }
        4 => f32::from_le_bytes(data.try_into().ok()?).into(),
        8 => f64::from_le_bytes(data.try_into().ok()?),
        _ => return None,
    };
    v.is_finite().then_some(v)
}

fn hex(data: &[u8]) -> String {
    data.iter().map(|b| format!("{b:02x}")).collect()
}

/// `parse_event_type`; the first of a device's events means none.
fn event_kind(device: &str, code: u8) -> Option<&'static str> {
    let kinds: &[&str] = match device {
        "button" if code == 0x80 => return super::BUTTON.last().copied(),
        "button" => &super::BUTTON[..6],
        "dimmer" => super::DIMMER,
        _ => return super::COMMAND.get(usize::from(code)).copied(),
    };
    kinds.get(usize::from(code).checked_sub(1)?).copied()
}

/// `SensorDeviceInfo`.
#[derive(Debug, Clone, PartialEq)]
pub struct Device {
    /// Also the entry's title.
    pub name: String,
    pub model: &'static str,
    pub manufacturer: Option<&'static str>,
    pub sw_version: &'static str,
}

/// Models by the name they advertise: name and model.
const SHELLY: [(&str, &str, &str); 10] = [
    ("SBBT-002C", "Shelly BLU Button1", "BLU Button1"),
    ("SBBT-102C", "Shelly BLU Button1 ZB", "BLU Button1 ZB"),
    ("SBDW-002C", "Shelly BLU Door/Window", "BLU Door/Window"),
    ("SBMO-003Z", "Shelly BLU Motion", "BLU Motion"),
    ("SBHT-003C", "Shelly BLU H&T", "BLU H&T"),
    ("SBHT-203C", "Shelly BLU H&T ZB", "BLU H&T ZB"),
    (
        "SBHT-103C",
        "Shelly BLU H&T Display ZB",
        "BLU H&T Display ZB",
    ),
    (
        "SBBT-004CEU",
        "Shelly BLU Wall Switch 4",
        "BLU Wall Switch 4",
    ),
    ("SBBT-004CUS", "Shelly BLU RC Button 4", "BLU RC Button 4"),
    ("SBTR-001AEU", "Shelly BLU TRV", "BLU TRV"),
];

/// `_set_manufacture_name_type_and_title`.
fn device(info: &Info, version: u8, encrypted: bool) -> Device {
    let address = address_text(info.address);
    let short: String = address.replace(':', "");
    let mut name = info.name.as_str();
    if name == address {
        name = "BTHome sensor";
    }
    // An ATC sensor's name ends with a part of its address.
    if let Some(rest) = name.strip_suffix(&short[6..]) {
        name = rest.trim_end_matches([' ', '_']);
    }
    let shelly = SHELLY.iter().find(|(n, ..)| *n == name);
    let (name, model, manufacturer) = if name.starts_with("ATC") || name.starts_with("LYWSD03MMC") {
        (name, "Temperature/Humidity sensor", Some("Xiaomi"))
    } else if name.starts_with("prst") {
        ("b-parasite", "Plant sensor", Some("b-parasite"))
    } else if let Some((_, name, model)) = shelly {
        (*name, *model, Some("Shelly"))
    } else {
        (name, "BTHome sensor", None)
    };
    Device {
        name: format!("{name} {}", &short[8..]),
        model,
        manufacturer,
        sw_version: match (version, encrypted) {
            (1, false) => "BTHome BLE v1",
            (1, true) => "BTHome BLE v1 (encrypted)",
            (_, false) => "BTHome BLE v2",
            (_, true) => "BTHome BLE v2 (encrypted)",
        },
    }
}

/// What an advertisement said.
#[derive(Debug, Default)]
pub struct Update {
    pub readings: Vec<Reading>,
    pub events: Vec<Event>,
}

/// `BTHomeBluetoothDeviceData`: a device over its advertisements.
#[derive(Default)]
pub struct Parser {
    key: Option<Key>,
    /// Known once it has advertised something of BTHome's.
    pub device: Option<Device>,
    /// Inputs that built `device`, so unchanged metadata is reused.
    device_key: Option<(SmolStr, u8, bool)>,
    pub encrypted: bool,
    /// The key has opened an advertisement.
    pub verified: bool,
    /// One failed: a second in a row and the key is no longer trusted.
    failed: bool,
    /// The last advertisement was not encrypted though there is a key.
    pub downgrade: bool,
    /// It advertises only when something happens.
    pub sleepy: bool,
    /// Whether any encrypted packet has been authenticated (kept independent
    /// of `verified` so failed frames cannot disable replay protection).
    seen_counter: bool,
    counter: u32,
    packet: Option<u8>,
    last: Option<Arc<Info>>,
}

/// Its last advertisement counts for this long.
const REPEATS: Duration = Duration::from_secs(4);

/// The key in an entry's or a form's `bindkey`: 32 hex digits.
pub fn parse_key(text: &str) -> Option<[u8; 16]> {
    let mut key = [0; 16];
    if text.len() != 32 || !text.is_ascii() {
        return None;
    }
    for (i, b) in key.iter_mut().enumerate() {
        *b = u8::from_str_radix(&text[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(key)
}

impl Parser {
    pub fn new(key: Option<&[u8; 16]>) -> Self {
        Self {
            key: key.map(Key::new),
            failed: true,
            ..Self::default()
        }
    }

    /// `_start_update`.
    pub fn update(&mut self, info: &Arc<Info>) -> Update {
        let mut out = Update::default();
        let service = |(id, _): &&(Uuid, Box<[u8]>)| is_service(*id);
        let Some((service, data)) = info.service_data.iter().find(service) else {
            return out;
        };
        // The first byte of version 2 says what the rest is.
        let header = match (*service == V2, data.first()) {
            (false, _) => None,
            (true, Some(header)) => Some(*header),
            (true, None) => return out,
        };
        self.encrypted = match header {
            Some(header) => header & 1 != 0,
            None => *service == V1_ENCRYPTED,
        };
        let since = |last: &Info| info.time.saturating_duration_since(last.time);
        if let Some(last) = &self.last
            && self.encrypted
            && self.seen_counter
            && since(last) > REPEATS
            && last.service_data == info.service_data
        {
            return out;
        }
        self.downgrade = self.key.is_some() && !self.encrypted;
        if self.downgrade {
            return out;
        }
        if let Some(version) = header.map(|h| h >> 5).filter(|v| *v != 2) {
            tracing::debug!("{}: no such BTHome version: {version}", info.name);
            return out;
        }
        self.sleepy = header.is_some_and(|h| h & 4 != 0);
        let version = if header.is_some() { 2 } else { 1 };
        let key = (info.name.clone(), version, self.encrypted);
        if self.device.is_none() || self.device_key.as_ref() != Some(&key) {
            self.device = Some(device(info, version, self.encrypted));
            self.device_key = Some(key);
        }
        let opened;
        let payload = if self.encrypted {
            opened = self.open(info, header, data);
            match &opened {
                Some(clear) => clear,
                None => {
                    self.last = Some(info.clone());
                    return out;
                }
            }
        } else {
            body(header, data)
        };
        if self.read(payload, header.is_some(), info, &mut out) {
            self.last = Some(info.clone());
        }
        out
    }

    /// `_decrypt_bthome`.
    fn open(&mut self, info: &Info, header: Option<u8>, data: &[u8]) -> Option<Vec<u8>> {
        let Some(key) = &self.key else {
            self.verified = false;
            return None;
        };
        let (rest, tag) = data.split_last_chunk::<{ ccm::TAG }>()?;
        let (rest, count) = rest.split_last_chunk::<4>()?;
        let counter = u32::from_le_bytes(*count);
        // Not an old one heard again; one that starts over is fine.
        // Kept independent of `verified` so bogus packets cannot reset replay
        // protection.
        if self.seen_counter && counter <= self.counter && counter >= 100 {
            tracing::debug!("{}: encryption counter {counter} was used", info.name);
            return None;
        }
        let sealed = body(header, rest);
        if sealed.len() < if header.is_some() { 2 } else { 4 } {
            return None;
        }
        let address = info.address.to_be_bytes();
        let mut own = [0; 6];
        own.copy_from_slice(&address[2..]);
        if header.is_some_and(|h| h & 2 != 0) {
            own.copy_from_slice(data.get(1..7)?);
            own.reverse();
        }
        let mut nonce = own.to_vec();
        let aad: &[u8] = match header {
            Some(header) => {
                nonce.extend([0xd2, 0xfc, header]);
                &[]
            }
            None => {
                nonce.extend([0x1e, 0x18]);
                &[0x11]
            }
        };
        nonce.extend(count);
        let clear = key.open(&nonce, sealed, tag, aad);
        if clear.is_some() {
            self.failed = false;
            self.verified = true;
            self.seen_counter = true;
            self.counter = counter;
        } else {
            tracing::debug!("{}: decryption failed", info.name);
            if self.failed {
                self.verified = false;
            }
            self.failed = true;
        }
        clear
    }

    /// `_skip_old_or_duplicated_advertisement`.
    fn repeated(&self, packet: u8, info: &Info) -> bool {
        let (Some(was), Some(last)) = (self.packet, &self.last) else {
            return false;
        };
        let ahead = packet.wrapping_sub(was);
        info.time.saturating_duration_since(last.time) <= REPEATS && !(1..64).contains(&ahead)
    }

    /// `_parse_payload`: whether there was anything in it.
    fn read(&mut self, payload: &[u8], v2: bool, info: &Info, out: &mut Update) -> bool {
        let mut found: Vec<(Object, u8, &[u8])> = Vec::new();
        let mut rest = payload;
        while let Some((&first, after)) = rest.split_first() {
            // The object's id and data, and the data's format.
            let (id, kind, size, start) = if v2 {
                let Some(object) = object(first) else {
                    break;
                };
                match (object.kind, after.first()) {
                    (b's' | b'r' | b'c', None) => break,
                    (b'c', Some(n)) => (first, b'c', 1 + usize::from(n & 0x1f), 2),
                    (b's' | b'r', Some(n)) => (first, object.kind, usize::from(*n), 2),
                    _ => (first, object.kind, object.size, 1),
                }
            } else {
                let Some(id) = after.first() else {
                    break;
                };
                let size = usize::from(first & 0x1f);
                let kind = b"uifsrt".get(usize::from(first >> 5)).copied();
                if size == 0 {
                    rest = after;
                    continue;
                }
                (*id, kind.unwrap_or(b' '), size - 1, 2)
            };
            if v2 && size == 0 {
                rest = &rest[start..];
                continue;
            }
            let Some(data) = rest.get(start..start + size) else {
                break;
            };
            if id == 0 {
                let packet = *data.first().unwrap_or(&0);
                if self.repeated(packet, info) {
                    break;
                }
                self.packet = Some(packet);
            }
            rest = &rest[start + size..];
            if let Some(object) = object(id) {
                found.push((object, kind, data));
            }
        }
        let same = |a: &Object, b: &Object| a.class == b.class && a.unit == b.unit;
        let mut any = false;
        for (i, (object, kind, data)) in found.iter().enumerate() {
            // Several of a kind are numbered.
            let number =
                |all: &[(Object, u8, &[u8])]| all.iter().filter(|(o, ..)| same(o, object)).count();
            let class = object.class.trim_start_matches(['?', '!']);
            let key = match number(&found) {
                1 => SmolStr::new_static(class),
                _ => format_smolstr!("{class}_{}", number(&found[..=i])),
            };
            let value = match kind {
                b'u' => unsigned(data).and_then(|v| scaled(v, object.factor)),
                b'i' => signed(data).and_then(|v| scaled(v, object.factor)),
                b'f' => float(data).and_then(|v| {
                    let factor: f64 = object.factor.parse().ok()?;
                    Some(json!(round(v * factor, places(object.factor))))
                }),
                b's' => std::str::from_utf8(data).ok().map(Value::from),
                b'r' | b'c' => Some(hex(data).into()),
                b't' => unsigned(data)
                    .and_then(|v| jiff::Timestamp::from_second(v.try_into().ok()?).ok())
                    .map(|t| ha_core::isoformat(t).into()),
                _ => None,
            };
            let Some(value) = value else {
                continue;
            };
            any = true;
            if object.class.starts_with('!') {
                let Some((code, args)) = data.split_first() else {
                    continue;
                };
                if let Some(kind) = event_kind(class, *code) {
                    let properties = match class {
                        "dimmer" => Some(("steps", json!(unsigned(args).unwrap_or(0) as i64))),
                        "command" => Some(("args", json!(hex(args)))),
                        _ => None,
                    };
                    out.events.push(Event {
                        key,
                        kind,
                        properties: properties.map(|(k, v)| Map::from_iter([(k.to_owned(), v)])),
                    });
                }
                continue;
            }
            let binary = object.class.starts_with('?');
            out.readings.push(Reading {
                key,
                binary,
                class,
                unit: object.unit,
                value: match (binary, value) {
                    // Python's `bool`.
                    (true, Value::String(s)) => (!s.is_empty()).into(),
                    (true, v) => (v.as_f64() != Some(0.0)).into(),
                    (false, v) => v,
                },
            });
        }
        any
    }
}

/// Version 2's data after its header, and the address if that has one.
fn body(header: Option<u8>, data: &[u8]) -> &[u8] {
    let skip = match header {
        None => 0,
        Some(header) if header & 2 != 0 => 7,
        Some(_) => 1,
    };
    data.get(skip..).unwrap_or_default()
}
