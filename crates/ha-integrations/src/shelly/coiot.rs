//! Gen1 CoIoT wire format, ported from aioshelly 13.26.1
//! `block_device/{coap,device}.py` as used by HA's `components/shelly`.
//! Like COAP.datagram_received, decode only packets routable to a device.
//! Unlike the Python callback, reject malformed status rows as a whole.

use serde_json::Value;

/// COAP.request uses a fixed message ID and a zero byte after the marker.
pub const STATUS: &[u8] = b"\x50\x01\x00\x0a\xb3cit\x01s\xff\x00";
pub const DESCRIPTION: &[u8] = b"\x50\x01\x00\x0a\xb3cit\x01d\xff\x00";

pub struct Report<'a> {
    /// The last six characters of the MAC, also used by short-ID devices.
    pub device_id: &'a str,
    pub periodic: bool,
    pub payload: Value,
}

impl Report<'_> {
    /// BlockDevice._update_s replaces the whole snapshot. The last row for
    /// an ID wins, and an omitted sensor has no value in this snapshot.
    pub fn reading(&self, id: u64) -> Option<&Value> {
        reading(&self.payload, id)
    }
}

pub(super) fn reading(payload: &Value, id: u64) -> Option<&Value> {
    payload
        .get("G")?
        .as_array()?
        .iter()
        .rev()
        .find(|row| row[1] == id)?
        .get(2)
}

fn take<'a>(input: &mut &'a [u8], len: usize) -> Option<&'a [u8]> {
    let (value, rest) = input.split_at_checked(len)?;
    *input = rest;
    Some(value)
}

/// Option delta and length use the same variable-width encoding.
fn field(n: u8, input: &mut &[u8]) -> Option<usize> {
    match n {
        0..=12 => Some(usize::from(n)),
        13 => Some(13 + usize::from(take(input, 1)?[0])),
        14 => Some(269 + usize::from(u16::from_be_bytes(take(input, 2)?.try_into().ok()?))),
        _ => None,
    }
}

pub fn decode(packet: &[u8]) -> Option<Report<'_>> {
    let [_, code @ (30 | 69), _, _, options @ ..] = packet else {
        return None;
    };
    let mut body = options;
    let mut number = 0usize;
    let mut identity = None;
    loop {
        let header = take(&mut body, 1)?[0];
        if header == 0xff {
            break;
        }
        number = number.checked_add(field(header >> 4, &mut body)?)?;
        let len = field(header & 15, &mut body)?;
        let option = take(&mut body, len)?;
        if number == 3332 {
            identity = Some(option);
        }
    }
    let mac = std::str::from_utf8(identity?).ok()?.split('#').nth(1)?;
    let device_id = mac.get(mac.len().checked_sub(6)?..)?;
    if !device_id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let payload: Value = serde_json::from_slice(body).ok()?;
    if let Some(rows) = payload.get("G") {
        if rows
            .as_array()?
            .iter()
            .any(|row| !row[1].is_u64() || row.get(2).is_none())
        {
            return None;
        }
    } else {
        payload.get("blk")?.as_array()?;
        payload.get("sen")?.as_array()?;
    }
    Some(Report {
        device_id,
        periodic: *code == 30,
        payload,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes(value: &Value) -> Vec<u8> {
        let s = value.as_str().unwrap();
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn gen1_requests_replies_and_push_match_aioshelly() {
        let v: Value = serde_json::from_str(include_str!("vectors/coiot.json")).unwrap();
        assert_eq!(STATUS, bytes(&v["s"]));
        assert_eq!(DESCRIPTION, bytes(&v["d"]));
        for case in v["reports"].as_array().unwrap() {
            let wire = bytes(&case["wire"]);
            let report = decode(&wire).unwrap();
            assert_eq!(case["id"], report.device_id);
            assert_eq!(case["kind"] == "PERIODIC", report.periodic);
            assert_eq!(case["payload"], report.payload);
            for (name, id) in [("output", 112), ("power", 111)] {
                assert_eq!(
                    case["values"][name],
                    *report.reading(id).unwrap_or(&Value::Null)
                );
            }
            for end in 0..wire.len() {
                assert!(decode(&wire[..end]).is_none());
            }
        }
    }

    #[test]
    fn discard_unroutable_or_broken_datagrams() {
        for body in [
            &b"\xff{\"G\":[]}"[..],
            b"\xf0",
            b"\x0f",
            b"\xed\x0b\xf7\x00short",
            b"\xe8\x0b\xf7X#ABCDEF\xff{\"G\":[[0,1,1],[0,2]]}",
            b"\xe8\x0b\xf7X#ABCDEF\xff{}",
            b"\xe8\x0b\xf7X#ABCDEF\xff{\"blk\":[]}",
            b"\xe8\x0b\xf7X#ABCDEZ\xff{\"G\":[]}",
        ] {
            assert!(decode(&[&b"\x50\x1e\x00\x00"[..], body].concat()).is_none());
        }
    }
}
