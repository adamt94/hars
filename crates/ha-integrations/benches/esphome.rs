//! Device reports after discovery, with no transport or decoding costs.
use criterion::{Criterion, criterion_group, criterion_main};
use ha_core::Hass;
use ha_integrations::{
    components::Components,
    esphome::{client::Listing, entity::NodeEntities, proto::*},
    light::Profiles,
};
use ha_registry::Registries;
use std::{hint::black_box, sync::Arc};

fn reports(c: &mut Criterion) {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _guard = rt.enter();
    let hass = Hass::new();
    let components = Components::new(&hass, Arc::new(Registries::default()), Profiles::default());
    let mut node = NodeEntities::new(components, "test".into(), false);
    let (tx, _rx) = tokio::sync::mpsc::channel(1);
    node.on_connect(
        "localhost",
        (1, 10),
        &DeviceInfoResponse {
            name: "node".into(),
            mac_address: "AA:BB:CC:DD:EE:01".into(),
            ..Default::default()
        },
        Listing {
            entities: vec![EntityInfo::Sensor(SensorInfo {
                key: 1,
                name: "Reading".into(),
                object_id: "reading".into(),
                ..Default::default()
            })],
            services: vec![],
        },
        tx,
    );
    let mut report = |state| {
        node.on_state(EntityState::Sensor(SensorState {
            key: 1,
            state,
            ..Default::default()
        }))
    };
    report(1.0);
    assert_eq!(hass.states().len(), 1);
    c.bench_function("esphome/repeated", |b| b.iter(|| report(black_box(1.0))));
    let mut state = 1.0;
    c.bench_function("esphome/changed", |b| {
        b.iter(|| {
            state = 1.0 - state;
            report(black_box(state));
        })
    });
}

criterion_group!(benches, reports);
criterion_main!(benches);
