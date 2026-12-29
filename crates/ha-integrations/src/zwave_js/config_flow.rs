//! Manual setup from HA 2026.6.1 components/zwave_js/config_flow.py.
use crate::flow::{Cx, DefaultVal, Field, Flow, Handler, Step, StepFuture};
use serde_json::{Map, Value, json};

pub static HANDLER: Handler = Handler {
    domain: super::DOMAIN,
    class: "ZWaveJSConfigFlow",
    version: 1,
    minor_version: 1,
    steps: &["user", "manual"],
    single_config_entry: false,
    new: || Box::new(Manual),
};
struct Manual;
const DEFAULT: &str = "ws://localhost:3000";
impl Flow for Manual {
    fn step<'a>(
        &'a mut self,
        cx: &'a mut Cx<'_>,
        _: &'a str,
        input: Option<Map<String, Value>>,
    ) -> StepFuture<'a> {
        Box::pin(async move {
            let url = input
                .as_ref()
                .and_then(|data| data.get("url"))
                .and_then(Value::as_str)
                .unwrap_or(DEFAULT);
            let error = if input.is_none() {
                None
            } else if !url.starts_with("ws://") && !url.starts_with("wss://") {
                Some("invalid_ws_url")
            } else if let Ok((_, info)) = super::connect(url).await {
                cx.set_unique_id(&info.home_id.to_string());
                let mut data = Map::from_iter([
                    ("url".into(), json!(url)),
                    ("use_addon".into(), json!(false)),
                    ("integration_created_addon".into(), json!(false)),
                ]);
                if cx
                    .abort_if_unique_id_configured_updating_map(data.clone())
                    .is_some()
                {
                    return Step::abort("already_configured");
                }
                for key in [
                    "usb_path",
                    "socket_path",
                    "s0_legacy_key",
                    "s2_access_control_key",
                    "s2_authenticated_key",
                    "s2_unauthenticated_key",
                    "lr_s2_access_control_key",
                    "lr_s2_authenticated_key",
                ] {
                    data.insert(key.into(), Value::Null);
                }
                return Step::CreateEntry {
                    title: "Z-Wave JS".into(),
                    data,
                    options: None,
                };
            } else {
                Some("cannot_connect")
            };
            Step::Form {
                step_id: "manual".into(),
                schema: Some(vec![Field {
                    default: Some(DefaultVal::Str(url.to_owned().into())),
                    ..Field::required_str("url")
                }]),
                errors: error.map(|error| vec![("base".into(), error.into())]),
                description_placeholders: Some(Map::from_iter([
                    ("example_server_url".into(), json!(DEFAULT)),
                    (
                        "server_instructions".into(),
                        json!(
                            "https://www.home-assistant.io/integrations/zwave_js/#advanced-installation-instructions"
                        ),
                    ),
                ])),
            }
        })
    }
}
