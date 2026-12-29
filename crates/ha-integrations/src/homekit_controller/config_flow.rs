//! Pairing with an accessory from Settings: `HomekitControllerFlowHandler`,
//! checked against `vectors/flow.json`.
//!
//! A pairing nobody gets to use is ended again: Home Assistant forgets the
//! keys when a flow ends between the accessory's last word and the entry,
//! and the accessory then has to be reset.

use super::finder::{Description, Finder};
use super::kinds::kind::NAME;
use super::{DOMAIN, forget};
use crate::flow::{Cx, Field, Flow, Handler, Kind, Step, StepFuture};
use crate::hap;
use crate::hap::client::{Client, Place};
use crate::hap::setup::{self, Refusal};
use crate::hap::verify::Pairing;
use serde_json::{Map, Value, json};
use std::sync::Arc;
use std::time::Duration;

pub(crate) static HANDLER: Handler = Handler {
    domain: DOMAIN,
    class: "HomekitControllerFlowHandler",
    version: 1,
    minor_version: 1,
    steps: &[
        "user",
        "pair",
        "busy_error",
        "max_tries_error",
        "protocol_error",
    ],
    single_config_entry: false,
    new: || Box::new(Choice::default()),
};

/// What an accessory has to be found again.
const FIND: Duration = Duration::from_secs(30);
/// `INSECURE_CODES`, besides those of one digit.
const INSECURE: [&str; 2] = ["12345678", "87654321"];

/// A pairing without an entry yet. It ends with this.
pub(crate) struct Unclaimed(Option<Map<String, Value>>);

impl Unclaimed {
    /// An entry has the keys.
    pub fn claim(mut self) {
        self.0 = None;
    }
}

impl Drop for Unclaimed {
    fn drop(&mut self) {
        if let (Some(data), Ok(runtime)) = (self.0.take(), tokio::runtime::Handle::try_current()) {
            runtime.spawn(async move { forget(&data, "that was being paired").await });
        }
    }
}

#[derive(Default)]
struct Choice {
    finder: Option<Arc<Finder>>,
    offered: Vec<Description>,
    device: Option<Description>,
    /// The accessory waits for its setup code.
    half: Option<setup::Setup>,
}

/// What went wrong with the last code, and what the accessory said of it.
type Wrong = Option<(&'static str, Option<String>)>;

/// `ensure_pin_format`.
fn code(text: &str, any: bool) -> Result<String, &'static str> {
    let text = text.trim();
    let digits: String = text.chars().filter(|c| *c != '-').collect();
    if digits.len() != 8 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err("authentication_error");
    }
    let (a, b, c) = (&digits[..3], &digits[3..5], &digits[5..]);
    let dash = ["", "-"];
    let forms = dash.map(|x| dash.map(|y| format!("{a}{x}{b}{y}{c}")));
    if !forms.as_flattened().iter().any(|form| form == text) {
        return Err("authentication_error");
    }
    let one = digits.bytes().all(|b| b == digits.as_bytes()[0]);
    if !any && (one || INSECURE.contains(&digits.as_str())) {
        return Err("insecure_setup_code");
    }
    Ok(format!("{a}-{b}-{c}"))
}

fn bare(step: &'static str) -> Step {
    Step::Form {
        step_id: step.into(),
        schema: None,
        errors: None,
        description_placeholders: None,
    }
}

fn gone(why: String) -> Step {
    Step::Abort {
        reason: "accessory_disconnected_error".into(),
        description_placeholders: json!({"error": why}).as_object().cloned(),
    }
}

/// The accessory's own name, over its new pairing.
async fn name(data: &Map<String, Value>) -> Result<String, Refusal> {
    let no = |kind, why: String| Refusal { kind, why };
    let pairing = Pairing::parse(data);
    let pairing = pairing.ok_or_else(|| no(setup::Kind::Other, "No keys".into()))?;
    let client = Client::new(pairing, Arc::new(place(data)));
    let all = tokio::select! {
        all = client.accessories() => all,
        () = client.run(&|_| {}) => return Err(no(setup::Kind::Other, String::new())),
    };
    let all = all.map_err(|e| {
        let kind = match e {
            hap::Error::Auth(_) => setup::Kind::Authentication,
            hap::Error::Disconnected(_) => setup::Kind::Disconnected,
            hap::Error::Malformed(_) => setup::Kind::Other,
        };
        no(kind, e.to_string())
    })?;
    let first = all.iter().find(|a| a.aid == 1);
    Ok(first.map(|a| a.info(NAME)).unwrap_or_default())
}

/// Where an entry's data says that its accessory is.
pub(super) fn place(data: &Map<String, Value>) -> Place {
    let host = |v: &Value| v.as_str().map(str::to_owned);
    let hosts = match data.get("AccessoryIPs").and_then(Value::as_array) {
        Some(all) => all.iter().filter_map(host).collect(),
        None => data.get("AccessoryIP").and_then(host).into_iter().collect(),
    };
    let port = data.get("AccessoryPort").and_then(Value::as_u64);
    Place::new(hosts, port.and_then(|p| p.try_into().ok()).unwrap_or(0))
}

/// What an entry's data says of where its accessory is.
pub(super) fn whereabouts(of: &Description) -> [(&'static str, Value); 3] {
    [
        ("AccessoryIP", json!(of.addresses.first())),
        ("AccessoryIPs", json!(of.addresses)),
        ("AccessoryPort", json!(of.port)),
    ]
}

impl Choice {
    async fn user(&mut self, cx: &Cx<'_>) -> Step {
        let finder = self.finder.insert(cx.endpoints.homekit.finder());
        self.offered.clear();
        for found in finder.all().await {
            if found.paired() {
                continue;
            }
            // Of two with one name, the last is offered.
            match self.offered.iter_mut().find(|d| d.name == found.name) {
                Some(known) => *known = found,
                None => self.offered.push(found),
            }
        }
        if self.offered.is_empty() {
            return Step::abort("no_devices");
        }
        let label = |d: &Description| (d.name.clone(), format!("{} ({})", d.name, d.category()));
        let options = self.offered.iter().map(label).collect();
        Step::form(
            "user",
            vec![Field::required("device", Kind::Select(options))],
            None,
        )
    }

    async fn pair(&mut self, cx: &mut Cx<'_>, input: Option<Map<String, Value>>) -> Step {
        let Some(mut device) = self.device.clone() else {
            return Step::abort("accessory_not_found_error");
        };
        let mut wrong: Wrong = None;
        let given = input.as_ref().and_then(|i| {
            let any = i.get("allow_insecure_setup_codes") == Some(&json!(true));
            Some((i.get("pairing_code")?.as_str()?, any))
        });
        if let Some((given, any)) = given
            && self.half.is_some()
        {
            match code(given, any) {
                Err(why) => wrong = Some((why, None)),
                Ok(code) => match self.finish(&device, code).await {
                    Ok((title, data, keys)) => {
                        *cx.pairing = Some(keys);
                        return Step::CreateEntry {
                            title,
                            data,
                            options: None,
                        };
                    }
                    Err(Refusal { kind, why }) => {
                        tracing::warn!("homekit_controller: pairing with {}: {why}", device.name);
                        wrong = Some(match kind {
                            setup::Kind::Authentication => ("authentication_error", None),
                            setup::Kind::MaxPeers => ("max_peers_error", None),
                            setup::Kind::Disconnected => return gone(why),
                            _ => ("pairing_failed", Some(why)),
                        });
                    }
                },
            }
        }
        if self.half.is_none() {
            let finder = self
                .finder
                .get_or_insert_with(|| cx.endpoints.homekit.finder());
            let Some(found) = finder.find(&device.id, FIND).await else {
                return Step::abort("accessory_not_found_error");
            };
            // The form keeps the name that was chosen.
            let auth = found.with_auth();
            device.addresses = found.addresses;
            device.port = found.port;
            let hosts = device.addresses.clone();
            self.device = Some(device.clone());
            match setup::Setup::start(hosts, device.port, auth).await {
                Ok(half) => self.half = Some(half),
                Err(Refusal { kind, why }) => {
                    tracing::warn!("homekit_controller: pairing with {}: {why}", device.name);
                    match kind {
                        setup::Kind::Busy => return bare("busy_error"),
                        setup::Kind::MaxTries => return bare("max_tries_error"),
                        setup::Kind::Cut => return bare("protocol_error"),
                        setup::Kind::Unavailable => return Step::abort("already_paired"),
                        setup::Kind::Disconnected => return gone(why),
                        _ => wrong = Some(("pairing_failed", Some(why))),
                    }
                }
            }
        }
        form(&device, wrong)
    }

    /// Gives the accessory its code. This goes on without the flow: the
    /// accessory may have paired by the time it ends.
    async fn finish(
        &mut self,
        device: &Description,
        code: String,
    ) -> Result<(String, Map<String, Value>, Unclaimed), Refusal> {
        let no = |why: String| Refusal {
            kind: setup::Kind::Other,
            why,
        };
        let half = self.half.take();
        let mut half = half.ok_or_else(|| no("Not started".into()))?;
        let at = whereabouts(device);
        let id = device.id.clone();
        let done = tokio::spawn(async move {
            let mut data = half.finish(&code).await?;
            data.extend(at.map(|(key, value)| (key.to_owned(), value)));
            data.insert("Connection".into(), json!("IP"));
            // Some accessories take one connection at a time.
            drop(half);
            let keys = Unclaimed(Some(data.clone()));
            let signed = data.get("AccessoryPairingID").and_then(Value::as_str);
            if signed.map(str::to_lowercase) != Some(id) {
                return Err(no("It isn't the accessory that it says it is".into()));
            }
            Ok((name(&data).await?, data, keys))
        });
        done.await.unwrap_or_else(|e| Err(no(e.to_string())))
    }
}

/// `_async_step_pair_show_form`.
fn form(device: &Description, wrong: Wrong) -> Step {
    let mut schema = vec![Field::required("pairing_code", Kind::Stripped)];
    let (error, why) = wrong.unzip();
    if error == Some("insecure_setup_code") {
        schema.push(Field {
            required: false,
            ..Field::required("allow_insecure_setup_codes", Kind::Bool)
        });
    }
    let mut placeholders = json!({"name": device.name, "category": device.category()});
    if let Some(why) = why.flatten() {
        placeholders["error"] = json!(why);
    }
    let errors = error.map(|e| ("pairing_code".into(), e.into()));
    Step::Form {
        step_id: "pair".into(),
        schema: Some(schema),
        errors: Some(errors.into_iter().collect()),
        description_placeholders: placeholders.as_object().cloned(),
    }
}

impl Flow for Choice {
    fn step<'a>(
        &'a mut self,
        cx: &'a mut Cx<'_>,
        step_id: &'a str,
        input: Option<Map<String, Value>>,
    ) -> StepFuture<'a> {
        Box::pin(async move {
            match (step_id, input) {
                ("user", Some(input)) => {
                    let chosen = input.get("device").and_then(Value::as_str);
                    let device = self.offered.iter().find(|d| Some(&*d.name) == chosen);
                    let Some(device) = device.cloned() else {
                        return self.user(cx).await;
                    };
                    cx.set_unique_id(&device.id);
                    self.device = Some(device);
                    self.pair(cx, None).await
                }
                ("pair", input) => self.pair(cx, input).await,
                ("busy_error" | "max_tries_error" | "protocol_error", Some(_)) => {
                    self.pair(cx, None).await
                }
                ("busy_error", None) => bare("busy_error"),
                ("max_tries_error", None) => bare("max_tries_error"),
                ("protocol_error", None) => bare("protocol_error"),
                _ => self.user(cx).await,
            }
        })
    }
}
