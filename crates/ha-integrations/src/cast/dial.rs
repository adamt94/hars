//! `dial.py`: what a device says of itself over HTTP (`eureka_info`), for
//! what mDNS doesn't: an unknown model's kind and maker, which groups are
//! dynamic, and everything about a host the entry names.

use super::models::{Device, GOOGLE, Kind, PORT, UNKNOWN_MAKER, UNKNOWN_MODEL};
use super::status::CastType;
use super::uuid::Uuid;
use ha_http::{Client, Error};
use serde_json::Value;
use std::time::Duration;

/// The ports devices answer on, or a stand-in's (tests, and a debug
/// build's browser run).
#[derive(Debug, Clone, Copy)]
pub struct Ports {
    pub https: u16,
    pub http: u16,
}

impl Default for Ports {
    fn default() -> Self {
        Self {
            https: 8443,
            http: 8008,
        }
    }
}

const INFO: &str = "/setup/eureka_info?params=device_info,name";
const MULTIZONE: &str = "/setup/eureka_info?params=multizone";

pub fn client(stand_ins: bool) -> Result<Client, Error> {
    Client::builder(crate::USER_AGENT)
        .loopback_only(stand_ins)
        .danger_accept_any_certificate()
        .build()
        .map(|c| c.with_max_body(256 * 1024))
}

/// `_get_status`.
async fn get(client: &Client, url: &str, timeout: Duration) -> Result<Value, Error> {
    let client = client.clone().with_timeouts(timeout, timeout);
    let mut response = client.get(url, &[]).await?;
    // A device asked by its host's name refuses that name.
    if response.status == 403 {
        let host = (ha_http::header::HOST, String::new());
        response = client.get(url, &[host]).await?;
    }
    if !response.status.is_success() {
        return Err(Error::Request(format!("status {}", response.status)));
    }
    serde_json::from_slice(&response.body).map_err(|e| Error::Request(e.to_string()))
}

fn host_of(host: &str) -> String {
    match host.contains(':') {
        true => format!("[{host}]"),
        false => host.to_owned(),
    }
}

fn https(host: &str, ports: Ports, path: &str) -> String {
    format!("https://{}:{}{path}", host_of(host), ports.https)
}

/// `get_cast_type`: the kind and maker of an unknown model at `host`.
pub async fn kind(client: &Client, host: &str, ports: Ports) -> Kind {
    match get(client, &https(host, ports, INFO), Duration::from_secs(30)).await {
        Ok(info) => parse_kind(&info),
        Err(e) => {
            tracing::warn!("Failed to determine cast type for host {host} ({e})");
            (CastType::Cast, UNKNOWN_MAKER.to_owned())
        }
    }
}

fn text(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn parse_kind(info: &Value) -> Kind {
    let device = info.get("device_info").unwrap_or(&Value::Null);
    let capable = |what| {
        device
            .get("capabilities")
            .and_then(|c| c.get(what))
            .and_then(Value::as_bool)
    };
    let cast_type = match capable("display_supported") {
        Some(false) => CastType::Audio,
        _ => CastType::Cast,
    };
    let maker = text(device, "manufacturer").unwrap_or_else(|| UNKNOWN_MAKER.to_owned());
    (cast_type, maker)
}

/// `DeviceStatus`: the device, and whether it can be in groups. `None` for
/// one that doesn't give its id.
fn parse_device(info: &Value) -> Option<(Device, bool)> {
    let (inner, multizone) = match info.get("device_info") {
        Some(device) => {
            let multizone = device
                .get("capabilities")
                .and_then(|c| c.get("multizone_supported"))
                .and_then(Value::as_bool);
            (device, multizone.unwrap_or(true))
        }
        None => (&Value::Null, false),
    };
    let name = text(inner, "name")
        .or_else(|| text(info, "name"))
        .unwrap_or_else(|| "Unknown Chromecast".into());
    let id = if inner.is_null() { info } else { inner };
    let uuid = Uuid::parse(id.get("ssdp_udn").and_then(Value::as_str)?)?;
    let device = Device {
        uuid,
        name: Some(name),
        model: text(inner, "model_name").unwrap_or_else(|| UNKNOWN_MODEL.into()),
        kind: Some(parse_kind(info)),
    };
    Some((device, multizone))
}

/// `MultizoneInfo`: a group a device is in. `leader`: the host that leads
/// it, with the group's port if that is the device itself.
#[derive(Debug, PartialEq, Eq)]
pub struct Group {
    pub name: String,
    pub uuid: Option<Uuid>,
    pub leader: Option<(String, Option<u16>)>,
}

/// `MultizoneStatus`: the dynamic groups and the others.
fn parse_groups(host: &str, info: &Value) -> (Vec<Group>, Vec<Group>) {
    let read = |key| {
        let groups = info
            .get("multizone")
            .and_then(|m| m.get(key))
            .and_then(Value::as_array);
        let read = |group: &Value| {
            let elected = group.get("elected_leader").and_then(Value::as_str);
            let port = group
                .get("cast_port")
                .and_then(Value::as_u64)
                .and_then(|p| u16::try_from(p).ok());
            let leader = match (elected, port) {
                (Some("self"), Some(port)) => Some((host.to_owned(), Some(port))),
                (Some(other), _) => other
                    .rsplit_once(':')
                    .map(|(leader, _)| (leader.to_owned(), None)),
                (None, _) => None,
            };
            Group {
                name: text(group, "name").unwrap_or_else(|| "Unknown group name".into()),
                uuid: group
                    .get("uuid")
                    .and_then(Value::as_str)
                    .and_then(Uuid::parse),
                leader,
            }
        };
        groups.into_iter().flatten().map(read).collect()
    };
    (read("dynamic_groups"), read("groups"))
}

/// Whether the group led at `host` is a dynamic one (made for a while, by
/// playing to several devices at once), which gets no entity.
pub async fn is_dynamic(client: &Client, host: &str, ports: Ports, group: Uuid) -> bool {
    match get(
        client,
        &https(host, ports, MULTIZONE),
        Duration::from_secs(30),
    )
    .await
    {
        Ok(info) => parse_groups(host, &info)
            .0
            .iter()
            .any(|g| g.uuid == Some(group)),
        Err(e) => {
            tracing::debug!("Failed to get multizone status for {host}: {e}");
            false
        }
    }
}

/// What a host the entry names says is there.
#[derive(Debug, Default)]
pub struct Host {
    /// The device and the groups it leads, with their ports.
    pub devices: Vec<(Device, u16)>,
    /// Other hosts that lead a group it is in.
    pub leaders: Vec<String>,
}

/// `HostBrowser._poll_hosts` for one host: `Err` when it doesn't answer.
pub async fn host(client: &Client, host: &str, ports: Ports) -> Result<Host, Error> {
    let timeout = Duration::from_secs(15);
    let info = match get(client, &https(host, ports, INFO), timeout).await {
        Ok(info) => info,
        Err(_) => {
            let url = format!("http://{}:{}{INFO}", host_of(host), ports.http);
            get(client, &url, timeout).await?
        }
    };
    let mut found = Host::default();
    let Some((device, multizone)) = parse_device(&info) else {
        tracing::debug!("host {host} does not report UUID");
        return Ok(found);
    };
    found.devices.push((device, PORT));
    if multizone && let Ok(info) = get(client, &https(host, ports, MULTIZONE), timeout * 2).await {
        let (dynamic, groups) = parse_groups(host, &info);
        for group in dynamic.into_iter().chain(groups) {
            match (group.leader, group.uuid) {
                (Some((_, Some(port))), Some(uuid)) => {
                    let device = Device {
                        uuid,
                        name: Some(group.name),
                        model: "Google Cast Group".into(),
                        kind: Some((CastType::Group, GOOGLE.into())),
                    };
                    found.devices.push((device, port));
                }
                (Some((leader, None)), _) => found.leaders.push(leader),
                _ => {}
            }
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `vectors/discovery.json`: PyChromecast's reading of `eureka_info`.
    #[test]
    fn eureka_info_as_pychromecast_reads_it() {
        let vectors: Value = serde_json::from_str(include_str!("vectors/discovery.json")).unwrap();
        let eureka = &vectors["eureka"];
        let kind_of = |(cast_type, maker): Kind| {
            let cast_type = match cast_type {
                CastType::Cast => "cast",
                CastType::Audio => "audio",
                CastType::Group => "group",
            };
            serde_json::json!([cast_type, maker])
        };
        for (model, expected) in eureka["cast_types"].as_object().unwrap() {
            let kind = super::super::models::kind(&model.to_uppercase()).unwrap();
            assert_eq!(kind_of(kind), *expected, "{model}");
        }
        for case in eureka["device"].as_array().unwrap() {
            let body = &case["body"];
            assert_eq!(
                kind_of(parse_kind(body)),
                serde_json::json!([case["cast_type"], case["manufacturer"]]),
                "{body}"
            );
            let expected = &case["status"];
            let Some((device, multizone)) = parse_device(body) else {
                assert!(expected["uuid"].is_null(), "{body}");
                continue;
            };
            assert_eq!(device.uuid.to_string(), expected["uuid"], "{body}");
            assert_eq!(device.name.unwrap(), expected["name"], "{body}");
            assert_eq!(device.model, expected["model"], "{body}");
            assert_eq!(multizone, expected["multizone_supported"], "{body}");
        }
        for case in eureka["multizone"].as_array().unwrap() {
            let body = &case["body"];
            let (dynamic, groups) = parse_groups("127.0.0.1", body);
            for (key, read) in [("dynamic_groups", dynamic), ("groups", groups)] {
                let read: Vec<Value> = read
                    .into_iter()
                    .map(|g| {
                        let (host, port) = g.leader.unzip();
                        serde_json::json!({"name": g.name, "uuid": g.uuid.map(|u| u.to_string()),
                                           "host": host, "port": port.flatten()})
                    })
                    .collect();
                match &case["status"] {
                    Value::Null => assert!(read.is_empty(), "{body}"),
                    status => assert_eq!(Value::from(read), status[key], "{body}"),
                }
            }
        }
    }
}
