//! Broker to entity, 1,000 unchanged reports and one changed report.
#[path = "../tests/support/mqtt.rs"]
mod mqtt;

use criterion::{Criterion, Throughput, criterion_group, criterion_main};

fn reports(c: &mut Criterion) {
    let mut group = c.benchmark_group("mqtt_reports");
    group.throughput(Throughput::Elements(1001));
    for domain in [
        "sensor",
        "trigger_filter",
        "select",
        "number",
        "lock",
        "cover",
        "cover_position",
        "fan",
        "fan_percentage",
        "climate",
        "light_brightness",
        "light_template_raw",
        "light_template",
    ] {
        group.bench_function(domain, |b| {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            let mut feed = rt.block_on(mqtt::Feed::new(domain, 1000));
            b.iter(|| rt.block_on(feed.send()));
        });
    }
    group.finish();
}

criterion_group!(benches, reports);
criterion_main!(benches);
