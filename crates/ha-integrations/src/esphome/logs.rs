//! A node's own log in the log of hars, for an entry with the
//! `subscribe_logs` option (`manager.py`'s `_async_on_log`).

use super::proto::{DecodeError, Decoder};
use std::borrow::Cow;
use std::fmt;
use tracing::Level;

/// The longest `[level][component:line]:` to repeat on the lines that go on
/// from the first. ESPHome's are far shorter; one near the size of a packet
/// would make hundreds of MB of its lines.
const MAX_PREFIX: usize = 256;
/// Nor is more of the entry's title (a name the node chose) put on each line,
/// in characters,
const MAX_TITLE: usize = 128;
/// or are more lines of one message logged. ESPHome's fit in 512 bytes.
const MAX_LINES: usize = 1000;

/// What the lines of the node start with.
pub fn title(entry: &str) -> String {
    entry.chars().take(MAX_TITLE).collect()
}

/// `LOGGER_TO_LOG_LEVEL`: the most detailed level to ask a node for.
pub fn wanted_level() -> u32 {
    if tracing::enabled!(Level::DEBUG) {
        7 // LOG_LEVEL_VERY_VERBOSE
    } else if tracing::enabled!(Level::INFO) {
        4 // LOG_LEVEL_CONFIG
    } else if tracing::enabled!(Level::WARN) {
        2
    } else {
        1
    }
}

/// Log a `SubscribeLogsResponse`.
pub fn on_log(title: &str, data: &[u8]) -> Result<(), DecodeError> {
    let mut d = Decoder::new(data);
    let (mut level, mut message) = (0, &[][..]);
    while let Some((f, w)) = d.next_tag()? {
        match (f, w) {
            (1, 0) => level = d.read_u32()?,
            (3, 2) => message = d.read_bytes()?,
            _ => d.skip(w)?,
        }
    }
    // `LOG_LEVEL_TO_LOGGER`.
    let wanted = match level {
        1 => tracing::enabled!(Level::ERROR),
        2 => tracing::enabled!(Level::WARN),
        3 | 4 => tracing::enabled!(Level::INFO),
        _ => tracing::enabled!(Level::DEBUG),
    };
    if !wanted {
        return Ok(());
    }
    let text = String::from_utf8_lossy(message);
    for line in lines(&without_colours(&text)).take(MAX_LINES) {
        match level {
            1 => tracing::error!("{title}: {line}"),
            2 => tracing::warn!("{title}: {line}"),
            3 | 4 => tracing::info!("{title}: {line}"),
            _ => tracing::debug!("{title}: {line}"),
        }
    }
    Ok(())
}

/// A line of a message, after the prefix it takes from one before.
pub struct Line<'a> {
    prefix: &'a str,
    line: &'a str,
}

impl fmt::Display for Line<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if !self.prefix.is_empty() {
            write!(f, "{} ", self.prefix)?;
        }
        f.write_str(self.line)
    }
}

/// `parse_log_message`: the lines of a message without colours. One that
/// goes on from the line before starts with its `[level][component:line]:`
/// too.
pub fn lines(text: &str) -> impl Iterator<Item = Line<'_>> {
    let mut prefix = "";
    let text = text.strip_suffix('\n').unwrap_or(text);
    text.split('\n').enumerate().map(move |(i, line)| {
        let goes_on = line.starts_with(char::is_whitespace);
        if !goes_on && !line.is_empty() {
            let end = line.find("]:").map_or(0, |end| end + 2);
            prefix = if end > MAX_PREFIX { "" } else { &line[..end] };
        }
        let blank = i > 0 && line.trim().is_empty();
        Line {
            prefix: if i > 0 && goes_on && !blank {
                prefix
            } else {
                ""
            },
            line: if blank { "" } else { line },
        }
    })
}

/// `ANSI_ESCAPE.sub("", text)`.
pub fn without_colours(text: &str) -> Cow<'_, str> {
    let control = |c: char| c == '\x1b' || ('\u{80}'..='\u{9f}').contains(&c);
    if !text.contains(control) {
        return text.into();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        let after = &rest[c.len_utf8()..];
        let next = match c {
            '\x1b' => match after.as_bytes().first() {
                Some(b'[') => sequence(&after[1..]),
                Some(b'@'..=b'Z' | b'\\'..=b'_') => Some(&after[1..]),
                _ => None,
            },
            '\u{9b}' => sequence(after),
            '\u{80}'..='\u{9f}' => Some(after),
            _ => None,
        };
        rest = next.unwrap_or_else(|| {
            out.push(c);
            after
        });
    }
    out.into()
}

/// What follows the parameters and the end of a control sequence.
fn sequence(text: &str) -> Option<&str> {
    let text = text.trim_start_matches(|c| ('0'..='?').contains(&c));
    let text = text.trim_start_matches(|c| (' '..='/').contains(&c));
    text.strip_prefix(|c| ('@'..='~').contains(&c))
}
