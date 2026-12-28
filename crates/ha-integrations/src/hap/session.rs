//! The encrypted session after pair-verify: blocks of up to 1024 bytes,
//! each after its length, sealed with ChaCha20-Poly1305 under a counter.

use super::Error;
use ring::aead::{Aad, CHACHA20_POLY1305, LessSafeKey, Nonce, UnboundKey};

const BLOCK: usize = 1024;
const TAG: usize = 16;

pub(crate) fn key(bytes: &[u8; 32]) -> Option<LessSafeKey> {
    let key = UnboundKey::new(&CHACHA20_POLY1305, bytes).ok()?;
    Some(LessSafeKey::new(key))
}

/// Four zero bytes, then eight of a counter or a message's name.
pub(crate) fn nonce(last: [u8; 8]) -> Nonce {
    let mut nonce = [0; 12];
    nonce[4..].copy_from_slice(&last);
    Nonce::assume_unique_for_key(nonce)
}

/// One direction of a session.
pub(crate) struct Half {
    key: LessSafeKey,
    counter: u64,
}

impl Half {
    pub fn new(bytes: &[u8; 32]) -> Option<Self> {
        Some(Self {
            key: key(bytes)?,
            counter: 0,
        })
    }

    fn next(&mut self) -> Nonce {
        let nonce = nonce(self.counter.to_le_bytes());
        self.counter += 1;
        nonce
    }

    /// The message as it goes out.
    pub fn seal(&mut self, message: &[u8]) -> Result<Vec<u8>, Error> {
        let blocks = message.len().div_ceil(BLOCK);
        let mut out = Vec::with_capacity(message.len() + blocks * (2 + TAG));
        for block in message.chunks(BLOCK) {
            let len = (block.len() as u16).to_le_bytes();
            out.extend(len);
            let from = out.len();
            out.extend(block);
            let nonce = self.next();
            let sealed =
                self.key
                    .seal_in_place_separate_tag(nonce, Aad::from(len), &mut out[from..]);
            let tag = sealed.map_err(|_| Error::Disconnected("Could not encrypt block".into()))?;
            out.extend(tag.as_ref());
        }
        Ok(out)
    }

    /// Takes the whole blocks out of `buffer`, opened, onto `out`. What is
    /// left is the start of one still to come.
    pub fn open(&mut self, buffer: &mut Vec<u8>, out: &mut Vec<u8>) -> Result<(), Error> {
        let mut at = 0;
        while let Some(&[a, b]) = buffer.get(at..at + 2) {
            let end = at + 2 + usize::from(u16::from_le_bytes([a, b])) + TAG;
            let nonce_at = at + 2;
            if buffer.len() < end {
                break;
            }
            let nonce = self.next();
            let block = &mut buffer[nonce_at..end];
            let opened = self.key.open_in_place(nonce, Aad::from([a, b]), block);
            let opened =
                opened.map_err(|_| Error::Disconnected("Could not decrypt block".into()))?;
            out.extend_from_slice(opened);
            at = end;
        }
        buffer.drain(..at);
        Ok(())
    }
}
