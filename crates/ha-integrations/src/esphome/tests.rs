//! Tests for `esphome`: replays HA 2026.6.1 + `aioesphomeapi` 45.3.1 vectors
//! from `scripts/vectors/esphome.py` (`vectors/device.json`,
//! `vectors/config_flow.json`), plus simulated-clock keepalive, reconnect,
//! Noise handshake/error, and unload cleanup tests.

mod actions;
mod bluetooth;
mod climate;
mod entry_flows;

use super::client::{
    BoxStream, Dial, EXPECTED_DISCONNECT_COOLDOWN, KEEP_ALIVE_INTERVAL, KEEP_ALIVE_TIMEOUT,
};
use super::config_flow;
use super::frame::FrameError;
use super::noise;
use super::proto::{self, Encoder, msg};
use super::{DOMAIN, reconnect_delay, run};
use crate::Endpoints;
use crate::components::Components;
use crate::config_entries::{ConfigEntries, Status};
use crate::flow::{FlowResult, Manager};
use crate::light::Profiles;
use ha_core::{Hass, SimulatedClock};
use ha_registry::{Registries, Registry};
use parking_lot::Mutex;
use ring::aead::{Aad, CHACHA20_POLY1305, LessSafeKey, Nonce, UnboundKey};
use ring::agreement::{self, EphemeralPrivateKey, UnparsedPublicKey, X25519};
use ring::digest::{self, SHA256};
use ring::hmac;
use ring::rand::SystemRandom;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};
use tokio::sync::mpsc;

const DEVICE_VECTORS: &str = include_str!("vectors/device.json");
const FLOW_VECTORS: &str = include_str!("vectors/config_flow.json");
const TEST_PSK: &str = "AQIDBAUGBwgJCgsMDQ4PEBESExQVFhcYGRobHB0eHyA=";

// --------------------------------------------------------------- minimal Noise responder for tests

fn sha256(parts: &[&[u8]]) -> [u8; 32] {
    let mut ctx = digest::Context::new(&SHA256);
    for p in parts {
        ctx.update(p);
    }
    ctx.finish().as_ref().try_into().unwrap()
}

fn hmac256(key: &[u8; 32], parts: &[&[u8]]) -> [u8; 32] {
    let k = hmac::Key::new(hmac::HMAC_SHA256, key);
    let mut ctx = hmac::Context::with_key(&k);
    for p in parts {
        ctx.update(p);
    }
    ctx.sign().as_ref().try_into().unwrap()
}

fn hkdf2(ck: &[u8; 32], ikm: &[u8]) -> ([u8; 32], [u8; 32]) {
    let t = hmac256(ck, &[ikm]);
    let o1 = hmac256(&t, &[&[1]]);
    let o2 = hmac256(&t, &[&o1, &[2]]);
    (o1, o2)
}

fn hkdf3(ck: &[u8; 32], ikm: &[u8]) -> ([u8; 32], [u8; 32], [u8; 32]) {
    let t = hmac256(ck, &[ikm]);
    let o1 = hmac256(&t, &[&[1]]);
    let o2 = hmac256(&t, &[&o1, &[2]]);
    let o3 = hmac256(&t, &[&o2, &[3]]);
    (o1, o2, o3)
}

struct TestCipher {
    key: LessSafeKey,
    n: u64,
}

impl TestCipher {
    fn new(k: [u8; 32]) -> Self {
        Self {
            key: LessSafeKey::new(UnboundKey::new(&CHACHA20_POLY1305, &k).unwrap()),
            n: 0,
        }
    }
    fn nonce(&mut self) -> Nonce {
        let mut b = [0u8; 12];
        b[4..12].copy_from_slice(&self.n.to_le_bytes());
        self.n += 1;
        Nonce::assume_unique_for_key(b)
    }
    fn encrypt(&mut self, ad: &[u8], pt: &[u8]) -> Vec<u8> {
        let n = self.nonce();
        let mut out = pt.to_vec();
        self.key
            .seal_in_place_append_tag(n, Aad::from(ad), &mut out)
            .unwrap();
        out
    }
    fn decrypt(&mut self, ad: &[u8], ct: &[u8]) -> Result<Vec<u8>, ()> {
        let n = self.nonce();
        let mut buf = ct.to_vec();
        let len = self
            .key
            .open_in_place(n, Aad::from(ad), &mut buf)
            .map_err(|_| ())?
            .len();
        buf.truncate(len);
        Ok(buf)
    }
}

fn noise_responder_handshake(
    psk: [u8; 32],
    msg1: &[u8],
) -> Result<(Vec<u8>, TestCipher, TestCipher), ()> {
    if msg1.len() < 48 {
        return Err(());
    }
    let mut h = sha256(&[b"Noise_NNpsk0_25519_ChaChaPoly_SHA256"]);
    let mut ck = h;
    h = sha256(&[&h, b"NoiseAPIInit\x00\x00"]);

    // -> psk, e
    let (new_ck, temp_h, _temp_k) = hkdf3(&ck, &psk);
    ck = new_ck;
    h = sha256(&[&h, &temp_h]);

    let re = &msg1[..32];
    h = sha256(&[&h, re]);
    let (new_ck, k) = hkdf2(&ck, re);
    ck = new_ck;
    let mut cs = TestCipher::new(k);
    let _ = cs.decrypt(&h, &msg1[32..])?;
    h = sha256(&[&h, &msg1[32..]]);

    // <- e, ee
    let rng = SystemRandom::new();
    let e_priv = EphemeralPrivateKey::generate(&X25519, &rng).unwrap();
    let e_pub = e_priv.compute_public_key().unwrap();
    let e_pub_b = e_pub.as_ref();
    h = sha256(&[&h, e_pub_b]);
    let (new_ck, k) = hkdf2(&ck, e_pub_b);
    ck = new_ck;
    let _ = TestCipher::new(k);

    let shared = agreement::agree_ephemeral(e_priv, &UnparsedPublicKey::new(&X25519, re), |s| {
        let mut arr = [0u8; 32];
        arr.copy_from_slice(s);
        arr
    })
    .unwrap();
    let (new_ck, k) = hkdf2(&ck, &shared);
    ck = new_ck;
    let mut cs = TestCipher::new(k);
    let tag = cs.encrypt(&h, &[]);

    let mut msg2 = Vec::with_capacity(48);
    msg2.extend_from_slice(e_pub_b);
    msg2.extend_from_slice(&tag);

    let (k1, k2) = hkdf2(&ck, &[]);
    // Responder decrypts with k1 (initiator->responder), encrypts with k2.
    Ok((msg2, TestCipher::new(k2), TestCipher::new(k1)))
}

// --------------------------------------------------------------- fake ESPHome server

type Packet = (u32, Vec<u8>);
type CommandLog = Arc<Mutex<Vec<Packet>>>;
type PushSlot = Arc<Mutex<Option<mpsc::UnboundedSender<Packet>>>>;

/// Another list of entities and actions, and the states with it.
type Relisted = (Vec<Packet>, Vec<Packet>);

#[derive(Clone)]
struct FakeNode {
    device_info_pb: Vec<u8>,
    name: String,
    mac_no_colons: String,
    /// The API minor version its `HelloResponse` claims.
    api_minor: u32,
    entities: Vec<Packet>,
    initial_states: Vec<Packet>,
    noise_psk: Option<[u8; 32]>,
    password: String,
    commands: CommandLog,
    /// Subscriptions, and what goes to and fro about actions and states.
    sent: CommandLog,
    /// `ExecuteServiceResponse` by action key, without its call id.
    replies: Arc<Mutex<HashMap<u32, Vec<u8>>>>,
    /// Another list of entities and states from the next connection on.
    relisted: Arc<Mutex<Option<Relisted>>>,
    reject: Arc<AtomicBool>,
    push_tx: PushSlot,
    drop_txs: Arc<Mutex<Vec<tokio::sync::oneshot::Sender<()>>>>,
    connects: Arc<AtomicU32>,
    subscribed: Arc<tokio::sync::Notify>,
}

impl FakeNode {
    fn dialer(nodes: HashMap<u16, FakeNode>) -> Dial {
        let nodes = Arc::new(nodes);
        Arc::new(move |_host, port| {
            let node = nodes.get(&port).cloned();
            Box::pin(async move {
                let Some(node) = node else {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::ConnectionRefused,
                        "no fake node on port",
                    ));
                };
                if node.reject.load(Ordering::Acquire) {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::ConnectionRefused,
                        "rejected",
                    ));
                }
                let (client_io, server_io) = tokio::io::duplex(64 * 1024);
                tokio::spawn(node.serve(server_io));
                Ok(Box::new(client_io) as BoxStream)
            })
        })
    }

    fn push(&self, msg_type: u32, payload: Vec<u8>) {
        if let Some(tx) = self.push_tx.lock().as_ref() {
            let _ = tx.send((msg_type, payload));
        }
    }

    fn drop_active(&self) {
        for tx in self.drop_txs.lock().drain(..) {
            let _ = tx.send(());
        }
    }

    async fn serve(mut self, mut io: DuplexStream) {
        if let Some((entities, states)) = self.relisted.lock().clone() {
            (self.entities, self.initial_states) = (entities, states);
        }
        self.connects.fetch_add(1, Ordering::AcqRel);
        let mut ciphers: Option<(TestCipher, TestCipher)> = None;

        if let Some(psk) = self.noise_psk {
            let mut hello = [0u8; 3];
            if io.read_exact(&mut hello).await.is_err() {
                return;
            }
            if hello[0] == 0x00 {
                let _ = io.write_all(&[0x01, 0x00, 0x00]).await;
                return;
            }
            if hello != [0x01, 0x00, 0x00] {
                return;
            }
            let mut sh = vec![0x01];
            sh.extend_from_slice(self.name.as_bytes());
            sh.push(0);
            sh.extend_from_slice(self.mac_no_colons.as_bytes());
            sh.push(0);
            let mut hdr = vec![0x01];
            hdr.extend_from_slice(&(sh.len() as u16).to_be_bytes());
            hdr.extend_from_slice(&sh);
            if io.write_all(&hdr).await.is_err() {
                return;
            }
            let mut fh = [0u8; 3];
            if io.read_exact(&mut fh).await.is_err() || fh[0] != 0x01 {
                return;
            }
            let flen = u16::from_be_bytes([fh[1], fh[2]]) as usize;
            let mut hs = vec![0u8; flen];
            if io.read_exact(&mut hs).await.is_err() || hs.is_empty() || hs[0] != 0x00 {
                return;
            }
            match noise_responder_handshake(psk, &hs[1..]) {
                Ok((msg2, enc, dec)) => {
                    let mut out = vec![0x01];
                    out.extend_from_slice(&((msg2.len() + 1) as u16).to_be_bytes());
                    out.push(0x00);
                    out.extend_from_slice(&msg2);
                    if io.write_all(&out).await.is_err() {
                        return;
                    }
                    ciphers = Some((enc, dec));
                }
                Err(()) => {
                    let err_msg = b"\x01Handshake MAC failure";
                    let mut out = vec![0x01];
                    out.extend_from_slice(&(err_msg.len() as u16).to_be_bytes());
                    out.extend_from_slice(err_msg);
                    let _ = io.write_all(&out).await;
                    return;
                }
            }
        }

        let (ptx, mut prx) = mpsc::unbounded_channel::<(u32, Vec<u8>)>();
        let (dtx, mut drx) = tokio::sync::oneshot::channel::<()>();
        *self.push_tx.lock() = Some(ptx);
        self.drop_txs.lock().push(dtx);

        loop {
            tokio::select! {
                Ok(()) = &mut drx => break,
                Some((mid, payload)) = prx.recv() => {
                    if write_srv_packet(&mut io, &mut ciphers, mid, &payload).await.is_err() {
                        break;
                    }
                }
                // Not cancel-safe, so never paused inside a frame that is there.
                res = tokio::task::unconstrained(read_srv_packet(&mut io, &mut ciphers)) => {
                    let Ok((mid, payload)) = res else { break };
                    match mid {
                        msg::HELLO_REQUEST => {
                            let mut b = Vec::new();
                            let mut e = Encoder::new(&mut b);
                            e.u32_field(1, 1);
                            e.u32_field(2, self.api_minor);
                            e.str_field(3, "esphome v2026.5.0");
                            e.str_field(4, &self.name);
                            if write_srv_packet(&mut io, &mut ciphers, msg::HELLO_RESPONSE, &b).await.is_err() {
                                break;
                            }
                        }
                        msg::AUTHENTICATION_REQUEST => {
                            let mut d = proto::Decoder::new(&payload);
                            let mut pw = String::new();
                            while let Ok(Some((f, w))) = d.next_tag() {
                                if (f, w) == (1, 2) {
                                    pw = d.read_string().unwrap_or_default();
                                } else {
                                    let _ = d.skip(w);
                                }
                            }
                            let invalid = !self.password.is_empty() && pw != self.password;
                            let mut b = Vec::new();
                            Encoder::new(&mut b).bool_field(1, invalid);
                            if write_srv_packet(&mut io, &mut ciphers, msg::AUTHENTICATION_RESPONSE, &b).await.is_err() {
                                break;
                            }
                        }
                        msg::DISCONNECT_REQUEST => {
                            let _ = write_srv_packet(&mut io, &mut ciphers, msg::DISCONNECT_RESPONSE, &[]).await;
                            break;
                        }
                        msg::PING_REQUEST => {
                            if write_srv_packet(&mut io, &mut ciphers, msg::PING_RESPONSE, &[]).await.is_err() {
                                break;
                            }
                        }
                        msg::DEVICE_INFO_REQUEST => {
                            if write_srv_packet(&mut io, &mut ciphers, msg::DEVICE_INFO_RESPONSE, &self.device_info_pb).await.is_err() {
                                break;
                            }
                        }
                        msg::LIST_ENTITIES_REQUEST => {
                            for (emid, epb) in &self.entities {
                                if write_srv_packet(&mut io, &mut ciphers, *emid, epb).await.is_err() {
                                    return;
                                }
                            }
                            if write_srv_packet(&mut io, &mut ciphers, msg::LIST_ENTITIES_DONE_RESPONSE, &[]).await.is_err() {
                                break;
                            }
                        }
                        msg::SUBSCRIBE_STATES_REQUEST => {
                            for (smid, spb) in &self.initial_states {
                                if write_srv_packet(&mut io, &mut ciphers, *smid, spb).await.is_err() {
                                    return;
                                }
                            }
                            self.subscribed.notify_waiters();
                        }
                        msg::SUBSCRIBE_BLUETOOTH_ADVERTISEMENTS
                        | msg::UNSUBSCRIBE_BLUETOOTH_ADVERTISEMENTS
                        | msg::BLUETOOTH_SCANNER_SET_MODE
                        | msg::SUBSCRIBE_LOGS_REQUEST
                        | msg::SUBSCRIBE_HOMEASSISTANT_SERVICES_REQUEST
                        | msg::SUBSCRIBE_HOME_ASSISTANT_STATES_REQUEST
                        | msg::HOME_ASSISTANT_STATE_RESPONSE
                        | msg::HOMEASSISTANT_ACTION_RESPONSE => {
                            self.sent.lock().push((mid, payload));
                        }
                        msg::EXECUTE_SERVICE_REQUEST => {
                            let mut d = proto::Decoder::new(&payload);
                            let (mut key, mut call_id) = (0, 0);
                            while let Ok(Some((f, w))) = d.next_tag() {
                                match (f, w) {
                                    (1, 5) => key = d.read_fixed32().unwrap(),
                                    (3, 0) => call_id = d.read_u32().unwrap(),
                                    _ => d.skip(w).unwrap(),
                                }
                            }
                            self.sent.lock().push((mid, payload));
                            let reply = self.replies.lock().get(&key).cloned();
                            if let Some(mut reply) = reply {
                                Encoder::new(&mut reply).u32_field(1, call_id);
                                if write_srv_packet(&mut io, &mut ciphers, msg::EXECUTE_SERVICE_RESPONSE, &reply).await.is_err() {
                                    break;
                                }
                            }
                        }
                        msg::SWITCH_COMMAND_REQUEST
                        | msg::BUTTON_COMMAND_REQUEST
                        | msg::NUMBER_COMMAND_REQUEST
                        | msg::SELECT_COMMAND_REQUEST
                        | msg::LIGHT_COMMAND_REQUEST
                        | msg::COVER_COMMAND_REQUEST
                        | msg::FAN_COMMAND_REQUEST
                        | msg::LOCK_COMMAND_REQUEST
                        | msg::CLIMATE_COMMAND_REQUEST
                        | msg::MEDIA_PLAYER_COMMAND_REQUEST => {
                            self.commands.lock().push((mid, payload.clone()));
                            if let Some((rmid, rpb)) = echo_command_state(mid, &payload)
                                && write_srv_packet(&mut io, &mut ciphers, rmid, &rpb).await.is_err()
                            {
                                break;
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    }
}

async fn write_srv_packet(
    io: &mut DuplexStream,
    ciphers: &mut Option<(TestCipher, TestCipher)>,
    mid: u32,
    payload: &[u8],
) -> std::io::Result<()> {
    let mut out = Vec::new();
    match ciphers {
        None => {
            out.push(0x00);
            proto::push_varuint(&mut out, payload.len() as u32);
            proto::push_varuint(&mut out, mid);
            out.extend_from_slice(payload);
        }
        Some((enc, _)) => {
            let mut plain = Vec::with_capacity(4 + payload.len());
            plain.extend_from_slice(&(mid as u16).to_be_bytes());
            plain.extend_from_slice(&(payload.len() as u16).to_be_bytes());
            plain.extend_from_slice(payload);
            let ct = enc.encrypt(&[], &plain);
            out.push(0x01);
            out.extend_from_slice(&(ct.len() as u16).to_be_bytes());
            out.extend_from_slice(&ct);
        }
    }
    io.write_all(&out).await?;
    io.flush().await
}

async fn read_srv_packet(
    io: &mut DuplexStream,
    ciphers: &mut Option<(TestCipher, TestCipher)>,
) -> std::io::Result<(u32, Vec<u8>)> {
    match ciphers {
        None => {
            let mut p = [0u8; 1];
            io.read_exact(&mut p).await?;
            if p[0] == 0x01 {
                let _ = io.write_all(&[0x00, 0x00, 0x00]).await;
                return Err(std::io::Error::other("noise client on plaintext"));
            }
            let len = read_varuint_io(io).await? as usize;
            let mid = read_varuint_io(io).await?;
            let mut buf = vec![0u8; len];
            io.read_exact(&mut buf).await?;
            Ok((mid, buf))
        }
        Some((_, dec)) => {
            let mut hdr = [0u8; 3];
            io.read_exact(&mut hdr).await?;
            let len = u16::from_be_bytes([hdr[1], hdr[2]]) as usize;
            let mut ct = vec![0u8; len];
            io.read_exact(&mut ct).await?;
            let pt = dec
                .decrypt(&[], &ct)
                .map_err(|()| std::io::Error::other("bad tag"))?;
            let mid = u32::from(u16::from_be_bytes([pt[0], pt[1]]));
            Ok((mid, pt[4..].to_vec()))
        }
    }
}

async fn read_varuint_io(io: &mut DuplexStream) -> std::io::Result<u32> {
    let mut res = 0u32;
    let mut shift = 0u32;
    loop {
        let mut b = [0u8; 1];
        io.read_exact(&mut b).await?;
        res |= u32::from(b[0] & 0x7F) << shift;
        if b[0] & 0x80 == 0 {
            return Ok(res);
        }
        shift += 7;
    }
}

fn echo_command_state(mid: u32, payload: &[u8]) -> Option<(u32, Vec<u8>)> {
    let mut d = proto::Decoder::new(payload);
    match mid {
        msg::SWITCH_COMMAND_REQUEST => {
            let (mut key, mut state, mut did) = (0u32, false, 0u32);
            while let Ok(Some((f, w))) = d.next_tag() {
                match (f, w) {
                    (1, 5) => key = d.read_fixed32().unwrap(),
                    (2, 0) => state = d.read_bool().unwrap(),
                    (3, 0) => did = d.read_u32().unwrap(),
                    _ => {
                        let _ = d.skip(w);
                    }
                }
            }
            let mut b = Vec::new();
            let mut e = Encoder::new(&mut b);
            e.fixed32_field(1, key);
            e.bool_field(2, state);
            e.u32_field(3, did);
            Some((msg::SWITCH_STATE_RESPONSE, b))
        }
        msg::NUMBER_COMMAND_REQUEST => {
            let (mut key, mut state, mut did) = (0u32, 0.0f32, 0u32);
            while let Ok(Some((f, w))) = d.next_tag() {
                match (f, w) {
                    (1, 5) => key = d.read_fixed32().unwrap(),
                    (2, 5) => state = d.read_f32().unwrap(),
                    (3, 0) => did = d.read_u32().unwrap(),
                    _ => {
                        let _ = d.skip(w);
                    }
                }
            }
            let mut b = Vec::new();
            let mut e = Encoder::new(&mut b);
            e.fixed32_field(1, key);
            e.f32_field(2, state);
            e.u32_field(4, did);
            Some((msg::NUMBER_STATE_RESPONSE, b))
        }
        msg::SELECT_COMMAND_REQUEST => {
            let (mut key, mut state, mut did) = (0u32, String::new(), 0u32);
            while let Ok(Some((f, w))) = d.next_tag() {
                match (f, w) {
                    (1, 5) => key = d.read_fixed32().unwrap(),
                    (2, 2) => state = d.read_string().unwrap(),
                    (3, 0) => did = d.read_u32().unwrap(),
                    _ => {
                        let _ = d.skip(w);
                    }
                }
            }
            let mut b = Vec::new();
            let mut e = Encoder::new(&mut b);
            e.fixed32_field(1, key);
            e.str_field(2, &state);
            e.u32_field(4, did);
            Some((msg::SELECT_STATE_RESPONSE, b))
        }
        msg::LIGHT_COMMAND_REQUEST => {
            let mut key = 0u32;
            let mut did = 0u32;
            let mut has_state = false;
            let mut state = false;
            let mut has_bri = false;
            let mut bri = 0.0f32;
            let mut has_rgb = false;
            let (mut r, mut g, mut bl) = (0.0f32, 0.0f32, 0.0f32);
            let mut has_white = false;
            let mut white = 0.0f32;
            let mut has_ct = false;
            let mut ct = 0.0f32;
            let mut has_effect = false;
            let mut effect = String::new();
            let mut has_cb = false;
            let mut cb = 0.0f32;
            let mut has_cm = false;
            let mut cm = 0u32;
            let mut has_cw = false;
            let mut cw = 0.0f32;
            let mut has_ww = false;
            let mut ww = 0.0f32;
            while let Ok(Some((f, w))) = d.next_tag() {
                match (f, w) {
                    (1, 5) => key = d.read_fixed32().unwrap(),
                    (2, 0) => has_state = d.read_bool().unwrap(),
                    (3, 0) => state = d.read_bool().unwrap(),
                    (4, 0) => has_bri = d.read_bool().unwrap(),
                    (5, 5) => bri = d.read_f32().unwrap(),
                    (6, 0) => has_rgb = d.read_bool().unwrap(),
                    (7, 5) => r = d.read_f32().unwrap(),
                    (8, 5) => g = d.read_f32().unwrap(),
                    (9, 5) => bl = d.read_f32().unwrap(),
                    (10, 0) => has_white = d.read_bool().unwrap(),
                    (11, 5) => white = d.read_f32().unwrap(),
                    (12, 0) => has_ct = d.read_bool().unwrap(),
                    (13, 5) => ct = d.read_f32().unwrap(),
                    (18, 0) => has_effect = d.read_bool().unwrap(),
                    (19, 2) => effect = d.read_string().unwrap(),
                    (20, 0) => has_cb = d.read_bool().unwrap(),
                    (21, 5) => cb = d.read_f32().unwrap(),
                    (22, 0) => has_cm = d.read_bool().unwrap(),
                    (23, 0) => cm = d.read_u32().unwrap(),
                    (24, 0) => has_cw = d.read_bool().unwrap(),
                    (25, 5) => cw = d.read_f32().unwrap(),
                    (26, 0) => has_ww = d.read_bool().unwrap(),
                    (27, 5) => ww = d.read_f32().unwrap(),
                    (28, 0) => did = d.read_u32().unwrap(),
                    _ => {
                        let _ = d.skip(w);
                    }
                }
            }
            let mut b = Vec::new();
            let mut e = Encoder::new(&mut b);
            e.fixed32_field(1, key);
            e.bool_field(2, if has_state { state } else { true });
            e.f32_field(3, if has_bri { bri } else { 1.0 });
            e.f32_field(4, if has_rgb { r } else { 1.0 });
            e.f32_field(5, if has_rgb { g } else { 1.0 });
            e.f32_field(6, if has_rgb { bl } else { 1.0 });
            e.f32_field(7, if has_white { white } else { 0.0 });
            e.f32_field(8, if has_ct { ct } else { 333.0 });
            e.str_field(9, if has_effect { &effect } else { "None" });
            e.f32_field(10, if has_cb { cb } else { 1.0 });
            e.u32_field(11, if has_cm { cm } else { 35 });
            e.f32_field(12, if has_cw { cw } else { 0.0 });
            e.f32_field(13, if has_ww { ww } else { 0.0 });
            e.u32_field(14, did);
            Some((msg::LIGHT_STATE_RESPONSE, b))
        }
        msg::COVER_COMMAND_REQUEST => {
            let (mut key, mut did) = (0u32, 0u32);
            let (mut has_pos, mut pos) = (false, 0.0f32);
            let (mut has_tilt, mut tilt) = (false, 0.0f32);
            while let Ok(Some((f, w))) = d.next_tag() {
                match (f, w) {
                    (1, 5) => key = d.read_fixed32().unwrap(),
                    (4, 0) => has_pos = d.read_bool().unwrap(),
                    (5, 5) => pos = d.read_f32().unwrap(),
                    (6, 0) => has_tilt = d.read_bool().unwrap(),
                    (7, 5) => tilt = d.read_f32().unwrap(),
                    (9, 0) => did = d.read_u32().unwrap(),
                    _ => {
                        let _ = d.skip(w);
                    }
                }
            }
            let mut b = Vec::new();
            let mut e = Encoder::new(&mut b);
            e.fixed32_field(1, key);
            e.f32_field(3, if has_pos { pos } else { 0.5 });
            e.f32_field(4, if has_tilt { tilt } else { 0.0 });
            e.u32_field(6, did);
            Some((msg::COVER_STATE_RESPONSE, b))
        }
        msg::FAN_COMMAND_REQUEST => {
            let (mut key, mut did) = (0u32, 0u32);
            let (mut has_state, mut state) = (false, false);
            let (mut has_speed, mut speed) = (false, 0u32);
            let (mut has_osc, mut osc) = (false, false);
            let (mut has_dir, mut dir) = (false, 0u32);
            let (mut has_sl, mut sl) = (false, 0i32);
            let (mut has_pm, mut pm) = (false, String::new());
            while let Ok(Some((f, w))) = d.next_tag() {
                match (f, w) {
                    (1, 5) => key = d.read_fixed32().unwrap(),
                    (2, 0) => has_state = d.read_bool().unwrap(),
                    (3, 0) => state = d.read_bool().unwrap(),
                    (4, 0) => has_speed = d.read_bool().unwrap(),
                    (5, 0) => speed = d.read_u32().unwrap(),
                    (6, 0) => has_osc = d.read_bool().unwrap(),
                    (7, 0) => osc = d.read_bool().unwrap(),
                    (8, 0) => has_dir = d.read_bool().unwrap(),
                    (9, 0) => dir = d.read_u32().unwrap(),
                    (10, 0) => has_sl = d.read_bool().unwrap(),
                    (11, 0) => sl = d.read_i32().unwrap(),
                    (12, 0) => has_pm = d.read_bool().unwrap(),
                    (13, 2) => pm = d.read_string().unwrap(),
                    (14, 0) => did = d.read_u32().unwrap(),
                    _ => {
                        let _ = d.skip(w);
                    }
                }
            }
            let mut b = Vec::new();
            let mut e = Encoder::new(&mut b);
            e.fixed32_field(1, key);
            e.bool_field(2, if has_state { state } else { true });
            e.bool_field(3, if has_osc { osc } else { false });
            e.u32_field(4, if has_speed { speed } else { 0 });
            e.u32_field(5, if has_dir { dir } else { 0 });
            e.i32_field(6, if has_sl { sl } else { 2 });
            if has_pm {
                e.str_field(7, &pm);
            }
            e.u32_field(8, did);
            Some((msg::FAN_STATE_RESPONSE, b))
        }
        msg::LOCK_COMMAND_REQUEST => {
            let (mut key, mut cmd, mut did) = (0u32, 0u32, 0u32);
            while let Ok(Some((f, w))) = d.next_tag() {
                match (f, w) {
                    (1, 5) => key = d.read_fixed32().unwrap(),
                    (2, 0) => cmd = d.read_u32().unwrap(),
                    (5, 0) => did = d.read_u32().unwrap(),
                    _ => {
                        let _ = d.skip(w);
                    }
                }
            }
            let lock_state = match cmd {
                0 => 2,
                1 => 1,
                2 => 7,
                _ => 0,
            };
            let mut b = Vec::new();
            let mut e = Encoder::new(&mut b);
            e.fixed32_field(1, key);
            e.u32_field(2, lock_state);
            e.u32_field(3, did);
            Some((msg::LOCK_STATE_RESPONSE, b))
        }
        _ => None,
    }
}

// --------------------------------------------------------------- protobuf fixture builders matching esphome.py

fn push_submsg(buf: &mut Vec<u8>, field: u32, inner: &[u8]) {
    let mut enc = Encoder::new(buf);
    enc.write_varint(u64::from((field << 3) | 2));
    enc.write_varint(inner.len() as u64);
    buf.extend_from_slice(inner);
}

fn plaintext_node() -> FakeNode {
    let mut subdev = Vec::new();
    {
        let mut e = Encoder::new(&mut subdev);
        e.u32_field(1, 101);
        e.str_field(2, "Desk Sub");
        e.u32_field(3, 1);
    }
    let mut area = Vec::new();
    {
        let mut e = Encoder::new(&mut area);
        e.u32_field(1, 1);
        e.str_field(2, "Study");
    }
    let mut dev = Vec::new();
    {
        let mut e = Encoder::new(&mut dev);
        e.str_field(2, "livingroom-node");
        e.str_field(3, "AA:BB:CC:DD:EE:01");
        e.str_field(4, "2026.5.0");
        e.str_field(5, "May 10 2026, 12:00:00");
        e.str_field(6, "esp32-s3-devkitc-1");
        e.u32_field(10, 80);
        e.str_field(12, "Espressif");
        e.str_field(13, "Living Room Node");
        e.str_field(16, "Living Room");
    }
    push_submsg(&mut dev, 20, &subdev);
    push_submsg(&mut dev, 21, &area);

    let enc_sensor = |oid, key, name, unit, dec: i32, dc, sc, lrt, cat, dis, did| {
        let mut b = Vec::new();
        let mut e = Encoder::new(&mut b);
        e.str_field(1, oid);
        e.fixed32_field(2, key);
        e.str_field(3, name);
        e.str_field(6, unit);
        e.u32_field(7, dec as u32);
        e.str_field(9, dc);
        e.u32_field(10, sc);
        e.u32_field(11, lrt);
        e.bool_field(12, dis);
        e.u32_field(13, cat);
        e.u32_field(14, did);
        (msg::LIST_ENTITIES_SENSOR_RESPONSE, b)
    };

    let mut entities = vec![
        enc_sensor(
            "temperature",
            1001,
            "Temperature",
            "°C",
            1,
            "temperature",
            1,
            0,
            0,
            false,
            0,
        ),
        enc_sensor(
            "total_energy",
            1002,
            "Total Energy",
            "kWh",
            2,
            "energy",
            1,
            2,
            0,
            false,
            0,
        ),
        enc_sensor(
            "wifi_signal",
            1003,
            "WiFi Signal",
            "dBm",
            0,
            "signal_strength",
            1,
            0,
            2,
            true,
            0,
        ),
        enc_sensor(
            "sub_humidity",
            1004,
            "Humidity",
            "%",
            0,
            "humidity",
            1,
            0,
            0,
            false,
            101,
        ),
    ];
    {
        let mut b = Vec::new();
        let mut e = Encoder::new(&mut b);
        e.str_field(1, "firmware_info");
        e.fixed32_field(2, 2001);
        e.str_field(3, "Firmware Info");
        e.str_field(5, "mdi:chip");
        e.u32_field(7, 2);
        entities.push((msg::LIST_ENTITIES_TEXT_SENSOR_RESPONSE, b));
    }
    {
        let mut b = Vec::new();
        let mut e = Encoder::new(&mut b);
        e.str_field(1, "last_boot");
        e.fixed32_field(2, 2002);
        e.str_field(3, "Last Boot");
        e.str_field(8, "timestamp");
        entities.push((msg::LIST_ENTITIES_TEXT_SENSOR_RESPONSE, b));
    }
    {
        let mut b = Vec::new();
        let mut e = Encoder::new(&mut b);
        e.str_field(1, "motion");
        e.fixed32_field(2, 3001);
        e.str_field(3, "Motion");
        e.str_field(5, "motion");
        entities.push((msg::LIST_ENTITIES_BINARY_SENSOR_RESPONSE, b));
    }
    {
        let mut b = Vec::new();
        let mut e = Encoder::new(&mut b);
        e.str_field(1, "status");
        e.fixed32_field(2, 3002);
        e.str_field(3, "Status");
        e.str_field(5, "connectivity");
        e.bool_field(6, true);
        e.u32_field(9, 2);
        entities.push((msg::LIST_ENTITIES_BINARY_SENSOR_RESPONSE, b));
    }
    {
        let mut b = Vec::new();
        let mut e = Encoder::new(&mut b);
        e.str_field(1, "relay");
        e.fixed32_field(2, 4001);
        e.str_field(3, "Relay");
        e.str_field(9, "outlet");
        entities.push((msg::LIST_ENTITIES_SWITCH_RESPONSE, b));
    }
    {
        let mut b = Vec::new();
        let mut e = Encoder::new(&mut b);
        e.str_field(1, "assumed_relay");
        e.fixed32_field(2, 4002);
        e.str_field(3, "Assumed Relay");
        e.bool_field(6, true);
        entities.push((msg::LIST_ENTITIES_SWITCH_RESPONSE, b));
    }
    {
        let mut b = Vec::new();
        let mut e = Encoder::new(&mut b);
        e.str_field(1, "restart");
        e.fixed32_field(2, 5001);
        e.str_field(3, "Restart");
        e.u32_field(7, 1);
        e.str_field(8, "restart");
        entities.push((msg::LIST_ENTITIES_BUTTON_RESPONSE, b));
    }
    {
        let mut b = Vec::new();
        let mut e = Encoder::new(&mut b);
        e.str_field(1, "brightness_limit");
        e.fixed32_field(2, 6001);
        e.str_field(3, "Brightness Limit");
        e.f32_field(6, 10.0);
        e.f32_field(7, 100.0);
        e.f32_field(8, 5.0);
        e.u32_field(10, 1);
        e.str_field(11, "%");
        e.u32_field(12, 2);
        entities.push((msg::LIST_ENTITIES_NUMBER_RESPONSE, b));
    }
    {
        let mut b = Vec::new();
        let mut e = Encoder::new(&mut b);
        e.str_field(1, "gain_ratio");
        e.fixed32_field(2, 6002);
        e.str_field(3, "Gain Ratio");
        e.f32_field(6, 0.0);
        e.f32_field(7, 0.7);
        e.f32_field(8, 0.1);
        e.u32_field(12, 1);
        entities.push((msg::LIST_ENTITIES_NUMBER_RESPONSE, b));
    }
    {
        let mut b = Vec::new();
        let mut e = Encoder::new(&mut b);
        e.str_field(1, "operating_mode");
        e.fixed32_field(2, 7001);
        e.str_field(3, "Operating Mode");
        e.str_field(6, "Auto");
        e.str_field(6, "Manual");
        e.str_field(6, "Sleep");
        e.u32_field(8, 1);
        entities.push((msg::LIST_ENTITIES_SELECT_RESPONSE, b));
    }
    {
        let mut b = Vec::new();
        let mut e = Encoder::new(&mut b);
        e.str_field(1, "ceiling_lamp");
        e.fixed32_field(2, 8001);
        e.str_field(3, "Ceiling Lamp");
        e.f32_field(9, 153.0);
        e.f32_field(10, 500.0);
        e.str_field(11, "None");
        e.str_field(11, "Pulse");
        e.str_field(11, "Rainbow");
        e.u32_field(12, 35);
        e.u32_field(12, 11);
        entities.push((msg::LIST_ENTITIES_LIGHT_RESPONSE, b));
    }
    {
        let mut b = Vec::new();
        let mut e = Encoder::new(&mut b);
        e.str_field(1, "porch_bulb");
        e.fixed32_field(2, 8002);
        e.str_field(3, "Porch Bulb");
        e.u32_field(12, 1);
        entities.push((msg::LIST_ENTITIES_LIGHT_RESPONSE, b));
    }
    {
        let mut b = Vec::new();
        let mut e = Encoder::new(&mut b);
        e.str_field(1, "living_blinds");
        e.fixed32_field(2, 10001);
        e.str_field(3, "Living Blinds");
        e.bool_field(6, true);
        e.bool_field(7, true);
        e.str_field(8, "blind");
        e.bool_field(12, true);
        entities.push((msg::LIST_ENTITIES_COVER_RESPONSE, b));
    }
    {
        let mut b = Vec::new();
        let mut e = Encoder::new(&mut b);
        e.str_field(1, "garage_door");
        e.fixed32_field(2, 10002);
        e.str_field(3, "Garage Door");
        e.bool_field(5, true);
        e.str_field(8, "garage");
        entities.push((msg::LIST_ENTITIES_COVER_RESPONSE, b));
    }
    {
        let mut b = Vec::new();
        let mut e = Encoder::new(&mut b);
        e.str_field(1, "ceiling_fan");
        e.fixed32_field(2, 11001);
        e.str_field(3, "Ceiling Fan");
        e.bool_field(5, true);
        e.bool_field(6, true);
        e.bool_field(7, true);
        e.i32_field(8, 3);
        e.str_field(12, "Auto");
        e.str_field(12, "Sleep");
        e.str_field(12, "Breeze");
        entities.push((msg::LIST_ENTITIES_FAN_RESPONSE, b));
    }
    {
        let mut b = Vec::new();
        let mut e = Encoder::new(&mut b);
        e.str_field(1, "exhaust_fan");
        e.fixed32_field(2, 11002);
        e.str_field(3, "Exhaust Fan");
        entities.push((msg::LIST_ENTITIES_FAN_RESPONSE, b));
    }
    {
        let mut b = Vec::new();
        let mut e = Encoder::new(&mut b);
        e.str_field(1, "front_door");
        e.fixed32_field(2, 12001);
        e.str_field(3, "Front Door");
        e.bool_field(9, true);
        e.bool_field(10, true);
        e.str_field(11, r"^\d{4}$");
        entities.push((msg::LIST_ENTITIES_LOCK_RESPONSE, b));
    }
    {
        let mut b = Vec::new();
        let mut e = Encoder::new(&mut b);
        e.str_field(1, "side_gate");
        e.fixed32_field(2, 12002);
        e.str_field(3, "Side Gate");
        e.bool_field(8, true);
        entities.push((msg::LIST_ENTITIES_LOCK_RESPONSE, b));
    }

    {
        let mut b = Vec::new();
        let mut e = Encoder::new(&mut b);
        e.str_field(1, "keypad");
        e.fixed32_field(2, 13001);
        e.str_field(3, "Keypad");
        e.str_field(8, "button");
        e.str_field(9, "press");
        e.str_field(9, "hold");
        e.u32_field(10, 101);
        entities.push((msg::LIST_ENTITIES_EVENT_RESPONSE, b));
    }

    let initial_states = vec![
        enc_sensor_state(1001, 21.3, false, 0),
        enc_sensor_state(1002, 14.25, false, 0),
        enc_sensor_state(1004, 52.0, false, 101),
        enc_text_state(2001, "2026.5.0-s3", false, 0),
        enc_text_state(2002, "2026-06-01T12:30:00.250000+01:00", false, 0),
        enc_bin_state(3001, true, false, 0),
        enc_bin_state(3002, true, false, 0),
        enc_switch_state(4001, false, 0),
        enc_switch_state(4002, true, 0),
        enc_number_state(6001, 75.0, false, 0),
        enc_number_state(6002, 0.3, false, 0),
        enc_select_state(7001, "Auto", false, 0),
        {
            let mut b = Vec::new();
            let mut e = Encoder::new(&mut b);
            e.fixed32_field(1, 8001);
            e.bool_field(2, true);
            e.f32_field(3, 0.5);
            e.f32_field(4, 1.0);
            e.f32_field(5, 0.5);
            e.f32_field(6, 0.0);
            e.str_field(9, "None");
            e.f32_field(10, 1.0);
            e.u32_field(11, 35);
            (msg::LIGHT_STATE_RESPONSE, b)
        },
        {
            let mut b = Vec::new();
            let mut e = Encoder::new(&mut b);
            e.fixed32_field(1, 8002);
            e.bool_field(2, false);
            e.u32_field(11, 1);
            (msg::LIGHT_STATE_RESPONSE, b)
        },
        enc_cover_state(10001, 0.5, 0.25, 0, 0),
        enc_cover_state(10002, 0.0, 0.0, 0, 0),
        enc_fan_state(11001, true, false, 0, 2, "", 0),
        enc_fan_state(11002, false, false, 0, 0, "", 0),
        enc_lock_state(12001, 1, 0),
        enc_lock_state(12002, 0, 0),
    ];

    FakeNode {
        device_info_pb: dev,
        name: "livingroom-node".into(),
        mac_no_colons: "aabbccddee01".into(),
        api_minor: 10,
        entities,
        initial_states,
        noise_psk: None,
        password: String::new(),
        commands: Arc::default(),
        sent: Arc::default(),
        replies: Arc::default(),
        relisted: Arc::default(),
        reject: Arc::default(),
        push_tx: Arc::default(),
        drop_txs: Arc::default(),
        connects: Arc::default(),
        subscribed: Arc::new(tokio::sync::Notify::new()),
    }
}

fn enc_sensor_state(key: u32, val: f32, missing: bool, did: u32) -> (u32, Vec<u8>) {
    let mut b = Vec::new();
    let mut e = Encoder::new(&mut b);
    e.fixed32_field(1, key);
    e.f32_field(2, val);
    e.bool_field(3, missing);
    e.u32_field(4, did);
    (msg::SENSOR_STATE_RESPONSE, b)
}

fn enc_text_state(key: u32, val: &str, missing: bool, did: u32) -> (u32, Vec<u8>) {
    let mut b = Vec::new();
    let mut e = Encoder::new(&mut b);
    e.fixed32_field(1, key);
    e.str_field(2, val);
    e.bool_field(3, missing);
    e.u32_field(4, did);
    (msg::TEXT_SENSOR_STATE_RESPONSE, b)
}

fn enc_bin_state(key: u32, val: bool, missing: bool, did: u32) -> (u32, Vec<u8>) {
    let mut b = Vec::new();
    let mut e = Encoder::new(&mut b);
    e.fixed32_field(1, key);
    e.bool_field(2, val);
    e.bool_field(3, missing);
    e.u32_field(4, did);
    (msg::BINARY_SENSOR_STATE_RESPONSE, b)
}

fn enc_switch_state(key: u32, val: bool, did: u32) -> (u32, Vec<u8>) {
    let mut b = Vec::new();
    let mut e = Encoder::new(&mut b);
    e.fixed32_field(1, key);
    e.bool_field(2, val);
    e.u32_field(3, did);
    (msg::SWITCH_STATE_RESPONSE, b)
}

fn enc_number_state(key: u32, val: f32, missing: bool, did: u32) -> (u32, Vec<u8>) {
    let mut b = Vec::new();
    let mut e = Encoder::new(&mut b);
    e.fixed32_field(1, key);
    e.f32_field(2, val);
    e.bool_field(3, missing);
    e.u32_field(4, did);
    (msg::NUMBER_STATE_RESPONSE, b)
}

fn enc_select_state(key: u32, val: &str, missing: bool, did: u32) -> (u32, Vec<u8>) {
    let mut b = Vec::new();
    let mut e = Encoder::new(&mut b);
    e.fixed32_field(1, key);
    e.str_field(2, val);
    e.bool_field(3, missing);
    e.u32_field(4, did);
    (msg::SELECT_STATE_RESPONSE, b)
}

fn enc_cover_state(key: u32, pos: f32, tilt: f32, op: u32, did: u32) -> (u32, Vec<u8>) {
    let mut b = Vec::new();
    let mut e = Encoder::new(&mut b);
    e.fixed32_field(1, key);
    e.f32_field(3, pos);
    e.f32_field(4, tilt);
    e.u32_field(5, op);
    e.u32_field(6, did);
    (msg::COVER_STATE_RESPONSE, b)
}

fn enc_fan_state(
    key: u32,
    state: bool,
    osc: bool,
    dir: u32,
    speed_level: i32,
    preset: &str,
    did: u32,
) -> (u32, Vec<u8>) {
    let mut b = Vec::new();
    let mut e = Encoder::new(&mut b);
    e.fixed32_field(1, key);
    e.bool_field(2, state);
    e.bool_field(3, osc);
    e.u32_field(5, dir);
    e.i32_field(6, speed_level);
    e.str_field(7, preset);
    e.u32_field(8, did);
    (msg::FAN_STATE_RESPONSE, b)
}

fn enc_lock_state(key: u32, state: u32, did: u32) -> (u32, Vec<u8>) {
    let mut b = Vec::new();
    let mut e = Encoder::new(&mut b);
    e.fixed32_field(1, key);
    e.u32_field(2, state);
    e.u32_field(3, did);
    (msg::LOCK_STATE_RESPONSE, b)
}

fn encrypted_node() -> FakeNode {
    let mut dev = Vec::new();
    {
        let mut e = Encoder::new(&mut dev);
        e.str_field(2, "kitchen-plug");
        e.str_field(3, "AA:BB:CC:DD:EE:02");
        e.str_field(4, "2026.5.0");
        e.str_field(6, "esp8266");
        e.str_field(8, "esphome.smart-plug");
        e.str_field(9, "1.2.0");
        e.str_field(13, "Kitchen Plug");
    }
    let mut power = Vec::new();
    {
        let mut e = Encoder::new(&mut power);
        e.str_field(1, "power");
        e.fixed32_field(2, 9001);
        e.str_field(3, "Power");
        e.str_field(6, "W");
        e.u32_field(7, 1);
        e.str_field(9, "power");
        e.u32_field(10, 1);
    }
    let mut plug = Vec::new();
    {
        let mut e = Encoder::new(&mut plug);
        e.str_field(1, "plug");
        e.fixed32_field(2, 9002);
        e.str_field(3, "Plug");
        e.str_field(9, "outlet");
    }
    FakeNode {
        device_info_pb: dev,
        name: "kitchen-plug".into(),
        mac_no_colons: "aabbccddee02".into(),
        api_minor: 10,
        entities: vec![
            (msg::LIST_ENTITIES_SENSOR_RESPONSE, power),
            (msg::LIST_ENTITIES_SWITCH_RESPONSE, plug),
        ],
        initial_states: vec![
            enc_sensor_state(9001, 42.5, false, 0),
            enc_switch_state(9002, true, 0),
        ],
        noise_psk: Some(noise::decode_psk(TEST_PSK).unwrap()),
        password: String::new(),
        commands: Arc::default(),
        sent: Arc::default(),
        replies: Arc::default(),
        relisted: Arc::default(),
        reject: Arc::default(),
        push_tx: Arc::default(),
        drop_txs: Arc::default(),
        connects: Arc::default(),
        subscribed: Arc::new(tokio::sync::Notify::new()),
    }
}

async fn yield_until(pred: impl Fn() -> bool) {
    for _ in 0..200 {
        if pred() {
            return;
        }
        tokio::task::yield_now().await;
    }
}

fn assert_states_match(hass: &Hass, expected: &Map<String, Value>, label: &str) {
    for (eid, exp) in expected {
        let got = hass
            .states()
            .get(&ha_core::EntityId::parse(eid).unwrap())
            .unwrap_or_else(|| panic!("{label}: missing state for {eid}"));
        let exp_state = exp["state"].as_str().unwrap();
        if exp_state == "<timestamp>" {
            assert!(
                got.state != "unknown" && got.state != "unavailable",
                "{label}: {eid} expected timestamp, got {}",
                got.state
            );
        } else {
            assert_eq!(got.state.as_str(), exp_state, "{label}: state for {eid}");
        }
        let exp_attrs = exp["attributes"].as_object().unwrap();
        let got_attrs = &got.attributes;
        assert_eq!(
            got_attrs, exp_attrs,
            "{label}: attributes mismatch for {eid}\n  got: {got_attrs:?}\n  exp: {exp_attrs:?}"
        );
    }
}

// --------------------------------------------------------------- HA 2026.6.1 vector tests

#[tokio::test]
async fn plaintext_device_matches_ha_vectors() {
    let vectors: Value = serde_json::from_str(DEVICE_VECTORS).unwrap();
    let v = &vectors["plaintext_device"];

    let hass = Hass::new();
    let registry = Registry::in_memory(&hass, Registries::default());
    let components = Components::new(&hass, registry.clone(), Profiles::default());
    let _ = (
        components.switches(),
        components.buttons(),
        components.lights(),
        components.numbers(),
        components.selects(),
        components.covers(),
        components.fans(),
        components.locks(),
    );

    let node = plaintext_node();
    let mut map = HashMap::new();
    map.insert(6053, node.clone());
    let dial = FakeNode::dialer(map);

    let entry = json!({
        "entry_id": "esp-plain-1",
        "domain": DOMAIN,
        "title": "Living Room Node",
        "unique_id": "aa:bb:cc:dd:ee:01",
        "version": 1,
        "minor_version": 1,
        "data": {
            "host": "127.0.0.1",
            "port": 6053,
            "password": "",
            "noise_psk": "",
            "device_name": "livingroom-node"
        },
        "options": {"allow_service_calls": false}
    })
    .as_object()
    .unwrap()
    .clone();

    let task = tokio::spawn(run(
        components.clone(),
        entry,
        None,
        dial,
        hass.setup_guard(),
        Status::none(),
    ));

    // Wait for initial states to land.
    let exp_initial = v["initial_states"].as_object().unwrap();
    yield_until(|| {
        exp_initial.keys().all(|eid| {
            hass.states()
                .get(&ha_core::EntityId::parse(eid).unwrap())
                .is_some()
        })
    })
    .await;

    // 1. Check device & entity registries match HA 2026.6.1.
    let snap = registry.snapshot();
    let exp_devs = v["registries"]["devices"].as_array().unwrap();
    assert_eq!(snap.devices.len(), exp_devs.len());
    for ed in exp_devs {
        let found = snap
            .devices
            .iter()
            .find(|d| d.name.as_deref() == ed["name"].as_str())
            .unwrap_or_else(|| panic!("missing device {}", ed["name"]));
        assert_eq!(found.manufacturer.as_deref(), ed["manufacturer"].as_str());
        assert_eq!(found.model.as_deref(), ed["model"].as_str());
        assert_eq!(found.sw_version.as_deref(), ed["sw_version"].as_str());
        assert_eq!(
            found.configuration_url.as_deref(),
            ed["configuration_url"].as_str()
        );
        assert_eq!(
            found.via_device_id.is_some(),
            ed["has_via_device"].as_bool().unwrap()
        );
        assert_eq!(found.area_id.as_deref(), ed["area_id"].as_str());
        assert_eq!(json!(found.connections), ed["connections"]);
        assert_eq!(json!(found.identifiers), ed["identifiers"]);
    }

    let exp_ents = v["registries"]["entities"].as_array().unwrap();
    assert_eq!(snap.entities.len(), exp_ents.len());
    for ee in exp_ents {
        let eid = ee["entity_id"].as_str().unwrap();
        let found = snap
            .entities
            .iter()
            .find(|e| e.entity_id == eid)
            .unwrap_or_else(|| panic!("missing entity row {eid}"));
        assert_eq!(
            found.unique_id.as_ref().and_then(Value::as_str),
            ee["unique_id"].as_str(),
            "unique_id for {eid}"
        );
        assert_eq!(found.original_name.as_deref(), ee["original_name"].as_str());
        assert_eq!(found.original_icon.as_deref(), ee["original_icon"].as_str());
        assert_eq!(
            found.original_device_class.as_deref(),
            ee["original_device_class"].as_str()
        );
        assert_eq!(
            found.entity_category.as_deref(),
            ee["entity_category"].as_str()
        );
        assert_eq!(
            found.unit_of_measurement.as_deref(),
            ee["unit_of_measurement"].as_str()
        );
        assert_eq!(found.disabled_by.as_deref(), ee["disabled_by"].as_str());
        assert_eq!(
            found.has_entity_name,
            ee["has_entity_name"].as_bool().unwrap()
        );
        if let Some(caps) = ee.get("capabilities") {
            assert_eq!(found.capabilities.as_ref().unwrap().value(), *caps);
        }
        assert_eq!(found.options.object(), *ee["options"].as_object().unwrap());
    }

    // 2. Check initial states.
    assert_states_match(&hass, exp_initial, "initial_states");

    // 3. Push updates (22.7, missing_state, NaN, binary off, text update).
    let (m, p) = enc_sensor_state(1001, 22.7, false, 0);
    node.push(m, p);
    let (m, p) = enc_sensor_state(1002, 0.0, true, 0);
    node.push(m, p);
    let (m, p) = enc_sensor_state(1004, f32::NAN, false, 101);
    node.push(m, p);
    let (m, p) = enc_bin_state(3001, false, false, 0);
    node.push(m, p);
    let (m, p) = enc_text_state(2001, "2026.5.1-s3", false, 0);
    node.push(m, p);
    let (m, p) = enc_text_state(2002, "not-a-timestamp", false, 0);
    node.push(m, p);
    {
        let mut b = Vec::new();
        let mut e = Encoder::new(&mut b);
        e.fixed32_field(1, 8001);
        e.bool_field(2, true);
        e.f32_field(3, 0.9);
        e.f32_field(4, 1.0);
        e.f32_field(5, 0.5);
        e.f32_field(6, 0.0);
        e.str_field(9, "None");
        e.f32_field(10, 1.0);
        e.u32_field(11, 35);
        node.push(msg::LIGHT_STATE_RESPONSE, b);
    }
    let (m, p) = enc_cover_state(10001, 0.0, 0.0, 2, 0);
    node.push(m, p);
    let (m, p) = enc_cover_state(10002, 1.0, 0.0, 1, 0);
    node.push(m, p);
    let (m, p) = enc_fan_state(11001, true, true, 1, 3, "Breeze", 0);
    node.push(m, p);
    let mut b = Vec::new();
    let mut e = Encoder::new(&mut b);
    e.fixed32_field(1, 13001);
    e.str_field(2, "hold");
    e.u32_field(3, 101);
    node.push(msg::EVENT_RESPONSE, b);
    let (m, p) = enc_lock_state(12001, 3, 0);
    node.push(m, p);
    let (m, p) = enc_lock_state(12002, 4, 0);
    node.push(m, p);

    let exp_after = v["after_updates"].as_object().unwrap();
    yield_until(|| {
        hass.states()
            .get(&ha_core::EntityId::parse("lock.living_room_living_room_node_side_gate").unwrap())
            .is_some_and(|s| s.state == "locking")
    })
    .await;
    assert_states_match(&hass, exp_after, "after_updates");

    // 4. Replay every service call and compare command msg_id + resulting state!
    for step in v["service_results"].as_array().unwrap() {
        node.commands.lock().clear();
        let domain = step["call"]["domain"].as_str().unwrap();
        let service = step["call"]["service"].as_str().unwrap();
        let data = step["call"]["data"].as_object().unwrap().clone();
        let eid = step["call"]["data"]["entity_id"].as_str().unwrap();
        let exp_cmds = step["commands"].as_array().unwrap();
        let exp_st = &step["entity_state"];

        hass.call_service(domain, service, data, None, false, None)
            .await
            .unwrap_or_else(|e| panic!("service {domain}.{service} on {eid} failed: {e:?}"));

        yield_until(|| !node.commands.lock().is_empty()).await;
        let cmds = node.commands.lock().clone();
        assert_eq!(
            cmds.len(),
            exp_cmds.len(),
            "command count for {domain}.{service}"
        );
        assert_eq!(
            cmds[0].0,
            exp_cmds[0]["msg_id"].as_u64().unwrap() as u32,
            "msg_id for {domain}.{service}"
        );
        assert_command_fields_match(
            cmds[0].0,
            &cmds[0].1,
            &exp_cmds[0]["fields"],
            &format!("{domain}.{service}({eid})"),
        );

        let exp_state_str = exp_st["state"].as_str().unwrap();
        let exp_attrs = exp_st["attributes"].as_object().unwrap();
        yield_until(|| {
            hass.states()
                .get(&ha_core::EntityId::parse(eid).unwrap())
                .is_some_and(|s| {
                    let st_ok = if exp_state_str == "<timestamp>" {
                        s.state != "unknown" && s.state != "unavailable"
                    } else {
                        s.state == exp_state_str
                    };
                    st_ok && &s.attributes == exp_attrs
                })
        })
        .await;
        let mut single = Map::new();
        single.insert(eid.to_owned(), exp_st.clone());
        assert_states_match(&hass, &single, &format!("{domain}.{service}({eid})"));
    }

    // 5. Disconnect -> unavailable (except status binary sensor = off!).
    node.reject.store(true, Ordering::Release);
    node.drop_active();
    yield_until(|| {
        hass.states()
            .get(
                &ha_core::EntityId::parse("binary_sensor.living_room_living_room_node_status")
                    .unwrap(),
            )
            .is_some_and(|s| s.state == "off")
    })
    .await;
    assert_states_match(
        &hass,
        v["after_disconnect"].as_object().unwrap(),
        "after_disconnect",
    );

    // 6. Abort task (entry removal) -> entities removed from components & states cleared.
    task.abort();
    let _ = task.await;
    assert!(
        hass.states()
            .get(&ha_core::EntityId::parse("switch.living_room_living_room_node_relay").unwrap())
            .is_none()
    );
}

#[tokio::test]
async fn noise_encrypted_device_matches_ha_vectors() {
    let vectors: Value = serde_json::from_str(DEVICE_VECTORS).unwrap();
    let v = &vectors["noise_encrypted"];

    let hass = Hass::new();
    let registry = Registry::in_memory(&hass, Registries::default());
    let components = Components::new(&hass, registry.clone(), Profiles::default());
    let _ = components.switches();

    let node = encrypted_node();
    let mut map = HashMap::new();
    map.insert(6053, node.clone());
    let dial = FakeNode::dialer(map);

    let entry = json!({
        "entry_id": "esp-enc-1",
        "domain": DOMAIN,
        "title": "Kitchen Plug",
        "unique_id": "aa:bb:cc:dd:ee:02",
        "version": 1,
        "minor_version": 1,
        "data": {
            "host": "127.0.0.1",
            "port": 6053,
            "password": "",
            "noise_psk": TEST_PSK,
            "device_name": "kitchen-plug"
        },
        "options": {"allow_service_calls": false}
    })
    .as_object()
    .unwrap()
    .clone();

    let task = tokio::spawn(run(
        components.clone(),
        entry,
        None,
        dial,
        hass.setup_guard(),
        Status::none(),
    ));

    let exp_initial = v["initial_states"].as_object().unwrap();
    yield_until(|| {
        exp_initial.keys().all(|eid| {
            hass.states()
                .get(&ha_core::EntityId::parse(eid).unwrap())
                .is_some()
        })
    })
    .await;

    // Check project_name -> manufacturer/model/sw_version
    let snap = registry.snapshot();
    assert_eq!(snap.devices.len(), 1);
    assert_eq!(snap.devices[0].manufacturer.as_deref(), Some("esphome"));
    assert_eq!(snap.devices[0].model.as_deref(), Some("smart-plug"));
    assert_eq!(
        snap.devices[0].sw_version.as_deref(),
        Some("1.2.0 (ESPHome 2026.5.0)")
    );

    assert_states_match(&hass, exp_initial, "noise_initial");

    // Turn off switch over encrypted channel
    let mut call_data = Map::new();
    call_data.insert("entity_id".into(), json!("switch.kitchen_plug_plug"));
    hass.call_service("switch", "turn_off", call_data, None, false, None)
        .await
        .unwrap();

    yield_until(|| {
        hass.states()
            .get(&ha_core::EntityId::parse("switch.kitchen_plug_plug").unwrap())
            .is_some_and(|s| s.state == "off")
    })
    .await;
    assert_states_match(
        &hass,
        v["after_off"].as_object().unwrap(),
        "noise_after_off",
    );

    task.abort();
    let _ = task.await;
}

fn listing(entities: Vec<proto::EntityInfo>) -> super::client::Listing {
    super::client::Listing {
        entities,
        services: Vec::new(),
    }
}

fn minimal_node(
    name: &str,
    friendly: &str,
    mac: &str,
    uses_pw: bool,
    psk: Option<[u8; 32]>,
    password: &str,
) -> FakeNode {
    let mut dev = Vec::new();
    {
        let mut e = Encoder::new(&mut dev);
        e.bool_field(1, uses_pw);
        e.str_field(2, name);
        e.str_field(3, mac);
        e.str_field(4, "2026.5.0");
        e.str_field(6, "esp32");
        e.str_field(13, friendly);
    }
    FakeNode {
        device_info_pb: dev,
        name: name.to_owned(),
        mac_no_colons: mac.replace(':', "").to_lowercase(),
        api_minor: 10,
        entities: Vec::new(),
        initial_states: Vec::new(),
        noise_psk: psk,
        password: password.to_owned(),
        commands: Arc::default(),
        sent: Arc::default(),
        replies: Arc::default(),
        relisted: Arc::default(),
        reject: Arc::default(),
        push_tx: Arc::default(),
        drop_txs: Arc::default(),
        connects: Arc::default(),
        subscribed: Arc::new(tokio::sync::Notify::new()),
    }
}

#[tokio::test]
async fn config_flow_matches_ha_vectors() {
    let vectors: Value = serde_json::from_str(FLOW_VECTORS).unwrap();

    let mut nodes = HashMap::new();
    nodes.insert(
        6051,
        minimal_node(
            "plain-node",
            "Plain Node",
            "AA:BB:CC:DD:EE:11",
            false,
            None,
            "",
        ),
    );
    nodes.insert(
        6052,
        minimal_node(
            "enc-node",
            "Encrypted Node",
            "AA:BB:CC:DD:EE:12",
            false,
            Some(noise::decode_psk(TEST_PSK).unwrap()),
            "",
        ),
    );
    nodes.insert(
        6053,
        minimal_node(
            "pw-node",
            "Password Node",
            "AA:BB:CC:DD:EE:13",
            true,
            None,
            "secret-password",
        ),
    );
    let dial = FakeNode::dialer(nodes);

    let hass = Hass::new();
    let registry = Registry::in_memory(&hass, Registries::default());
    let components = Components::new(&hass, registry, Profiles::default());
    let entries = ConfigEntries::in_memory(&hass, Vec::new());
    let endpoints = Endpoints {
        esphome: dial,
        ..Endpoints::default()
    };
    let flows = Manager::new(&hass, entries, components, endpoints, Vec::new(), None).unwrap();

    // 1. Plaintext + duplicate
    let v_plain = vectors["plaintext_and_duplicate"].as_array().unwrap();
    let r0 = flows.init(DOMAIN, crate::flow::SOURCE_USER).await.unwrap();
    let fid = match &r0 {
        FlowResult::Form {
            flow_id,
            step_id,
            schema,
            errors,
            ..
        } => {
            assert_eq!(step_id, v_plain[0]["step_id"].as_str().unwrap());
            assert_eq!(
                crate::flow::schema_json(schema.as_deref()),
                v_plain[0]["data_schema"]
            );
            assert!(errors.as_ref().is_some_and(Vec::is_empty));
            flow_id.clone()
        }
        other => panic!("expected form, got {other:?}"),
    };
    let r1 = flows
        .configure(
            &fid,
            Some(vec![
                ("host".into(), json!("127.0.0.1")),
                ("port".into(), json!(6051)),
            ]),
        )
        .await
        .unwrap();
    match r1 {
        FlowResult::CreateEntry {
            title,
            version,
            minor_version,
            entry,
            ..
        } => {
            assert_eq!(title, v_plain[1]["title"].as_str().unwrap());
            assert_eq!(version as u64, v_plain[1]["version"].as_u64().unwrap());
            assert_eq!(
                minor_version as u64,
                v_plain[1]["minor_version"].as_u64().unwrap()
            );
            assert_eq!(entry["unique_id"], v_plain[1]["unique_id"]);
            assert_eq!(entry["options"], v_plain[1]["options"]);
            assert_eq!(entry["data"]["host"], "127.0.0.1");
            assert_eq!(entry["data"]["port"], 6051);
            assert_eq!(entry["data"]["device_name"], "plain-node");
        }
        other => panic!("expected create_entry, got {other:?}"),
    }
    let dup0 = flows.init(DOMAIN, crate::flow::SOURCE_USER).await.unwrap();
    let FlowResult::Form {
        flow_id: dup_id, ..
    } = dup0
    else {
        panic!("expected form");
    };
    let dup1 = flows
        .configure(
            &dup_id,
            Some(vec![
                ("host".into(), json!("127.0.0.1")),
                ("port".into(), json!(6051)),
            ]),
        )
        .await
        .unwrap();
    match dup1 {
        FlowResult::Abort {
            reason,
            description_placeholders,
            ..
        } => {
            assert_eq!(reason, v_plain[2]["reason"].as_str().unwrap());
            assert_eq!(
                Value::Object(description_placeholders.unwrap()),
                v_plain[2]["description_placeholders"]
            );
        }
        other => panic!("expected abort, got {other:?}"),
    }

    // 2. Encrypted: bad PSK -> good PSK
    let v_enc = vectors["encrypted_bad_then_good_psk"].as_array().unwrap();
    let FlowResult::Form { flow_id: efid, .. } =
        flows.init(DOMAIN, crate::flow::SOURCE_USER).await.unwrap()
    else {
        panic!("expected form");
    };
    let e1 = flows
        .configure(
            &efid,
            Some(vec![
                ("host".into(), json!("127.0.0.1")),
                ("port".into(), json!(6052)),
            ]),
        )
        .await
        .unwrap();
    match e1 {
        FlowResult::Form {
            step_id,
            schema,
            description_placeholders,
            ..
        } => {
            assert_eq!(step_id, v_enc[0]["step_id"].as_str().unwrap());
            assert_eq!(
                crate::flow::schema_json(schema.as_deref()),
                v_enc[0]["data_schema"]
            );
            assert_eq!(
                Value::Object(description_placeholders.unwrap()),
                v_enc[0]["description_placeholders"]
            );
        }
        other => panic!("expected encryption_key form, got {other:?}"),
    }
    let bad_psk = "VVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVU=";
    let e2 = flows
        .configure(&efid, Some(vec![("noise_psk".into(), json!(bad_psk))]))
        .await
        .unwrap();
    match e2 {
        FlowResult::Form {
            step_id,
            errors,
            description_placeholders,
            ..
        } => {
            assert_eq!(step_id, "encryption_key");
            assert_eq!(errors.unwrap()[0].1, "invalid_psk");
            assert_eq!(
                Value::Object(description_placeholders.unwrap()),
                v_enc[1]["description_placeholders"]
            );
        }
        other => panic!("expected invalid_psk form, got {other:?}"),
    }
    let e3 = flows
        .configure(&efid, Some(vec![("noise_psk".into(), json!(TEST_PSK))]))
        .await
        .unwrap();
    match e3 {
        FlowResult::CreateEntry { title, entry, .. } => {
            assert_eq!(title, v_enc[2]["title"].as_str().unwrap());
            assert_eq!(entry["unique_id"], v_enc[2]["unique_id"]);
            assert_eq!(entry["data"]["noise_psk"], TEST_PSK);
        }
        other => panic!("expected create_entry, got {other:?}"),
    }

    // 3. Password auth: wrong -> right
    let v_pw = vectors["password_auth"].as_array().unwrap();
    let FlowResult::Form { flow_id: pfid, .. } =
        flows.init(DOMAIN, crate::flow::SOURCE_USER).await.unwrap()
    else {
        panic!("expected form");
    };
    let p1 = flows
        .configure(
            &pfid,
            Some(vec![
                ("host".into(), json!("127.0.0.1")),
                ("port".into(), json!(6053)),
            ]),
        )
        .await
        .unwrap();
    match p1 {
        FlowResult::Form {
            step_id,
            description_placeholders,
            ..
        } => {
            assert_eq!(step_id, v_pw[0]["step_id"].as_str().unwrap());
            assert_eq!(
                Value::Object(description_placeholders.unwrap()),
                v_pw[0]["description_placeholders"]
            );
        }
        other => panic!("expected authenticate form, got {other:?}"),
    }
    let p2 = flows
        .configure(&pfid, Some(vec![("password".into(), json!("wrong"))]))
        .await
        .unwrap();
    match p2 {
        FlowResult::Form {
            step_id, errors, ..
        } => {
            assert_eq!(step_id, "authenticate");
            assert_eq!(errors.unwrap()[0].1, "invalid_auth");
        }
        other => panic!("expected invalid_auth form, got {other:?}"),
    }
    let p3 = flows
        .configure(
            &pfid,
            Some(vec![("password".into(), json!("secret-password"))]),
        )
        .await
        .unwrap();
    match p3 {
        FlowResult::CreateEntry { title, entry, .. } => {
            assert_eq!(title, v_pw[2]["title"].as_str().unwrap());
            assert_eq!(entry["unique_id"], v_pw[2]["unique_id"]);
            assert_eq!(entry["data"]["password"], "secret-password");
        }
        other => panic!("expected create_entry, got {other:?}"),
    }

    // 4. Connection error
    let v_err = vectors["connection_error"].as_array().unwrap();
    let FlowResult::Form { flow_id: cfid, .. } =
        flows.init(DOMAIN, crate::flow::SOURCE_USER).await.unwrap()
    else {
        panic!("expected form");
    };
    let c1 = flows
        .configure(
            &cfid,
            Some(vec![
                ("host".into(), json!("127.0.0.1")),
                ("port".into(), json!(6099)),
            ]),
        )
        .await
        .unwrap();
    match c1 {
        FlowResult::Form {
            step_id,
            schema,
            errors,
            ..
        } => {
            assert_eq!(step_id, v_err[0]["step_id"].as_str().unwrap());
            assert_eq!(errors.unwrap()[0].1, "connection_error");
            let s = crate::flow::schema_json(schema.as_deref());
            assert_eq!(s[0]["default"], "127.0.0.1");
            assert_eq!(s[1]["default"], 6099);
        }
        other => panic!("expected connection_error form, got {other:?}"),
    }
    assert_eq!(config_flow::HANDLER.domain, DOMAIN);
}

// --------------------------------------------------------------- simulated-clock protocol tests

#[test]
fn reconnect_delay_matches_aioesphomeapi() {
    assert_eq!(reconnect_delay(1), Duration::from_secs(2));
    assert_eq!(reconnect_delay(2), Duration::from_secs(3));
    assert_eq!(reconnect_delay(3), Duration::from_secs(6));
    assert_eq!(reconnect_delay(4), Duration::from_secs(10));
    assert_eq!(reconnect_delay(5), Duration::from_secs(19));
    assert_eq!(reconnect_delay(6), Duration::from_secs(34));
    assert_eq!(reconnect_delay(7), Duration::from_secs(60));
    assert_eq!(reconnect_delay(100), Duration::from_secs(60));
}

#[tokio::test(start_paused = true)]
async fn keepalive_pong_timeout_and_expected_disconnect_cooldown() {
    let clock = SimulatedClock::new(jiff::Timestamp::from_second(1_778_000_000).unwrap());
    let hass = Hass::with_clock(clock.clock());
    let registry = Registry::in_memory(&hass, Registries::default());
    let components = Components::new(&hass, registry, Profiles::default());

    let ping_count = Arc::new(AtomicU32::new(0));
    let get_time_epoch = Arc::new(Mutex::new(None::<u32>));
    let connects = Arc::new(AtomicU32::new(0));
    let ping_count_c = ping_count.clone();
    let get_time_c = get_time_epoch.clone();
    let connects_c = connects.clone();

    // Custom scripted server:
    // Conn 1: answers Ping #1, sends GetTimeRequest, then goes silent on Ping #2 -> pong timeout at 90s!
    // Conn 2: sends DisconnectRequest -> expects DisconnectResponse + 5s cooldown before Conn 3!
    let dial: Dial = Arc::new(move |_host, _port| {
        let n = connects_c.fetch_add(1, Ordering::AcqRel) + 1;
        let pc = ping_count_c.clone();
        let gt = get_time_c.clone();
        Box::pin(async move {
            let (client_io, mut srv) = tokio::io::duplex(16 * 1024);
            tokio::spawn(async move {
                let mut ciphers = None;
                let mut dev = Vec::new();
                {
                    let mut e = Encoder::new(&mut dev);
                    e.str_field(2, "clock-node");
                    e.str_field(3, "AA:BB:CC:DD:EE:99");
                    e.str_field(4, "2026.5.0");
                    e.bool_field(7, true); // deep sleep
                }
                let mut local_pings = 0u32;
                while let Ok((mid, payload)) = read_srv_packet(&mut srv, &mut ciphers).await {
                    match mid {
                        msg::HELLO_REQUEST => {
                            let mut b = Vec::new();
                            let mut e = Encoder::new(&mut b);
                            e.u32_field(1, 1);
                            e.u32_field(2, 10);
                            e.str_field(4, "clock-node");
                            let _ =
                                write_srv_packet(&mut srv, &mut ciphers, msg::HELLO_RESPONSE, &b)
                                    .await;
                        }
                        // The third connection drops during the wake-up listing.
                        msg::DEVICE_INFO_REQUEST if n == 3 => break,
                        msg::DEVICE_INFO_REQUEST => {
                            let _ = write_srv_packet(
                                &mut srv,
                                &mut ciphers,
                                msg::DEVICE_INFO_RESPONSE,
                                &dev,
                            )
                            .await;
                        }
                        msg::LIST_ENTITIES_REQUEST => {
                            let mut button = Vec::new();
                            let mut e = Encoder::new(&mut button);
                            e.str_field(1, "restart");
                            e.fixed32_field(2, 1);
                            e.str_field(3, "Restart");
                            write_srv_packet(
                                &mut srv,
                                &mut ciphers,
                                msg::LIST_ENTITIES_BUTTON_RESPONSE,
                                &button,
                            )
                            .await
                            .unwrap();
                            let _ = write_srv_packet(
                                &mut srv,
                                &mut ciphers,
                                msg::LIST_ENTITIES_DONE_RESPONSE,
                                &[],
                            )
                            .await;
                        }
                        msg::SUBSCRIBE_STATES_REQUEST => {
                            if n == 1 {
                                let _ = write_srv_packet(
                                    &mut srv,
                                    &mut ciphers,
                                    msg::GET_TIME_REQUEST,
                                    &[],
                                )
                                .await;
                            } else if n == 2 {
                                let _ = write_srv_packet(
                                    &mut srv,
                                    &mut ciphers,
                                    msg::DISCONNECT_REQUEST,
                                    &[],
                                )
                                .await;
                            }
                        }
                        msg::GET_TIME_RESPONSE => {
                            let mut d = proto::Decoder::new(&payload);
                            while let Ok(Some((f, w))) = d.next_tag() {
                                if (f, w) == (1, 5) {
                                    *gt.lock() = Some(d.read_fixed32().unwrap());
                                } else {
                                    let _ = d.skip(w);
                                }
                            }
                        }
                        msg::PING_REQUEST => {
                            local_pings += 1;
                            pc.fetch_add(1, Ordering::AcqRel);
                            // On conn 1, answer only the first ping so the second triggers 90s pong timeout.
                            if local_pings == 1 {
                                let _ = write_srv_packet(
                                    &mut srv,
                                    &mut ciphers,
                                    msg::PING_RESPONSE,
                                    &[],
                                )
                                .await;
                            }
                        }
                        msg::DISCONNECT_RESPONSE => break,
                        _ => {}
                    }
                }
            });
            Ok(Box::new(client_io) as BoxStream)
        })
    });

    let entry = json!({
        "entry_id": "esp-clock",
        "domain": DOMAIN,
        "title": "Clock Node",
        "unique_id": "aa:bb:cc:dd:ee:99",
        "version": 1,
        "minor_version": 1,
        "data": {"host": "127.0.0.1", "port": 6053, "password": "", "noise_psk": ""}
    })
    .as_object()
    .unwrap()
    .clone();

    let task = tokio::spawn(run(
        components,
        entry,
        None,
        dial,
        hass.setup_guard(),
        Status::none(),
    ));

    // Conn 1 established + GetTimeRequest answered with simulated clock!
    tokio::time::advance(Duration::from_millis(50)).await;
    assert_eq!(connects.load(Ordering::Acquire), 1);
    assert_eq!(*get_time_epoch.lock(), Some(1_778_000_000));

    // Advance past first keepalive (20s -> GetTimeRequest cleared pending ping, next 20s sends ping #1).
    tokio::time::advance(KEEP_ALIVE_INTERVAL + Duration::from_millis(50)).await;
    tokio::task::yield_now().await;
    tokio::time::advance(KEEP_ALIVE_INTERVAL + Duration::from_millis(50)).await;
    tokio::task::yield_now().await;
    assert!(ping_count.load(Ordering::Acquire) >= 1);
    assert_eq!(connects.load(Ordering::Acquire), 1);

    // Advance through ping #2 (20s after ping #1's pong cleared pending ping, then +20s sends ping #2)
    // and then 90s pong timeout -> reconnects as Conn 2 (which sends DisconnectRequest).
    tokio::time::advance(KEEP_ALIVE_INTERVAL + Duration::from_millis(50)).await;
    tokio::task::yield_now().await;
    tokio::time::advance(KEEP_ALIVE_INTERVAL + Duration::from_millis(50)).await;
    tokio::task::yield_now().await;
    assert!(ping_count.load(Ordering::Acquire) >= 2);
    tokio::time::advance(KEEP_ALIVE_TIMEOUT + Duration::from_secs(1)).await;
    tokio::task::yield_now().await;
    assert_eq!(connects.load(Ordering::Acquire), 2);

    // Conn 2 was an expected disconnect -> must wait 5s cooldown before Conn 3!
    tokio::time::advance(Duration::from_secs(3)).await;
    tokio::task::yield_now().await;
    assert_eq!(connects.load(Ordering::Acquire), 2);

    let button = ha_core::EntityId::parse("button.clock_node_restart").unwrap();
    let state = || hass.states().get(&button).unwrap();
    assert_eq!(state().state.as_str(), "unknown");
    tokio::time::advance(EXPECTED_DISCONNECT_COOLDOWN).await;
    tokio::task::yield_now().await;
    assert_eq!(connects.load(Ordering::Acquire), 3);
    assert_eq!(state().state.as_str(), "unavailable");

    task.abort();
    let _ = task.await;
}

#[tokio::test]
async fn noise_error_classifications() {
    // 1. Malformed PSK
    assert!(matches!(
        noise::decode_psk("not-valid-base64!!!"),
        Err(noise::NoiseError::MalformedPsk)
    ));
    assert!(matches!(
        noise::decode_psk("AAAA"),
        Err(noise::NoiseError::MalformedPsk)
    ));

    // 2. Plaintext client connecting to Noise server -> RequiresEncryption
    let mut map = HashMap::new();
    map.insert(6053, encrypted_node());
    let dial = FakeNode::dialer(map);
    let params = super::client::ConnectParams {
        host: "127.0.0.1",
        port: 6053,
        password: None,
        noise_psk: None,
        expected_name: None,
        expected_mac: None,
    };
    let err = super::client::Session::connect(&dial, &params, false)
        .await
        .err()
        .expect("should require encryption");
    assert!(matches!(
        err,
        super::client::ApiError::Frame(FrameError::RequiresEncryption)
    ));

    // 3. Noise client connecting to Plaintext server -> EncryptionPlaintext
    let mut map2 = HashMap::new();
    map2.insert(6053, plaintext_node());
    let dial2 = FakeNode::dialer(map2);
    let params2 = super::client::ConnectParams {
        host: "127.0.0.1",
        port: 6053,
        password: None,
        noise_psk: Some(TEST_PSK),
        expected_name: None,
        expected_mac: None,
    };
    let err2 = super::client::Session::connect(&dial2, &params2, false)
        .await
        .err()
        .expect("should detect plaintext");
    assert!(matches!(
        err2,
        super::client::ApiError::Frame(FrameError::EncryptionPlaintext)
    ));
}

#[tokio::test]
async fn framed_read_packet_is_cancel_safe() {
    use super::frame::Framed;

    // 1. Plaintext: drip 1 byte at a time while cancelling read_packet via select!
    let (client_io, mut server_io) = tokio::io::duplex(256);
    let mut framed = Framed::plaintext(client_io);

    let mut wire = Vec::new();
    wire.push(0x00);
    proto::push_varuint(&mut wire, 5);
    proto::push_varuint(&mut wire, msg::SENSOR_STATE_RESPONSE);
    wire.extend_from_slice(b"hello");

    let (step_tx, mut step_rx) = mpsc::channel::<()>(16);
    tokio::spawn(async move {
        for &b in &wire {
            server_io.write_all(&[b]).await.unwrap();
            let _ = step_tx.send(()).await;
            tokio::task::yield_now().await;
        }
    });

    let mut out = Vec::new();
    let mut cancelled = 0usize;
    let mid = loop {
        tokio::select! {
            biased;
            Some(()) = step_rx.recv() => {
                // Cancel in-flight read_packet repeatedly after partial bytes arrive.
                cancelled += 1;
            }
            res = framed.read_packet(&mut out) => break res.unwrap(),
        }
    };
    assert!(
        cancelled > 0,
        "expected at least one cancellation mid-frame"
    );
    assert_eq!(mid, msg::SENSOR_STATE_RESPONSE);
    assert_eq!(out, b"hello");

    // 2. Noise: drip encrypted frame 1 byte at a time while cancelling read_packet.
    let psk_bytes = noise::decode_psk(TEST_PSK).unwrap();
    let (client_io, mut server_io) = tokio::io::duplex(1024);
    let (step_tx, mut step_rx) = mpsc::channel::<()>(64);
    let srv_task = tokio::spawn(async move {
        let mut hello = [0u8; 3];
        server_io.read_exact(&mut hello).await.unwrap();
        let sh = b"\x01cs-node\x00aabbccddeeff\x00";
        let mut hdr = vec![0x01];
        hdr.extend_from_slice(&(sh.len() as u16).to_be_bytes());
        hdr.extend_from_slice(sh);
        server_io.write_all(&hdr).await.unwrap();

        let mut fh = [0u8; 3];
        server_io.read_exact(&mut fh).await.unwrap();
        let flen = u16::from_be_bytes([fh[1], fh[2]]) as usize;
        let mut hs = vec![0u8; flen];
        server_io.read_exact(&mut hs).await.unwrap();
        let (msg2, mut enc, _dec) = noise_responder_handshake(psk_bytes, &hs[1..]).unwrap();
        let mut out_hs = vec![0x01];
        out_hs.extend_from_slice(&((msg2.len() + 1) as u16).to_be_bytes());
        out_hs.push(0x00);
        out_hs.extend_from_slice(&msg2);
        server_io.write_all(&out_hs).await.unwrap();

        let payload = b"noise-ok";
        let mut pt = Vec::new();
        pt.extend_from_slice(&(msg::TEXT_SENSOR_STATE_RESPONSE as u16).to_be_bytes());
        pt.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        pt.extend_from_slice(payload);
        let ct = enc.encrypt(&[], &pt);
        let mut frame = vec![0x01];
        frame.extend_from_slice(&(ct.len() as u16).to_be_bytes());
        frame.extend_from_slice(&ct);
        for &b in &frame {
            server_io.write_all(&[b]).await.unwrap();
            let _ = step_tx.send(()).await;
            tokio::task::yield_now().await;
        }
    });

    let (mut framed, _) = Framed::connect_noise(client_io, TEST_PSK, None, None)
        .await
        .unwrap();
    let mut out = Vec::new();
    let mut cancelled = 0usize;
    let mid = loop {
        tokio::select! {
            biased;
            Some(()) = step_rx.recv() => {
                cancelled += 1;
            }
            res = framed.read_packet(&mut out) => break res.unwrap(),
        }
    };
    srv_task.await.unwrap();
    assert!(cancelled > 0);
    assert_eq!(mid, msg::TEXT_SENSOR_STATE_RESPONSE);
    assert_eq!(out, b"noise-ok");
}

#[tokio::test]
async fn light_nan_mired_bounds_do_not_panic() {
    let mut dev = Vec::new();
    {
        let mut e = Encoder::new(&mut dev);
        e.str_field(2, "nan-node");
        e.str_field(3, "AA:BB:CC:DD:EE:21");
        e.str_field(13, "NaN Node");
    }
    let mut light_info = Vec::new();
    {
        let mut e = Encoder::new(&mut light_info);
        e.str_field(1, "nan_lamp");
        e.fixed32_field(2, 9001);
        e.str_field(3, "NaN Lamp");
        e.f32_field(9, f32::NAN);
        e.f32_field(10, f32::NAN);
        e.u32_field(12, 47); // RGBWW (ON_OFF | BRIGHTNESS | WHITE | COLOR_TEMP | RGB)
        e.u32_field(12, 35); // RGB
    }
    let mut light_state = Vec::new();
    {
        let mut e = Encoder::new(&mut light_state);
        e.fixed32_field(1, 9001);
        e.bool_field(2, true);
        e.f32_field(3, 0.9);
        e.f32_field(4, 1.0);
        e.f32_field(5, 0.5);
        e.f32_field(6, 0.0);
        e.f32_field(7, 0.5);
        e.f32_field(8, f32::NAN);
        e.f32_field(10, 1.0);
        e.u32_field(11, 47);
    }

    let node = FakeNode {
        device_info_pb: dev,
        name: "nan-node".into(),
        mac_no_colons: "aabbccddee21".into(),
        api_minor: 10,
        entities: vec![(msg::LIST_ENTITIES_LIGHT_RESPONSE, light_info)],
        initial_states: vec![(msg::LIGHT_STATE_RESPONSE, light_state)],
        noise_psk: None,
        password: String::new(),
        commands: Arc::default(),
        sent: Arc::default(),
        replies: Arc::default(),
        relisted: Arc::default(),
        reject: Arc::default(),
        push_tx: Arc::default(),
        drop_txs: Arc::default(),
        connects: Arc::default(),
        subscribed: Arc::new(tokio::sync::Notify::new()),
    };
    let mut nodes = HashMap::new();
    nodes.insert(6053, node);
    let dial = FakeNode::dialer(nodes);

    let hass = Hass::new();
    let registry = Registry::in_memory(&hass, Registries::default());
    let components = Components::new(&hass, registry, Profiles::default());
    let entry = json!({
        "entry_id": "esp-nan", "domain": DOMAIN, "title": "NaN Node",
        "unique_id": "aa:bb:cc:dd:ee:21", "version": 1, "minor_version": 1,
        "data": {"host": "127.0.0.1", "port": 6053, "password": "", "noise_psk": ""}
    })
    .as_object()
    .unwrap()
    .clone();

    let task = tokio::spawn(run(
        components,
        entry,
        None,
        dial,
        hass.setup_guard(),
        Status::none(),
    ));
    let get = |eid: &str| hass.states().get(&ha_core::EntityId::parse(eid).unwrap());
    yield_until(|| get("light.nan_node_nan_lamp").is_some_and(|s| s.state.as_str() == "on")).await;
    assert!(get("light.nan_node_nan_lamp").is_some());

    task.abort();
    let _ = task.await;
}

#[tokio::test]
async fn list_entities_enforces_aggregate_limit() {
    let dial: Dial = Arc::new(|_host, _port| {
        Box::pin(async move {
            let (client_io, mut srv) = tokio::io::duplex(64 * 1024);
            tokio::spawn(async move {
                let mut ciphers = None;
                while let Ok((mid, _)) = read_srv_packet(&mut srv, &mut ciphers).await {
                    match mid {
                        msg::HELLO_REQUEST => {
                            let mut b = Vec::new();
                            let mut e = Encoder::new(&mut b);
                            e.u32_field(1, 1);
                            e.u32_field(2, 10);
                            e.str_field(4, "flood");
                            let _ =
                                write_srv_packet(&mut srv, &mut ciphers, msg::HELLO_RESPONSE, &b)
                                    .await;
                        }
                        msg::LIST_ENTITIES_REQUEST => {
                            for i in 0..=(super::client::MAX_LIST_ENTITIES as u32) {
                                let mut b = Vec::new();
                                let mut e = Encoder::new(&mut b);
                                e.str_field(1, &format!("s_{i}"));
                                e.fixed32_field(2, i + 1);
                                e.str_field(3, "S");
                                if write_srv_packet(
                                    &mut srv,
                                    &mut ciphers,
                                    msg::LIST_ENTITIES_SENSOR_RESPONSE,
                                    &b,
                                )
                                .await
                                .is_err()
                                {
                                    break;
                                }
                            }
                            break;
                        }
                        _ => {}
                    }
                }
            });
            Ok(Box::new(client_io) as BoxStream)
        })
    });

    let params = super::client::ConnectParams {
        host: "127.0.0.1",
        port: 6053,
        password: None,
        noise_psk: None,
        expected_name: None,
        expected_mac: None,
    };
    let mut session = super::client::Session::connect(&dial, &params, false)
        .await
        .unwrap();
    let err = session
        .device_info_and_list_entities(None)
        .await
        .expect_err("should reject unbounded entity list");
    assert!(matches!(
        err,
        super::client::ApiError::Frame(FrameError::Protocol(_))
    ));
}

#[tokio::test(start_paused = true)]
async fn blocked_write_triggers_timeout_and_unavailable() {
    let stall_reads = Arc::new(AtomicBool::new(false));
    let connects = Arc::new(AtomicU32::new(0));
    let sr = stall_reads.clone();
    let cc = connects.clone();
    let dial: Dial = Arc::new(move |_host, _port| {
        let sr = sr.clone();
        let n = cc.fetch_add(1, Ordering::AcqRel) + 1;
        Box::pin(async move {
            if n > 1 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::ConnectionRefused,
                    "offline after write timeout",
                ));
            }
            // Very small buffer so a few commands fill it when server stops reading.
            let (client_io, mut srv) = tokio::io::duplex(64);
            tokio::spawn(async move {
                let mut ciphers = None;
                let mut dev = Vec::new();
                {
                    let mut e = Encoder::new(&mut dev);
                    e.str_field(2, "stall-node");
                    e.str_field(3, "AA:BB:CC:DD:EE:22");
                    e.str_field(13, "Stall Node");
                }
                let mut sw = Vec::new();
                {
                    let mut e = Encoder::new(&mut sw);
                    e.str_field(1, "relay");
                    e.fixed32_field(2, 4001);
                    e.str_field(3, "Relay");
                }
                while let Ok((mid, _)) = read_srv_packet(&mut srv, &mut ciphers).await {
                    match mid {
                        msg::HELLO_REQUEST => {
                            let mut b = Vec::new();
                            let mut e = Encoder::new(&mut b);
                            e.u32_field(1, 1);
                            e.u32_field(2, 10);
                            e.str_field(4, "stall-node");
                            let _ =
                                write_srv_packet(&mut srv, &mut ciphers, msg::HELLO_RESPONSE, &b)
                                    .await;
                        }
                        msg::DEVICE_INFO_REQUEST => {
                            let _ = write_srv_packet(
                                &mut srv,
                                &mut ciphers,
                                msg::DEVICE_INFO_RESPONSE,
                                &dev,
                            )
                            .await;
                        }
                        msg::LIST_ENTITIES_REQUEST => {
                            let _ = write_srv_packet(
                                &mut srv,
                                &mut ciphers,
                                msg::LIST_ENTITIES_SWITCH_RESPONSE,
                                &sw,
                            )
                            .await;
                            let _ = write_srv_packet(
                                &mut srv,
                                &mut ciphers,
                                msg::LIST_ENTITIES_DONE_RESPONSE,
                                &[],
                            )
                            .await;
                        }
                        msg::SUBSCRIBE_STATES_REQUEST => {
                            let (m, p) = enc_switch_state(4001, false, 0);
                            let _ = write_srv_packet(&mut srv, &mut ciphers, m, &p).await;
                            if sr.load(Ordering::Acquire) {
                                // Stop reading forever while keeping socket open.
                                std::future::pending::<()>().await;
                            }
                        }
                        _ => {}
                    }
                }
            });
            Ok(Box::new(client_io) as BoxStream)
        })
    });

    let hass = Hass::new();
    let registry = Registry::in_memory(&hass, Registries::default());
    let components = Components::new(&hass, registry, Profiles::default());
    let entry = json!({
        "entry_id": "esp-stall", "domain": DOMAIN, "title": "Stall Node",
        "unique_id": "aa:bb:cc:dd:ee:22", "version": 1, "minor_version": 1,
        "data": {"host": "127.0.0.1", "port": 6053, "password": "", "noise_psk": ""}
    })
    .as_object()
    .unwrap()
    .clone();

    stall_reads.store(true, Ordering::Release);
    let task = tokio::spawn(run(
        components,
        entry,
        None,
        dial,
        hass.setup_guard(),
        Status::none(),
    ));

    let get = |eid: &str| hass.states().get(&ha_core::EntityId::parse(eid).unwrap());
    tokio::time::advance(Duration::from_millis(50)).await;
    tokio::task::yield_now().await;
    assert_eq!(
        get("switch.stall_node_relay").map(|s| s.state.as_str().to_owned()),
        Some("off".to_owned())
    );

    // Flood enough commands to fill the 64-byte duplex write buffer so write_all blocks.
    for _ in 0..20 {
        let mut data = Map::new();
        data.insert("entity_id".into(), json!("switch.stall_node_relay"));
        let _ = hass
            .call_service("switch", "turn_on", data, None, false, None)
            .await;
    }
    tokio::task::yield_now().await;

    // Advance past WRITE_TIMEOUT (30s): blocked write must time out and mark switch unavailable.
    tokio::time::advance(super::client::WRITE_TIMEOUT + Duration::from_secs(1)).await;
    tokio::task::yield_now().await;
    assert_eq!(
        get("switch.stall_node_relay").map(|s| s.state.as_str().to_owned()),
        Some("unavailable".to_owned())
    );

    task.abort();
    let _ = task.await;
}

#[tokio::test(start_paused = true)]
async fn offline_node_does_not_block_setup_guard() {
    let dial: Dial = Arc::new(|_host, _port| {
        Box::pin(async move {
            // Simulate a blackholed TCP connect that hangs until TCP_CONNECT_TIMEOUT (60s).
            std::future::pending::<std::io::Result<BoxStream>>().await
        })
    });

    let hass = Hass::new();
    let registry = Registry::in_memory(&hass, Registries::default());
    let components = Components::new(&hass, registry, Profiles::default());
    let entry = json!({
        "entry_id": "esp-offline", "domain": DOMAIN, "title": "Offline Node",
        "unique_id": "aa:bb:cc:dd:ee:23", "version": 1, "minor_version": 1,
        "data": {"host": "192.0.2.99", "port": 6053, "password": "", "noise_psk": ""}
    })
    .as_object()
    .unwrap()
    .clone();

    let task = tokio::spawn(run(
        components,
        entry,
        None,
        dial,
        hass.setup_guard(),
        Status::none(),
    ));

    // Must complete well under 1s (not blocked on the 60s TCP timeout).
    tokio::time::timeout(Duration::from_millis(200), hass.setups_done())
        .await
        .expect("offline esphome node must not delay startup setup guard");

    task.abort();
    let _ = task.await;
}

#[tokio::test(start_paused = true)]
async fn passwordless_node_with_password_and_empty_password_rejection() {
    // 1. Passwordless firmware that ignores AuthenticationRequest completely
    //    must still connect immediately even if the entry carries a retained password.
    let dial_pwless: Dial = Arc::new(|_host, _port| {
        Box::pin(async move {
            let (client_io, mut srv) = tokio::io::duplex(4096);
            tokio::spawn(async move {
                let mut ciphers = None;
                while let Ok((mid, _)) = read_srv_packet(&mut srv, &mut ciphers).await {
                    if mid == msg::HELLO_REQUEST {
                        let mut b = Vec::new();
                        let mut e = Encoder::new(&mut b);
                        e.u32_field(1, 1);
                        e.u32_field(2, 10);
                        e.str_field(4, "pwless");
                        let _ =
                            write_srv_packet(&mut srv, &mut ciphers, msg::HELLO_RESPONSE, &b).await;
                    }
                    // Intentionally ignore AUTHENTICATION_REQUEST!
                }
            });
            Ok(Box::new(client_io) as BoxStream)
        })
    });
    let params = super::client::ConnectParams {
        host: "127.0.0.1",
        port: 6053,
        password: Some("old-retained-password"),
        noise_psk: None,
        expected_name: None,
        expected_mac: None,
    };
    let session = tokio::time::timeout(
        Duration::from_secs(1),
        super::client::Session::connect(&dial_pwless, &params, true),
    )
    .await
    .expect("must not wait 30s for AuthenticationResponse on passwordless firmware")
    .expect("should connect");
    assert_eq!(session.hello.name, "pwless");

    // 2. Password-protected node that sends HelloResponse BEFORE AuthenticationResponse
    //    must still reject an empty password submitted in the authenticate form!
    let mut nodes = HashMap::new();
    nodes.insert(
        6053,
        minimal_node(
            "pw-node",
            "Password Node",
            "AA:BB:CC:DD:EE:24",
            true,
            None,
            "secret-password",
        ),
    );
    let dial_pw = FakeNode::dialer(nodes);
    let hass = Hass::new();
    let registry = Registry::in_memory(&hass, Registries::default());
    let components = Components::new(&hass, registry, Profiles::default());
    let entries = ConfigEntries::in_memory(&hass, Vec::new());
    let endpoints = Endpoints {
        esphome: dial_pw,
        ..Endpoints::default()
    };
    let flows = Manager::new(&hass, entries, components, endpoints, Vec::new(), None).unwrap();
    let FlowResult::Form { flow_id, .. } =
        flows.init(DOMAIN, crate::flow::SOURCE_USER).await.unwrap()
    else {
        panic!("expected user form");
    };
    let FlowResult::Form { step_id, .. } = flows
        .configure(
            &flow_id,
            Some(vec![
                ("host".into(), json!("127.0.0.1")),
                ("port".into(), json!(6053)),
            ]),
        )
        .await
        .unwrap()
    else {
        panic!("expected authenticate form");
    };
    assert_eq!(step_id, "authenticate");
    let res = flows
        .configure(&flow_id, Some(vec![("password".into(), json!(""))]))
        .await
        .unwrap();
    match res {
        FlowResult::Form {
            step_id, errors, ..
        } => {
            assert_eq!(step_id, "authenticate");
            assert_eq!(
                errors.unwrap(),
                vec![("base".into(), "invalid_auth".into())]
            );
        }
        other => panic!("expected invalid_auth on empty password, got {other:?}"),
    }
}

#[tokio::test]
async fn config_flow_duplicate_clears_noise_psk_and_rejects_bad_port() {
    let mut nodes = HashMap::new();
    // Port 6052: Noise encrypted node with MAC AA:BB:CC:DD:EE:25
    nodes.insert(
        6052,
        minimal_node(
            "mig-node",
            "Migrated Node",
            "AA:BB:CC:DD:EE:25",
            false,
            Some(noise::decode_psk(TEST_PSK).unwrap()),
            "",
        ),
    );
    // Port 6054: Same MAC after encryption was disabled (plaintext)
    nodes.insert(
        6054,
        minimal_node(
            "mig-node",
            "Migrated Node",
            "AA:BB:CC:DD:EE:25",
            false,
            None,
            "",
        ),
    );
    let dial = FakeNode::dialer(nodes);
    let hass = Hass::new();
    let registry = Registry::in_memory(&hass, Registries::default());
    let components = Components::new(&hass, registry, Profiles::default());
    let entries = ConfigEntries::in_memory(&hass, Vec::new());
    let endpoints = Endpoints {
        esphome: dial,
        ..Endpoints::default()
    };
    let flows = Manager::new(
        &hass,
        entries.clone(),
        components,
        endpoints,
        Vec::new(),
        None,
    )
    .unwrap();

    // 1. Out-of-range ports (65536 and 0) fail schema validation instead of falling back to 6053.
    let FlowResult::Form { flow_id, .. } =
        flows.init(DOMAIN, crate::flow::SOURCE_USER).await.unwrap()
    else {
        panic!("expected form");
    };
    let err_hi = flows
        .configure(
            &flow_id,
            Some(vec![
                ("host".into(), json!("127.0.0.1")),
                ("port".into(), json!(65536)),
            ]),
        )
        .await
        .unwrap_err();
    assert!(matches!(err_hi, crate::flow::Error::InvalidData(ref m) if m.contains_key("port")));

    let err_lo = flows
        .configure(
            &flow_id,
            Some(vec![
                ("host".into(), json!("127.0.0.1")),
                ("port".into(), json!(0)),
            ]),
        )
        .await
        .unwrap_err();
    assert!(matches!(err_lo, crate::flow::Error::InvalidData(ref m) if m.contains_key("port")));

    // 2. Add the encrypted node on port 6052.
    let _ = flows
        .configure(
            &flow_id,
            Some(vec![
                ("host".into(), json!("127.0.0.1")),
                ("port".into(), json!(6052)),
            ]),
        )
        .await
        .unwrap();
    let created = flows
        .configure(&flow_id, Some(vec![("noise_psk".into(), json!(TEST_PSK))]))
        .await
        .unwrap();
    assert!(matches!(created, FlowResult::CreateEntry { .. }));

    // 3. Re-add the same node as plaintext on port 6054 -> aborts as duplicate AND clears noise_psk!
    let FlowResult::Form { flow_id: f2, .. } =
        flows.init(DOMAIN, crate::flow::SOURCE_USER).await.unwrap()
    else {
        panic!("expected form");
    };
    let dup = flows
        .configure(
            &f2,
            Some(vec![
                ("host".into(), json!("127.0.0.1")),
                ("port".into(), json!(6054)),
            ]),
        )
        .await
        .unwrap();
    assert!(matches!(
        dup,
        FlowResult::Abort { ref reason, .. } if reason == "already_configured_updates"
    ));
    let stored = entries.list().unwrap();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0]["data"]["port"], 6054);
    assert_eq!(stored[0]["data"]["noise_psk"], Value::Null);
}

#[tokio::test]
async fn fix_f32_number_bounds_and_text_sensor_timestamp_and_stale_removal() {
    let mut dev = Vec::new();
    {
        let mut e = Encoder::new(&mut dev);
        e.str_field(2, "edge-node");
        e.str_field(3, "AA:BB:CC:DD:EE:26");
        e.str_field(13, "Edge Node");
    }
    let mut num_info = Vec::new();
    {
        let mut e = Encoder::new(&mut num_info);
        e.str_field(1, "ratio");
        e.fixed32_field(2, 6001);
        e.str_field(3, "Ratio");
        e.f32_field(6, 0.0);
        e.f32_field(7, 0.7);
        e.f32_field(8, 0.1);
    }
    let mut ts_info = Vec::new();
    {
        let mut e = Encoder::new(&mut ts_info);
        e.str_field(1, "last_boot");
        e.fixed32_field(2, 2001);
        e.str_field(3, "Last Boot");
        e.str_field(8, "timestamp");
    }
    let mut date_info = Vec::new();
    {
        let mut e = Encoder::new(&mut date_info);
        e.str_field(1, "build_day");
        e.fixed32_field(2, 2002);
        e.str_field(3, "Build Day");
        e.str_field(8, "date");
    }
    let mut disabled_sensor = Vec::new();
    {
        let mut e = Encoder::new(&mut disabled_sensor);
        e.str_field(1, "diag_rssi");
        e.fixed32_field(2, 1009);
        e.str_field(3, "Diag RSSI");
        e.bool_field(12, true); // disabled_by_default
    }

    let node = FakeNode {
        device_info_pb: dev.clone(),
        name: "edge-node".into(),
        mac_no_colons: "aabbccddee26".into(),
        api_minor: 10,
        entities: vec![
            (msg::LIST_ENTITIES_NUMBER_RESPONSE, num_info.clone()),
            (msg::LIST_ENTITIES_TEXT_SENSOR_RESPONSE, ts_info.clone()),
            (msg::LIST_ENTITIES_TEXT_SENSOR_RESPONSE, date_info.clone()),
            (msg::LIST_ENTITIES_SENSOR_RESPONSE, disabled_sensor.clone()),
        ],
        initial_states: vec![
            enc_number_state(6001, 0.3, false, 0),
            enc_text_state(2001, "2026-06-01T12:30:00+01:00", false, 0),
            enc_text_state(2002, "2026-06-01T12:30:00+01:00", false, 0),
        ],
        noise_psk: None,
        password: String::new(),
        commands: Arc::default(),
        sent: Arc::default(),
        replies: Arc::default(),
        relisted: Arc::default(),
        reject: Arc::default(),
        push_tx: Arc::default(),
        drop_txs: Arc::default(),
        connects: Arc::default(),
        subscribed: Arc::new(tokio::sync::Notify::new()),
    };

    // After reflash, `build_day` (2002) is removed from firmware while `diag_rssi` (disabled) stays.
    let reflashed = Arc::new(AtomicBool::new(false));
    let rf = reflashed.clone();
    let n1 = node.clone();
    let n2 = FakeNode {
        entities: vec![
            (msg::LIST_ENTITIES_NUMBER_RESPONSE, num_info),
            (msg::LIST_ENTITIES_TEXT_SENSOR_RESPONSE, ts_info),
            (msg::LIST_ENTITIES_SENSOR_RESPONSE, disabled_sensor),
        ],
        initial_states: vec![
            enc_number_state(6001, 0.7, false, 0),
            enc_text_state(2001, "not-a-timestamp", false, 0),
        ],
        ..node.clone()
    };
    let dial: Dial = Arc::new(move |_host, _port| {
        let target = if rf.load(Ordering::Acquire) {
            n2.clone()
        } else {
            n1.clone()
        };
        Box::pin(async move {
            let (client_io, server_io) = tokio::io::duplex(64 * 1024);
            tokio::spawn(target.serve(server_io));
            Ok(Box::new(client_io) as BoxStream)
        })
    });

    let hass = Hass::new();
    let registry = Registry::in_memory(&hass, Registries::default());
    let components = Components::new(&hass, registry.clone(), Profiles::default());
    let entry = json!({
        "entry_id": "esp-edge", "domain": DOMAIN, "title": "Edge Node",
        "unique_id": "aa:bb:cc:dd:ee:26", "version": 1, "minor_version": 1,
        "data": {"host": "127.0.0.1", "port": 6053, "password": "", "noise_psk": ""}
    })
    .as_object()
    .unwrap()
    .clone();

    let task = tokio::spawn(run(
        components,
        entry,
        None,
        dial,
        hass.setup_guard(),
        Status::none(),
    ));

    let get = |eid: &str| hass.states().get(&ha_core::EntityId::parse(eid).unwrap());
    yield_until(|| {
        get("sensor.edge_node_last_boot")
            .is_some_and(|s| s.state.as_str() == "2026-06-01T11:30:00+00:00")
    })
    .await;

    // 1. Timestamp converted to UTC; date extracted cleanly.
    assert_eq!(
        get("sensor.edge_node_last_boot").unwrap().state.as_str(),
        "2026-06-01T11:30:00+00:00"
    );
    assert_eq!(
        get("sensor.edge_node_build_day").unwrap().state.as_str(),
        "2026-06-01"
    );

    // 2. Number with f32 max_value=0.7 accepts exact 0.7 (fixed via fix_f32).
    let mut data = Map::new();
    data.insert("entity_id".into(), json!("number.edge_node_ratio"));
    data.insert("value".into(), json!(0.7));
    hass.call_service("number", "set_value", data, None, false, None)
        .await
        .expect("number.set_value(0.7) must succeed for f32 max=0.7");

    // 3. Reflash node without `build_day` and send invalid timestamp on `last_boot`.
    reflashed.store(true, Ordering::Release);
    node.drop_active();
    yield_until(|| {
        get("sensor.edge_node_last_boot").is_some_and(|s| s.state.as_str() == "unknown")
    })
    .await;

    // Invalid timestamp became `unknown`.
    assert_eq!(
        get("sensor.edge_node_last_boot").unwrap().state.as_str(),
        "unknown"
    );
    // Removed entity is gone from both live states AND entity registry!
    assert!(get("sensor.edge_node_build_day").is_none());
    let reg_ids: Vec<String> = registry
        .snapshot()
        .entities
        .iter()
        .map(|e| e.entity_id.clone())
        .collect();
    assert!(
        !reg_ids.iter().any(|id| id == "sensor.edge_node_build_day"),
        "stale entity row must be removed from registry: {reg_ids:?}"
    );
    // Disabled entity that is still listed by firmware remains in registry.
    assert!(
        reg_ids.iter().any(|id| id == "sensor.edge_node_diag_rssi"),
        "still-present disabled entity must stay in registry: {reg_ids:?}"
    );

    task.abort();
    let _ = task.await;
}

#[tokio::test]
async fn noise_preserves_payload_when_inner_len_differs() {
    use super::frame::Framed;

    let psk_bytes = noise::decode_psk(TEST_PSK).unwrap();
    let (client_io, mut server_io) = tokio::io::duplex(1024);
    let srv_task = tokio::spawn(async move {
        let mut hello = [0u8; 3];
        server_io.read_exact(&mut hello).await.unwrap();
        let sh = b"\x01len-node\x00aabbccddeeff\x00";
        let mut hdr = vec![0x01];
        hdr.extend_from_slice(&(sh.len() as u16).to_be_bytes());
        hdr.extend_from_slice(sh);
        server_io.write_all(&hdr).await.unwrap();

        let mut fh = [0u8; 3];
        server_io.read_exact(&mut fh).await.unwrap();
        let flen = u16::from_be_bytes([fh[1], fh[2]]) as usize;
        let mut hs = vec![0u8; flen];
        server_io.read_exact(&mut hs).await.unwrap();
        let (msg2, mut enc, _dec) = noise_responder_handshake(psk_bytes, &hs[1..]).unwrap();
        let mut out_hs = vec![0x01];
        out_hs.extend_from_slice(&((msg2.len() + 1) as u16).to_be_bytes());
        out_hs.push(0x00);
        out_hs.extend_from_slice(&msg2);
        server_io.write_all(&out_hs).await.unwrap();

        // Send two frames whose inner 16-bit length header is (1) too small and (2) too large.
        for (bad_len, payload) in [
            (1u16, b"full-payload-1".as_slice()),
            (999u16, b"full-payload-2".as_slice()),
        ] {
            let mut pt = Vec::new();
            pt.extend_from_slice(&(msg::TEXT_SENSOR_STATE_RESPONSE as u16).to_be_bytes());
            pt.extend_from_slice(&bad_len.to_be_bytes());
            pt.extend_from_slice(payload);
            let ct = enc.encrypt(&[], &pt);
            let mut frame = vec![0x01];
            frame.extend_from_slice(&(ct.len() as u16).to_be_bytes());
            frame.extend_from_slice(&ct);
            server_io.write_all(&frame).await.unwrap();
        }
    });

    let (mut framed, _) = Framed::connect_noise(client_io, TEST_PSK, None, None)
        .await
        .unwrap();
    let mut out = Vec::new();
    let m1 = framed.read_packet(&mut out).await.unwrap();
    assert_eq!(m1, msg::TEXT_SENSOR_STATE_RESPONSE);
    assert_eq!(out, b"full-payload-1");
    let m2 = framed.read_packet(&mut out).await.unwrap();
    assert_eq!(m2, msg::TEXT_SENSOR_STATE_RESPONSE);
    assert_eq!(out, b"full-payload-2");
    srv_task.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn write_timeout_does_not_replay_partial_buffer_on_disconnect() {
    use super::frame::Framed;

    // 16-byte buffer: a 100-byte payload stalls mid-write until timeout.
    let (client_io, mut server_io) = tokio::io::duplex(16);
    let mut framed = Framed::plaintext(Box::new(client_io) as BoxStream);
    let payload = vec![b'x'; 100];
    let err = tokio::time::timeout(
        Duration::from_secs(1),
        framed.send_packet(msg::TEXT_SENSOR_STATE_RESPONSE, &payload),
    )
    .await;
    assert!(
        err.is_err(),
        "expected write to time out on full duplex buffer"
    );
    assert!(framed.is_write_dirty(), "stream must be marked write-dirty");

    // Simulate the peer resuming reads while disconnect_gracefully runs.
    let reader = tokio::spawn(async move {
        let mut got = Vec::new();
        let _ = server_io.read_to_end(&mut got).await;
        got
    });

    // disconnect_gracefully must NOT write DisconnectRequest or replay the partial buffer.
    let mut session = super::client::Session {
        framed,
        api_version: (1, 10),
        server_hello: super::frame::ServerHello::default(),
        hello: proto::HelloResponse::default(),
        read_buf: Vec::new(),
        enc_buf: Vec::new(),
        log_title: None,
    };
    session.disconnect_gracefully().await;
    drop(session);

    let got = reader.await.unwrap();
    // Only the 16 bytes written before timeout should arrive — zero replayed bytes or DisconnectRequest.
    assert_eq!(got.len(), 16, "must not replay write_buf after timeout");
}

#[tokio::test]
async fn subdevice_move_preserves_entity_id_and_migrates_unique_id() {
    let mut subdev = Vec::new();
    {
        let mut e = Encoder::new(&mut subdev);
        e.u32_field(1, 101);
        e.str_field(2, "Desk Sub");
    }
    let mut dev = Vec::new();
    {
        let mut e = Encoder::new(&mut dev);
        e.str_field(2, "move-node");
        e.str_field(3, "AA:BB:CC:DD:EE:27");
        e.str_field(13, "Move Node");
    }
    push_submsg(&mut dev, 20, &subdev);

    let make_sensor = |did: u32| {
        let mut b = Vec::new();
        let mut e = Encoder::new(&mut b);
        e.str_field(1, "probe");
        e.fixed32_field(2, 1001);
        e.str_field(3, "Probe");
        e.str_field(6, "°C");
        e.u32_field(7, 1);
        e.str_field(9, "temperature");
        e.u32_field(10, 1);
        e.u32_field(14, did);
        (msg::LIST_ENTITIES_SENSOR_RESPONSE, b)
    };
    let s_main = make_sensor(0);
    let s_sub = make_sensor(101);

    let node = FakeNode {
        device_info_pb: dev,
        name: "move-node".into(),
        mac_no_colons: "aabbccddee27".into(),
        api_minor: 10,
        entities: vec![s_main],
        initial_states: vec![enc_sensor_state(1001, 20.0, false, 0)],
        noise_psk: None,
        password: String::new(),
        commands: Arc::default(),
        sent: Arc::default(),
        replies: Arc::default(),
        relisted: Arc::default(),
        reject: Arc::default(),
        push_tx: Arc::default(),
        drop_txs: Arc::default(),
        connects: Arc::default(),
        subscribed: Arc::new(tokio::sync::Notify::new()),
    };
    let moved = Arc::new(AtomicBool::new(false));
    let mv = moved.clone();
    let n1 = node.clone();
    let n2 = FakeNode {
        entities: vec![s_sub],
        initial_states: vec![enc_sensor_state(1001, 25.0, false, 101)],
        ..node.clone()
    };
    let dial: Dial = Arc::new(move |_host, _port| {
        let target = if mv.load(Ordering::Acquire) {
            n2.clone()
        } else {
            n1.clone()
        };
        Box::pin(async move {
            let (client_io, server_io) = tokio::io::duplex(64 * 1024);
            tokio::spawn(target.serve(server_io));
            Ok(Box::new(client_io) as BoxStream)
        })
    });

    let hass = Hass::new();
    let registry = Registry::in_memory(&hass, Registries::default());
    let components = Components::new(&hass, registry.clone(), Profiles::default());
    let entry = json!({
        "entry_id": "esp-move", "domain": DOMAIN, "title": "Move Node",
        "unique_id": "aa:bb:cc:dd:ee:27", "version": 1, "minor_version": 1,
        "data": {"host": "127.0.0.1", "port": 6053, "password": "", "noise_psk": ""}
    })
    .as_object()
    .unwrap()
    .clone();

    let task = tokio::spawn(run(
        components,
        entry,
        None,
        dial,
        hass.setup_guard(),
        Status::none(),
    ));

    let get = |eid: &str| hass.states().get(&ha_core::EntityId::parse(eid).unwrap());
    yield_until(|| get("sensor.move_node_probe").is_some_and(|s| s.state.as_str() == "20.0")).await;
    let orig_row = registry
        .snapshot()
        .entities
        .iter()
        .find(|e| e.entity_id == "sensor.move_node_probe")
        .cloned()
        .unwrap();
    assert_eq!(
        orig_row.unique_id,
        Some(json!("AA:BB:CC:DD:EE:27-sensor-probe"))
    );

    // Move sensor key=1001 from device_id=0 to sub-device device_id=101 while both devices remain.
    moved.store(true, Ordering::Release);
    node.drop_active();
    yield_until(|| get("sensor.move_node_probe").is_some_and(|s| s.state.as_str() == "25.0")).await;

    let snap = registry.snapshot();
    assert_eq!(
        snap.entities.len(),
        1,
        "must migrate existing row, not create a duplicate"
    );
    let migrated = &snap.entities[0];
    assert_eq!(migrated.entity_id, "sensor.move_node_probe");
    assert_eq!(
        migrated.unique_id,
        Some(json!("AA:BB:CC:DD:EE:27-sensor-probe@101"))
    );
    assert_ne!(
        migrated.device_id, orig_row.device_id,
        "device_id must update to sub-device"
    );

    task.abort();
    let _ = task.await;
}

#[tokio::test]
async fn overlapping_keys_across_subdevices_stay_independent() {
    let mut subdev = Vec::new();
    {
        let mut e = Encoder::new(&mut subdev);
        e.u32_field(1, 101);
        e.str_field(2, "Desk Sub");
    }
    let mut dev = Vec::new();
    {
        let mut e = Encoder::new(&mut dev);
        e.str_field(2, "dupkey-node");
        e.str_field(3, "AA:BB:CC:DD:EE:28");
        e.str_field(13, "DupKey Node");
    }
    push_submsg(&mut dev, 20, &subdev);

    let make_sensor = |did: u32| {
        let mut b = Vec::new();
        let mut e = Encoder::new(&mut b);
        e.str_field(1, "temp");
        e.fixed32_field(2, 1001);
        e.str_field(3, "Temp");
        e.str_field(6, "°C");
        e.u32_field(7, 1);
        e.str_field(9, "temperature");
        e.u32_field(10, 1);
        e.u32_field(14, did);
        (msg::LIST_ENTITIES_SENSOR_RESPONSE, b)
    };

    let node = FakeNode {
        device_info_pb: dev,
        name: "dupkey-node".into(),
        mac_no_colons: "aabbccddee28".into(),
        api_minor: 10,
        entities: vec![make_sensor(0), make_sensor(101)],
        initial_states: vec![
            enc_sensor_state(1001, 21.0, false, 0),
            enc_sensor_state(1001, 24.5, false, 101),
        ],
        noise_psk: None,
        password: String::new(),
        commands: Arc::default(),
        sent: Arc::default(),
        replies: Arc::default(),
        relisted: Arc::default(),
        reject: Arc::default(),
        push_tx: Arc::default(),
        drop_txs: Arc::default(),
        connects: Arc::default(),
        subscribed: Arc::new(tokio::sync::Notify::new()),
    };
    let mut map = HashMap::new();
    map.insert(6053, node.clone());
    let dial = FakeNode::dialer(map);

    let hass = Hass::new();
    let registry = Registry::in_memory(&hass, Registries::default());
    let components = Components::new(&hass, registry.clone(), Profiles::default());
    let entry = json!({
        "entry_id": "esp-dupkey", "domain": DOMAIN, "title": "DupKey Node",
        "unique_id": "aa:bb:cc:dd:ee:28", "version": 1, "minor_version": 1,
        "data": {"host": "127.0.0.1", "port": 6053, "password": "", "noise_psk": ""}
    })
    .as_object()
    .unwrap()
    .clone();

    let task = tokio::spawn(run(
        components,
        entry,
        None,
        dial,
        hass.setup_guard(),
        Status::none(),
    ));

    let get = |eid: &str| hass.states().get(&ha_core::EntityId::parse(eid).unwrap());
    yield_until(|| {
        get("sensor.dupkey_node_temp").is_some_and(|s| s.state.as_str() == "21.0")
            && get("sensor.desk_sub_temp").is_some_and(|s| s.state.as_str() == "24.5")
    })
    .await;

    assert_eq!(registry.snapshot().entities.len(), 2);
    let (m, p) = enc_sensor_state(1001, 22.0, false, 0);
    node.push(m, p);
    yield_until(|| get("sensor.dupkey_node_temp").is_some_and(|s| s.state.as_str() == "22.0"))
        .await;
    assert_eq!(get("sensor.desk_sub_temp").unwrap().state.as_str(), "24.5");

    task.abort();
    let _ = task.await;
}

fn assert_command_fields_match(mid: u32, payload: &[u8], exp: &Value, label: &str) {
    let mut d = proto::Decoder::new(payload);
    match mid {
        msg::COVER_COMMAND_REQUEST => {
            let (mut key, mut has_pos, mut pos, mut has_tilt, mut tilt, mut stop) =
                (0u32, false, 0.0f32, false, 0.0f32, false);
            while let Ok(Some((f, w))) = d.next_tag() {
                match (f, w) {
                    (1, 5) => key = d.read_fixed32().unwrap(),
                    (4, 0) => has_pos = d.read_bool().unwrap(),
                    (5, 5) => pos = d.read_f32().unwrap(),
                    (6, 0) => has_tilt = d.read_bool().unwrap(),
                    (7, 5) => tilt = d.read_f32().unwrap(),
                    (8, 0) => stop = d.read_bool().unwrap(),
                    _ => {
                        let _ = d.skip(w);
                    }
                }
            }
            assert_eq!(u64::from(key), exp["key"].as_u64().unwrap(), "{label}: key");
            assert_eq!(
                has_pos,
                exp.get("has_position")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                "{label}: has_position"
            );
            if let Some(ep) = exp.get("position").and_then(Value::as_f64) {
                assert!(
                    (f64::from(pos) - ep).abs() < 1e-5,
                    "{label}: position got {pos} exp {ep}"
                );
            }
            assert_eq!(
                has_tilt,
                exp.get("has_tilt")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                "{label}: has_tilt"
            );
            if let Some(et) = exp.get("tilt").and_then(Value::as_f64) {
                assert!(
                    (f64::from(tilt) - et).abs() < 1e-5,
                    "{label}: tilt got {tilt} exp {et}"
                );
            }
            assert_eq!(
                stop,
                exp.get("stop").and_then(Value::as_bool).unwrap_or(false),
                "{label}: stop"
            );
        }
        msg::FAN_COMMAND_REQUEST => {
            let (mut key, mut has_state, mut state) = (0u32, false, false);
            let (mut has_osc, mut osc, mut has_dir, mut dir) = (false, false, false, 0u32);
            let (mut has_sl, mut sl, mut has_pm, mut pm) = (false, 0i32, false, String::new());
            while let Ok(Some((f, w))) = d.next_tag() {
                match (f, w) {
                    (1, 5) => key = d.read_fixed32().unwrap(),
                    (2, 0) => has_state = d.read_bool().unwrap(),
                    (3, 0) => state = d.read_bool().unwrap(),
                    (6, 0) => has_osc = d.read_bool().unwrap(),
                    (7, 0) => osc = d.read_bool().unwrap(),
                    (8, 0) => has_dir = d.read_bool().unwrap(),
                    (9, 0) => dir = d.read_u32().unwrap(),
                    (10, 0) => has_sl = d.read_bool().unwrap(),
                    (11, 0) => sl = d.read_i32().unwrap(),
                    (12, 0) => has_pm = d.read_bool().unwrap(),
                    (13, 2) => pm = d.read_string().unwrap(),
                    _ => {
                        let _ = d.skip(w);
                    }
                }
            }
            assert_eq!(u64::from(key), exp["key"].as_u64().unwrap(), "{label}: key");
            assert_eq!(
                has_state,
                exp.get("has_state")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                "{label}: has_state"
            );
            assert_eq!(
                state,
                exp.get("state").and_then(Value::as_bool).unwrap_or(false),
                "{label}: state"
            );
            assert_eq!(
                has_osc,
                exp.get("has_oscillating")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                "{label}: has_oscillating"
            );
            assert_eq!(
                osc,
                exp.get("oscillating")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                "{label}: oscillating"
            );
            assert_eq!(
                has_dir,
                exp.get("has_direction")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                "{label}: has_direction"
            );
            let exp_dir = match exp.get("direction").and_then(Value::as_str) {
                Some("FAN_DIRECTION_REVERSE") => 1,
                _ => 0,
            };
            assert_eq!(dir, exp_dir, "{label}: direction");
            assert_eq!(
                has_sl,
                exp.get("has_speed_level")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                "{label}: has_speed_level"
            );
            assert_eq!(
                i64::from(sl),
                exp.get("speed_level").and_then(Value::as_i64).unwrap_or(0),
                "{label}: speed_level"
            );
            assert_eq!(
                has_pm,
                exp.get("has_preset_mode")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                "{label}: has_preset_mode"
            );
            assert_eq!(
                pm.as_str(),
                exp.get("preset_mode").and_then(Value::as_str).unwrap_or(""),
                "{label}: preset_mode"
            );
        }
        msg::LOCK_COMMAND_REQUEST => {
            let (mut key, mut cmd, mut has_code, mut code) = (0u32, 0u32, false, String::new());
            while let Ok(Some((f, w))) = d.next_tag() {
                match (f, w) {
                    (1, 5) => key = d.read_fixed32().unwrap(),
                    (2, 0) => cmd = d.read_u32().unwrap(),
                    (3, 0) => has_code = d.read_bool().unwrap(),
                    (4, 2) => code = d.read_string().unwrap(),
                    _ => {
                        let _ = d.skip(w);
                    }
                }
            }
            assert_eq!(u64::from(key), exp["key"].as_u64().unwrap(), "{label}: key");
            let exp_cmd = match exp.get("command").and_then(Value::as_str) {
                Some("LOCK_LOCK") => 1,
                Some("LOCK_OPEN") => 2,
                _ => 0,
            };
            assert_eq!(cmd, exp_cmd, "{label}: command");
            assert!(!has_code, "{label}: aioesphomeapi omits has_code");
            assert_eq!(
                code.as_str(),
                exp.get("code").and_then(Value::as_str).unwrap_or(""),
                "{label}: code"
            );
        }
        _ => {}
    }
}

#[tokio::test]
async fn cover_fan_lock_legacy_versions_validation_and_stale_cleanup() {
    use super::client::Command;
    use super::entity::NodeEntities;

    let hass = Hass::new();
    let registry = Registry::in_memory(&hass, Registries::default());
    let components = Components::new(&hass, registry.clone(), Profiles::default());
    let _ = (components.covers(), components.fans(), components.locks());

    let dev = proto::DeviceInfoResponse {
        name: "legacy-node".into(),
        friendly_name: "Legacy Node".into(),
        mac_address: "AA:BB:CC:DD:EE:29".into(),
        esphome_version: "2026.5.0".into(),
        ..Default::default()
    };

    let mut nodes = NodeEntities::new(components.clone(), "esp-legacy".into(), false);
    let (tx, mut rx) = mpsc::channel::<Command>(16);

    // Connect with legacy API version 1.0:
    // - Cover uses legacy_state / legacy_command AND implies STOP (< 1.8)
    // - Cover with invalid device_class omits device_class
    // - Fan uses legacy named speeds (LOW/MEDIUM/HIGH, speed_count=3) since version <= 1.3
    // - Lock with code_format rejects invalid code and supports_open=false rejects lock.open
    nodes.on_connect(
        "127.0.0.1",
        (1, 0),
        &dev,
        listing(vec![
            proto::EntityInfo::Cover(proto::CoverInfo {
                object_id: "old_shade".into(),
                key: 1,
                name: "Old Shade".into(),
                device_class: "not_a_real_class".into(),
                supports_stop: false,
                ..Default::default()
            }),
            proto::EntityInfo::Fan(proto::FanInfo {
                object_id: "old_fan".into(),
                key: 2,
                name: "Old Fan".into(),
                supports_speed: true,
                supports_direction: true,
                supported_speed_count: 100,
                supported_preset_modes: vec!["Eco".into()],
                ..Default::default()
            }),
            proto::EntityInfo::Lock(proto::LockInfo {
                object_id: "pin_lock".into(),
                key: 3,
                name: "Pin Lock".into(),
                supports_open: false,
                requires_code: true,
                code_format: r"^\d{4}$".into(),
                ..Default::default()
            }),
        ]),
        tx,
    );

    // Cover legacy state (CLOSED=1) + invalid device_class omitted + STOP bit (8) included
    nodes.on_state(proto::EntityState::Cover(proto::CoverState {
        key: 1,
        legacy_state: 1,
        position: 1.0, // ignored on api_version < 1.1
        current_operation: 0,
        ..Default::default()
    }));
    let cover_st = hass
        .states()
        .get(&ha_core::EntityId::parse("cover.legacy_node_old_shade").unwrap())
        .unwrap();
    assert_eq!(cover_st.state.as_str(), "closed");
    assert_eq!(cover_st.attributes.get("device_class"), None);
    assert_eq!(
        cover_st.attributes.get("supported_features"),
        Some(&json!(11))
    ); // OPEN|CLOSE|STOP

    // Cover legacy open/close/stop send legacy_command (0=OPEN, 1=CLOSE, 2=STOP)
    let call_data = |v: Value| v.as_object().unwrap().clone();
    hass.call_service(
        "cover",
        "open_cover",
        call_data(json!({"entity_id": "cover.legacy_node_old_shade"})),
        None,
        false,
        None,
    )
    .await
    .unwrap();
    match rx.try_recv().unwrap() {
        Command::Cover(c) => {
            assert_eq!(c.legacy_command, Some(0));
            assert_eq!(c.position, None);
            assert!(!c.stop);
        }
        other => panic!("expected cover cmd, got {other:?}"),
    }
    hass.call_service(
        "cover",
        "stop_cover",
        call_data(json!({"entity_id": "cover.legacy_node_old_shade"})),
        None,
        false,
        None,
    )
    .await
    .unwrap();
    match rx.try_recv().unwrap() {
        Command::Cover(c) => assert_eq!(c.legacy_command, Some(2)),
        other => panic!("expected cover cmd, got {other:?}"),
    }

    // Cover toggle while opening -> sends STOP
    nodes.on_state(proto::EntityState::Cover(proto::CoverState {
        key: 1,
        legacy_state: 0,
        current_operation: 1, // IS_OPENING
        ..Default::default()
    }));
    hass.call_service(
        "cover",
        "toggle",
        call_data(json!({"entity_id": "cover.legacy_node_old_shade"})),
        None,
        false,
        None,
    )
    .await
    .unwrap();
    match rx.try_recv().unwrap() {
        Command::Cover(c) => assert_eq!(c.legacy_command, Some(2)),
        other => panic!("expected stop cmd, got {other:?}"),
    }

    // Fan legacy named speed (MEDIUM=1 -> 66%, percentage_step = 100/3)
    nodes.on_state(proto::EntityState::Fan(proto::FanState {
        key: 2,
        state: true,
        speed: 1, // MEDIUM
        ..Default::default()
    }));
    let fan_st = hass
        .states()
        .get(&ha_core::EntityId::parse("fan.legacy_node_old_fan").unwrap())
        .unwrap();
    assert_eq!(fan_st.state.as_str(), "on");
    assert_eq!(fan_st.attributes.get("percentage"), Some(&json!(66)));
    assert_eq!(
        fan_st.attributes.get("percentage_step"),
        Some(&json!(100.0 / 3.0))
    );

    // Fan legacy set_percentage(90) -> speed = HIGH (2), speed_level = None
    hass.call_service(
        "fan",
        "set_percentage",
        call_data(json!({"entity_id": "fan.legacy_node_old_fan", "percentage": 90})),
        None,
        false,
        None,
    )
    .await
    .unwrap();
    match rx.try_recv().unwrap() {
        Command::Fan(f) => {
            assert_eq!(f.state, Some(true));
            assert_eq!(f.speed, Some(2));
            assert_eq!(f.speed_level, None);
        }
        other => panic!("expected fan cmd, got {other:?}"),
    }

    // Invalid fan direction & invalid preset_mode fail without queueing commands
    assert!(
        hass.call_service(
            "fan",
            "set_direction",
            call_data(json!({"entity_id": "fan.legacy_node_old_fan", "direction": "sideways"})),
            None,
            false,
            None,
        )
        .await
        .is_err()
    );
    assert!(
        hass.call_service(
            "fan",
            "set_preset_mode",
            call_data(json!({"entity_id": "fan.legacy_node_old_fan", "preset_mode": "Turbo"})),
            None,
            false,
            None,
        )
        .await
        .is_err()
    );
    assert!(rx.try_recv().is_err());

    // Lock states (UNLOCKING=5, OPENING=6 -> unlocked) + code validation + open not supported
    nodes.on_state(proto::EntityState::Lock(proto::LockState {
        key: 3,
        state: 5, // UNLOCKING
        ..Default::default()
    }));
    assert_eq!(
        hass.states()
            .get(&ha_core::EntityId::parse("lock.legacy_node_pin_lock").unwrap())
            .unwrap()
            .state
            .as_str(),
        "unlocking"
    );
    nodes.on_state(proto::EntityState::Lock(proto::LockState {
        key: 3,
        state: 6, // OPENING -> EsphomeLock exposes unlocked
        ..Default::default()
    }));
    assert_eq!(
        hass.states()
            .get(&ha_core::EntityId::parse("lock.legacy_node_pin_lock").unwrap())
            .unwrap()
            .state
            .as_str(),
        "unlocked"
    );
    // Wrong code format rejected before sending command
    assert!(
        hass.call_service(
            "lock",
            "unlock",
            call_data(json!({"entity_id": "lock.legacy_node_pin_lock", "code": "abc"})),
            None,
            false,
            None,
        )
        .await
        .is_err()
    );
    // lock.open rejected because supports_open = false
    assert!(
        hass.call_service(
            "lock",
            "open",
            call_data(json!({"entity_id": "lock.legacy_node_pin_lock", "code": "1234"})),
            None,
            false,
            None,
        )
        .await
        .is_err()
    );
    assert!(rx.try_recv().is_err());

    // Reconnect with empty entity list removes stale cover, fan, and lock from registry & state machine
    let (tx2, _rx2) = mpsc::channel::<Command>(16);
    nodes.on_connect("127.0.0.1", (1, 10), &dev, listing(vec![]), tx2);
    assert!(registry.snapshot().entities.is_empty());
    for eid in [
        "cover.legacy_node_old_shade",
        "fan.legacy_node_old_fan",
        "lock.legacy_node_pin_lock",
    ] {
        assert!(
            hass.states()
                .get(&ha_core::EntityId::parse(eid).unwrap())
                .is_none()
        );
    }
}

#[tokio::test(start_paused = true)]
async fn event_reconnect_recovers_the_last_press_without_triggering_another() {
    let v: Value = serde_json::from_str(DEVICE_VECTORS).unwrap();
    let v = &v["plaintext_device"];
    let hass = Hass::with_clock(
        SimulatedClock::new(v["event"]["occurred"].as_str().unwrap().parse().unwrap()).clock(),
    );
    let registry = Registry::in_memory(&hass, Registries::default());
    let components = Components::new(&hass, registry.clone(), Profiles::default());
    let mut entities = super::entity::NodeEntities::new(components, "entry".into(), false);
    let fixture = plaintext_node();
    let device = proto::DeviceInfoResponse::decode(&fixture.device_info_pb).unwrap();
    let (mid, data) = fixture
        .entities
        .iter()
        .find(|(mid, _)| *mid == msg::LIST_ENTITIES_EVENT_RESPONSE)
        .unwrap();
    let info = proto::EntityInfo::decode(*mid, data).unwrap().unwrap();
    let (tx, _rx) = mpsc::channel(1);
    entities.on_connect(
        "127.0.0.1",
        (1, 10),
        &device,
        listing(vec![info.clone()]),
        tx.clone(),
    );
    let id = ha_core::EntityId::parse("event.study_desk_sub_keypad").unwrap();
    let report = |kind: &str| {
        proto::EntityState::Event(proto::EventState {
            key: 13001,
            device_id: 101,
            event_type: kind.into(),
        })
    };
    entities.on_state(report("hold"));
    let last = hass.states().get(&id).unwrap();
    assert_eq!(last.state.as_str(), v["event"]["state"]);
    entities.on_disconnect(false, false);
    tokio::time::advance(std::time::Duration::from_secs(5)).await;
    entities.on_connect(
        "127.0.0.1",
        (1, 10),
        &device,
        listing(vec![info]),
        tx.clone(),
    );
    entities.on_state(report("invalid"));
    let back = hass.states().get(&id).unwrap();
    assert_eq!(back.state, last.state);
    assert_eq!(
        json!(back.attributes),
        v["after_reconnect"][id.as_str()]["attributes"]
    );
    entities.on_connect("127.0.0.1", (1, 10), &device, listing(vec![]), tx);
    assert!(hass.states().get(&id).is_none());
    assert!(registry.snapshot().entities.is_empty());
    assert!(hass.restore().extra_data_now(id.as_str()).is_none());
}

#[tokio::test(start_paused = true)]
async fn sleep_and_repeated_reports_match_ha() {
    use proto::{EntityInfo, EntityState};
    let cases: Vec<Value> = serde_json::from_str(include_str!("vectors/reports.json")).unwrap();
    let fixture = plaintext_node();
    for case in cases {
        let hass =
            Hass::with_clock(SimulatedClock::new("2026-06-01T00:00:00Z".parse().unwrap()).clock());
        let registry = Registry::in_memory(&hass, Registries::default());
        let components = Components::new(&hass, registry, Profiles::default());
        let mut node = super::entity::NodeEntities::new(components, "entry".into(), false);
        let mut device = proto::DeviceInfoResponse::decode(&fixture.device_info_pb).unwrap();
        device.has_deep_sleep = case["deep_sleep"].as_bool().unwrap();
        let (tx, _rx) = mpsc::channel(1);
        let connect = |node: &mut super::entity::NodeEntities| {
            let mut infos: Vec<_> = fixture
                .entities
                .iter()
                .filter_map(|(mid, data)| {
                    let mut info = EntityInfo::decode(*mid, data).unwrap()?;
                    match &mut info {
                        EntityInfo::Sensor(s) => s.force_update = s.key == 1002,
                        EntityInfo::BinarySensor(_) | EntityInfo::Event(_) => {}
                        _ => return None,
                    }
                    Some(info)
                })
                .collect();
            // List the same sensor key on the main device and its child.
            for device_id in [0, 101] {
                infos.push(EntityInfo::Sensor(proto::SensorInfo {
                    device_id,
                    key: 6,
                    name: "Shared".into(),
                    disabled_by_default: device_id != 0 && case["child_enabled"] == false,
                    object_id: "shared".into(),
                    ..Default::default()
                }));
            }
            node.on_connect("127.0.0.1", (1, 10), &device, listing(infos), tx.clone());
        };
        connect(&mut node);
        let get = |id: &str| {
            hass.states()
                .get(&ha_core::EntityId::parse(id).unwrap())
                .unwrap()
        };
        let sensor = |key| {
            EntityState::Sensor(proto::SensorState {
                key,
                state: 10.0,
                ..Default::default()
            })
        };
        let motion = "binary_sensor.living_room_living_room_node_motion";
        let packets = [
            (
                2,
                motion,
                EntityState::BinarySensor(proto::BinarySensorState {
                    key: 3001,
                    state: true,
                    ..Default::default()
                }),
            ),
            (
                3,
                "sensor.living_room_living_room_node_temperature",
                sensor(1001),
            ),
            (
                4,
                "sensor.living_room_living_room_node_total_energy",
                sensor(1002),
            ),
            (
                5,
                "event.study_desk_sub_keypad",
                EntityState::Event(proto::EventState {
                    key: 13001,
                    device_id: 101,
                    event_type: "hold".into(),
                }),
            ),
        ];
        let mut reports = Vec::new();
        for batch in 0..3 {
            if batch == 2 {
                node.on_disconnect(false, case["expected"].as_bool().unwrap());
                assert_eq!(get(motion).state.as_str(), case["contact"]);
                assert_eq!(
                    get("binary_sensor.living_room_living_room_node_status")
                        .state
                        .as_str(),
                    case["status"]
                );
                connect(&mut node);
                if let Some(expected) = case.get("second_sleep") {
                    node.on_disconnect(false, true);
                    assert_eq!(get(motion).state.as_str(), expected);
                    connect(&mut node);
                }
            }
            for (key, id, packet) in &packets {
                tokio::time::advance(Duration::from_secs(1)).await;
                node.on_state(packet.clone());
                if get(id).last_reported.get() == hass.clock().now() {
                    reports.push(*key);
                }
            }
        }
        assert_eq!(json!(reports), case["reports"]);
        let mut shared = Vec::new();
        for device_id in [0, 101, 101, 0, 0, 101] {
            tokio::time::advance(Duration::from_secs(1)).await;
            node.on_state(EntityState::Sensor(proto::SensorState {
                device_id,
                key: 6,
                state: 10.0,
                ..Default::default()
            }));
            if device_id != 0 && case["child_enabled"] == false {
                assert!(
                    hass.states()
                        .get(&ha_core::EntityId::parse("sensor.study_desk_sub_shared").unwrap())
                        .is_none()
                );
                continue;
            }
            let id = if device_id == 0 {
                "sensor.living_room_living_room_node_shared"
            } else {
                "sensor.study_desk_sub_shared"
            };
            if get(id).last_reported.get() == hass.clock().now() {
                shared.push(device_id);
            }
        }
        assert_eq!(json!(shared), case["shared"]);
    }
}

#[tokio::test(start_paused = true)]
async fn sleeping_platforms_keep_readings_but_refuse_commands() {
    let hass =
        Hass::with_clock(SimulatedClock::new("2026-06-01T00:00:00Z".parse().unwrap()).clock());
    let registry = Registry::in_memory(&hass, Registries::default());
    let components = Components::new(&hass, registry, Profiles::default());
    let mut node = super::entity::NodeEntities::new(components, "entry".into(), false);
    let mut fixture = plaintext_node();
    for (json, case) in [
        (include_str!("vectors/climate.json"), "metric"),
        (include_str!("vectors/media_player.json"), "current"),
    ] {
        let vectors: Value = serde_json::from_str(json).unwrap();
        fixture
            .entities
            .push(climate::packets(&vectors[case]["entities"]).remove(0));
        fixture
            .initial_states
            .push(climate::packets(&vectors[case]["states"]).remove(0));
    }
    let mut device = proto::DeviceInfoResponse::decode(&fixture.device_info_pb).unwrap();
    device.has_deep_sleep = true;
    let (tx, mut rx) = mpsc::channel(4);
    let connect = |node: &mut super::entity::NodeEntities| {
        let mut list = listing(
            fixture
                .entities
                .iter()
                .filter_map(|(mid, data)| proto::EntityInfo::decode(*mid, data).unwrap())
                .collect(),
        );
        list.services.push(proto::UserService {
            name: "wake".into(),
            key: 1,
            ..Default::default()
        });
        node.on_connect("127.0.0.1", (1, 14), &device, list, tx.clone());
    };
    let report = |node: &mut super::entity::NodeEntities| {
        for (mid, data) in &fixture.initial_states {
            node.on_state(proto::EntityState::decode(*mid, data).unwrap().unwrap());
        }
    };
    connect(&mut node);
    report(&mut node);
    let first = hass.states().all();
    let now = hass.clock().now();
    // The fixture includes every platform, including text sensors under sensor.
    assert_eq!(
        first
            .iter()
            .map(|s| s.entity_id.domain())
            .collect::<std::collections::HashSet<_>>()
            .len(),
        13
    );
    tokio::time::advance(Duration::from_secs(1)).await;
    report(&mut node);
    for s in &first {
        let current = hass.states().get(&s.entity_id).unwrap();
        assert_eq!(
            current.last_reported.get(),
            now,
            "duplicate {}",
            s.entity_id
        );
    }
    for _ in 0..2 {
        node.on_disconnect(false, true);
        for s in &first {
            let current = hass.states().get(&s.entity_id).unwrap();
            if s.entity_id.as_str().ends_with("_status") {
                assert_eq!(current.state.as_str(), "off");
            } else {
                assert_eq!(current.state, s.state, "{}", s.entity_id);
                assert_eq!(current.attributes, s.attributes, "{}", s.entity_id);
            }
        }
        for (domain, service, data) in [
            (
                "switch",
                "turn_on",
                json!({"entity_id":"switch.living_room_living_room_node_relay"}),
            ),
            (DOMAIN, "livingroom_node_wake", json!({})),
        ] {
            let err = hass
                .call_service(
                    domain,
                    service,
                    data.as_object().unwrap().clone(),
                    None,
                    false,
                    None,
                )
                .await
                .unwrap_err();
            assert!(err.to_string().contains("Not connected"), "{err}");
        }
        assert!(rx.try_recv().is_err());
        connect(&mut node);
    }
    tokio::time::advance(Duration::from_secs(1)).await;
    report(&mut node);
    for s in &first {
        if !matches!(s.entity_id.domain(), "event" | "button") {
            assert_eq!(
                hass.states().get(&s.entity_id).unwrap().last_reported.get(),
                hass.clock().now(),
                "{}",
                s.entity_id
            );
        }
    }
}
