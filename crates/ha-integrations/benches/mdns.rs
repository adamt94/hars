//! Replay traffic without multicast sockets or a live network.
use criterion::{Criterion, criterion_group, criterion_main};
use serde_json::Value;
use std::hint::black_box;
use tokio::time::Instant;

// Keep the browser private. This bench uses only its packet and timer APIs.
#[allow(dead_code)]
#[path = "../src/mdns.rs"]
mod mdns;

fn traffic(c: &mut Criterion) {
    let vectors: Value =
        serde_json::from_str(include_str!("../src/cast/vectors/discovery.json")).unwrap();
    let hex = vectors["mdns"][0]["packet"].as_str().unwrap();
    let mut packet: Vec<_> = (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect();
    let now = Instant::now();
    let mut browser = mdns::Browser::new("_googlecast._tcp.local.", &["id", "md", "fn"], false);
    // Give 32 copies of the TV distinct instance and host names.
    for n in 0..32 {
        for label in [b"Chromecast-", b"chromecast-"] {
            let at = packet
                .windows(label.len())
                .position(|s| s == label)
                .unwrap();
            packet[at + label.len()] = if n < 26 { b'a' + n } else { b'0' + n - 26 };
        }
        assert_eq!(browser.receive(&packet, now).len(), 1);
    }
    let unrelated = mdns::browse("_ipp._tcp.local.");
    c.bench_function("mdns/32_devices/unrelated_query", |b| {
        b.iter(|| {
            black_box(browser.receive(black_box(&unrelated), now));
            black_box(browser.tick(now));
        })
    });
    c.bench_function("mdns/32_devices/one_announcement", |b| {
        b.iter(|| {
            black_box(browser.receive(black_box(&packet), now));
            black_box(browser.tick(now));
        })
    });
}
criterion_group!(benches, traffic);
criterion_main!(benches);
