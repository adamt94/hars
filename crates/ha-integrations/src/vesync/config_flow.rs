//! The VeSync config flow (`components/vesync/config_flow.py`): one step
//! asking for the account's email and password, checked by signing in. The
//! account's id is the entry's unique id.

use super::DOMAIN;
use super::api::Api;
use crate::flow::{Cx, Field, Flow, Handler, SOURCE_USER, Step, StepFuture};
use serde_json::{Map, Value};

pub const HANDLER: Handler = Handler {
    domain: DOMAIN,
    class: "VeSyncFlowHandler",
    version: 1,
    minor_version: 3,
    steps: &[SOURCE_USER],
    single_config_entry: false,
    new: || Box::new(VeSyncFlow),
};

/// `DATA_SCHEMA`.
fn schema() -> Vec<Field> {
    vec![
        Field::required_str("username"),
        Field::required_str("password"),
    ]
}

/// The flow keeps nothing between steps.
struct VeSyncFlow;

impl Flow for VeSyncFlow {
    /// `async_step_user`.
    fn step<'a>(
        &'a mut self,
        cx: &'a mut Cx<'_>,
        _step_id: &'a str,
        input: Option<Map<String, Value>>,
    ) -> StepFuture<'a> {
        Box::pin(async move {
            let Some(input) = input else {
                return Step::form(SOURCE_USER, schema(), None);
            };
            let field = |k: &str| input.get(k).and_then(Value::as_str).unwrap_or_default();
            let (username, password) = (field("username"), field("password"));
            let zone = cx.hass.config().time_zone.clone();
            let account = match Api::new(cx.endpoints.vesync.clone(), username, password, &zone) {
                Ok(api) => api.account().await.map_err(|e| e.to_string()),
                Err(e) => Err(e.to_string()),
            };
            match account {
                Ok(account) => {
                    cx.set_unique_id(&account);
                    if let Some(abort) = cx.abort_if_unique_id_configured() {
                        return abort;
                    }
                    Step::CreateEntry {
                        title: username.to_owned(),
                        data: input,
                        options: None,
                    }
                }
                // Whatever went wrong, as HA.
                Err(e) => {
                    tracing::error!("VeSync login failed: {e}");
                    Step::form(SOURCE_USER, schema(), Some("invalid_auth"))
                }
            }
        })
    }
}
