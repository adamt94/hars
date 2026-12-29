//! Bounded WebSockets for local push integrations. The caller bounds the
//! full handshake, including the server greeting, with one timeout.
use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{Message, http::Uri, protocol::WebSocketConfig},
};
pub(crate) const OFFLINE: &str = "cannot_connect";
pub(crate) const LIMIT: std::time::Duration = std::time::Duration::from_secs(15);
pub(crate) type Result<T> = std::result::Result<T, &'static str>;
pub(crate) trait Transport: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Transport for T {}
pub(crate) type Socket = WebSocketStream<Box<dyn Transport>>;

/// Control frames count as inbound traffic for heartbeat deadlines.
pub(crate) async fn frame(ws: &mut Socket) -> Result<Option<Value>> {
    match ws.next().await {
        Some(Ok(Message::Text(t))) => serde_json::from_str(&t).map(Some).map_err(|_| OFFLINE),
        Some(Ok(Message::Ping(_))) => {
            ws.flush().await.map_err(|_| OFFLINE)?;
            Ok(None)
        }
        Some(Ok(Message::Pong(_))) => Ok(None),
        _ => Err(OFFLINE),
    }
}

pub(crate) async fn read(ws: &mut Socket) -> Result<Value> {
    loop {
        if let Some(msg) = frame(ws).await? {
            return Ok(msg);
        }
    }
}

pub(crate) async fn open(url: &str) -> Result<Socket> {
    open_bounded(url, 8 << 20).await
}

pub(crate) async fn open_bounded(url: &str, limit: usize) -> Result<Socket> {
    let uri = url.parse::<Uri>().map_err(|_| OFFLINE)?;
    let host = uri.host().ok_or(OFFLINE)?.trim_matches(['[', ']']);
    let port = uri.port_u16();
    let stream: Box<dyn Transport> = match uri.scheme_str() {
        Some("ws") => Box::new(
            ha_http::stream::connect_tcp(host, port.unwrap_or(80), LIMIT)
                .await
                .map_err(|_| OFFLINE)?,
        ),
        Some("wss") => Box::new(
            ha_http::stream::connect_tls(host, port.unwrap_or(443), LIMIT)
                .await
                .map_err(|_| OFFLINE)?,
        ),
        _ => return Err(OFFLINE),
    };
    let cfg = WebSocketConfig::default()
        .read_buffer_size(8192)
        .write_buffer_size(0)
        .max_message_size(Some(limit))
        .max_frame_size(Some(limit));
    let (ws, _) = tokio_tungstenite::client_async_with_config(url, stream, Some(cfg))
        .await
        .map_err(|_| OFFLINE)?;
    Ok(ws)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio_tungstenite::tungstenite::protocol::Role;

    #[tokio::test(start_paused = true)]
    async fn answers_ping_before_the_peer_sends_json() {
        let (local, remote) = tokio::io::duplex(256);
        let mut client = Socket::from_raw_socket(Box::new(local), Role::Client, None).await;
        let mut peer = WebSocketStream::from_raw_socket(remote, Role::Server, None).await;
        let exchange = async {
            let bytes = vec![1, 2, 3];
            peer.send(Message::Ping(bytes.clone().into()))
                .await
                .unwrap();
            assert_eq!(
                peer.next().await.unwrap().unwrap(),
                Message::Pong(bytes.into())
            );
            peer.send(Message::text(r#"{"id":1}"#)).await.unwrap();
            peer.send(Message::text("{")).await.unwrap();
        };
        let receive = async {
            assert_eq!(read(&mut client).await.unwrap()["id"], 1);
            assert_eq!(read(&mut client).await, Err(OFFLINE));
        };
        tokio::time::timeout(LIMIT, async { tokio::join!(exchange, receive) })
            .await
            .unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn rejects_non_websocket_urls() {
        assert!(matches!(open("http://localhost").await, Err(OFFLINE)));
    }
}
