//! VeSync's cloud API, as pyvesync 3.4.2 speaks it for the devices here.
//!
//! Where `hars` differs on purpose:
//! - It sends its own User-Agent.
//! - A failure to reach VeSync while signing in is not taken for a wrong
//!   password (the library turns every exception there into a login error).
//! - After a token expires, the request is made again once, with the new
//!   token (the library repeats it with the old one).
//! - Only an answer that names the account or the password counts as a
//!   refused login; any other error while signing in is tried again.
//! - Replies are never logged: they can carry the token.

use ha_http::{Method, header};
use md5::{Digest, Md5};
use serde_json::{Map, Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

const US: &str = "https://smartapi.vesync.com";
const EU: &str = "https://smartapi.vesync.eu";
/// The cloud itself gives up on a device after 7 s.
const TIMEOUT: Duration = Duration::from_secs(15);

const APP_VERSION: &str = "5.6.60";
const CLIENT_VERSION: &str = "VeSync 5.6.60";
const APP_ID: &str = "eldodkfj";
const BRAND: &str = "pyvesync";
/// Signing in always says this; the other requests say where `hars` is.
const LOGIN_TIME_ZONE: &str = "America/New_York";

/// `-11260022`: the account lives in the other region.
const CROSS_REGION: i64 = -11_260_022;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ApiError {
    /// VeSync refused the email and password.
    #[error("VeSync refused the email and password")]
    Auth,
    /// The token is no longer good.
    #[error("VeSync's token expired")]
    Token,
    /// Anything that may pass.
    #[error("VeSync is unavailable: {0}")]
    Unavailable(String),
}

fn failed(code: i64) -> ApiError {
    ApiError::Unavailable(format!("error {code}"))
}

fn unexpected() -> ApiError {
    ApiError::Unavailable("unexpected reply".into())
}

/// What pyvesync's `ErrorCodes` makes of a code, as far as it matters here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Auth,
    Token,
    /// Rate limits and server errors.
    Busy,
    Offline,
    Other,
}

pub(super) fn classify(code: i64) -> Kind {
    match code {
        11 | 4_041_004 => return Kind::Offline,
        77_777_777 | 88_888_888 => return Kind::Busy,
        _ => {}
    }
    match code / 1000 {
        -11_203..=-11_201 => Kind::Auth,
        -11_001 => Kind::Token,
        -16_906 | -11_003 | -11_108..=-11_100 => Kind::Busy,
        -11_300 | -11_301 | -11_302 | -11_005 | -11_307 => Kind::Offline,
        _ => Kind::Other,
    }
}

/// pyvesync's text for each code (`ErrorCodes.errors`), without those whose
/// thousands say the same. `scripts/vectors/vesync.py` writes it.
const ERRORS: &str = include_str!("errors.txt");

/// `ErrorCodes.get_error_info`'s message: the library's text, then VeSync's.
fn describe(code: i64, message: Option<&str>) -> String {
    let text = |code: i64| {
        let mut all = ERRORS.lines().filter_map(|l| l.split_once(' '));
        all.find(|(known, _)| known.parse() == Ok(code))
            .map(|(_, text)| text)
    };
    match (text(code).or_else(|| text(code / 1000 * 1000)), message) {
        (None, _) => "Unknown error".into(),
        (Some(text), None) => text.into(),
        (Some(text), Some(message)) => format!("{text} - {message}"),
    }
}

/// The code of [`error`], 0 if there is none.
pub(super) fn error_code(reply: &Map<String, Value>) -> i64 {
    error(reply).map_or(0, |(code, _)| code)
}

/// `Helpers.parse_error_code`: the reply's own code, else the last one that
/// isn't zero anywhere inside it, and what HA says about it.
pub(super) fn error(reply: &Map<String, Value>) -> Option<(i64, String)> {
    type Found<'a> = Option<(i64, Option<&'a str>)>;
    fn find<'a>(key: &str, map: &'a Map<String, Value>, last: &mut Found<'a>) {
        for (k, v) in map {
            match v {
                Value::Number(n) if k == key => {
                    if let Some(code) = n.as_i64().filter(|n| *n != 0) {
                        let text = |v: Option<&'a Value>| {
                            v.and_then(Value::as_str).filter(|m| !m.is_empty())
                        };
                        let inner = || text(map.get("result").and_then(|r| r.get("msg")));
                        *last = Some((code, text(map.get("msg")).or_else(inner)));
                    }
                }
                Value::Object(inner) => find(key, inner, last),
                Value::Array(list) => list
                    .iter()
                    .filter_map(Value::as_object)
                    .for_each(|inner| find(key, inner, last)),
                _ => {}
            }
        }
    }
    let own = reply.get("code").map(|code| code.as_i64().unwrap_or(-1));
    let mut last = own
        .filter(|code| *code != 0)
        .map(|code| (code, reply.get("msg").and_then(Value::as_str)));
    if last.is_none() {
        for key in ["error", "code", "error_code", "errorCode"] {
            find(key, reply, &mut last);
        }
    }
    last.map(|(code, message)| (code, describe(code, message)))
}

/// What signing in gives.
struct Session {
    token: String,
    account: String,
    country: String,
    eu: bool,
}

/// A device as the list has it.
#[derive(Debug, Clone)]
pub struct Listed {
    pub cid: String,
    pub sub_device: Option<i64>,
    pub name: String,
    pub model: String,
    pub module: String,
}

pub struct Api {
    client: ha_http::Client,
    /// Both regions, as `{base}/us` and `{base}/eu`, instead of VeSync (tests).
    base: Option<String>,
    username: String,
    password: String,
    time_zone: String,
    terminal: String,
    logins: AtomicU32,
    session: tokio::sync::Mutex<Option<Arc<Session>>>,
}

impl Api {
    pub fn new(
        base: Option<String>,
        username: &str,
        password: &str,
        time_zone: &str,
    ) -> Result<Self, ha_http::Error> {
        let client = ha_http::Client::builder(crate::USER_AGENT)
            .build()?
            .with_timeouts(TIMEOUT, TIMEOUT)
            .without_redirects();
        let id: [u8; 16] = rand::random();
        Ok(Self {
            client,
            base,
            username: username.to_owned(),
            password: password.to_owned(),
            time_zone: time_zone.to_owned(),
            terminal: id.iter().fold("2".into(), |s, b| format!("{s}{b:02x}")),
            logins: AtomicU32::new(0),
            session: tokio::sync::Mutex::default(),
        })
    }

    async fn post(
        &self,
        eu: bool,
        path: &str,
        content_type: &str,
        body: &Value,
    ) -> Result<Map<String, Value>, ApiError> {
        let url = match &self.base {
            Some(base) => format!("{base}/{}{path}", if eu { "eu" } else { "us" }),
            None => format!("{}{path}", if eu { EU } else { US }),
        };
        let headers = [(header::CONTENT_TYPE, content_type.to_owned())];
        let reply = self
            .client
            .request(Method::POST, &url, &headers, Some(body.to_string().into()))
            .await
            .map_err(|_| ApiError::Unavailable("can't connect".into()))?;
        if reply.status.as_u16() != 200 {
            let status = reply.status.as_u16();
            return Err(ApiError::Unavailable(format!("HTTP status {status}")));
        }
        let reply: Map<String, Value> =
            serde_json::from_slice(&reply.body).map_err(|_| unexpected())?;
        let code = error_code(&reply);
        match classify(code) {
            Kind::Auth => Err(ApiError::Auth),
            Kind::Token => Err(ApiError::Token),
            Kind::Busy => Err(failed(code)),
            Kind::Offline | Kind::Other => Ok(reply),
        }
    }

    /// `DefaultValues.newTraceId`.
    fn login_trace(&self) -> String {
        let n = self.logins.fetch_add(1, Ordering::Relaxed) + 1;
        let end = self.terminal.len();
        let tail = &self.terminal[end - 5..end - 1];
        format!("APP{tail}{}-{n:05}", now())
    }

    /// Sign in: the password gives a code, and the code a token, from the
    /// region the account lives in. Every account starts in the US one.
    async fn login(&self) -> Result<Session, ApiError> {
        let common = |method: &str, country: &str| {
            json!({
                "method": method,
                "acceptLanguage": "en",
                "accountID": "",
                "clientInfo": BRAND,
                "clientType": "vesyncApp",
                "clientVersion": CLIENT_VERSION,
                "debugMode": false,
                "osInfo": "Android",
                "terminalId": self.terminal,
                "timeZone": LOGIN_TIME_ZONE,
                "token": "",
                "userCountryCode": country,
                "traceId": self.login_trace(),
            })
        };
        let text = |reply: &Map<String, Value>, key: &str| {
            let value = reply.get("result")?.get(key)?.as_str()?;
            Some(value.to_owned())
        };

        let mut body = common("authByPWDOrOTM", "US");
        body["email"] = json!(self.username);
        body["password"] = json!(
            Md5::digest(self.password.as_bytes())
                .iter()
                .fold(String::new(), |s, b| format!("{s}{b:02x}"))
        );
        body["authProtocolType"] = json!("generic");
        body["appID"] = json!(APP_ID);
        body["sourceAppID"] = json!(APP_ID);
        let path = "/globalPlatform/api/accountAuth/v1/authByPWDOrOTM";
        let reply = self.post(false, path, "application/json", &body).await?;
        // `post` has told a refused email or password apart.
        match error_code(&reply) {
            0 => {}
            code => return Err(failed(code)),
        }
        let code = text(&reply, "authorizeCode").ok_or_else(unexpected)?;

        let (mut eu, mut country, mut moved) = (false, "US".to_owned(), None);
        loop {
            let mut body = common("loginByAuthorizeCode4Vesync", &country);
            body["authorizeCode"] = json!(code);
            body["emailSubscriptions"] = json!(false);
            if let Some(token) = &moved {
                body["bizToken"] = json!(token);
                body["regionChange"] = json!("lastRegion");
            }
            let path = "/user/api/accountManage/v1/loginByAuthorizeCode4Vesync";
            let reply = self.post(eu, path, "application/json", &body).await?;
            let field = |key| text(&reply, key).ok_or_else(unexpected);
            match error_code(&reply) {
                0 => {
                    return Ok(Session {
                        token: field("token")?,
                        account: field("accountID")?,
                        country: field("countryCode")?,
                        eu,
                    });
                }
                CROSS_REGION if moved.is_none() => {
                    country = field("countryCode")?;
                    eu = field("currentRegion")?.eq_ignore_ascii_case("EU");
                    moved = Some(field("bizToken")?);
                }
                code => return Err(failed(code)),
            }
        }
    }

    /// The session, signing in if there is none or it is the `stale` one.
    async fn session(&self, stale: Option<&Arc<Session>>) -> Result<Arc<Session>, ApiError> {
        let mut held = self.session.lock().await;
        if let Some(session) = &*held
            && stale.is_none_or(|stale| !Arc::ptr_eq(stale, session))
        {
            return Ok(session.clone());
        }
        *held = None;
        let session = Arc::new(self.login().await.map_err(|e| match e {
            // Signing in has no token to expire: not about the password.
            ApiError::Token => unexpected(),
            e => e,
        })?);
        *held = Some(session.clone());
        Ok(session)
    }

    /// Sign in; the account's id, which is the entry's unique id.
    pub async fn account(&self) -> Result<String, ApiError> {
        Ok(self.session(None).await?.account.clone())
    }

    /// A request that needs a token, made again with a new one if VeSync
    /// says it expired.
    async fn signed_in(
        &self,
        path: &str,
        content_type: &str,
        method: &str,
        extra: Value,
    ) -> Result<Map<String, Value>, ApiError> {
        let mut session = self.session(None).await?;
        let mut renewed = false;
        loop {
            let mut body = json!({
                "method": method,
                "acceptLanguage": "en",
                "accountID": session.account,
                "appVersion": APP_VERSION,
                "phoneBrand": BRAND,
                "phoneOS": "Android",
                "timeZone": self.time_zone,
                "token": session.token,
                "traceId": now().to_string(),
            });
            if let (Value::Object(body), Value::Object(extra)) = (&mut body, &extra) {
                body.extend(extra.clone());
                // Every request but the list says these too.
                if method != "devices" {
                    body.insert("debugMode".into(), json!(false));
                    body.insert("userCountryCode".into(), json!(session.country));
                }
            }
            match self.post(session.eu, path, content_type, &body).await {
                Err(ApiError::Token) if !renewed => {
                    session = self.session(Some(&session)).await?;
                    renewed = true;
                }
                Err(ApiError::Token) => return Err(unexpected()),
                done => return done,
            }
        }
    }

    pub async fn devices(&self) -> Result<Vec<Listed>, ApiError> {
        let reply = self
            .signed_in(
                "/cloud/v1/deviceManaged/devices",
                BYPASS_CONTENT,
                "devices",
                json!({"pageNo": 1, "pageSize": 100}),
            )
            .await?;
        let list = reply
            .get("result")
            .and_then(|r| r.get("list"))
            .and_then(Value::as_array)
            .filter(|_| error_code(&reply) == 0)
            .ok_or_else(unexpected)?;
        let listed = |d: &Value| {
            let text = |key: &str| d.get(key).and_then(Value::as_str).map(str::to_owned);
            Some(Listed {
                cid: text("cid")
                    .or_else(|| text("uuid"))
                    .or_else(|| text("macID"))?,
                sub_device: d.get("subDeviceNo").and_then(Value::as_i64),
                name: text("deviceName")?,
                model: text("deviceType")?,
                module: text("configModule")?,
            })
        };
        Ok(list.iter().filter_map(listed).collect())
    }

    /// Ask a device something, or tell it something.
    pub async fn bypass(
        &self,
        device: &Listed,
        method: &str,
        data: Value,
    ) -> Result<Map<String, Value>, ApiError> {
        self.signed_in(
            "/cloud/v2/deviceManaged/bypassV2",
            BYPASS_CONTENT,
            "bypassV2",
            json!({
                "cid": device.cid,
                "deviceId": device.cid,
                "configModule": device.module,
                "configModel": device.module,
                "payload": {"data": data, "method": method, "source": "APP"},
            }),
        )
        .await
    }

    /// The firmware version of each of `cids` that VeSync knows it for.
    pub async fn firmware(&self, cids: &[&str]) -> Result<Vec<(String, String)>, ApiError> {
        let reply = self
            .signed_in(
                "/cloud/v2/deviceManaged/getFirmwareUpdateInfoList",
                "application/json",
                "getFirmwareUpdateInfoList",
                json!({"cidList": cids}),
            )
            .await?;
        let list = reply
            .get("result")
            .and_then(|r| r.get("cidFwInfoList"))
            .and_then(Value::as_array)
            .ok_or_else(unexpected)?;
        let version = |item: &Value| {
            let infos = item.get("firmUpdateInfos")?.as_array()?;
            // The main one, else the last.
            let info = infos
                .iter()
                .find(|i| i["isMainFw"] == true)
                .or_else(|| infos.last())?;
            let text = |v: &Value| v.as_str().map(str::to_owned);
            Some((text(&item["deviceCid"])?, text(&info["currentVersion"])?))
        };
        Ok(list.iter().filter_map(version).collect())
    }
}

const BYPASS_CONTENT: &str = "application/json; charset=UTF-8";

fn now() -> i64 {
    jiff::Timestamp::now().as_second()
}
