//! HA's user, pick_device and user_auth_confirm steps for Tapo plugs.
use super::{Credentials, DOMAIN, login, mac, save};
use crate::flow::{Cx, Field, Flow, Handler, Kind, Step, StepFuture};
use serde_json::{Map, Value, json};
use std::{net::Ipv4Addr, time::Duration};
use tokio::net::UdpSocket;

pub static HANDLER: Handler = Handler {
    domain: DOMAIN,
    class: "TPLinkConfigFlow",
    version: 1,
    minor_version: 5,
    steps: &["user", "pick_device", "user_auth_confirm"],
    single_config_entry: false,
    new: || Box::new(Setup::default()),
};

#[derive(Default)]
struct Setup {
    found: Vec<(String, Ipv4Addr)>,
    selected: Option<(String, Ipv4Addr)>,
}

// python-kasa Discover.DISCOVERY_QUERY_2. Only the source address is trusted
// for routing. The encrypted login must independently confirm the identity.
fn announcement(packet: &[u8]) -> Option<String> {
    let reply: Value = serde_json::from_slice(packet.get(16..)?).ok()?;
    let d = &reply["result"];
    if d["device_type"] != "SMART.TAPOPLUG"
        || d["device_model"].as_str()?.split('(').next()? != "P110M"
    {
        return None;
    }
    mac(d["mac"].as_str()?)
}

pub(super) async fn discover(target: Option<Ipv4Addr>) -> Vec<(String, Ipv4Addr)> {
    let mut found = Vec::new();
    let Ok(socket) = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).await else {
        return found;
    };
    if socket.set_broadcast(true).is_err() {
        return found;
    }
    let mut buf = [0; 4096];
    let query = [2, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0x46, 0x3c, 0xb5, 0xd3];
    for _ in 0..2 {
        if socket
            .send_to(&query, (target.unwrap_or(Ipv4Addr::BROADCAST), 20002))
            .await
            .is_err()
        {
            break;
        }
        let end = tokio::time::Instant::now() + Duration::from_millis(2500);
        while tokio::time::Instant::now() < end {
            let Ok(Ok((n, from))) = tokio::time::timeout_at(end, socket.recv_from(&mut buf)).await
            else {
                break;
            };
            let std::net::IpAddr::V4(ip) = from.ip() else {
                continue;
            };
            if from.port() != 20002 || !ip.is_private() || target.is_some_and(|addr| addr != ip) {
                continue;
            }
            if let Some(id) = announcement(&buf[..n])
                && !found.iter().any(|(m, _)| m == &id)
            {
                found.push((id, ip));
                if target.is_some() || found.len() == 64 {
                    return found;
                }
            }
        }
    }
    found
}

fn auth(error: Option<&'static str>) -> Step {
    let mut step = Step::form(
        "user_auth_confirm",
        vec![
            Field::required_str("username"),
            Field::required_str("password"),
        ],
        error,
    );
    if let Step::Form {
        description_placeholders,
        errors,
        ..
    } = &mut step
    {
        if error == Some("invalid_auth") {
            *errors = Some([("password".into(), "invalid_auth".into())].into());
        }
        *description_placeholders = Some(Map::from_iter([(
            "error".into(),
            json!(if error == Some("invalid_auth") {
                "Check your TP-Link ID and password"
            } else {
                "Check the plug and its local address"
            }),
        )]));
    }
    step
}

impl Setup {
    fn picker(&self) -> Step {
        let options = self
            .found
            .iter()
            .map(|(id, ip)| (id.clone(), format!("P110M ({ip})")))
            .collect();
        Step::form(
            "pick_device",
            vec![Field::required("device", Kind::Select(options))],
            None,
        )
    }
    fn show(&self, step: &str) -> Step {
        match step {
            "pick_device" => self.picker(),
            "user_auth_confirm" => auth(None),
            _ => Step::form("user", vec![Field::optional_str("host", "")], None),
        }
    }
}

impl Flow for Setup {
    fn step<'a>(
        &'a mut self,
        cx: &'a mut Cx<'_>,
        step: &'a str,
        input: Option<Map<String, Value>>,
    ) -> StepFuture<'a> {
        Box::pin(async move {
            let Some(input) = input else {
                return self.show(step);
            };
            let value = |k: &str| input.get(k).and_then(Value::as_str).unwrap_or_default();
            match step {
                "user_auth_confirm" => {
                    let Some((id, host)) = &self.selected else {
                        return Step::abort("cannot_connect");
                    };
                    let credentials = Credentials {
                        username: value("username").into(),
                        password: value("password").into(),
                    };
                    let info = match login(*host, id, &credentials).await {
                        Ok((_, info)) => info,
                        Err(e) => return auth(Some(e)),
                    };
                    cx.set_unique_id(id);
                    if let Some(abort) = cx.abort_if_unique_id_configured() {
                        return abort;
                    }
                    let Some((key, guard)) = save(cx.entries, credentials).await else {
                        return Step::abort("cannot_connect");
                    };
                    *cx.pending_secret = Some(guard);
                    let mut data = Map::new();
                    data.insert("host".into(), json!(host));
                    data.insert("alias".into(), json!(info.nickname));
                    data.insert("model".into(), json!(info.model));
                    data.insert("uses_http".into(), json!(true));
                    data.insert("credential_id".into(), json!(key));
                    return Step::CreateEntry {
                        title: format!("{} {}", info.nickname, info.model),
                        data,
                        options: None,
                    };
                }
                "pick_device" => {
                    self.selected = self
                        .found
                        .iter()
                        .find(|(id, _)| id == value("device"))
                        .cloned()
                }
                _ => {
                    let host = value("host").trim();
                    if host.is_empty() {
                        let known = cx.current_unique_ids();
                        self.found = discover(None).await;
                        self.found.retain(|(id, _)| !known.contains(id));
                        if self.found.is_empty() {
                            return Step::abort("no_devices_found");
                        }
                        return self.picker();
                    }
                    if let Ok(ip) = host.parse::<Ipv4Addr>()
                        && ip.is_private()
                    {
                        self.selected = discover(Some(ip)).await.pop();
                    }
                }
            }
            let Some((id, _)) = &self.selected else {
                return Step::abort("cannot_connect");
            };
            cx.set_unique_id(id);
            cx.abort_if_unique_id_configured()
                .unwrap_or_else(|| auth(None))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn refresh_preserves_the_current_form() {
        let flow = Setup::default();
        for expected in HANDLER.steps {
            let Step::Form { step_id, .. } = flow.show(expected) else {
                panic!("expected form")
            };
            assert_eq!(step_id, *expected);
        }
    }

    #[test]
    fn only_accept_p110m_announcements() {
        let packet = |model: &str| {
            let mut p = vec![0; 16];
            p.extend(json!({"result":{"mac":"02-00-00-00-00-AA","device_type":"SMART.TAPOPLUG","device_model":model}}).to_string().bytes());
            p
        };
        assert_eq!(
            announcement(&packet("P110M(UK)")).as_deref(),
            Some("02:00:00:00:00:aa")
        );
        assert_eq!(announcement(&packet("P110")), None);
        assert_eq!(announcement(&[0; 4]), None);
    }
}
