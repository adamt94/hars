//! `Noise_NNpsk0_25519_ChaChaPoly_SHA256` handshake and transport cipher
//! built on `ring` (already linked into `hars` via `ha-http` / `rustls`),
//! matching `aioesphomeapi/_frame_helper/noise.py` and `noise_encryption.py`.

use base64::Engine;
use ring::aead::{Aad, CHACHA20_POLY1305, LessSafeKey, Nonce, UnboundKey};
use ring::agreement::{self, EphemeralPrivateKey, UnparsedPublicKey, X25519};
use ring::digest::{self, SHA256};
use ring::hmac;
use ring::rand::SystemRandom;

const PROTOCOL_NAME: &[u8] = b"Noise_NNpsk0_25519_ChaChaPoly_SHA256";
const PROLOGUE: &[u8] = b"NoiseAPIInit\x00\x00";
const TAG_LEN: usize = 16;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoiseError {
    MalformedPsk,
    Handshake(&'static str),
    InvalidTag,
    NonceOverflow,
}

impl std::fmt::Display for NoiseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MalformedPsk => f.write_str("malformed PSK: expected base64-encoded 32-byte key"),
            Self::Handshake(msg) => write!(f, "handshake error: {msg}"),
            Self::InvalidTag => f.write_str("AEAD authentication failed"),
            Self::NonceOverflow => f.write_str("Noise nonce counter exhausted"),
        }
    }
}

impl std::error::Error for NoiseError {}

/// Decode a base64-encoded 32-byte Noise PSK (`_decode_noise_psk`).
pub fn decode_psk(psk_b64: &str) -> Result<[u8; 32], NoiseError> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(psk_b64.trim())
        .map_err(|_| NoiseError::MalformedPsk)?;
    let arr: [u8; 32] = bytes.try_into().map_err(|_| NoiseError::MalformedPsk)?;
    Ok(arr)
}

fn sha256(parts: &[&[u8]]) -> [u8; 32] {
    let mut ctx = digest::Context::new(&SHA256);
    for p in parts {
        ctx.update(p);
    }
    ctx.finish().as_ref().try_into().expect("SHA-256 is 32 B")
}

fn hmac_sha256(key: &[u8; 32], parts: &[&[u8]]) -> [u8; 32] {
    let k = hmac::Key::new(hmac::HMAC_SHA256, key);
    let mut ctx = hmac::Context::with_key(&k);
    for p in parts {
        ctx.update(p);
    }
    ctx.sign().as_ref().try_into().expect("HMAC-SHA256 is 32 B")
}

fn hkdf2(ck: &[u8; 32], ikm: &[u8]) -> ([u8; 32], [u8; 32]) {
    let temp = hmac_sha256(ck, &[ikm]);
    let out1 = hmac_sha256(&temp, &[&[0x01]]);
    let out2 = hmac_sha256(&temp, &[&out1, &[0x02]]);
    (out1, out2)
}

fn hkdf3(ck: &[u8; 32], ikm: &[u8]) -> ([u8; 32], [u8; 32], [u8; 32]) {
    let temp = hmac_sha256(ck, &[ikm]);
    let out1 = hmac_sha256(&temp, &[&[0x01]]);
    let out2 = hmac_sha256(&temp, &[&out1, &[0x02]]);
    let out3 = hmac_sha256(&temp, &[&out2, &[0x03]]);
    (out1, out2, out3)
}

fn format_nonce(n: u64) -> Nonce {
    let mut bytes = [0u8; 12];
    bytes[4..12].copy_from_slice(&n.to_le_bytes());
    Nonce::assume_unique_for_key(bytes)
}

/// Noise `CipherState` for ChaCha20-Poly1305.
pub struct CipherState {
    key: LessSafeKey,
    nonce: u64,
}

impl CipherState {
    fn new(key: [u8; 32]) -> Self {
        let unbound = UnboundKey::new(&CHACHA20_POLY1305, &key).expect("32-byte key");
        Self {
            key: LessSafeKey::new(unbound),
            nonce: 0,
        }
    }

    fn encrypt_with_ad(&mut self, ad: &[u8], plaintext: &[u8]) -> Result<Vec<u8>, NoiseError> {
        if self.nonce == u64::MAX {
            return Err(NoiseError::NonceOverflow);
        }
        let nonce = format_nonce(self.nonce);
        self.nonce += 1;
        let mut out = Vec::with_capacity(plaintext.len() + TAG_LEN);
        out.extend_from_slice(plaintext);
        self.key
            .seal_in_place_append_tag(nonce, Aad::from(ad), &mut out)
            .map_err(|_| NoiseError::InvalidTag)?;
        Ok(out)
    }

    fn decrypt_with_ad(&mut self, ad: &[u8], ciphertext: &[u8]) -> Result<Vec<u8>, NoiseError> {
        if self.nonce == u64::MAX {
            return Err(NoiseError::NonceOverflow);
        }
        if ciphertext.len() < TAG_LEN {
            return Err(NoiseError::InvalidTag);
        }
        let nonce = format_nonce(self.nonce);
        self.nonce += 1;
        let mut buf = ciphertext.to_vec();
        let plain = self
            .key
            .open_in_place(nonce, Aad::from(ad), &mut buf)
            .map_err(|_| NoiseError::InvalidTag)?;
        let len = plain.len();
        buf.truncate(len);
        Ok(buf)
    }

    /// Encrypt one transport frame in-place (appending the 16-byte Poly1305 tag).
    pub fn encrypt_in_place(&mut self, buf: &mut Vec<u8>) -> Result<(), NoiseError> {
        if self.nonce == u64::MAX {
            return Err(NoiseError::NonceOverflow);
        }
        let nonce = format_nonce(self.nonce);
        self.nonce += 1;
        self.key
            .seal_in_place_append_tag(nonce, Aad::empty(), buf)
            .map_err(|_| NoiseError::InvalidTag)
    }

    /// Decrypt one transport frame in-place (truncating the 16-byte Poly1305 tag).
    pub fn decrypt_in_place(&mut self, buf: &mut Vec<u8>) -> Result<(), NoiseError> {
        if self.nonce == u64::MAX {
            return Err(NoiseError::NonceOverflow);
        }
        if buf.len() < TAG_LEN {
            return Err(NoiseError::InvalidTag);
        }
        let nonce = format_nonce(self.nonce);
        self.nonce += 1;
        let plain_len = self
            .key
            .open_in_place(nonce, Aad::empty(), buf)
            .map_err(|_| NoiseError::InvalidTag)?
            .len();
        buf.truncate(plain_len);
        Ok(())
    }
}

/// Completed transport cipher pair: `(encrypt, decrypt)` for the initiator.
pub struct Transport {
    pub encrypt: CipherState,
    pub decrypt: CipherState,
}

/// Initiator side of `Noise_NNpsk0_25519_ChaChaPoly_SHA256`.
pub struct Initiator {
    h: [u8; 32],
    ck: [u8; 32],
    cipher: Option<CipherState>,
    e_priv: Option<EphemeralPrivateKey>,
}

impl Initiator {
    /// Start the initiator handshake and produce message 1 (`-> psk, e`: 48 bytes).
    pub fn start(psk: [u8; 32]) -> Result<(Self, Vec<u8>), NoiseError> {
        // PROTOCOL_NAME is 36 bytes (> 32), so h = SHA256(protocol_name), ck = h.
        let h = sha256(&[PROTOCOL_NAME]);
        let ck = h;
        let mut this = Self {
            h,
            ck,
            cipher: None,
            e_priv: None,
        };
        // MixHash(prologue)
        this.mix_hash(PROLOGUE);

        // Message 1: -> psk, e
        this.mix_key_and_hash(&psk);

        let rng = SystemRandom::new();
        let e_priv = EphemeralPrivateKey::generate(&X25519, &rng)
            .map_err(|_| NoiseError::Handshake("X25519 keygen failed"))?;
        let e_pub = e_priv
            .compute_public_key()
            .map_err(|_| NoiseError::Handshake("X25519 pubkey failed"))?;
        let e_pub_bytes = e_pub.as_ref();
        this.mix_hash(e_pub_bytes);
        // Noise §9.2: in PSK handshakes, every `e` token also calls MixKey(e.pub).
        this.mix_key(e_pub_bytes);

        let tag = this.encrypt_and_hash(&[])?;
        let mut msg1 = Vec::with_capacity(e_pub_bytes.len() + tag.len());
        msg1.extend_from_slice(e_pub_bytes);
        msg1.extend_from_slice(&tag);
        this.e_priv = Some(e_priv);
        Ok((this, msg1))
    }

    /// Finish the handshake with the server's message 2 (`<- e, ee`) and split
    /// into transport encrypt/decrypt ciphers.
    pub fn finish(mut self, msg2: &[u8]) -> Result<Transport, NoiseError> {
        if msg2.len() < 32 + TAG_LEN {
            return Err(NoiseError::Handshake("responder message too short"));
        }
        let re = &msg2[..32];
        let payload_ct = &msg2[32..];

        // <- e
        self.mix_hash(re);
        self.mix_key(re);

        // <- ee
        let e_priv = self
            .e_priv
            .take()
            .ok_or(NoiseError::Handshake("missing ephemeral key"))?;
        let peer_pub = UnparsedPublicKey::new(&X25519, re);
        let shared = agreement::agree_ephemeral(e_priv, &peer_pub, |k| {
            let mut out = [0u8; 32];
            out.copy_from_slice(k);
            out
        })
        .map_err(|_| NoiseError::Handshake("X25519 DH failed"))?;
        self.mix_key(&shared);

        // Decrypt empty payload (verifies handshake MAC)
        let _ = self.decrypt_and_hash(payload_ct)?;

        // Split()
        let (k1, k2) = hkdf2(&self.ck, &[]);
        Ok(Transport {
            encrypt: CipherState::new(k1),
            decrypt: CipherState::new(k2),
        })
    }

    fn mix_hash(&mut self, data: &[u8]) {
        self.h = sha256(&[&self.h, data]);
    }

    fn mix_key(&mut self, ikm: &[u8]) {
        let (ck, k) = hkdf2(&self.ck, ikm);
        self.ck = ck;
        self.cipher = Some(CipherState::new(k));
    }

    fn mix_key_and_hash(&mut self, ikm: &[u8]) {
        let (ck, temp_h, k) = hkdf3(&self.ck, ikm);
        self.ck = ck;
        self.mix_hash(&temp_h);
        self.cipher = Some(CipherState::new(k));
    }

    fn encrypt_and_hash(&mut self, plaintext: &[u8]) -> Result<Vec<u8>, NoiseError> {
        let ct = match self.cipher.as_mut() {
            Some(c) => c.encrypt_with_ad(&self.h, plaintext)?,
            None => plaintext.to_vec(),
        };
        self.mix_hash(&ct);
        Ok(ct)
    }

    fn decrypt_and_hash(&mut self, ciphertext: &[u8]) -> Result<Vec<u8>, NoiseError> {
        let pt = match self.cipher.as_mut() {
            Some(c) => c.decrypt_with_ad(&self.h, ciphertext)?,
            None => ciphertext.to_vec(),
        };
        self.mix_hash(ciphertext);
        Ok(pt)
    }
}
