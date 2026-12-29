//! TLV8, the form of the pairing messages: a type, a length and up to 255
//! bytes. A longer value is in several items of the same type in a row.

pub const METHOD: u8 = 0;
pub const IDENTIFIER: u8 = 1;
pub const SALT: u8 = 2;
pub const PUBLIC_KEY: u8 = 3;
pub const PROOF: u8 = 4;
pub const ENCRYPTED_DATA: u8 = 5;
pub const STATE: u8 = 6;
pub const ERROR: u8 = 7;
pub const SIGNATURE: u8 = 10;
pub const PERMISSIONS: u8 = 11;
/// Between the entries of a list. It has no value.
pub const SEPARATOR: u8 = 255;

/// More items than any message has.
const MOST_ITEMS: usize = 64;

/// `kTLVError_Unknown`.
pub const ERROR_UNKNOWN: u8 = 1;
/// `kTLVError_Backoff`: not so fast.
pub const ERROR_BACKOFF: u8 = 3;
/// `kTLVError_Authentication`.
pub const ERROR_AUTHENTICATION: u8 = 2;
/// `kTLVError_Unavailable`: it is paired already.
pub const ERROR_UNAVAILABLE: u8 = 6;
pub const ADD_PAIRING: u8 = 3;
/// `RemovePairing`.
pub const REMOVE_PAIRING: u8 = 4;
pub const LIST_PAIRINGS: u8 = 5;

pub(crate) fn encode(items: &[(u8, &[u8])]) -> Vec<u8> {
    let mut out = Vec::with_capacity(items.iter().map(|(_, v)| v.len() + 2).sum());
    for (kind, value) in items {
        if value.is_empty() {
            out.extend([*kind, 0]);
        }
        for part in value.chunks(255) {
            out.extend([*kind, part.len() as u8]);
            out.extend(part);
        }
    }
    out
}

/// A message's items.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Tlv(Vec<(u8, Vec<u8>)>);

impl Tlv {
    /// `None` if it ends in the middle of an item, or has too many. An item of a type that
    /// isn't `expected` ends the message: some accessories send trailing
    /// rubbish. With none expected, all are taken.
    pub fn decode(mut bytes: &[u8], expected: &[u8]) -> Option<Self> {
        let mut items: Vec<(u8, Vec<u8>)> = Vec::new();
        while let [kind, rest @ ..] = bytes {
            if !expected.is_empty() && !expected.contains(kind) {
                break;
            }
            let (len, rest) = rest.split_first()?;
            let value = rest.get(..usize::from(*len))?;
            match items.last_mut() {
                Some((last, whole)) if last == kind => whole.extend(value),
                _ => items.push((*kind, value.to_vec())),
            }
            if items.len() > MOST_ITEMS {
                return None;
            }
            bytes = &rest[value.len()..];
        }
        Some(Self(items))
    }

    pub fn get(&self, kind: u8) -> Option<&[u8]> {
        let found = self.0.iter().rev().find(|(k, _)| *k == kind);
        found.map(|(_, value)| value.as_slice())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_values_are_split_and_joined() {
        let key: Vec<u8> = (0..384).map(|i| i as u8).collect();
        let bytes = encode(&[(STATE, &[3]), (PUBLIC_KEY, &key), (ERROR, &[2])]);
        assert_eq!(bytes[..5], [STATE, 1, 3, PUBLIC_KEY, 255]);
        assert_eq!(bytes[260..262], [PUBLIC_KEY, 129]);
        let back = Tlv::decode(&bytes, &[]).unwrap();
        assert_eq!(back.get(PUBLIC_KEY), Some(&key[..]));
        assert_eq!(back.get(ERROR), Some(&[2][..]));
        assert_eq!(back.get(SIGNATURE), None);
    }

    #[test]
    fn a_message_in_shreds_is_refused() {
        let shreds = |n: usize| [STATE, 0, ERROR, 0].repeat(n);
        assert!(Tlv::decode(&shreds(32), &[]).is_some());
        assert_eq!(Tlv::decode(&shreds(33), &[]), None);
    }

    #[test]
    fn a_cut_message_is_refused_and_rubbish_after_it_left_out() {
        assert_eq!(Tlv::decode(&[STATE, 1], &[]), None);
        assert_eq!(Tlv::decode(&[STATE], &[]), None);
        let odd = Tlv::decode(&[STATE, 1, 2, 0x48, 0x54], &[STATE]).unwrap();
        assert_eq!(odd.get(STATE), Some(&[2][..]));
    }
}
