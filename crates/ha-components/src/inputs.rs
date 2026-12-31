//! HA's input helpers. YAML and storage share an ID namespace, but only
//! the latter belongs to the WebSocket collection and its delayed save.
use ha_core::storage::{DelayedSave, Store, StoreError};
use ha_core::yaml::Yaml;
use ha_core::{
    Attributes, EntityId, EntityTarget, Hass, Schema, ServiceCall, ServiceError, SupportsResponse,
};
use ha_registry::{EntityPatch, Registry};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::{Arc, OnceLock};
use tokio::sync::broadcast;

pub const BOOLEAN: &str = "input_boolean";
mod counter;
pub const COUNTER: &str = "counter";
mod datetime;
pub const DATETIME: &str = "input_datetime";
mod number;
mod select;
pub const SELECT: &str = "input_select";
pub const NUMBER: &str = "input_number";
pub const TEXT: &str = "input_text";
pub const BUTTON: &str = "input_button";

pub fn id_key(domain: &str) -> &'static str {
    match domain {
        BUTTON => "input_button_id",
        TEXT => "input_text_id",
        NUMBER => "input_number_id",
        COUNTER => "counter_id",
        DATETIME => "input_datetime_id",
        SELECT => "input_select_id",
        _ => "input_boolean_id",
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Item {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub initial: Option<Value>,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, Value>,
}

impl Item {
    /// HA hashes the compact JSON of the validated update, ID first,
    /// followed by the submitted fields and then any schema defaults.
    fn collection_hash(&self, order: &[String]) -> String {
        use md5::{Digest, Md5};
        use serde::ser::{SerializeMap, Serializer};
        let mut fields = json!(self);
        let fields = fields.as_object_mut().expect("serialized item");
        let mut bytes = Vec::new();
        let mut writer = serde_json::Serializer::new(&mut bytes);
        let mut map = writer.serialize_map(Some(fields.len())).unwrap();
        for key in std::iter::once("id").chain(order.iter().map(String::as_str)) {
            if let Some(value) = fields.remove(key) {
                map.serialize_entry(key, &value).unwrap();
            }
        }
        for (key, value) in fields {
            map.serialize_entry(key, value).unwrap();
        }
        map.end().unwrap();
        format!("{:x}", Md5::digest(bytes))
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
struct Stored {
    items: Vec<Item>,
    #[serde(flatten)]
    extra: serde_json::Map<String, Value>,
}

#[derive(Debug, Default)]
struct Collection {
    domain: &'static str,
    stored: Stored,
    migrate_on_setup: bool,
    yaml: Vec<Item>,
    live: std::collections::HashMap<EntityId, Helper>,
    changes: Option<broadcast::Sender<Arc<Value>>>,
}

#[derive(Debug)]
pub struct Inputs {
    data: Mutex<Collection>,
    read_only: bool,
    save: OnceLock<Arc<DelayedSave>>,
}

fn store(dir: &Path, domain: &'static str) -> Store {
    Store::new(dir, domain, 1, if domain == SELECT { 2 } else { 1 }, false)
}

pub fn boolean(v: &Value) -> Result<bool, String> {
    match v {
        Value::Bool(b) => return Ok(*b),
        Value::Number(n) => return Ok(n.as_f64() != Some(0.)),
        Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" | "on" | "enable" => return Ok(true),
            "0" | "false" | "no" | "off" | "disable" => return Ok(false),
            _ => {}
        },
        _ => {}
    }
    Err(format!(
        "invalid boolean value {}",
        ha_core::py::str_json(v)
    ))
}

/// Coerce fields before HA checks the combined bounds and initial value.
pub fn helper_fields(
    domain: &str,
    fields: &mut serde_json::Map<String, Value>,
) -> Result<(), String> {
    if domain == NUMBER {
        return number::fields(fields);
    } else if domain == COUNTER {
        return counter::fields(fields);
    } else if domain == DATETIME {
        return datetime::fields(fields);
    } else if domain == SELECT {
        return select::fields(fields);
    }
    use ha_core::{Kind, Range};
    let schema = Schema::new()
        .optional("min", Kind::Int(Range::new(0., 255.)))
        .optional("max", Kind::Int(Range::new(1., 255.)))
        .optional("mode", Kind::OneOf(&["text", "password"]))
        .optional("pattern", Kind::String)
        .optional("unit_of_measurement", Kind::String)
        .optional("initial", Kind::String)
        .optional("icon", Kind::String)
        .optional("name", Kind::String);
    if let Some(coerced) = schema.validate(fields).map_err(|e| match e {
        ServiceError::Invalid(reason) => reason,
        other => other.to_string(),
    })? {
        *fields = coerced;
    }
    text_defaults(fields);
    Ok(())
}

fn text_defaults(fields: &mut serde_json::Map<String, Value>) {
    fields.entry("min").or_insert(json!(0));
    fields.entry("max").or_insert(json!(100));
    fields.entry("mode").or_insert_with(|| json!("text"));
}

fn bounds(
    domain: &str,
    fields: &serde_json::Map<String, Value>,
    initial: Option<&Value>,
) -> Result<(), String> {
    if domain == NUMBER {
        return number::bounds(fields, initial);
    } else if domain == COUNTER {
        return Ok(());
    } else if domain == DATETIME {
        return datetime::validate(fields, initial);
    } else if domain == SELECT {
        return select::validate(fields, initial);
    }
    let min = fields["min"].as_u64().unwrap_or_default();
    let max = fields["max"].as_u64().unwrap_or_default();
    if min > max {
        return Err(format!(
            "Max len ({min}) is not greater than min len ({max})"
        ));
    }
    if let Some(value) = initial.and_then(Value::as_str)
        && !(min..=max).contains(&(value.chars().count() as u64))
    {
        return Err(format!(
            "Initial value {value} length not in range {min}-{max}"
        ));
    }
    Ok(())
}

fn fits(value: &str, min: &Value, max: &Value) -> bool {
    (min.as_u64().unwrap_or(0)..=max.as_u64().unwrap_or(100))
        .contains(&(value.chars().count() as u64))
}

// HA config._recursive_merge for a dictionary of helpers with scalar fields.
// A duplicate stops that dictionary, leaving earlier values in place.
fn merge(rows: &mut Vec<(Yaml, Yaml)>, package: &[(Yaml, Yaml)]) {
    for (key, value) in package {
        let existing = rows.iter_mut().find(|(k, _)| k == key);
        if let Yaml::Map(fields) = value {
            if fields.is_empty() {
                continue;
            }
            if let Some((_, Yaml::Map(current))) = existing {
                merge(current, fields);
            } else if existing.is_none() {
                rows.push((key.clone(), value.clone()));
            }
        } else if let Some((_, current)) = existing {
            if !matches!(current, Yaml::Null) {
                break;
            }
            *current = value.clone();
        } else {
            rows.push((key.clone(), value.clone()));
        }
    }
}

pub fn yaml(domain: &str, config: Option<&Yaml>) -> Result<Vec<Item>, String> {
    let Some(config) = config else {
        return Ok(vec![]);
    };
    let mut rows = match config.get(domain) {
        Some(Yaml::Map(rows)) => std::borrow::Cow::Borrowed(rows),
        None | Some(Yaml::Null) => std::borrow::Cow::Owned(Vec::new()),
        _ => return Err("expected a dictionary".into()),
    };
    if let Some(packages) = config.get("homeassistant").and_then(|c| c.get("packages")) {
        // _PACKAGES_CONFIG_SCHEMA validates every entry before merging.
        // Refuse an invalid reload before it can remove live registry rows.
        let valid_key = |key: &Yaml| !matches!(key, Yaml::Null | Yaml::Map(_) | Yaml::Seq(_));
        let Yaml::Map(packages) = packages else {
            return Err("expected a package dictionary".into());
        };
        if packages
            .iter()
            .any(|(key, value)| !valid_key(key) || !matches!(value, Yaml::Map(_) | Yaml::Seq(_)))
        {
            return Err("invalid package configuration".into());
        }
        for (name, package) in packages {
            // HA validates the entire package before merging its domains.
            let Yaml::Map(domains) = package else {
                continue;
            };
            let name = ha_core::py::str_json(&name.to_json()).into_owned();
            if ha_core::slugify(&name) != name
                || domains.iter().any(|(key, v)| {
                    !valid_key(key) || !matches!(v, Yaml::Map(_) | Yaml::Seq(_) | Yaml::Null)
                })
            {
                continue;
            }
            if let Some(Yaml::Map(entries)) = package.get(domain) {
                merge(rows.to_mut(), entries);
            }
        }
    }
    let mut items = Vec::new();
    for (key, value) in rows.iter() {
        let id = key
            .as_str()
            .filter(|s| !s.is_empty() && ha_core::slugify(s) == *s)
            .ok_or("invalid helper id")?;
        let mut fields = match value.to_json() {
            Value::Null => Default::default(),
            Value::Object(fields) => fields,
            // input_text applies "value or {}" before its YAML schema.
            Value::Bool(false) if domain == TEXT => Default::default(),
            Value::Number(n) if domain == TEXT && n.as_f64() == Some(0.) => Default::default(),
            Value::Array(a) if domain == TEXT && a.is_empty() => Default::default(),
            Value::String(s) if domain == TEXT && s.is_empty() => Default::default(),
            _ => return Err(format!("invalid configuration for {id}")),
        };
        if domain == BUTTON && fields.contains_key("initial") {
            return Err("input_button does not accept initial".into());
        }
        let initial = if matches!(domain, TEXT | NUMBER | SELECT | DATETIME | COUNTER) {
            helper_fields(domain, &mut fields)?;
            bounds(domain, &fields, fields.get("initial"))?;
            if domain == SELECT {
                select::dedup(&mut fields);
            }
            fields.remove("initial")
        } else {
            fields
                .remove("initial")
                .as_ref()
                .map(boolean)
                .transpose()?
                .map(Value::Bool)
        };
        let name = fields
            .remove("name")
            .map(|v| match v {
                Value::Null | Value::Array(_) | Value::Object(_) => Err("invalid name"),
                _ => Ok(ha_core::py::str_json(&v).into_owned()),
            })
            .transpose()?;
        let icon = fields
            .remove("icon")
            .map(|v| ha_core::py::str_json(&v).into_owned());
        if icon.as_ref().is_some_and(|s| !s.contains(':'))
            || (!matches!(domain, TEXT | NUMBER | SELECT | DATETIME | COUNTER)
                && !fields.is_empty())
        {
            return Err(format!("invalid {domain} configuration for {id}"));
        }
        items.push(Item {
            id: id.into(),
            name,
            icon,
            initial,
            extra: fields,
        });
    }
    Ok(items)
}

/// A REST state write changes the published state only. The entity retains
/// its own value and metadata for the next service call.
#[derive(Debug)]
struct Helper {
    local: datetime::LocalTime,
    value: std::borrow::Cow<'static, str>,
    attrs: Attributes,
}

impl Helper {
    fn publish(&self, hass: &Hass, entity: &EntityId, context: Option<ha_core::Context>) {
        let mut state = self.value.as_ref();
        let formatted;
        if entity.domain() == COUNTER
            && state.contains(['e', '.'])
            && let Ok(n) = state.parse::<f64>()
        {
            formatted = ha_core::py::py_format(n, 15);
            state = &formatted;
        }
        if entity.domain() == DATETIME {
            state = datetime::display(state, &self.attrs);
        }
        if entity.domain() == SELECT {
            // Config edits can leave the selection outside the new list.
            if !self.attrs["options"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v == state)
            {
                state = "unknown";
            } else if state.len() > 255 && state.chars().nth(255).is_some() {
                // HA compares the raw selection before replacing an oversized
                // state, so even a repeat advances last_changed and fires.
                hass.set_state_forced(entity.clone(), "unknown", self.attrs.clone(), context);
                return;
            }
        }
        hass.set_state_with_context(entity.clone(), state, self.attrs.clone(), context);
    }
}

impl Collection {
    fn install(&mut self, hass: &Hass, registry: &Registry, item: &Item, editable: bool) {
        let row = registry.get_or_create_entity(
            self.domain,
            self.domain,
            &item.id,
            None,
            EntityPatch {
                capabilities: if self.domain == DATETIME {
                    Some(Some(json!(item.extra)))
                } else {
                    (self.domain == SELECT).then(|| Some(json!({"options":item.extra["options"]})))
                },
                original_name: Some(item.name.clone()),
                original_icon: Some(item.icon.clone()),
                suggested_object_id: Some((!editable).then(|| item.id.clone())),
                object_id_base: Some(if editable { item.name.clone() } else { None }),
                ..Default::default()
            },
        );
        self.publish_item(hass, item, editable, &row);
    }
    fn publish_item(
        &mut self,
        hass: &Hass,
        item: &Item,
        editable: bool,
        row: &ha_registry::Entity,
    ) {
        if row.disabled_by.is_some() {
            return;
        }
        let Ok(entity) = EntityId::parse(&row.entity_id) else {
            return;
        };
        let restore = hass.restore();
        use std::borrow::Cow;
        let previous = self.live.remove(&entity);
        let mut local = datetime::LocalTime::First;
        let value = if self.domain == COUNTER {
            Cow::Owned(counter::state(
                item,
                previous.as_ref().map(|old| old.value.as_ref()),
                || {
                    restore
                        .last_state(entity.as_str())
                        .and_then(|s| counter::restored(s["state"].as_str()?, &item.extra))
                },
            ))
        } else if self.domain == DATETIME {
            if let Some(old) = previous {
                local = old.local;
                old.value
            } else {
                let (value, kind) = datetime::start(
                    hass,
                    item,
                    restore
                        .last_state(entity.as_str())
                        .as_ref()
                        .and_then(|s| s["state"].as_str()),
                );
                local = kind;
                Cow::Owned(value)
            }
        } else if self.domain == NUMBER {
            Cow::Owned(number::state(
                item,
                previous.as_ref().map(|h| h.value.as_ref()),
                || {
                    restore
                        .last_state(entity.as_str())
                        .and_then(|s| s["state"].as_str()?.trim().parse().ok())
                },
            ))
        } else if let Some(previous) = previous {
            previous.value
        } else if self.domain == SELECT {
            let options = item.extra["options"].as_array().expect("validated choices");
            item.initial
                .as_ref()
                .and_then(Value::as_str)
                .map(|s| Cow::Owned(s.to_owned()))
                .or_else(|| {
                    restore.last_state(entity.as_str()).and_then(|s| {
                        s["state"]
                            .as_str()
                            .filter(|v| options.iter().any(|o| o == *v))
                            .map(|v| Cow::Owned(v.to_owned()))
                    })
                })
                .unwrap_or_else(|| Cow::Owned(options[0].as_str().unwrap().to_owned()))
        } else if self.domain == TEXT {
            item.initial
                .as_ref()
                .and_then(Value::as_str)
                .map(|s| Cow::Owned(s.to_owned()))
                .or_else(|| {
                    restore.last_state(entity.as_str()).and_then(|s| {
                        s["state"]
                            .as_str()
                            .filter(|v| fits(v, &item.extra["min"], &item.extra["max"]))
                            .map(|v| Cow::Owned(v.to_owned()))
                    })
                })
                .unwrap_or(Cow::Borrowed("unknown"))
        } else if self.domain == BUTTON {
            restore
                .last_state(entity.as_str())
                .and_then(|s| {
                    s["state"]
                        .as_str()
                        .filter(|s| !matches!(*s, "unavailable" | "unknown"))
                        .map(|s| Cow::Owned(s.to_owned()))
                })
                .unwrap_or(Cow::Borrowed("unknown"))
        } else {
            let on = item
                .initial
                .as_ref()
                .and_then(Value::as_bool)
                .unwrap_or_else(|| {
                    restore
                        .last_state(entity.as_str())
                        .is_some_and(|s| s["state"] == "on")
                });
            Cow::Borrowed(if on { "on" } else { "off" })
        };
        restore.register(entity.as_str(), None);
        let mut attrs = Attributes::new();
        attrs.insert("editable".into(), json!(editable));
        if self.domain == SELECT {
            attrs.insert("options".into(), item.extra["options"].clone());
        }
        if self.domain == DATETIME {
            attrs.extend(item.extra.clone());
            datetime::attributes(hass, &value, &mut attrs, local);
        }
        if self.domain == COUNTER {
            attrs.insert("initial".into(), json!(item.initial));
            for key in ["minimum", "maximum", "step"] {
                if !item.extra[key].is_null() {
                    attrs.insert(key.into(), item.extra[key].clone());
                }
            }
        }
        if matches!(self.domain, TEXT | NUMBER) {
            let specific = if self.domain == TEXT {
                "pattern"
            } else {
                "step"
            };
            for key in ["min", "max", "mode", specific, "unit_of_measurement"] {
                if let Some(v) = item.extra.get(key) {
                    attrs.insert(key.into(), v.clone());
                }
            }
            if self.domain == TEXT {
                attrs.entry("pattern").or_insert(Value::Null);
            } else {
                attrs.insert("initial".into(), json!(item.initial));
            }
        }
        if let Some(name) = row.name.as_ref().or(item.name.as_ref()) {
            attrs.insert("friendly_name".into(), json!(name));
        }
        if let Some(icon) = row.icon.as_ref().or(item.icon.as_ref()) {
            attrs.insert("icon".into(), json!(icon));
        }
        let helper = Helper {
            value,
            attrs,
            local,
        };
        helper.publish(hass, &entity, None);
        self.live.insert(entity, helper);
    }

    fn remove(&mut self, hass: &Hass, registry: &Registry, id: &str) {
        if let Some(row) = registry.entity_by_unique_id(self.domain, self.domain, id) {
            if let Ok(entity) = EntityId::parse(&row.entity_id)
                && self.live.remove(&entity).is_some()
            {
                hass.restore().unregister(hass, entity.as_str());
                hass.remove_state(&entity);
            }
            registry.remove_entity(&row.entity_id);
        }
    }

    fn reload(&mut self, hass: &Hass, registry: &Registry, mut items: Vec<Item>) {
        items.retain(|x| {
            self.yaml.iter().any(|s| s.id == x.id)
                || !self.stored.items.iter().any(|s| s.id == x.id)
        });
        for old in std::mem::take(&mut self.yaml) {
            if !items.iter().any(|i| i.id == old.id) {
                // Storage entities rejected as duplicates during startup
                // are not added by a later YAML-only reload.
                self.remove(hass, registry, &old.id)
            }
        }
        for item in &items {
            self.install(hass, registry, item, false)
        }
        self.yaml = items;
    }

    fn change(&self, kind: &str, item: &Item) {
        if let Some(tx) = &self.changes
            && tx.receiver_count() > 0
        {
            let _ = tx.send(Arc::new(change(self.domain, kind, item)));
        }
    }
}

fn change(domain: &str, kind: &str, item: &Item) -> Value {
    json!({"change_type":kind,(id_key(domain)):item.id,"item":item})
}

/// HA helpers.group.expand_entity_ids for group.* states. Walk iteratively
/// so cyclic or deeply nested groups cannot recurse on the service stack.
fn expand_groups(hass: &Hass, domain: &str, ids: &mut Vec<EntityId>) {
    let mut seen = std::collections::HashSet::new();
    let mut cursor = 0;
    while cursor < ids.len() {
        let id = &ids[cursor];
        cursor += 1;
        if id.domain() != "group" || !seen.insert(id.clone()) {
            continue;
        }
        let Some(state) = hass.states().get(id) else {
            continue;
        };
        let Some(members) = state.attributes.get("entity_id").and_then(Value::as_array) else {
            continue;
        };
        for member in members.iter().filter_map(Value::as_str) {
            let member = member.to_lowercase();
            if member
                .split_once('.')
                .is_some_and(|(d, _)| d == domain || d == "group")
                && let Ok(id) = EntityId::parse(&member)
            {
                ids.push(id)
            }
        }
    }
    ids.retain(|id| id.domain() == domain);
}

pub enum EditError {
    DuplicateOptions,
    IntegerOverflow,
    NotFound,
    Invalid { reason: String, fields: Value },
}

impl Inputs {
    /// Hold the same lock as CRUD, reload and actions across a registry
    /// rename, so a concurrent press cannot write to the old id.
    pub fn rename(
        &self,
        hass: &Hass,
        registry: &Registry,
        old: &str,
        new: &str,
        patch: &EntityPatch,
    ) -> Result<Arc<ha_registry::Entity>, ha_registry::RenameRefusal> {
        let mut data = self.data.lock();
        let mut row =
            registry.rename_entity(old, new, patch, &|platform| platform == data.domain)?;
        if old != new
            && let (Ok(old), Ok(new)) = (EntityId::parse(old), EntityId::parse(new))
            && let Some(mut helper) = data.live.remove(&old)
        {
            let restore = hass.restore();
            restore.unregister(hass, old.as_str());
            hass.remove_state(&old);
            // ButtonEntity is re-added on rename. A past press at the
            // destination takes precedence over the current press.
            if data.domain == BUTTON
                && let Some(state) = restore.last_state(new.as_str())
                && let Some(value) = state["state"].as_str().filter(|s| *s != "unavailable")
            {
                helper.value = value.to_owned().into();
            }
            if data.domain == COUNTER
                && let Some(id) = row.unique_id.as_ref().and_then(Value::as_str)
                && let Some(item) = data
                    .yaml
                    .iter()
                    .chain(&data.stored.items)
                    .find(|i| i.id == id)
            {
                if row.original_icon != item.icon {
                    registry.update_entity(
                        new.as_str(),
                        EntityPatch {
                            original_icon: Some(item.icon.clone()),
                            ..Default::default()
                        },
                    );
                    if let Some(refreshed) =
                        registry.entity_by_unique_id(COUNTER, COUNTER, &item.id)
                    {
                        row = refreshed;
                    }
                }
                if item.extra["restore"] == true
                    && let Some(value) = restore
                        .last_state(new.as_str())
                        .and_then(|s| counter::restored(s["state"].as_str()?, &item.extra))
                {
                    helper.value = value.into();
                }
            }
            restore.register(new.as_str(), None);
            helper.publish(hass, &new, None);
            data.live.insert(new, helper);
        }
        Ok(row)
    }

    pub(crate) fn load(dir: &Path, domain: &'static str) -> Result<Arc<Self>, StoreError> {
        let loaded = store(dir, domain).load_with_minor::<Stored>()?;
        let migrate_on_setup =
            domain == SELECT && loaded.as_ref().is_some_and(|(_, minor)| *minor < 2);
        let (mut stored, _) = loaded.unwrap_or_default();
        for item in &mut stored.items {
            if domain == SELECT {
                if migrate_on_setup {
                    select::dedup(&mut item.extra);
                }
                select::validate(&item.extra, item.initial.as_ref()).map_err(|reason| {
                    StoreError::Json {
                        path: dir.join(".storage").join(domain),
                        source: serde::de::Error::custom(reason),
                    }
                })?;
                continue;
            }
            if domain == DATETIME {
                datetime::fields(&mut item.extra)
                    .and_then(|()| datetime::validate(&item.extra, item.initial.as_ref()))
                    .map_err(|reason| StoreError::Json {
                        path: dir.join(".storage").join(domain),
                        source: serde::de::Error::custom(reason),
                    })?;
                continue;
            }
            if domain == COUNTER {
                counter::load(item).map_err(|reason| StoreError::Json {
                    path: dir.join(".storage").join(domain),
                    source: serde::de::Error::custom(reason),
                })?;
                continue;
            }
            if domain == NUMBER {
                // HA drops a legacy frontend-written initial on every load.
                item.initial = None;
                number::fields(&mut item.extra)
                    .and_then(|()| number::bounds(&item.extra, None))
                    .map_err(|reason| StoreError::Json {
                        path: dir.join(".storage").join(domain),
                        source: serde::de::Error::custom(reason),
                    })?;
                continue;
            }
            // Sharing a collection must not weaken strict import of toggles.
            if item.initial.as_ref().is_some_and(|v| {
                if domain == TEXT {
                    !v.is_string()
                } else {
                    !v.is_boolean()
                }
            }) {
                return Err(StoreError::Json {
                    path: dir.join(".storage").join(domain),
                    source: serde::de::Error::custom("invalid helper initial value"),
                });
            }
            if domain == TEXT {
                text_defaults(&mut item.extra);
            }
        }
        Ok(Arc::new(Self {
            data: Mutex::new(Collection {
                domain,
                stored,
                migrate_on_setup,
                ..Default::default()
            }),
            read_only: false,
            save: OnceLock::new(),
        }))
    }

    pub(crate) fn new(domain: &'static str) -> Self {
        Self {
            data: Mutex::new(Collection {
                domain,
                ..Default::default()
            }),
            read_only: false,
            save: OnceLock::new(),
        }
    }
    pub(crate) fn unavailable(domain: &'static str) -> Arc<Self> {
        Arc::new(Self {
            read_only: true,
            ..Self::new(domain)
        })
    }

    pub fn setup(
        self: &Arc<Self>,
        hass: &Hass,
        registry: &Arc<Registry>,
        config: Option<&Yaml>,
        dir: &Path,
    ) {
        let mut data = self.data.lock();
        let domain = data.domain;
        let items = yaml(domain, config).unwrap_or_else(|e| {
            tracing::error!("{domain}: {e}");
            vec![]
        });
        for item in &items {
            data.install(hass, registry, item, false)
        }
        data.yaml = items;
        let stored = std::mem::take(&mut data.stored.items);
        for item in &stored {
            if !data.yaml.iter().any(|i| i.id == item.id) {
                data.install(hass, registry, item, true)
            }
        }
        data.stored.items = stored;
        let migrate = std::mem::take(&mut data.migrate_on_setup);
        drop(data);
        let weak = Arc::downgrade(self);
        let store = store(dir, domain);
        let _ = self.save.set(DelayedSave::spawn(domain, move || {
            let Some(inputs) = weak.upgrade() else {
                return Ok(());
            };
            let snapshot = inputs.data.lock().stored.clone();
            if domain == COUNTER && snapshot.items.iter().any(counter::exceeds_wire_range) {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "Integer exceeds 64-bit range",
                ));
            }
            store.save(&snapshot)
        }));
        // Strict import only loads the store. Persist migrations once
        // the running server owns it, never during import validation.
        if migrate && let Some(save) = self.save.get() {
            save.schedule(std::time::Duration::ZERO);
        }
        let actions: &[&str] = if domain == COUNTER {
            &["increment", "decrement", "reset", "set_value"]
        } else if domain == DATETIME {
            &["set_datetime"]
        } else if domain == SELECT {
            select::ACTIONS
        } else if domain == NUMBER {
            &["set_value", "increment", "decrement"]
        } else if domain == TEXT {
            &["set_value"]
        } else if domain == BUTTON {
            &["press"]
        } else {
            &["turn_on", "turn_off", "toggle"]
        };
        for &name in actions {
            let (weak, reg, h) = (Arc::downgrade(self), Arc::downgrade(registry), hass.clone());
            hass.services().register_described(
                domain,
                name,
                if domain == COUNTER && name == "set_value" {
                    Schema::entity_service().required("value", counter::NONNEGATIVE)
                } else if domain == DATETIME {
                    datetime::schema()
                } else if domain == SELECT {
                    select::schema(name)
                } else if domain == NUMBER && name == "set_value" {
                    Schema::entity_service()
                        .required("value", ha_core::Kind::Float(ha_core::Range::ANY))
                } else if domain == TEXT {
                    Schema::entity_service().required("value", ha_core::Kind::String)
                } else {
                    Schema::entity_service()
                },
                SupportsResponse::None,
                move || {
                    let fields = if domain == DATETIME {
                        datetime::description()
                    } else if domain == SELECT {
                        select::description(name)
                    } else if matches!(domain, NUMBER | COUNTER) && name == "set_value" {
                        json!({"value":{"required":true,"selector":{"number":{
                            "min":0.0,"max":i64::MAX as f64,"mode":"box","step":if domain == COUNTER { 1.0 } else { 0.001 }
                        }}}})
                    } else if domain == TEXT {
                        json!({"value": {
                            "example":"This is an example text",
                            "required": true,
                            "selector":{"text":{"multiline":false,"multiple":false}}
                        }})
                    } else {
                        json!({})
                    };
                    json!({"fields":fields,"target":{"entity":[{"domain":[domain]}]}})
                },
                move |call| {
                    let res = match (weak.upgrade(), reg.upgrade()) {
                        (Some(inputs), Some(reg)) => inputs.turn(&h, &reg, domain, name, &call),
                        _ => Ok(()),
                    };
                    async { res.map(|()| None) }
                },
            );
        }
    }

    fn turn(
        &self,
        hass: &Hass,
        registry: &Registry,
        domain: &str,
        name: &str,
        call: &ServiceCall,
    ) -> Result<(), ServiceError> {
        let target = call.entity_ids()?;
        let apply = |entity: &EntityId, toggle: &mut Helper| {
            toggle.value = match name {
                _ if domain == COUNTER => counter::apply(entity, toggle, name, call)?.into(),
                _ if domain == DATETIME => datetime::apply(hass, toggle, call)?.into(),
                _ if domain == SELECT => select::apply(toggle, name, call)?.into(),
                _ if domain == NUMBER => number::apply(entity, toggle, name, call)?.into(),
                "set_value" => {
                    let Some(value) = call.data["value"].as_str() else {
                        return Ok(());
                    };
                    if !fits(value, &toggle.attrs["min"], &toggle.attrs["max"]) {
                        return Ok(());
                    }
                    value.to_owned().into()
                }
                "press" => std::borrow::Cow::Owned(ha_core::isoformat(hass.clock().now())),
                "turn_on" => "on".into(),
                "toggle" if toggle.value != "on" => "on".into(),
                _ => "off".into(),
            };
            if domain == SELECT && name == "set_options" {
                registry.update_entity(
                    entity.as_str(),
                    EntityPatch {
                        capabilities: Some(Some(json!({"options":toggle.attrs["options"]}))),
                        ..Default::default()
                    },
                );
            }
            toggle.publish(hass, entity, Some(call.context.clone()));
            Ok::<(), ServiceError>(())
        };
        let mut result = Ok(());
        match target {
            EntityTarget::All => {
                for (id, toggle) in &mut self.data.lock().live {
                    result = result.and(apply(id, toggle));
                }
            }
            EntityTarget::Ids(mut ids) => {
                if ["area_id", "device_id", "floor_id", "label_id"]
                    .iter()
                    .any(|key| call.data.contains_key(*key))
                {
                    ids.extend(
                        registry
                            .snapshot()
                            .target_entities(&call.data)
                            .into_iter()
                            .filter(|s| {
                                s.split_once('.')
                                    .is_some_and(|(d, _)| d == domain || d == "group")
                            })
                            .filter_map(|s| EntityId::parse(&s).ok()),
                    );
                }
                if ids.iter().any(|id| id.domain() == "group") {
                    expand_groups(hass, domain, &mut ids);
                }
                // A helper addressed both directly and by an area toggles once.
                ids.sort_unstable_by(|a, b| a.as_str().cmp(b.as_str()));
                ids.dedup();
                let mut data = self.data.lock();
                for id in ids {
                    if let Some(toggle) = data.live.get_mut(&id) {
                        result = result.and(apply(&id, toggle));
                    }
                }
            }
        }
        result
    }

    pub fn register_reload(
        self: &Arc<Self>,
        hass: &Hass,
        registry: &Arc<Registry>,
        admin: impl Fn(&str) -> Option<bool> + Send + Sync + 'static,
        load: impl Fn() -> Result<Vec<Item>, String> + Send + Sync + 'static,
    ) {
        let (weak, reg, h, load) = (
            Arc::downgrade(self),
            Arc::downgrade(registry),
            hass.clone(),
            Arc::new(load),
        );
        let serial = Arc::new(tokio::sync::Mutex::new(()));
        hass.services().register_with_schema(
            self.data.lock().domain,
            "reload",
            Some(Schema::new()),
            SupportsResponse::None,
            move |call| {
                let authorized = call.context.user_id.as_deref().map_or(Some(true), &admin);
                let (weak, reg, h, load, serial) = (
                    weak.clone(),
                    reg.clone(),
                    h.clone(),
                    load.clone(),
                    serial.clone(),
                );
                async move {
                    match authorized {
                        Some(true) => {}
                        Some(false) => return Err(ServiceError::Failed("Unauthorized".into())),
                        None => return Err(ServiceError::Failed("UnknownUser".into())),
                    }
                    let _guard = serial.lock().await;
                    let items = tokio::task::spawn_blocking(move || load())
                        .await
                        .map_err(|e| ServiceError::Failed(e.to_string()))?
                        .map_err(ServiceError::Failed)?;
                    if let (Some(inputs), Some(reg)) = (weak.upgrade(), reg.upgrade()) {
                        inputs.data.lock().reload(&h, &reg, items)
                    }
                    Ok(None)
                }
            },
        );
    }

    pub fn list(&self) -> Value {
        json!(self.data.lock().stored.items)
    }

    pub fn subscribe(&self) -> (Value, broadcast::Receiver<Arc<Value>>) {
        let mut data = self.data.lock();
        let rx = data
            .changes
            .get_or_insert_with(|| broadcast::channel(64).0)
            .subscribe();
        (
            Value::Array(
                data.stored
                    .items
                    .iter()
                    .map(|s| change(data.domain, "added", s))
                    .collect(),
            ),
            rx,
        )
    }

    pub fn writable(&self) -> bool {
        !self.read_only && self.save.get().is_some()
    }

    /// A YAML item never becomes editable.
    pub fn edit(
        &self,
        hass: &Hass,
        registry: &Registry,
        id: Option<&str>,
        item: Option<Item>,
        order: &[String],
    ) -> Result<Value, EditError> {
        if !self.writable() {
            return Err(EditError::NotFound);
        }
        let mut data = self.data.lock();
        // HA validates individual fields at the WebSocket boundary, but
        // checks the combined configuration only after finding the item.
        let target = if let Some(id) = id {
            let index = data
                .stored
                .items
                .iter()
                .position(|s| s.id == id)
                .ok_or(EditError::NotFound)?;
            Some((id, index))
        } else {
            None
        };
        // HA validates Python integers first, then orjson rejects values
        // outside its wire range when the collection hashes the item.
        let overflow =
            data.domain == COUNTER && item.as_ref().is_some_and(counter::exceeds_wire_range);
        let save = self.save.get().ok_or(EditError::NotFound)?;
        // The storage schema repeats uniqueness after coercion, once
        // the caller is authorized and the update target has been found.
        if data.domain == SELECT
            && let Some(item) = &item
            && let Some(options) = item.extra.get("options").and_then(Value::as_array)
        {
            let mut seen = std::collections::HashSet::new();
            if options.iter().any(|v| !seen.insert(v)) {
                return Err(EditError::DuplicateOptions);
            }
        }
        if matches!(data.domain, TEXT | NUMBER | SELECT | DATETIME | COUNTER)
            && let Some(item) = &item
            && let Err(reason) = bounds(data.domain, &item.extra, item.initial.as_ref())
        {
            let mut fields = json!(item);
            if let Some(map) = fields.as_object_mut() {
                map.remove("id");
            }
            return Err(EditError::Invalid { reason, fields });
        }
        let result = if let Some((id, index)) = target {
            let shadowed = data.yaml.iter().any(|s| s.id == id);
            if let Some(mut item) = item {
                item.id = id.into();
                if overflow {
                    data.stored.items[index] = item;
                    save.schedule(super::COLLECTION_SAVE_DELAY);
                    return Err(EditError::IntegerOverflow);
                }
                if !shadowed
                    && let Some(row) = registry.entity_by_unique_id(data.domain, data.domain, id)
                    && row.disabled_by.is_none()
                    && let Ok(entity) = EntityId::parse(&row.entity_id)
                    && data.live.contains_key(&entity)
                {
                    let mut options = row.options.object();
                    options.insert(
                        "collection".into(),
                        json!({"hash":item.collection_hash(order)}),
                    );
                    registry.update_entity(
                        &row.entity_id,
                        EntityPatch {
                            options: Some(Value::Object(options)),
                            ..Default::default()
                        },
                    );
                    if data.domain == COUNTER {
                        // HA refreshes the name on config changes, but keeps
                        // the original icon until the entity is added again.
                        registry.update_entity(
                            &row.entity_id,
                            EntityPatch {
                                original_name: Some(item.name.clone()),
                                ..Default::default()
                            },
                        );
                        data.publish_item(hass, &item, true, &row);
                    } else {
                        data.install(hass, registry, &item, true)
                    }
                }
                data.change("updated", &item);
                data.stored.items[index] = item;
                json!(data.stored.items[index])
            } else {
                let old = data.stored.items.remove(index);
                if !shadowed {
                    data.remove(hass, registry, id)
                }
                data.change("removed", &old);
                Value::Null
            }
        } else {
            let mut item = item.ok_or(EditError::NotFound)?;
            let base = ha_core::slugify(item.name.as_deref().ok_or(EditError::NotFound)?);
            item.id = base.clone();
            let mut n = 1;
            while data
                .stored
                .items
                .iter()
                .chain(&data.yaml)
                .any(|s| s.id == item.id)
            {
                n += 1;
                item.id = format!("{base}_{n}");
            }
            if overflow {
                // HA mutates the collection before hashing for notification.
                // The failed item can still be deleted, freeing its ID.
                data.stored.items.push(item);
                save.schedule(super::COLLECTION_SAVE_DELAY);
                return Err(EditError::IntegerOverflow);
            }
            data.install(hass, registry, &item, true);
            data.change("added", &item);
            let result = json!(item);
            data.stored.items.push(item);
            result
        };
        save.schedule(super::COLLECTION_SAVE_DELAY);
        Ok(result)
    }

    pub(crate) async fn flush(&self) {
        if let Some(save) = self.save.get() {
            save.flush().await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn invalid_outer_package_map_prevents_partial_reload() {
        for packages in [
            "{flags: {input_boolean: {gate: null}}, broken: 1}",
            "{null: {}}",
            "[]",
        ] {
            let config =
                ha_core::yaml::parse(&format!("homeassistant:\n  packages: {packages}")).unwrap();
            assert!(yaml(BOOLEAN, Some(&config)).is_err(), "{packages}");
        }
    }

    #[tokio::test]
    async fn stored_name_without_a_registry_row_drives_restore() {
        let dir = std::env::temp_dir().join(format!("hars-boolean-restore-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let hass = Hass::new();
        hass.set_restore(ha_core::restore::RestoreState::load(&dir));
        let entity = EntityId::parse("input_boolean.new_name").unwrap();
        hass.restore().register(entity.as_str(), None);
        hass.set_state(entity.clone(), "on", Attributes::new());
        hass.restore().dump(&hass).await;
        store(&dir, BOOLEAN)
            .save(&json!({"items":[{"id":"old_name","name":"New Name"}]}))
            .unwrap();
        let fresh = Hass::new();
        fresh.set_restore(ha_core::restore::RestoreState::load(&dir));
        let reg = Registry::new(&fresh, &dir, Default::default());
        let inputs = Inputs::load(&dir, BOOLEAN).unwrap();
        inputs.setup(&fresh, &reg, None, &dir);
        assert_eq!(fresh.states().get(&entity).unwrap().state, "on");
        assert_eq!(
            reg.entity_by_unique_id(BOOLEAN, BOOLEAN, "old_name")
                .unwrap()
                .entity_id,
            entity.as_str()
        );
        let call = json!({"entity_id":[entity.as_str(),entity.as_str()]});
        fresh
            .call_service(
                BOOLEAN,
                "toggle",
                call.as_object().unwrap().clone(),
                None,
                false,
                None,
            )
            .await
            .unwrap();
        assert_eq!(fresh.states().get(&entity).unwrap().state, "off");
        reg.flush().await;
        std::fs::remove_dir_all(dir).unwrap();
    }
}
