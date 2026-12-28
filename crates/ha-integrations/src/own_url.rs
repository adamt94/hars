//! The URLs HA gives a device for its own files: `get_url`, `is_hass_url`
//! and `async_process_play_media_url`.

use ha_core::{Hass, ServiceError};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};

/// Where `hars` itself is on the LAN.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Local {
    /// The port it serves on; 0 when it serves nothing.
    pub port: u16,
    /// Its address, instead of the one the system uses (tests).
    pub ip: Option<IpAddr>,
}

impl Local {
    /// `util.get_local_ip`: the address the system would send from. Nothing
    /// is sent.
    fn ip(self) -> Option<IpAddr> {
        self.ip.or_else(|| {
            let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
            socket.connect((Ipv4Addr::new(10, 255, 255, 255), 1)).ok()?;
            Some(socket.local_addr().ok()?.ip())
        })
    }

    fn url(self) -> Option<String> {
        let ip = self
            .ip()
            .filter(|ip| self.port != 0 && !ip.is_loopback() && !ip.is_unspecified())?;
        Some(match self.port {
            80 => format!("http://{ip}"),
            port => format!("http://{}", SocketAddr::new(ip, port)),
        })
    }
}

fn configured(url: Option<&String>) -> Option<String> {
    let url = url?.trim_end_matches('/');
    (!url.is_empty()).then(|| url.to_owned())
}

/// `get_url(hass, allow_external=False)`.
pub fn internal(hass: &Hass, local: Local) -> Option<String> {
    configured(hass.config().internal_url.as_ref()).or_else(|| local.url())
}

/// `get_url(hass, allow_internal=False)`.
pub fn external(hass: &Hass) -> Option<String> {
    configured(hass.config().external_url.as_ref())
}

/// A URL's scheme and authority in lower case, without the scheme's own
/// port, and its path.
fn split(url: &str) -> Option<(String, String, &str)> {
    let (scheme, rest) = url.split_once("://")?;
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let scheme = scheme.to_ascii_lowercase();
    let mut authority = rest[..end].to_ascii_lowercase();
    let default = match scheme.as_str() {
        "http" => ":80",
        "https" => ":443",
        _ => "",
    };
    if !default.is_empty() && authority.ends_with(default) {
        authority.truncate(authority.len() - default.len());
    }
    (!authority.is_empty()).then_some((scheme, authority, &rest[end..]))
}

/// `is_hass_url`; the path, if it is.
pub fn own_path<'a>(hass: &Hass, local: Local, url: &'a str) -> Option<&'a str> {
    let (scheme, authority, path) = split(url)?;
    let config = hass.config();
    let is = |base: Option<String>| {
        base.is_some_and(|base| split(&base).is_some_and(|(s, a, _)| s == scheme && a == authority))
    };
    (is(configured(config.internal_url.as_ref()))
        || is(configured(config.external_url.as_ref()))
        || is(local.url()))
    .then_some(path)
}

/// `async_process_play_media_url`: a path of `hars`'s own becomes a URL the
/// device can fetch. HA also signs a path that needs a login; `hars` has no
/// signed paths, so such a file can't be fetched by the device.
pub fn process(hass: &Hass, local: Local, media_id: &str) -> Result<String, ServiceError> {
    // HA raises an `IndexError`.
    if media_id.is_empty() {
        return Err(ServiceError::Unknown("The media ID is empty".into()));
    }
    if !media_id.starts_with('/') || media_id.starts_with("//") {
        return Ok(media_id.to_owned());
    }
    let base = internal(hass, local)
        .or_else(|| external(hass))
        .ok_or_else(|| {
            ServiceError::Failed("Unable to determine Home Assistant URL to send to device".into())
        })?;
    Ok(format!("{base}{media_id}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn own_urls() {
        let hass = Hass::new();
        hass.set_config(ha_core::config::CoreConfig {
            internal_url: Some("http://hars.local:8123/".into()),
            external_url: Some("https://ha.example.com".into()),
            ..Default::default()
        });
        let local = Local {
            port: 8123,
            ip: Some("192.0.2.5".parse().unwrap()),
        };
        let own = |url| own_path(&hass, local, url);
        assert_eq!(own("http://HARS.local:8123/api/hls/x"), Some("/api/hls/x"));
        assert_eq!(own("https://ha.example.com:443/a?b"), Some("/a?b"));
        assert_eq!(own("http://192.0.2.5:8123"), Some(""));
        assert_eq!(own("http://ha.example.com/a"), None);
        assert_eq!(own("http://192.0.2.5/a"), None);
        assert_eq!(own("/a"), None);
        assert_eq!(
            process(&hass, local, "/local/a.mp3").unwrap(),
            "http://hars.local:8123/local/a.mp3"
        );
        assert_eq!(process(&hass, local, "spotify:x").unwrap(), "spotify:x");
        assert!(process(&hass, local, "").is_err());
    }

    #[test]
    fn a_loopback_or_unserved_address_is_no_url() {
        let local = |port, ip: &str| Local {
            port,
            ip: Some(ip.parse().unwrap()),
        };
        assert_eq!(local(8123, "127.0.0.1").url(), None);
        assert_eq!(local(0, "192.0.2.5").url(), None);
        assert_eq!(local(80, "192.0.2.5").url().unwrap(), "http://192.0.2.5");
        assert_eq!(
            local(8123, "2001:db8::5").url().unwrap(),
            "http://[2001:db8::5]:8123"
        );
    }
}
