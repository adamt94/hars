//! The entry's devices: which are connected to, what each is playing, and
//! the entities' states. One lock holds it all, as a speaker shows what its
//! group plays (`MultizoneManager`).

use super::connection::{self, Link, Op};
use super::entity::{Ident, Player};
use super::models::{Device, Service};
use super::session::{Command, Failure, Session};
use super::status::{CastStatus, CastType, MediaStatus, PlayerState};
use super::uuid::Uuid;
use super::{DOMAIN, Where, register};
use crate::components::Components;
use crate::own_url;
use ha_core::{Hass, ServiceError};
use ha_registry::EntityPatch;
use parking_lot::Mutex;
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Notify, mpsc, oneshot};
use tokio::task::JoinHandle;

/// What a speaker's group plays, as it last heard: `None` once it left.
#[derive(Debug)]
pub(super) struct GroupMedia {
    group: Uuid,
    media: Option<Arc<MediaStatus>>,
    received: String,
}

/// A device (`CastDevice`): its connection and what is known of it.
pub(super) struct Cast {
    pub uuid: Uuid,
    /// The device's own name.
    pub name: String,
    pub cast_type: CastType,
    /// `chromecast.ignore_cec`: that the TV shows something else says
    /// nothing about this one.
    pub ignore_cec: bool,
    /// `None` for a dynamic group, which has a connection only.
    pub ident: Option<Ident>,
    pub available: bool,
    /// What the entity last heard, kept when the connection goes.
    pub status: Option<Arc<CastStatus>>,
    /// What the connection says now (`chromecast.status`).
    pub now: Option<Arc<CastStatus>>,
    pub media: Arc<MediaStatus>,
    /// When a media status last came.
    pub received: Option<String>,
    groups: Vec<GroupMedia>,
    /// A group's members.
    members: Vec<Uuid>,
    /// `supported_features` as the entity's row has it.
    features: u32,
    link: Arc<Link>,
    ops: mpsc::Sender<Op>,
    task: JoinHandle<()>,
}

impl Cast {
    /// `_media_status` and `_media_controller`: what the entity shows and
    /// controls, when it last changed, and the device that plays it. A
    /// speaker that plays nothing itself shows its group.
    pub fn playing(&self) -> (&Arc<MediaStatus>, Option<&str>, Uuid) {
        let group = self.media.is_unknown().then(|| {
            self.groups.iter().find_map(|g| {
                let media = g.media.as_ref().filter(|m| !m.is_unknown())?;
                Some((media, Some(g.received.as_str()), g.group))
            })
        });
        group
            .flatten()
            .unwrap_or((&self.media, self.received.as_deref(), self.uuid))
    }

    fn hear(&mut self, group: Uuid, media: Option<Arc<MediaStatus>>, received: String) {
        match self.groups.iter_mut().find(|g| g.group == group) {
            Some(known) => (known.media, known.received) = (media, received),
            None => self.groups.push(GroupMedia {
                group,
                media,
                received,
            }),
        }
    }
}

/// The commands that wait for a device that is slow to take them; more fail.
pub(super) const COMMANDS: usize = 32;

struct Inner {
    /// False once the entry is stopped: nothing of it writes a state after.
    alive: bool,
    casts: Vec<Cast>,
    /// Devices whose entity is disabled: not connected to.
    disabled: Vec<Uuid>,
}

pub(super) struct Hub {
    pub components: Arc<Components>,
    pub entry_id: String,
    pub disable_new: bool,
    pub ignore_cec: Vec<ha_core::entityfilter::Glob>,
    /// The only devices to use, if any are named (`uuid`).
    pub wanted: Vec<String>,
    pub at: Where,
    /// A device wasn't where it was: discovery asks again.
    pub look_again: Notify,
    /// Never held while the player collection is locked or a row is written:
    /// a service holds the collection's lock while it asks a player.
    inner: Mutex<Inner>,
    /// One writer of rows at a time, so the last one writes the latest.
    rows: Mutex<()>,
}

impl Hub {
    pub fn new(
        components: Arc<Components>,
        entry: &serde_json::Map<String, Value>,
        at: Where,
    ) -> Arc<Self> {
        let list = |key: &str| {
            let list = entry.get("data").and_then(|d| d.get(key));
            let list = list.and_then(Value::as_array).into_iter().flatten();
            list.filter_map(Value::as_str)
        };
        Arc::new(Self {
            entry_id: entry
                .get("entry_id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            disable_new: entry
                .get("pref_disable_new_entities")
                .and_then(Value::as_bool)
                == Some(true),
            ignore_cec: list("ignore_cec")
                .map(ha_core::entityfilter::Glob::new)
                .collect(),
            wanted: list("uuid").map(str::to_owned).collect(),
            components,
            at,
            look_again: Notify::new(),
            inner: Mutex::new(Inner {
                alive: true,
                casts: Vec::new(),
                disabled: Vec::new(),
            }),
            rows: Mutex::new(()),
        })
    }

    pub fn hass(&self) -> &Hass {
        self.components.hass()
    }

    fn utcnow(&self) -> String {
        ha_core::isoformat(self.hass().clock().now())
    }

    /// Whether discovery needn't learn more of this device: it is in use,
    /// or not wanted.
    pub fn settled(&self, uuid: Uuid) -> bool {
        !self.wants(uuid) || self.in_use(uuid)
    }

    /// Whether the entry's `uuid` lets a device in.
    pub fn wants(&self, uuid: Uuid) -> bool {
        self.wanted.is_empty() || self.wanted.contains(&uuid.to_string())
    }

    pub fn in_use(&self, uuid: Uuid) -> bool {
        let inner = self.inner.lock();
        inner.casts.iter().any(|c| c.uuid == uuid) || inner.disabled.contains(&uuid)
    }

    /// Where a device in use can be reached now.
    pub fn moved(&self, uuid: Uuid, services: Vec<Service>) {
        let mut inner = self.inner.lock();
        let Some(i) = inner.casts.iter().position(|c| c.uuid == uuid) else {
            return;
        };
        if services.is_empty() && inner.casts[i].ident.is_none() {
            // A dynamic group that is over.
            let group = inner.casts.swap_remove(i);
            group.task.abort();
            let mut write = Vec::new();
            for (n, cast) in inner.casts.iter_mut().enumerate() {
                if cast.groups.iter().any(|g| g.group == uuid) {
                    cast.groups.retain(|g| g.group != uuid);
                    write.push(n);
                }
            }
            self.write(inner, &write);
            return;
        }
        inner.casts[i].link.set(services);
    }

    /// `async_cast_discovered`: a device that isn't in use yet gets its
    /// registry rows, its entity and its connection. `dynamic`: a dynamic
    /// group, which is only connected to.
    pub fn add(self: &Arc<Self>, device: Device, dynamic: bool, services: Vec<Service>) {
        let Some((cast_type, maker)) = device.kind.clone() else {
            return;
        };
        // No other entry is set up or removed, and no registry edit made,
        // while this device's rows and entity are.
        let _one = crate::switchbot_cloud::SETUP.lock();
        if self.settled(device.uuid) {
            return;
        }
        let name = device.name.clone().unwrap_or_else(|| "None".to_owned());
        let ident = if dynamic {
            None
        } else {
            if self.inner.lock().alive {
                register::register(self, &device, &name, cast_type, &maker);
            }
            let registries = self.components.registries();
            let ident = Ident::read(self.hass(), &registries, device.uuid, &name);
            if ident.is_none() {
                self.inner.lock().disabled.push(device.uuid);
                return;
            }
            ident
        };
        if let Some(ident) = &ident {
            let player = Player::new(self.clone(), device.uuid, ident.entity_id.clone());
            self.components.media_players().add(Arc::new(player));
        }
        let mut inner = self.inner.lock();
        if !inner.alive {
            drop(inner);
            if let Some(ident) = &ident {
                self.components.media_players().remove(&ident.entity_id);
            }
            return;
        }
        let link = Arc::new(Link::default());
        link.set(services);
        let (ops, commands) = mpsc::channel(COMMANDS);
        let task = tokio::spawn(connection::run(
            self.clone(),
            device.uuid,
            name.clone(),
            cast_type,
            link.clone(),
            commands,
        ));
        inner.casts.push(Cast {
            uuid: device.uuid,
            ignore_cec: self.ignore_cec.iter().any(|g| g.matches(&name)),
            name,
            cast_type,
            ident,
            available: false,
            status: None,
            now: None,
            media: Arc::default(),
            received: None,
            groups: Vec::new(),
            members: Vec::new(),
            features: 0,
            link,
            ops,
            task,
        });
        let last = inner.casts.len() - 1;
        self.write(inner, &[last]);
    }

    /// Write the entities' states, and let go of the lock before their rows
    /// get their features.
    fn write(&self, mut inner: parking_lot::MutexGuard<'_, Inner>, casts: &[usize]) {
        if !inner.alive {
            return;
        }
        let mut rows = Vec::new();
        for i in casts {
            let cast = &mut inner.casts[*i];
            let Some(ident) = &cast.ident else {
                continue;
            };
            let features = cast.supported_features();
            if cast.features != features {
                rows.push(cast.uuid);
            }
            let (state, attributes) = cast.shown(ident, features);
            self.hass()
                .set_state_with_context(ident.entity_id.clone(), state, attributes, None);
        }
        drop(inner);
        if rows.is_empty() {
            return;
        }
        let registry = self.components.registry();
        let Some(registry) = registry.filter(|r| r.read_only().is_none()) else {
            return;
        };
        let _one = self.rows.lock();
        for uuid in rows {
            // Until the row has what the device shows: that can change while
            // the row is written.
            while let Some((entity_id, features)) = self.unwritten(uuid) {
                let patch = EntityPatch {
                    supported_features: Some(features.into()),
                    ..Default::default()
                };
                // `None`: the row had them, or the entity was renamed meanwhile and
                // has no such row. Then `follow` hears its new id and writes again.
                let has_row = |id: &str| {
                    let rows = registry.snapshot();
                    rows.entities.iter().any(|e| e.entity_id == id)
                };
                if registry.update_entity(entity_id.as_str(), patch).is_some()
                    || has_row(entity_id.as_str())
                {
                    let mut inner = self.inner.lock();
                    if let Some(cast) = inner.casts.iter_mut().find(|c| c.uuid == uuid) {
                        cast.features = features;
                    }
                } else {
                    break;
                }
            }
        }
    }

    /// The features a device's row doesn't have yet.
    fn unwritten(&self, uuid: Uuid) -> Option<(ha_core::EntityId, u32)> {
        self.with(uuid, |cast| {
            let features = cast.supported_features();
            let ident = cast.ident.as_ref().filter(|_| cast.features != features)?;
            Some((ident.entity_id.clone(), features))
        })
        .flatten()
    }

    /// `CONNECTION_STATUS_CONNECTED`: available, and a speaker sees what
    /// its groups play.
    pub fn connected(&self, uuid: Uuid) {
        let received = self.utcnow();
        let mut inner = self.inner.lock();
        let Some(i) = inner.casts.iter().position(|c| c.uuid == uuid) else {
            return;
        };
        let groups: Vec<_> = inner
            .casts
            .iter()
            .filter(|c| c.members.contains(&uuid))
            .map(|c| (c.uuid, c.media.clone()))
            .collect();
        let cast = &mut inner.casts[i];
        cast.available = true;
        if cast.cast_type != CastType::Group {
            for (group, media) in groups {
                cast.hear(group, Some(media), received.clone());
            }
        }
        self.write(inner, &[i]);
    }

    /// Take what a message changed.
    pub fn update(&self, uuid: Uuid, session: &mut Session) {
        let changed = std::mem::take(&mut session.changed);
        if changed == Default::default() {
            return;
        }
        let received = self.utcnow();
        let mut inner = self.inner.lock();
        let Some(i) = inner.casts.iter().position(|c| c.uuid == uuid) else {
            return;
        };
        let mut write = Vec::new();
        let cast = &mut inner.casts[i];
        if changed.status {
            cast.status.clone_from(&session.status);
            cast.now.clone_from(&session.status);
            write.push(i);
        }
        if changed.media {
            cast.media = session.media.clone();
            cast.received = Some(received.clone());
            if !changed.status {
                write.push(i);
            }
            if cast.ident.is_some() {
                self.report_failure(&session.media);
            }
        }
        let members = std::mem::replace(&mut cast.members, session.members().to_vec());
        for (n, cast) in inner.casts.iter_mut().enumerate() {
            if changed.left.contains(&cast.uuid) {
                cast.hear(uuid, None, received.clone());
                write.push(n);
            } else if changed.media && members.contains(&cast.uuid) {
                cast.hear(uuid, Some(session.media.clone()), received.clone());
                write.push(n);
            }
        }
        self.write(inner, &write);
    }

    /// `CONNECTION_STATUS_LOST`.
    pub fn lost(&self, uuid: Uuid, session: &mut Session) {
        self.update(uuid, session);
        let mut inner = self.inner.lock();
        if let Some(i) = inner.casts.iter().position(|c| c.uuid == uuid) {
            inner.casts[i].available = false;
            inner.casts[i].now = None;
            self.write(inner, &[i]);
        }
    }

    /// `new_media_status`'s log of media the device couldn't play.
    fn report_failure(&self, media: &MediaStatus) {
        if media.player_state != PlayerState::Idle || media.idle_reason.as_deref() != Some("ERROR")
        {
            return;
        }
        let id = media.content_id.as_str().unwrap_or("None");
        let from = |url: Option<String>, kind| {
            url.filter(|url| id.starts_with(url.as_str()))
                .map(|url| format!(" from {kind} ({url})"))
        };
        let from = from(
            own_url::internal(self.hass(), self.at.local),
            "internal_url",
        )
        .or_else(|| from(own_url::external(self.hass()), "external_url"))
        .unwrap_or_default();
        tracing::error!(
            "Failed to cast media {id}{from}. Please make sure the URL is: Reachable from the \
             cast device and either a publicly resolvable hostname or an IP address"
        );
    }

    /// Look at a device.
    pub fn with<R>(&self, uuid: Uuid, look: impl FnOnce(&Cast) -> R) -> Option<R> {
        let inner = self.inner.lock();
        inner.casts.iter().find(|c| c.uuid == uuid).map(look)
    }

    /// Send a command and wait for its result. `method` and `request` are
    /// HA's names for them, in its errors.
    pub async fn send(
        &self,
        uuid: Uuid,
        command: Command,
        method: &str,
        request: &str,
        seconds: u32,
    ) -> Result<(), ServiceError> {
        let failed = |why: String| {
            ServiceError::Failed(format!("CastMediaPlayerEntity.{method} Failed: {why}"))
        };
        let (reply, result) = oneshot::channel();
        let op = Op { command, reply };
        match self.with(uuid, |cast| cast.ops.try_send(op)) {
            Some(Ok(())) => {}
            Some(Err(mpsc::error::TrySendError::Full(_))) => {
                return Err(failed(format!("Failed to execute {request}.")));
            }
            Some(Err(mpsc::error::TrySendError::Closed(_))) | None => {
                return Err(ServiceError::Failed("Chromecast is not available.".into()));
            }
        }
        match tokio::time::timeout(Duration::from_secs(seconds.into()), result).await {
            Ok(Ok(Ok(()))) => Ok(()),
            Ok(Ok(Err(Failure::Connecting(host, port)))) => {
                Err(failed(format!("Chromecast {host}:{port} is connecting...")))
            }
            Ok(Ok(Err(Failure::Failed)) | Err(_)) => {
                Err(failed(format!("Failed to execute {request}.")))
            }
            Err(_) => Err(failed(format!(
                "Execution of {request} timed out after {seconds}.0 s."
            ))),
        }
    }

    /// The entry is stopped: its connections end and nothing is written
    /// after. Its entities go with their states, unless `hars` is stopping.
    pub fn stop(&self) {
        let mut inner = self.inner.lock();
        inner.alive = false;
        let casts = std::mem::take(&mut inner.casts);
        drop(inner);
        let stopping = crate::esphome::is_stopping(self.hass());
        for cast in casts {
            cast.task.abort();
            if let Some(ident) = cast.ident.filter(|_| !stopping) {
                self.components.media_players().remove(&ident.entity_id);
                self.hass().remove_state(&ident.entity_id);
            }
        }
    }
}

/// What `Components` holds for the entry: not the hub, which goes with the
/// entry's task.
pub(super) struct Follow(pub std::sync::Weak<Hub>);

impl crate::components::Follower for Follow {
    fn registry_changed(&self, components: &Components) {
        if let Some(hub) = self.0.upgrade() {
            hub.follow(components);
        }
    }
}

impl Hub {
    /// `Entity._async_registry_updated` and
    /// `_async_device_registry_updated`: an entity takes its new id, name
    /// or icon. One whose row is gone or disabled runs on until the entry is
    /// set up again.
    fn follow(self: &Arc<Self>, components: &Components) {
        let registries = components.registries();
        let mut inner = self.inner.lock();
        if !inner.alive {
            return;
        }
        let mut write = Vec::new();
        let mut renamed = Vec::new();
        for (i, cast) in inner.casts.iter_mut().enumerate() {
            let Some(ident) = &cast.ident else {
                continue;
            };
            if !Ident::has_row(&registries, cast.uuid) {
                continue;
            }
            let fresh = Ident::read(self.hass(), &registries, cast.uuid, &cast.name);
            let Some(fresh) = fresh.filter(|fresh| fresh != ident) else {
                continue;
            };
            if fresh.entity_id != ident.entity_id {
                self.hass().remove_state(&ident.entity_id);
                let player = Player::new(self.clone(), cast.uuid, fresh.entity_id.clone());
                renamed.push((ident.entity_id.clone(), player));
            }
            cast.ident = Some(fresh);
            write.push(i);
        }
        self.write(inner, &write);
        // All old ids go before the new come: two entities can swap theirs.
        for (old, _) in &renamed {
            components.media_players().remove(old);
        }
        for (_, player) in renamed {
            components.media_players().add(Arc::new(player));
        }
    }
}

impl std::fmt::Debug for Hub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct(DOMAIN).finish_non_exhaustive()
    }
}
