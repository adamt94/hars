//! A raw outbound TLS stream, for protocols other than HTTP (MQTT): TCP,
//! then TLS with the same compiled-in Mozilla roots as the HTTP client.
//! The default settings are built once per process. An entry with its own
//! trust anchors keeps a separate configuration for its connections.

use crate::Error;
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::net::TcpStream;

/// A TLS stream over TCP.
pub type TlsStream = tokio_rustls::client::TlsStream<TcpStream>;

/// Reusable TLS settings for a protocol that supplies its own transport.
#[derive(Clone, Debug)]
pub struct Tls(Arc<rustls::ClientConfig>);

impl Tls {
    fn with_roots(roots: rustls::RootCertStore) -> Self {
        let config = rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .expect("ring supports the default versions")
        .with_root_certificates(roots)
        .with_no_client_auth();
        Self(Arc::new(config))
    }

    /// Use the same Mozilla roots as the HTTP client.
    pub fn mozilla() -> Self {
        static CONFIG: OnceLock<Tls> = OnceLock::new();
        CONFIG
            .get_or_init(|| {
                Self::with_roots(rustls::RootCertStore {
                    roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
                })
            })
            .clone()
    }

    /// Trust only the supplied CA bundle. Parse it once when the entry
    /// loads, without changing any other client's trust store.
    pub fn from_pem(pem: &[u8]) -> Result<Self, Error> {
        use rustls::pki_types::{CertificateDer, pem::PemObject};
        let invalid = || Error::Request("invalid CA certificate".into());
        let mut roots = rustls::RootCertStore::empty();
        for cert in CertificateDer::pem_slice_iter(pem) {
            roots
                .add(cert.map_err(|_| invalid())?)
                .map_err(|_| invalid())?;
        }
        if roots.is_empty() {
            return Err(invalid());
        }
        Ok(Self::with_roots(roots))
    }

    /// Accept any certificate, for a device that made its own (HA's
    /// `verify_mode = CERT_NONE`): the stream is encrypted, its other end
    /// not known.
    pub fn danger_accept_any() -> Self {
        static CONFIG: OnceLock<Tls> = OnceLock::new();
        CONFIG
            .get_or_init(|| {
                let config = crate::tls::accept_any().expect("ring supports the default versions");
                Self(Arc::new(config))
            })
            .clone()
    }

    /// Authenticate the peer before returning the stream. The caller sets
    /// the deadline for the entire connection attempt, including this step.
    pub async fn handshake<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(
        &self,
        host: String,
        stream: S,
    ) -> std::io::Result<tokio_rustls::client::TlsStream<S>> {
        let name = rustls::pki_types::ServerName::try_from(host)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))?;
        tokio_rustls::TlsConnector::from(self.0.clone())
            .connect(name, stream)
            .await
    }
}

/// Connect to `host:port` over TCP, within `timeout`.
pub async fn connect_tcp(host: &str, port: u16, timeout: Duration) -> Result<TcpStream, Error> {
    let tcp = tokio::time::timeout(timeout, TcpStream::connect((host, port)))
        .await
        .map_err(|_| Error::Timeout(timeout))?
        .map_err(|e| Error::Request(e.to_string()))?;
    tcp.set_nodelay(true).ok();
    Ok(tcp)
}

/// Connect to `host:port` and complete a TLS handshake for `host`, the
/// whole of it within `timeout`.
pub async fn connect_tls(host: &str, port: u16, timeout: Duration) -> Result<TlsStream, Error> {
    let name = rustls::pki_types::ServerName::try_from(host.to_owned())
        .map_err(|_| Error::Url(host.to_owned()))?;
    let connect = async {
        let tcp = connect_tcp(host, port, timeout).await?;
        tokio_rustls::TlsConnector::from(Tls::mozilla().0)
            .connect(name, tcp)
            .await
            .map_err(|e| Error::Request(e.to_string()))
    };
    tokio::time::timeout(timeout, connect)
        .await
        .map_err(|_| Error::Timeout(timeout))?
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A listener that accepts and then says nothing: the handshake times
    /// out instead of hanging.
    #[tokio::test]
    async fn a_silent_handshake_times_out() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let _held = tokio::spawn(async move {
            let (s, _) = listener.accept().await.unwrap();
            tokio::time::sleep(Duration::from_secs(5)).await;
            drop(s);
        });
        let r = connect_tls("localhost", port, Duration::from_millis(200)).await;
        assert!(matches!(r, Err(Error::Timeout(_))), "{r:?}");
    }

    #[test]
    fn the_settings_are_made_once() {
        assert!(Arc::ptr_eq(&Tls::mozilla().0, &Tls::mozilla().0));
    }

    /// A device's own certificate: refused by the verifying settings, taken
    /// by the others.
    #[tokio::test]
    async fn only_accept_any_takes_a_self_signed_certificate() {
        use rustls::pki_types::pem::PemObject;
        use rustls::pki_types::{CertificateDer, PrivateKeyDer};
        let cert = CertificateDer::from_pem_slice(include_bytes!("testdata/cert.pem")).unwrap();
        let key = PrivateKeyDer::from_pem_slice(include_bytes!("testdata/key.pem")).unwrap();
        let config = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)
        .unwrap();
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
        for (tls, taken) in [(Tls::mozilla(), false), (Tls::danger_accept_any(), true)] {
            let (client, server) = tokio::io::duplex(16 * 1024);
            let (client, _server) = tokio::join!(
                tls.handshake("192.0.2.31".into(), client),
                acceptor.accept(server)
            );
            assert_eq!(client.is_ok(), taken);
        }
    }
}
