//! Manual setup from HA 2026.6.1 components/matter/config_flow.py.
use crate::flow::{Cx, DefaultVal, Field, Flow, Handler, Step, StepFuture};
use serde_json::{Map, Value, json};

pub static HANDLER: Handler = Handler {
    domain: super::DOMAIN,
    class: "MatterConfigFlow",
    version: 1,
    minor_version: 1,
    steps: &["user", "manual"],
    single_config_entry: true,
    new: || Box::new(Manual),
};

struct Manual;
impl Flow for Manual {
    fn step<'a>(
        &'a mut self,
        _: &'a mut Cx<'_>,
        _: &'a str,
        input: Option<Map<String, Value>>,
    ) -> StepFuture<'a> {
        Box::pin(async move {
            let mut url = "ws://localhost:5580/ws".to_owned();
            let mut error = None;
            if let Some(mut data) = input {
                if let Some(Value::String(value)) = data.remove("url") {
                    url = value;
                }
                match super::connect(&url).await {
                    Ok(_) => {
                        data.insert("url".into(), Value::String(url));
                        data.insert("use_addon".into(), json!(false));
                        data.insert("integration_created_addon".into(), json!(false));
                        return Step::CreateEntry {
                            title: "Matter".into(),
                            data,
                            options: None,
                        };
                    }
                    Err(reason) => error = Some(reason),
                }
            }
            Step::form(
                "manual",
                vec![Field {
                    default: Some(DefaultVal::Str(url.into())),
                    ..Field::required_str("url")
                }],
                error,
            )
        })
    }
}
