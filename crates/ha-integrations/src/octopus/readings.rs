use super::api::{Api, Meter, covers, number, time};
use jiff::{Timestamp, tz::TimeZone};
use serde_json::Value;
use std::{collections::BTreeMap, time::Duration};

pub(super) const HALF: Duration = Duration::from_secs(1800);

#[derive(Default)]
pub(super) struct Readings {
    pub rate: Option<f64>,
    pub standing: Option<f64>,
    pub latest: Option<Period>,
    pub daily: Option<Period>,
    pub intervals: Vec<(i64, f64, Option<f64>)>,
}
pub(super) struct Period {
    pub start: Timestamp,
    pub end: Timestamp,
    pub energy: f64,
    pub cost: Option<f64>,
}

fn price(rows: &[Value], at: Timestamp) -> Option<f64> {
    rows.iter()
        .filter(|r| covers(r, "valid_from", "valid_to", at))
        .filter(|r| r["payment_method"].is_null() || r["payment_method"] == "DIRECT_DEBIT")
        .max_by_key(|r| !r["payment_method"].is_null())
        .and_then(|r| number(&r["value_inc_vat"]))
        .map(|p| p / 100.)
}

// Use civil midnights, not 48 records. The UK clock change days have 46 or 50.
pub(super) fn boundaries(now: Timestamp) -> Option<[Timestamp; 3]> {
    let tz = TimeZone::get("Europe/London").ok()?;
    let today = now.to_zoned(tz).start_of_day().ok()?;
    let yesterday = today.yesterday().ok()?;
    Some([
        yesterday.yesterday().ok()?.timestamp(),
        yesterday.timestamp(),
        today.timestamp(),
    ])
}

pub(super) fn calculate(
    now: Timestamp,
    days: [Timestamp; 3],
    since: Option<Timestamp>,
    usage: &[Value],
    rates: &[Value],
    charges: &[Value],
) -> Readings {
    let mut result = Readings {
        rate: price(rates, now),
        standing: price(charges, now),
        ..Default::default()
    };
    let rate = |at| since.filter(|s| *s <= at).and_then(|_| price(rates, at));
    let mut intervals = BTreeMap::new();
    for v in usage {
        if let (Some(start), Some(end), Some(kwh)) = (
            time(&v["interval_start"]),
            time(&v["interval_end"]),
            number(&v["consumption"]),
        ) && start >= days[0]
            && end <= now
            && start + HALF == end
            && start.as_second() % 1800 == 0
        {
            intervals.insert(start, kwh);
        }
    }
    if let Some((&start, &energy)) = intervals.last_key_value() {
        result.latest = Some(Period {
            start,
            end: start + HALF,
            energy,
            cost: rate(start).map(|r| r * energy),
        });
    }
    for [start, end] in [[days[1], days[2]], [days[0], days[1]]] {
        let mut at = start;
        let mut energy = 0.;
        let mut cost = price(charges, start);
        while at < end {
            let Some(kwh) = intervals.get(&at) else { break };
            energy += kwh;
            cost = cost.zip(rate(at)).map(|(c, r)| c + kwh * r);
            at += HALF;
        }
        if at == end {
            result.daily = Some(Period {
                start,
                end,
                energy,
                cost,
            });
            break;
        }
    }
    result.intervals = intervals
        .into_iter()
        .map(|(t, v)| (t.as_second(), v, rate(t).map(|r| v * r)))
        .collect();
    result
}

impl Api {
    pub async fn readings(&self, m: &Meter, now: Timestamp) -> Readings {
        let Some(days) = boundaries(now) else {
            return Readings::default();
        };
        let usage = format!(
            "electricity-meter-points/{}/meters/{}/consumption",
            m.mpan, m.serial
        );
        let history = self.rows(&usage, days[0], now, true);
        let prices = async {
            let Some((_, p, t)) = &m.tariff else {
                return (vec![], vec![]);
            };
            let base = format!("products/{p}/electricity-tariffs/{t}");
            let rates = format!("{base}/standard-unit-rates");
            let charges = format!("{base}/standing-charges");
            tokio::join!(
                self.rows(&rates, days[0], now + HALF, false),
                self.rows(&charges, days[0], now + HALF, false)
            )
        };
        let (usage, (rates, charges)) = tokio::join!(history, prices);
        calculate(
            now,
            days,
            m.tariff.as_ref().map(|t| t.0),
            &usage,
            &rates,
            &charges,
        )
    }
}
