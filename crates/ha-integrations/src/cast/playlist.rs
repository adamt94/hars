//! `helpers.py`'s playlists: a device can't play an `.m3u` or `.pls` file,
//! so its first item is played instead. An HLS stream (also `.m3u8`) is
//! played as it is.

use std::borrow::Cow;
use std::time::Duration;

/// How much of a playlist is read.
const MAX_READ: usize = 64 * 1024;
/// How much of one is fetched: `hars` can't stop a request half way, and a
/// longer file is no list of stations.
const MAX_FETCH: usize = 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, PartialEq, Eq)]
pub struct Item {
    pub url: String,
    pub title: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    /// `PlaylistSupported`: the device plays it itself.
    Supported,
    /// `PlaylistError`.
    Bad(String),
}

/// `parse_playlist`: fetch it, and find its first item.
pub async fn fetch(url: &str, stand_ins: bool) -> Result<Item, Error> {
    let failed = || Error::Bad(format!("Error while fetching playlist {url}"));
    let client = ha_http::Client::builder(crate::USER_AGENT)
        .loopback_only(stand_ins)
        .danger_accept_any_certificate()
        .build()
        .map_err(|_| failed())?
        .with_timeouts(TIMEOUT, TIMEOUT)
        .with_max_body(MAX_FETCH);
    let response = client.get(url, &[]).await.map_err(|e| match e {
        ha_http::Error::Timeout(_) => Error::Bad(format!("Timeout while fetching playlist {url}")),
        _ => failed(),
    })?;
    let content_type = response
        .headers
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    parse(url, content_type, &response.body)
}

/// The first item of the playlist at `url`.
pub fn parse(url: &str, content_type: &str, body: &[u8]) -> Result<Item, Error> {
    let mut parameters = content_type.split(';').map(str::trim);
    let media_type = parameters.next().unwrap_or_default();
    let m3u = !url.ends_with(".pls");
    if m3u && media_type.eq_ignore_ascii_case("application/vnd.apple.mpegurl") {
        return Err(Error::Supported);
    }
    let charset = parameters
        .filter_map(|p| p.split_once('='))
        .find(|(name, _)| name.eq_ignore_ascii_case("charset"))
        .map(|(_, value)| value.trim_matches('"').to_ascii_lowercase());
    let body = &body[..body.len().min(MAX_READ)];
    let text: Cow<'_, str> = match charset.as_deref() {
        Some("iso-8859-1" | "latin-1" | "latin1") => body
            .iter()
            .map(|b| char::from(*b))
            .collect::<String>()
            .into(),
        _ => std::str::from_utf8(body)
            .map_err(|_| Error::Bad(format!("Could not decode playlist {url}")))?
            .into(),
    };
    let first = if m3u {
        parse_m3u(url, &text)?
    } else {
        parse_pls(url, &text)?
    };
    first.ok_or_else(|| Error::Bad(format!("Empty playlist {url}")))
}

/// `_is_url`: a scheme and a host.
fn is_url(text: &str) -> bool {
    text.split_once("://").is_some_and(|(scheme, rest)| {
        scheme.starts_with(|c: char| c.is_ascii_alphabetic())
            && !rest.is_empty()
            && !rest.starts_with(['/', '?', '#'])
    })
}

fn bad_item(item: &str, url: &str) -> Error {
    Error::Bad(format!("Invalid item {item} in playlist {url}"))
}

fn lines(text: &str) -> impl Iterator<Item = &str> {
    text.split(['\n', '\r'])
}

fn parse_m3u(url: &str, text: &str) -> Result<Option<Item>, Error> {
    let mut title = None;
    let mut first = None;
    for line in lines(text).map(str::trim) {
        if let Some(info) = line.strip_prefix("#EXTINF:") {
            match info.split_once(',') {
                Some((_, name)) => title = Some(name.trim().to_owned()),
                None => tracing::warn!("Ignoring invalid extinf {line} in playlist {url}"),
            }
        } else if line.starts_with("#EXT-X-VERSION:") || line.starts_with("#EXT-X-STREAM-INF:") {
            return Err(Error::Supported);
        } else if !line.starts_with('#') && !line.is_empty() {
            if !is_url(line) {
                return Err(bad_item(line, url));
            }
            let title = title.take();
            first.get_or_insert_with(|| Item {
                url: line.to_owned(),
                title,
            });
        }
    }
    Ok(first)
}

/// A `.pls` file: what Python's `configparser` reads of its `playlist`
/// section, but for values over several lines, which no playlist has.
fn parse_pls(url: &str, text: &str) -> Result<Option<Item>, Error> {
    let broken = || Error::Bad(format!("Can't parse playlist {url}"));
    let mut section: Option<&str> = None;
    let mut entries: Vec<(String, &str)> = Vec::new();
    for line in lines(text).map(str::trim) {
        if line.is_empty() || line.starts_with(['#', ';']) {
            continue;
        }
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            section = Some(name);
            continue;
        }
        let (key, value) = line.split_once(['=', ':']).ok_or_else(broken)?;
        if section.ok_or_else(broken)? == "playlist" {
            let key = key.trim().to_lowercase();
            if entries.iter().any(|(k, _)| *k == key) {
                return Err(broken());
            }
            entries.push((key, value.trim()));
        }
    }
    let get = |key: &str| entries.iter().find(|(k, _)| k == key).map(|(_, v)| *v);
    if get("version") != Some("2") {
        return Err(Error::Bad(format!("Invalid playlist {url}")));
    }
    let count: usize = get("numberofentries")
        .and_then(|n| n.parse().ok())
        .ok_or_else(|| Error::Bad(format!("Invalid NumberOfEntries in playlist {url}")))?;
    let mut first = None;
    // No more entries than lines, whatever it says.
    for n in 1..=count.min(entries.len()) {
        let Some(item) = get(&format!("file{n}")) else {
            tracing::warn!("Missing File{n} in pls from {url}");
            continue;
        };
        if !is_url(item) {
            return Err(bad_item(item, url));
        }
        first.get_or_insert_with(|| Item {
            url: item.to_owned(),
            title: get(&format!("title{n}")).map(str::to_owned),
        });
    }
    Ok(first)
}
