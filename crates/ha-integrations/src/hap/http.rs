//! HAP's HTTP: requests one at a time on a connection that stays open, and
//! `EVENT/1.0` messages, in the form of responses, whenever the accessory
//! has news.

use super::Error;

/// The most a head or a body may take: a bridge's database is some hundred
/// kilobytes.
const MOST_HEAD: usize = 64 << 10;
pub(crate) const MOST_BODY: usize = 4 << 20;
/// The most of one from a device that hasn't said yet who it is: a step of a
/// handshake is a few kilobytes, with a certificate in it.
const MOST_PLAIN: usize = 16 << 10;

/// A request or a response.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Message {
    /// The first line's three parts.
    pub first: [String; 3],
    pub body: Vec<u8>,
}

impl Message {
    /// Whether this is news, not the answer to a request.
    pub fn is_event(&self) -> bool {
        let name = self.first[0].split('/').next().unwrap_or_default();
        name.eq_ignore_ascii_case("event")
    }

    pub fn status(&self) -> u16 {
        self.first[1].parse().unwrap_or(0)
    }
}

#[derive(Debug, Default)]
enum Body {
    #[default]
    None,
    Length(usize),
    Chunked,
}

/// Takes messages out of what a connection brings.
#[derive(Debug)]
pub(crate) struct Parser {
    pub buffer: Vec<u8>,
    /// The longest body it takes.
    most: usize,
    /// The message whose head has come.
    message: Option<(Message, Body)>,
}

impl Default for Parser {
    fn default() -> Self {
        Self {
            buffer: Vec::new(),
            most: MOST_BODY,
            message: None,
        }
    }
}

fn bad(what: &str) -> Error {
    Error::Disconnected(format!("Malformed HTTP message: {what}"))
}

fn line_end(bytes: &[u8]) -> Option<usize> {
    bytes.windows(2).position(|w| w == b"\r\n")
}

fn head(text: &str, most: usize) -> Result<(Message, Body), Error> {
    let mut lines = text.split("\r\n");
    let mut first = lines.next().unwrap_or_default().splitn(3, ' ');
    let mut part = || first.next().map(str::to_owned);
    let (Some(a), Some(b), Some(c)) = (part(), part(), part()) else {
        return Err(bad("first line"));
    };
    let mut body = Body::None;
    for line in lines {
        let (name, value) = line.split_once(':').ok_or_else(|| bad("header"))?;
        let (name, value) = (name.trim(), value.trim());
        if name.eq_ignore_ascii_case("transfer-encoding") && value == "chunked" {
            body = Body::Chunked;
        } else if name.eq_ignore_ascii_case("content-length") && !matches!(body, Body::Chunked) {
            let length = value.parse().map_err(|_| bad("Content-Length"))?;
            if length > most {
                return Err(bad("too long"));
            }
            body = Body::Length(length);
        }
    }
    let message = Message {
        first: [a, b, c],
        body: Vec::new(),
    };
    Ok((message, body))
}

impl Parser {
    /// For the messages of a handshake.
    pub fn plain() -> Self {
        Self {
            most: MOST_PLAIN,
            ..Self::default()
        }
    }

    /// The next message, if all of it has come.
    pub fn next(&mut self) -> Result<Option<Message>, Error> {
        let (message, body) = match &mut self.message {
            Some(message) => message,
            none => {
                let Some(end) = self.buffer.windows(4).position(|w| w == b"\r\n\r\n") else {
                    return match self.buffer.len() > MOST_HEAD {
                        true => Err(bad("head too long")),
                        false => Ok(None),
                    };
                };
                let text = std::str::from_utf8(&self.buffer[..end]).map_err(|_| bad("head"))?;
                let message = head(text, self.most)?;
                self.buffer.drain(..end + 4);
                none.insert(message)
            }
        };
        match *body {
            Body::None => {}
            Body::Length(length) => {
                if self.buffer.len() < length {
                    return Ok(None);
                }
                message.body = self.buffer.drain(..length).collect();
            }
            Body::Chunked => {
                let mut at = 0;
                let done = loop {
                    let rest = &self.buffer[at..];
                    let Some(end) = line_end(rest) else {
                        if rest.len() > MOST_HEAD {
                            break false;
                        }
                        self.buffer.drain(..at);
                        return Ok(None);
                    };
                    let size = std::str::from_utf8(&rest[..end]).ok();
                    // An extension after `;` means nothing here.
                    let size = size.and_then(|s| s.split(';').next());
                    let size = size.and_then(|s| usize::from_str_radix(s.trim(), 16).ok());
                    let size = size.ok_or_else(|| bad("chunk"))?;
                    if message.body.len().saturating_add(size) > self.most {
                        break false;
                    }
                    let Some(chunk) = rest.get(end + 2..end + 2 + size + 2) else {
                        self.buffer.drain(..at);
                        return Ok(None);
                    };
                    message.body.extend_from_slice(&chunk[..size]);
                    at += end + 2 + size + 2;
                    if size == 0 {
                        break true;
                    }
                };
                if !done {
                    return Err(bad("too long"));
                }
                self.buffer.drain(..at);
            }
        }
        if self.buffer.is_empty() {
            // The database's buffer is not kept for the events after it.
            self.buffer = Vec::new();
        }
        Ok(self.message.take().map(|(message, _)| message))
    }
}

/// A request as aiohomekit writes it: some accessories read no other form
/// (they want the `Host`, without a port, and all of it at once).
pub(crate) fn request(
    method: &str,
    target: &str,
    host: &str,
    body: Option<(&str, &[u8])>,
) -> Vec<u8> {
    let host = match host.contains(':') {
        true => format!("[{host}]"),
        false => host.to_owned(),
    };
    let mut out = format!("{method} {target} HTTP/1.1\r\nHost: {host}\r\n").into_bytes();
    if let Some((kind, body)) = body {
        let length = body.len();
        let head = format!("Content-Length: {length}\r\nContent-Type: {kind}\r\n");
        out.extend(head.into_bytes());
    }
    out.extend(b"\r\n");
    out.extend(body.map(|(_, body)| body).unwrap_or_default());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed(parser: &mut Parser, bytes: &[u8]) -> Vec<Message> {
        // As it comes in: a byte at a time.
        let mut all = Vec::new();
        for b in bytes {
            parser.buffer.push(*b);
            while let Some(message) = parser.next().unwrap() {
                all.push(message);
            }
        }
        all
    }

    #[test]
    fn a_stranger_s_message_is_short() {
        let length = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", 20 << 10);
        let chunk = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2000\r\n";
        let part = format!("{}\r\n", "x".repeat(0x2000));
        let chunks = format!("{chunk}{part}2000\r\n{part}1\r\n");
        for text in [length, chunks] {
            let mut parser = Parser::plain();
            parser.buffer.extend(text.as_bytes());
            assert!(parser.next().is_err());
            let mut parser = Parser::default();
            parser.buffer.extend(text.as_bytes());
            assert_eq!(parser.next().unwrap(), None);
        }
    }

    #[test]
    fn answers_and_events_come_out_in_order() {
        let mut parser = Parser::default();
        let all = feed(
            &mut parser,
            b"HTTP/1.1 204 No Content\r\n\r\n\
              EVENT/1.0 200 OK\r\nContent-Type: application/hap+json\r\nContent-Length: 2\r\n\r\n{}\
              HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\nA;x=1\r\n0123456789\r\n0\r\n\r\n\
              HTTP/1.1 207 Multi-Status\r\ncontent-length: 1\r\n\r\nx",
        );
        let short: Vec<_> = all
            .iter()
            .map(|m| (m.is_event(), m.status(), m.body.as_slice()))
            .collect();
        assert_eq!(
            short,
            [
                (false, 204, &b""[..]),
                (true, 200, b"{}"),
                (false, 200, b"abc0123456789"),
                (false, 207, b"x"),
            ]
        );
        assert!(parser.buffer.is_empty());
    }

    #[test]
    fn nonsense_ends_the_connection() {
        for bad in [
            &b"HTTP/1.1\r\n\r\n"[..],
            b"HTTP/1.1 200 OK\r\nContent-Length: x\r\n\r\n",
            b"HTTP/1.1 200 OK\r\nContent-Length: 99999999999\r\n\r\n",
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nzz\r\n",
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nffffffffffffffff\r\n",
        ] {
            let mut parser = Parser {
                buffer: bad.to_vec(),
                ..Default::default()
            };
            assert!(parser.next().is_err());
        }
        let mut endless = Parser {
            buffer: vec![b'a'; MOST_HEAD + 1],
            ..Default::default()
        };
        assert!(endless.next().is_err());
    }

    #[test]
    fn requests_are_written_as_accessories_read_them() {
        assert_eq!(
            request("GET", "/accessories", "fe80::1", None),
            b"GET /accessories HTTP/1.1\r\nHost: [fe80::1]\r\n\r\n"
        );
        assert_eq!(
            request("PUT", "/x", "10.0.0.2", Some(("application/hap+json", b"{}"))),
            b"PUT /x HTTP/1.1\r\nHost: 10.0.0.2\r\nContent-Length: 2\r\nContent-Type: application/hap+json\r\n\r\n{}"
        );
    }
}
