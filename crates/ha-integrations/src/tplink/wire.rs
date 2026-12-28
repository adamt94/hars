//! Local transports: XOR over TCP 9999 (older Kasa), AES and KLAP over
//! HTTP (newer Kasa, and Tapo). All carry JSON. Checked against
//! python-kasa 0.10.2's bytes (`vectors/crypto.json`), and written from the
//! protocols, not from its GPL code.
//!
//! A [`Link`] belongs to one device; its user sends one request at a time.
//! No error or log here has a credential, a hash of one, a cookie, a key or
//! a request's text in it.

mod aes_http;
pub(super) use aes_http::login_params;

use aes::cipher::{BlockModeDecrypt, BlockModeEncrypt, KeyIvInit, block_padding::Pkcs7};
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use md5::Digest;
use serde_json::Value;
use std::sync::OnceLock;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::Instant;

/// HA's `CONNECT_TIMEOUT`, for each step of a request.
const TIMEOUT: Duration = Duration::from_secs(5);
/// python-kasa's `BACKOFF_SECONDS_AFTER_TIMEOUT`.
const BACKOFF: Duration = Duration::from_secs(1);
/// A request is tried again this often.
const RETRIES: u32 = 3;
/// The longest reply taken: a full strip's is some 10 KB.
const MAX_REPLY: usize = 1 << 20;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// The device wants (other) credentials.
    Auth(String),
    /// It timed out or returned a transient error requiring backoff.
    Timeout(String),
    /// The connection failed, or its session ended.
    Connection(String),
    /// It answered with an error, or with something else than expected.
    Device(String),
    /// It is a device, or speaks a protocol, that `hars` doesn't run.
    Unsupported(String),
}

impl Error {
    async fn backoff(&self) {
        if matches!(self, Self::Timeout(_)) {
            tokio::time::sleep(BACKOFF).await;
        }
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (Self::Auth(s)
        | Self::Timeout(s)
        | Self::Connection(s)
        | Self::Device(s)
        | Self::Unsupported(s)) = self;
        f.write_str(s)
    }
}

/// A TP-Link account, kept only in memory. Its `Debug` says nothing.
#[derive(Clone, PartialEq, Eq)]
pub struct Credentials {
    pub username: String,
    pub password: String,
}

impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Credentials(..)")
    }
}

// ---- XOR ----

/// The autokey cipher: each byte's key is the cipher byte before it.
pub fn xor(plain: &[u8]) -> Vec<u8> {
    let mut key = 171;
    plain
        .iter()
        .map(|b| {
            key ^= b;
            key
        })
        .collect()
}

pub fn unxor(cipher: &[u8]) -> Vec<u8> {
    let mut key = 171;
    cipher
        .iter()
        .map(|b| std::mem::replace(&mut key, *b) ^ b)
        .collect()
}

pub struct Xor {
    host: String,
    port: u16,
    stream: Option<TcpStream>,
}

impl Xor {
    async fn exchange(&mut self, request: &str) -> Result<Vec<u8>, Error> {
        let at = format!("{}:{}", self.host, self.port);
        let slow = |_| Error::Timeout(format!("No answer from {at} in time"));
        let lost = |e: std::io::Error| Error::Connection(format!("Can't connect to {at}: {e}"));
        // Taken out while a request is under way: one that is given up on
        // (the entry was stopped, or it took too long) closes the
        // connection, so its late reply is never taken for the next one's.
        let mut stream = match self.stream.take() {
            Some(stream) => stream,
            None => {
                let to = TcpStream::connect((self.host.as_str(), self.port));
                let stream = tokio::time::timeout(TIMEOUT, to)
                    .await
                    .map_err(slow)?
                    .map_err(lost)?;
                let _ = stream.set_nodelay(true);
                stream
            }
        };
        let mut frame = Vec::with_capacity(4 + request.len());
        frame.extend_from_slice(&(request.len() as u32).to_be_bytes());
        frame.extend_from_slice(&xor(request.as_bytes()));
        let reply = async {
            stream.write_all(&frame).await?;
            let size = stream.read_u32().await? as usize;
            if size > MAX_REPLY {
                return Err(std::io::Error::other("the reply is too long"));
            }
            let mut reply = vec![0; size];
            stream.read_exact(&mut reply).await?;
            Ok(reply)
        };
        let reply = tokio::time::timeout(TIMEOUT, reply)
            .await
            .map_err(slow)?
            .map_err(lost)?;
        self.stream = Some(stream);
        Ok(unxor(&reply))
    }
}

// ---- KLAP ----

/// The two ways a device mixes its credentials and the seeds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Version {
    /// The IOT family's.
    V1,
    /// The SMART family's.
    V2,
}

/// The accounts a device answers to before it is tied to one: TP-Link's
/// setup accounts for Kasa and Tapo devices, and none at all.
pub(super) const SETUP_ACCOUNTS: [(&str, &str); 4] = [
    ("a2FzYUB0cC1saW5rLm5ldA==", "a2FzYVNldHVw"),
    ("YWRtaW4=", "MjEyMzJmMjk3YTU3YTVhNzQzODk0YTBlNGE4MDFmYzM="),
    ("dGVzdEB0cC1saW5rLm5ldA==", "dGVzdA=="),
    ("YWRtaW4=", "YWRtaW4="),
];

fn sha256(parts: &[&[u8]]) -> [u8; 32] {
    let mut h = sha2::Sha256::new();
    for part in parts {
        h.update(part);
    }
    h.finalize().into()
}

impl Version {
    pub fn auth(self, username: &str, password: &str) -> Vec<u8> {
        match self {
            Self::V1 => {
                let mut h = md5::Md5::new();
                h.update(md5::Md5::digest(username));
                h.update(md5::Md5::digest(password));
                h.finalize().to_vec()
            }
            Self::V2 => {
                let sha1 = |s: &str| {
                    ring::digest::digest(&ring::digest::SHA1_FOR_LEGACY_USE_ONLY, s.as_bytes())
                };
                sha256(&[sha1(username).as_ref(), sha1(password).as_ref()]).to_vec()
            }
        }
    }

    pub fn handshake1(self, local: &[u8], remote: &[u8], auth: &[u8]) -> [u8; 32] {
        match self {
            Self::V1 => sha256(&[local, auth]),
            Self::V2 => sha256(&[local, remote, auth]),
        }
    }

    pub fn handshake2(self, local: &[u8], remote: &[u8], auth: &[u8]) -> [u8; 32] {
        match self {
            Self::V1 => sha256(&[remote, auth]),
            Self::V2 => sha256(&[remote, local, auth]),
        }
    }
}

/// What a finished handshake gives: the keys, and the counter that is part
/// of each request's IV and signature.
pub struct Session {
    key: [u8; 16],
    iv: [u8; 12],
    sig: [u8; 28],
    pub seq: i32,
}

impl Session {
    pub fn new(local: &[u8], remote: &[u8], auth: &[u8]) -> Self {
        let derive = |label: &[u8]| sha256(&[label, local, remote, auth]);
        let (key, iv, sig) = (derive(b"lsk"), derive(b"iv"), derive(b"ldk"));
        Self {
            key: std::array::from_fn(|i| key[i]),
            iv: std::array::from_fn(|i| iv[i]),
            sig: std::array::from_fn(|i| sig[i]),
            seq: i32::from_be_bytes([iv[28], iv[29], iv[30], iv[31]]),
        }
    }

    fn iv(&self) -> [u8; 16] {
        let mut iv = [0; 16];
        iv[..12].copy_from_slice(&self.iv);
        iv[12..].copy_from_slice(&self.seq.to_be_bytes());
        iv
    }

    /// The next request's body; its `seq` goes in the URL.
    pub fn encrypt(&mut self, text: &[u8]) -> Vec<u8> {
        self.seq = self.seq.wrapping_add(1);
        let cipher = cbc::Encryptor::<aes::Aes128>::new(&self.key.into(), &self.iv().into())
            .encrypt_padded_vec::<Pkcs7>(text);
        let sig = sha256(&[&self.sig, &self.seq.to_be_bytes(), &cipher]);
        [&sig[..], &cipher].concat()
    }

    /// A reply to the last request: a 32-byte signature, then the text.
    pub fn decrypt(&self, reply: &[u8]) -> Option<Vec<u8>> {
        cbc::Decryptor::<aes::Aes128>::new(&self.key.into(), &self.iv().into())
            .decrypt_padded_vec::<Pkcs7>(reply.get(32..)?)
            .ok()
    }
}

struct Active {
    session: Session,
    cookie: String,
    until: Instant,
}

pub struct Klap {
    host: String,
    url: String,
    version: Version,
    /// The hash of the entry's credentials, if it has any.
    auth: Option<Vec<u8>>,
    active: Option<Active>,
}

/// One HTTP client for every KLAP and AES device: it keeps a connection to each.
fn http() -> Result<&'static ha_http::Client, Error> {
    static CLIENT: OnceLock<ha_http::Client> = OnceLock::new();
    if let Some(client) = CLIENT.get() {
        return Ok(client);
    }
    let client = ha_http::Client::builder("hars")
        .build()
        .map_err(|e| Error::Connection(e.to_string()))?
        .with_timeouts(TIMEOUT, TIMEOUT)
        .with_max_body(MAX_REPLY);
    Ok(CLIENT.get_or_init(|| client))
}

impl Klap {
    async fn post(
        &self,
        path: &str,
        cookie: Option<&str>,
        body: Vec<u8>,
    ) -> Result<ha_http::Response, Error> {
        use ha_http::header;
        let mut headers = vec![(header::CONTENT_TYPE, "application/octet-stream".to_owned())];
        headers.extend(cookie.map(|c| (header::COOKIE, c.to_owned())));
        let url = format!("{}{path}", self.url);
        let host = &self.host;
        http()?
            .request(ha_http::Method::POST, &url, &headers, Some(body.into()))
            .await
            .map_err(|e| match e {
                ha_http::Error::Timeout(_) => {
                    Error::Timeout(format!("No answer from {host} in time"))
                }
                // The URL has the counter in it; the reason is enough.
                ha_http::Error::Url(_) => {
                    Error::Connection(format!("Not a device's address: {host}"))
                }
                e => Error::Connection(format!("Can't connect to {host}: {e}")),
            })
    }

    async fn handshake(&self) -> Result<Active, Error> {
        let host = &self.host;
        let local: [u8; 16] = rand::random();
        let r = self.post("/app/handshake1", None, local.to_vec()).await?;
        if r.status != 200 || r.body.len() != 48 {
            return Err(Error::Device(format!(
                "{host} answered the first handshake with status {}",
                r.status.as_u16()
            )));
        }
        let (remote, server) = r.body.split_at(16);
        // The account the device is tied to is the one whose hash it knows.
        let decode = |s: &str| B64.decode(s).ok().and_then(|b| String::from_utf8(b).ok());
        let setup = SETUP_ACCOUNTS.iter().filter_map(|(user, password)| {
            Some(self.version.auth(&decode(user)?, &decode(password)?))
        });
        let auth = self
            .auth
            .clone()
            .into_iter()
            .chain(setup)
            .chain([self.version.auth("", "")])
            .find(|auth| self.version.handshake1(&local, remote, auth)[..] == *server)
            .ok_or_else(|| {
                Error::Auth(format!(
                    "{host} belongs to another TP-Link account, or the password is wrong \
                     (capital letters count)"
                ))
            })?;
        let mut session_id = None;
        let mut lasts = 86_400_u64;
        for cookie in r.headers.get_all(ha_http::header::SET_COOKIE) {
            for part in cookie.to_str().unwrap_or_default().split(';') {
                match part.trim().split_once('=') {
                    Some(("TP_SESSIONID", id)) => session_id = Some(id.to_owned()),
                    Some(("TIMEOUT", t)) => lasts = t.parse().unwrap_or(lasts),
                    _ => {}
                }
            }
        }
        let cookie = session_id.map(|id| format!("TP_SESSIONID={id}"));
        let proof = self.version.handshake2(&local, remote, &auth).to_vec();
        let r = self
            .post("/app/handshake2", cookie.as_deref(), proof)
            .await?;
        if r.status != 200 {
            return Err(Error::Device(format!(
                "{host} answered the second handshake with status {}",
                r.status.as_u16()
            )));
        }
        Ok(Active {
            session: Session::new(&local, remote, &auth),
            cookie: cookie.unwrap_or_default(),
            // A new session 20 min before the device ends this one.
            until: Instant::now()
                + Duration::from_secs(lasts.saturating_sub(1200).clamp(60, 86_400)),
        })
    }

    async fn exchange(&mut self, request: &str) -> Result<Vec<u8>, Error> {
        // Taken out as [`Xor`]'s stream is: a request given up on ends the
        // session, whose counter the device may or may not have seen move.
        let mut active = match self.active.take().filter(|a| a.until > Instant::now()) {
            Some(active) => active,
            None => self.handshake().await?,
        };
        let body = active.session.encrypt(request.as_bytes());
        let path = format!("/app/request?seq={}", active.session.seq);
        let r = self.post(&path, Some(&active.cookie), body).await?;
        let host = &self.host;
        match r.status.as_u16() {
            200 => {}
            403 => {
                return Err(Error::Connection(format!("{host} ended the session")));
            }
            status => {
                return Err(Error::Device(format!(
                    "{host} answered a request with status {status}"
                )));
            }
        }
        let text = active
            .session
            .decrypt(&r.body)
            .ok_or_else(|| Error::Device(format!("Can't read the reply of {host}")))?;
        self.active = Some(active);
        Ok(text)
    }
}

// ---- a device's transport ----

enum Via {
    Xor(Xor),
    Klap(Klap),
    Aes(Box<aes_http::Transport>),
    #[cfg(test)]
    Fake(std::sync::Arc<super::tests::Fake>),
}

pub struct Link {
    via: Via,
    /// How often a request is tried again.
    retries: u32,
}

impl Link {
    fn via(via: Via) -> Self {
        let retries = RETRIES;
        Self { via, retries }
    }

    #[cfg(test)]
    pub fn fake(fake: std::sync::Arc<super::tests::Fake>) -> Self {
        Self::via(Via::Fake(fake))
    }

    /// For finding out what speaks at an address: no retries.
    pub fn once(mut self) -> Self {
        self.retries = 0;
        self
    }

    pub fn xor(host: &str, port: u16) -> Self {
        Self::via(Via::Xor(Xor {
            host: host.to_owned(),
            port,
            stream: None,
        }))
    }

    pub fn aes(host: &str, port: u16, auth: Option<Vec<u8>>, v2: bool) -> Self {
        Self::via(Via::Aes(Box::new(aes_http::Transport::new(
            host, port, auth, v2,
        ))))
    }

    pub fn klap(host: &str, port: u16, version: Version, auth: Option<Vec<u8>>) -> Self {
        let name = match host.contains(':') {
            true => format!("[{host}]"),
            false => host.to_owned(),
        };
        Self::via(Via::Klap(Klap {
            host: host.to_owned(),
            url: format!("http://{name}:{port}"),
            version,
            auth,
            active: None,
        }))
    }

    /// The device ended the session: the next request starts another.
    pub fn reset(&mut self) {
        match &mut self.via {
            Via::Xor(x) => x.stream = None,
            Via::Klap(k) => k.active = None,
            Via::Aes(k) => k.reset(),
            #[cfg(test)]
            Via::Fake(_) => {}
        }
    }

    pub fn host(&self) -> &str {
        match &self.via {
            Via::Xor(x) => &x.host,
            Via::Klap(k) => &k.host,
            Via::Aes(k) => &k.host,
            #[cfg(test)]
            Via::Fake(_) => "127.0.0.1",
        }
    }

    /// `credentials_hash`: what the entry keeps in place of the account.
    pub fn credentials_hash(&self) -> Option<String> {
        match &self.via {
            Via::Klap(k) => k.auth.as_ref().map(|auth| B64.encode(auth)),
            Via::Aes(k) => k.auth.as_ref().map(|auth| B64.encode(auth)),
            _ => None,
        }
    }

    /// One request and its reply. A lost connection is made again at once,
    /// a silent device asked again after a second, 3 times; what the
    /// device answered is final.
    pub async fn send(&mut self, request: &Value) -> Result<Value, Error> {
        let text = request.to_string();
        let mut tries = 0;
        let reply = loop {
            let r = match &mut self.via {
                Via::Xor(x) => x.exchange(&text).await,
                Via::Klap(k) => k.exchange(&text).await,
                Via::Aes(k) => k.exchange(&text).await,
                #[cfg(test)]
                Via::Fake(fake) => fake.exchange(request),
            };
            match r {
                Err(e @ (Error::Timeout(_) | Error::Connection(_))) => {
                    if tries == self.retries {
                        return Err(e);
                    }
                    e.backoff().await;
                    tries += 1;
                }
                r => break r?,
            }
        };
        serde_json::from_slice(&reply)
            .map_err(|_| Error::Device(format!("Can't read the reply of {}", self.host())))
    }
}

/// `credentials_hash` back into the hash.
pub fn decode_hash(hash: &str) -> Option<Vec<u8>> {
    B64.decode(hash).ok()
}
