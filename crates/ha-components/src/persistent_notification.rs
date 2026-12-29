//! The actions that make and dismiss persistent notifications
//! (`components/persistent_notification`), and `notify`'s for the same
//! (`components/notify`). The notifications are [`Hass::notifications`].

use ha_core::{Hass, Kind, Schema, ServiceCall, ServiceError, SupportsResponse};
use serde_json::{Value, json};

const DOMAIN: &str = "persistent_notification";

fn text<'a>(call: &'a ServiceCall, key: &str) -> Option<&'a str> {
    call.data.get(key).and_then(Value::as_str)
}

fn create(hass: &Hass, call: &ServiceCall, id: Option<&Value>) -> Result<(), ServiceError> {
    let message = text(call, "message").unwrap_or_default();
    hass.notifications()
        .create(hass, message, text(call, "title"), id.cloned())
        .map_err(ServiceError::Unknown)
}

/// A text field in `services.yaml`.
fn field(required: bool, example: impl Into<Value>) -> Value {
    let selector = json!({"text": {"multiline": false, "multiple": false}});
    let mut field = json!({"example": example.into(), "selector": selector});
    if required {
        field["required"] = true.into();
    }
    field
}

/// `async_setup`.
pub fn register(hass: &Hass) {
    type Run = fn(&Hass, &ServiceCall) -> Result<(), ServiceError>;
    let action = |domain: &str, name: &str, schema: Schema, fields: fn() -> Value, run: Run| {
        let hass_ = hass.clone();
        hass.services().register_described(
            domain,
            name,
            schema,
            SupportsResponse::None,
            move || json!({"fields": fields()}),
            move |call| {
                let done = run(&hass_, &call);
                async { done.map(|()| None) }
            },
        );
    };
    action(
        DOMAIN,
        "create",
        Schema::new()
            .required("message", Kind::String)
            .optional("title", Kind::String)
            .optional("notification_id", Kind::String),
        || {
            json!({
                "message": field(true, "Please check your configuration.yaml."),
                "title": field(false, "Test notification"),
                "notification_id": field(false, 1234),
            })
        },
        |hass, call| create(hass, call, call.data.get("notification_id")),
    );
    action(
        DOMAIN,
        "dismiss",
        Schema::new().required("notification_id", Kind::String),
        || json!({"notification_id": field(true, 1234)}),
        |hass, call| {
            if let Some(id) = text(call, "notification_id") {
                hass.notifications().dismiss(id);
            }
            Ok(())
        },
    );
    let hass_ = hass.clone();
    hass.services().register_with_schema(
        DOMAIN,
        "dismiss_all",
        None,
        SupportsResponse::None,
        move |_| {
            hass_.notifications().dismiss_all();
            async { Ok(None) }
        },
    );
    // `NOTIFY_SERVICE_SCHEMA`.
    action(
        "notify",
        DOMAIN,
        Schema::new()
            .required("message", Kind::String)
            .optional("title", Kind::String)
            .optional("target", Kind::List(Box::new(Kind::String)))
            .optional("data", Kind::Dict),
        || {
            json!({
                "message": field(true, "The garage door has been open for 10 minutes."),
                "title": field(false, "Your Garage Door Friend"),
                "data": {"example": "platform specific", "selector": {"object": {"multiple": false}}},
            })
        },
        |hass, call| {
            let data = call.data.get("data");
            create(hass, call, data.and_then(|d| d.get("notification_id")))
        },
    );
}
