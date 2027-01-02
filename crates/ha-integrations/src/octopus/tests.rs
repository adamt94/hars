use super::*;
use crate::{
    config_entries::ConfigEntries,
    flow::{FlowResult, Manager, SOURCE_USER},
    light::Profiles,
};
use ha_core::{Hass, SimulatedClock};
use ha_registry::Registry;
use jiff::Timestamp;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

fn price(p: f64) -> Value {
    json!({"value_inc_vat":p,"valid_from":"2025-01-01T00:00:00Z","valid_to":null})
}
fn usage(start: Timestamp) -> Value {
    json!({"interval_start":start,"interval_end":start+HALF,"consumption":0.5})
}

#[test]
fn complete_local_days_only_and_interval_pricing() {
    for (date, n) in [("2026-03-30T12:00:00Z", 46), ("2026-10-26T12:00:00Z", 50)] {
        let now = date.parse().unwrap();
        let days = readings::boundaries(now).unwrap();
        let mut rows: Vec<_> = (0..n).rev().map(|i| usage(days[1] + HALF * i)).collect();
        let mut cheap = price(-10.);
        cheap["valid_to"] = json!(days[1] + HALF);
        let mut peak = price(20.);
        peak["valid_from"] = cheap["valid_to"].clone();
        let rates = [cheap, peak];
        let calculate = |rows: &[Value], since| {
            readings::calculate(now, days, Some(since), rows, &rates, &[price(50.)])
        };
        let r = calculate(&rows, days[0]);
        assert_eq!(r.intervals.len(), n as usize);
        assert_eq!(r.intervals[0], (days[1].as_second(), 0.5, Some(-0.05)));
        let day = r.daily.unwrap();
        assert_eq!(day.energy, n as f64 / 2.);
        assert!((day.cost.unwrap() - (0.45 + (n - 1) as f64 * 0.1)).abs() < 1e-8);
        assert_eq!(r.latest.unwrap().cost, Some(0.1));
        assert!(
            calculate(&rows, days[1] + HALF)
                .daily
                .unwrap()
                .cost
                .is_none()
        );
        rows[3] = rows[0].clone();
        assert!(calculate(&rows, days[0]).daily.is_none());
    }
}

fn response(request: &str) -> Value {
    if request.contains("obtainKrakenToken") {
        if request.contains("bad-key") {
            return json!({"errors":[{"extensions":{"errorCode":"KT-CT-1139"}}]});
        }
        if request.contains("busy") {
            return json!({"errors":[{"message":"Service unavailable"}]});
        }
        return json!({"data":{"obtainKrakenToken":{"token":"mock-session"}}});
    }
    if request.contains("electricityAgreements") {
        assert!(request.contains("authorization: mock-session"));
        let mut point = json!({"mpan":"111","direction":"IMPORT","meters":[{"serialNumber":"S1","smartImportElectricityMeter":{"deviceId":"mock-device"}}],"agreements":[{"validFrom":"2025-01-01T00:00:00Z","validTo":null,"tariff":{"productCode":"AGILE","tariffCode":"E-1R-AGILE-A"}}]});
        let import = point.clone();
        point["direction"] = json!("EXPORT");
        point["mpan"] = json!("222");
        return json!({"data":{"account":{"electricityAgreements":[{"meterPoint":point},{"meterPoint":import}]}}});
    }
    if request.contains("smartMeterTelemetry") {
        assert!(request.contains("authorization: JWT mock-session"));
        return json!({"data":{"smartMeterTelemetry":[{"readAt":"2026-01-02T11:59:59Z","demand":"410"},{"readAt":"2026-01-02T11:59:30Z","demand":10}]}});
    }
    if request.contains("/electricity-meter-points/111/meters/S1/consumption/") {
        assert!(request.contains("authorization: Basic "));
        if request.contains("&page=1 ") {
            return json!({"next":"https://example.invalid/","results":[]});
        }
        assert!(request.contains("&page=2 "));
        return json!({"results":[usage("2026-01-01T23:30:00Z".parse().unwrap())]});
    }
    assert!(!request.contains("authorization:"));
    assert!(request.contains("/products/AGILE/electricity-tariffs/E-1R-AGILE-A/"));
    json!({"results":[price(if request.contains("standing-charges"){50.}else{25.})]})
}

async fn server() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    tokio::spawn(async move {
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = Vec::new();
            loop {
                if stream.read_buf(&mut buf).await.unwrap() == 0 {
                    break;
                }
                let request = std::str::from_utf8(&buf).unwrap();
                let Some((headers, body)) = request.split_once("\r\n\r\n") else {
                    continue;
                };
                let size = headers
                    .lines()
                    .find_map(|s| s.strip_prefix("content-length: "))
                    .unwrap_or("0")
                    .parse::<usize>()
                    .unwrap();
                if body.len() < size {
                    continue;
                }
                if request.contains("/consumption/") {
                    // Setup must wait for data even when discovery finishes first.
                    tokio::time::advance(Duration::from_secs(1)).await;
                }
                let reply = response(request).to_string();
                stream.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",reply.len()).as_bytes()).await.unwrap();
                break;
            }
        }
    });
    base
}

#[tokio::test(start_paused = true)]
async fn flow_auth_discovery_readings_and_removal() {
    drive_io(exercise_flow()).await;
}

async fn exercise_flow() {
    let clock = SimulatedClock::new("2026-01-02T12:00:00Z".parse().unwrap());
    let hass = Hass::with_clock(clock.clock());
    let registry = Registry::in_memory(&hass, Default::default());
    let components = Components::new(&hass, registry.clone(), Profiles::default());
    let (tx, rx) = std::sync::mpsc::channel();
    let flows = Manager::new(
        &hass,
        ConfigEntries::in_memory(&hass, vec![]),
        components,
        Endpoints {
            octopus: server().await,
            octopus_statistics: Some(std::sync::Arc::new(move |id, _, unit, values| {
                tx.send((id.to_owned(), unit.to_owned(), values.to_vec()))
                    .unwrap();
            })),
            ..Default::default()
        },
        vec![],
        None,
    )
    .unwrap();
    let FlowResult::Form { flow_id, .. } = flows.init(DOMAIN, SOURCE_USER).await.unwrap() else {
        panic!()
    };
    let input = |key: &str| {
        Some(vec![
            ("account".into(), json!(" a-test ")),
            ("api_key".into(), json!(key)),
            ("home_mini".into(), json!(true)),
        ])
    };
    let result = flows.configure(&flow_id, input("busy")).await.unwrap();
    assert!(
        matches!(result, FlowResult::Form { errors: Some(ref e), .. } if e[0].1 == "cannot_connect")
    );
    let result = flows.configure(&flow_id, input("bad-key")).await.unwrap();
    assert!(matches!(result,FlowResult::Form{errors:Some(ref e),..} if e[0].1=="invalid_auth"));
    let FlowResult::CreateEntry { entry, .. } =
        flows.configure(&flow_id, input("mock-key")).await.unwrap()
    else {
        panic!()
    };
    assert_eq!(entry["unique_id"], "A-TEST");
    assert_eq!(registry.snapshot().devices.len(), 1);
    let (id, unit, usage) = rx.try_recv().unwrap();
    assert!(id.starts_with("octopus_energy_uk:") && id.ends_with("_consumption"));
    assert_eq!(unit, "kWh");
    let (_, unit, cost) = rx.try_recv().unwrap();
    assert_eq!(unit, "GBP");
    assert_eq!(cost[0], (usage[0].0, 0.125));
    let states = hass.states().all();
    assert_eq!(states.len(), 7);
    for (sensor, value) in SENSORS.iter().zip([
        "0.25",
        "0.5",
        "0.5",
        "0.125",
        "unavailable",
        "unavailable",
        "410",
    ]) {
        let state = states
            .iter()
            .find(|s| s.attributes["friendly_name"] == format!("Octopus S1 {}", sensor.0))
            .unwrap();
        assert_eq!(state.state.as_str(), value);
        assert_eq!(state.attributes["unit_of_measurement"], sensor.1);
    }
    flows
        .remove_entry(entry["entry_id"].as_str().unwrap())
        .await
        .unwrap();
    assert!(hass.states().all().is_empty());
}

#[tokio::test(start_paused = true)]
async fn login_body_never_follows_a_redirect() {
    drive_io(check_redirects()).await;
}

async fn check_redirects() {
    for status in [307, 308] {
        let origin = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let other = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", origin.local_addr().unwrap());
        let target = other.local_addr().unwrap();
        let redirect = tokio::spawn(async move {
            let (mut socket, _) = origin.accept().await.unwrap();
            let mut request = Vec::new();
            while !String::from_utf8_lossy(&request).contains("mock-key") {
                assert_ne!(socket.read_buf(&mut request).await.unwrap(), 0);
            }
            let reply = format!(
                "HTTP/1.1 {status} Redirect\r\nLocation: http://{target}/\r\nContent-Length: 0\r\n\r\n"
            );
            socket.write_all(reply.as_bytes()).await.unwrap();
        });
        let api = Api::new(&url, "mock-key").unwrap();
        tokio::select! {
            biased;
            _ = other.accept() => panic!("followed {status} to a different origin"),
            result = api.discover("A-TEST", Timestamp::UNIX_EPOCH) => {
                assert!(matches!(result, Err("cannot_connect")));
            }
        }
        redirect.await.unwrap();
    }
}

// Keep Tokio from skipping to the HTTP timeout while loopback packets
// are in flight. Only the mock advances the simulated clock.
async fn drive_io(future: impl Future<Output = ()>) {
    tokio::select! {
        () = future => {}
        () = async {
            for _ in 0..100_000 {
                tokio::task::yield_now().await;
            }
        } => panic!("loopback request stalled"),
    }
}
