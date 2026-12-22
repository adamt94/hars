//! `components/mqtt/trigger.py`. Render the topic (limited) and wanted
//! payload once per attachment. Only the value template runs per message.

use super::{
    Attached, Out, Shared, Sink, Trigger, TriggerKind, TriggerVars, Var, Vars, trigger_var,
};
use ha_core::template::Mode;
use ha_mqtt::Callback;
use std::sync::{Arc, OnceLock};

pub(super) fn attach(
    shared: &Arc<Shared>,
    t: &Trigger,
    vars: &Arc<Vars>,
    sink: Sink,
    out: &mut Vec<Attached>,
) {
    let TriggerKind::Mqtt {
        topic,
        payload,
        value_template,
        qos,
        encoding,
    } = &t.kind
    else {
        return;
    };
    let Some(topics) = shared.mqtt.get().cloned() else {
        return;
    };
    let slot = Arc::new(OnceLock::new());
    out.push(Attached::Mqtt(slot.clone()));
    let weak = Arc::downgrade(&slot);
    let (qos, encoding) = (*qos, *encoding);
    let value_template = value_template.as_ref().map(|v| v.0.clone());
    let trigger = t.clone();
    let listen = move |topic: String, payload: Option<String>| {
        let Some(slot) = weak.upgrade() else { return };
        let callback: Arc<Callback> = Arc::new(move |topic, payload, json, qos| {
            let description = format!("mqtt topic {topic}");
            let mut fields = vec![
                ("topic", Var::str(topic)),
                ("payload", payload),
                ("qos", Var::int(qos.into())),
                ("description", Var::str(&description)),
            ];
            if let Some(json) = json {
                fields.push(("payload_json", json));
            }
            sink(
                TriggerVars {
                    id: trigger.id.clone(),
                    idx: trigger.idx.to_string(),
                    alias: trigger.alias.clone(),
                    platform: Some("mqtt"),
                    description: Some(description),
                    var: Some(trigger_var(&trigger, "mqtt", fields)),
                    extra: None,
                },
                None,
            );
        });
        match topics.listen(topic, qos, encoding, payload, value_template, callback) {
            Ok(subscription) => {
                let _ = slot.set(subscription);
            }
            Err(e) => tracing::error!("Error attaching MQTT trigger: {e}"),
        }
    };
    if topic.is_static() && payload.as_ref().is_none_or(|p| p.is_static()) {
        listen(
            topic.source().to_owned(),
            payload.as_ref().map(|p| p.source().to_owned()),
        );
        return;
    }
    let (topic, payload, home, vars) =
        (topic.clone(), payload.clone(), shared.home(), vars.clone());
    tokio::spawn(async move {
        let result = ha_core::template::run::run(move || {
            let mut out = Out::default();
            let render = |t: &super::config::Tpl, vars: &Vars, mode, out: &mut Out| {
                let r = t.render_vars(Some(&home), vars, mode, false);
                out.note(t, r.log);
                r.result.map(|v| v.as_text().unwrap_or_default().to_owned())
            };
            let wanted = payload
                .map(|p| {
                    let mut values = (*vars).clone();
                    values.entry("value".into()).or_insert_with(Var::none);
                    render(&p, &values, Mode::Lenient, &mut out)
                })
                .transpose();
            let pair =
                wanted.and_then(|w| render(&topic, &vars, Mode::Limited, &mut out).map(|s| (s, w)));
            (pair, out)
        })
        .await;
        if let Some((pair, mut out)) = result {
            out.emit();
            match pair {
                Ok((topic, payload)) => listen(topic, payload),
                Err(e) => tracing::error!("Error attaching MQTT trigger: {e}"),
            }
        }
    });
}
