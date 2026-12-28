//! One lazy Gen1 UDP socket per installation, as in components/shelly/utils.py
//! get_coap_context. Only match configured IPv4 peers *and* the MAC suffix.
//! Each relay needs only the newest full snapshot, not an unbounded packet queue.
use super::{
    coiot,
    rpc::{DEVICE_IO_TIMEOUT, RpcError},
};
use parking_lot::Mutex;
use serde_json::Value;
use socket2::{Domain, Socket, Type};
use std::{
    io,
    net::{Ipv4Addr, SocketAddrV4},
    sync::{Arc, Weak},
};
use tokio::{net::UdpSocket, sync::watch, task::JoinHandle, time::timeout};

const PORT: u16 = 5683;
type Routes = Arc<Mutex<Vec<Route>>>;
struct Route {
    ip: Ipv4Addr,
    suffix: [u8; 6],
    status: watch::Sender<Option<Arc<Value>>>,
    description: watch::Sender<Option<Arc<Value>>>,
}

#[derive(Default)]
pub(crate) struct Shared(Mutex<Weak<Hub>>);

pub(super) struct Hub {
    socket: Arc<UdpSocket>,
    routes: Routes,
    task: JoinHandle<()>,
}

impl Drop for Hub {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Shared {
    fn hub(&self) -> io::Result<Arc<Hub>> {
        let mut slot = self.0.lock();
        if let Some(hub) = slot.upgrade().filter(|h| !h.task.is_finished()) {
            return Ok(hub);
        }
        let sock = Socket::new(Domain::IPV4, Type::DGRAM, None)?;
        sock.set_reuse_address(true)?;
        sock.set_nonblocking(true)?;
        sock.bind(&SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, PORT).into())?;
        sock.join_multicast_v4(&Ipv4Addr::new(224, 0, 1, 187), &Ipv4Addr::UNSPECIFIED)?;
        let hub = Hub::new(UdpSocket::from_std(sock.into())?);
        *slot = Arc::downgrade(&hub);
        Ok(hub)
    }

    pub(super) fn subscribe(&self, ip: Ipv4Addr, mac: &str) -> Result<Subscription, RpcError> {
        self.hub()
            .map_err(|e| RpcError::Connect(e.to_string()))?
            .subscribe(SocketAddrV4::new(ip, PORT), mac)
    }
}

impl Hub {
    pub(super) fn new(socket: UdpSocket) -> Arc<Self> {
        let socket = Arc::new(socket);
        let routes = Routes::default();
        let task = tokio::spawn(receive(socket.clone(), routes.clone()));
        Arc::new(Self {
            socket,
            routes,
            task,
        })
    }
    pub(super) fn subscribe(
        self: &Arc<Self>,
        peer: SocketAddrV4,
        mac: &str,
    ) -> Result<Subscription, RpcError> {
        if mac.len() != 12 || !mac.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(RpcError::Connect("invalid device MAC".into()));
        }
        let (status, rx) = watch::channel(None);
        let (description, desc) = watch::channel(None);
        let mut routes = self.routes.lock();
        routes.push(Route {
            ip: *peer.ip(),
            suffix: mac.as_bytes()[6..].try_into().unwrap(),
            status,
            description,
        });
        Ok(Subscription {
            hub: self.clone(),
            peer,
            status: rx,
            description: desc,
        })
    }
}

async fn receive(socket: Arc<UdpSocket>, routes: Routes) {
    let mut buf = vec![0u8; 65536];
    while let Ok((n, addr)) = socket.recv_from(&mut buf).await {
        let std::net::SocketAddr::V4(peer) = addr else {
            continue;
        };
        if !routes.lock().iter().any(|r| r.ip == *peer.ip()) {
            continue;
        }
        let Some(report) = coiot::decode(&buf[..n]) else {
            continue;
        };
        let Some(map) = report.payload.as_object() else {
            continue;
        };
        if super::rpc::validate_status_bounds(map).is_err() {
            continue;
        }
        let payload = Arc::new(report.payload);
        let mut routes = routes.lock();
        for r in routes.iter_mut().filter(|r| {
            r.ip == *peer.ip() && r.suffix.eq_ignore_ascii_case(report.device_id.as_bytes())
        }) {
            let tx = if payload.get("G").is_some() {
                &r.status
            } else {
                &r.description
            };
            tx.send_replace(Some(payload.clone()));
        }
    }
    routes.lock().clear();
}

pub(super) struct Subscription {
    hub: Arc<Hub>,
    peer: SocketAddrV4,
    status: watch::Receiver<Option<Arc<Value>>>,
    description: watch::Receiver<Option<Arc<Value>>>,
}

impl Drop for Subscription {
    fn drop(&mut self) {
        self.hub
            .routes
            .lock()
            .retain(|r| !self.status.same_channel(&r.status.subscribe()));
    }
}

impl Subscription {
    pub(super) async fn next(&mut self, description: bool) -> Result<Arc<Value>, RpcError> {
        let rx = if description {
            &mut self.description
        } else {
            &mut self.status
        };
        rx.changed()
            .await
            .map_err(|_| RpcError::Connect("CoIoT socket closed".into()))?;
        Ok(rx.borrow_and_update().as_ref().unwrap().clone())
    }

    pub(super) fn pending_status(&mut self) -> Option<Arc<Value>> {
        self.status
            .has_changed()
            .ok()?
            .then(|| self.status.borrow_and_update().clone())
            .flatten()
    }

    pub(super) async fn send(&self, description: bool) -> Result<(), RpcError> {
        let packet = if description {
            coiot::DESCRIPTION
        } else {
            coiot::STATUS
        };
        self.hub
            .socket
            .send_to(packet, self.peer)
            .await
            .map_err(|e| RpcError::Connect(e.to_string()))?;
        Ok(())
    }

    pub(super) async fn request(&mut self, description: bool) -> Result<Arc<Value>, RpcError> {
        let wait = DEVICE_IO_TIMEOUT / 4;
        for _ in 0..3 {
            self.send(description).await?;
            if let Ok(data) = timeout(wait, self.next(description)).await {
                return data;
            }
        }
        Err(RpcError::Connect("CoIoT request timed out".into()))
    }
}
