//! pywizlight.push_manager. One listener per installation while subscribed.
//! Match both the peer and its MAC, coalescing complete pilot snapshots.
use parking_lot::Mutex;
use serde_json::Value;
use std::{
    io,
    net::IpAddr,
    sync::{Arc, Weak},
};
use tokio::{net::UdpSocket, sync::watch, task::JoinHandle};

#[derive(Default)]
pub(crate) struct Shared(Mutex<Weak<Hub>>);
type Routes = Arc<Mutex<Vec<Route>>>;
struct Route {
    ip: IpAddr,
    mac: String,
    tx: watch::Sender<Value>,
}
struct Hub {
    routes: Routes,
    task: JoinHandle<()>,
}
impl Drop for Hub {
    fn drop(&mut self) {
        self.task.abort();
    }
}
pub(super) struct Subscription {
    hub: Arc<Hub>,
    tx: watch::Sender<Value>,
    rx: watch::Receiver<Value>,
}
impl Drop for Subscription {
    fn drop(&mut self) {
        self.hub
            .routes
            .lock()
            .retain(|r| !r.tx.same_channel(&self.tx));
    }
}
fn route(routes: &Routes, ip: IpAddr, mut msg: Value) {
    if msg["method"] != "syncPilot" || !msg["params"]["state"].is_boolean() {
        return;
    }
    let Some(mac) = msg["params"]["mac"].as_str() else {
        return;
    };
    let routes = routes.lock();
    if let Some(r) = routes
        .iter()
        .find(|r| r.ip == ip && r.mac.eq_ignore_ascii_case(mac))
    {
        r.tx.send_replace(msg["params"].take());
    }
}
impl Shared {
    pub(super) fn subscribe(&self, ip: IpAddr, mac: &str) -> io::Result<Subscription> {
        let mut slot = self.0.lock();
        let hub = if let Some(hub) = slot.upgrade().filter(|h| !h.task.is_finished()) {
            hub
        } else {
            let socket = std::net::UdpSocket::bind("0.0.0.0:38900")?;
            socket.set_nonblocking(true)?;
            let socket = UdpSocket::from_std(socket)?;
            let routes = Routes::default();
            let rx = routes.clone();
            let task = tokio::spawn(async move {
                let mut buf = vec![0; 8192];
                while let Ok((n, addr)) = socket.recv_from(&mut buf).await {
                    if let Ok(msg) = serde_json::from_slice(&buf[..n]) {
                        route(&rx, addr.ip(), msg);
                    }
                }
            });
            let hub = Arc::new(Hub { routes, task });
            *slot = Arc::downgrade(&hub);
            hub
        };
        let (tx, rx) = watch::channel(Value::Null);
        hub.routes.lock().push(Route {
            ip,
            mac: mac.into(),
            tx: tx.clone(),
        });
        Ok(Subscription { hub, rx, tx })
    }
}
impl Subscription {
    pub(super) async fn next(&mut self) -> Value {
        self.rx
            .changed()
            .await
            .expect("subscription keeps its sender");
        self.rx.borrow_and_update().clone()
    }
}

#[test]
fn push_requires_configured_ip_mac_and_method() {
    let (tx, mut rx) = watch::channel(Value::Null);
    let ip = "192.0.2.1".parse().unwrap();
    let routes = Arc::new(Mutex::new(vec![Route {
        ip,
        mac: "0200000abcde".into(),
        tx,
    }]));
    let data =
        serde_json::json!({"method":"syncPilot","params":{"state":true,"mac":"0200000abcde"}});
    route(&routes, "192.0.2.2".parse().unwrap(), data.clone());
    let mut wrong = data.clone();
    wrong["params"]["mac"] = Value::from("0200000abcdf");
    route(&routes, ip, wrong);
    let mut wrong = data.clone();
    wrong["method"] = Value::from("firstBeat");
    route(&routes, ip, wrong);
    assert!(!rx.has_changed().unwrap());
    route(&routes, ip, data.clone());
    assert_eq!(*rx.borrow_and_update(), data["params"]);
}

#[cfg(test)]
impl Shared {
    /// Route test reports through the real subscription without binding the LAN port.
    pub(super) fn fixture(&self) -> impl Fn(Value) + use<> {
        let hub = Arc::new(Hub {
            routes: Routes::default(),
            task: tokio::spawn(std::future::pending()),
        });
        *self.0.lock() = Arc::downgrade(&hub);
        move |msg| route(&hub.routes, [127, 0, 0, 1].into(), msg)
    }
}
