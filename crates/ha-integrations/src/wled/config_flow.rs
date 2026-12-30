//! Manual setup from Home Assistant 2026.6.1 wled/config_flow.py.
use crate::flow::{
    Cx, DefaultVal, Field, Flow, Handler, Kind, SOURCE_RECONFIGURE, Step, StepFuture,
};
use serde_json::{Map, Value, json};

pub static HANDLER: Handler = Handler {
    domain: super::DOMAIN,
    class: "WLEDFlowHandler",
    version: 1,
    minor_version: 2,
    steps: &["user", "reconfigure", "init"],
    single_config_entry: false,
    new: || Box::new(Manual(None)),
};
struct Manual(Option<Map<String, Value>>);
pub fn of_entry(source: &str, entry: &Map<String, Value>) -> Box<dyn Flow> {
    if source != SOURCE_RECONFIGURE {
        return Box::new(Options(
            entry
                .get("options")
                .is_some_and(|o| o["keep_master_light"] == true),
        ));
    }
    Box::new(Manual(Some(entry.clone())))
}
struct Options(bool);
impl Flow for Options {
    fn step<'a>(
        &'a mut self,
        _: &'a mut Cx<'_>,
        _: &'a str,
        input: Option<Map<String, Value>>,
    ) -> StepFuture<'a> {
        Box::pin(async move {
            match input {
                Some(data) => Step::CreateEntry {
                    title: String::new(),
                    data,
                    options: None,
                },
                None => Step::Form {
                    step_id: "init".into(),
                    schema: Some(vec![Field {
                        name: "keep_master_light".into(),
                        required: false,
                        kind: Kind::Bool,
                        default: Some(DefaultVal::Bool(self.0)),
                        suggested: None,
                    }]),
                    errors: None,
                    description_placeholders: None,
                },
            }
        })
    }
}
impl Flow for Manual {
    fn step<'a>(
        &'a mut self,
        cx: &'a mut Cx<'_>,
        _: &'a str,
        input: Option<Map<String, Value>>,
    ) -> StepFuture<'a> {
        Box::pin(async move {
            let errors = if let Some(input) = input {
                let host = input
                    .get("host")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                match super::connect(host, None).await {
                    Ok(device) => {
                        cx.set_unique_id(&device.mac);
                        let data = Map::from_iter([("host".into(), json!(device.host))]);
                        if let Some(entry) = &self.0 {
                            if entry
                                .get("unique_id")
                                .and_then(Value::as_str)
                                .and_then(|v| super::mac(v).ok())
                                .as_ref()
                                != Some(&device.mac)
                            {
                                return Step::abort("unique_id_mismatch");
                            }
                        } else if cx
                            .abort_if_unique_id_configured_updating_map(data.clone())
                            .is_some()
                        {
                            return Step::abort("already_configured");
                        }
                        return Step::CreateEntry {
                            title: device.name().into(),
                            data,
                            options: None,
                        };
                    }
                    Err(code) => Some(vec![("base".into(), code.into())]),
                }
            } else {
                None
            };
            Step::Form {
                step_id: "user".into(),
                schema: Some(vec![Field {
                    suggested: self
                        .0
                        .as_ref()
                        .and_then(|e| e.get("data")?.get("host").cloned()),
                    ..Field::required_str("host")
                }]),
                errors: Some(errors.unwrap_or_default()),
                description_placeholders: None,
            }
        })
    }
}
