//! `homekit.reset_accessory`, `homekit.unpair` and `homekit.reload`.

use super::bridge::Bridge;
use super::{DOMAIN, DomainOf};
use crate::components::Components;
use crate::flow::Manager;
use crate::homekit_controller::Shared;
use ha_core::{
    EntityId, EntityTarget, Kind, Schema, ServiceCall, ServiceError, ServiceResponse,
    SupportsResponse,
};
use ha_registry::format_mac;
use serde_json::Value;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Weak};
use std::time::Duration;

/// `_HOMEKIT_CONFIG_UPDATE_TIME`: how long Apple Home has to see that an
/// accessory is gone.
pub(super) const PAUSE: Duration = Duration::from_secs(10);

/// A bridge that is served.
#[derive(Clone)]
pub(crate) struct Live {
    pub(super) bridge: Arc<Bridge>,
    pub(super) components: Arc<Components>,
    pub(super) domain_of: Arc<DomainOf>,
}

/// Among the running bridges, until it is dropped.
pub(super) struct Listed<'a>(&'a Shared, Arc<Bridge>);

impl<'a> Listed<'a> {
    pub fn new(shared: &'a Shared, live: Live) -> Self {
        let bridge = live.bridge.clone();
        shared.bridges.lock().push(live);
        Self(shared, bridge)
    }
}

impl Drop for Listed<'_> {
    fn drop(&mut self) {
        let mut all = self.0.bridges.lock();
        all.retain(|live| !Arc::ptr_eq(&live.bridge, &self.1));
    }
}

/// Whether the user with this id is an admin; `None` if there is none.
type Admin = Box<dyn Fn(&str) -> Option<bool> + Send + Sync>;
/// Whether Home Assistant's YAML configuration has bridges, or why it can't
/// be read.
type InYaml =
    Box<dyn Fn() -> Pin<Box<dyn Future<Output = Result<bool, String>> + Send>> + Send + Sync>;

/// What `homekit.reload` needs of the rest of hars.
pub struct Reload {
    pub admin: Admin,
    pub in_yaml: InYaml,
    pub flows: Weak<Manager>,
}

impl Live {
    pub fn is_of(&self, entry_id: &str) -> bool {
        self.bridge.entry_id == entry_id
    }

    pub fn resetting(&self) -> Arc<tokio::sync::Mutex<()>> {
        self.bridge.resetting.clone()
    }

    /// `async_reset_accessories`.
    async fn reset(self, ids: Vec<EntityId>) {
        let bridge = &self.bridge;
        let _one = bridge.resetting.lock().await;
        if !bridge.runs() {
            return;
        }
        if bridge.is_alone() {
            // There is no bridge to take it out of.
            return self.renew(ids).await;
        }
        let gone = self
            .change(move |live| {
                let registries = live.components.registries();
                live.bridge.take_out(&ids, &registries)
            })
            .await;
        let Some(gone) = gone.filter(|gone| !gone.is_empty()) else {
            return;
        };
        tokio::time::sleep(if cfg!(test) { PAUSE / 50 } else { PAUSE }).await;
        if bridge.runs() {
            self.change(move |live| {
                let registries = live.components.registries();
                live.bridge.put_back(gone, &registries, &*live.domain_of);
            })
            .await;
        }
    }

    /// `async_reload_accessories`: once a reset has come to its end.
    pub async fn reload(self, id: EntityId) {
        let _one = self.bridge.resetting.lock().await;
        if self.bridge.runs() {
            self.renew(vec![id]).await;
        }
    }

    async fn renew(&self, ids: Vec<EntityId>) {
        self.change(move |live| {
            let registries = live.components.registries();
            for id in &ids {
                live.bridge.renew(id, &registries, &*live.domain_of);
            }
        })
        .await;
    }

    /// Changes what is served, and says so if it did.
    async fn change<T: Send + 'static>(
        &self,
        what: impl FnOnce(&Live) -> T + Send + 'static,
    ) -> Option<T> {
        let live = self.clone();
        let done = tokio::task::spawn_blocking(move || {
            let done = what(&live);
            (done, live.bridge.count())
        });
        let (done, changed) = done.await.ok()?;
        if changed {
            self.bridge.save();
            self.bridge.changed.notify_one();
        }
        Some(done)
    }
}

/// Once, when the first bridge starts.
pub(super) fn register(components: &Components, shared: &Arc<Shared>) {
    let services = components.hass().services();
    if services.has_service(DOMAIN, "unpair") {
        return;
    }
    let of = shared.clone();
    services.register_with_schema(
        DOMAIN,
        "reset_accessory",
        Some(Schema::new().required("entity_id", Kind::EntityIds)),
        SupportsResponse::None,
        move |call| reset(of.clone(), call),
    );
    let (of, registry) = (shared.clone(), components.registry().cloned());
    let ids = Kind::List(Box::new(Kind::StrictStr));
    services.register_with_schema(
        DOMAIN,
        "unpair",
        Some(Schema::new().required("device_id", ids)),
        SupportsResponse::None,
        move |call| {
            let (of, registry) = (of.clone(), registry.clone());
            // All of them, though whoever called is gone meanwhile.
            let work = tokio::spawn(async move {
                let ids = call.data.get("device_id").and_then(Value::as_array);
                for id in ids.into_iter().flatten().filter_map(Value::as_str) {
                    unpair(&of, registry.as_deref(), id).await?;
                }
                Ok(None)
            });
            async move { work.await.unwrap_or(Ok(None)) }
        },
    );
    let of = shared.clone();
    services.register_with_schema(
        DOMAIN,
        "reload",
        Some(Schema::new()),
        SupportsResponse::None,
        move |call| {
            let of = of.clone();
            async move {
                if let Some(how) = of.reload.get() {
                    reload(how, &call).await?;
                }
                Ok(None)
            }
        },
    );
}

async fn reset(
    of: Arc<Shared>,
    call: ServiceCall,
) -> Result<Option<ServiceResponse>, ServiceError> {
    let EntityTarget::Ids(ids) = call.entity_ids()? else {
        // `cv.entity_ids` has no word for all of them.
        return Err(ServiceError::Invalid(
            "Entity ID all is an invalid entity ID for dictionary value @ data['entity_id']".into(),
        ));
    };
    let all = of.bridges.lock().clone();
    if all.is_empty() {
        tracing::warn!(
            "HomeKit is not running. Either it is waiting to be started or has been stopped"
        );
    }
    // To its end, though whoever called is gone meanwhile: what was taken
    // out has to come back.
    let work = tokio::spawn(async move {
        for live in all {
            live.reset(ids.clone()).await;
        }
    });
    let _ = work.await;
    Ok(None)
}

/// The bridge that is this device is paired with nobody any more.
async fn unpair(
    of: &Shared,
    registry: Option<&ha_registry::Registry>,
    id: &str,
) -> Result<(), ServiceError> {
    let devices = registry.map(|r| r.snapshot());
    let device = devices
        .as_ref()
        .and_then(|r| r.devices.iter().find(|d| d.id == id));
    let Some(device) = device else {
        let why = format!("No device found for device id: {id}");
        return Err(ServiceError::Failed(why));
    };
    let is = |live: &&Live| {
        let mac = format_mac(&live.bridge.host.lock().mac);
        let mut all = device.connections.iter();
        all.any(|c| c[0] == "mac" && c[1] == mac.as_str())
    };
    let all: Vec<_> = of.bridges.lock().iter().filter(is).cloned().collect();
    if all.is_empty() {
        let why = format!("No homekit accessory found for device id: {id}");
        return Err(ServiceError::Failed(why));
    }
    for live in all {
        if !live.bridge.unpair().await {
            let why = "The bridge's file could not be written, so it is still paired";
            return Err(ServiceError::Failed(why.into()));
        }
    }
    Ok(())
}

/// `_handle_homekit_reload`: an admin's.
async fn reload(how: &Reload, call: &ServiceCall) -> Result<(), ServiceError> {
    if let Some(user) = &call.context.user_id {
        match (how.admin)(user) {
            Some(true) => {}
            Some(false) => return Err(ServiceError::Failed("Unauthorized".into())),
            None => return Err(ServiceError::Failed("UnknownUser".into())),
        }
    }
    if !(how.in_yaml)().await.map_err(ServiceError::Failed)? {
        return Ok(());
    }
    let Some(flows) = how.flows.upgrade() else {
        return Ok(());
    };
    tracing::warn!(
        "homekit.reload: the bridges start anew as they were. hars doesn't read 'homekit' in \
         configuration.yaml"
    );
    // To its end, though whoever called is gone meanwhile: what was stopped
    // has to start again.
    let work = tokio::spawn(async move {
        let all = flows.entries_of(DOMAIN);
        futures_util::future::join_all(all.iter().map(|id| flows.reload(id))).await;
    });
    let _ = work.await;
    Ok(())
}
