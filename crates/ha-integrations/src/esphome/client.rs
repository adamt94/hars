//! High-level ESPHome Native API session: TCP/Noise connect, Hello/Auth,
//! `DeviceInfo`, `ListEntities`, `SubscribeStates`, keepalive pings,
//! `GetTimeRequest`, graceful disconnect, and injectable `Dial` for tests.

use super::frame::{FrameError, Framed, ServerHello};
use super::logs;
use super::proto::{
    self, ActionRequest, ActionResponse, DeviceInfoResponse, EntityInfo, EntityState,
    HelloResponse, StateRequest, UserService, msg,
};
use ha_core::Hass;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;

/// `CLIENT_INFO` sent in `HelloRequest` (`components/esphome/__init__.py`).
pub const CLIENT_INFO: &str = "Home Assistant 2026.6.1";
/// API protocol version advertised in `HelloRequest` (`aioesphomeapi` 45.3.1).
pub const API_VERSION_MAJOR: u32 = 1;
pub const API_VERSION_MINOR: u32 = 14;

/// `KEEP_ALIVE_FREQUENCY` (20 s) and `KEEP_ALIVE_TIMEOUT_RATIO` (4.5 -> 90 s).
pub const KEEP_ALIVE_INTERVAL: Duration = Duration::from_secs(20);
pub const KEEP_ALIVE_TIMEOUT: Duration = Duration::from_secs(90);
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(60);
pub const CONNECT_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
pub const WRITE_TIMEOUT: Duration = Duration::from_secs(30);
pub const TCP_CONNECT_TIMEOUT: Duration = Duration::from_secs(60);
pub const EXPECTED_DISCONNECT_COOLDOWN: Duration = Duration::from_secs(5);
pub const DISCONNECT_GRACE_TIMEOUT: Duration = Duration::from_secs(1);

/// Aggregate bounds on `ListEntities` to protect against a peer that streams
/// discovery frames without sending `ListEntitiesDoneResponse`.
pub const MAX_LIST_ENTITIES: usize = 4096;
const MAX_LIST_BYTES: usize = 8 * 1024 * 1024;

pub trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Stream for T {}

pub type BoxStream = Box<dyn Stream>;
pub type DialFuture = Pin<Box<dyn Future<Output = Result<BoxStream, std::io::Error>> + Send>>;

/// Injectable connector (`tcp()` in production, in-memory duplex or local
/// listener in tests).
pub type Dial = Arc<dyn Fn(&str, u16) -> DialFuture + Send + Sync>;

/// Production TCP dialer with `TCP_NODELAY`.
pub fn tcp() -> Dial {
    Arc::new(|host, port| {
        let host = host.to_owned();
        Box::pin(async move {
            let stream = TcpStream::connect((host.as_str(), port)).await?;
            let _ = stream.set_nodelay(true);
            Ok(Box::new(stream) as BoxStream)
        })
    })
}

#[derive(Debug)]
pub enum ApiError {
    Frame(FrameError),
    InvalidAuth,
    Timeout(&'static str),
    IncompatibleVersion(u32, u32),
    Decode(proto::DecodeError),
    /// Device sent `DisconnectRequest` (expected disconnect -> 5 s cooldown).
    ExpectedDisconnect,
}

impl ApiError {
    /// Errors that stop `ReconnectLogic` in HA (`AUTH_EXCEPTIONS` + plaintext mismatch).
    pub fn is_auth_or_encryption_fatal(&self) -> bool {
        matches!(
            self,
            Self::InvalidAuth
                | Self::Frame(
                    FrameError::RequiresEncryption
                        | FrameError::EncryptionPlaintext
                        | FrameError::InvalidEncryptionKey { .. }
                )
        )
    }
}

impl fmt::Display for ApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Frame(e) => e.fmt(f),
            Self::InvalidAuth => f.write_str("Invalid password!"),
            Self::Timeout(what) => write!(f, "Timed out waiting for {what}"),
            Self::IncompatibleVersion(maj, min) => {
                write!(f, "Incompatible API version ({maj}.{min})")
            }
            Self::Decode(e) => write!(f, "Invalid protobuf message: {e}"),
            Self::ExpectedDisconnect => f.write_str("Device requested disconnect"),
        }
    }
}

impl std::error::Error for ApiError {}

impl From<FrameError> for ApiError {
    fn from(e: FrameError) -> Self {
        Self::Frame(e)
    }
}

impl From<proto::DecodeError> for ApiError {
    fn from(e: proto::DecodeError) -> Self {
        Self::Decode(e)
    }
}

/// Outbound command queued by entity service handlers.
#[derive(Debug, Clone)]
pub enum Command {
    Switch {
        key: u32,
        state: bool,
        device_id: u32,
    },
    Button {
        key: u32,
        device_id: u32,
    },
    Number {
        key: u32,
        state: f32,
        device_id: u32,
    },
    Select {
        key: u32,
        state: String,
        device_id: u32,
    },
    Light(proto::LightCommand),
    Cover(proto::CoverCommand),
    Fan(proto::FanCommand),
    Lock(proto::LockCommand),
    Climate(Box<proto::ClimateCommand>),
    MediaPlayer(proto::MediaPlayerCommand),
    /// An encoded message and its id.
    Packet(u32, Vec<u8>),
}

impl Command {
    pub fn encode(&self, buf: &mut Vec<u8>) -> u32 {
        match self {
            Self::Switch {
                key,
                state,
                device_id,
            } => {
                proto::encode_switch_command(buf, *key, *state, *device_id);
                msg::SWITCH_COMMAND_REQUEST
            }
            Self::Button { key, device_id } => {
                proto::encode_button_command(buf, *key, *device_id);
                msg::BUTTON_COMMAND_REQUEST
            }
            Self::Number {
                key,
                state,
                device_id,
            } => {
                proto::encode_number_command(buf, *key, *state, *device_id);
                msg::NUMBER_COMMAND_REQUEST
            }
            Self::Select {
                key,
                state,
                device_id,
            } => {
                proto::encode_select_command(buf, *key, state, *device_id);
                msg::SELECT_COMMAND_REQUEST
            }
            Self::Light(cmd) => {
                cmd.encode(buf);
                msg::LIGHT_COMMAND_REQUEST
            }
            Self::Cover(cmd) => {
                cmd.encode(buf);
                msg::COVER_COMMAND_REQUEST
            }
            Self::Fan(cmd) => {
                cmd.encode(buf);
                msg::FAN_COMMAND_REQUEST
            }
            Self::Lock(cmd) => {
                cmd.encode(buf);
                msg::LOCK_COMMAND_REQUEST
            }
            Self::Climate(cmd) => {
                cmd.encode(buf);
                msg::CLIMATE_COMMAND_REQUEST
            }
            Self::MediaPlayer(cmd) => {
                cmd.encode(buf);
                msg::MEDIA_PLAYER_COMMAND_REQUEST
            }
            Self::Packet(mid, payload) => {
                buf.clear();
                buf.extend_from_slice(payload);
                *mid
            }
        }
    }
}

/// What a node sends once it is subscribed to.
#[derive(Debug)]
pub enum Incoming {
    State(EntityState),
    Action(Box<ActionRequest>),
    /// The answer to an action of the node's own.
    Executed(ActionResponse),
    StateRequest(StateRequest),
}

/// What a node offers: `ListEntities*Response`.
#[derive(Debug, Default)]
pub struct Listing {
    pub entities: Vec<EntityInfo>,
    pub services: Vec<UserService>,
}

/// Parameters for opening a single ESPHome session.
#[derive(Debug, Clone)]
pub struct ConnectParams<'a> {
    pub host: &'a str,
    pub port: u16,
    pub password: Option<&'a str>,
    pub noise_psk: Option<&'a str>,
    pub expected_name: Option<&'a str>,
    pub expected_mac: Option<&'a str>,
}

/// An authenticated/handshaked ESPHome API session.
pub struct Session {
    pub framed: Framed<BoxStream>,
    pub api_version: (u32, u32),
    pub server_hello: ServerHello,
    pub hello: HelloResponse,
    pub(super) read_buf: Vec<u8>,
    pub(super) enc_buf: Vec<u8>,
    /// Whose log this is, if it is subscribed to.
    pub(super) log_title: Option<String>,
}

/// Write one message, in at most `limit`. Boxed so that it is compiled once
/// and not into every caller.
fn send<'a>(
    framed: &'a mut Framed<BoxStream>,
    mid: u32,
    payload: &'a [u8],
    limit: Duration,
) -> Pin<Box<dyn Future<Output = Result<(), ApiError>> + Send + 'a>> {
    Box::pin(async move {
        tokio::time::timeout(limit, framed.send_packet(mid, payload))
            .await
            .map_err(|_| ApiError::Timeout("write"))??;
        Ok(())
    })
}

impl Session {
    /// Dial, perform framing/Noise handshake, send `HelloRequest` (plus
    /// `AuthenticationRequest` when `login` is true), and wait for `HelloResponse`.
    pub async fn connect(
        dial: &Dial,
        params: &ConnectParams<'_>,
        login: bool,
    ) -> Result<Self, ApiError> {
        let stream = tokio::time::timeout(TCP_CONNECT_TIMEOUT, (dial)(params.host, params.port))
            .await
            .map_err(|_| ApiError::Timeout("TCP connect"))?
            .map_err(FrameError::from)?;

        let (mut framed, server_hello) = match params.noise_psk.filter(|s| !s.is_empty()) {
            Some(psk) => tokio::time::timeout(
                HANDSHAKE_TIMEOUT,
                Framed::connect_noise(stream, psk, params.expected_name, params.expected_mac),
            )
            .await
            .map_err(|_| ApiError::Timeout("Noise handshake"))??,
            None => (Framed::plaintext(stream), ServerHello::default()),
        };

        let mut enc_buf = Vec::with_capacity(128);
        proto::encode_hello_request(
            &mut enc_buf,
            CLIENT_INFO,
            API_VERSION_MAJOR,
            API_VERSION_MINOR,
        );
        framed.queue_packet(msg::HELLO_REQUEST, &enc_buf)?;
        if login {
            proto::encode_auth_request(&mut enc_buf, params.password.unwrap_or(""));
            framed.queue_packet(msg::AUTHENTICATION_REQUEST, &enc_buf)?;
        }
        tokio::time::timeout(WRITE_TIMEOUT, framed.flush())
            .await
            .map_err(|_| ApiError::Timeout("HelloRequest write"))??;

        // Match `aioesphomeapi/connection.py::_connect_hello_login`: only wait
        // for `HelloResponse` (passwordless firmware never sends
        // `AuthenticationResponse`; if an `AuthenticationResponse` with
        // `invalid_password` arrives before `HelloResponse` or on any later
        // packet, fail immediately with `InvalidAuth`).
        let mut read_buf = Vec::with_capacity(256);
        let hello = tokio::time::timeout(CONNECT_REQUEST_TIMEOUT, async {
            loop {
                let mid = framed.read_packet(&mut read_buf).await?;
                match mid {
                    msg::HELLO_RESPONSE => {
                        let resp = HelloResponse::decode(&read_buf)?;
                        if resp.api_version_major > 2 {
                            return Err(ApiError::IncompatibleVersion(
                                resp.api_version_major,
                                resp.api_version_minor,
                            ));
                        }
                        if let Some(exp) = params.expected_name
                            && !resp.name.is_empty()
                            && resp.name != exp
                        {
                            return Err(ApiError::Frame(FrameError::BadName {
                                expected: exp.to_owned(),
                                received: resp.name,
                            }));
                        }
                        return Ok(resp);
                    }
                    msg::AUTHENTICATION_RESPONSE => {
                        let resp = proto::AuthenticationResponse::decode(&read_buf)?;
                        if resp.invalid_password {
                            return Err(ApiError::InvalidAuth);
                        }
                    }
                    msg::PING_REQUEST => {
                        send(&mut framed, msg::PING_RESPONSE, &[], WRITE_TIMEOUT).await?;
                    }
                    msg::DISCONNECT_REQUEST => {
                        let bye = msg::DISCONNECT_RESPONSE;
                        let _ = send(&mut framed, bye, &[], DISCONNECT_GRACE_TIMEOUT).await;
                        return Err(ApiError::ExpectedDisconnect);
                    }
                    _ => {}
                }
            }
        })
        .await
        .map_err(|_| ApiError::Timeout("HelloResponse"))??;

        let api_version = (hello.api_version_major, hello.api_version_minor);
        Ok(Self {
            framed,
            api_version,
            server_hello,
            hello,
            read_buf,
            enc_buf,
            log_title: None,
        })
    }

    async fn send_packet_timed(&mut self, mid: u32, payload: &[u8]) -> Result<(), ApiError> {
        send(&mut self.framed, mid, payload, WRITE_TIMEOUT).await
    }

    async fn flush_timed(&mut self) -> Result<(), ApiError> {
        tokio::time::timeout(WRITE_TIMEOUT, self.framed.flush())
            .await
            .map_err(|_| ApiError::Timeout("write"))??;
        Ok(())
    }

    /// Send `PingRequest` and wait for `PingResponse`, surfacing any queued
    /// `AuthenticationResponse(invalid_password=true)` along the way.
    pub async fn ping(&mut self, hass: Option<&Hass>) -> Result<(), ApiError> {
        self.send_packet_timed(msg::PING_REQUEST, &[]).await?;
        tokio::time::timeout(CONNECT_REQUEST_TIMEOUT, async {
            loop {
                let mid = self.framed.read_packet(&mut self.read_buf).await?;
                match mid {
                    msg::PING_RESPONSE => return Ok(()),
                    _ => self.handle_control_message(mid, hass).await?,
                }
            }
        })
        .await
        .map_err(|_| ApiError::Timeout("PingResponse"))?
    }

    /// Fetch `DeviceInfoResponse`.
    pub async fn device_info(
        &mut self,
        hass: Option<&Hass>,
    ) -> Result<DeviceInfoResponse, ApiError> {
        self.send_packet_timed(msg::DEVICE_INFO_REQUEST, &[])
            .await?;
        tokio::time::timeout(CONNECT_REQUEST_TIMEOUT, async {
            loop {
                let mid = self.framed.read_packet(&mut self.read_buf).await?;
                match mid {
                    msg::DEVICE_INFO_RESPONSE => {
                        return Ok(DeviceInfoResponse::decode(&self.read_buf)?);
                    }
                    _ => self.handle_control_message(mid, hass).await?,
                }
            }
        })
        .await
        .map_err(|_| ApiError::Timeout("DeviceInfoResponse"))?
    }

    /// Fetch `DeviceInfoResponse` and all `ListEntities*Response` messages in one
    /// round-trip batch (`APIClient.device_info_and_list_entities`).
    pub async fn device_info_and_list_entities(
        &mut self,
        hass: Option<&Hass>,
    ) -> Result<(DeviceInfoResponse, Listing), ApiError> {
        self.framed.queue_packet(msg::DEVICE_INFO_REQUEST, &[])?;
        self.framed.queue_packet(msg::LIST_ENTITIES_REQUEST, &[])?;
        self.flush_timed().await?;

        tokio::time::timeout(CONNECT_REQUEST_TIMEOUT, async {
            let mut info: Option<DeviceInfoResponse> = None;
            let mut listing = Listing::default();
            let mut list_bytes: usize = 0;
            let mut list_done = false;
            while info.is_none() || !list_done {
                let mid = self.framed.read_packet(&mut self.read_buf).await?;
                match mid {
                    msg::DEVICE_INFO_RESPONSE => {
                        info = Some(DeviceInfoResponse::decode(&self.read_buf)?);
                    }
                    msg::LIST_ENTITIES_DONE_RESPONSE => {
                        list_done = true;
                    }
                    _ => {
                        if mid == msg::LIST_ENTITIES_SERVICES_RESPONSE {
                            listing.services.push(UserService::decode(&self.read_buf)?);
                        } else if let Some(ent) = EntityInfo::decode(mid, &self.read_buf)? {
                            listing.entities.push(ent);
                        } else {
                            self.handle_control_message(mid, hass).await?;
                            continue;
                        }
                        list_bytes = list_bytes.saturating_add(self.read_buf.len());
                        if listing.entities.len() + listing.services.len() > MAX_LIST_ENTITIES
                            || list_bytes > MAX_LIST_BYTES
                        {
                            return Err(ApiError::Frame(FrameError::Protocol(format!(
                                "entity list exceeds limit ({MAX_LIST_ENTITIES} entities / {MAX_LIST_BYTES} bytes)"
                            ))));
                        }
                    }
                }
            }
            Ok((info.expect("device_info received"), listing))
        })
        .await
        .map_err(|_| ApiError::Timeout("device_info_and_list_entities"))?
    }

    /// Ask for the node's log with the next message sent
    /// (`_async_subscribe_logs`), and log it under `title`.
    pub fn log_as(&mut self, title: &str) {
        let mut request = Vec::new();
        proto::Encoder::new(&mut request).u32_field(1, logs::wanted_level());
        let asked = self
            .framed
            .queue_packet(msg::SUBSCRIBE_LOGS_REQUEST, &request);
        if asked.is_ok() {
            self.log_title = Some(logs::title(title));
        }
    }

    /// Subscribe to entity states and, with `requests`, to what the node
    /// wants from Home Assistant
    /// (`subscribe_home_assistant_states_and_services`). Not in shadow mode:
    /// the node acts on the answers.
    pub async fn subscribe(&mut self, requests: bool) -> Result<(), ApiError> {
        self.framed
            .queue_packet(msg::SUBSCRIBE_STATES_REQUEST, &[])?;
        if requests {
            self.framed
                .queue_packet(msg::SUBSCRIBE_HOMEASSISTANT_SERVICES_REQUEST, &[])?;
            self.framed
                .queue_packet(msg::SUBSCRIBE_HOME_ASSISTANT_STATES_REQUEST, &[])?;
        }
        self.flush_timed().await
    }

    /// Send an entity command packet.
    pub async fn send_command(&mut self, cmd: &Command) -> Result<(), ApiError> {
        let mid = cmd.encode(&mut self.enc_buf);
        send(&mut self.framed, mid, &self.enc_buf, WRITE_TIMEOUT).await
    }

    /// Send a followed state (`HomeAssistantStateResponse`).
    pub async fn send_state(&mut self, state: &[u8]) -> Result<(), ApiError> {
        self.send_packet_timed(msg::HOME_ASSISTANT_STATE_RESPONSE, state)
            .await
    }

    /// Send `PingRequest`.
    pub async fn send_ping(&mut self) -> Result<(), ApiError> {
        self.send_packet_timed(msg::PING_REQUEST, &[]).await
    }

    /// Send graceful `DisconnectRequest` with a short timeout so entry removal
    /// or shutdown never hangs. Skips writing if a previous write was
    /// interrupted mid-frame (so the caller simply drops the socket).
    pub async fn disconnect_gracefully(&mut self) {
        if self.framed.is_write_dirty() {
            return;
        }
        let bye = msg::DISCONNECT_REQUEST;
        let _ = send(&mut self.framed, bye, &[], DISCONNECT_GRACE_TIMEOUT).await;
    }

    /// Cancel-safe packet read for use inside `tokio::select!`.
    /// Call [`Session::handle_packet`] with the returned message id outside `select!`.
    pub async fn read_packet(&mut self) -> Result<u32, ApiError> {
        Ok(self.framed.read_packet(&mut self.read_buf).await?)
    }

    /// The packet last read.
    pub fn packet(&self) -> &[u8] {
        &self.read_buf
    }

    /// Process a packet read by [`Session::read_packet`], handling control
    /// responses (with bounded write timeouts) outside `select!`.
    pub async fn handle_packet(
        &mut self,
        mid: u32,
        hass: &Hass,
    ) -> Result<Option<Incoming>, ApiError> {
        let data = &self.read_buf;
        Ok(Some(match mid {
            msg::HOMEASSISTANT_ACTION_REQUEST => {
                Incoming::Action(Box::new(ActionRequest::decode(data)?))
            }
            msg::EXECUTE_SERVICE_RESPONSE => Incoming::Executed(ActionResponse::decode(data)?),
            msg::SUBSCRIBE_HOME_ASSISTANT_STATE_RESPONSE => {
                Incoming::StateRequest(StateRequest::decode(data)?)
            }
            _ => match EntityState::decode(mid, data)? {
                Some(state) => Incoming::State(state),
                None => {
                    self.handle_control_message(mid, Some(hass)).await?;
                    return Ok(None);
                }
            },
        }))
    }

    async fn handle_control_message(
        &mut self,
        mid: u32,
        hass: Option<&Hass>,
    ) -> Result<(), ApiError> {
        match mid {
            msg::PING_REQUEST => {
                self.send_packet_timed(msg::PING_RESPONSE, &[]).await?;
            }
            msg::PING_RESPONSE => {}
            msg::SUBSCRIBE_LOGS_RESPONSE => {
                if let Some(title) = &self.log_title {
                    logs::on_log(title, &self.read_buf)?;
                }
            }
            msg::DISCONNECT_REQUEST => {
                let bye = msg::DISCONNECT_RESPONSE;
                let _ = send(&mut self.framed, bye, &[], DISCONNECT_GRACE_TIMEOUT).await;
                return Err(ApiError::ExpectedDisconnect);
            }
            msg::AUTHENTICATION_RESPONSE => {
                let resp = proto::AuthenticationResponse::decode(&self.read_buf)?;
                if resp.invalid_password {
                    return Err(ApiError::InvalidAuth);
                }
            }
            msg::GET_TIME_REQUEST => {
                let (epoch, tz) = match hass {
                    Some(h) => {
                        let secs = h.clock().now().as_second().clamp(0, i64::from(u32::MAX)) as u32;
                        let tz = h.config().time_zone.clone();
                        (secs, tz)
                    }
                    None => (0, String::new()),
                };
                proto::encode_get_time_response(&mut self.enc_buf, epoch, &tz);
                let time = msg::GET_TIME_RESPONSE;
                send(&mut self.framed, time, &self.enc_buf, WRITE_TIMEOUT).await?;
            }
            _ => {}
        }
        Ok(())
    }
}
