//! The `tuya` integration (`components/tuya` at HA 2026.6.1, on
//! `tuya-device-sharing-sdk` 0.2.8 and `tuya-device-handlers` 0.0.22), for
//! a Smart Life / Tuya entry: the cloud's device list, then state
//! pushed over Tuya's MQTT channel, and commands sent to the cloud.
//!
//! Every device category HA has descriptions for makes the entities HA
//! makes: `table` holds the descriptions, `model` reads a device's data
//! points, `sensor`, `light`, `climate` and `actuators` are the platforms,
//! and `entity` ties them to the shared components.
//!
//! Where `hars` differs from HA, on purpose:
//! - A device renamed in the Smart Life app (`nameUpdate`) keeps its old
//!   name until the entry is set up again; HA renames it at once.
//! - A device paired to (`bindUser`) or removed from (`delete`) the Smart
//!   Life account comes or goes when the entry is set up again; HA follows
//!   it at once.
//! - A unit the user picks for a sensor or number shows once the entry is
//!   set up again.
//! - Cameras, sirens, valves, alarm panels, tap-to-run scenes and the pet
//!   feeder's meal plan services are not there yet.
//! - The SDK's version report, and its `unload` when the entry is removed,
//!   are not sent.

mod actuators;
pub mod api;
mod climate;
pub(crate) mod config_flow;
mod entity;
mod light;
mod model;
pub mod mqtt;
mod sensor;
mod table;

#[cfg(test)]
mod tests;

use crate::components::Components;
use crate::config_entries::{ConfigEntries, EntryState, Status};
use api::{Api, ApiError, Token};
use entity::{Body, Ent, Plan, Updated};
use ha_core::{EntityId, Hass, ServiceError};
use ha_registry::{DeviceInfo, EntityPatch, Registry};
use model::{Dev, Local, Status as Values, text};
use parking_lot::Mutex;
use serde_json::{Map, Value, json};
use smol_str::SmolStr;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

pub const DOMAIN: &str = "tuya";

/// What running an entry loads, for `get_config`'s `components`.
pub const COMPONENTS: &[&str] = &[
    "tuya",
    "binary_sensor",
    "button",
    "climate",
    "cover",
    "event",
    "fan",
    "humidifier",
    "light",
    "number",
    "select",
    "sensor",
    "switch",
    "vacuum",
];

/// What an enum may be.
type Range = Arc<[SmolStr]>;

/// A running device.
struct Device {
    id: String,
    live: Mutex<Live>,
    support_local: bool,
    /// By dpId, for local-format pushes: what the point is, and what an
    /// enum may be.
    points: HashMap<i64, (Local, Option<Range>)>,
}

/// What a device last reported.
struct Live {
    online: bool,
    status: Values,
}

impl Device {
    /// Leaves behind what only set-up needs.
    fn new(mut dev: Dev) -> Self {
        dev.status.shrink();
        let points = std::mem::take(&mut dev.local);
        let points = points.into_iter().map(|(id, local)| {
            let range = dev.range(&local.code);
            (id, (local, range))
        });
        Self {
            points: points.collect(),
            id: dev.id,
            live: Mutex::new(Live {
                online: dev.online,
                status: dev.status,
            }),
            support_local: dev.support_local,
        }
    }
}

/// What an entry's entities share.
pub struct Shared {
    hass: Hass,
    api: Arc<Api>,
    alive: Mutex<bool>,
    /// The SDK's `Filter`: the same commands to a device within 10 s are
    /// sent once. Only a command that was sent counts.
    /// Each claim's number, so a failed send only takes back its own.
    last_command: Mutex<HashMap<String, (Value, tokio::time::Instant, u64)>>,
    claims: std::sync::atomic::AtomicU64,
}

impl Shared {
    /// `send_commands`, on its own task as HA's executor job is: a caller
    /// cancelled after the command was claimed doesn't stop it being sent.
    async fn send(self: &Arc<Self>, device: &str, commands: Value) -> Result<(), ServiceError> {
        let shared = self.clone();
        let device = device.to_owned();
        tokio::spawn(async move { shared.send_now(&device, commands).await })
            .await
            .unwrap_or_else(|e| Err(ServiceError::Failed(format!("Tuya command failed: {e}"))))
    }

    async fn send_now(&self, device: &str, commands: Value) -> Result<(), ServiceError> {
        let now = self.hass.clock().instant();
        let claim = self
            .claims
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        {
            // Claimed before it is posted, as `Filter.call` does, so two
            // overlapping calls send it once.
            let mut last = self.last_command.lock();
            if let Some((v, at, _)) = last.get(device)
                && *v == commands
                && now.saturating_duration_since(*at) < Duration::from_secs(10)
            {
                return Ok(());
            }
            last.insert(device.to_owned(), (commands.clone(), now, claim));
        }
        let sent = self
            .api
            .post(
                &format!("/v1.1/m/thing/{device}/commands"),
                json!({"commands": commands}),
            )
            .await;
        if let Err(e) = sent {
            // A command that wasn't sent may be tried again at once.
            let mut last = self.last_command.lock();
            if last.get(device).is_some_and(|(_, _, c)| *c == claim) {
                last.remove(device);
            }
            return Err(ServiceError::Failed(format!("Tuya command failed: {e}")));
        }
        Ok(())
    }
}

/// `ActionDPCodeNotFoundError`, from sorted codes.
fn no_dpcode(expected: &[SmolStr], available: &[SmolStr]) -> ServiceError {
    let (expected, available) = (py_list(expected), py_list(available));
    let mut p = Map::new();
    p.insert("expected".into(), json!(expected));
    p.insert("available".into(), json!(available));
    ServiceError::validation(
        DOMAIN,
        "action_dpcode_not_found",
        Some(p),
        format!(
            "Unable to process action as the device does not provide a corresponding function code (expected one of {expected} in {available})"
        ),
    )
}

/// Python's `str()` of a list of strings.
fn py_list(v: &[SmolStr]) -> String {
    let items: Vec<String> = v.iter().map(|s| py_repr(s)).collect();
    format!("[{}]", items.join(", "))
}

/// Python's `repr()` of a string: single quotes unless it holds one and
/// no double quote; backslashes and control characters escaped.
fn py_repr(s: &str) -> String {
    let q = if s.contains('\'') && !s.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::with_capacity(s.len() + 2);
    out.push(q);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == q => {
                out.push('\\');
                out.push(c);
            }
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                out.push_str(&format!("\\x{:02x}", c as u32))
            }
            c => out.push(c),
        }
    }
    out.push(q);
    out
}

/// A list the SDK goes through as it is. Without it set-up fails, as in HA:
/// taken as empty, it would remove the account's devices.
fn list<'a>(v: &'a Value, what: &str) -> Result<&'a [Value], ApiError> {
    let list = v.as_array().map(Vec::as_slice);
    list.ok_or_else(|| ApiError::Other(format!("Tuya's reply has no list of {what}")))
}

/// A field the SDK can't do without (its `KeyError`).
fn need<'a>(v: &'a Value, key: &str) -> Result<&'a Value, ApiError> {
    v.get(key)
        .ok_or_else(|| ApiError::Other(format!("Tuya's reply has no {key}")))
}

/// An id the SDK can't do without.
fn id_of(v: &Value, key: &str) -> Result<String, ApiError> {
    Some(text(v, key))
        .filter(|id| !id.is_empty())
        .ok_or_else(|| ApiError::Other(format!("Tuya's reply has no {key}")))
}

/// `Manager.update_device_cache` (SDK 0.2.8): every home's devices with
/// their specifications, push format and report types. Also the home ids,
/// for the owner topic.
async fn fetch(api: &Arc<Api>) -> Result<(Vec<String>, Vec<Dev>), ApiError> {
    let homes = api.get("/v1.0/m/life/users/homes", None).await?;
    let home_ids = list(&homes["result"], "homes")?
        .iter()
        .map(|h| need(h, "name").and_then(|_| id_of(h, "ownerId")))
        .collect::<Result<Vec<String>, _>>()?;
    let mut devices: Vec<Dev> = Vec::new();
    for home in &home_ids {
        let r = api
            .get(
                "/v1.0/m/life/ha/home/devices",
                Some(json!({"homeId": home})),
            )
            .await?;
        for item in list(&r["result"], "devices")? {
            let mut d = Dev {
                id: id_of(item, "id")?,
                name: text(item, "name"),
                category: text(item, "category"),
                product_name: text(item, "product_name"),
                product_id: text(item, "product_id"),
                online: item.get("online").and_then(Value::as_bool).unwrap_or(false),
                ..Default::default()
            };
            let status = item.get("status").map(|s| list(s, "values"));
            for st in status.transpose()?.unwrap_or_default() {
                if let (Some(c), Some(v)) =
                    (st.get("code").and_then(Value::as_str), st.get("value"))
                {
                    d.status.set(c.into(), v.clone());
                }
            }
            let spec = api
                .get(&format!("/v1.1/m/life/{}/specifications", d.id), None)
                .await?;
            let functions = list(&spec["result"]["functions"], "functions")?;
            let statuses = list(&spec["result"]["status"], "statuses")?;
            for x in functions.iter().chain(statuses) {
                need(x, "code")?;
            }
            d.function = model::specs(functions);
            d.status_range = model::specs(statuses);
            // `update_device_strategy_info`: local-format pushes unless a
            // data point does not support them. A device may list none and
            // get them all from its quirk.
            let rel = api
                .get(&format!("/v1.0/m/life/devices/{}/status", d.id), None)
                .await?;
            need(&rel["result"], "productKey")?;
            let relations = list(&rel["result"]["dpStatusRelationDTOS"], "data points")?;
            d.support_local = true;
            for x in relations {
                if need(x, "supportLocal")? != &Value::Bool(true) {
                    d.support_local = false;
                    d.local.clear();
                    break;
                }
                for key in [
                    "dpId",
                    "valueConvert",
                    "statusCode",
                    "statusFormat",
                    "valueDesc",
                    "valueType",
                    "enumMappingMap",
                ] {
                    need(x, key)?;
                }
                d.local.extend(Local::parse(x));
            }
            // `update_device_report_type`.
            let types = api
                .get(&format!("/v1.0/m/life/ha/{}/dp-report-types", d.id), None)
                .await?;
            for t in list(&types["result"], "report types")? {
                if let Some(spec) = t
                    .get("dp_code")
                    .and_then(Value::as_str)
                    .and_then(|c| d.status_range.get_mut(c))
                {
                    let kind = t.get("report_type").and_then(Value::as_str);
                    spec.sum = kind == Some("sum");
                }
            }
            d.fix();
            // One that is in two homes is still one device.
            match devices.iter_mut().find(|x| x.id == d.id) {
                Some(same) => *same = d,
                None => devices.push(d),
            }
        }
    }
    Ok((home_ids, devices))
}

/// The devices' and entities' registry rows, as HA's platforms make them:
/// made if missing, changed where HA's values differ. Devices the account
/// no longer has leave the entry (`cleanup_device_registry`).
fn register(
    hass: &Hass,
    registry: &Registry,
    entry_id: &str,
    disable_new: bool,
    found: &mut [(Dev, Vec<Plan>)],
) {
    let writable = registry.read_only().is_none();
    if writable {
        for device in &registry.snapshot().devices {
            let gone = |i: &Value| {
                let id = (i.get(0).and_then(Value::as_str) == Some(DOMAIN)).then(|| i.get(1));
                id.is_some_and(|id| {
                    let id = id.and_then(Value::as_str);
                    !found.iter().any(|(d, _)| Some(d.id.as_str()) == id)
                })
            };
            if device.config_entries.iter().any(|e| e == entry_id)
                && device.identifiers.iter().any(gone)
            {
                registry.remove_device_entry(&device.id, entry_id);
            }
        }
    }
    for (d, plans) in found {
        let supported = !plans.is_empty();
        // Even with a read-only import, only one account may publish a
        // given entity or handle commands for it.
        plans.retain(|plan| {
            registry
                .entity_by_unique_id(plan.row.platform, DOMAIN, &plan.unique_id(d))
                .and_then(|row| EntityId::parse(&row.entity_id).ok())
                .and_then(|id| hass.states().get(&id))
                .is_none_or(|state| state.attributes.contains_key("restored"))
        });
        if !writable {
            continue;
        }
        // As in coordinator.register_device, link every account that
        // listed the device even when another owns all its entities.
        let made_by = model::quirk(&d.product_id).and_then(|q| q.made_by);
        let (manufacturer, model, model_id) = match made_by {
            Some((manufacturer, model, id)) => (manufacturer, model.to_owned(), id),
            None if supported => ("Tuya", d.product_name.clone(), d.product_id.as_str()),
            None => (
                "Tuya",
                format!("{} (unsupported)", d.product_name),
                d.product_id.as_str(),
            ),
        };
        let device = registry.get_or_create_device(DeviceInfo {
            config_entry_id: entry_id.to_owned(),
            identifiers: vec![json!([DOMAIN, d.id])],
            manufacturer: Some(manufacturer.into()),
            model: Some(model),
            model_id: Some(model_id.to_owned()),
            name: Some(d.name.clone()),
            ..Default::default()
        });
        for plan in plans {
            register_entity(hass, registry, (entry_id, &device, disable_new), d, plan);
        }
    }
}

fn register_entity(
    hass: &Hass,
    registry: &Registry,
    (entry_id, device, disable_new): (&str, &ha_registry::Device, bool),
    d: &Dev,
    plan: &mut Plan,
) {
    let platform = plan.row.platform;
    let unique_id = plan.unique_id(d);
    let set_options = |row: &ha_registry::Entity, options: Value| {
        let options = EntityPatch {
            options: Some(options),
            ..Default::default()
        };
        registry.update_entity(&row.entity_id, options);
    };
    let mut options = None;
    plan.body.settle(hass, None);
    let unit = match &plan.body {
        // The sensor component settles the unit, which may first keep the
        // old one in the row's options.
        Body::Sensor(sensor) => {
            let row = registry.entity_by_unique_id(platform, DOMAIN, &unique_id);
            let settled = sensor.units().when_registered(hass, row.as_deref());
            match (&row, settled.options) {
                (Some(row), Some(changed)) => set_options(row, changed),
                (_, first) => options = first,
            }
            settled.unit
        }
        _ => plan.unit(),
    };
    let capabilities = plan.body.capabilities(crate::sensor::system_unit(hass));
    let text = |s: Option<&str>| Some(s.map(str::to_owned));
    let patch = EntityPatch {
        // A fan keeps an empty mapping; the others none.
        capabilities: Some(
            (!capabilities.is_empty() || platform == "fan").then_some(Value::Object(capabilities)),
        ),
        config_entry_id: text(Some(entry_id)),
        device_id: text(Some(&device.id)),
        entity_category: text(plan.row.entity_category()),
        has_entity_name: Some(true),
        object_id_base: Some(plan.name()),
        options,
        original_device_class: text(plan.device_class()),
        original_icon: text(plan.row.get('i')),
        original_name: Some(plan.name()),
        supported_features: Some(i64::from(plan.body.features().unwrap_or(0))),
        translation_key: text(plan.row.translation_key),
        unit_of_measurement: Some(unit),
        pref_disable_new: disable_new,
        ..Default::default()
    };
    let disabled = plan.row.has("x").then(|| "integration".to_owned());
    let mut row = registry.get_or_create_entity(platform, DOMAIN, &unique_id, disabled, patch);
    // Nothing of a device the user disabled runs.
    if device.disabled_by.is_some() && row.disabled_by.is_none() {
        let disabled = EntityPatch {
            disabled_by: Some(Some("device".into())),
            ..Default::default()
        };
        registry.update_entity(&row.entity_id, disabled);
        if let Some(updated) = registry.entity_by_unique_id(platform, DOMAIN, &unique_id) {
            row = updated;
        }
    }
    plan.body.settle(hass, Some(&row));
    // HA only writes the suggested precision of a sensor that runs.
    if let Body::Sensor(sensor) = &plan.body
        && row.disabled_by.is_none()
        && let Some(precision) = sensor.precision()
        && let Some(options) = crate::sensor::with_precision(&row, precision)
    {
        set_options(&row, options);
    }
}

/// Apply one push message (`Manager.on_message`); the device it was for,
/// and the codes it reported (`updated_status_properties`; none for an
/// online or offline change). A rename (`nameUpdate`) is not followed: see
/// the module's notes.
fn on_message<'a>(
    device: impl FnOnce(&str) -> Option<&'a Device>,
    msg: &Value,
) -> Option<(&'a Device, Option<Updated>)> {
    let data = msg.get("data")?;
    match msg.get("protocol").and_then(Value::as_i64) {
        Some(4) => {
            let device = device(data.get("devId")?.as_str()?)?;
            let mut live = device.live.lock();
            let mut updated = Vec::new();
            for item in data.get("status")?.as_array()? {
                let Some(value) = item.get("value") else {
                    continue;
                };
                if !device.support_local {
                    if let Some(code) = item.get("code").and_then(Value::as_str) {
                        live.status.set(code.into(), value.clone());
                        updated.push((code.into(), None));
                    }
                    continue;
                }
                let id = item.get("dpId").and_then(Value::as_i64);
                let Some((local, range)) = id.and_then(|id| device.points.get(&id)) else {
                    continue;
                };
                // The SDK gives up on the message at a value it can't read.
                let value = local.convert(value)?;
                let known = |range: &Range| range.iter().any(|r| value == r.as_str());
                if !range.as_ref().is_none_or(known) {
                    continue;
                }
                live.status.set(local.code.clone(), value);
                let at = item.get("t").and_then(Value::as_i64).filter(|t| *t != 0);
                updated.push((local.code.clone(), at));
            }
            drop(live);
            Some((device, Some(updated)))
        }
        Some(20) => {
            let device = device(data.get("bizData")?.get("devId")?.as_str()?)?;
            let online = match data.get("bizCode")?.as_str()? {
                "online" => true,
                "offline" => false,
                _ => return None,
            };
            device.live.lock().online = online;
            Some((device, None))
        }
        _ => None,
    }
}

/// `coordinator.py`'s check for a login Tuya refuses for good
/// (`ConfigEntryAuthFailed`): no retry will fix it.
fn auth_failed(e: &ApiError) -> bool {
    match e {
        ApiError::Api { code, msg } => code == "1010" || msg.contains("sign invalid"),
        _ => false,
    }
}

/// Set up an entry and keep its devices' states current from the push
/// channel. `store` keeps the refreshed tokens; `endpoint` replaces the
/// entry's API address (tests).
pub async fn run(
    components: Arc<Components>,
    entry: Map<String, Value>,
    store: Option<Arc<ConfigEntries>>,
    endpoint: Option<String>,
    ready: ha_core::SetupGuard,
    status: Status,
) {
    let mut ready = Some(ready);
    let hass = components.hass().clone();
    let data = entry
        .get("data")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let entry_id = entry
        .get("entry_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let endpoint = endpoint.unwrap_or_else(|| text(&Value::Object(data.clone()), "endpoint"));
    let Some(token) = data
        .get("token_info")
        .map(Token::from_value)
        .filter(|t| !t.refresh_token.is_empty())
    else {
        tracing::error!("tuya: the entry has no token");
        status.set(EntryState::SetupError, None);
        return;
    };
    let client = match ha_http::Client::builder(crate::USER_AGENT)
        .credential_header(ha_http::header::HeaderName::from_static("x-token"))
        .build()
    {
        Ok(c) => c,
        Err(e) => {
            tracing::error!("tuya: {e}");
            status.set(EntryState::SetupError, None);
            return;
        }
    };
    let api = Api::new(
        client,
        hass.clock().clone(),
        endpoint,
        token,
        hass.is_shadow(),
    );
    {
        // `TokenListener.update_token`: the entry keeps the new pair.
        let store = store.clone();
        let entry_id = entry_id.clone();
        let data = Mutex::new(data);
        api.on_token(move |t| {
            let mut d = data.lock();
            d.insert("token_info".into(), t.to_value());
            if let Some(store) = &store {
                store.update_data(&entry_id, d.clone());
            }
        });
    }
    let mut tries = 0u32;
    let (home_ids, devices) = loop {
        if tries > 0 {
            status.set(EntryState::SetupInProgress, None);
        }
        match fetch(&api).await {
            Ok(x) => break x,
            Err(e) if auth_failed(&e) => {
                tracing::warn!("tuya: authentication failed during setup, please re-authenticate");
                status.set(
                    EntryState::SetupError,
                    Some("Authentication failed. Please re-authenticate".into()),
                );
                if let Some(store) = &store
                    && !hass.is_shadow()
                {
                    store.reauth.lock().request(entry_id);
                }
                return;
            }
            Err(e) => {
                let why = e.to_string();
                status.set(EntryState::SetupRetry, Some(why.clone()));
                if let Some(r) = ready.take() {
                    r.done();
                }
                let wait = (5u64 << tries.min(7)).min(600);
                tracing::info!(
                    "Config entry for tuya not ready yet: {why}; Retrying in {wait} seconds"
                );
                tries += 1;
                hass.setup_retry_wait(Duration::from_secs(wait)).await;
            }
        }
    };
    // Each device's entities, worked out once.
    let system = crate::sensor::system_unit(&hass);
    let mut found: Vec<(Dev, Vec<Plan>)> = devices
        .into_iter()
        .map(|d| {
            let plans = entity::plans(&d, system);
            if plans.is_empty() {
                let category = &d.category;
                tracing::info!(
                    "Tuya device {} (category {category}) has no entities",
                    d.name
                );
            }
            (d, plans)
        })
        .collect();
    let shared = Arc::new(Shared {
        hass: hass.clone(),
        api: api.clone(),
        alive: Mutex::new(true),
        last_command: Mutex::default(),
        claims: Default::default(),
    });
    let total = found.len();
    let mut devices: HashMap<String, (Arc<Device>, Vec<Arc<Ent>>)> = HashMap::new();
    // In the account's order, for the topics.
    let mut order = Vec::new();
    {
        // One entry at a time, and none removed meanwhile.
        let _one = crate::switchbot_cloud::SETUP.lock();
        let disable_new = entry
            .get("pref_disable_new_entities")
            .and_then(Value::as_bool)
            == Some(true);
        if let Some(registry) = components.registry() {
            register(&hass, registry, &entry_id, disable_new, &mut found);
        }
        let registries = components.registries();
        let names = crate::naming::Names::new(&hass, &registries, DOMAIN);
        let rows: HashMap<(&str, &str), &ha_registry::Entity> = registries
            .entities
            .iter()
            .filter(|e| e.platform == DOMAIN)
            .filter_map(|e| {
                let domain = e.entity_id.split('.').next()?;
                Some(((domain, e.unique_id.as_ref()?.as_str()?), &**e))
            })
            .collect();
        for (d, plans) in found {
            let mut ready = Vec::new();
            let of_device = json!([DOMAIN, d.id]);
            let device_disabled = registries
                .devices
                .iter()
                .any(|r| r.disabled_by.is_some() && r.identifiers.contains(&of_device));
            for mut plan in plans {
                let unique_id = plan.unique_id(&d);
                let row = rows.get(&(plan.row.platform, unique_id.as_str())).copied();
                // A registry that can't be written has no row to say that
                // an entity starts disabled.
                if device_disabled || (row.is_none() && (disable_new || plan.row.has("x"))) {
                    continue;
                }
                let name = plan.name();
                let platform = plan.row.platform;
                let names = names.entity(platform, &unique_id, &d.id, &d.name, name.as_deref());
                let Some(names) = names else {
                    continue;
                };
                plan.body.settle(&hass, row);
                ready.push((plan, names, row));
            }
            if ready.is_empty() {
                continue;
            }
            let device = Arc::new(Device::new(d));
            let ents: Vec<Arc<Ent>> = ready
                .into_iter()
                .map(|(plan, names, row)| {
                    let ent = Ent::new(shared.clone(), device.clone(), plan, names, row);
                    let ent = Arc::new(ent);
                    entity::add(&components, &ent);
                    ent.write();
                    ent
                })
                .collect();
            order.push(device.clone());
            devices.insert(device.id.clone(), (device, ents));
        }
    }
    let entities: usize = devices.values().map(|(_, ents)| ents.len()).sum();
    tracing::info!("tuya: {total} devices, {entities} entities");
    struct Stopped(Arc<Shared>);
    impl Drop for Stopped {
        fn drop(&mut self) {
            *self.0.alive.lock() = false;
        }
    }
    let _stopped = Stopped(shared.clone());
    status.set(EntryState::Loaded, None);
    drop(ready);
    // `refresh_mq`: only devices with an entity are subscribed.
    if order.is_empty() {
        return;
    }
    // `SharingMQ.run`: fetch credentials, connect, renew a minute before
    // they run out; back off on failures.
    let mut backoff = 1u64;
    loop {
        let link = format!(
            "tuya-device-sharing-sdk-python.{}",
            crate::switchbot_cloud::api::uuid4()
        );
        let cfg = match api
            .post("/v1.0/m/life/ha/access/config", json!({"linkId": link}))
            .await
        {
            Ok(c) => c["result"].clone(),
            Err(e) => {
                tracing::error!("tuya: mqtt config failed: {e}; retrying in {backoff} s");
                tokio::time::sleep(Duration::from_secs(backoff)).await;
                backoff = (backoff * 2).min(60);
                continue;
            }
        };
        let expire = cfg
            .get("expireTime")
            .and_then(Value::as_u64)
            .unwrap_or(7200);
        let owner = text(&cfg["topic"]["ownerId"], "sub");
        let dev_topic = text(&cfg["topic"]["devId"], "sub");
        let mut topics: Vec<String> = home_ids
            .iter()
            .map(|h| owner.replace("{ownerId}", h))
            .collect();
        for d in &order {
            let t = dev_topic.replace("{devId}", &d.id);
            topics.push(format!(
                "{t}{}",
                if d.support_local { "/pen" } else { "/sta" }
            ));
        }
        let renew = tokio::time::sleep(Duration::from_secs(expire.saturating_sub(60).max(60)));
        let started = tokio::time::Instant::now();
        let result = mqtt::run(
            &text(&cfg, "url"),
            &text(&cfg, "clientId"),
            &text(&cfg, "username"),
            &text(&cfg, "password"),
            &topics,
            renew,
            |_topic, payload| {
                let Ok(msg) = serde_json::from_slice::<Value>(payload) else {
                    return;
                };
                let device = |id: &str| devices.get(id).map(|(device, _)| &**device);
                let Some((device, updated)) = on_message(device, &msg) else {
                    return;
                };
                for ent in &devices[&device.id].1 {
                    if updated.as_ref().is_none_or(|u| ent.takes(u)) {
                        ent.write();
                    }
                }
            },
        )
        .await;
        match result {
            Ok(()) => backoff = 1,
            Err(e) => {
                tracing::warn!("tuya: mqtt link ended: {e}; reconnecting in {backoff} s");
                if started.elapsed() > Duration::from_secs(300) {
                    backoff = 1;
                }
                tokio::time::sleep(Duration::from_secs(backoff)).await;
                backoff = (backoff * 2).min(60);
            }
        }
    }
}
