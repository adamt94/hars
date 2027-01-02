//! Config flows: adding an integration from the UI. HA's
//! `data_entry_flow.py` (`FlowManager`, `FlowHandler`) and
//! `config_entries.py` (`ConfigEntriesFlowManager`, `ConfigFlow`).
//!
//! An integration registers a [`Handler`]; a flow is one [`Flow`] it makes,
//! whose fields are what the flow remembers between steps. Each step
//! returns a [`Step`]: a form to fill in, an abort, or the entry to create.
//! The [`Manager`] keeps the flows in progress, checks what a form is sent
//! against its schema, and on `CreateEntry` adds the entry, starts its
//! integration and waits for the first setup attempt, as HA's `async_add`
//! does before the flow's reply.
//!
//! An integration whose manifest has `single_config_entry` (`mqtt`) is
//! refused a user's flow once it has an entry that isn't ignored
//! (`single_instance_allowed`, translated by `homeassistant`), and the
//! entry one of its flows makes ends its other flows, as in HA.
//!
//! Forms are `voluptuous` schemas as far as the flows need them: plain
//! `str`, `int` ranges and `vol.In`, and HA's text, number, select and
//! boolean selectors (with `description={"suggested_value": …}`), each
//! serialized as `voluptuous_serialize` does and checked with HA's
//! messages. A field's default is checked like a value sent.
//!
//! Where `hars` differs from HA, on purpose:
//! - User flows are supported, and the flows of an existing entry
//!   ([`OF_ENTRY`]): reauthentication (`tuya`, `esphome`, `bthome`), reconfigure
//!   and options (`esphome`). Discovery, import and subentry flows, and
//!   steps that are menus, are still pending.
//! - A handler must abort when its unique id is configured
//!   ([`Cx::abort_if_unique_id_configured`]). If one asks for an entry
//!   anyway the flow aborts with `already_configured`; HA replaces the old
//!   entry and logs that the integration should have aborted. Only
//!   `homekit_controller`'s old entry is replaced here too.
//! - The flow leaves the list when its entry is made, before the entry's
//!   setup ends (HA removes it after).
//! - A flow deleted while one of its steps runs (a request waiting for a
//!   device) ends that step there, with what it holds (a socket, a
//!   timer), and the request answers `UnknownFlow`. HA lets the step run
//!   to its end and answers with an abort the step returns (or
//!   `UnknownFlow` for anything else). A step that has already ended when
//!   the deletion comes is answered as HA answers it, and what it did (a
//!   changed entry, a reload) stands, as in HA.
//! - An integration with no way to stop (all but `switchbot_cloud` and
//!   `mobile_app`) is removed as HA removes one that can't unload: the
//!   entry and its registry rows go, and its entities stay until a
//!   restart (`require_restart`).
//!
//! - A removal that comes while an entry's first setup attempt still runs
//!   waits for that attempt, as HA's does (they share the entry's
//!   `setup_lock`). The lock is the entry's task's, whether a flow or
//!   start-up started it, and whatever became of the request.
//! - A flow nobody answers doesn't stay for ever. One left alone for
//!   [`EXPIRES`] is dropped when the next flow starts, and at most
//!   [`MAX_FLOWS`] are kept (idle user flows go first, oldest first). HA
//!   keeps every abandoned form until it restarts; `hars` bounds what a
//!   client that vanished (or an admin's script) can leave in memory.
//! - Flows and removals work only when the entries and both registries
//!   can be saved ([`Manager::new`]); otherwise the views say why
//!   ([`Unwritable`]).
//!
//! Nothing here runs or wakes while no flow is open: a flow lives from its
//! first form until it is answered or deleted (the dialog closing deletes
//! it), with no timer. A flow whose client vanished without deleting it
//! is the one thing left in memory (its id, step and schema), until the
//! next flow starts after it has expired.

use crate::components::Components;
use crate::config_entries::{ConfigEntries, EntryState, Status};
use crate::plugin::{PluginManager, STORE_DOMAIN};
use crate::{Endpoints, Running, switchbot_cloud};
use ha_core::Hass;
use parking_lot::Mutex;
use serde_json::{Map, Value, json};
use std::borrow::Cow;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::time::Instant;

/// How many flows are kept in progress. Starting one more drops the one
/// longest untouched.
pub const MAX_FLOWS: usize = 16;
/// How long a flow nobody touches is kept. It is dropped when the next
/// flow starts, not by a timer.
pub const EXPIRES: Duration = Duration::from_secs(60 * 60);

/// The flow handlers, by domain (`HANDLERS` in `config_entries.py`).
pub const HANDLERS: &[&Handler] = &[
    &crate::bthome::config_flow::HANDLER,
    &crate::cast::config_flow::HANDLER,
    &crate::esphome::config_flow::HANDLER,
    &crate::govee_light_local::HANDLER,
    #[cfg(feature = "homekit")]
    &crate::homekit::config_flow::HANDLER,
    #[cfg(feature = "homekit")]
    &crate::homekit_controller::HANDLER,
    &crate::hue::config_flow::HANDLER,
    &crate::lifx::config_flow::HANDLER,
    &crate::matter::config_flow::HANDLER,
    #[cfg(feature = "mqtt")]
    &crate::mqtt::config_flow::HANDLER,
    &crate::octopus::config_flow::HANDLER,
    &crate::shelly::config_flow::HANDLER,
    &switchbot_cloud::config_flow::HANDLER,
    #[cfg(feature = "tplink")]
    &crate::tplink::HANDLER,
    &crate::tuya::config_flow::HANDLER,
    &crate::vesync::config_flow::HANDLER,
    &crate::wiz::config_flow::HANDLER,
    &crate::wled::config_flow::HANDLER,
    &crate::zwave_js::config_flow::HANDLER,
];

/// `SOURCE_USER`.
pub const SOURCE_USER: &str = "user";
/// `SOURCE_RECONFIGURE`: what the flow view starts when given an entry.
pub const SOURCE_RECONFIGURE: &str = "reconfigure";
/// `SOURCE_REAUTH`: what an integration starts when its login is refused.
pub const SOURCE_REAUTH: &str = "reauth";
/// An options flow, which HA keeps in a manager of its own
/// (`OptionsFlowManager`). It starts at the step [`OPTIONS_STEP`].
const SOURCE_OPTIONS: &str = "options";
const OPTIONS_STEP: &str = "init";

type OfEntry = fn(&str, &Map<String, Value>) -> Box<dyn Flow>;

/// The integrations with flows for an entry that exists: from which
/// sources, and how one is made.
const OF_ENTRY: &[(&str, &[&str], OfEntry)] = &[
    (crate::bthome::DOMAIN, &[SOURCE_REAUTH], |_, entry| {
        crate::bthome::config_flow::reauth(entry)
    }),
    (
        crate::esphome::DOMAIN,
        &[SOURCE_REAUTH, SOURCE_RECONFIGURE, SOURCE_OPTIONS],
        crate::esphome::config_flow::of_entry,
    ),
    #[cfg(feature = "homekit")]
    (
        crate::homekit::DOMAIN,
        &[SOURCE_OPTIONS],
        crate::homekit::config_flow::options,
    ),
    (
        crate::wled::DOMAIN,
        &[SOURCE_OPTIONS, SOURCE_RECONFIGURE],
        crate::wled::config_flow::of_entry,
    ),
    (crate::tuya::DOMAIN, &[SOURCE_REAUTH], |_, entry| {
        crate::tuya::config_flow::reauth(entry)
    }),
];

/// The step a flow from `source` starts at.
fn first_step(source: &str) -> &str {
    match source {
        SOURCE_OPTIONS => OPTIONS_STEP,
        source => source,
    }
}

/// How a flow from `source` for an entry of the integration is made, if it
/// has any.
fn of_entry(domain: &str, source: &str) -> Option<OfEntry> {
    let mut all = OF_ENTRY.iter();
    let (_, _, new) = all.find(|(d, sources, _)| *d == domain && sources.contains(&source))?;
    Some(*new)
}

/// `supports_reconfigure`.
pub fn supports_reconfigure(domain: &str) -> bool {
    of_entry(domain, SOURCE_RECONFIGURE).is_some()
}

pub type StepFuture<'a> = Pin<Box<dyn Future<Output = Step> + Send + 'a>>;

/// A config flow's class: `class …ConfigFlow(ConfigFlow, domain=DOMAIN)`.
pub struct Handler {
    pub domain: &'static str,
    /// The class's name, which HA's errors quote.
    pub class: &'static str,
    /// `VERSION` and `MINOR_VERSION`, written to the entry.
    pub version: u32,
    pub minor_version: u32,
    /// The steps it has (`async_step_<id>`); a flow starts at its source's.
    pub steps: &'static [&'static str],
    /// The manifest's `single_config_entry`: a user's flow is refused
    /// (`single_instance_allowed`) once the integration has an entry that
    /// isn't ignored, and the entry one flow makes ends the others.
    pub single_config_entry: bool,
    /// A new flow.
    pub new: fn() -> Box<dyn Flow>,
}

/// One flow in progress (HA's `ConfigFlow` instance).
pub trait Flow: Send {
    /// `async_step_<step_id>`: `input` is `None` when the step is shown
    /// (first, or again), and the form's values, checked against the
    /// form's schema, when it is answered.
    fn step<'a>(
        &'a mut self,
        cx: &'a mut Cx<'_>,
        step_id: &'a str,
        input: Option<Map<String, Value>>,
    ) -> StepFuture<'a>;

    /// The context's `title_placeholders["name"]`, if the flow changes it.
    fn title_name(&self) -> Option<String> {
        None
    }
}

/// Another entry of the flow's integration: its source, title and data.
#[cfg(feature = "homekit")]
pub(crate) type Also = (&'static str, String, Map<String, Value>);

/// What a step sees of the rest of `hars`.
pub struct Cx<'a> {
    pub(crate) components: &'a Components,
    pub hass: &'a Hass,
    /// Where the integrations' services are.
    pub endpoints: &'a Endpoints,
    pub(crate) entries: &'a ConfigEntries,
    #[cfg(feature = "tplink")]
    pub(crate) pending_secret: &'a mut Option<crate::tplink::tpap::Pending>,
    /// The keys of a new pairing, which it has to end if no entry comes of
    /// it.
    #[cfg(feature = "homekit")]
    pub(crate) pairing: &'a mut Option<crate::homekit_controller::Unclaimed>,
    /// Entries that come with the flow's own: flows of their own in HA,
    /// which end at once.
    #[cfg(feature = "homekit")]
    pub(crate) also: &'a mut Vec<Also>,
    /// Held once [`Cx::alone`] was asked for, until the entry is added.
    #[cfg(feature = "homekit")]
    adding: (
        &'a Arc<tokio::sync::Mutex<()>>,
        &'a mut Option<tokio::sync::OwnedMutexGuard<()>>,
    ),
    domain: &'a str,
    unique_id: &'a mut Option<String>,
    /// An entry to reload once the step has answered
    /// (`async_schedule_reload`).
    reload: &'a mut Option<String>,
}

impl Cx<'_> {
    /// `async_set_unique_id(unique_id, raise_on_progress=False)`.
    pub fn set_unique_id(&mut self, unique_id: &str) {
        *self.unique_id = Some(unique_id.to_owned());
    }

    /// For what is chosen by the entries there are: no other is added from
    /// here until the one this step makes is.
    #[cfg(feature = "homekit")]
    pub(crate) async fn alone(&mut self) {
        let (lifecycle, held) = &mut self.adding;
        if held.is_none() {
            **held = Some(lifecycle.clone().lock_owned().await);
        }
    }

    /// Whether the flow has a unique id yet.
    pub fn has_unique_id(&self) -> bool {
        self.unique_id.is_some()
    }

    /// `_async_current_ids(include_ignore=False)`: the unique ids of this
    /// integration's entries.
    pub fn current_unique_ids(&self) -> Vec<String> {
        self.entries.unique_ids(self.domain)
    }

    /// `_async_abort_entries_match({key: value})`: whether an entry of
    /// this integration has that value in its data.
    pub fn entry_with_data(&self, key: &str, value: &str) -> bool {
        self.entries.has_data(self.domain, key, value)
    }

    /// `_async_current_entries()` of a user's flow: each entry of this
    /// integration that isn't ignored, as (its unique id, `data[key]`).
    pub fn current_entries(&self, key: &str) -> Vec<(Option<String>, Option<String>)> {
        self.entries
            .list()
            .unwrap_or_default()
            .iter()
            .filter(|e| e.get("domain").and_then(Value::as_str) == Some(self.domain))
            .filter(|e| !crate::config_entries::ignored(e))
            .map(|e| {
                let text = |v: Option<&Value>| v.and_then(Value::as_str).map(str::to_owned);
                (
                    text(e.get("unique_id")),
                    text(e.get("data").and_then(|d| d.get(key))),
                )
            })
            .collect()
    }

    /// `_abort_if_unique_id_configured(updates={key: value})`: an entry of
    /// this integration with the flow's unique id has `value` put in its
    /// data, and is reloaded once the step has answered if that changed it
    /// while it was set up or waiting for a retry; then the flow aborts.
    /// An ignored entry gets the value too, and is not in the way of a flow
    /// the user started.
    pub fn abort_if_unique_id_configured_updating(
        &mut self,
        key: &str,
        value: &str,
    ) -> Option<Step> {
        let unique_id = self.unique_id.as_deref()?;
        let entry = self.entries.find_unique(self.domain, unique_id)?;
        let entry_id = entry.get("entry_id").and_then(Value::as_str)?.to_owned();
        let mut data = entry
            .get("data")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        data.insert(key.to_owned(), Value::String(value.to_owned()));
        let state = self.entries.runtime(&entry_id).map(|r| r.state);
        if self.entries.update_data(&entry_id, data)
            && (matches!(state, Some(EntryState::Loaded | EntryState::SetupRetry))
                // Repairing an invalid renderer location also recovers setup errors.
                || (self.domain == "dlna_dmr" && state == Some(EntryState::SetupError)))
        {
            *self.reload = Some(entry_id);
        }
        if crate::config_entries::ignored(&entry) {
            return None;
        }
        Some(Step::abort("already_configured"))
    }

    /// The entry of this integration with the flow's unique id.
    pub fn configured(&self) -> Option<Map<String, Value>> {
        self.entries
            .find_unique(self.domain, self.unique_id.as_deref()?)
    }

    /// The title of another of this integration's entries that has `value`
    /// in its data and isn't ignored.
    pub fn other_entry_with_data(&self, entry_id: &str, key: &str, value: &str) -> Option<String> {
        self.entries.list()?.iter().find_map(|e| {
            let is = |k: &str, v: &str| e.get(k).and_then(Value::as_str) == Some(v);
            (is("domain", self.domain)
                && !is("entry_id", entry_id)
                && !crate::config_entries::ignored(e)
                && e.get("data")?.get(key)? == value)
                .then(|| e.get("title")?.as_str().map(str::to_owned))
                .flatten()
        })
    }

    /// `_abort_if_unique_id_configured(updates=updates)` returning the existing
    /// entry's title when already configured (for flows like `esphome` that
    /// include the title in abort `description_placeholders`).
    pub fn abort_if_unique_id_configured_updating_map(
        &mut self,
        updates: Map<String, Value>,
    ) -> Option<String> {
        let unique_id = self.unique_id.as_deref()?;
        let entry = self.entries.find_unique(self.domain, unique_id)?;
        let entry_id = entry.get("entry_id").and_then(Value::as_str)?.to_owned();
        let mut data = entry
            .get("data")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        for (k, v) in updates {
            data.insert(k, v);
        }
        let state = self.entries.runtime(&entry_id).map(|r| r.state);
        if self.entries.update_data(&entry_id, data)
            && matches!(state, Some(EntryState::Loaded | EntryState::SetupRetry))
        {
            *self.reload = Some(entry_id);
        }
        if crate::config_entries::ignored(&entry) {
            return None;
        }
        Some(
            entry
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
        )
    }

    /// `_abort_if_unique_id_configured`: the abort, if an entry of this
    /// integration has the flow's unique id. An ignored entry is not in
    /// the way of a flow the user started.
    pub fn abort_if_unique_id_configured(&self) -> Option<Step> {
        let unique_id = self.unique_id.as_deref()?;
        self.entries
            .find_unique(self.domain, unique_id)
            .filter(|entry| !crate::config_entries::ignored(entry))
            .map(|_| Step::abort("already_configured"))
    }
}

/// A form field's default value (`vol.Optional(name, default=…)`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DefaultVal {
    Str(Cow<'static, str>),
    Int(i64),
    Bool(bool),
    /// `default=None`: the field takes `None`, which its check then sees
    /// (voluptuous checks a default like a value sent).
    Null,
    #[cfg(feature = "homekit")]
    List(Vec<String>),
}

impl DefaultVal {
    fn to_value(&self) -> Value {
        match self {
            Self::Str(s) => Value::String(s.as_ref().to_owned()),
            Self::Int(n) => json!(n),
            Self::Bool(b) => json!(b),
            Self::Null => Value::Null,
            #[cfg(feature = "homekit")]
            Self::List(all) => json!(all),
        }
    }
}

/// A form's field: a key of its `vol.Schema` and what it accepts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Field {
    pub name: Cow<'static, str>,
    /// `vol.Required` (else `vol.Optional`).
    pub required: bool,
    pub kind: Kind,
    /// `vol.Optional(name, default=…)`: what a form sent without it gets.
    pub default: Option<DefaultVal>,
    /// `description={"suggested_value": …}`: what the form shows filled in,
    /// which a form sent without it doesn't get.
    pub suggested: Option<Value>,
}

/// What a field accepts. A flow that needs a choice (`vol.In`) adds its
/// kind here, with its `voluptuous_serialize` form and its check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    /// `str`.
    Str,
    /// `vol.All(str, vol.Strip)`.
    Stripped,
    /// `bool`.
    Bool,
    /// `int` within `min..=max` (e.g. `cv.port`: `1..=65535`).
    IntRange { min: i64, max: i64 },
    /// `vol.In({value: label, ...})`: one of the values, shown by label.
    Select(Vec<(String, String)>),
    /// `cv.multi_select({value: label, …})`: a list of the values.
    #[cfg(feature = "homekit")]
    Several(&'static [(&'static str, &'static str)]),
    /// One of HA's selectors (`helpers/selector.py`).
    Selector(Selector),
}

/// A selector, with the config HA serializes for it and its check.
#[derive(Debug, Clone, PartialEq)]
pub enum Selector {
    QrCode {
        data: String,
        scale: u8,
        error_correction_level: &'static str,
    },
    /// `TextSelector(type=text)`, or `type=password`.
    Text { password: bool },
    /// `NumberSelector(mode=box, …)`, and `vol.Coerce(int)` after it when
    /// `int` (`vol.All(NumberSelector(…), vol.Coerce(int))`).
    Number {
        min: Option<f64>,
        max: Option<f64>,
        /// `None`: `step="any"`.
        step: Option<f64>,
        unit: Option<&'static str>,
        int: bool,
    },
    /// `SelectSelector(options=[…], mode=dropdown)` of plain strings.
    Select {
        options: &'static [&'static str],
        translation_key: Option<&'static str>,
    },
    /// `BooleanSelector()`.
    Boolean,
    /// `SelectSelector(options=[], custom_value=True, multiple=True)`: any
    /// texts, as a list.
    Texts,
    /// `EntitySelector(include_entities=…, multiple=…)`.
    #[cfg(feature = "homekit")]
    Entities {
        include: Vec<String>,
        multiple: bool,
    },
}

// `Eq` for `Field`: the numbers are a form's constants, never NaN.
impl Eq for Selector {}

impl Selector {
    /// `Selector.serialize()`, and what `voluptuous_serialize` adds for a
    /// `vol.Coerce(int)` after it.
    fn json(&self, field: &mut Map<String, Value>) {
        let config = match self {
            Self::QrCode {
                data,
                scale,
                error_correction_level,
            } => json!({"qr_code": {
                "data":data, "scale":scale, "error_correction_level":error_correction_level}}),
            Self::Text { password } => json!({"text": {
                "type": if *password { "password" } else { "text" },
                "multiline": false, "multiple": false}}),
            Self::Number {
                min,
                max,
                step,
                unit,
                int,
            } => {
                let mut c = Map::new();
                c.insert("mode".into(), json!("box"));
                if let Some(min) = min {
                    c.insert("min".into(), json!(min));
                }
                if let Some(max) = max {
                    c.insert("max".into(), json!(max));
                }
                c.insert("step".into(), step.map_or(json!("any"), |s| json!(s)));
                if let Some(unit) = unit {
                    c.insert("unit_of_measurement".into(), json!(unit));
                }
                if *int {
                    field.insert("type".into(), json!("integer"));
                }
                json!({ "number": c })
            }
            Self::Select {
                options,
                translation_key,
            } => {
                let mut select = json!({
                    "options": options, "mode": "dropdown", "sort": false,
                    "custom_value": false, "multiple": false});
                if let Some(key) = translation_key {
                    select["translation_key"] = json!(key);
                }
                json!({"select": select})
            }
            Self::Boolean => json!({"boolean": {}}),
            Self::Texts => json!({"select": {
                "options": [], "custom_value": true, "multiple": true, "sort": false}}),
            #[cfg(feature = "homekit")]
            Self::Entities { include, multiple } => json!({"entity": {
                "include_entities": include, "multiple": multiple, "reorder": false}}),
        };
        field.insert("selector".into(), config);
    }

    /// `Selector.__call__` (and the `vol.Coerce(int)` after a number): the
    /// value the step gets, or voluptuous's message.
    fn check(&self, value: &Value) -> Result<Value, String> {
        match self {
            Self::QrCode { data, .. } => match value {
                Value::String(_) | Value::Null => Ok(json!(data)),
                _ => Err("expected str".into()),
            },
            Self::Text { .. } => match value {
                Value::String(_) => Ok(value.clone()),
                _ => Err("expected str".into()),
            },
            Self::Boolean => Ok(Value::Bool(py_bool(value))),
            Self::Texts => match value {
                Value::Array(texts) if texts.iter().all(Value::is_string) => Ok(value.clone()),
                Value::Array(_) => Err("expected str".into()),
                _ => Err("Value should be a list".into()),
            },
            #[cfg(feature = "homekit")]
            Self::Entities { include, multiple } => {
                if !multiple {
                    return entity(include, value);
                }
                match value {
                    // Which are wrong is said by [`Field::wrong_items`].
                    Value::Array(all) => {
                        let all = all.iter().map(|one| entity(include, one));
                        all.collect::<Result<_, _>>().map(Value::Array)
                    }
                    _ => Err("Value should be a list".into()),
                }
            }
            Self::Select { options, .. } => {
                let Some(v) = value.as_str() else {
                    return Err("expected str".into());
                };
                if options.contains(&v) {
                    return Ok(value.clone());
                }
                Err(one_of(options.iter().copied()))
            }
            Self::Number { min, max, int, .. } => {
                let x = py_float(value).ok_or("expected float")?;
                if min.is_some_and(|min| x < min) {
                    return Err(format!("Value {} is too small", ha_core::py::repr_float(x)));
                }
                if max.is_some_and(|max| x > max) {
                    return Err(format!("Value {} is too large", ha_core::py::repr_float(x)));
                }
                if !*int {
                    return Ok(json!(x));
                }
                // `int(x)`: towards zero. HA fails on NaN ("expected int")
                // and crashes on an infinity; `hars` says "expected int".
                if !x.is_finite() || x.abs() >= 9.2e18 {
                    return Err("expected int".into());
                }
                Ok(json!(x.trunc() as i64))
            }
        }
    }
}

/// `cv.entity_id_or_uuid`, and `vol.In` of those there are.
#[cfg(feature = "homekit")]
fn entity(include: &[String], value: &Value) -> Result<Value, String> {
    let said = ha_core::py::str_json(value);
    let id = said.to_lowercase();
    let is_uuid = said.len() == 32 && !said.contains(|c| !matches!(c, '0'..='9' | 'a'..='f'));
    if is_uuid {
        return Ok(value.clone());
    }
    if !value.is_array() && !value.is_object() && ha_core::valid_entity_id(&id) {
        if include.is_empty() || include.contains(&id) {
            return Ok(id.into());
        }
        return Err(one_of(include.iter().map(String::as_str)));
    }
    Err(format!(
        "Entity {said} is neither a valid entity ID nor a valid UUID"
    ))
}

/// Python's `bool(value)` (`vol.Coerce(bool)`), which never fails.
pub(crate) fn py_bool(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// Python's `float(value)` for what JSON can send: a number, a bool, or a
/// string as `float()` reads it. `None` where it raises.
fn py_float(value: &Value) -> Option<f64> {
    match value {
        Value::Number(n) => n.as_f64(),
        Value::Bool(b) => Some(f64::from(u8::from(*b))),
        // `float()` refuses the separators U+001C..U+001F around a number
        // (HA's selector answers `"\u001c1883"` with "expected float"),
        // which the shared parser strips.
        Value::String(s) if s.contains(|c| ('\x1c'..='\x1f').contains(&c)) => None,
        Value::String(s) => crate::num::py_float_str(s),
        _ => None,
    }
}

/// `vol.In`'s message: the values sorted, as Python writes a list of
/// strings.
fn one_of<'a>(values: impl Iterator<Item = &'a str>) -> String {
    let mut values: Vec<&str> = values.collect();
    values.sort_unstable();
    let mut list = String::new();
    for (n, value) in values.iter().enumerate() {
        if n > 0 {
            list.push_str(", ");
        }
        ha_core::py::repr_str(&mut list, value);
    }
    format!("value must be one of [{list}]")
}

impl Field {
    /// `vol.Required(name): str`.
    pub const fn required_str(name: &'static str) -> Self {
        Self::required(name, Kind::Str)
    }

    /// `vol.Required(name): kind`.
    pub const fn required(name: &'static str, kind: Kind) -> Self {
        Self {
            name: Cow::Borrowed(name),
            required: true,
            kind,
            default: None,
            suggested: None,
        }
    }

    /// `vol.Required(name, default=default): kind`.
    #[cfg(feature = "homekit")]
    pub fn required_with(name: &'static str, kind: Kind, default: DefaultVal) -> Self {
        Self {
            default: Some(default),
            ..Self::required(name, kind)
        }
    }

    /// `vol.Required(name, default=default): selector`, `None` for
    /// `default=None`.
    pub fn required_selector(name: &'static str, selector: Selector, default: DefaultVal) -> Self {
        Self {
            name: Cow::Borrowed(name),
            required: true,
            kind: Kind::Selector(selector),
            default: Some(default),
            suggested: None,
        }
    }

    /// `vol.Optional(name, description={"suggested_value": suggested})`
    /// with a selector; `suggested` `None` for no description.
    pub fn optional_selector(
        name: &'static str,
        selector: Selector,
        suggested: Option<Value>,
    ) -> Self {
        Self {
            name: Cow::Borrowed(name),
            required: false,
            kind: Kind::Selector(selector),
            default: None,
            suggested,
        }
    }

    /// `vol.Optional(name, default=default): str`.
    pub const fn optional_str(name: &'static str, default: &'static str) -> Self {
        Self {
            name: Cow::Borrowed(name),
            required: false,
            kind: Kind::Str,
            default: Some(DefaultVal::Str(Cow::Borrowed(default))),
            suggested: None,
        }
    }

    /// `vol.Optional(name, default=default): vol.All(int, vol.Range(min, max))`.
    pub const fn optional_int_range(name: &'static str, default: i64, min: i64, max: i64) -> Self {
        Self {
            name: Cow::Borrowed(name),
            required: false,
            kind: Kind::IntRange { min, max },
            default: Some(DefaultVal::Int(default)),
            suggested: None,
        }
    }

    /// `voluptuous_serialize.convert` of the field.
    fn json(&self) -> Value {
        let mut field = match &self.kind {
            Kind::Str => json!({"type": "string", "name": self.name, "required": self.required}),
            Kind::Stripped => json!({"type": "string", "name": self.name,
                                     "required": self.required, "strip": true}),
            Kind::Bool => json!({"type": "boolean", "name": self.name, "required": self.required}),
            Kind::IntRange { .. } => {
                json!({"type": "integer", "name": self.name, "required": self.required})
            }
            Kind::Select(options) => {
                let options: Vec<Value> = options.iter().map(|(v, l)| json!([v, l])).collect();
                json!({"type": "select", "options": options, "name": self.name,
                       "required": self.required})
            }
            #[cfg(feature = "homekit")]
            Kind::Several(options) => {
                let options: Map<String, Value> = options
                    .iter()
                    .map(|(v, l)| ((*v).to_owned(), json!(l)))
                    .collect();
                json!({"type": "multi_select", "options": options, "name": self.name,
                       "required": self.required})
            }
            Kind::Selector(selector) => {
                let mut field = Map::new();
                selector.json(&mut field);
                field.insert("name".into(), json!(self.name));
                field.insert("required".into(), json!(self.required));
                Value::Object(field)
            }
        };
        if !self.required {
            field["optional"] = json!(true);
        }
        if let Some(default) = &self.default {
            field["default"] = default.to_value();
        }
        if let Some(suggested) = &self.suggested {
            field["description"] = json!({ "suggested_value": suggested });
        }
        field
    }

    fn checks_default(&self) -> bool {
        #[cfg(feature = "homekit")]
        if matches!(self.kind, Kind::Several(_)) {
            return true;
        }
        matches!(self.kind, Kind::Selector(_))
    }

    /// The field's check of a value: what the step gets (a selector's
    /// conversion), or its error message.
    fn check(&self, value: &Value) -> Result<Value, String> {
        match &self.kind {
            Kind::Selector(selector) => selector.check(value),
            Kind::Stripped => match value.as_str() {
                Some(text) => Ok(json!(text.trim())),
                None => Err("expected str".into()),
            },
            _ => self.check_plain(value).map(|()| value.clone()),
        }
    }

    /// The errors that aren't the field's but of what is in it, which HA
    /// lists under `base` with their path.
    fn wrong_items(&self, value: &Value) -> Vec<Value> {
        match (&self.kind, value) {
            #[cfg(feature = "homekit")]
            (
                Kind::Selector(Selector::Entities {
                    include,
                    multiple: true,
                }),
                Value::Array(all),
            ) => {
                let all = all.iter().enumerate();
                let wrong = all.filter_map(|(i, one)| Some((i, entity(include, one).err()?)));
                let said = |(i, why)| json!(format!("{why} @ data['{}'][{i}]", self.name));
                wrong.map(said).collect()
            }
            _ => Vec::new(),
        }
    }

    /// [`Field::check`] of the kinds that take a value as it is.
    fn check_plain(&self, value: &Value) -> Result<(), String> {
        match &self.kind {
            Kind::Selector(_) => Ok(()),
            Kind::Stripped => self.check(value).map(|_| ()),
            Kind::Str if value.is_string() => Ok(()),
            Kind::Str => Err("expected str".into()),
            Kind::Bool if value.is_boolean() => Ok(()),
            Kind::Bool => Err("expected bool".into()),
            Kind::IntRange { min, max } => {
                let n = if let Some(n) = value.as_i64() {
                    i128::from(n)
                } else if let Some(u) = value.as_u64() {
                    i128::from(u)
                } else {
                    return Err("expected int".into());
                };
                if n < i128::from(*min) {
                    Err(format!("value must be at least {min}"))
                } else if n > i128::from(*max) {
                    Err(format!("value must be at most {max}"))
                } else {
                    Ok(())
                }
            }
            Kind::Select(options) => {
                if let Some(v) = value.as_str()
                    && options.iter().any(|(option, _)| option == v)
                {
                    return Ok(());
                }
                Err(one_of(options.iter().map(|(v, _)| v.as_str())))
            }
            #[cfg(feature = "homekit")]
            Kind::Several(options) => {
                let all = value.as_array().ok_or("Not a list")?;
                let known = |v: &&Value| options.iter().any(|(option, _)| **v == *option);
                match all.iter().find(|v| !known(v)) {
                    None => Ok(()),
                    Some(v) => Err(format!(
                        "{} is not a valid option",
                        ha_core::py::str_json(v)
                    )),
                }
            }
        }
    }
}

/// A form's `data_schema` as the flow views send it: `[]` for none.
pub fn schema_json(schema: Option<&[Field]>) -> Value {
    Value::Array(schema.unwrap_or_default().iter().map(Field::json).collect())
}

/// `data_schema(user_input)` and `_map_error_to_schema_errors`: the values
/// by key, or `InvalidData.schema_errors` (a field's message under its
/// name, the rest listed under `base`). `input` is in the order sent.
fn validate(
    schema: &[Field],
    input: Vec<(String, Value)>,
) -> Result<Map<String, Value>, Map<String, Value>> {
    let mut errors = Map::new();
    let mut base = Vec::new();
    let mut wrong = Vec::new();
    let mut values = Map::new();
    for (key, value) in input {
        match schema.iter().find(|f| f.name.as_ref() == key) {
            Some(field) => match field.check(&value) {
                Ok(value) => {
                    values.insert(key, value);
                }
                Err(message) => match field.wrong_items(&value) {
                    items if items.is_empty() => _ = errors.insert(key, json!(message)),
                    items => {
                        wrong.push(field.name.as_ref());
                        base.extend(items);
                    }
                },
            },
            None => base.push(json!(format!("extra keys not allowed @ data['{key}']"))),
        }
    }
    for field in schema {
        let name = field.name.as_ref();
        if values.contains_key(name) || errors.contains_key(name) || wrong.contains(&name) {
            continue;
        }
        if let Some(default) = &field.default {
            // A selector's default is checked like a value sent, as
            // voluptuous does. The plain kinds' are taken as they are (a
            // plugin's select may default to a value it doesn't list).
            if !field.checks_default() {
                values.insert(field.name.as_ref().into(), default.to_value());
                continue;
            }
            match field.check(&default.to_value()) {
                Ok(value) => {
                    values.insert(field.name.as_ref().into(), value);
                }
                Err(message) => {
                    errors.insert(field.name.as_ref().into(), json!(message));
                }
            }
        } else if field.required {
            errors.insert(
                field.name.as_ref().into(),
                json!("required key not provided"),
            );
        }
    }
    if !base.is_empty() {
        errors.insert("base".into(), Value::Array(base));
    }
    match errors.is_empty() {
        true => Ok(values),
        false => Err(errors),
    }
}

/// What a step returns (HA's `async_show_form`, `async_create_entry` and
/// `async_abort`).
#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    Form {
        /// The step the form's answer goes to.
        step_id: Cow<'static, str>,
        /// `None`: a form with nothing to fill in (a button to press).
        schema: Option<Vec<Field>>,
        /// By field name, or `base` for the whole form: translation keys.
        /// `None` is `errors=None` (a form shown with no word on errors),
        /// which the views send as `null`; an empty list is `{}`.
        errors: Option<Vec<(Cow<'static, str>, Cow<'static, str>)>>,
        description_placeholders: Option<Map<String, Value>>,
    },
    /// The entry to make, with the flow's unique id.
    CreateEntry {
        title: String,
        data: Map<String, Value>,
        options: Option<Map<String, Value>>,
    },
    Abort {
        reason: Cow<'static, str>,
        description_placeholders: Option<Map<String, Value>>,
    },
    /// Where HA's step raises: the flow stays as it was.
    #[cfg(feature = "homekit")]
    Raised,
}

impl Step {
    /// A form, with `error` for the whole of it (`errors["base"]`) if the
    /// last answer failed.
    pub fn form(step_id: &'static str, schema: Vec<Field>, error: Option<&'static str>) -> Self {
        Self::Form {
            step_id: Cow::Borrowed(step_id),
            schema: Some(schema),
            errors: Some(
                error
                    .map(|e| (Cow::Borrowed("base"), Cow::Borrowed(e)))
                    .into_iter()
                    .collect(),
            ),
            description_placeholders: None,
        }
    }

    pub fn abort(reason: &'static str) -> Self {
        Self::Abort {
            reason: Cow::Borrowed(reason),
            description_placeholders: None,
        }
    }
}

/// A step's result with its flow (HA's `FlowResult`), for the views.
#[derive(Debug, Clone, PartialEq)]
pub enum FlowResult {
    Form {
        flow_id: String,
        handler: Cow<'static, str>,
        step_id: Cow<'static, str>,
        schema: Option<Vec<Field>>,
        errors: Option<Vec<(Cow<'static, str>, Cow<'static, str>)>>,
        description_placeholders: Option<Map<String, Value>>,
    },
    CreateEntry {
        flow_id: String,
        handler: Cow<'static, str>,
        title: String,
        version: u32,
        minor_version: u32,
        /// The options the flow gave it. Its setup may have added more.
        options: Map<String, Value>,
        /// The entry as stored, after its first setup attempt.
        entry: Map<String, Value>,
        /// Where that attempt left it: read before anything else (a
        /// removal that waited for the attempt) could change it.
        runtime: Option<crate::config_entries::Runtime>,
    },
    /// `CREATE_ENTRY` of an options flow: the entry has its new options.
    Options { flow_id: String, handler: String },
    Abort {
        flow_id: String,
        handler: Cow<'static, str>,
        reason: Cow<'static, str>,
        description_placeholders: Option<Map<String, Value>>,
        /// Where the reason's translation is, when it isn't the
        /// integration's: `homeassistant` for `single_instance_allowed`,
        /// whose reply has this and no `description_placeholders`.
        translation_domain: Option<&'static str>,
    },
}

/// Why the manager refused.
#[derive(Debug, Clone, PartialEq)]
pub enum Error {
    /// `UnknownHandler`: no integration of that name has a flow.
    UnknownHandler,
    /// `UnknownFlow`: no flow of that id is in progress.
    UnknownFlow,
    /// `UnknownEntry`: a flow for an entry that doesn't exist.
    UnknownEntry,
    /// `UnknownStep`, with HA's message.
    UnknownStep(String),
    /// `InvalidData`: its `schema_errors`.
    InvalidData(Map<String, Value>),
    /// The step raised, which HA's views don't catch.
    Raised,
    /// Every one of the [`MAX_FLOWS`] flows is in the middle of a step, so
    /// none can make room for a new one. HA has no such case: it keeps
    /// every flow.
    Busy,
}

/// Why integrations can't be added or removed from the UI: a store that
/// a flow or a removal changes won't be written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unwritable {
    /// `core.config_entries`, `core.entity_registry` or
    /// `core.device_registry`.
    pub key: &'static str,
}

impl std::fmt::Display for Unwritable {
    /// What the user is told where they tried: which file, why, and what
    /// to do about it.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Integrations can't be added or removed here, because hars would not be able to \
             save the change: .storage/{} was written by a Home Assistant version whose format \
             hars reads but doesn't write (or it couldn't be read). Start Home Assistant \
             2026.6 or 2026.7 once on this config folder, so it updates its files, then import \
             the folder into hars again.",
            self.key
        )
    }
}

/// The entries whose login was refused, until their flow starts. Setup tasks
/// can finish before Manager::new, so they wait for it here, and never keep a
/// manager alive through its own store. Stopping an entry's task takes its
/// request back ([`Manager::end_reauth`]).
#[derive(Default)]
pub(crate) struct ReauthRequests {
    manager: std::sync::Weak<Manager>,
    pending: Vec<String>,
}

impl ReauthRequests {
    pub(crate) fn request(&mut self, id: String) {
        if !self.pending.contains(&id) {
            self.pending.push(id.clone());
        }
        if let Some(manager) = self.manager.upgrade() {
            tokio::spawn(async move {
                let Some(entry) = manager.entries.get(&id) else {
                    return;
                };
                let domain = entry.get("domain").and_then(Value::as_str);
                let domain = domain.unwrap_or_default();
                match manager.begin(domain, SOURCE_REAUTH, Some(id)).await {
                    // Taken back, or the entry is gone.
                    Ok(_) | Err(Error::UnknownFlow | Error::UnknownEntry) => {}
                    Err(Error::Busy) => tracing::warn!(
                        "{domain}: reauthentication flow already active or flow limit reached"
                    ),
                    Err(_) => tracing::warn!("{domain}: could not start reauthentication"),
                }
            });
        }
    }

    /// Whether `id` is already queued to start reauthentication.
    pub(crate) fn is_pending(&self, id: &str) -> bool {
        self.pending.iter().any(|p| p == id)
    }

    /// The attached flow manager, if startup has created it.
    pub(crate) fn manager(&self) -> Option<Arc<Manager>> {
        self.manager.upgrade()
    }

    /// Whether a request still stands, which is then answered.
    pub(crate) fn take(&mut self, id: &str) -> bool {
        let i = self.pending.iter().position(|p| p == id);
        i.map(|i| self.pending.swap_remove(i)).is_some()
    }
}

pub type FlowListener = Box<dyn Fn(Value) -> bool + Send + Sync>;
type Subscribers = Mutex<Vec<(crate::config_entries::Live, FlowListener)>>;

/// The entry a flow is for.
struct Of {
    entry_id: String,
    source: &'static str,
    context: Value,
    /// Reauthentication flows are listed, from their first form on.
    published: bool,
}

struct Progress {
    of: Option<Box<Of>>,
    flow_id: String,
    domain: Cow<'static, str>,
    version: u32,
    minor_version: u32,
    /// The context's `unique_id`.
    unique_id: Option<String>,
    /// `cur_step`: the form being shown.
    step_id: Cow<'static, str>,
    schema: Option<Vec<Field>>,

    /// When a request last reached it.
    touched: Instant,
    /// Requests at work on it or waiting their turn. While there are any
    /// it is neither expired nor dropped to make room.
    busy: u32,
    /// Held while one of its steps runs.
    flow: Arc<tokio::sync::Mutex<Box<dyn Flow>>>,
    /// True once deleted: a step that is running then ends where it is,
    /// so what it holds (a socket, a timer) goes with the flow.
    deleted: Arc<tokio::sync::watch::Sender<bool>>,
}

impl Progress {
    /// A reauthentication flow, for that entry if one is given. Nobody has
    /// it open, so it isn't dropped as abandoned.
    fn is_reauth(&self, entry_id: Option<&str>) -> bool {
        self.of.as_ref().is_some_and(|of| {
            of.source == SOURCE_REAUTH && entry_id.is_none_or(|id| of.entry_id == id)
        })
    }
}

/// HA's `hass.config_entries.flow`, and what starts and stops the entries
/// it makes.
pub struct Manager {
    hass: Hass,
    entries: Arc<ConfigEntries>,
    components: Arc<Components>,
    endpoints: Endpoints,
    /// Empty, with nothing allocated, while no flow is open.
    flows: Mutex<Vec<Progress>>,
    subscribers: Subscribers,
    /// Domains started here, for `get_config`'s `components`.
    started: Mutex<Vec<Cow<'static, str>>>,
    /// The entries that can be stopped, with their tasks.
    tasks: Mutex<Vec<Running>>,
    /// The companion apps' registrations, whose entries can be stopped.
    mobile_app: Option<Arc<crate::mobile_app::MobileApp>>,
    /// Installed out-of-process plugins, if enabled.
    plugins: OnceLock<Arc<PluginManager>>,
    /// An entry is added with its task, or removed, one at a time, so a
    /// removal never misses a task that is about to start.
    lifecycle: Arc<tokio::sync::Mutex<()>>,
}

/// A request at work on a flow, counted in its [`Progress::busy`] until
/// this is dropped (the request ended, or went away).
struct Working<'a> {
    manager: &'a Manager,
    flow_id: &'a str,
}

impl Drop for Working<'_> {
    fn drop(&mut self) {
        let mut flows = self.manager.flows.lock();
        if let Some(p) = flows.iter_mut().find(|p| p.flow_id == self.flow_id) {
            p.busy = p.busy.saturating_sub(1);
        }
    }
}

/// What a request does to a flow.
enum Input {
    /// Show its current step (first, or again).
    Show,
    /// Answer its form, with the body's members in the order sent.
    Answer(Vec<(String, Value)>),
}

impl std::fmt::Debug for Manager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Manager").finish_non_exhaustive()
    }
}

impl Manager {
    /// `components` are the entity components start-up made, and `tasks`
    /// the entries it started that can be stopped ([`crate::Started`]).
    ///
    /// [`Unwritable`], logged once here, when what a flow or a removal
    /// changes couldn't all be saved: `core.config_entries`,
    /// `core.entity_registry` or `core.device_registry` is another
    /// version's file, which `hars` never overwrites. An entry added then
    /// would be gone at a restart, and one removed would leave its devices
    /// and entities behind, pointing at an entry that no longer exists.
    pub fn new(
        hass: &Hass,
        entries: Arc<ConfigEntries>,
        components: Arc<Components>,
        endpoints: Endpoints,
        tasks: Vec<Running>,
        mobile_app: Option<Arc<crate::mobile_app::MobileApp>>,
    ) -> Result<Arc<Self>, Unwritable> {
        let unwritable = match components.registry().and_then(|r| r.read_only()) {
            Some(key) => Some(key),
            None if entries.read_only() => Some(crate::config_entries::KEY),
            None => None,
        };
        if let Some(key) = unwritable {
            let unwritable = Unwritable { key };
            tracing::warn!("{unwritable}");
            return Err(unwritable);
        }
        let manager = Arc::new(Self {
            subscribers: Default::default(),
            hass: hass.clone(),
            entries,
            components,
            endpoints,
            flows: Mutex::new(Vec::new()),
            started: Mutex::new(Vec::new()),
            tasks: Mutex::new(tasks),
            mobile_app,
            plugins: OnceLock::new(),
            lifecycle: Arc::default(),
        });
        {
            let mut requests = manager.entries.reauth.lock();
            requests.manager = Arc::downgrade(&manager);
            for id in requests.pending.clone() {
                requests.request(id);
            }
        }
        Ok(manager)
    }

    /// Attach the plugin manager so installed plugins and the built-in
    /// `hars_plugins` store flow can be added and removed from the UI.
    pub fn set_plugins(&self, plugins: Arc<PluginManager>) {
        let _ = self.plugins.set(plugins);
    }

    /// The attached plugin manager, if any.
    pub fn plugins(&self) -> Option<&Arc<PluginManager>> {
        self.plugins.get()
    }

    /// The domains whose entries were started here.
    pub fn started(&self) -> Vec<Cow<'static, str>> {
        self.started.lock().clone()
    }

    /// HA data_entry_flow._async_flow_handler_to_flow_result. Never
    /// expose form values, QR payloads or credentials in flow progress.
    fn visible(p: &Progress) -> Option<Value> {
        let of = p.of.as_ref().filter(|of| of.published)?;
        Some(json!({"flow_id":p.flow_id,"handler":p.domain,
            "context":of.context,"step_id":p.step_id}))
    }

    pub fn progress(&self) -> Vec<Value> {
        self.flows.lock().iter().filter_map(Self::visible).collect()
    }

    /// Serialize the initial snapshot with all subsequent changes.
    pub fn subscribe_flows(&self, live: crate::config_entries::Live, listener: FlowListener) {
        let flows = self.flows.lock();
        let initial = flows
            .iter()
            .filter_map(Self::visible)
            .map(|flow| json!({"type":null,"flow_id":flow["flow_id"],"flow":flow}))
            .collect();
        if listener(Value::Array(initial)) {
            self.subscribers.lock().push((live, listener));
        }
    }

    pub fn prune_flows(&self) {
        self.subscribers.lock().retain(|(live, _)| *live.lock());
    }

    fn notify(&self, event: Value) {
        self.subscribers
            .lock()
            .retain(|(_, send)| send(json!([event])));
    }

    fn removed(&self, p: &Progress) {
        if p.of.as_ref().is_some_and(|of| of.published) {
            self.notify(json!({"type":"removed","flow_id":p.flow_id}));
        }
    }

    /// `async_has_entries(domain, include_ignore=False)`.
    fn has_entry(&self, domain: &str) -> bool {
        self.entries.list().unwrap_or_default().iter().any(|e| {
            e.get("domain").and_then(Value::as_str) == Some(domain)
                && !crate::config_entries::ignored(e)
        })
    }

    /// Whether an active reauthentication or reconfigure flow already exists
    /// for `entry_id`.
    pub(crate) fn has_reauth(&self, entry_id: &str) -> bool {
        self.flows
            .lock()
            .iter()
            .filter_map(|p| p.of.as_ref())
            .any(|of| {
                of.entry_id == entry_id && matches!(of.source, SOURCE_REAUTH | SOURCE_RECONFIGURE)
            })
    }

    /// How many flows are in progress, whoever started them.
    pub fn in_progress(&self) -> usize {
        self.flows.lock().len()
    }

    /// `async_init`: a new flow for `handler`, at its source's step.
    pub async fn init(
        self: &Arc<Self>,
        handler: &str,
        source: &'static str,
    ) -> Result<FlowResult, Error> {
        self.begin(handler, source, None).await
    }

    /// `async_init` with `SOURCE_RECONFIGURE` for one of the handler's
    /// entries.
    pub async fn init_reconfigure(
        self: &Arc<Self>,
        handler: &str,
        entry_id: String,
    ) -> Result<FlowResult, Error> {
        self.begin(handler, SOURCE_RECONFIGURE, Some(entry_id))
            .await
    }

    /// What [`ReauthRequests`] start.
    #[cfg(test)]
    pub async fn init_reauth(self: &Arc<Self>, entry_id: &str) -> Result<FlowResult, Error> {
        let entry = self.entries.get(entry_id).ok_or(Error::UnknownEntry)?;
        let domain = entry["domain"].as_str().unwrap_or_default();
        self.entries.reauth.lock().pending.push(entry_id.to_owned());
        self.begin(domain, SOURCE_REAUTH, Some(entry_id.to_owned()))
            .await
    }

    /// Store an entry and run it, as if it had been there at the start.
    #[cfg(test)]
    pub fn run_entry(&self, entry: Map<String, Value>) {
        self.entries.add(entry.clone());
        let (attempted, _) = tokio::sync::oneshot::channel();
        assert!(self.setup_entry(&entry, attempted));
    }

    /// `OptionsFlowManager.async_init`: `UnknownHandler` if the entry's
    /// integration has no options.
    pub async fn init_options(self: &Arc<Self>, entry_id: &str) -> Result<FlowResult, Error> {
        let entry = self.entries.get(entry_id).ok_or(Error::UnknownEntry)?;
        let domain = entry.get("domain").and_then(Value::as_str);
        let domain = domain.unwrap_or_default();
        if of_entry(domain, SOURCE_OPTIONS).is_none() {
            return Err(Error::UnknownHandler);
        }
        self.begin(domain, SOURCE_OPTIONS, Some(entry_id.to_owned()))
            .await
    }

    async fn begin(
        self: &Arc<Self>,
        handler: &str,
        source: &'static str,
        entry_id: Option<String>,
    ) -> Result<FlowResult, Error> {
        // `ulid_now()`.
        let flow_id = ha_core::ContextId::at(self.hass.clock().now()).to_string();
        let (domain, version, minor_version, step_id, mut flow_box): (
            Cow<'static, str>,
            u32,
            u32,
            Cow<'static, str>,
            Box<dyn Flow>,
        ) = if let Some(h) = HANDLERS.iter().find(|h| h.domain == handler) {
            // `_raise_if_step_does_not_exist`, which drops the flow again.
            let has = match entry_id {
                None => source == SOURCE_USER,
                Some(_) => of_entry(h.domain, source).is_some(),
            };
            let step_id = h.steps.iter().find(|s| has && **s == first_step(source));
            let Some(step_id) = step_id else {
                return Err(Error::UnknownStep(format!(
                    "Handler {} doesn't support step {source}",
                    h.class
                )));
            };
            (
                Cow::Borrowed(h.domain),
                h.version,
                h.minor_version,
                Cow::Borrowed(*step_id),
                (h.new)(),
            )
        } else if handler == STORE_DOMAIN
            && let Some(plugins) = self.plugins.get()
        {
            if source != SOURCE_USER {
                return Err(Error::UnknownStep(format!(
                    "Handler HarsPluginsConfigFlow doesn't support step {source}"
                )));
            }
            (
                Cow::Borrowed(STORE_DOMAIN),
                1,
                1,
                Cow::Borrowed(SOURCE_USER),
                plugins.make_store_flow(),
            )
        } else if let Some(plugins) = self.plugins.get()
            && let Some((version, plugin_flow)) = plugins.make_plugin_flow(handler, flow_id.clone())
        {
            if source != SOURCE_USER {
                return Err(Error::UnknownStep(format!(
                    "Handler {handler} doesn't support step {source}"
                )));
            }
            (
                Cow::Owned(handler.to_owned()),
                version,
                1,
                Cow::Borrowed(SOURCE_USER),
                plugin_flow,
            )
        } else {
            return Err(Error::UnknownHandler);
        };
        // An integration that allows one entry, and has it: the flow isn't
        // started (a reconfigure flow is). Checked under the lock the entry
        // is added under, so a flow is either refused here or ended there.
        let single = source == SOURCE_USER
            && HANDLERS
                .iter()
                .any(|h| h.domain == domain && h.single_config_entry);
        {
            let mut flows = self.flows.lock();
            // Forms nobody came back to go: checked here, when a flow starts,
            // so nothing has to wake for it.
            let now = Instant::now();
            flows.retain(|p| {
                p.is_reauth(None) || p.busy > 0 || now.duration_since(p.touched) < EXPIRES
            });
            let of = if let Some(id) = entry_id {
                if source == SOURCE_REAUTH && !self.entries.reauth.lock().take(&id) {
                    return Err(Error::UnknownFlow);
                }
                // `async_get_active_flows`: one at a time, and none while
                // the user reconfigures the entry.
                if source == SOURCE_REAUTH
                    && flows.iter().filter_map(|p| p.of.as_ref()).any(|of| {
                        of.entry_id == id && matches!(of.source, SOURCE_REAUTH | SOURCE_RECONFIGURE)
                    })
                {
                    return Err(Error::Busy);
                }
                let entry = self
                    .entries
                    .get(&id)
                    .filter(|e| e.get("domain").and_then(Value::as_str) == Some(domain.as_ref()))
                    .ok_or(Error::UnknownEntry)?;
                let context = json!({"source":source,"entry_id":id,
                    "title_placeholders":{"name":entry.get("title")},"unique_id":entry.get("unique_id")});
                if let Some(new) = of_entry(domain.as_ref(), source) {
                    flow_box = new(source, &entry);
                }
                Some(Box::new(Of {
                    entry_id: id,
                    source,
                    context,
                    published: false,
                }))
            } else {
                None
            };
            if single && self.has_entry(domain.as_ref()) {
                return Ok(single_instance(flow_id, domain));
            }
            // And the longest untouched if there are still too many.
            while flows.len() >= MAX_FLOWS {
                // Never one a request is at work on: its answer would be
                // lost, and what it asked its device or service would run
                // on outside the limit.
                let oldest = (0..flows.len())
                    .filter(|&i| flows[i].busy == 0)
                    .min_by_key(|&i| (flows[i].is_reauth(None), flows[i].touched));
                match oldest {
                    Some(i) => self.removed(&flows.remove(i)),
                    None => return Err(Error::Busy),
                };
            }
            flows.push(Progress {
                of,
                flow_id: flow_id.clone(),
                domain,
                version,
                minor_version,
                unique_id: None,
                step_id,
                schema: None,
                touched: now,
                busy: 0,
                flow: Arc::new(tokio::sync::Mutex::new(flow_box)),
                deleted: Arc::new(tokio::sync::watch::Sender::new(false)),
            });
        }
        self.step(&flow_id, Input::Show).await
    }

    /// `async_configure`: the form's answer (in the order sent), or
    /// `None` to show the current step again.
    pub async fn configure(
        self: &Arc<Self>,
        flow_id: &str,
        input: Option<Vec<(String, Value)>>,
    ) -> Result<FlowResult, Error> {
        self.step(flow_id, input.map_or(Input::Show, Input::Answer))
            .await
    }

    /// Whether a flow in progress is an options flow, which HA has a manager
    /// of its own for: neither finds the other's.
    pub fn is_options(&self, flow_id: &str) -> Option<bool> {
        let flows = self.flows.lock();
        let p = flows.iter().find(|p| p.flow_id == flow_id)?;
        let of = p.of.as_ref();
        Some(of.is_some_and(|of| of.source == SOURCE_OPTIONS))
    }

    /// `async_abort`: the dialog closed.
    pub fn abort(&self, flow_id: &str) -> Result<(), Error> {
        let mut flows = self.flows.lock();
        let i = flows
            .iter()
            .position(|p| p.flow_id == flow_id)
            .ok_or(Error::UnknownFlow)?;
        flows[i].deleted.send_replace(true);
        self.removed(&flows[i]);
        remove(&mut flows, i);
        Ok(())
    }

    /// `_async_configure` and `_async_handle_step`: check the answer
    /// against the form being shown, run the step, and keep its result.
    async fn step(self: &Arc<Self>, flow_id: &str, input: Input) -> Result<FlowResult, Error> {
        let find = |flows: &[Progress]| flows.iter().position(|p| p.flow_id == flow_id);
        let flow = {
            let mut flows = self.flows.lock();
            let i = find(&flows).ok_or(Error::UnknownFlow)?;
            flows[i].busy += 1;
            (flows[i].flow.clone(), flows[i].deleted.subscribe())
        };
        let (flow, mut deleted) = flow;
        // Counted from here until the request is done with the flow.
        let _working = Working {
            manager: self,
            flow_id,
        };
        // One request at a time for a flow, each seeing the flow as the
        // one before left it: a request that waited here for another that
        // ended the flow finds none, and asks its device or service nothing.
        let mut flow = flow.lock().await;
        let (domain, version, minor_version, step_id, schema, mut unique_id, options_of) = {
            let mut flows = self.flows.lock();
            let i = find(&flows).ok_or(Error::UnknownFlow)?;
            let p = &mut flows[i];
            p.touched = Instant::now();
            (
                p.domain.clone(),
                p.version,
                p.minor_version,
                p.step_id.clone(),
                p.schema.clone(),
                p.unique_id.clone(),
                p.of.as_ref()
                    .filter(|of| of.source == SOURCE_OPTIONS)
                    .map(|of| of.entry_id.clone()),
            )
        };
        let input = match (input, schema) {
            (Input::Answer(input), Some(schema)) => {
                Some(validate(&schema, input).map_err(Error::InvalidData)?)
            }
            // A form without a schema takes what it is sent.
            (Input::Answer(input), None) => Some(input.into_iter().collect()),
            (Input::Show, _) => None,
        };
        #[cfg(feature = "tplink")]
        let mut pending_secret = None;
        #[cfg(feature = "homekit")]
        let (mut pairing, mut also) = (None, Vec::new());
        #[allow(unused_mut)]
        let mut held = None;
        let mut reload = None;
        let step = {
            let mut cx = Cx {
                components: &self.components,
                hass: &self.hass,
                endpoints: &self.endpoints,
                entries: &self.entries,
                domain: domain.as_ref(),
                unique_id: &mut unique_id,
                reload: &mut reload,
                #[cfg(feature = "tplink")]
                pending_secret: &mut pending_secret,
                #[cfg(feature = "homekit")]
                pairing: &mut pairing,
                #[cfg(feature = "homekit")]
                also: &mut also,
                #[cfg(feature = "homekit")]
                adding: (&self.lifecycle, &mut held),
            };
            // A flow deleted while its step runs: the step ends there, as
            // its reply would be `UnknownFlow` anyway. (HA lets the step run
            // to its end.)
            tokio::select! {
                biased;
                _ = deleted.wait_for(|d| *d) => return Err(Error::UnknownFlow),
                step = flow.step(&mut cx, step_id.as_ref(), input) => step,
            }
        };
        if let Some(entry_id) = reload {
            let this = self.clone();
            tokio::spawn(async move { this.reload(&entry_id).await });
        }
        // An options flow's handler is its entry.
        let handler = options_of.map_or_else(|| domain.clone(), Cow::Owned);
        let abort = |reason: Cow<'static, str>,
                     description_placeholders: Option<Map<String, Value>>| {
            FlowResult::Abort {
                flow_id: flow_id.to_owned(),
                handler: handler.clone(),
                reason,
                description_placeholders,
                translation_domain: None,
            }
        };
        // Held from adding an entry until its task can be found and
        // stopped, so a removal comes before both or after both.
        let adding = match step {
            Step::CreateEntry { .. } => Some(match (held, &unique_id) {
                (Some(held), _) => held,
                (None, Some(id)) if replaces(&domain) => self.make_way(&domain, id).await,
                _ => self.lifecycle.clone().lock_owned().await,
            }),
            _ => None,
        };
        #[cfg(feature = "homekit")]
        let mut others = Vec::new();
        let (title, options, entry, replaced, stops) = {
            let mut flows = self.flows.lock();
            let Some(i) = find(&flows) else {
                // Deleted while the step ran: `UnknownFlow`, unless the
                // step aborted anyway.
                return match step {
                    Step::Abort {
                        reason,
                        description_placeholders,
                    } => Ok(abort(reason, description_placeholders)),
                    _ => Err(Error::UnknownFlow),
                };
            };
            let (title, data, options) = match step {
                Step::Form {
                    step_id,
                    schema,
                    errors,
                    description_placeholders,
                } => {
                    let p = &mut flows[i];
                    p.unique_id = unique_id;
                    p.step_id = step_id.clone();
                    p.schema.clone_from(&schema);
                    if let Some(of) = &mut p.of {
                        if let Some(name) = flow.title_name() {
                            of.context["title_placeholders"]["name"] = Value::String(name);
                        }
                        // `async_set_unique_id` writes it to the context.
                        if let Some(id) = &p.unique_id {
                            of.context["unique_id"] = json!(id);
                        }
                        if of.source == SOURCE_REAUTH && !of.published {
                            of.published = true;
                            self.notify(
                                json!({"type":"added","flow_id":flow_id,"flow":Self::visible(p)}),
                            );
                        }
                    }
                    return Ok(FlowResult::Form {
                        flow_id: flow_id.to_owned(),
                        handler,
                        step_id,
                        schema,
                        errors,
                        description_placeholders,
                    });
                }
                Step::Abort {
                    reason,
                    description_placeholders,
                } => {
                    self.removed(&flows[i]);
                    remove(&mut flows, i);
                    return Ok(abort(reason, description_placeholders));
                }
                Step::CreateEntry {
                    title,
                    data,
                    options,
                } => (title, data, options),
                #[cfg(feature = "homekit")]
                Step::Raised => return Err(Error::Raised),
            };
            if flows[i].of.is_some() {
                // Completion and removal both hold lifecycle. A cancelled
                // scan cannot overwrite a different entry or create one.
                self.removed(&flows[i]);
                let of = flows[i].of.take();
                remove(&mut flows, i);
                drop(flows);
                let of = of.expect("just seen");
                return self.finish_of_entry(*of, flow_id, data);
            }
            // `async_finish_flow`, as far as adding the entry, in one go so
            // two flows can't both add the same account.
            self.removed(&flows[i]);
            remove(&mut flows, i);
            let single = HANDLERS
                .iter()
                .any(|h| h.domain == domain && h.single_config_entry);
            if single {
                if self.has_entry(domain.as_ref()) {
                    return Ok(single_instance(flow_id.to_owned(), domain));
                }
                // The handler's other flows end: one entry is all there
                // can be.
                self.end_flows(&mut flows, |p| p.domain == domain);
            }
            let mut replaced = None;
            let mut stops = None;
            if let Some(unique_id) = &unique_id {
                // An entry that is set up is found before an ignored one.
                match self.entries.find_unique(domain.as_ref(), unique_id) {
                    // An ignored entry for the same thing makes way (or
                    // one of an accessory that was paired anew), as
                    // in HA (`async_finish_flow`): it leaves the list
                    // now; what the registries hold for it goes, and its
                    // removal is told, once the new entry is set up.
                    Some(old) if crate::config_entries::ignored(&old) || replaces(&domain) => {
                        if let Some(id) = old.get("entry_id").and_then(Value::as_str) {
                            {
                                let mut tasks = self.tasks.lock();
                                let i = tasks.iter().position(|r| r.entry_id == id);
                                stops = i.map(|i| tasks.swap_remove(i));
                            }
                            if stops.is_some() {
                                // `async_unload`, as subscribers see it.
                                let was = self.entries.runtime(id).map(|r| r.state);
                                if was == Some(EntryState::Loaded) {
                                    let state = EntryState::UnloadInProgress;
                                    self.entries.set_state(id, state, None);
                                }
                                self.entries.set_state(id, EntryState::NotLoaded, None);
                            }
                            replaced = self.entries.take(id);
                        }
                    }
                    Some(_) => return Ok(abort(Cow::Borrowed("already_configured"), None)),
                    None => {}
                }
                // The handler's other flows for the same thing end.
                self.end_flows(&mut flows, |p| {
                    p.domain == domain && p.unique_id.as_ref() == Some(unique_id)
                });
            }
            // Home Assistant's are there before the flow's own is.
            #[cfg(feature = "homekit")]
            for (source, title, data) in also {
                let mut entry = self
                    .entries
                    .new_entry(domain.as_ref(), source, &title, None, data);
                entry.insert("version".into(), json!(version));
                entry.insert("minor_version".into(), json!(minor_version));
                self.entries.add_tracked(entry.clone());
                others.push(entry);
            }
            let mut entry = self.entries.new_entry(
                domain.as_ref(),
                SOURCE_USER,
                &title,
                unique_id.as_deref(),
                data,
            );
            let options = options.unwrap_or_default();
            if !options.is_empty() {
                entry.insert("options".into(), Value::Object(options.clone()));
            }
            entry.insert("version".into(), json!(version));
            entry.insert("minor_version".into(), json!(minor_version));
            self.entries.add_tracked(entry.clone());
            #[cfg(feature = "tplink")]
            if let Some(secret) = pending_secret {
                secret.commit()
            }
            #[cfg(feature = "homekit")]
            if let Some(pairing) = pairing {
                pairing.claim();
            }
            (title, options, entry, replaced, stops)
        };
        let entry_id = entry
            .get("entry_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        self.entries
            .set_state(&entry_id, EntryState::SetupInProgress, None);
        // The entry's task says where its first setup attempt left the
        // entry before it lets go of the entry's setup lock, on which a
        // removal waits: the reply is of that moment.
        let (attempted, attempt) = tokio::sync::oneshot::channel();
        // The flow is over: a request that queued behind this one finds
        // that out now, not when the entry's setup ends.
        drop(flow);
        // The entry is made, and an ignored one it replaces has left the
        // list: what is still to do is done on a task of its own, as a
        // removal is, so that a request that goes away half way (its
        // client disconnected) leaves nothing half done. Nothing is
        // awaited between adding the entry and here.
        //
        // `async_add` awaits `async_setup`: the reply waits for the first
        // setup attempt, so the entry's devices are there when it comes.
        let finishing = {
            let (this, entry_id) = (self.clone(), entry_id.clone());
            let entry = entry.clone();
            tokio::spawn(async move {
                if let Some(old) = stops {
                    old.task.abort();
                    let _ = old.task.await;
                    // Its rows stay for the new entry to take over.
                    let _one = switchbot_cloud::SETUP.lock();
                    this.unload_entities(&old.entry_id, true);
                }
                #[cfg(feature = "homekit")]
                for other in &others {
                    if let Some(id) = other.get("entry_id").and_then(Value::as_str) {
                        let state = EntryState::SetupInProgress;
                        this.entries.set_state(id, state, None);
                    }
                    // The reply is only about the flow's own.
                    this.setup_entry(other, tokio::sync::oneshot::channel().0);
                }
                let started = this.setup_entry(&entry, attempted);
                drop(adding);
                let runtime = match (started, attempt.await) {
                    (true, Ok(runtime)) => runtime,
                    // The task ended, or was stopped, without a word.
                    (true, Err(_)) => this.entries.runtime(&entry_id),
                    (false, _) => {
                        this.entries
                            .set_state(&entry_id, EntryState::NotLoaded, None);
                        this.entries.runtime(&entry_id)
                    }
                };
                // `_async_clean_up` of the entry this one replaced: the
                // rows the new entry didn't take over, then the news.
                if let Some(old) = replaced {
                    if let (Some(registry), Some(id)) = (
                        this.components.registry(),
                        old.get("entry_id").and_then(Value::as_str),
                    ) {
                        let _one = switchbot_cloud::SETUP.lock();
                        registry.clear_config_entry(id);
                    }
                    this.entries.tell_removed(&old);
                }
                this.save(true).await;
                runtime
            })
        };
        let runtime = match finishing.await {
            Ok(runtime) => runtime,
            Err(_) => self.entries.runtime(&entry_id),
        };
        Ok(FlowResult::CreateEntry {
            flow_id: flow_id.to_owned(),
            handler: domain,
            title,
            version,
            minor_version,
            options,
            runtime,
            entry: self.entries.get(&entry_id).unwrap_or(entry),
        })
    }

    /// The end of a flow for an entry: its new options
    /// (`OptionsFlowWithReload`), or its new data
    /// (`async_update_reload_and_abort`, which reloads it in any case).
    /// The entry may have been removed since the flow started.
    fn finish_of_entry(
        self: &Arc<Self>,
        of: Of,
        flow_id: &str,
        data: Map<String, Value>,
    ) -> Result<FlowResult, Error> {
        let id = of.entry_id;
        let entry = self.entries.get(&id).ok_or(Error::UnknownEntry)?;
        let (reload, result) = if of.source == SOURCE_OPTIONS {
            let changed = self.entries.update(&id, |entry| {
                let changed = entry.get("options").and_then(Value::as_object) != Some(&data);
                entry.insert("options".into(), Value::Object(data));
                changed
            });
            let result = FlowResult::Options {
                flow_id: flow_id.to_owned(),
                handler: id.clone(),
            };
            (changed, result)
        } else {
            self.entries.update_data(&id, data);
            let domain = entry.get("domain").and_then(Value::as_str);
            let result = FlowResult::Abort {
                flow_id: flow_id.to_owned(),
                handler: Cow::Owned(domain.unwrap_or_default().to_owned()),
                reason: Cow::Borrowed(if of.source == SOURCE_REAUTH {
                    "reauth_successful"
                } else {
                    "reconfigure_successful"
                }),
                description_placeholders: None,
                translation_domain: None,
            };
            (true, result)
        };
        if reload {
            let manager = self.clone();
            tokio::spawn(async move { manager.reload(&id).await });
        }
        Ok(result)
    }

    /// `_abort_reauth_flows`: the entry is reloaded or removed. Its task has
    /// ended, so that it asks for nothing after this.
    fn end_reauth(&self, flows: &mut Vec<Progress>, entry_id: &str) {
        self.entries.reauth.lock().take(entry_id);
        self.end_flows(flows, |p| p.is_reauth(Some(entry_id)));
    }

    /// `async_abort` of the flows that `ends` picks.
    fn end_flows(&self, flows: &mut Vec<Progress>, ends: impl Fn(&Progress) -> bool) {
        flows.retain(|p| {
            let ends = ends(p);
            if ends {
                p.deleted.send_replace(true);
                self.removed(p);
            }
            !ends
        });
        if flows.is_empty() {
            *flows = Vec::new();
        }
    }

    /// `async_setup` for an entry made while running: start its
    /// integration, which reports the entry's state. `false` for a domain
    /// that can't be started here.
    ///
    /// `attempted` hears where the first setup attempt left the entry.
    fn setup_entry(
        &self,
        entry: &Map<String, Value>,
        attempted: tokio::sync::oneshot::Sender<Option<crate::config_entries::Runtime>>,
    ) -> bool {
        let Some(entry_id) = entry.get("entry_id").and_then(Value::as_str) else {
            return false;
        };
        let status = Status::new(self.entries.clone(), entry_id);
        let domain = entry.get("domain").and_then(Value::as_str);
        let (running, domains): (Running, Vec<Cow<'static, str>>) = match domain {
            Some(crate::bluetooth::DOMAIN) => (
                Running::start_told(entry_id, status, attempted, |status| {
                    crate::bluetooth::spawn(self.components.hass(), entry, status)
                }),
                Vec::new(),
            ),
            Some(crate::bthome::DOMAIN) => (
                Running::start_told(entry_id, status, attempted, |status| {
                    crate::spawn_bthome(&self.components, entry.clone(), status)
                }),
                crate::bthome::COMPONENTS
                    .iter()
                    .copied()
                    .map(Cow::Borrowed)
                    .collect(),
            ),
            Some(crate::tuya::DOMAIN) => (
                Running::start_told(entry_id, status, attempted, |status| {
                    crate::spawn_tuya(
                        &self.components,
                        entry.clone(),
                        &self.endpoints,
                        Some(self.entries.clone()),
                        status,
                    )
                }),
                crate::tuya::COMPONENTS
                    .iter()
                    .copied()
                    .map(Cow::Borrowed)
                    .collect(),
            ),
            Some(crate::vesync::DOMAIN) => (
                Running::start_told(entry_id, status, attempted, |status| {
                    crate::spawn_vesync(&self.components, entry.clone(), &self.endpoints, status)
                }),
                crate::vesync::COMPONENTS
                    .iter()
                    .copied()
                    .map(Cow::Borrowed)
                    .collect(),
            ),
            Some(switchbot_cloud::DOMAIN) => (
                Running::start_told(entry_id, status, attempted, |status| {
                    crate::spawn_switchbot(&self.components, entry.clone(), &self.endpoints, status)
                }),
                switchbot_cloud::COMPONENTS
                    .iter()
                    .copied()
                    .map(Cow::Borrowed)
                    .collect(),
            ),
            Some(crate::hue::DOMAIN) => (
                Running::start_told(entry_id, status, attempted, |status| {
                    crate::spawn_hue(&self.components, entry.clone(), &self.endpoints, status)
                }),
                crate::hue::COMPONENTS
                    .iter()
                    .copied()
                    .map(Cow::Borrowed)
                    .collect(),
            ),
            Some(crate::lifx::DOMAIN) => (
                Running::start_told(entry_id, status, attempted, |status| {
                    crate::spawn_lifx(&self.components, entry.clone(), &self.endpoints, status)
                }),
                crate::lifx::COMPONENTS
                    .iter()
                    .copied()
                    .map(Cow::Borrowed)
                    .collect(),
            ),
            Some(crate::cast::DOMAIN) => (
                Running::start_told(entry_id, status, attempted, |status| {
                    crate::spawn_cast(&self.components, entry.clone(), &self.endpoints, status)
                }),
                crate::cast::COMPONENTS
                    .iter()
                    .copied()
                    .map(Cow::Borrowed)
                    .collect(),
            ),
            #[cfg(feature = "homekit")]
            Some(crate::homekit_controller::DOMAIN) => (
                Running::start_told(entry_id, status, attempted, |status| {
                    crate::homekit_controller::spawn(
                        &self.components,
                        entry.clone(),
                        &self.endpoints.homekit,
                        status,
                    )
                }),
                crate::homekit_controller::COMPONENTS
                    .iter()
                    .copied()
                    .map(Cow::Borrowed)
                    .collect(),
            ),
            #[cfg(feature = "homekit")]
            Some(crate::homekit::DOMAIN) => (
                Running::start_told(entry_id, status, attempted, |status| {
                    crate::homekit::spawn(
                        &self.components,
                        entry.clone(),
                        &self.endpoints.homekit,
                        status,
                    )
                }),
                crate::homekit::COMPONENTS
                    .iter()
                    .copied()
                    .map(Cow::Borrowed)
                    .collect(),
            ),
            #[cfg(feature = "tplink")]
            Some(crate::tplink::DOMAIN) => (
                Running::start_told(entry_id, status, attempted, |status| {
                    crate::tplink::spawn(
                        &self.components,
                        entry.clone(),
                        &self.endpoints.tplink,
                        status,
                    )
                }),
                crate::tplink::COMPONENTS
                    .iter()
                    .copied()
                    .map(Cow::Borrowed)
                    .collect(),
            ),
            Some(crate::matter::DOMAIN) => (
                Running::start_told(entry_id, status, attempted, |status| {
                    crate::matter::spawn(&self.components, entry.clone(), status)
                }),
                crate::matter::COMPONENTS
                    .iter()
                    .copied()
                    .map(Cow::Borrowed)
                    .collect(),
            ),
            Some(crate::govee_light_local::DOMAIN) => (
                Running::start_told(entry_id, status, attempted, |status| {
                    crate::govee_light_local::spawn(&self.components, entry.clone(), status)
                }),
                crate::govee_light_local::COMPONENTS
                    .iter()
                    .copied()
                    .map(Cow::Borrowed)
                    .collect(),
            ),
            Some(crate::wiz::DOMAIN) => (
                Running::start_told(entry_id, status, attempted, |status| {
                    crate::wiz::spawn(&self.components, entry.clone(), status)
                }),
                crate::wiz::COMPONENTS
                    .iter()
                    .copied()
                    .map(Cow::Borrowed)
                    .collect(),
            ),
            Some(crate::wled::DOMAIN) => (
                Running::start_told(entry_id, status, attempted, |status| {
                    crate::wled::spawn(&self.components, entry.clone(), status)
                }),
                crate::wled::COMPONENTS
                    .iter()
                    .copied()
                    .map(Cow::Borrowed)
                    .collect(),
            ),
            Some(crate::zwave_js::DOMAIN) => (
                Running::start_told(entry_id, status, attempted, |status| {
                    crate::zwave_js::spawn(&self.components, entry.clone(), status)
                }),
                crate::zwave_js::COMPONENTS
                    .iter()
                    .copied()
                    .map(Cow::Borrowed)
                    .collect(),
            ),
            #[cfg(feature = "mqtt")]
            Some(crate::mqtt::DOMAIN) => (
                Running::start_told(entry_id, status, attempted, |status| {
                    crate::spawn_mqtt(
                        &self.components,
                        entry.clone(),
                        Some(self.entries.clone()),
                        &self.endpoints,
                        status,
                    )
                }),
                crate::mqtt::COMPONENTS
                    .iter()
                    .copied()
                    .map(Cow::Borrowed)
                    .collect(),
            ),
            Some(crate::esphome::DOMAIN) => (
                Running::start_told(entry_id, status, attempted, |status| {
                    crate::spawn_esphome(
                        &self.components,
                        entry.clone(),
                        Some(self.entries.clone()),
                        &self.endpoints,
                        status,
                    )
                }),
                crate::esphome::COMPONENTS
                    .iter()
                    .copied()
                    .map(Cow::Borrowed)
                    .collect(),
            ),
            Some(crate::octopus::DOMAIN) => (
                Running::start_told(entry_id, status, attempted, |status| {
                    crate::octopus::spawn(&self.components, entry.clone(), &self.endpoints, status)
                }),
                crate::octopus::COMPONENTS
                    .iter()
                    .copied()
                    .map(Cow::Borrowed)
                    .collect(),
            ),
            Some(crate::shelly::DOMAIN) => (
                Running::start_told(entry_id, status, attempted, |status| {
                    crate::spawn_shelly(&self.components, entry.clone(), status)
                }),
                crate::shelly::COMPONENTS
                    .iter()
                    .copied()
                    .map(Cow::Borrowed)
                    .collect(),
            ),
            Some(plugin_domain) => {
                let Some(plugins) = self.plugins.get() else {
                    return false;
                };
                let Some(installed) = plugins.get(plugin_domain) else {
                    return false;
                };
                let mut domains = vec![Cow::Owned(plugin_domain.to_owned())];
                for d in &installed.manifest.capabilities.entity_domains {
                    domains.push(Cow::Owned(d.clone()));
                }
                let mut spawned = false;
                let running = Running::start_told(entry_id, status, attempted, |status| {
                    if let Some(handle) =
                        plugins.spawn_entry(plugin_domain, &self.components, entry.clone(), status)
                    {
                        spawned = true;
                        handle
                    } else {
                        tokio::spawn(async {})
                    }
                });
                if !spawned {
                    return false;
                }
                (running, domains)
            }
            None => return false,
        };
        self.tasks.lock().push(running);
        let mut started = self.started.lock();
        for domain in domains {
            if !started.contains(&domain) {
                started.push(domain);
            }
        }
        true
    }

    /// `async_remove`: stop the entry's integration, remove what the
    /// registries hold for it, then the entry. `Some(require_restart)`:
    /// `true` when its integration can't be stopped, so its entities stay
    /// until a restart (HA's answer for an integration that can't
    /// unload). `None` if there is no such entry.
    ///
    /// The work runs on a task of its own: a request that goes away half
    /// way (its client disconnected) doesn't leave an entry half removed.
    pub async fn remove_entry(self: &Arc<Self>, entry_id: &str) -> Option<bool> {
        let (this, entry_id) = (self.clone(), entry_id.to_owned());
        tokio::spawn(async move { this.remove(&entry_id).await })
            .await
            .ok()
            .flatten()
    }

    /// The entry's turn: no other entry is added or removed, and the
    /// entry's first setup attempt has ended (HA's `setup_lock`). An entry
    /// whose first attempt is running is waited for without holding up
    /// the others.
    async fn turn(&self, entry_id: &str) -> tokio::sync::OwnedMutexGuard<()> {
        let of = || {
            let tasks = self.tasks.lock();
            let task = tasks.iter().find(|r| r.entry_id == entry_id)?;
            Some(task.setup.clone())
        };
        loop {
            let setup = of();
            // Held by the entry's task until then. It is kept until this
            // has the turn: two that wait would hand it to each other
            // forever.
            let ended = match &setup {
                Some(setup) => Some(setup.lock().await),
                None => None,
            };
            let turn = self.lifecycle.clone().lock_owned().await;
            drop(ended);
            // Unless another task runs for it by now.
            if of().as_ref().map(Arc::as_ptr) == setup.as_ref().map(Arc::as_ptr) {
                return turn;
            }
        }
    }

    /// Keeps entries from being added and removed.
    #[cfg(all(test, feature = "homekit"))]
    pub(crate) async fn hold_lifecycle(&self) -> tokio::sync::OwnedMutexGuard<()> {
        self.lifecycle.clone().lock_owned().await
    }

    /// [`Manager::turn`], to stop the entry. `HomeKit.async_stop`: a bridge
    /// ends a reset first, which is waited for without the turn, as others
    /// want theirs. Nobody waits for a reset with a turn.
    #[cfg(feature = "homekit")]
    async fn turn_at_rest(&self, entry_id: &str) -> impl Sized + use<> {
        let of = || self.endpoints.homekit.resetting(entry_id);
        loop {
            let resetting = of();
            let rest = match &resetting {
                Some(resetting) => Some(resetting.clone().lock_owned().await),
                None => None,
            };
            let turn = self.turn(entry_id).await;
            // Unless another bridge runs for it by now.
            if of().as_ref().map(Arc::as_ptr) == resetting.as_ref().map(Arc::as_ptr) {
                return (turn, rest);
            }
        }
    }

    #[cfg(not(feature = "homekit"))]
    async fn turn_at_rest(&self, entry_id: &str) -> tokio::sync::OwnedMutexGuard<()> {
        self.turn(entry_id).await
    }

    /// The turn of the entry that a new one for the same thing replaces.
    async fn make_way(&self, domain: &str, unique_id: &str) -> tokio::sync::OwnedMutexGuard<()> {
        let find = || {
            let old = self.entries.find_unique(domain, unique_id)?;
            Some(old.get("entry_id")?.as_str()?.to_owned())
        };
        loop {
            let old = find();
            let turn = self.turn(old.as_deref().unwrap_or_default()).await;
            if find() == old {
                return turn;
            }
        }
    }

    // Caller holds SETUP so no other entry can claim a half-unloaded device.
    fn unload_entities(&self, entry_id: &str, ran: bool) -> Vec<ha_core::EntityId> {
        let rows: Vec<ha_core::EntityId> = self
            .components
            .registries()
            .entities
            .iter()
            .filter(|e| e.config_entry_id.as_deref() == Some(entry_id))
            .filter_map(|e| ha_core::EntityId::parse(&e.entity_id).ok())
            .collect();
        if ran {
            for id in &rows {
                match id.domain() {
                    "button" => self.components.buttons().remove(id),
                    "climate" => self.components.climates().remove(id),
                    "cover" => self.components.covers().remove(id),
                    "fan" => self.components.fans().remove(id),
                    "humidifier" => self.components.humidifiers().remove(id),
                    "number" => self.components.numbers().remove(id),
                    "select" => self.components.selects().remove(id),
                    "light" => self.components.lights().remove(id),
                    "media_player" => self.components.media_players().remove(id),
                    "scene" => self.components.scenes().remove(id),
                    "switch" => self.components.switches().remove(id),
                    "vacuum" => self.components.vacuums().remove(id),
                    _ => {}
                }
                // `RestoreEntity.async_internal_will_remove_from_hass`:
                // its last state is kept for when it comes back.
                self.hass.restore().unregister(&self.hass, id.as_str());
                self.hass.remove_state(id);
            }
        }
        // Its entities are gone: nothing of it follows the registry.
        self.components.unfollow(entry_id);
        rows
    }

    /// The ids of an integration's entries.
    #[cfg(feature = "homekit")]
    pub(crate) fn entries_of(&self, domain: &str) -> Vec<String> {
        let all = self.entries.list().unwrap_or_default();
        let all = all.iter().filter(|e| e["domain"] == domain);
        all.filter_map(|e| Some(e["entry_id"].as_str()?.to_owned()))
            .collect()
    }

    /// `async_reload` of an entry whose data a flow changed: its
    /// integration stops, its entities and states going with it, and
    /// starts again from the entry as it is now. An entry with nothing
    /// running here is left as it is.
    pub async fn reload(self: &Arc<Self>, entry_id: &str) {
        let _turn = self.turn_at_rest(entry_id).await;
        let Some(entry) = self.entries.get(entry_id) else {
            return;
        };
        let task = {
            let mut tasks = self.tasks.lock();
            let i = tasks.iter().position(|r| r.entry_id == entry_id);
            i.map(|i| tasks.swap_remove(i).task)
        };
        let Some(task) = task else {
            self.end_reauth(&mut self.flows.lock(), entry_id);
            return;
        };
        let loaded = self
            .entries
            .runtime(entry_id)
            .is_some_and(|r| r.state == EntryState::Loaded);
        if loaded {
            self.entries
                .set_state(entry_id, EntryState::UnloadInProgress, None);
        }
        task.abort();
        let _ = task.await;
        self.end_reauth(&mut self.flows.lock(), entry_id);
        if let (Some(plugins), Some(domain)) = (
            self.plugins.get(),
            entry.get("domain").and_then(Value::as_str),
        ) {
            plugins.unload_entry(domain, entry_id).await;
        }
        let domain = entry.get("domain").and_then(Value::as_str);
        let unloads = [
            crate::bthome::DOMAIN,
            crate::tuya::DOMAIN,
            crate::vesync::DOMAIN,
        ];
        // VeSync's are there too after a login that was refused later on.
        let unloads =
            domain.is_some_and(|d| unloads.contains(&d) && (loaded || d == crate::vesync::DOMAIN));
        if unloads {
            let _one = switchbot_cloud::SETUP.lock();
            self.unload_entities(entry_id, true);
        }
        self.entries
            .set_state(entry_id, EntryState::NotLoaded, None);
        // HA's subscribers hear no `setup_in_progress` for a reload's set-up.
        let (attempted, _) = tokio::sync::oneshot::channel();
        self.setup_entry(&entry, attempted);
    }

    async fn remove(&self, entry_id: &str) -> Option<bool> {
        // `_async_remove` takes the entry's setup lock: an entry whose
        // first setup attempt is running is removed once it has ended, and
        // whoever added it has its answer.
        let _removing = self.turn_at_rest(entry_id).await;
        let entry = self.entries.get(entry_id)?;
        let task = {
            let mut tasks = self.tasks.lock();
            let i = tasks.iter().position(|r| r.entry_id == entry_id);
            i.map(|i| tasks.swap_remove(i).task)
        };
        // What can be stopped: an entry with a task here, and a companion
        // app's registration. A disabled entry runs nothing.
        let app = self.mobile_app.as_ref().filter(|_| {
            entry.get("domain").and_then(Value::as_str) == Some(crate::mobile_app::DOMAIN)
        });
        // A disabled entry runs nothing, and neither does an ignored one:
        // there is nothing to stop, so no restart is needed.
        let disabled = entry.get("disabled_by").is_some_and(|d| !d.is_null())
            || crate::config_entries::ignored(&entry);
        let unloads = !disabled && (task.is_some() || app.is_some());
        // `async_unload`: a loaded entry unloads; one that isn't (its
        // setup failed, or waits to be tried again) only stops.
        let loaded = self
            .entries
            .runtime(entry_id)
            .is_none_or(|r| r.state == EntryState::Loaded);
        if unloads && loaded {
            self.entries
                .set_state(entry_id, EntryState::UnloadInProgress, None);
        }
        // Stopped before its rows are looked up, so nothing of it is made
        // after: once the task is gone its entities write nothing (see its
        // `run`), and no state comes back.
        let ran = task.is_some();
        if let Some(task) = task {
            task.abort();
            let _ = task.await;
        }
        if let (Some(plugins), Some(domain)) = (
            self.plugins.get(),
            entry.get("domain").and_then(Value::as_str),
        ) {
            plugins.unload_entry(domain, entry_id).await;
        }
        if let Some(app) = app {
            app.stop_entry(&entry).await;
        }
        {
            // No other entry is set up while this one's entities, states
            // and rows go.
            let _one = switchbot_cloud::SETUP.lock();
            let rows = self.unload_entities(entry_id, ran);
            if unloads {
                self.entries
                    .set_state(entry_id, EntryState::NotLoaded, None);
            }
            // `_async_clean_up`: the registries' rows. With a row goes the
            // placeholder state start-up wrote for an entity nothing
            // provides (the entity registry's `cleanup_restored_states`),
            // and any state of an entry stopped here (a notification that
            // was on its way to a phone can write one late).
            if let Some(registry) = self.components.registry() {
                registry.clear_config_entry(entry_id);
            }
            for id in &rows {
                let state = self.hass.states().get(id);
                if state.is_some_and(|s| unloads || s.attributes.contains_key("restored")) {
                    self.hass.remove_state(id);
                }
            }
        }
        {
            let mut flows = self.flows.lock();
            self.entries.remove(entry_id);
            self.end_reauth(&mut flows, entry_id);
        }
        self.save(false).await;
        #[cfg(feature = "homekit")]
        if entry["domain"] == crate::homekit_controller::DOMAIN && !self.hass.is_shadow() {
            crate::homekit_controller::unpair(&entry).await;
        }
        #[cfg(feature = "homekit")]
        if entry["domain"] == crate::homekit::DOMAIN {
            crate::homekit::forget(&self.entries, entry_id).await;
        }
        #[cfg(feature = "tplink")]
        if entry["domain"] == crate::tplink::DOMAIN {
            crate::tplink::tpap::forget(&self.entries, &entry).await;
        }
        Some(!(unloads || disabled))
    }

    /// Write the entries and the registries now, not at their timers
    /// (1 s for the entries; 10 s for a registry, 180 s while starting):
    /// an entry was added with its rows, or removed with them, and a
    /// crash before all three are on disk leaves them disagreeing. HA has
    /// the same three timers and the same window; this makes it as short
    /// as the writes, which run off the async threads, one store after
    /// another. It isn't one atomic step: a crash between two writes, or
    /// a write that fails (logged, and not tried again until the store
    /// next changes), still leaves the stores apart. So the order is the
    /// one that mends itself at the next start: the entry first when
    /// adding (an entry without rows makes them again when it is set up),
    /// the rows first when removing (rows are gone before their entry
    /// is).
    async fn save(&self, added: bool) {
        if added {
            self.entries.flush().await;
        }
        if let Some(registry) = self.components.registry() {
            registry.flush().await;
        }
        if !added {
            self.entries.flush().await;
        }
    }

    #[cfg(test)]
    pub(crate) fn tasks(&self) -> usize {
        self.tasks.lock().len()
    }
}

/// Whether a flow's entry replaces the one there is for the same thing: an
/// accessory only pairs once its last pairing is gone.
fn replaces(domain: &str) -> bool {
    cfg!(feature = "homekit") && domain == "homekit_controller"
}

/// Drop flow `i`; an empty list gives its memory back.
/// `ConfigFlowResult(type=ABORT, reason="single_instance_allowed",
/// translation_domain="homeassistant")`.
fn single_instance(flow_id: String, handler: Cow<'static, str>) -> FlowResult {
    FlowResult::Abort {
        flow_id,
        handler,
        reason: Cow::Borrowed("single_instance_allowed"),
        description_placeholders: None,
        translation_domain: Some("homeassistant"),
    }
}

fn remove(flows: &mut Vec<Progress>, i: usize) {
    flows.remove(i);
    if flows.is_empty() {
        *flows = Vec::new();
    }
}

#[cfg(test)]
mod tests;
