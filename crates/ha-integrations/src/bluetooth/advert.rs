//! What a Bluetooth LE advertisement says (`bluetooth_data_tools/gap.py`
//! 1.29.18): a list of `length, type, data` structures.

/// A service UUID.
pub type Uuid = u128;

/// `0000xxxx-0000-1000-8000-00805f9b34fb`.
const BASE: Uuid = 0x0000_1000_8000_0080_5f9b_34fb;

/// The UUID of a 16- or 32-bit one.
pub const fn uuid(short: u32) -> Uuid {
    ((short as Uuid) << 96) | BASE
}

/// The data of each service, or of each manufacturer.
pub type Data<K> = Vec<(K, Box<[u8]>)>;

/// An advertisement's parts.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Parts {
    pub uuids: Vec<Uuid>,
    pub service_data: Data<Uuid>,
    pub manufacturer_data: Data<u16>,
}

/// The well-formed structures of `raw`, as (type, data).
fn structures(raw: &[u8]) -> impl Iterator<Item = (u8, &[u8])> {
    let mut at = 0;
    std::iter::from_fn(move || {
        while at + 2 <= raw.len() {
            let (length, kind) = (raw[at] as usize, raw[at + 1]);
            // Zeros pad an advertisement.
            if length == 0 {
                at += 1;
                continue;
            }
            let data = raw.get(at + 2..at + 1 + length);
            at += 1 + length;
            if let Some(data) = data.filter(|d| kind != 0 && !d.is_empty()) {
                return Some((kind, data));
            }
        }
        None
    })
}

/// Little-endian bytes, at most 16 of them.
fn number(data: &[u8]) -> u128 {
    data.iter().rev().fold(0, |n, b| n << 8 | u128::from(*b))
}

/// The UUID in 2, 4 or 16 bytes.
fn uuid_of(data: &[u8]) -> Uuid {
    match data.len() {
        16 => number(data),
        _ => uuid(number(data) as u32),
    }
}

/// As Python's `dict[key] = value`.
fn put<K: PartialEq>(all: &mut Data<K>, key: K, data: &[u8]) {
    match all.iter_mut().find(|(k, _)| *k == key) {
        Some((_, old)) => *old = data.into(),
        None => all.push((key, data.into())),
    }
}

/// Whether `raw` has data of a service `wanted` takes, without keeping
/// anything of it.
pub fn has_service_data(raw: &[u8], wanted: impl Fn(Uuid) -> bool) -> bool {
    structures(raw)
        .any(|(kind, data)| kind == 0x16 && data.len() >= 2 && wanted(uuid_of(&data[..2])))
}

/// `parse_advertisement_data_bytes`: the name, if it has one, and the rest.
pub fn parse(raw: &[u8]) -> (Option<String>, Parts) {
    let mut name = None;
    let mut out = Parts::default();
    for (kind, data) in structures(raw) {
        match kind {
            // The complete name wins over the short one.
            0x08 if name.is_some() => {}
            0x08 | 0x09 => name = Some(String::from_utf8_lossy(data).into_owned()),
            0x02..=0x07 => {
                let size = [2, 4, 16][usize::from(kind - 2) / 2];
                out.uuids.extend(data.chunks_exact(size).map(uuid_of));
            }
            0x16 | 0x20 | 0x21 => {
                let size = match kind {
                    0x16 => 2,
                    0x20 => 4,
                    _ => 16,
                };
                if let Some((id, data)) = data.split_at_checked(size) {
                    put(&mut out.service_data, uuid_of(id), data);
                }
            }
            0xff => {
                if let Some((id, data)) = data.split_at_checked(2) {
                    put(&mut out.manufacturer_data, number(id) as u16, data);
                }
            }
            _ => {}
        }
    }
    (name, out)
}

/// How many distinct UUIDs, service-data keys, or manufacturer-data keys are
/// kept merged per scanner for a single device.
const MAX_KEYS: usize = 32;

/// `new` over `old`, as `{**old, **new}`; `None` if that is `old`.
/// Caps the merged list at [`MAX_KEYS`], evicting the oldest entries first.
pub fn merge<K: PartialEq + Copy>(
    old: &[(K, Box<[u8]>)],
    new: &[(K, Box<[u8]>)],
) -> Option<Data<K>> {
    if new.iter().all(|x| old.contains(x)) && old.len() <= MAX_KEYS {
        return None;
    }
    let mut out = old.to_vec();
    for (key, data) in new {
        match out.iter_mut().find(|(k, _)| k == key) {
            Some((_, existing)) => *existing = data.clone(),
            None => out.push((*key, data.clone())),
        }
    }
    if out.len() > MAX_KEYS {
        out.drain(..out.len() - MAX_KEYS);
    }
    Some(out)
}

/// Merge `new` UUIDs over `old`, preserving insertion order and capping at
/// [`MAX_KEYS`] (oldest evicted).
pub fn merge_uuids(old: &[Uuid], new: &[Uuid]) -> Option<Vec<Uuid>> {
    if new.iter().all(|u| old.contains(u)) && old.len() <= MAX_KEYS {
        return None;
    }
    let mut out = old.to_vec();
    for u in new {
        if !out.contains(u) {
            out.push(*u);
        }
    }
    if out.len() > MAX_KEYS {
        out.drain(..out.len() - MAX_KEYS);
    }
    Some(out)
}
