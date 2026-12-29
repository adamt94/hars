//! The HomeKit Accessory Protocol over IP: its TLVs ([`tlv`]), the
//! pair-setup ([`setup`]) and pair-verify ([`verify`]) handshakes, the
//! encrypted session ([`session`]), the HTTP dialect it carries ([`http`])
//! and the accessory database ([`model`]).
//!
//! What a controller sends, and what it puts up with from accessories that
//! stray from the specification, is as in aiohomekit 3.2.20 (Apache-2.0),
//! which Home Assistant 2026.6.1 runs.

#[cfg(test)]
pub(crate) mod accessory;
pub(crate) mod announce;
pub(crate) mod client;
pub(crate) mod host;
pub(crate) mod http;
pub(crate) mod model;
pub(crate) mod served;
pub(crate) mod session;
pub(crate) mod setup;
mod srp;
pub(crate) mod tlv;
pub(crate) mod verify;

use std::fmt;

/// Why an accessory could not be asked something.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Error {
    /// It doesn't accept this pairing (any more). Trying again won't help.
    Auth(String),
    /// It can't be reached, or didn't answer.
    Disconnected(String),
    /// It answered something that can't be read.
    Malformed(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Auth(why) | Self::Disconnected(why) | Self::Malformed(why) => f.write_str(why),
        }
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Self::Disconnected(e.to_string())
    }
}

/// A key derived from a shared secret (HKDF-SHA-512).
pub(crate) fn derive(secret: &[u8], salt: &[u8], info: &[u8]) -> [u8; 32] {
    struct Len;
    impl ring::hkdf::KeyType for Len {
        fn len(&self) -> usize {
            32
        }
    }
    let mut key = [0; 32];
    let prk = ring::hkdf::Salt::new(ring::hkdf::HKDF_SHA512, salt).extract(secret);
    // 32 bytes are never too many for HKDF.
    if let Ok(okm) = prk.expand(&[info], Len) {
        let _ = okm.fill(&mut key);
    }
    key
}
