use super::{Api, DOMAIN};
use crate::flow::{
    Cx, DefaultVal, Field, Flow, Handler, Kind, SOURCE_USER, Selector, Step, StepFuture,
};
use serde_json::{Map, Value};

pub const HANDLER: Handler = Handler {
    domain: DOMAIN,
    class: "OctopusEnergyUKConfigFlow",
    version: 1,
    minor_version: 1,
    steps: &[SOURCE_USER],
    single_config_entry: false,
    new: || Box::new(Setup),
};
struct Setup;

fn form(error: Option<&'static str>) -> Step {
    Step::form(
        SOURCE_USER,
        vec![
            Field::required_str("account"),
            Field {
                kind: Kind::Selector(Selector::Text { password: true }),
                ..Field::required_str("api_key")
            },
            Field {
                required: false,
                kind: Kind::Bool,
                default: Some(DefaultVal::Bool(false)),
                ..Field::required_str("home_mini")
            },
        ],
        error,
    )
}

impl Flow for Setup {
    fn step<'a>(
        &'a mut self,
        cx: &'a mut Cx<'_>,
        _: &'a str,
        input: Option<Map<String, Value>>,
    ) -> StepFuture<'a> {
        Box::pin(async move {
            let Some(mut data) = input else {
                return form(None);
            };
            let account = data["account"]
                .as_str()
                .unwrap_or_default()
                .trim()
                .to_ascii_uppercase();
            let key = data["api_key"].as_str().unwrap_or_default().trim();
            if account.is_empty() || key.is_empty() {
                return form(Some("invalid_auth"));
            }
            cx.set_unique_id(&account);
            if let Some(abort) = cx.abort_if_unique_id_configured() {
                return abort;
            }
            let Ok(api) = Api::new(&cx.endpoints.octopus, key) else {
                return form(Some("cannot_connect"));
            };
            match api.discover(&account, cx.hass.clock().now()).await {
                Ok((_, meters)) if meters.is_empty() => form(Some("no_meters")),
                Ok(_) => {
                    data.insert("api_key".into(), key.into());
                    data.insert("account".into(), account.into());
                    Step::CreateEntry {
                        title: "Octopus Energy UK".into(),
                        data,
                        options: None,
                    }
                }
                Err(error) => form(Some(error)),
            }
        })
    }
}
