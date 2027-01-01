//! One connection's protocol, without its socket: PyChromecast's
//! `SocketClient` with its receiver, media, connection and multizone
//! controllers. Messages and commands go in; frames to send come out in
//! [`Session::out`], answers go to each command's [`Reply`], and what
//! changed is in [`Session::changed`].

use super::proto;
use super::status::{CastStatus, CastType, MediaStatus};
use super::uuid::Uuid;
use serde_json::{Map, Value, json};
use std::sync::Arc;
use tokio::sync::oneshot;

pub const NS_CONNECTION: &str = "urn:x-cast:com.google.cast.tp.connection";
pub const NS_HEARTBEAT: &str = "urn:x-cast:com.google.cast.tp.heartbeat";
pub const NS_RECEIVER: &str = "urn:x-cast:com.google.cast.receiver";
pub const NS_MEDIA: &str = "urn:x-cast:com.google.cast.media";
pub const NS_MULTIZONE: &str = "urn:x-cast:com.google.cast.multizone";

/// `PLATFORM_DESTINATION_ID`: the device itself, not its app.
const RECEIVER: &str = "receiver-0";
/// `APP_MEDIA_RECEIVER`.
pub const MEDIA_RECEIVER: &str = "CC1AD845";
/// `APP_AUDIBLE`, which must be given a second before it is talked to.
const AUDIBLE: &str = "25456794";
/// More members than a group has: what a device can make `hars` keep is
/// bounded.
const MOST_MEMBERS: usize = 256;

/// Why a command came to nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    /// `RequestFailed`.
    Failed,
    /// `NotConnected`: to this host and port.
    Connecting(String, u16),
}

/// Where a command's result goes.
pub type Reply = oneshot::Sender<Result<(), Failure>>;

/// What the entity asks of a device.
#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    /// `SET_VOLUME`, with `level` or `muted`.
    Volume(Value),
    /// `quit_app`.
    Quit,
    /// `start_app`.
    Start(String),
    /// A media command: its message, which gets the media session's id.
    Media(Map<String, Value>),
    /// `quick_play`.
    Play(Box<Play>),
}

/// A message for an app, which is started if another one runs.
#[derive(Debug, Clone, PartialEq)]
pub struct Play {
    pub app_id: &'static str,
    pub namespace: &'static str,
    pub message: Map<String, Value>,
    /// `QUEUE_INSERT`: into what plays now, whose session id it gets.
    pub enqueue: bool,
    /// Whether the app answers: the message gets a request id and the
    /// app's session id. If not, sending it is all there is to do.
    pub answered: bool,
}

/// A message for the app, once it is up.
#[derive(Debug)]
struct ToApp {
    namespace: &'static str,
    message: Map<String, Value>,
    answered: bool,
}

/// What an answer leads to (PyChromecast's chained callbacks).
#[derive(Debug)]
enum Then {
    /// The command is done.
    Done,
    /// The device has said what runs: launch the app if it isn't that.
    Launch(String, Option<ToApp>),
    /// The launch's own answer. `retry`: once more if it was cancelled.
    Launched {
        app_id: String,
        retry: bool,
        next: Option<ToApp>,
    },
}

#[derive(Debug)]
struct Pending {
    id: u64,
    then: Then,
    reply: Reply,
}

/// What a message changed.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Changed {
    pub status: bool,
    pub media: bool,
    /// Devices that left the group.
    pub left: Vec<Uuid>,
    /// Devices that joined it.
    pub joined: Vec<Uuid>,
}

#[derive(Debug)]
pub struct Session {
    cast_type: CastType,
    /// Frames to send.
    pub out: Vec<u8>,
    pub changed: Changed,
    pub status: Option<Arc<CastStatus>>,
    pub media: Arc<MediaStatus>,
    /// The app's channel must be opened, but only after a second.
    pub open_later: bool,
    /// The device answered a ping.
    pub ponged: bool,
    namespaces: Vec<String>,
    destination: Option<String>,
    session_id: Option<String>,
    channels: Vec<String>,
    last_id: u64,
    pending: Vec<Pending>,
    /// A group's members.
    members: Vec<Uuid>,
}

impl Session {
    /// A connection that was just made: ask how the device is.
    pub fn start(cast_type: CastType) -> Self {
        let mut session = Self {
            cast_type,
            out: Vec::new(),
            changed: Changed::default(),
            status: None,
            media: Arc::default(),
            open_later: false,
            ponged: false,
            namespaces: Vec::new(),
            destination: None,
            session_id: None,
            channels: Vec::new(),
            last_id: 0,
            pending: Vec::new(),
            members: Vec::new(),
        };
        if cast_type == CastType::Group {
            session.request(RECEIVER, NS_MULTIZONE, "GET_STATUS");
        }
        session.request(RECEIVER, NS_RECEIVER, "GET_STATUS");
        session.ping();
        session
    }

    pub fn ping(&mut self) {
        self.request(RECEIVER, NS_HEARTBEAT, "PING");
    }

    /// `_ensure_channel_connected`, then the frame.
    fn write(&mut self, destination: &str, namespace: &str, message: &Map<String, Value>) {
        if !self.channels.iter().any(|c| c == destination) {
            self.channels.push(destination.to_owned());
            let connect = r#"{"type":"CONNECT","origin":{},"userAgent":"PyChromecast","senderInfo":{"sdkType":2,"version":"15.605.1.3","browserVersion":"44.0.2403.30","platform":4,"systemVersion":"Macintosh; Intel Mac OS X10_10_3","connectionType":1}}"#;
            proto::encode(&mut self.out, destination, NS_CONNECTION, connect);
        }
        let payload = serde_json::to_string(message).unwrap_or_default();
        proto::encode(&mut self.out, destination, namespace, &payload);
    }

    /// Send with the next request id, which is returned.
    fn send(&mut self, destination: &str, namespace: &str, mut message: Map<String, Value>) -> u64 {
        self.last_id += 1;
        message.insert("requestId".into(), json!(self.last_id));
        self.write(destination, namespace, &message);
        self.last_id
    }

    fn request(&mut self, destination: &str, namespace: &str, kind: &str) -> u64 {
        self.send(destination, namespace, of_type(kind))
    }

    fn wait_for(&mut self, id: u64, then: Then, reply: Reply) {
        self.pending.push(Pending { id, then, reply });
    }

    fn app_id(&self) -> Option<&str> {
        self.status.as_ref()?.app_id.as_deref()
    }

    /// The hub's timeout drops its receiver. Wake the socket loop even if
    /// the device is silent, without another timer for each command.
    pub async fn cancelled(&mut self) {
        std::future::poll_fn(|cx| {
            let before = self.pending.len();
            self.pending
                .retain_mut(|p| p.reply.poll_closed(cx).is_pending());
            if before == self.pending.len() {
                std::task::Poll::Pending
            } else {
                std::task::Poll::Ready(())
            }
        })
        .await
    }

    pub fn command(&mut self, command: Command, reply: Reply) {
        // Enforce the same bound as the input queue before sending anything.
        if self.pending.len() >= super::hub::COMMANDS {
            self.pending.retain(|p| !p.reply.is_closed());
            if self.pending.len() >= super::hub::COMMANDS {
                let _ = reply.send(Err(Failure::Failed));
                return;
            }
        }
        match command {
            Command::Volume(volume) => {
                let mut message = of_type("SET_VOLUME");
                message.insert("volume".into(), volume);
                let id = self.send(RECEIVER, NS_RECEIVER, message);
                self.wait_for(id, Then::Done, reply);
            }
            Command::Quit => {
                let mut message = of_type("STOP");
                message.insert("sessionId".into(), json!(self.session_id));
                let id = self.send(RECEIVER, NS_RECEIVER, message);
                self.wait_for(id, Then::Done, reply);
            }
            Command::Start(app_id) => self.launch(app_id, None, reply),
            Command::Media(mut message) => {
                if self.media.media_session_id.is_null() {
                    let _ = reply.send(Err(Failure::Failed));
                    return;
                }
                message.insert("mediaSessionId".into(), self.media.media_session_id.clone());
                let to_app = ToApp {
                    namespace: NS_MEDIA,
                    message,
                    answered: true,
                };
                if self.namespaces.iter().any(|n| n == NS_MEDIA) {
                    self.send_to_app(to_app, reply);
                } else {
                    self.launch(MEDIA_RECEIVER.into(), Some(to_app), reply);
                }
            }
            Command::Play(play) => {
                let mut message = play.message;
                if play.enqueue {
                    message.insert("mediaSessionId".into(), self.media.media_session_id.clone());
                }
                let to_app = ToApp {
                    namespace: play.namespace,
                    message,
                    answered: play.answered,
                };
                if self.app_id() == Some(play.app_id)
                    && self.namespaces.iter().any(|n| n == play.namespace)
                {
                    self.send_to_app(to_app, reply);
                } else {
                    self.launch(play.app_id.into(), Some(to_app), reply);
                }
            }
        }
    }

    /// `launch_app`: ask what runs if that isn't known.
    fn launch(&mut self, app_id: String, next: Option<ToApp>, reply: Reply) {
        if self.status.is_none() {
            let id = self.request(RECEIVER, NS_RECEIVER, "GET_STATUS");
            self.wait_for(id, Then::Launch(app_id, next), reply);
        } else {
            self.launch_unless_running(app_id, next, reply);
        }
    }

    fn launch_unless_running(&mut self, app_id: String, next: Option<ToApp>, reply: Reply) {
        if self.app_id() == Some(app_id.as_str()) {
            self.launched(next, reply);
        } else {
            self.send_launch(app_id, true, next, reply);
        }
    }

    fn send_launch(&mut self, app_id: String, retry: bool, next: Option<ToApp>, reply: Reply) {
        let mut message = of_type("LAUNCH");
        message.insert("appId".into(), json!(app_id));
        let id = self.send(RECEIVER, NS_RECEIVER, message);
        let then = Then::Launched {
            app_id,
            retry,
            next,
        };
        self.wait_for(id, then, reply);
    }

    fn launched(&mut self, next: Option<ToApp>, reply: Reply) {
        match next {
            Some(message) => self.send_to_app(message, reply),
            None => {
                let _ = reply.send(Ok(()));
            }
        }
    }

    /// `send_app_message`.
    fn send_to_app(&mut self, to_app: ToApp, reply: Reply) {
        let running = self.namespaces.iter().any(|n| n == to_app.namespace);
        let Some(destination) = self.destination.clone().filter(|_| running) else {
            let _ = reply.send(Err(Failure::Failed));
            return;
        };
        let mut message = to_app.message;
        if to_app.answered {
            message.insert("sessionId".into(), json!(self.session_id));
            let id = self.send(&destination, to_app.namespace, message);
            self.wait_for(id, Then::Done, reply);
        } else {
            self.write(&destination, to_app.namespace, &message);
            let _ = reply.send(Ok(()));
        }
    }

    /// A message came: its controller takes it, then whoever waits for it.
    pub fn receive(&mut self, message: &proto::Message<'_>) {
        let Ok(Value::Object(data)) = serde_json::from_str(message.payload) else {
            return;
        };
        let kind = data.get("type").and_then(Value::as_str).unwrap_or_default();
        match (message.namespace, kind) {
            (NS_HEARTBEAT, "PING") => self.write(RECEIVER, NS_HEARTBEAT, &of_type("PONG")),
            (NS_HEARTBEAT, "PONG") => self.ponged = true,
            (NS_CONNECTION, "CLOSE") => {
                self.close(message.source);
                // The answer opens the channel of whatever runs now.
                self.request(RECEIVER, NS_RECEIVER, "GET_STATUS");
            }
            (NS_RECEIVER, "RECEIVER_STATUS") => self.receiver_status(CastStatus::parse(&data)),
            (NS_MEDIA, "MEDIA_STATUS") => {
                Arc::make_mut(&mut self.media).update(&data);
                self.changed.media = true;
            }
            (NS_MEDIA, "LOAD_FAILED") => tracing::debug!(
                "Load media failed with code {:?} for queue item {:?}",
                data.get("detailedErrorCode"),
                data.get("itemId")
            ),
            (NS_MULTIZONE, _) if self.cast_type == CastType::Group => {
                self.multizone(kind, &data);
            }
            _ => {}
        }
        let id = data.get("requestId").and_then(Value::as_u64);
        if let Some(at) = self.pending.iter().position(|p| Some(p.id) == id) {
            let Pending { then, reply, .. } = self.pending.swap_remove(at);
            // A late response must not start the next step of an expired launch.
            if !reply.is_closed() {
                self.answered(then, reply, kind, &data);
            }
        }
    }

    fn answered(&mut self, then: Then, reply: Reply, kind: &str, data: &Map<String, Value>) {
        match then {
            // Any answer will do, whatever it says (a `LOAD_FAILED` too).
            Then::Done => {
                let _ = reply.send(Ok(()));
            }
            Then::Launch(app_id, next) => self.launch_unless_running(app_id, next, reply),
            Then::Launched { next, .. } if kind == "RECEIVER_STATUS" => self.launched(next, reply),
            Then::Launched {
                app_id,
                retry: true,
                next,
            } if kind == "LAUNCH_ERROR"
                && data.get("reason").and_then(Value::as_str) == Some("CANCELLED") =>
            {
                self.send_launch(app_id, false, next, reply);
            }
            Then::Launched { .. } => {
                let _ = reply.send(Err(Failure::Failed));
            }
        }
    }

    /// `SocketClient.new_cast_status`: leave the app that ran, and open a
    /// channel to the one that runs if it plays media.
    fn receiver_status(&mut self, status: CastStatus) {
        let new = self.destination != status.transport_id;
        if new && let Some(old) = self.destination.clone() {
            self.close(&old);
        }
        self.namespaces.clone_from(&status.namespaces);
        self.destination.clone_from(&status.transport_id);
        self.session_id.clone_from(&status.session_id);
        self.changed.status = true;
        let audible = status.app_id.as_deref() == Some(AUDIBLE);
        self.status = Some(Arc::new(status));
        if new {
            self.open_later = audible;
            if !audible {
                self.open_app();
            }
        }
    }

    /// Open the app's channel and ask what it plays.
    pub fn open_app(&mut self) {
        self.open_later = false;
        if self.namespaces.iter().any(|n| n == NS_MEDIA)
            && let Some(destination) = self.destination.clone()
        {
            self.request(&destination, NS_MEDIA, "GET_STATUS");
        }
    }

    /// `disconnect_channel`.
    fn close(&mut self, destination: &str) {
        if !self.channels.iter().any(|c| c == destination) {
            return;
        }
        let mut message = of_type("CLOSE");
        message.insert("origin".into(), json!({}));
        self.write(destination, NS_CONNECTION, &message);
        self.channels.retain(|c| c != destination);
        if self.namespaces.iter().any(|n| n == NS_MEDIA) {
            self.media = Arc::default();
            self.changed.media = true;
        }
        self.namespaces.clear();
        self.destination = None;
        self.session_id = None;
    }

    /// `MultizoneController.receive_message`: who is in the group.
    fn multizone(&mut self, kind: &str, data: &Map<String, Value>) {
        let id = |v: &Value| {
            v.get("deviceId")
                .and_then(Value::as_str)
                .and_then(Uuid::parse)
        };
        match kind {
            "DEVICE_ADDED" | "DEVICE_UPDATED" => {
                let joined = data.get("device").and_then(id);
                self.join(joined);
            }
            "DEVICE_REMOVED" => {
                let left = data
                    .get("deviceId")
                    .and_then(Value::as_str)
                    .and_then(Uuid::parse);
                self.changed.left.extend(left);
                self.members.retain(|m| Some(*m) != left);
            }
            "MULTIZONE_STATUS" => {
                let Some(devices) = data
                    .get("status")
                    .and_then(|s| s.get("devices"))
                    .and_then(Value::as_array)
                else {
                    return;
                };
                let now: Vec<Uuid> = devices.iter().filter_map(id).collect();
                let (stay, left) = std::mem::take(&mut self.members)
                    .into_iter()
                    .partition(|m| now.contains(m));
                self.members = stay;
                self.changed.left.extend::<Vec<Uuid>>(left);
                for member in now {
                    self.join(Some(member));
                }
            }
            _ => {}
        }
    }

    fn join(&mut self, member: Option<Uuid>) {
        if self.members.len() >= MOST_MEMBERS {
            return;
        }
        if let Some(member) = member.filter(|m| !self.members.contains(m)) {
            self.members.push(member);
            self.changed.joined.push(member);
        }
    }

    pub fn members(&self) -> &[Uuid] {
        &self.members
    }

    /// The connection is gone: every command failed, nothing is known to
    /// play, and a group has no members.
    pub fn lost(&mut self) {
        for pending in self.pending.drain(..) {
            let _ = pending.reply.send(Err(Failure::Failed));
        }
        if self.namespaces.iter().any(|n| n == NS_MEDIA) {
            self.media = Arc::default();
            self.changed.media = true;
        }
        self.changed.left.append(&mut self.members);
    }
}

pub fn of_type(kind: &str) -> Map<String, Value> {
    Map::from_iter([("type".to_owned(), json!(kind))])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn unanswered_commands_are_bounded_and_cancelled_without_traffic() {
        let mut session = Session::start(CastType::Cast);
        let mut callers = Vec::new();
        for _ in 0..super::super::hub::COMMANDS {
            let (reply, rx) = oneshot::channel();
            session.command(Command::Start(MEDIA_RECEIVER.into()), reply);
            callers.push(rx);
        }
        session.out.clear();
        let (reply, rx) = oneshot::channel();
        session.command(Command::Quit, reply);
        assert_eq!(rx.await.unwrap(), Err(Failure::Failed));
        assert!(session.out.is_empty());

        // The hub times out even if the receiver keeps answering pings.
        let timeout = std::time::Duration::from_secs(10);
        let caller = callers.pop().unwrap();
        let (expired, ()) =
            tokio::join!(tokio::time::timeout(timeout, caller), session.cancelled());
        assert!(expired.is_err());
        assert_eq!(session.pending.len(), callers.len());

        // If a response wins select! against cancellation, it must not
        // launch a new app on behalf of the expired caller.
        let id = session.pending.last().unwrap().id;
        drop(callers.pop());
        session.receive(&proto::Message {
            source: RECEIVER,
            namespace: NS_RECEIVER,
            payload: &json!({"requestId":id,"type":"RECEIVER_STATUS","status":{}}).to_string(),
        });
        assert!(session.out.is_empty());
        assert_eq!(session.pending.len(), callers.len());
    }
}
