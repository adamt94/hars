//! The actions that make and dismiss persistent notifications
//! (`components/persistent_notification`), and `notify`'s for the same
//! (`components/notify`). The notifications are [`Hass::notifications`].

use ha_core::{Hass, Kind, Schema, ServiceCall, SupportsResponse};
use serde_json::Value;

const DOMAIN: &str = "persistent_notification";

fn text<'a>(call: &'a ServiceCall, key: &str) -> Option<&'a str> {
    call.data.get(key).and_then(Value::as_str)
}

/// `async_setup`.
pub fn register(hass: &Hass) {
    let action =
        |domain: &str, name: &str, schema: Option<Schema>, run: fn(&Hass, &ServiceCall)| {
            let hass_ = hass.clone();
            hass.services().register_with_schema(
                domain,
                name,
                schema,
                SupportsResponse::None,
                move |call| {
                    run(&hass_, &call);
                    async { Ok(None) }
                },
            );
        };
    let create = Schema::new()
        .required("message", Kind::String)
        .optional("title", Kind::String)
        .optional("notification_id", Kind::String);
    action(DOMAIN, "create", Some(create), |hass, call| {
        let id = text(call, "notification_id").map(str::to_owned);
        let message = text(call, "message").unwrap_or_default();
        hass.notifications()
            .create(hass, message, text(call, "title"), id);
    });
    let dismiss = Schema::new().required("notification_id", Kind::String);
    action(DOMAIN, "dismiss", Some(dismiss), |hass, call| {
        if let Some(id) = text(call, "notification_id") {
            hass.notifications().dismiss(id);
        }
    });
    action(DOMAIN, "dismiss_all", None, |hass, _| {
        hass.notifications().dismiss_all();
    });
    // `NOTIFY_SERVICE_SCHEMA`.
    let notify = Schema::new()
        .required("message", Kind::String)
        .optional("title", Kind::String)
        .optional("target", Kind::List(Box::new(Kind::String)))
        .optional("data", Kind::Dict);
    action("notify", DOMAIN, Some(notify), |hass, call| {
        let id = call.data.get("data").and_then(|d| d.get("notification_id"));
        let id = match id {
            None | Some(Value::Null) => None,
            Some(Value::String(id)) => Some(id.clone()),
            Some(other) => Some(other.to_string()),
        };
        let message = text(call, "message").unwrap_or_default();
        hass.notifications()
            .create(hass, message, text(call, "title"), id);
    });
}
