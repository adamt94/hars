//! `components/bthome/config_flow.py`: pick a device that is heard, and give
//! its key if it encrypts. HA has heard every device there is by the time
//! the form is opened; `hars` listens for a while first, unless it has been
//! ([`Bluetooth::look`](crate::bluetooth::Bluetooth::look)). A device that
//! only advertises when used, as a button does, must be used meanwhile.

use super::DOMAIN;
use super::parser::{Parser, parse_key};
use crate::bluetooth::{Info, address_text, parse_address};
use crate::flow::{Cx, Field, Flow, Handler, Kind, Step, StepFuture};
use serde_json::{Map, Value, json};
use std::sync::Arc;

pub(crate) const HANDLER: Handler = Handler {
    domain: DOMAIN,
    class: "BTHomeConfigFlow",
    version: 1,
    minor_version: 1,
    steps: &["user", "get_encryption_key", "reauth"],
    single_config_entry: false,
    new: || Box::<Add>::default(),
};

#[derive(Default)]
struct Add {
    /// The devices to choose from, with their titles.
    found: Vec<(Arc<Info>, String)>,
    chosen: Option<(Arc<Info>, String)>,
    /// The entry's unique id, for one that needs another key.
    reauth: Option<String>,
}

/// The reauthentication of an entry.
pub(crate) fn reauth(entry: &Map<String, Value>) -> Box<dyn Flow> {
    let text = |key: &str| entry.get(key).and_then(Value::as_str).unwrap_or_default();
    Box::new(Add {
        reauth: Some(text("unique_id").to_owned()),
        ..Add::default()
    })
}

/// A device as `supported` sees it, with what `key` makes of it.
fn read(info: &Arc<Info>, key: Option<&[u8; 16]>) -> Parser {
    let mut parser = Parser::new(key);
    parser.update(info);
    parser
}

impl Add {
    fn ask(&self, error: Option<&'static str>) -> Step {
        let name = self.chosen.as_ref().map(|(_, title)| json!(title));
        Step::Form {
            step_id: "get_encryption_key".into(),
            schema: Some(vec![Field::required("bindkey", Kind::Stripped)]),
            errors: error.map(|e| vec![("bindkey".into(), e.into())]),
            description_placeholders: name.map(|name| Map::from_iter([("name".to_owned(), name)])),
        }
    }

    fn done(&self, data: Map<String, Value>) -> Step {
        let title = self.chosen.as_ref().map(|(_, title)| title.clone());
        Step::CreateEntry {
            title: title.unwrap_or_default(),
            data,
            options: None,
        }
    }

    async fn user(&mut self, cx: &mut Cx<'_>, input: Option<Map<String, Value>>) -> Step {
        if let Some(input) = input {
            let address = input["address"].as_str().unwrap_or_default();
            cx.set_unique_id(address);
            if let Some(abort) = cx.abort_if_unique_id_configured() {
                return abort;
            }
            let address = parse_address(address);
            let mut found = self.found.iter();
            self.chosen = found.find(|(i, _)| Some(i.address) == address).cloned();
            let Some((info, _)) = &self.chosen else {
                return Step::abort("no_devices_found");
            };
            return match read(info, None).encrypted {
                true => self.ask(None),
                false => self.done(Map::new()),
            };
        }
        let configured = cx.current_unique_ids();
        let heard = cx.components.bluetooth.look().await;
        let found = heard.into_iter().filter_map(|info| {
            if configured
                .iter()
                .any(|id| *id == address_text(info.address))
            {
                return None;
            }
            let title = read(&info, None).device?.name;
            Some((info, title))
        });
        self.found = found.collect();
        if self.found.is_empty() {
            return Step::abort("no_devices_found");
        }
        let titles = self.found.iter();
        let titles = titles.map(|(i, title)| (address_text(i.address).to_string(), title.clone()));
        let choice = Kind::Select(titles.collect());
        Step::Form {
            step_id: "user".into(),
            schema: Some(vec![Field::required("address", choice)]),
            errors: None,
            description_placeholders: None,
        }
    }

    fn key(&self, input: Option<Map<String, Value>>) -> Step {
        let Some(input) = input else {
            return self.ask(None);
        };
        let text = input["bindkey"].as_str().unwrap_or_default();
        if text.chars().count() != 32 {
            return self.ask(Some("expected_32_characters"));
        }
        // HA fails with an unknown error on 32 characters that aren't hex.
        let opens = |key: &[u8; 16]| {
            let chosen = self.chosen.as_ref();
            chosen.is_some_and(|(info, _)| read(info, Some(key)).verified)
        };
        match parse_key(text).filter(opens) {
            Some(_) => self.done(Map::from_iter([("bindkey".to_owned(), json!(text))])),
            None => self.ask(Some("decryption_failed")),
        }
    }
}

impl Flow for Add {
    fn step<'a>(
        &'a mut self,
        cx: &'a mut Cx<'_>,
        step_id: &'a str,
        input: Option<Map<String, Value>>,
    ) -> StepFuture<'a> {
        Box::pin(async move {
            match step_id {
                "get_encryption_key" => self.key(input),
                "reauth" => {
                    let address = self.reauth.as_deref().and_then(parse_address);
                    let last = address.and_then(|a| cx.components.bluetooth.last(a));
                    let Some(info) = last else {
                        return Step::abort("no_devices_found");
                    };
                    let parser = read(&info, None);
                    if !parser.encrypted {
                        return Step::abort("reauth_successful");
                    }
                    let title = parser
                        .device
                        .map_or_else(|| info.name.to_string(), |d| d.name);
                    self.chosen = Some((info, title));
                    self.ask(None)
                }
                _ => self.user(cx, input).await,
            }
        })
    }
}
