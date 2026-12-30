//! HA components/siren: feature-gated services and tone selection.
use crate::{light::BoxFuture, switch::select};
use ha_core::{EntityId, EntityTarget, Hass, Kind, Range, Schema, ServiceError, SupportsResponse};
use parking_lot::RwLock;
use serde_json::{Map, Value, json};
use std::sync::Arc;

pub const DOMAIN: &str = "siren";
pub mod feature {
    pub const TURN_ON: u32 = 1;
    pub const TURN_OFF: u32 = 2;
    pub const TONES: u32 = 4;
    pub const VOLUME_SET: u32 = 8;
    pub const DURATION: u32 = 16;
}

pub trait Siren: Send + Sync {
    fn entity_id(&self) -> &EntityId;
    fn available(&self) -> bool;
    fn is_on(&self) -> bool;
    fn supported_features(&self) -> u32;
    fn available_tones(&self) -> Option<&Value>;
    fn turn(&self, on: bool, data: Map<String, Value>) -> BoxFuture<'_>;
}

pub(crate) fn valid_tones(v: &Value) -> bool {
    match v {
        Value::Array(items) => items.iter().all(|v| v.is_string() || v.is_i64()),
        Value::Object(items) => items
            .iter()
            .all(|(k, v)| k.parse::<i64>().is_ok_and(|id| id.to_string() == *k) && v.is_string()),
        _ => false,
    }
}

fn resolve(tones: &Value, tone: &Value) -> Option<Value> {
    match tones {
        Value::Array(items) => items.contains(tone).then(|| tone.clone()),
        Value::Object(items) => {
            if let Some(id) = tone.as_i64() {
                return items.contains_key(&id.to_string()).then(|| json!(id));
            }
            items
                .iter()
                .find(|(_, name)| *name == tone)?
                .0
                .parse::<i64>()
                .ok()
                .map(Value::from)
        }
        _ => None,
    }
}

fn params(s: &dyn Siren, data: &Map<String, Value>) -> Result<Map<String, Value>, ServiceError> {
    let mut out = Map::new();
    for (key, bit) in [
        ("tone", feature::TONES),
        ("duration", feature::DURATION),
        ("volume_level", feature::VOLUME_SET),
    ] {
        if s.supported_features() & bit == 0 {
            continue;
        }
        let Some(raw) = data.get(key) else { continue };
        let value = if key == "tone" {
            let Some(value) = s.available_tones().and_then(|t| resolve(t, raw)) else {
                let tone = raw.as_str().map_or_else(|| raw.to_string(), str::to_owned);
                return Err(ServiceError::Unknown(format!(
                    "Invalid tone specified for entity {}: {tone}, check the available_tones attribute for valid tones to pass in",
                    s.entity_id().as_str()
                )));
            };
            value
        } else {
            raw.clone()
        };
        out.insert(key.into(), value);
    }
    Ok(out)
}

#[derive(Default)]
pub struct Sirens {
    items: RwLock<Vec<Arc<dyn Siren>>>,
}

impl Sirens {
    pub fn add(&self, s: Arc<dyn Siren>) {
        self.items.write().push(s);
    }
    pub fn remove(&self, id: &EntityId) {
        self.items.write().retain(|s| s.entity_id() != id);
    }
    pub fn register_services(
        self: &Arc<Self>,
        hass: &Hass,
        registries: impl Into<ha_registry::Lookup>,
    ) {
        let registries = registries.into();
        for (name, required) in [
            ("turn_on", feature::TURN_ON),
            ("turn_off", feature::TURN_OFF),
            ("toggle", feature::TURN_ON | feature::TURN_OFF),
        ] {
            let mut schema = Schema::entity_service();
            if name == "turn_on" {
                schema = schema
                    .optional(
                        "tone",
                        Kind::AnyOf(vec![Kind::Int(Range::ANY), Kind::String]),
                    )
                    .optional(
                        "duration",
                        Kind::Int(Range {
                            min: Some(0.),
                            max: None,
                        }),
                    )
                    .optional("volume_level", Kind::Float(Range::new(0., 1.)));
            }
            let sirens = self.clone();
            let registries = registries.clone();
            hass.services().register_with_schema(
                DOMAIN,
                name,
                Some(schema),
                SupportsResponse::None,
                move |call| {
                    let sirens = sirens.clone();
                    let registries = registries.clone();
                    async move {
                        let target = call.entity_ids()?;
                        let indirect = registries.get().target_entities(&call.data);
                        let selected = select(
                            &sirens.items.read(),
                            |s| s.entity_id(),
                            |s| s.available(),
                            &target,
                            &indirect,
                        );
                        let mut calls = Vec::new();
                        for s in &selected {
                            if s.supported_features() & required != required {
                                if let EntityTarget::Ids(ids) = &target
                                    && ids.contains(s.entity_id())
                                {
                                    return Err(ServiceError::not_supported(
                                        DOMAIN,
                                        name,
                                        s.entity_id().as_str(),
                                    ));
                                }
                                continue;
                            }
                            let on = name == "turn_on" || (name == "toggle" && !s.is_on());
                            let args = if name == "turn_on" {
                                params(s.as_ref(), &call.data)?
                            } else {
                                Map::new()
                            };
                            calls.push(s.turn(on, args));
                        }
                        for result in crate::light::join_all(calls).await {
                            result?;
                        }
                        Ok(None)
                    }
                },
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        components::Components,
        light::Profiles,
        plugin::{entities::PluginEntityStore, protocol::EntityUpsertParams},
    };
    #[tokio::test]
    async fn siren_plugin_features_and_lifecycle() {
        let hass = Hass::new();
        let registry = ha_registry::Registry::in_memory(&hass, Default::default());
        let components = Components::new(&hass, registry, Profiles::default());
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let store = PluginEntityStore::builtin(
            "fixture",
            &["fixture", "siren"],
            components,
            Arc::new(move |call| {
                tx.send(call).unwrap();
                Box::pin(async { Ok(()) })
            }),
        );
        store.activate_entry("test");
        let mut p = EntityUpsertParams {
            entry_id: "test".into(),
            domain: "siren".into(),
            name: Some("Hall".into()),
            unique_id: "hall".into(),
            available_tones: Some(json!(["Chirp", 2])),
            supported_features: 31,
            ..Default::default()
        };
        let id = store.upsert_entity(p.clone()).unwrap();
        let invoke = |service, data: Value| {
            let mut args = data.as_object().unwrap().clone();
            args.insert("entity_id".into(), json!(id));
            hass.call_service("siren", service, args, None, false, None)
        };
        store
            .publish("test", "hall", "on".into(), Map::new())
            .unwrap();
        store.upsert_entity(p.clone()).unwrap();
        invoke("toggle", json!({})).await.unwrap();
        assert_eq!(rx.try_recv().unwrap().service, "turn_off");
        invoke(
            "turn_on",
            json!({"duration":"8","tone":"Chirp","volume_level":"0.5"}),
        )
        .await
        .unwrap();
        assert_eq!(
            json!(rx.try_recv().unwrap().data),
            json!({"duration":8,"tone":"Chirp","volume_level":0.5})
        );
        p.available_tones = Some(json!({"bad":"Invalid"}));
        assert!(store.upsert_entity(p.clone()).is_err());
        p.supported_features = feature::TURN_OFF;
        store.upsert_entity(p).unwrap();
        assert!(invoke("turn_on", json!({})).await.is_err());
        assert!(invoke("toggle", json!({})).await.is_err());
        store.mark_all_unavailable();
        invoke("turn_off", json!({})).await.unwrap();
        assert!(rx.is_empty());
        store.deactivate_entry("test");
        assert!(hass.states().get(&EntityId::parse(&id).unwrap()).is_none());
    }
}
