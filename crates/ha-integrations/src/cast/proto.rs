//! CastV2 framing: a big-endian `u32` length and a `CastMessage`
//! (`cast_channel.proto`), of which PyChromecast uses the string payload.
//! Only its six fields are read, so there is no protobuf dependency.

/// The longest message taken. The protocol's own limit is 64 KiB; some
/// apps' statuses go over it.
pub const MAX_MESSAGE: usize = 1024 * 1024;

/// `source_id` of everything `hars` sends.
const SENDER: &str = "sender-0";

/// A received message. Binary payloads are read as an empty string.
#[derive(Debug, PartialEq, Eq)]
pub struct Message<'a> {
    pub source: &'a str,
    pub namespace: &'a str,
    pub payload: &'a str,
}

fn varint(out: &mut Vec<u8>, mut n: usize) {
    while n >= 0x80 {
        out.push((n as u8) | 0x80);
        n >>= 7;
    }
    out.push(n as u8);
}

/// Append a message to `out`, with its length before it.
pub fn encode(out: &mut Vec<u8>, destination: &str, namespace: &str, payload: &str) {
    let start = out.len();
    out.extend([0; 4]);
    // protocol_version: CASTV2_1_0.
    out.extend([0x08, 0]);
    let mut field = |tag: u8, text: &str| {
        out.push(tag);
        varint(out, text.len());
        out.extend(text.as_bytes());
    };
    field(0x12, SENDER);
    field(0x1a, destination);
    field(0x22, namespace);
    // payload_type: STRING.
    out.extend([0x28, 0]);
    out.push(0x32);
    varint(out, payload.len());
    out.extend(payload.as_bytes());
    let length = (out.len() - start - 4) as u32;
    out[start..start + 4].copy_from_slice(&length.to_be_bytes());
}

/// The first message's length in `buffer` (without its prefix), once the
/// prefix has come. `Err` when it is longer than [`MAX_MESSAGE`].
pub fn frame_length(buffer: &[u8]) -> Result<Option<usize>, usize> {
    let Some(prefix) = buffer.first_chunk::<4>() else {
        return Ok(None);
    };
    match u32::from_be_bytes(*prefix) as usize {
        n if n > MAX_MESSAGE => Err(n),
        n => Ok(Some(n)),
    }
}

fn read_varint(bytes: &mut &[u8]) -> Option<u64> {
    let mut n = 0u64;
    for shift in (0..64).step_by(7) {
        let (&byte, rest) = bytes.split_first()?;
        *bytes = rest;
        n |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Some(n);
        }
    }
    None
}

/// Read a message (without its length). `None` when it isn't one.
pub fn decode(mut bytes: &[u8]) -> Option<Message<'_>> {
    let mut message = Message {
        source: "",
        namespace: "",
        payload: "",
    };
    while !bytes.is_empty() {
        let tag = read_varint(&mut bytes)?;
        let skip = match tag & 7 {
            0 => {
                read_varint(&mut bytes)?;
                continue;
            }
            1 => 8,
            2 => usize::try_from(read_varint(&mut bytes)?).ok()?,
            5 => 4,
            _ => return None,
        };
        let (value, rest) = bytes.split_at_checked(skip)?;
        bytes = rest;
        let field = match tag {
            0x12 => &mut message.source,
            0x22 => &mut message.namespace,
            0x32 => &mut message.payload,
            _ => continue,
        };
        *field = std::str::from_utf8(value).ok()?;
    }
    Some(message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_unknown_fields() {
        let payload = "é".repeat(100);
        let mut out = Vec::new();
        encode(&mut out, "receiver-0", "urn:x", &payload);
        let length = frame_length(&out).unwrap().unwrap();
        assert_eq!(length, out.len() - 4);
        let mut body = out[4..].to_vec();
        // payload_binary, a varint, a fixed32 and a fixed64 it doesn't know.
        body.extend([0x3a, 2, 0xff, 0xfe, 0x40, 0x96, 1, 0x4d, 1, 2, 3, 4]);
        body.extend([0x51, 1, 2, 3, 4, 5, 6, 7, 8]);
        let message = decode(&body).unwrap();
        assert_eq!(message.source, "sender-0");
        assert_eq!(message.namespace, "urn:x");
        assert_eq!(message.payload, payload);
        // Cut short anywhere, it isn't a message (or is a shorter one); it
        // never panics.
        for n in 0..body.len() {
            let _ = decode(&body[..n]);
        }
        assert_eq!(decode(&[0x32, 5, b'a']), None);
        assert_eq!(decode(&[0x32, 1, 0xff]), None);
    }

    #[test]
    fn lengths_are_bounded() {
        assert_eq!(frame_length(&[0, 0, 0]), Ok(None));
        assert_eq!(frame_length(&[0, 0, 1, 0, 9]), Ok(Some(256)));
        assert_eq!(frame_length(&[0xff; 4]), Err(u32::MAX as usize));
    }
}
