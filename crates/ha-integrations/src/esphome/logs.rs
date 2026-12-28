//! A node's own log in the log of hars, for an entry with the
//! `subscribe_logs` option (`manager.py`'s `_async_on_log`).

use super::proto::{DecodeError, Decoder};
use std::borrow::Cow;
use tracing::Level;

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
    let text = String::from_utf8_lossy(message);
    for line in lines(&text) {
        // `LOG_LEVEL_TO_LOGGER`.
        match level {
            1 => tracing::error!("{title}: {line}"),
            2 => tracing::warn!("{title}: {line}"),
            3 | 4 => tracing::info!("{title}: {line}"),
            _ => tracing::debug!("{title}: {line}"),
        }
    }
    Ok(())
}

/// `parse_log_message` with `strip_ansi_escapes`: the lines of a message
/// without colours. One that goes on from the line before starts with its
/// `[level][component:line]:` too.
pub fn lines(text: &str) -> Vec<String> {
    let text = without_colours(text);
    let mut prefix = "";
    let text = text.strip_suffix('\n').unwrap_or(&text);
    let mut out = Vec::new();
    for (i, line) in text.split('\n').enumerate() {
        let goes_on = line.starts_with(char::is_whitespace);
        if !goes_on && !line.is_empty() {
            prefix = line.find("]:").map_or("", |end| &line[..end + 2]);
        }
        out.push(if i > 0 && line.trim().is_empty() {
            String::new()
        } else if i > 0 && goes_on && !prefix.is_empty() {
            format!("{prefix} {line}")
        } else {
            line.to_owned()
        });
    }
    out
}

/// `ANSI_ESCAPE.sub("", text)`.
fn without_colours(text: &str) -> Cow<'_, str> {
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
