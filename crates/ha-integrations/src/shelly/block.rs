//! Gen1 block descriptions and HTTP operations from aioshelly 13.26.1
//! `block_device/device.py`, used by HA `components/shelly`. Description rows
//! are untrusted on both transports. Build a complete replacement before
//! exposing any of it, with limits on fan-out and retained names.

use super::rpc::{DEVICE_IO_TIMEOUT, RpcError};
use base64::Engine as _;
use ha_http::header;
use serde_json::Value;
use smol_str::SmolStr;
use std::net::{Ipv4Addr, SocketAddrV4};

pub struct Block {
    pub description: SmolStr,
    pub sensors: Vec<(SmolStr, u64)>,
}

fn invalid() -> RpcError {
    RpcError::Connect("invalid Shelly block response".into())
}

fn name(row: &Value) -> Result<SmolStr, RpcError> {
    row["D"]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 128)
        .map(SmolStr::new)
        .ok_or_else(invalid)
}

/// BlockDevice._update_d and Block.__init__. HA uses ConnectionOptions'
/// default Celsius when a block exposes both temperatures.
pub fn blocks(data: &Value) -> Result<Vec<Block>, RpcError> {
    let rows = data["blk"].as_array().ok_or_else(invalid)?;
    let sensors = data["sen"].as_array().ok_or_else(invalid)?;
    if rows.len() > 64 || sensors.len() > 512 {
        return Err(RpcError::StatusLimit);
    }
    let mut result = Vec::with_capacity(rows.len());
    let mut ids = Vec::with_capacity(rows.len());
    for row in rows {
        let id = row["I"].as_u64().ok_or_else(invalid)?;
        let description = name(row)?;
        if ids.contains(&id) || result.iter().any(|b: &Block| b.description == description) {
            return Err(invalid());
        }
        ids.push(id);
        result.push(Block {
            description,
            sensors: Vec::new(),
        });
    }
    let mut remaining = 1024usize;
    for sensor in sensors {
        let id = sensor["I"].as_u64().ok_or_else(invalid)?;
        let key = name(sensor)?;
        let link = &sensor["L"];
        let links = link
            .as_array()
            .map_or(std::slice::from_ref(link), Vec::as_slice);
        remaining = remaining
            .checked_sub(links.len())
            .ok_or(RpcError::StatusLimit)?;
        for link in links {
            let target = link.as_u64().ok_or_else(invalid)?;
            let Some(index) = ids.iter().position(|i| *i == target) else {
                continue;
            };
            let entries = &mut result[index].sensors;
            if let Some((_, old)) = entries.iter_mut().find(|(k, _)| *k == key) {
                if *old == id {
                    continue;
                }
                if sensor["T"] != "T" {
                    return Err(invalid());
                }
                if sensor["U"].as_str().ok_or_else(invalid)? == "C" {
                    *old = id;
                }
            } else {
                entries.push((key.clone(), id));
            }
        }
    }
    Ok(result)
}

#[derive(Debug, PartialEq)]
pub enum DescriptionSource {
    Http,
    Coiot,
}

/// aioshelly.const.DEVICES and BlockDevice._update_cit_d. Firmware before
/// CoIoT v2 cannot be used. Firmware before 1.10 needs a UDP cit/d request.
pub fn description_source(model: &str, firmware: &str) -> Option<DescriptionSource> {
    let min = match model {
        "SHSW-44" | "SHSEN-1" => return None,
        "SHCB-1" | "SHDM-1" | "SHDM-2" | "SHBDUO-1" | "SHRGBW2" | "SHVIN-1" => 20210710,
        _ => 20201124,
    };
    let prefix = firmware.get(..8)?;
    if !prefix.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let date = prefix.parse::<u32>().ok()?;
    (date >= min).then_some(if date >= 20210302 {
        DescriptionSource::Http
    } else {
        DescriptionSource::Coiot
    })
}

/// A resolved device after the unauthenticated /shelly identity check.
/// Never derive the HTTP destination from a multicast packet.
pub struct Device {
    address: SocketAddrV4,
    headers: Vec<(header::HeaderName, String)>,
}

impl Device {
    pub fn new(ip: Ipv4Addr, credentials: Option<(&str, &str)>) -> Result<Self, RpcError> {
        let mut headers = Vec::new();
        if let Some((user, password)) = credentials {
            // aiohttp.BasicAuth defaults to Latin-1.
            if user.contains(':') {
                return Err(RpcError::InvalidAuth);
            }
            let bytes = user
                .chars()
                .chain([':'])
                .chain(password.chars())
                .map(u8::try_from)
                .collect::<Result<Vec<_>, _>>()
                .map_err(|_| RpcError::InvalidAuth)?;
            let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
            headers.push((header::AUTHORIZATION, format!("Basic {encoded}")));
        }
        Ok(Self {
            address: SocketAddrV4::new(ip, super::DEFAULT_PORT),
            headers,
        })
    }

    async fn get(&self, path: &str) -> Result<Value, RpcError> {
        let url = format!("http://{}/{path}", self.address);
        let client = ha_http::Client::new(crate::USER_AGENT)
            .map_err(|e| RpcError::Connect(e.to_string()))?
            .with_timeouts(DEVICE_IO_TIMEOUT, DEVICE_IO_TIMEOUT)
            .with_max_body(super::rpc::MAX_STATUS_BYTES);
        // BlockDevice.http_request retries connection failures once. A
        // truncated body after headers must never replay a command.
        let send = || client.request_with_status(ha_http::Method::GET, &url, &self.headers, None);
        let response = match send().await {
            Err((None, ha_http::Error::Request(_) | ha_http::Error::Timeout(_))) => send().await,
            result => result,
        }
        .map_err(|(status, _)| match status {
            Some(ha_http::StatusCode::UNAUTHORIZED) => RpcError::InvalidAuth,
            _ => RpcError::Connect("Shelly HTTP request failed".into()),
        })?;
        if response.status == ha_http::StatusCode::UNAUTHORIZED {
            return Err(RpcError::InvalidAuth);
        }
        if !response.status.is_success() {
            return Err(RpcError::Connect(format!("HTTP {}", response.status)));
        }
        let data: Value = serde_json::from_slice(&response.body).map_err(|_| invalid())?;
        super::rpc::validate_status_bounds(data.as_object().ok_or_else(invalid)?)?;
        Ok(data)
    }

    pub async fn settings(&self) -> Result<Value, RpcError> {
        self.get("settings").await
    }
    pub async fn status(&self) -> Result<Value, RpcError> {
        self.get("status").await
    }
    pub async fn description(&self) -> Result<Vec<Block>, RpcError> {
        blocks(&self.get("cit/d").await?)
    }
    pub async fn reboot(&self) -> Result<(), RpcError> {
        self.get("reboot").await.map(|_| ())
    }

    /// BlockRelaySwitch uses the returned ison until the next push.
    pub async fn relay(&self, channel: u8, on: bool) -> Result<bool, RpcError> {
        let turn = if on { "on" } else { "off" };
        self.get(&format!("relay/{channel}?turn={turn}")).await?["ison"]
            .as_bool()
            .ok_or_else(invalid)
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
impl Device {
    pub(super) fn loopback(port: u16) -> Self {
        let mut dev = Self::new(Ipv4Addr::LOCALHOST, None).unwrap();
        dev.address.set_port(port);
        dev
    }
}
