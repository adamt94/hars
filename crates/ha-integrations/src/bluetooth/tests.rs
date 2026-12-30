//! Against what `bluetooth_data_tools` and habluetooth's manager made of the
//! same advertisements: `vectors.json` comes from
//! `scripts/vectors/bluetooth.py`.

use super::*;
use serde_json::json;

pub(crate) fn unhex(text: &str) -> Vec<u8> {
    let pairs = text.as_bytes().chunks(2);
    let byte = |p: &[u8]| u8::from_str_radix(std::str::from_utf8(p).unwrap(), 16).unwrap();
    pairs.map(byte).collect()
}

fn hex(data: &[u8]) -> String {
    data.iter().map(|b| format!("{b:02x}")).collect()
}

fn uuid_text(uuid: Uuid) -> String {
    let h = format!("{uuid:032x}");
    [&h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..]].join("-")
}

fn vectors() -> Value {
    serde_json::from_str(include_str!("vectors.json")).unwrap()
}

fn services(data: &Data<Uuid>) -> Value {
    let all = data.iter().map(|(k, v)| (uuid_text(*k), json!(hex(v))));
    Value::Object(all.collect())
}

fn manufacturers(data: &Data<u16>) -> Value {
    let all = data.iter().map(|(k, v)| (k.to_string(), json!(hex(v))));
    Value::Object(all.collect())
}

fn sorted(uuids: &[Uuid]) -> Vec<String> {
    let mut all: Vec<_> = uuids.iter().map(|u| uuid_text(*u)).collect();
    all.sort();
    all
}

/// A follower that keeps what it is told.
#[derive(Default)]
struct Notes(Mutex<Vec<Arc<Info>>>);

impl Listener for Notes {
    fn heard(&self, inbox: &Inbox) {
        while let Some(info) = inbox.take() {
            self.0.lock().push(info);
        }
    }
}

#[test]
fn advertisements_are_read_as_by_bluetooth_data_tools() {
    for case in vectors()["gap"].as_array().unwrap() {
        let (name, parts) = advert::parse(&unhex(case[0].as_str().unwrap()));
        assert_eq!(json!(name), case[1], "{case}");
        let mut uuids: Vec<String> = case[2]
            .as_array()
            .unwrap()
            .iter()
            .map(|u| u.as_str().unwrap().to_owned())
            .collect();
        uuids.sort();
        assert_eq!(sorted(&parts.uuids), uuids, "{case}");
        assert_eq!(services(&parts.service_data), case[3], "{case}");
        assert_eq!(manufacturers(&parts.manufacturer_data), case[4], "{case}");
    }
}

#[test]
fn followers_hear_what_home_assistants_callbacks_do() {
    let vectors = vectors();
    let sources = vectors["scanners"].as_array().unwrap();
    for (title, steps) in vectors["rounds"].as_object().unwrap() {
        let start = Instant::now();
        let bluetooth = Arc::<Bluetooth>::default();
        let join = |n: usize| {
            let source = &sources[n];
            let connectable = source[1].as_bool().unwrap();
            bluetooth.join(source[0].as_str().unwrap(), connectable, false, start)
        };
        let mut scanners: Vec<_> = (0..sources.len()).map(join).collect();
        let notes = Arc::<Notes>::default();
        let addresses = ["A4:C1:38:00:00:01", "A4:C1:38:00:00:02"];
        let _following = addresses.map(|a| bluetooth.follow(parse_address(a).unwrap(), &notes));
        for (n, step) in steps.as_array().unwrap().iter().enumerate() {
            let what = step[0].as_array().unwrap();
            let now = start + Duration::from_secs_f64(what[0].as_f64().unwrap());
            let s = what[1].as_u64().unwrap() as usize;
            match &what[2..] {
                [] => scanners[s] = join(s),
                [Value::Null] => scanners[s] = None,
                [address, rssi, raw] => scanners[s].as_ref().unwrap().heard(
                    parse_address(address.as_str().unwrap()).unwrap(),
                    rssi.as_i64().unwrap() as i32,
                    &unhex(raw.as_str().unwrap()),
                    now,
                ),
                _ => panic!("{step}"),
            }
            let told = std::mem::take(&mut *notes.0.lock());
            let told: Vec<Value> = told
                .iter()
                .map(|i| {
                    json!({"name": i.name, "source": i.source, "rssi": i.rssi,
                           "uuids": sorted(&i.uuids), "service_data": services(&i.service_data),
                           "manufacturer_data": manufacturers(&i.manufacturer_data)})
                })
                .collect();
            let expected = &step.as_array().unwrap()[1..];
            assert_eq!(told, expected, "{title}, step {n}: {what:?}");
        }
    }
}

const KITCHEN: u64 = 0xA4C1_3800_0001;
/// BTHome v2: a temperature.
const RAW: [u8; 9] = [0x08, 0x16, 0xd2, 0xfc, 0x40, 0x02, 0xca, 0x09, 0x00];

#[tokio::test(start_paused = true)]
async fn proxies_only_listen_while_somebody_needs_it() {
    let bluetooth = Arc::<Bluetooth>::default();
    let proxy = bluetooth.join("a", true, false, Instant::now()).unwrap();
    let want = || *proxy.want.borrow();
    assert_eq!(want(), Want::default());
    let following = bluetooth.follow(KITCHEN, &Arc::<Notes>::default());
    assert!(want().listen && !want().look);
    drop(following);
    assert_eq!(want(), Want::default());
    let looking = tokio::spawn({
        let bluetooth = bluetooth.clone();
        async move { bluetooth.look().await }
    });
    tokio::task::yield_now().await;
    assert!(want().listen && want().look);
    proxy.heard(KITCHEN, -60, &RAW, Instant::now());
    // Not a device that can be added.
    proxy.heard(7, -60, &[2, 1, 6], Instant::now());
    let found = looking.await.unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].address, KITCHEN);
    assert_eq!(want(), Want::default());
    // A closed dialog.
    let mut looking = Box::pin(bluetooth.look());
    let _ = tokio::time::timeout(Duration::from_secs(1), &mut looking).await;
    assert!(want().look);
    drop(looking);
    assert_eq!(want(), Want::default());
}

#[tokio::test(start_paused = true)]
async fn a_look_with_no_proxy_answers_at_once() {
    let start = Instant::now();
    assert!(Bluetooth::default().look().await.is_empty());
    assert_eq!(start, Instant::now());
}

#[tokio::test(start_paused = true)]
async fn a_silent_device_is_gone_when_its_scanners_forget_it() {
    let bluetooth = Arc::<Bluetooth>::default();
    let start = Instant::now();
    let at = |s: u64| start + Duration::from_secs(s);
    let far = bluetooth.join("far", false, false, start).unwrap();
    let near = bluetooth.join("near", true, false, start).unwrap();
    let _following = bluetooth.follow(KITCHEN, &Arc::<Notes>::default());
    assert_eq!(bluetooth.gone_at(KITCHEN, start), None);
    // Its interval isn't known: 900 s.
    near.heard(KITCHEN, -60, &RAW, start);
    assert_eq!(bluetooth.gone_at(KITCHEN, start), Some(at(900)));
    for i in 1..16 {
        near.heard(KITCHEN, -60, &RAW, at(i * 10));
    }
    // Known, but the scanner remembers longer.
    assert_eq!(bluetooth.gone_at(KITCHEN, at(150)), Some(at(150 + 195)));
    far.heard(KITCHEN, -90, &RAW, at(151));
    assert_eq!(bluetooth.gone_at(KITCHEN, at(152)), Some(at(151 + 195)));
    drop(far);
    assert_eq!(bluetooth.gone_at(KITCHEN, at(152)), Some(at(150 + 195)));
    assert_eq!(bluetooth.gone_at(KITCHEN, at(345)), None);
    assert!(bluetooth.last(KITCHEN).is_none());
}

#[test]
fn strangers_kept_for_a_flow_are_few() {
    let bluetooth = Arc::<Bluetooth>::default();
    let start = Instant::now();
    let proxy = bluetooth.join("a", true, false, start).unwrap();
    for i in 0..200 {
        proxy.heard(i, -60, &RAW, start + Duration::from_secs(i));
    }
    assert_eq!(bluetooth.state.lock().seen.len(), MAX_STRANGERS);
    assert!(bluetooth.last(199).is_some() && bluetooth.last(0).is_none());
}

#[test]
fn per_address_merged_keys_are_bounded() {
    let bluetooth = Arc::<Bluetooth>::default();
    let start = Instant::now();
    let proxy = bluetooth.join("a", true, false, start).unwrap();
    let notes = Arc::<Notes>::default();
    let _following = bluetooth.follow(KITCHEN, &notes);
    for i in 0..80_u16 {
        let mut raw = Vec::new();
        // 16-bit service UUID, 16-bit service data, manufacturer data.
        raw.extend([3, 0x03]);
        raw.extend((0x1000 + i).to_le_bytes());
        raw.extend([4, 0x16]);
        raw.extend((0x2000 + i).to_le_bytes());
        raw.push(i as u8);
        raw.extend([4, 0xff]);
        raw.extend((0x3000 + i).to_le_bytes());
        raw.push(i as u8);
        proxy.heard(
            KITCHEN,
            -60,
            &raw,
            start + Duration::from_secs(u64::from(i)),
        );
    }
    let last = bluetooth.last(KITCHEN).unwrap();
    assert_eq!(last.uuids.len(), 32);
    assert_eq!(last.service_data.len(), 32);
    assert_eq!(last.manufacturer_data.len(), 32);
    assert!(last.uuids.contains(&advert::uuid(0x1000 + 79)));
    assert!(!last.uuids.contains(&advert::uuid(0x1000)));
    assert!(
        last.service_data
            .iter()
            .any(|(u, _)| *u == advert::uuid(0x2000 + 79))
    );
    assert!(
        last.manufacturer_data
            .iter()
            .any(|(m, _)| *m == 0x3000 + 79)
    );
}

#[test]
fn addresses() {
    assert_eq!(parse_address("A4:C1:38:00:00:01"), Some(KITCHEN));
    assert_eq!(address_text(KITCHEN), "A4:C1:38:00:00:01");
    for wrong in [
        "",
        "A4:C1:38:00:00",
        "A4:C1:38:00:00:01:02",
        "A4-C1-38-00-00-01",
        "é:C1:38:00:00:01",
    ] {
        assert_eq!(parse_address(wrong), None);
    }
}
