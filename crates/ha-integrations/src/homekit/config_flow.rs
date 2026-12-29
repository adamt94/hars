//! Adding a bridge in Settings, and its options (`config_flow.py`).
//!
//! Two forms of its options aren't here: hars has no triggers of devices,
//! and no cameras. What an entry has of the former is kept.

use super::{DOMAIN, kinds};
use crate::config_entries::{ConfigEntries, ignored};
use crate::flow::{Cx, DefaultVal, Field, Flow, Handler, Kind, Selector, Step, StepFuture};
use ha_core::py::str_json;
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;
use std::net::{Ipv4Addr, SocketAddr};

pub(crate) static HANDLER: Handler = Handler {
    domain: DOMAIN,
    class: "HomeKitConfigFlow",
    version: 1,
    minor_version: 1,
    steps: &["user", "pairing", "init"],
    single_config_entry: false,
    new: || Box::new(Add::default()),
};

/// `DEFAULT_CONFIG_FLOW_PORT`.
const PORT: u16 = 21064;
/// `SHORT_BRIDGE_NAME`.
const NAME: &str = "HASS Bridge";

/// `SUPPORTED_DOMAINS`, with the names of their integrations.
const DOMAINS: &[(&str, &str)] = &[
    ("alarm_control_panel", "Alarm Control Panel"),
    ("automation", "Automation"),
    ("binary_sensor", "Binary Sensor"),
    ("button", "Button"),
    ("camera", "Camera"),
    ("climate", "Climate"),
    ("cover", "Cover"),
    ("demo", "Demo"),
    ("device_tracker", "Device Tracker"),
    ("fan", "Fan"),
    ("humidifier", "Humidifier"),
    ("input_boolean", "Input Boolean"),
    ("input_button", "Input Button"),
    ("input_select", "Input Select"),
    ("light", "Light"),
    ("lock", "Lock"),
    ("media_player", "Media Player"),
    ("person", "Person"),
    ("remote", "Remote"),
    ("scene", "Scenes"),
    ("script", "Scripts"),
    ("select", "Select"),
    ("sensor", "Sensor"),
    ("switch", "Switch"),
    ("vacuum", "Vacuum"),
    ("lawn_mower", "Lawn Mower"),
    ("water_heater", "Water Heater"),
    ("valve", "Valve"),
];
/// `DEFAULT_DOMAINS`.
const USUAL: [&str; 14] = [
    "alarm_control_panel",
    "climate",
    "camera",
    "cover",
    "humidifier",
    "fan",
    "light",
    "lock",
    "media_player",
    "remote",
    "switch",
    "vacuum",
    "lawn_mower",
    "water_heater",
];

/// Whether a bridge could listen there.
pub(crate) fn is_free(port: u16) -> bool {
    super::take(SocketAddr::from((Ipv4Addr::UNSPECIFIED, port))).is_ok()
}

/// The integration's entries.
fn entries(all: &ConfigEntries) -> Vec<Map<String, Value>> {
    let mut all = all.list().unwrap_or_default();
    all.retain(|e| e.get("domain").is_some_and(|d| d == DOMAIN));
    all
}

/// The texts under `key`.
fn texts(of: &Value, key: &str) -> Vec<String> {
    let all = of[key].as_array().into_iter().flatten();
    all.filter_map(Value::as_str).map(str::to_owned).collect()
}

/// `_make_entity_filter`.
fn filter(domains: &[String], entities: &[String], without: &[String]) -> Value {
    json!({
        "include_domains": domains, "include_entities": entities,
        "exclude_domains": [], "exclude_entities": without,
    })
}

fn form(
    step_id: &'static str,
    schema: Option<Vec<Field>>,
    placeholder: Option<(&str, String)>,
) -> Step {
    let placeholder = placeholder.map(|(key, value)| (key.to_owned(), json!(value)));
    Step::Form {
        step_id: step_id.into(),
        schema,
        errors: None,
        description_placeholders: placeholder.map(|p| Map::from_iter([p])),
    }
}

/// `_async_available_name`.
fn free_name(wanted: &str, taken: &[String]) -> String {
    let mut name = String::with_capacity(wanted.len());
    for c in wanted.chars() {
        match c {
            c if c.is_ascii_alphanumeric() || c == ' ' => name.push(c),
            // As one, however many there are.
            _ if name.ends_with('\0') => {}
            _ => name.push('\0'),
        }
    }
    let name = name.replace('\0', " ");
    let mut free = name.clone();
    while taken.contains(&free) {
        const ENDS: &[u8; 36] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
        let end = || char::from(ENDS[rand::random_range(0..ENDS.len())]);
        free = format!("{name} {}{}", end(), end());
    }
    free
}

/// `HomeKitConfigFlow`.
#[derive(Default)]
struct Add {
    domains: Vec<String>,
    name: String,
}

impl Add {
    fn user(&self, cx: &Cx<'_>) -> Step {
        let none = entries(cx.entries).iter().all(ignored);
        let usual = USUAL.iter().filter(|_| none);
        let usual = usual.map(|d| (*d).to_owned()).collect();
        let domains = Kind::Several(DOMAINS);
        let field = Field::required_with("include_domains", domains, DefaultVal::List(usual));
        form("user", Some(vec![field]), None)
    }

    /// The entry, and one for each that has to be paired by itself
    /// (`_async_add_entries_for_accessory_mode_entities`).
    async fn finish(&self, cx: &mut Cx<'_>) -> Step {
        // Two that end together would choose the same ports.
        cx.alone().await;
        let known = entries(cx.entries);
        let data = known.iter().filter_map(|e| e.get("data"));
        let ports: Vec<u64> = data.filter_map(|d| d["port"].as_u64()).collect();
        let free = |from: u16| {
            let mut all = from..=u16::MAX;
            all.find(|p| !ports.contains(&(*p).into()) && cx.endpoints.homekit.is_free(*p))
        };
        let none = Step::abort("port_name_in_use");
        let Some(port) = free(PORT) else { return none };
        let alone = known.iter().filter_map(|e| {
            let has = |key: &&str| e.get(*key).is_some_and(|of| of.get("mode").is_some());
            let of = &e[["options", "data"].into_iter().find(has)?];
            let first = &of["filter"]["include_entities"][0];
            (of["mode"] == "accessory").then(|| first.as_str().map(str::to_owned))?
        });
        let alone: Vec<String> = alone.collect();
        let mut names = names(&known);
        let mut states = cx.hass.states().all();
        states.retain(|s| {
            self.domains.iter().any(|d| d == s.entity_id.domain())
                && kinds::is_best_alone(s)
                && !alone.iter().any(|id| s.entity_id.as_str() == id)
        });
        states.sort_by(|a, b| a.entity_id.cmp(&b.entity_id));
        let mut last = port;
        let mut also = Vec::new();
        for state in states {
            let Some(port) = last.checked_add(1).and_then(free) else {
                return none;
            };
            last = port;
            let title = state.attributes.get("friendly_name");
            let title = title.filter(|name| crate::flow::py_bool(name));
            let title = title.map_or(state.entity_id.as_str().into(), str_json);
            let name = free_name(&title, &names);
            let data = json!({
                "port": port, "name": name, "mode": "accessory",
                "filter": filter(&[], &[state.entity_id.to_string()], &[]),
            });
            names.push(name);
            let data = data.as_object().cloned().unwrap_or_default();
            also.push(("accessory", format!("{title}:{port}"), data));
        }
        *cx.also = also;
        // `NEVER_BRIDGED_DOMAINS`.
        let mut domains = self.domains.clone();
        domains.retain(|d| d != "camera");
        let data = json!({
            "mode": "bridge", "filter": filter(&domains, &[], &[]),
            "name": self.name, "exclude_accessory_mode": true, "port": port,
        });
        Step::CreateEntry {
            title: format!("{}:{port}", self.name),
            data: data.as_object().cloned().unwrap_or_default(),
            options: None,
        }
    }
}

/// `_async_current_names`.
fn names(known: &[Map<String, Value>]) -> Vec<String> {
    let known = known.iter().filter(|e| !ignored(e));
    let names = known.filter_map(|e| e.get("data")?.get("name")?.as_str());
    names.map(str::to_owned).collect()
}

impl Flow for Add {
    fn step<'a>(
        &'a mut self,
        cx: &'a mut Cx<'_>,
        step_id: &'a str,
        input: Option<Map<String, Value>>,
    ) -> StepFuture<'a> {
        Box::pin(async move {
            match (step_id, input) {
                ("pairing", Some(_)) => return self.finish(cx).await,
                ("pairing", None) => {}
                (_, Some(input)) => {
                    self.domains = texts(&Value::Object(input), "include_domains");
                }
                (_, None) => return self.user(cx),
            }
            self.name = free_name(NAME, &names(&entries(cx.entries)));
            form("pairing", None, Some(("name", self.name.clone())))
        })
    }
}

/// `OptionsFlowHandler`.
struct Options {
    /// They don't come from Home Assistant's YAML.
    managed: bool,
    entry_id: String,
    options: Value,
}

pub(crate) fn options(_: &str, entry: &Map<String, Value>) -> Box<dyn Flow> {
    let entry_id = entry.get("entry_id").and_then(Value::as_str);
    Box::new(Options {
        managed: entry.get("source").is_none_or(|s| s != "import"),
        entry_id: entry_id.unwrap_or_default().to_owned(),
        options: json!({}),
    })
}

impl Options {
    /// The entry's options as they are now: they may have changed since the
    /// flow began.
    fn current(&self, cx: &Cx<'_>) -> Option<Map<String, Value>> {
        let entry = cx.entries.get(&self.entry_id)?;
        let options = entry.get("options").and_then(Value::as_object);
        Some(options.cloned().unwrap_or_default())
    }

    fn init(&mut self, cx: &Cx<'_>) -> Step {
        let Some(options) = self.current(cx) else {
            return Step::Raised;
        };
        self.options = Value::Object(options);
        let filter = &self.options["filter"];
        let mode = self.options["mode"].as_str().unwrap_or("bridge");
        let entities = texts(filter, "include_entities");
        let how = match mode != "accessory" && entities.is_empty() {
            true => "exclude",
            false => "include",
        };
        let mut domains = texts(filter, "include_domains");
        let of = |id: &String| id.split('.').next().unwrap_or_default().to_owned();
        domains.extend(entities.iter().map(of).collect::<BTreeSet<_>>());
        let one = |name, all: [&str; 2], default: &str| {
            let all = all.map(|v| (v.to_owned(), v.to_owned())).into();
            let default = DefaultVal::Str(default.to_owned().into());
            Field::required_with(name, Kind::Select(all), default)
        };
        let schema = vec![
            one("mode", ["bridge", "accessory"], mode),
            one("include_exclude_mode", ["exclude", "include"], how),
            Field::required_with("domains", Kind::Several(DOMAINS), DefaultVal::List(domains)),
        ];
        form("init", Some(schema), None)
    }

    /// The form for the entities of the domains that were chosen.
    fn entities(&self, cx: &Cx<'_>, how: &'static str) -> Step {
        let domains = texts(&self.options, "domains");
        // `_async_get_matching_entities`.
        let all = how != "exclude";
        let registries = cx.components.registries();
        let shown = |id: &str| {
            let row = registries.entities.iter().find(|e| e.entity_id == *id);
            all || row.is_none_or(|e| e.hidden_by.is_none() && e.entity_category.is_none())
        };
        let states = cx.hass.states().all();
        let ids = states.iter().map(|s| &s.entity_id);
        let ids = ids.filter(|id| {
            let chosen = domains.iter().any(|d| d == id.domain());
            chosen && shown(id.as_str())
        });
        let mut include: Vec<String> = ids.map(ToString::to_string).collect();
        include.sort_unstable();
        let filter = &self.options["filter"];
        let mut known = texts(filter, "include_entities");
        if known.is_empty() && !all {
            known = texts(filter, "exclude_entities");
        }
        known.retain(|id| include.contains(id));
        let multiple = how != "accessory";
        let kind = Kind::Selector(Selector::Entities { include, multiple });
        let (field, said) = if multiple {
            let names = DOMAINS
                .iter()
                .filter(|(d, _)| domains.iter().any(|c| c == d));
            let names: Vec<_> = names.map(|(_, name)| *name).collect();
            let mut field = Field::required_with("entities", kind, DefaultVal::List(known));
            field.required = false;
            (field, Some(("domains", names.join(", "))))
        } else {
            let first = known.into_iter().next();
            let first = first.map_or(DefaultVal::Null, |id| DefaultVal::Str(id.into()));
            (Field::required_with("entities", kind, first), None)
        };
        form(how, Some(vec![field]), said)
    }

    fn finish(&mut self, how: &str, input: &Value) -> Step {
        let entities = match &input["entities"] {
            Value::String(one) => vec![one.clone()],
            _ => texts(input, "entities"),
        };
        let mut domains = texts(&self.options, "domains");
        let filter = if how == "exclude" {
            filter(&domains, &[], &entities)
        } else {
            // `split_entity_id`: one by the id of its registry row has no
            // domain.
            if entities.iter().any(|id| !id.contains('.')) {
                return Step::Raised;
            }
            // `_async_build_entities_filter`: a domain is there as a whole
            // unless some of it was chosen.
            let of = |d: &String| entities.iter().any(|id| id.split('.').next() == Some(d));
            domains.retain(|d| !of(d));
            domains.sort_unstable();
            domains.dedup();
            filter(&domains, &entities, &[])
        };
        self.options["filter"] = filter;
        let mut options = self.options.as_object().cloned().unwrap_or_default();
        options.remove("domains");
        options.remove("entities");
        options.remove("include_exclude_mode");
        Step::CreateEntry {
            title: String::new(),
            data: options,
            options: None,
        }
    }
}

impl Flow for Options {
    fn step<'a>(
        &'a mut self,
        cx: &'a mut Cx<'_>,
        step_id: &'a str,
        input: Option<Map<String, Value>>,
    ) -> StepFuture<'a> {
        Box::pin(async move {
            if !self.managed {
                if input.is_none() {
                    return form("yaml", None, None);
                }
                let Some(data) = self.current(cx) else {
                    return Step::Raised;
                };
                return Step::CreateEntry {
                    title: String::new(),
                    data,
                    options: None,
                };
            }
            let how = ["accessory", "include", "exclude"];
            let how = how.into_iter().find(|how| *how == step_id);
            match (how, input) {
                (Some(how), Some(input)) => self.finish(how, &Value::Object(input)),
                (Some(how), None) => self.entities(cx, how),
                (None, None) => self.init(cx),
                (None, Some(input)) => {
                    let input = Value::Object(input);
                    for key in ["mode", "include_exclude_mode", "domains"] {
                        self.options[key] = input[key].clone();
                    }
                    let how = match (&input["mode"], &input["include_exclude_mode"]) {
                        (mode, _) if mode == "accessory" => "accessory",
                        (_, how) if how == "include" => "include",
                        _ => "exclude",
                    };
                    self.entities(cx, how)
                }
            }
        })
    }
}
