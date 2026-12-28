//! ESPHome Native API framing: plaintext (`0x00`, varuint len, varuint type,
//! payload) and Noise (`0x01`, 16-bit big-endian len, encrypted
//! `[type:be16, len:be16, payload]`), mirroring
//! `aioesphomeapi/_frame_helper/{plain_text,noise}.py`.

use super::noise::{self, NoiseError, Transport};
use super::proto;
use std::fmt;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// `MAX_PLAINTEXT_FRAME_SIZE` in `aioesphomeapi/_frame_helper/plain_text.py`.
pub const MAX_FRAME_SIZE: usize = 65535;
/// The longest payload that fits a Noise frame too, with its 4-byte header
/// and 16-byte tag.
pub const MAX_PAYLOAD: usize = MAX_FRAME_SIZE - 20;
/// `_MAX_VARUINT_BYTES`: cap varuints at 4 bytes (28 bits).
const MAX_VARUINT_BYTES: usize = 4;

const NOISE_HELLO: [u8; 3] = [0x01, 0x00, 0x00];

/// Transport / handshake error classified to match `aioesphomeapi/core.py`.
#[derive(Debug)]
pub enum FrameError {
    Io(std::io::Error),
    RequiresEncryption,
    EncryptionPlaintext,
    InvalidEncryptionKey {
        server_name: Option<String>,
        server_mac: Option<String>,
    },
    BadName {
        expected: String,
        received: String,
    },
    BadMac {
        expected: String,
        received: String,
    },
    Handshake(String),
    Protocol(String),
    Closed,
}

impl fmt::Display for FrameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "I/O error: {e}"),
            Self::RequiresEncryption => f.write_str("Connection requires encryption"),
            Self::EncryptionPlaintext => f.write_str("The device is using plaintext protocol"),
            Self::InvalidEncryptionKey { .. } => f.write_str("Invalid encryption key"),
            Self::BadName { expected, received } => {
                write!(f, "Expected '{expected}' but server sent '{received}'")
            }
            Self::BadMac { expected, received } => {
                write!(f, "Expected MAC '{expected}' but server sent '{received}'")
            }
            Self::Handshake(msg) => write!(f, "Handshake failure: {msg}"),
            Self::Protocol(msg) => write!(f, "Protocol error: {msg}"),
            Self::Closed => f.write_str("Connection closed"),
        }
    }
}

impl std::error::Error for FrameError {}

impl From<std::io::Error> for FrameError {
    fn from(e: std::io::Error) -> Self {
        if matches!(
            e.kind(),
            std::io::ErrorKind::UnexpectedEof
                | std::io::ErrorKind::ConnectionReset
                | std::io::ErrorKind::BrokenPipe
        ) {
            Self::Closed
        } else {
            Self::Io(e)
        }
    }
}

/// Sanitize a peer-supplied label for logs (`safe_label_str` in `_sanitize.py`).
fn sanitize_label(s: &str, max_len: usize) -> String {
    s.chars()
        .filter(|c| !c.is_control())
        .take(max_len)
        .collect()
}

/// Metadata learned during Noise `ServerHello` (when encrypted).
#[derive(Debug, Clone, Default)]
pub struct ServerHello {
    pub name: Option<String>,
    pub mac: Option<String>,
}

enum Mode {
    Plaintext,
    Noise(Box<Transport>),
}

/// Framed ESPHome stream over any `AsyncRead + AsyncWrite + Unpin + Send`.
pub struct Framed<S> {
    stream: S,
    mode: Mode,
    /// Persistent inbound buffer so `read_packet` is strictly cancel-safe in `tokio::select!`.
    read_buf: Vec<u8>,
    read_pos: usize,
    /// Reusable write scratch buffer to avoid per-packet allocations.
    write_buf: Vec<u8>,
    /// Set if an outbound write was interrupted/timed out mid-frame so callers
    /// never append a second packet onto a partially written stream.
    write_dirty: bool,
    /// Reusable Noise plaintext scratch buffer.
    noise_buf: Vec<u8>,
}

impl<S: AsyncRead + AsyncWrite + Unpin + Send> Framed<S> {
    /// Open a plaintext framed stream (no handshake frames).
    pub fn plaintext(stream: S) -> Self {
        Self {
            stream,
            mode: Mode::Plaintext,
            read_buf: Vec::with_capacity(512),
            read_pos: 0,
            write_buf: Vec::with_capacity(256),
            write_dirty: false,
            noise_buf: Vec::new(),
        }
    }

    /// Perform the ESPHome Noise handshake (`Noise_NNpsk0_25519_ChaChaPoly_SHA256`)
    /// and return the ready encrypted stream along with `ServerHello` metadata.
    pub async fn connect_noise(
        mut stream: S,
        noise_psk: &str,
        expected_name: Option<&str>,
        expected_mac: Option<&str>,
    ) -> Result<(Self, ServerHello), FrameError> {
        let psk = noise::decode_psk(noise_psk).map_err(|_| FrameError::InvalidEncryptionKey {
            server_name: None,
            server_mac: None,
        })?;
        let (initiator, msg1) =
            noise::Initiator::start(psk).map_err(|e| FrameError::Handshake(e.to_string()))?;

        // Send ClientHello (\x01\x00\x00) + handshake message 1 (\x01 len \x00 msg1).
        let frame_len = msg1.len() + 1;
        let mut out = Vec::with_capacity(3 + 3 + frame_len);
        out.extend_from_slice(&NOISE_HELLO);
        out.push(0x01);
        out.extend_from_slice(&(frame_len as u16).to_be_bytes());
        out.push(0x00);
        out.extend_from_slice(&msg1);
        stream.write_all(&out).await?;
        stream.flush().await?;

        // Read ServerHello frame.
        let hello_frame = read_noise_raw_frame(&mut stream).await?;
        if hello_frame.is_empty() {
            return Err(FrameError::Handshake("ServerHello is empty".into()));
        }
        if hello_frame[0] != 0x01 {
            return Err(FrameError::Handshake(format!(
                "Unknown protocol selected by server {}",
                hello_frame[0]
            )));
        }

        let mut server_hello = ServerHello::default();
        if let Some(name_end) = hello_frame[1..].iter().position(|&b| b == 0) {
            let name_raw = String::from_utf8_lossy(&hello_frame[1..1 + name_end]);
            let name_clean = sanitize_label(&name_raw, 128);
            server_hello.name = Some(name_clean.clone());
            if let Some(exp) = expected_name
                && exp != name_raw
            {
                return Err(FrameError::BadName {
                    expected: exp.to_owned(),
                    received: name_clean,
                });
            }
            let mac_start = 1 + name_end + 1;
            if mac_start < hello_frame.len()
                && let Some(mac_end) = hello_frame[mac_start..].iter().position(|&b| b == 0)
            {
                let mac_raw = String::from_utf8_lossy(&hello_frame[mac_start..mac_start + mac_end]);
                let mac_clean = sanitize_label(&mac_raw, 64);
                server_hello.mac = Some(mac_clean.clone());
                if let Some(exp_mac) = expected_mac
                    && exp_mac != mac_raw
                {
                    return Err(FrameError::BadMac {
                        expected: exp_mac.to_owned(),
                        received: mac_clean,
                    });
                }
            }
        }

        // Read ServerHandshake frame.
        let hs_frame = read_noise_raw_frame(&mut stream).await?;
        if hs_frame.is_empty() {
            return Err(FrameError::Handshake("Handshake frame is empty".into()));
        }
        if hs_frame[0] != 0x00 {
            let explanation_raw = String::from_utf8_lossy(&hs_frame[1..]);
            if explanation_raw == "Handshake MAC failure" {
                return Err(FrameError::InvalidEncryptionKey {
                    server_name: server_hello.name,
                    server_mac: server_hello.mac,
                });
            }
            return Err(FrameError::Handshake(sanitize_label(&explanation_raw, 256)));
        }

        let transport = initiator.finish(&hs_frame[1..]).map_err(|e| match e {
            NoiseError::InvalidTag => FrameError::InvalidEncryptionKey {
                server_name: server_hello.name.clone(),
                server_mac: server_hello.mac.clone(),
            },
            other => FrameError::Handshake(other.to_string()),
        })?;

        Ok((
            Self {
                stream,
                mode: Mode::Noise(Box::new(transport)),
                read_buf: Vec::with_capacity(512),
                read_pos: 0,
                write_buf: Vec::with_capacity(256),
                write_dirty: false,
                noise_buf: Vec::with_capacity(256),
            },
            server_hello,
        ))
    }

    /// Encode and write one `(msg_type, payload)` packet without flushing yet.
    pub fn queue_packet(&mut self, msg_type: u32, payload: &[u8]) -> Result<(), FrameError> {
        if payload.len() > MAX_FRAME_SIZE {
            return Err(FrameError::Protocol(
                "outbound payload exceeds 65535 bytes".into(),
            ));
        }
        match &mut self.mode {
            Mode::Plaintext => {
                self.write_buf.push(0x00);
                proto::push_varuint(&mut self.write_buf, payload.len() as u32);
                proto::push_varuint(&mut self.write_buf, msg_type);
                self.write_buf.extend_from_slice(payload);
            }
            Mode::Noise(transport) => {
                let ty = u16::try_from(msg_type)
                    .map_err(|_| FrameError::Protocol("message type overflows u16".into()))?;
                let len = u16::try_from(payload.len())
                    .map_err(|_| FrameError::Protocol("payload overflows u16".into()))?;
                self.noise_buf.clear();
                self.noise_buf.extend_from_slice(&ty.to_be_bytes());
                self.noise_buf.extend_from_slice(&len.to_be_bytes());
                self.noise_buf.extend_from_slice(payload);
                transport
                    .encrypt
                    .encrypt_in_place(&mut self.noise_buf)
                    .map_err(|e| FrameError::Protocol(e.to_string()))?;
                let ct_len = u16::try_from(self.noise_buf.len()).map_err(|_| {
                    FrameError::Protocol("encrypted frame exceeds 65535 bytes".into())
                })?;
                self.write_buf.push(0x01);
                self.write_buf.extend_from_slice(&ct_len.to_be_bytes());
                self.write_buf.extend_from_slice(&self.noise_buf);
            }
        }
        Ok(())
    }

    /// Whether a previous write was interrupted mid-frame (caller must drop the stream).
    pub fn is_write_dirty(&self) -> bool {
        self.write_dirty
    }

    /// Flush all queued packets in a single write.
    pub async fn flush(&mut self) -> Result<(), FrameError> {
        if self.write_buf.is_empty() {
            return Ok(());
        }
        // Mark dirty before awaiting so if this future is cancelled (e.g. write
        // timeout), the stream is known to hold a partial frame and `write_buf`
        // is not replayed by a subsequent call.
        self.write_dirty = true;
        let buf = std::mem::take(&mut self.write_buf);
        let res = self.stream.write_all(&buf).await;
        // Reuse the allocation on the next call.
        self.write_buf = buf;
        self.write_buf.clear();
        res?;
        self.stream.flush().await?;
        self.write_dirty = false;
        Ok(())
    }

    /// Queue and immediately flush one packet.
    pub async fn send_packet(&mut self, msg_type: u32, payload: &[u8]) -> Result<(), FrameError> {
        self.queue_packet(msg_type, payload)?;
        self.flush().await
    }

    /// Try to decode one complete packet from `self.read_buf[self.read_pos..]`.
    /// Leaves `self.read_pos` untouched if the frame is incomplete.
    fn try_decode(&mut self, out: &mut Vec<u8>) -> Result<Option<u32>, FrameError> {
        let buf = &self.read_buf[self.read_pos..];
        if buf.is_empty() {
            return Ok(None);
        }
        match &mut self.mode {
            Mode::Plaintext => {
                let mut pos = 0;
                let Some((preamble, n)) = peek_varuint(&buf[pos..])? else {
                    return Ok(None);
                };
                if preamble != 0x00 {
                    if preamble == 0x01 {
                        return Err(FrameError::RequiresEncryption);
                    }
                    return Err(FrameError::Protocol(format!(
                        "Invalid preamble 0x{preamble:02x}"
                    )));
                }
                pos += n;
                let Some((length_u32, n)) = peek_varuint(&buf[pos..])? else {
                    return Ok(None);
                };
                let length = length_u32 as usize;
                if length > MAX_FRAME_SIZE {
                    return Err(FrameError::Protocol(format!(
                        "frame length {length} exceeds {MAX_FRAME_SIZE}-byte limit"
                    )));
                }
                pos += n;
                let Some((msg_type, n)) = peek_varuint(&buf[pos..])? else {
                    return Ok(None);
                };
                pos += n;
                if buf.len() - pos < length {
                    return Ok(None);
                }
                out.clear();
                out.extend_from_slice(&buf[pos..pos + length]);
                self.read_pos += pos + length;
                Ok(Some(msg_type))
            }
            Mode::Noise(transport) => {
                if buf[0] != 0x01 {
                    if buf[0] == 0x00 {
                        return Err(FrameError::EncryptionPlaintext);
                    }
                    return Err(FrameError::Protocol(format!(
                        "Marker byte invalid: {}",
                        buf[0]
                    )));
                }
                if buf.len() < 3 {
                    return Ok(None);
                }
                let flen = u16::from_be_bytes([buf[1], buf[2]]) as usize;
                if buf.len() - 3 < flen {
                    return Ok(None);
                }
                out.clear();
                out.extend_from_slice(&buf[3..3 + flen]);
                self.read_pos += 3 + flen;
                transport
                    .decrypt
                    .decrypt_in_place(out)
                    .map_err(|e| FrameError::Protocol(format!("Encryption error: {e}")))?;
                if out.len() < 4 {
                    return Err(FrameError::Protocol(format!(
                        "Decrypted message too short: {} bytes",
                        out.len()
                    )));
                }
                let msg_type = u32::from(u16::from_be_bytes([out[0], out[1]]));
                // Match `aioesphomeapi/_frame_helper/noise.py`: pass all decrypted
                // bytes after the 4-byte header to the protobuf decoder.
                let payload_len = out.len() - 4;
                out.copy_within(4.., 0);
                out.truncate(payload_len);
                Ok(Some(msg_type))
            }
        }
    }

    /// Read the next `(msg_type, payload)` into `out` (reusing `out`'s allocation).
    ///
    /// Strictly cancel-safe: partial frames remain buffered in `self.read_buf`
    /// if the future is dropped in `tokio::select!`.
    pub async fn read_packet(&mut self, out: &mut Vec<u8>) -> Result<u32, FrameError> {
        loop {
            if let Some(msg_type) = self.try_decode(out)? {
                if self.read_pos == self.read_buf.len() {
                    self.read_buf.clear();
                    self.read_pos = 0;
                    if self.read_buf.capacity() > MAX_FRAME_SIZE + 1024 {
                        self.read_buf.shrink_to(4096);
                    }
                } else if self.read_pos >= 4096 {
                    self.read_buf.drain(..self.read_pos);
                    self.read_pos = 0;
                }
                return Ok(msg_type);
            }
            if self.read_pos > 0 {
                self.read_buf.drain(..self.read_pos);
                self.read_pos = 0;
            }
            let mut chunk = [0u8; 8192];
            let n = self.stream.read(&mut chunk).await?;
            if n == 0 {
                return Err(FrameError::Closed);
            }
            self.read_buf.extend_from_slice(&chunk[..n]);
        }
    }
}

fn peek_varuint(buf: &[u8]) -> Result<Option<(u32, usize)>, FrameError> {
    let mut res = 0u32;
    let mut shift = 0u32;
    let limit = buf.len().min(MAX_VARUINT_BYTES);
    for (i, &b) in buf[..limit].iter().enumerate() {
        res |= u32::from(b & 0x7F) << shift;
        if b & 0x80 == 0 {
            return Ok(Some((res, i + 1)));
        }
        shift += 7;
    }
    if buf.len() >= MAX_VARUINT_BYTES {
        return Err(FrameError::Protocol(format!(
            "varuint exceeds {MAX_VARUINT_BYTES}-byte limit"
        )));
    }
    Ok(None)
}

async fn read_noise_raw_frame<S: AsyncRead + Unpin>(stream: &mut S) -> Result<Vec<u8>, FrameError> {
    let mut hdr = [0u8; 3];
    stream.read_exact(&mut hdr).await?;
    if hdr[0] != 0x01 {
        if hdr[0] == 0x00 {
            return Err(FrameError::EncryptionPlaintext);
        }
        return Err(FrameError::Protocol(format!(
            "Marker byte invalid: {}",
            hdr[0]
        )));
    }
    let flen = u16::from_be_bytes([hdr[1], hdr[2]]) as usize;
    let mut buf = vec![0u8; flen];
    if flen > 0 {
        stream.read_exact(&mut buf).await?;
    }
    Ok(buf)
}
