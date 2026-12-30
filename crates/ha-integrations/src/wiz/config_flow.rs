//! HA components/wiz/config_flow.py, manual IP and pick_device paths.
use super::*;
use crate::flow::{Cx, DefaultVal, Field, Flow, Handler, Kind, Step, StepFuture};

pub static HANDLER: Handler = Handler {
    domain: DOMAIN,
    class: "WizConfigFlow",
    version: 1,
    minor_version: 1,
    steps: &["user", "pick_device"],
    single_config_entry: false,
    new: || Box::<Setup>::default(),
};
#[derive(Default)]
struct Setup(Vec<(String, IpAddr)>);

async fn discover() -> std::io::Result<Vec<(String, IpAddr)>> {
    let socket = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::DGRAM, None)?;
    socket.set_nonblocking(true)?;
    socket.set_reuse_address(true)?;
    socket.set_broadcast(true)?;
    socket.bind(&SocketAddr::from(([0, 0, 0, 0], PORT)).into())?;
    let socket = UdpSocket::from_std(socket.into())?;
    let mut results = Vec::new();
    let mut buf = [0; 2048];
    let start = Instant::now();
    for tick in 1..=10 {
        socket.send_to(br#"{"method":"registration","params":{"phoneMac":"AAAAAAAAAAAA","register":false,"phoneIp":"1.2.3.4","id":"1"}}"#,SocketAddr::from(([255,255,255,255],PORT))).await?;
        let until = start + Duration::from_secs(tick);
        while Instant::now() < until && results.len() < 256 {
            let Ok(Ok((n, addr))) = timeout_at(until, socket.recv_from(&mut buf)).await else {
                break;
            };
            if let Ok(msg) = serde_json::from_slice::<Value>(&buf[..n])
                && let Some(mac) = valid_mac(&msg["result"]["mac"])
                && !results.iter().any(|(id, _)| id == mac)
            {
                results.push((mac.to_owned(), addr.ip()));
            }
        }
        if results.len() >= 256 {
            break;
        }
    }
    Ok(results)
}
fn form(error: Option<&'static str>) -> Step {
    Step::Form {
        step_id: "user".into(),
        schema: Some(vec![Field {
            required: false,
            default: Some(DefaultVal::Str("".into())),
            ..Field::required_str("host")
        }]),
        errors: Some(
            error
                .into_iter()
                .map(|code| ("base".into(), code.into()))
                .collect(),
        ),
        description_placeholders: None,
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
                return form(None);
            };
            let picked = step == "pick_device";
            let (addr, expected) = if picked {
                let Some((mac, ip)) = self
                    .0
                    .iter()
                    .find(|(m, _)| input.get("device").and_then(Value::as_str) == Some(m.as_str()))
                else {
                    return Step::abort("cannot_connect");
                };
                (*ip, Some(mac.as_str()))
            } else {
                let host = input
                    .get("host")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if host.is_empty() {
                    let current = cx.current_entries("host");
                    self.0 = discover().await.unwrap_or_default();
                    self.0.retain(|(mac, addr)| {
                        !current.iter().any(|(id, host)| {
                            id.as_ref() == Some(mac) || host.as_deref() == Some(&addr.to_string())
                        })
                    });
                    if self.0.is_empty() {
                        return Step::abort("no_devices_found");
                    }
                    let choices = self
                        .0
                        .iter()
                        .map(|(mac, ip)| (mac.clone(), format!("WiZ {} ({ip})", short(mac))))
                        .collect();
                    return Step::form(
                        "pick_device",
                        vec![Field {
                            kind: Kind::Select(choices),
                            ..Field::required_str("device")
                        }],
                        None,
                    );
                }
                let Ok(ip) = host.parse() else {
                    return form(Some("no_ip"));
                };
                (ip, None)
            };
            let device = match probe(SocketAddr::new(addr, PORT), expected).await {
                Ok(device) => device,
                Err(_) if picked => return Step::abort("cannot_connect"),
                Err(code) => return form(Some(code)),
            };
            cx.set_unique_id(&device.mac);
            let data = Map::from_iter([("host".into(), json!(addr))]);
            if cx
                .abort_if_unique_id_configured_updating_map(data.clone())
                .is_some()
            {
                return Step::abort("already_configured");
            }
            Step::CreateEntry {
                title: device.title(),
                data,
                options: None,
            }
        })
    }
}
