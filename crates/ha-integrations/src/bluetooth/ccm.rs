//! AES-128-CCM with a 4-byte tag (RFC 3610), which sensors encrypt their
//! advertisements with. `ring` has no CCM.

use aes::Aes128;
use aes::cipher::{BlockCipherEncrypt, KeyInit};

pub const TAG: usize = 4;

pub struct Key(Aes128);

impl Key {
    pub fn new(key: &[u8; 16]) -> Self {
        Self(Aes128::new(&(*key).into()))
    }

    fn encrypt(&self, block: [u8; 16]) -> [u8; 16] {
        let mut block = block.into();
        self.0.encrypt_block(&mut block);
        block.into()
    }

    /// What `sealed` holds, `None` if its tag isn't right. The nonce is 7 to
    /// 13 bytes; `aad` at most 14.
    pub fn open(
        &self,
        nonce: &[u8],
        sealed: &[u8],
        tag: &[u8; TAG],
        aad: &[u8],
    ) -> Option<Vec<u8>> {
        if !(7..=13).contains(&nonce.len()) || aad.len() > 14 || sealed.len() > 0xffff {
            return None;
        }
        // The length and the counter take what the nonce leaves of 15 bytes.
        let block = |first: u8, number: u16| {
            let mut b = [0; 16];
            b[0] = first | (14 - nonce.len()) as u8;
            b[1..=nonce.len()].copy_from_slice(nonce);
            b[14..].copy_from_slice(&number.to_be_bytes());
            b
        };
        let mut clear = sealed.to_vec();
        for (i, part) in clear.chunks_mut(16).enumerate() {
            let pad = self.encrypt(block(0, i as u16 + 1));
            part.iter_mut().zip(pad).for_each(|(b, p)| *b ^= p);
        }
        // CBC-MAC of the first block, the additional data and the text.
        let first = ((TAG as u8 - 2) / 2) << 3 | u8::from(!aad.is_empty()) << 6;
        let mut mac = self.encrypt(block(first, clear.len() as u16));
        if !aad.is_empty() {
            mac[1] ^= aad.len() as u8;
            mac[2..].iter_mut().zip(aad).for_each(|(m, a)| *m ^= a);
            mac = self.encrypt(mac);
        }
        for part in clear.chunks(16) {
            mac.iter_mut().zip(part).for_each(|(m, b)| *m ^= b);
            mac = self.encrypt(mac);
        }
        let pad = self.encrypt(block(0, 0));
        let wrong = (0..TAG).fold(0, |x, i| x | (mac[i] ^ pad[i] ^ tag[i]));
        (wrong == 0).then_some(clear)
    }
}
