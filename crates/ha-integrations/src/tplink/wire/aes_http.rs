//! SMART AES over HTTP. The device chooses the session key and IV.
//! Its identity is not authenticated, so only use an explicit device login.
use super::super::smart::{AGAIN, AUTH};
use super::{
    B64, BlockModeDecrypt, BlockModeEncrypt, Credentials, Duration, Engine, Error, Instant,
    KeyIvInit, Pkcs7, http,
};
use rsa::{Pkcs1v15Encrypt, PrivateKey, pkcs8::EncodePublicKey};
use serde_json::{Value, json};
use std::sync::Arc;

pub(crate) fn login_params(account: &Credentials, v2: bool) -> Vec<u8> {
    let hash = |s: &str| {
        let digest = ring::digest::digest(&ring::digest::SHA1_FOR_LEGACY_USE_ONLY, s.as_bytes());
        let hex: String = digest.as_ref().iter().map(|b| format!("{b:02x}")).collect();
        B64.encode(hex)
    };
    let username = hash(&account.username);
    let params = if v2 {
        json!({"password2":hash(&account.password),"username":username})
    } else {
        json!({"password":B64.encode(&account.password),"username":username})
    };
    params.to_string().into_bytes()
}

fn invalid() -> Error {
    Error::Device("Invalid AES response".into())
}
fn auth_error() -> Error {
    Error::Auth("Check the TP-Link ID and password".into())
}
fn check(reply: &Value) -> Result<(), Error> {
    match reply["error_code"].as_i64().ok_or_else(invalid)? {
        0 => Ok(()),
        code if AUTH.contains(&code) => Err(auth_error()),
        code if AGAIN.contains(&code) => Err(Error::Timeout("AES session expired".into())),
        code => Err(Error::Device(format!("AES error {code}"))),
    }
}

struct Active {
    secret: [u8; 32],
    cookie: Option<String>,
    until: Instant,
    url: String,
}

impl Active {
    fn encrypt(&self, text: &[u8]) -> String {
        let (key, iv) = self.secret.split_at(16);
        B64.encode(
            cbc::Encryptor::<aes::Aes128>::new_from_slices(key, iv)
                .expect("16-byte key and IV")
                .encrypt_padded_vec::<Pkcs7>(text),
        )
    }

    fn decrypt(&self, text: &str) -> Result<Vec<u8>, Error> {
        let (key, iv) = self.secret.split_at(16);
        let bytes = B64.decode(text).map_err(|_| invalid())?;
        cbc::Decryptor::<aes::Aes128>::new_from_slices(key, iv)
            .expect("16-byte key and IV")
            .decrypt_padded_vec::<Pkcs7>(&bytes)
            .map_err(|_| invalid())
    }

    async fn send(&self, text: &str) -> Result<Vec<u8>, Error> {
        let body = json!({"method":"securePassthrough","params":{"request":self.encrypt(text.as_bytes())}});
        let (reply, _) = post(&self.url, self.cookie.as_deref(), body).await?;
        let text = reply["result"]["response"].as_str().ok_or_else(invalid)?;
        // Some firmware returns an unencrypted JSON object.
        if text.trim_start().starts_with('{') {
            return Ok(text.as_bytes().to_vec());
        }
        self.decrypt(text)
    }
}

async fn post(
    url: &str,
    cookie: Option<&str>,
    body: Value,
) -> Result<(Value, ha_http::Response), Error> {
    use ha_http::header;
    let mut headers = vec![
        (header::CONTENT_TYPE, "application/json".to_owned()),
        (header::ACCEPT, "application/json".to_owned()),
        (
            header::HeaderName::from_static("requestbyapp"),
            "true".to_owned(),
        ),
    ];
    headers.extend(cookie.map(|s| (header::COOKIE, s.to_owned())));
    let r = http()?
        .request(
            ha_http::Method::POST,
            url,
            &headers,
            Some(body.to_string().into()),
        )
        .await
        .map_err(|e| match e {
            ha_http::Error::Timeout(_) => Error::Timeout("AES request timed out".into()),
            _ => Error::Connection("AES connection failed".into()),
        })?;
    if r.status == 403 {
        return Err(Error::Connection("AES session rejected".into()));
    }
    if r.status != 200 {
        return Err(Error::Device(format!(
            "AES HTTP status {}",
            r.status.as_u16()
        )));
    }
    let reply = serde_json::from_slice(&r.body).map_err(|_| invalid())?;
    check(&reply)?;
    Ok((reply, r))
}

pub(super) struct Transport {
    pub(super) host: String,
    pub(super) auth: Option<Vec<u8>>,
    v2: bool,
    port: u16,
    active: Option<Active>,
    key: Option<Arc<PrivateKey>>,
}
impl Transport {
    pub(super) fn new(host: &str, port: u16, auth: Option<Vec<u8>>, v2: bool) -> Self {
        Self {
            host: host.to_owned(),
            port,
            auth,
            v2,
            active: None,
            key: None,
        }
    }
    pub(super) fn reset(&mut self) {
        self.active = None;
    }
    async fn login(&mut self) -> Result<Active, Error> {
        let blank;
        let login = if let Some(auth) = &self.auth {
            auth
        } else {
            blank = login_params(
                &Credentials {
                    username: String::new(),
                    password: String::new(),
                },
                self.v2,
            );
            &blank
        };
        let params: Value = serde_json::from_slice(login).map_err(|_| auth_error())?;
        if let Some(active) = self.try_login(params).await? {
            return Ok(active);
        }
        // Unbound devices use the public TAPO setup account. Do not
        // replace the entry's login with these temporary parameters.
        let (user, password) = super::SETUP_ACCOUNTS[2];
        let decode =
            |s: &str| String::from_utf8(B64.decode(s).expect("setup account")).expect("ASCII");
        let setup = Credentials {
            username: decode(user),
            password: decode(password),
        };
        let params =
            serde_json::from_slice(&login_params(&setup, self.v2)).map_err(|_| auth_error())?;
        self.try_login(params).await?.ok_or_else(auth_error)
    }

    async fn try_login(&mut self, params: Value) -> Result<Option<Active>, Error> {
        let field = if self.v2 { "password2" } else { "password" };
        if !params["username"].is_string()
            || !params[field].is_string()
            || params.as_object().is_none_or(|o| o.len() != 2)
        {
            return Err(auth_error());
        }
        let host = if self.host.contains(':') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        let url = format!("http://{host}:{}/app", self.port);
        // Legacy devices expect a 1024-bit public key on one base64 line.
        if self.key.is_none() {
            let key = tokio::task::spawn_blocking(|| PrivateKey::new(&mut rand10::rng(), 1024))
                .await
                .map_err(|_| invalid())?
                .map_err(|_| invalid())?;
            self.key = Some(Arc::new(key));
        }
        let key = self.key.as_ref().unwrap().clone();
        let der = key
            .to_public_key()
            .to_public_key_der()
            .map_err(|_| invalid())?;
        let pem = format!(
            "-----BEGIN PUBLIC KEY-----\n{}\n-----END PUBLIC KEY-----\n",
            B64.encode(der.as_bytes())
        );
        let (reply, r) = post(
            &url,
            None,
            json!({"method":"handshake","params":{"key":pem}}),
        )
        .await?;
        let encoded = reply["result"]["key"]
            .as_str()
            .filter(|s| s.len() == 172)
            .ok_or_else(invalid)?;
        let wrapped = B64.decode(encoded).map_err(|_| invalid())?;
        let secret = tokio::task::spawn_blocking(move || {
            key.decrypt_blinded(&mut rand10::rng(), Pkcs1v15Encrypt, &wrapped)
        })
        .await
        .map_err(|_| invalid())?
        .map_err(|_| invalid())?
        .try_into()
        .map_err(|_| invalid())?;
        let mut cookie = None;
        let mut ttl = 86400u64;
        for value in r.headers.get_all(ha_http::header::SET_COOKIE) {
            for part in value.to_str().unwrap_or_default().split(';') {
                match part.trim().split_once('=') {
                    Some(("TP_SESSIONID" | "SESSIONID", id)) => {
                        cookie = Some(format!("TP_SESSIONID={id}"))
                    }
                    Some(("TIMEOUT", s)) => ttl = s.parse().unwrap_or(ttl),
                    _ => {}
                }
            }
        }
        let until = Instant::now() + Duration::from_secs(ttl.saturating_sub(1200).clamp(60, 86400));
        let mut active = Active {
            secret,
            cookie,
            until,
            url,
        };
        let login = json!({"method":"login_device","params":params,"request_time_milis":jiff::Timestamp::now().as_millisecond()});
        let reply: Value = serde_json::from_slice(&active.send(&login.to_string()).await?)
            .map_err(|_| invalid())?;
        if reply["error_code"] == -1501 {
            return Ok(None);
        }
        check(&reply)?;
        let token = reply["result"]["token"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 1024)
            .ok_or_else(invalid)?;
        active.url.push_str("?token=");
        for byte in token.bytes() {
            use std::fmt::Write;
            if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
                active.url.push(byte as char);
            } else {
                let _ = write!(active.url, "%{byte:02X}");
            }
        }
        Ok(Some(active))
    }
    pub(super) async fn exchange(&mut self, text: &str) -> Result<Vec<u8>, Error> {
        let active = match self.active.take() {
            Some(a) if a.until > Instant::now() => a,
            _ => self.login().await?,
        };
        let reply = active.send(text).await?;
        self.active = Some(active);
        Ok(reply)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn busy_or_expired_sessions_back_off() {
        for code in AGAIN {
            let start = Instant::now();
            let error = check(&json!({"error_code":code})).unwrap_err();
            error.backoff().await;
            assert_eq!(start.elapsed(), Duration::from_secs(1));
        }
    }

    #[test]
    fn payload_matches_python_kasa() {
        let v: Value = serde_json::from_str(include_str!("../vectors/crypto.json")).unwrap();
        let active = Active {
            secret: std::array::from_fn(|i| if i < 16 { i as u8 } else { (i + 84) as u8 }),
            cookie: None,
            until: Instant::now(),
            url: String::new(),
        };
        let clear = v["xor"]["text"].as_str().unwrap().as_bytes();
        for case in v["aes"].as_array().unwrap() {
            let payload = case["payload"].as_str().unwrap();
            assert_eq!(active.encrypt(clear), payload);
            assert_eq!(active.decrypt(payload).unwrap(), clear);
        }
        assert!(active.decrypt("bad data").is_err());
    }
}
