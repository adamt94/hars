//! What a node asks of Home Assistant: its `homeassistant.action`,
//! `homeassistant.event` and `homeassistant.tag_scanned` (`manager.py`'s
//! `async_on_service_call`), and the states its `homeassistant` sensors
//! follow (`async_on_state_subscription`).
//!
//! A node may call actions only if its entry's `allow_service_calls` option
//! says so. HA renders a refused call's templates first and tells the user
//! in a repair issue; here nothing of a refused call runs, and the log has
//! it (there are no repair issues yet).

use super::client::{ApiError, Command};
use super::entity::Link;
use super::frame::MAX_PAYLOAD;
use super::proto::{ActionRequest, ActionResponse, StateRequest, encode_home_assistant_state, msg};
use ha_core::py::{eq_json, str_json};
use ha_core::template::{Home, Mode, Template, TemplateError, Var, Vars, run};
use ha_core::{
    Attributes, Context, EntityId, Event, EventFeed, EventKind, Hass, ServiceData, ServiceError,
    State,
};
use ha_registry::Registry;
use parking_lot::RwLock;
use serde_json::{Value, json};
use std::future::poll_fn;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::task::Poll;
use tokio::sync::mpsc;
use tokio::task::JoinSet;

/// Calls of one node running at once; more are refused (`PERF.md` rule 5).
pub const MAX_CALLS: usize = 64;
/// States one node can follow.
pub const MAX_STATES: usize = 1024;
/// Changes waiting for a node that reads slowly, as a WebSocket client's
/// outbox: with more it is disconnected, and gets the states of then when it
/// comes back.
pub const MAX_WAITING: usize = 4096;
/// `MAX_LENGTH_EVENT_EVENT_TYPE`.
const MAX_EVENT_TYPE: usize = 64;

/// A state, or an attribute of one, a node follows.
struct Followed {
    entity_id: EntityId,
    attribute: String,
    /// The first change it hears of, by its number in the [`Changes`]: the
    /// node got a newer state than those before when it asked.
    since: u64,
}

impl Followed {
    /// Whether a change of its entity is one the node wants to hear of.
    fn changed<'a>(&self, old: &'a State, new: &'a State) -> bool {
        if self.attribute.is_empty() {
            return old.state != new.state;
        }
        let (old, new) = (&old.attributes, &new.attributes);
        let of = |a: &'a Attributes| a.get(&self.attribute);
        !eq_json(
            of(old).unwrap_or(&Value::Null),
            of(new).unwrap_or(&Value::Null),
        )
    }
}

type FollowedStates = Arc<RwLock<Vec<Followed>>>;

/// Changes of the followed states.
struct Changes {
    feed: EventFeed,
    counts: Arc<Counts>,
    received: u64,
}

#[derive(Default)]
struct Counts {
    waiting: AtomicUsize,
    /// How many were ever queued. Moves only while the followed states are
    /// locked for reading.
    queued: AtomicU64,
}

/// One node's requests. Calls keep running when the node disconnects (a
/// battery node sends one and goes to sleep); its states don't.
pub struct Requests {
    hass: Hass,
    link: Arc<Link>,
    registry: Option<Arc<Registry>>,
    allowed: bool,
    calls: JoinSet<()>,
    followed: FollowedStates,
    changes: Option<Changes>,
}

impl Requests {
    pub(super) fn new(
        hass: Hass,
        link: Arc<Link>,
        registry: Option<Arc<Registry>>,
        allowed: bool,
    ) -> Self {
        Self {
            hass,
            link,
            registry,
            allowed,
            calls: JoinSet::new(),
            followed: FollowedStates::default(),
            changes: None,
        }
    }

    #[cfg(test)]
    pub fn follows(&self) -> usize {
        self.followed.read().len()
    }

    pub fn on_disconnect(&mut self) {
        self.changes = None;
        self.followed.write().clear();
    }

    /// `async_on_service_call`.
    pub async fn on_action(&mut self, request: ActionRequest, device_id: Option<&str>) {
        let node = self.link.node();
        let Some((domain, name)) = request.service.split_once('.') else {
            tracing::error!("{}: invalid action {:?}", node.title, request.service);
            return;
        };
        if !request.is_event && !self.allowed {
            tracing::error!(
                "{}: Service call {domain}.{name} rejected: the entry's `allow_service_calls` \
                 option is off",
                node.title
            );
            return;
        }
        let mut data = ServiceData::new();
        for (key, value) in request.data {
            data.insert(key, Value::String(value));
        }
        if !request.data_template.is_empty() {
            let templates = request.data_template;
            let mut vars = Vars::new();
            for (name, value) in request.variables {
                vars.insert(name, Var::str(&value));
            }
            match render(&self.hass, templates, vars, Mode::Lenient).await {
                Ok(rendered) => data.extend(rendered),
                Err(e) => {
                    tracing::error!("Error rendering data template for {}: {e}", node.host);
                    return;
                }
            }
        }
        if request.is_event {
            if domain != super::DOMAIN || request.service.chars().count() > MAX_EVENT_TYPE {
                tracing::error!(
                    "Can only generate events under esphome domain! ({})",
                    node.host
                );
                return;
            }
            let (kind, data) = match (name, device_id) {
                // `tag.async_scan_tag`.
                ("tag_scanned", Some(device)) => {
                    let Some(tag) = data.get("tag_id") else {
                        tracing::error!("{}: a scanned tag without an id", node.title);
                        return;
                    };
                    let name = self.tag_name(tag);
                    let data = json!({"tag_id": tag, "name": name, "device_id": device});
                    ("tag_scanned".into(), data)
                }
                _ => {
                    data.entry("device_id").or_insert(json!(device_id));
                    (request.service.into(), Value::Object(data))
                }
            };
            let now = self.hass.clock().now();
            let kind = EventKind::Custom { name: kind, data };
            self.hass
                .bus()
                .fire(Event::new(kind, now, Context::at(now)));
            return;
        }

        while self.calls.try_join_next().is_some() {}
        if self.calls.len() >= MAX_CALLS {
            tracing::error!(
                "{}: {MAX_CALLS} actions are still running; {domain}.{name} dropped",
                node.title
            );
            return;
        }
        let call = Call {
            hass: self.hass.clone(),
            link: self.link.clone(),
            session: self.link.session(),
            domain: domain.to_owned(),
            service: name.to_owned(),
            data,
            id: request.call_id,
            wants_response: request.call_id != 0 && request.wants_response,
            template: request.response_template,
        };
        // Run it up to its first wait here, as HA's eager tasks do: calls
        // start in the order the node made them.
        let mut call = Box::pin(call.run());
        if poll_fn(|cx| Poll::Ready(call.as_mut().poll(cx)))
            .await
            .is_pending()
        {
            self.calls.spawn(call);
        }
    }

    /// The name of a tag, which its entity has.
    fn tag_name(&self, tag: &Value) -> Option<String> {
        let registry = self.registry.as_ref()?;
        let entity = registry.entity_by_unique_id("tag", "tag", tag.as_str()?)?;
        let name = entity.name.clone().filter(|name| !name.is_empty());
        name.or_else(|| entity.original_name.clone())
    }

    /// `async_on_state_subscription` and `async_on_state_request`: the
    /// message to answer with, if there is such a state.
    pub fn on_state_request(&mut self, request: &StateRequest) -> Option<Vec<u8>> {
        let entity_id = EntityId::parse(&request.entity_id.to_lowercase()).ok()?;
        if !request.once {
            if self.followed.read().len() >= MAX_STATES {
                let title = &self.link.node().title;
                tracing::error!("{title}: follows {MAX_STATES} states; {entity_id} ignored");
                return None;
            }
            // One feed for all, which wakes only for what the node wants.
            if self.changes.is_none() {
                self.changes = Some(follow(&self.hass, &self.followed));
            }
        }
        // The state, and which changes are older than it: of those the node
        // isn't told any more. (Locked as a write does it: the states, then
        // the bus and what is followed.)
        let state = self.hass.states().get_then(&entity_id, |state| {
            let Some(changes) = &self.changes else {
                return;
            };
            let since = changes.counts.queued.load(Ordering::Relaxed);
            let mut followed = self.followed.write();
            // Without the attribute there is no answer, and they stay.
            let attribute = &request.attribute;
            let answered =
                state.is_some_and(|s| attribute.is_empty() || s.attributes.contains_key(attribute));
            for f in followed.iter_mut().filter(|_| answered) {
                if f.entity_id == entity_id && f.attribute == request.attribute {
                    f.since = since;
                }
            }
            if !request.once {
                followed.push(Followed {
                    entity_id: entity_id.clone(),
                    attribute: request.attribute.clone(),
                    since,
                });
            }
        })?;
        encode_state(&request.entity_id, &request.attribute, &state)
    }

    /// The next change of a state the node follows, as messages. Never, if
    /// it follows none. An error if too many wait. Cancel-safe.
    pub async fn next_states(&mut self) -> Result<Vec<Vec<u8>>, ApiError> {
        let Some(changes) = &mut self.changes else {
            return std::future::pending().await;
        };
        let Some(event) = changes.feed.recv().await else {
            return std::future::pending().await;
        };
        let number = changes.received;
        changes.received += 1;
        if changes.counts.waiting.fetch_sub(1, Ordering::Relaxed) > MAX_WAITING {
            return Err(ApiError::Timeout("the node to read the states it follows"));
        }
        Ok(wanted(&self.followed.read(), &event)
            .filter(|(f, _)| f.since <= number)
            .filter_map(|(f, new)| encode_state(f.entity_id.as_str(), &f.attribute, new))
            .collect())
    }
}

fn follow(hass: &Hass, followed: &FollowedStates) -> Changes {
    let followed = followed.clone();
    let counts = Arc::new(Counts::default());
    let counted = counts.clone();
    let feed = hass.bus().subscribe_lossless(move |event| {
        // Every event of the instance comes by here.
        if !matches!(event.kind, EventKind::StateChanged { .. }) {
            return false;
        }
        let followed = followed.read();
        let queue = wanted(&followed, event).next().is_some()
            && counted.waiting.fetch_add(1, Ordering::Relaxed) < MAX_WAITING;
        if queue {
            counted.queued.fetch_add(1, Ordering::Relaxed);
        }
        queue
    });
    Changes {
        feed,
        counts,
        received: 0,
    }
}

/// What a state change means for a node
/// (`_send_home_assistant_state_event`): the followed things it changed,
/// and the new state.
fn wanted<'a>(
    followed: &'a [Followed],
    event: &'a Event,
) -> impl Iterator<Item = (&'a Followed, &'a State)> {
    let change = match &event.kind {
        EventKind::StateChanged {
            entity_id,
            old_state: Some(old),
            new_state: Some(new),
        } => Some((entity_id, &**old, &**new)),
        _ => None,
    };
    change.into_iter().flat_map(move |(id, old, new)| {
        let wants = move |f: &&Followed| f.entity_id == *id && f.changed(old, new);
        followed.iter().filter(wants).map(move |f| (f, new))
    })
}

/// `_send_home_assistant_state`: `None` if it lacks the attribute, or if it
/// is too long for a message.
fn encode_state(entity_id: &str, attribute: &str, state: &State) -> Option<Vec<u8>> {
    let text = if attribute.is_empty() {
        state.state.as_str().into()
    } else {
        match state.attributes.get(attribute)? {
            Value::Bool(true) => "on".into(),
            Value::Bool(false) => "off".into(),
            other => str_json(other),
        }
    };
    Some(encode_home_assistant_state(entity_id, &text, attribute))
        .filter(|message| message.len() <= MAX_PAYLOAD)
}

/// `render_complex` of a mapping: every template's result, or the first
/// error.
async fn render(
    hass: &Hass,
    templates: Vec<(String, String)>,
    vars: Vars,
    mode: Mode,
) -> Result<ServiceData, TemplateError> {
    let home = Home::new(hass.clone());
    let rendered = run::run(move || {
        let mut out = ServiceData::new();
        for (key, source) in templates {
            let r = Template::new(&source).render_vars(Some(&home), &vars, mode, true);
            for (_, line) in &r.log {
                tracing::warn!("{line}");
            }
            out.insert(key, Var::rendered(&r.result?).to_json());
        }
        Ok(out)
    });
    rendered
        .await
        .unwrap_or_else(|| Err(TemplateError("the render thread failed".into())))
}

/// One call a node made.
struct Call {
    hass: Hass,
    link: Arc<Link>,
    /// The connection the call came by, which alone gets the answer: after
    /// a restart the node uses its call ids again.
    session: Option<mpsc::Sender<Command>>,
    domain: String,
    service: String,
    data: ServiceData,
    /// 0: the node doesn't ask how it went.
    id: u32,
    wants_response: bool,
    template: String,
}

impl Call {
    async fn run(mut self) {
        let data = std::mem::take(&mut self.data);
        let (domain, service) = (&self.domain, &self.service);
        let result = self
            .hass
            .call_service(domain, service, data, None, self.wants_response, None)
            .await;
        let result = match result {
            Ok(response) if self.wants_response => self.response(response).await,
            Ok(_) => Ok(Vec::new()),
            Err(e) => Err(e),
        };
        let mut reply = ActionResponse {
            call_id: self.id,
            ..Default::default()
        };
        let mut answered = self.id != 0;
        match result {
            Ok(data) if data.len() > MAX_PAYLOAD - 64 => {
                reply.error_message = "The response is too long".into();
            }
            Ok(data) => {
                reply.success = true;
                reply.response_data = data;
            }
            Err(e) => {
                // What HA doesn't catch isn't answered either.
                answered &= match e {
                    ServiceError::Unknown(_) => false,
                    ServiceError::Failed(_) | ServiceError::Translated(_) => self.wants_response,
                    _ => true,
                };
                reply.error_message = e.ha_str();
                if !answered {
                    let title = &self.link.node().title;
                    let why = &reply.error_message;
                    tracing::error!("{title}: action {domain}.{service} failed: {why}");
                }
            }
        }
        if answered {
            let packet = Command::Packet(msg::HOMEASSISTANT_ACTION_RESPONSE, reply.encode());
            if let Err(why) = self.link.queue_on(self.session.take(), packet) {
                let title = &self.link.node().title;
                tracing::warn!("{title}: action {domain}.{service} isn't answered: {why}");
            }
        }
    }

    /// The JSON a node gets for a response.
    async fn response(&self, response: Option<ServiceData>) -> Result<Vec<u8>, ServiceError> {
        let response = response.map_or(Value::Null, Value::Object);
        let shown = if self.template.is_empty() {
            json!({ "response": response })
        } else {
            let templates = vec![("response".to_owned(), self.template.clone())];
            let mut vars = Vars::new();
            vars.insert("response".to_owned(), Var::json(&response));
            let rendered = render(&self.hass, templates, vars, Mode::Strict).await;
            Value::Object(rendered.map_err(|e| {
                ServiceError::Failed(format!("Error rendering response template: {e}"))
            })?)
        };
        serde_json::to_vec(&shown).map_err(|e| ServiceError::Unknown(e.to_string()))
    }
}
