//! Kraken GraphQL fields from BottlecapDave's octopus_energy/api_client,
//! REST windows from docs.oegb-kraken.energy/rest/guides/endpoints/.
//! Never log bodies, URLs or errors containing customer data.
use base64::{Engine, engine::general_purpose::STANDARD};
use ha_http::{Client, Method, header};
use jiff::Timestamp;
use serde_json::{Value, json};
use std::time::Duration;

pub(super) struct Api {
    client: Client,
    base: String,
    key: String,
}

#[derive(Default)]
pub(super) struct Meter {
    pub mpan: String,
    pub serial: String,
    pub device: Option<String>,
    pub tariff: Option<(Timestamp, String, String)>,
}

fn segment(v: &Value) -> Option<&str> {
    v.as_str().filter(|s| {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
    })
}

pub(super) fn time(v: &Value) -> Option<Timestamp> {
    v.as_str()?.parse().ok()
}
pub(super) fn number(v: &Value) -> Option<f64> {
    v.as_f64()
        .or_else(|| v.as_str()?.parse().ok())
        .filter(|v| v.is_finite())
}
pub(super) fn covers(v: &Value, from: &str, to: &str, t: Timestamp) -> bool {
    time(&v[from]).is_some_and(|start| start <= t)
        && (v[to].is_null() || time(&v[to]).is_some_and(|end| t < end))
}

fn meters(points: &[Value], now: Timestamp) -> Vec<Meter> {
    let mut result = Vec::new();
    for agreement in points {
        let p = &agreement["meterPoint"];
        if p["direction"] == "EXPORT" {
            continue;
        }
        let Some(mpan) = segment(&p["mpan"]) else {
            continue;
        };
        let tariff = p["agreements"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|a| covers(a, "validFrom", "validTo", now))
            .filter_map(|a| {
                let t = &a["tariff"];
                Some((
                    time(&a["validFrom"])?,
                    segment(&t["productCode"])?,
                    segment(&t["tariffCode"])?,
                ))
            })
            .max_by_key(|a| a.0);
        for m in p["meters"].as_array().into_iter().flatten() {
            let Some(serial) = segment(&m["serialNumber"]) else {
                continue;
            };
            if result
                .iter()
                .any(|m: &Meter| m.mpan == mpan && m.serial == serial)
            {
                continue;
            }
            result.push(Meter {
                mpan: mpan.into(),
                serial: serial.into(),
                device: m["smartImportElectricityMeter"]["deviceId"]
                    .as_str()
                    .map(String::from),
                tariff: tariff.map(|(at, p, t)| (at, p.into(), t.into())),
            });
        }
    }
    result
}

impl Api {
    pub fn new(base: &str, key: &str) -> Result<Self, &'static str> {
        let client = Client::new(crate::USER_AGENT)
            .map_err(|_| "cannot_connect")?
            .without_redirects()
            .with_timeouts(Duration::from_secs(10), Duration::from_secs(15))
            .with_max_body(512 * 1024);
        Ok(Self {
            client,
            base: base.into(),
            key: key.into(),
        })
    }

    async fn graphql(&self, query: String, auth: Option<String>) -> Result<Value, &'static str> {
        let mut headers = vec![(header::CONTENT_TYPE, "application/json".into())];
        if let Some(token) = auth {
            headers.push((header::AUTHORIZATION, token))
        }
        let r = self
            .client
            .request(
                Method::POST,
                &format!("{}/graphql/", self.base),
                &headers,
                Some(json!({"query":query}).to_string().into()),
            )
            .await
            .map_err(|_| "cannot_connect")?;
        if matches!(r.status.as_u16(), 401 | 403) {
            return Err("invalid_auth");
        }
        if !r.status.is_success() {
            return Err("cannot_connect");
        }
        let mut reply: Value = serde_json::from_slice(&r.body).map_err(|_| "cannot_connect")?;
        if let Some(errors) = reply["errors"].as_array().filter(|e| !e.is_empty()) {
            // Same Kraken auth codes as octopus_energy's process_graphql_response.
            // Rate limits and service errors do not invalidate the user's key.
            let auth = errors.iter().any(|e| {
                matches!(
                    e["extensions"]["errorCode"].as_str(),
                    Some(
                        "KT-CT-1139"
                            | "KT-CT-1111"
                            | "KT-CT-1143"
                            | "KT-CT-1134"
                            | "KT-CT-1135"
                            | "OE-0103"
                    )
                )
            });
            return Err(if auth {
                "invalid_auth"
            } else {
                "cannot_connect"
            });
        }
        reply
            .get_mut("data")
            .map(Value::take)
            .ok_or("cannot_connect")
    }

    pub async fn discover(
        &self,
        account: &str,
        now: Timestamp,
    ) -> Result<(String, Vec<Meter>), &'static str> {
        // JSON string literals are also GraphQL string literals.
        let login = self
            .graphql(
                format!(
                    "mutation {{ obtainKrakenToken(input: {{ APIKey: {} }}) {{ token }} }}",
                    json!(self.key)
                ),
                None,
            )
            .await?;
        let token = login["obtainKrakenToken"]["token"]
            .as_str()
            .ok_or("invalid_auth")?;
        let query = format!(
            r#"query {{ account(accountNumber: {}) {{
 electricityAgreements(active: true) {{ meterPoint {{ mpan direction
 meters(includeInactive: false) {{ serialNumber smartImportElectricityMeter {{ deviceId }} }}
 agreements(includeInactive: true) {{ validFrom validTo tariff {{ ... on TariffType {{ productCode tariffCode }} }} }}
 }} }} }} }}"#,
            json!(account)
        );
        let data = self.graphql(query, Some(token.into())).await?;
        let points = data["account"]["electricityAgreements"]
            .as_array()
            .ok_or("invalid_auth")?;
        Ok((token.into(), meters(points, now)))
    }

    pub async fn demand(
        &self,
        token: &str,
        device: &str,
        now: Timestamp,
    ) -> Option<(Timestamp, f64)> {
        let start = now - Duration::from_secs(180);
        let query = format!(
            r#"query {{ smartMeterTelemetry(deviceId: {}, grouping: TEN_SECONDS,
                start: "{start}", end: "{now}") {{ readAt demand }} }}"#,
            json!(device)
        );
        let data = self
            .graphql(query, Some(format!("JWT {token}")))
            .await
            .ok()?;
        data["smartMeterTelemetry"]
            .as_array()?
            .iter()
            .filter_map(|v| Some((time(&v["readAt"])?, number(&v["demand"])?)))
            .filter(|(at, _)| *at >= start && *at <= now)
            .max_by_key(|v| v.0)
    }

    pub async fn rows(
        &self,
        path: &str,
        from: Timestamp,
        to: Timestamp,
        private: bool,
    ) -> Vec<Value> {
        let url = format!(
            "{}/{path}/?period_from={from}&period_to={to}&page_size=250",
            self.base
        );
        let headers = if private {
            vec![(
                header::AUTHORIZATION,
                format!("Basic {}", STANDARD.encode(format!("{}:", self.key))),
            )]
        } else {
            vec![]
        };
        #[derive(serde::Deserialize)]
        struct Page {
            results: Vec<Value>,
            next: Option<String>,
        }
        // A three-day window can exceed the default 100-row page. Rebuild
        // each request locally so credentials never follow an arbitrary URL.
        let mut rows = Vec::new();
        for page in 1..=4 {
            let page_url = format!("{url}&page={page}");
            let Ok(r) = self
                .client
                .request(Method::GET, &page_url, &headers, None)
                .await
            else {
                return vec![];
            };
            if !r.status.is_success() {
                return vec![];
            }
            let Ok(Page { results, next }) = serde_json::from_slice(&r.body) else {
                return vec![];
            };
            rows.extend(results);
            if next.is_none() {
                return rows;
            }
        }
        vec![]
    }
}
