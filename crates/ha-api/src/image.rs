//! HA ImageView allows a bearer or one of this image's two live tokens.
use axum::{
    Router,
    body::Bytes,
    extract::{Path, Query, Request, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use ha_auth::Auth;
use ha_core::EntityId;
use ha_integrations::{components::Components, image::Lookup};
use std::sync::Arc;

pub fn routes(auth: Auth, entities: Option<Arc<Components>>) -> Router {
    Router::new()
        .route("/api/image_proxy/{entity_id}", get(proxy))
        .with_state((auth, entities))
}

async fn proxy(
    State((auth, entities)): State<(Auth, Option<Arc<Components>>)>,
    Path(id): Path<String>,
    Query(query): Query<Vec<(String, String)>>,
    request: Request,
) -> Response {
    let bearer = crate::auth::bearer(&auth, &request).is_some();
    let token = query
        .iter()
        .find(|(k, _)| k == "token")
        .map(|(_, v)| v.as_str());
    let result = match (entities, EntityId::parse(&id)) {
        (Some(c), Ok(id)) => c.images().lookup(&id, bearer, token),
        _ if bearer => Lookup::Missing,
        _ => Lookup::Unauthorized,
    };
    match result {
        Lookup::Unauthorized => crate::auth::unauthorized(),
        Lookup::Missing => (StatusCode::NOT_FOUND, "404: Not Found").into_response(),
        Lookup::Empty => (
            StatusCode::INTERNAL_SERVER_ERROR,
            "500: Internal Server Error",
        )
            .into_response(),
        Lookup::Ready(frame) => (
            [
                (header::CONTENT_TYPE, frame.mime),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
                (header::CACHE_CONTROL, "no-store"),
            ],
            Bytes::from_owner(frame.bytes),
        )
            .into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::{Body, to_bytes};
    use ha_core::{Hass, SimulatedClock};
    use ha_integrations::image::Frame;
    use serde_json::{Value, json};
    use tower::ServiceExt;

    #[tokio::test(start_paused = true)]
    async fn image_proxy_scopes_and_rotates_credentials() {
        let vector: Value = serde_json::from_str(include_str!("vectors/image.json")).unwrap();
        let hass = Hass::with_clock(
            SimulatedClock::new("2026-06-01T11:00:00.012345Z".parse().unwrap()).clock(),
        );
        let c = Components::new(
            &hass,
            Arc::new(ha_registry::Registries::default()),
            Default::default(),
        );
        let auth = crate::test_util::auth(true);
        let (access, _) = crate::ws::tests::token(&auth);
        let app = routes(auth, Some(c.clone()));
        let get = |uri: &str, head: bool, bearer: bool| {
            let mut req = Request::builder()
                .method(if head { "HEAD" } else { "GET" })
                .uri(uri);
            if bearer {
                req = req.header(header::AUTHORIZATION, format!("Bearer {access}"));
            }
            app.clone().oneshot(req.body(Body::empty()).unwrap())
        };
        let id = EntityId::parse("image.map").unwrap();
        let path = "/api/image_proxy/image.map";
        assert_eq!(get(path, false, false).await.unwrap().status(), 401);
        assert_eq!(get(path, false, true).await.unwrap().status(), 404);
        let images = c.images();
        images.register(&hass, &id, Default::default());
        assert_eq!(get(path, false, true).await.unwrap().status(), 500);
        images.update(
            &hass,
            &id,
            Some(Frame {
                mime: "image/png",
                bytes: Arc::from(&b"data"[..]),
            }),
        );
        let state = hass.states().get(&id).unwrap();
        assert_eq!(state.state.as_str(), vector["state"]);
        assert_eq!(
            json!(ha_core::recorded::domain_unrecorded("image")),
            vector["unrecorded"]
        );
        let token = state.attributes["access_token"].as_str().unwrap();
        let url = state.attributes["entity_picture"].as_str().unwrap();
        assert_eq!(url.replace(token, "{token}"), vector["picture"]);
        images.register(
            &hass,
            &EntityId::parse("image.other").unwrap(),
            Default::default(),
        );
        assert_eq!(
            get(&url.replace("image.map", "image.other"), false, false)
                .await
                .unwrap()
                .status(),
            401
        );
        let reply = get(url, false, false).await.unwrap();
        assert_eq!(reply.headers()[header::CONTENT_TYPE], "image/png");
        assert_eq!(to_bytes(reply.into_body(), 8).await.unwrap(), "data");
        let head = get(path, true, true).await.unwrap();
        assert_eq!(head.headers()[header::CONTENT_LENGTH], "4");
        assert!(to_bytes(head.into_body(), 8).await.unwrap().is_empty());
        for i in 1..=vector["tokens"].as_u64().unwrap() {
            tokio::time::advance(std::time::Duration::from_secs(300)).await;
            tokio::task::yield_now().await;
            assert_ne!(
                hass.states().get(&id).unwrap().attributes["access_token"],
                token
            );
            assert_eq!(
                get(url, false, false).await.unwrap().status(),
                if i == 1 { 200 } else { 401 }
            );
        }
        let latest = hass.states().get(&id).unwrap();
        images.remove(&id);
        images.register(&hass, &id, Default::default());
        assert_eq!(
            get(
                latest.attributes["entity_picture"].as_str().unwrap(),
                false,
                false
            )
            .await
            .unwrap()
            .status(),
            401
        );
    }
}
