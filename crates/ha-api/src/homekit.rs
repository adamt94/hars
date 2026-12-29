//! `HomeKitPairingQRView`: a bridge's setup code to scan, for whoever has
//! the notification that shows it.

use crate::Shared;
use axum::{
    Router,
    extract::{RawQuery, State},
    http::header,
    response::{IntoResponse, Response},
    routing::get,
};

pub(crate) fn routes(shared: Shared) -> Router {
    Router::new()
        // HA's view has no `head`.
        .route("/api/homekit/pairingqr", get(show).head(only_get))
        .with_state(shared)
}

async fn only_get() -> Response {
    crate::config_entries::not_allowed("GET,OPTIONS")
}

/// The secret in the query is all that is asked for.
async fn show(State(shared): State<Shared>, RawQuery(query): RawQuery) -> Response {
    let homekit = shared.config.homekit.as_ref();
    match homekit.and_then(|homekit| homekit.code(&query?)) {
        Some(svg) => {
            let headers = [
                (header::CONTENT_TYPE, "image/svg+xml"),
                (header::CACHE_CONTROL, "no-store"),
            ];
            (headers, svg).into_response()
        }
        None => crate::auth::unauthorized(),
    }
}

#[cfg(test)]
mod tests {
    use crate::ApiConfig;
    use axum::body::{Body, to_bytes};
    use axum::http::Request;
    use ha_core::Hass;
    use ha_integrations::components::Components;
    use ha_integrations::config_entries::ConfigEntries;
    use ha_integrations::flow::{FlowResult, Manager, SOURCE_USER};
    use ha_integrations::homekit_controller::Shared;
    use std::net::{Ipv4Addr, SocketAddrV4};
    use std::sync::Arc;
    use std::time::Duration;
    use tower::ServiceExt;

    /// A bridge added in Settings says how to pair it, and its QR code is
    /// for those who were told where it is.
    #[tokio::test]
    async fn a_new_bridges_code_can_be_scanned() {
        let name = format!("hars-api-homekit-{}", std::process::id());
        let dir = std::env::temp_dir().join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(".storage")).unwrap();
        let hass = Hass::new();
        let registry = ha_registry::Registry::in_memory(&hass, Default::default());
        let entries = ConfigEntries::load(&hass, &dir);
        let components = Components::new(&hass, registry, Default::default());
        // With a stand-in for the mDNS group it keeps to this machine.
        let nobody = SocketAddrV4::new(Ipv4Addr::LOCALHOST, 9);
        let shared = Arc::new(Shared::at(nobody, Duration::ZERO));
        let endpoints = ha_integrations::Endpoints {
            homekit: shared.clone(),
            ..Default::default()
        };
        let flows = Manager::new(&hass, entries, components, endpoints, Vec::new(), None).unwrap();
        hass.start();
        let mut result = flows.init("homekit", SOURCE_USER).await.unwrap();
        while let FlowResult::Form { flow_id, .. } = result {
            result = flows.configure(&flow_id, Some(Vec::new())).await.unwrap();
        }
        let FlowResult::CreateEntry { entry, title, .. } = result else {
            panic!("{result:?}");
        };
        let id = entry["entry_id"].as_str().unwrap();
        let message = async {
            loop {
                let all = hass.notifications().list();
                let mut all = all.as_array().into_iter().flatten();
                if let Some(one) = all.find(|n| n["notification_id"] == id) {
                    return one["message"].as_str().unwrap().to_owned();
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        let message = tokio::time::timeout(Duration::from_secs(20), message);
        let message = message.await.unwrap();
        let start = format!(
            "To set up {title} in the Home App, scan the QR code or enter the following code:\n### "
        );
        let rest = message.strip_prefix(&start).expect(&message);
        let (code, image) = rest.split_once("\n![image](").unwrap();
        assert_eq!(code.len(), "031-45-154".len());
        let url = image.strip_suffix(')').unwrap();
        let secret = url.strip_prefix(&format!("/api/homekit/pairingqr?{id}-"));
        assert_eq!(secret.unwrap().len(), 64);

        let auth = crate::test_util::auth(true);
        let config = ApiConfig {
            homekit: Some(shared),
            ..Default::default()
        };
        let router = crate::router(hass.clone(), auth, &config);
        let ask = async |method: &str, url: &str| {
            let request = Request::builder().method(method).uri(url);
            let request = request.body(Body::empty()).unwrap();
            let response = router.clone().oneshot(request).await.unwrap();
            let kind = response.headers().get("content-type").cloned();
            let status = response.status().as_u16();
            let body = to_bytes(response.into_body(), 1 << 20).await.unwrap();
            (status, kind, String::from_utf8(body.to_vec()).unwrap())
        };
        let get = async |url: &str| ask("GET", url).await;
        assert_eq!(ask("HEAD", url).await.0, 405);
        let (status, kind, svg) = get(url).await;
        assert_eq!(status, 200);
        assert_eq!(kind.unwrap(), "image/svg+xml");
        assert!(svg.contains("<svg ") && svg.ends_with("</svg>"), "{svg}");
        let base = "/api/homekit/pairingqr";
        let other = format!("{base}?{id}-{}", "0".repeat(64));
        for wrong in [base, &format!("{base}?"), &format!("{base}?{id}-"), &other] {
            assert_eq!(get(wrong).await.0, 401, "{wrong}");
        }
        // It goes with the entry.
        assert_eq!(flows.remove_entry(id).await, Some(false));
        assert_eq!(get(url).await.0, 401);
        assert!(!hass.notifications().list().to_string().contains(id));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
