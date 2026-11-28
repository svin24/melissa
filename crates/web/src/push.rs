//! Web Push from the browser's side (Settings → Account, "Notifications on this device"):
//! melissa.js asks for the key, subscribes the browser and posts the subscription here; the
//! service worker (`/sw.js`, `assets/sw.js`) shows what arrives. Everything is per person
//! (the signed-in account) and per browser (its push endpoint); see `melissa_push`.
//!
//! - `GET /ui/push/key` → `{"key"}` (the VAPID public key).
//! - `POST /ui/push/subscribe` `{"endpoint", "keys": {"p256dh", "auth"}}` → 204; 422 when the
//!   endpoint is not a browser vendor's push service or the keys are not valid.
//! - `POST /ui/push/unsubscribe` `{"endpoint"}` → 204.
//! - `POST /ui/push/check` `{"endpoint"}` → `{"on"}`: this browser's subscription is the
//!   signed-in person's.
//! - `POST /ui/push/test` `{"endpoint"}` → 204; 404 not subscribed, 502 the push service
//!   refused or wasn't reached.
//!
//! All need a session and pass the CSRF and same-origin checks like every POST; 503 where
//! this Melissa has no Web Push. Bodies are JSON, at most [`MAX_BODY`].

use axum::{
    extract::{DefaultBodyLimit, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Extension, Json, Router,
};
use serde::Deserialize;
use serde_json::json;

use crate::{auth::Viewer, ui::Ui};

pub(crate) const MAX_BODY: usize = 8 * 1024;

pub(crate) fn routes() -> Router<Ui> {
    Router::new()
        .route("/ui/push/key", get(key))
        .route("/ui/push/subscribe", post(subscribe))
        .route("/ui/push/unsubscribe", post(unsubscribe))
        .route("/ui/push/check", post(check))
        .route("/ui/push/test", post(test))
        .layer(DefaultBodyLimit::max(MAX_BODY))
}

fn unavailable() -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({"error": "notifications are not available on this Melissa"})),
    )
        .into_response()
}

async fn key(State(ui): State<Ui>) -> Response {
    match ui.settings.push() {
        Some(p) => Json(json!({"key": p.public_key()})).into_response(),
        None => unavailable(),
    }
}

async fn subscribe(
    State(ui): State<Ui>,
    Extension(viewer): Extension<Viewer>,
    headers: HeaderMap,
    Json(sub): Json<melissa_push::Subscription>,
) -> Response {
    let Some(push) = ui.settings.push() else {
        return unavailable();
    };
    let label = crate::auth::browser_label(&headers);
    match push.subscribe(&viewer.person.id, sub, &label) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(
            e @ (melissa_push::PushError::NotAllowed | melissa_push::PushError::BadSubscription(_)),
        ) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({"error": e.to_string()})),
        )
            .into_response(),
        Err(melissa_push::PushError::OtherPerson) => (
            StatusCode::CONFLICT,
            Json(
                json!({"error": "Notifications on this browser are on for another person \
                on this Melissa. They can turn them off in Settings → Account on this \
                browser; then turn them on here."}),
            ),
        )
            .into_response(),
        Err(e) => {
            tracing::error!("saving a push subscription: {e}");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": "couldn't save it"})),
            )
                .into_response()
        }
    }
}

#[derive(Deserialize)]
struct Endpoint {
    endpoint: String,
}

async fn unsubscribe(
    State(ui): State<Ui>,
    Extension(viewer): Extension<Viewer>,
    Json(e): Json<Endpoint>,
) -> Response {
    let Some(push) = ui.settings.push() else {
        return unavailable();
    };
    match push.unsubscribe(&viewer.person.id, &e.endpoint) {
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => {
            tracing::error!("removing a push subscription: {e}");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

async fn check(
    State(ui): State<Ui>,
    Extension(viewer): Extension<Viewer>,
    Json(e): Json<Endpoint>,
) -> Response {
    let Some(push) = ui.settings.push() else {
        return unavailable();
    };
    Json(json!({"on": push.is_subscribed(&viewer.person.id, &e.endpoint)})).into_response()
}

async fn test(
    State(ui): State<Ui>,
    Extension(viewer): Extension<Viewer>,
    Json(e): Json<Endpoint>,
) -> Response {
    let Some(push) = ui.settings.push() else {
        return unavailable();
    };
    match push.send_test(&viewer.person.id, &e.endpoint).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(melissa_push::PushError::NotSubscribed) => StatusCode::NOT_FOUND.into_response(),
        // One test per browser every 10 s.
        Err(melissa_push::PushError::TooSoon) => StatusCode::TOO_MANY_REQUESTS.into_response(),
        Err(e) => {
            tracing::warn!("test notification not sent: {e}");
            StatusCode::BAD_GATEWAY.into_response()
        }
    }
}
