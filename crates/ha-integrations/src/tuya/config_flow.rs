//! HA 2026.6.1 components/tuya/config_flow.py and tuya_sharing's
//! LoginControl. The scan is checked only when the user submits the form.
//! Unlike HA, transport failures and malformed login replies return a
//! retry form. Never persist incomplete credentials or an HTTP endpoint.
use super::{
    DOMAIN,
    api::{CLIENT_ID, Token, form_encode},
};
use crate::flow::{Cx, DefaultVal, Field, Flow, Handler, Selector, Step, StepFuture};
use ha_http::Method;
use serde_json::{Map, Value, json};
use std::time::Duration;

pub(crate) const HANDLER: Handler = Handler {
    domain: DOMAIN,
    class: "TuyaConfigFlow",
    version: 1,
    minor_version: 1,
    steps: &["user", "scan", "reauth", "reauth_user_code"],
    single_config_entry: false,
    new: || Box::<Login>::default(),
};

#[derive(Default)]
struct Login {
    title: Option<String>,
    code: String,
    qr: String,
}

pub(crate) fn reauth(entry: &Map<String, Value>) -> Box<dyn Flow> {
    Box::new(Login {
        title: Some(
            entry
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .into(),
        ),
        code: entry
            .get("data")
            .and_then(|data| data["user_code"].as_str())
            .unwrap_or_default()
            .into(),
        qr: String::new(),
    })
}

async fn request(cx: &Cx<'_>, code: &str, qr: Option<&str>) -> Option<Value> {
    let base = cx
        .endpoints
        .tuya
        .as_deref()
        .unwrap_or("https://apigw.iotbing.com");
    let path = "/v1.0/m/life/home-assistant/qrcode/tokens";
    let query = format!("clientid={CLIENT_ID}&usercode={}", form_encode(code));
    let (method, url) = match qr {
        None => (
            Method::POST,
            format!("{base}{path}?{query}&schema=haauthorize"),
        ),
        Some(token) => (
            Method::GET,
            format!("{base}{path}/{}?{query}", form_encode(token)),
        ),
    };
    let timeout = Duration::from_secs(60);
    let client = ha_http::Client::builder(crate::USER_AGENT)
        .loopback_only(cx.endpoints.tuya.is_some())
        .build()
        .ok()?
        .with_timeouts(timeout, timeout)
        .with_max_body(64 * 1024);
    let response = client.request(method, &url, &[], None).await.ok()?;
    serde_json::from_slice(&response.body).ok()
}

fn placeholders(error: &Value, default: Value) -> Map<String, Value> {
    Map::from_iter([
        (
            "msg".into(),
            error
                .get("msg")
                .cloned()
                .unwrap_or_else(|| json!("Unknown error")),
        ),
        ("code".into(), error.get("code").cloned().unwrap_or(default)),
    ])
}

impl Login {
    async fn refresh(&mut self, cx: &Cx<'_>) -> Result<(), Value> {
        let reply = request(cx, &self.code, None).await.unwrap_or_default();
        if reply["success"] == true
            && let Some(qr) = reply["result"]["qrcode"].as_str().filter(|q| !q.is_empty())
        {
            self.qr = qr.to_owned();
            return Ok(());
        }
        Err(reply)
    }

    fn scan(&self, error: Option<&Value>) -> Step {
        let qr = Selector::QrCode {
            data: format!("tuyaSmart--qrLogin?token={}", self.qr),
            scale: 5,
            error_correction_level: "quartile",
        };
        Step::Form {
            step_id: "scan".into(),
            schema: Some(vec![Field::optional_selector("QR", qr, None)]),
            errors: error.map(|_| vec![("base".into(), "login_error".into())]),
            description_placeholders: error.map(|e| placeholders(e, json!(0))),
        }
    }

    fn entry(&self, reply: &Value) -> Option<Step> {
        let info = &reply["result"];
        let mut token = Token::from_value(info);
        token.t = reply["t"].as_i64()?;
        let endpoint = info["endpoint"].as_str()?;
        if !endpoint.starts_with("https://")
            || token.refresh_token.is_empty()
            || token.access_token.is_empty()
            || token.uid.is_empty()
            || token.expire_time <= 0
            || token
                .expire_time
                .checked_mul(1000)?
                .checked_add(token.t)
                .is_none()
        {
            return None;
        }
        Some(Step::CreateEntry {
            title: info["username"].as_str()?.to_owned(),
            data: Map::from_iter([
                ("user_code".into(), json!(self.code)),
                ("endpoint".into(), json!(endpoint)),
                ("terminal_id".into(), json!(info["terminal_id"].as_str()?)),
                ("token_info".into(), token.to_value()),
            ]),
            options: None,
        })
    }
}

impl Flow for Login {
    fn step<'a>(
        &'a mut self,
        cx: &'a mut Cx<'_>,
        step_id: &'a str,
        input: Option<Map<String, Value>>,
    ) -> StepFuture<'a> {
        Box::pin(async move {
            let mut result = self.advance(cx, step_id, input).await;
            if let Some(title) = &self.title
                && let Step::Form {
                    description_placeholders,
                    ..
                } = &mut result
            {
                description_placeholders
                    .get_or_insert_with(Map::new)
                    .insert("name".into(), json!(title));
            }
            result
        })
    }
}

impl Login {
    async fn advance(
        &mut self,
        cx: &Cx<'_>,
        step_id: &str,
        input: Option<Map<String, Value>>,
    ) -> Step {
        if step_id == "reauth" && !self.code.is_empty() {
            if self.refresh(cx).await.is_ok() {
                return self.scan(None);
            }
            self.code.clear();
        }
        if step_id == "scan" {
            if input.is_none() {
                return self.scan(None);
            }
            let reply = request(cx, &self.code, Some(&self.qr))
                .await
                .unwrap_or_default();
            if reply["success"] == true
                && let Some(entry) = self.entry(&reply)
            {
                return entry;
            }
            // Keep the previous QR if even the replacement request fails.
            let _ = self.refresh(cx).await;
            return self.scan(Some(&reply));
        }
        let error = if let Some(mut answer) = input {
            if let Some(Value::String(code)) = answer.remove("user_code") {
                self.code = code;
            }
            match self.refresh(cx).await {
                Ok(()) => return self.scan(None),
                Err(e) => Some(e),
            }
        } else {
            None
        };
        let mut field = Field::required_str("user_code");
        field.default = Some(DefaultVal::Str(self.code.clone().into()));
        Step::Form {
            step_id: if self.title.is_some() {
                "reauth_user_code"
            } else {
                "user"
            }
            .into(),
            schema: Some(vec![field]),
            errors: Some(if error.is_some() {
                vec![("base".into(), "login_error".into())]
            } else {
                vec![]
            }),
            description_placeholders: Some(
                error
                    .as_ref()
                    .map(|e| placeholders(e, json!("0")))
                    .unwrap_or_default(),
            ),
        }
    }
}
