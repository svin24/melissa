//! Web Push from the browser's side: the service worker, the Account row's states and the
//! `/ui/push/...` calls (melissa.js), per person and per browser.

use std::sync::Mutex;

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use melissa_push::{Outgoing, PushError, PushService, Transport};

use super::*;

/// A push service that answers 201 and remembers what it got.
#[derive(Default)]
struct Fake {
    sent: Mutex<Vec<Outgoing>>,
}

impl Transport for Fake {
    fn send(
        &self,
        msg: Outgoing,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<u16, PushError>> + Send + '_>>
    {
        Box::pin(async move {
            self.sent.lock().unwrap().push(msg);
            Ok(201)
        })
    }
}

fn push(tag: &str) -> (PushService, Arc<Fake>, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("melissa-web-push-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let fake = Arc::new(Fake::default());
    (
        PushService::with_transport(&dir, fake.clone()).unwrap(),
        fake,
        dir,
    )
}

/// A browser's subscription JSON (a real P-256 point, 16-byte auth).
fn subscription(endpoint: &str) -> Value {
    use ring::{agreement, rand::SystemRandom};
    let k = agreement::EphemeralPrivateKey::generate(&agreement::ECDH_P256, &SystemRandom::new())
        .unwrap();
    serde_json::json!({
        "endpoint": endpoint,
        "keys": {
            "p256dh": URL_SAFE_NO_PAD.encode(k.compute_public_key().unwrap().as_ref()),
            "auth": URL_SAFE_NO_PAD.encode([7u8; 16]),
        }
    })
}

async fn call(
    app: &Router,
    s: &melissa_auth::NewSession,
    uri: &str,
    body: Value,
) -> (StatusCode, String) {
    let mut req = as_(s, "POST", uri)
        .body(Body::from(body.to_string()))
        .unwrap();
    req.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("application/json"),
    );
    let (status, _, body) = send(app, req).await;
    (status, body)
}

const FCM: &str = "https://fcm.googleapis.com/fcm/send/abc";

#[tokio::test]
async fn the_service_worker_is_served_at_the_root_without_a_session() {
    let b = TestBox::new();
    let (status, headers, body) = send(&b.app, get("/sw.js")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(headers[header::CONTENT_TYPE]
        .to_str()
        .unwrap()
        .starts_with("text/javascript"));
    assert_eq!(headers["service-worker-allowed"], "/");
    assert_eq!(headers[header::CACHE_CONTROL], "no-cache");
    assert!(body.contains("showNotification") && body.contains("notificationclick"));
}

#[tokio::test]
async fn people_turn_notifications_on_for_their_own_browser() {
    let (service, fake, dir) = push("routes");
    let b = TestBox::with(
        Settings::detached_with_push(service.clone()),
        false,
        |_, _| Vec::new(),
    );

    // The Account page has the row, every state rendered, ready for melissa.js.
    let req = as_(&b.owner, "GET", "/settings/account")
        .body(Body::empty())
        .unwrap();
    let (status, _, page) = send(&b.app, req).await;
    assert_eq!(status, StatusCode::OK);
    assert!(page.contains("This device") && page.contains("Notifications on this device"));
    assert!(page.contains("data-push=\"ready\""));
    for state in ["off", "asking", "on", "blocked", "https", "unsupported"] {
        assert!(
            page.contains(&format!("data-push-state=\"{state}\"")),
            "{state}"
        );
    }
    assert!(
        page.contains("href=\"/settings/tailscale\""),
        "the owner gets the link"
    );

    // The key, then a subscription to a vendor's push service.
    let req = as_(&b.owner, "GET", "/ui/push/key")
        .body(Body::empty())
        .unwrap();
    let (status, _, key) = send(&b.app, req).await;
    assert_eq!(status, StatusCode::OK);
    let key: Value = serde_json::from_str(&key).unwrap();
    assert_eq!(key["key"], service.public_key());

    let (status, _) = call(&b.app, &b.owner, "/ui/push/subscribe", subscription(FCM)).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let owner_id = b.owner.view.person.id.clone();
    assert!(service.is_subscribed(&owner_id, FCM));
    // The same browser for another person: refused, never moved.
    let (status, body) = call(&b.app, &b.member, "/ui/push/subscribe", subscription(FCM)).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(body.contains("on for another person"), "{body}");
    assert!(service.is_subscribed(&owner_id, FCM));

    // Anything else is refused (no requests to the LAN or other hosts).
    for bad in [
        "https://192.168.1.1/x",
        "http://fcm.googleapis.com/x",
        "https://example.com/x",
    ] {
        let (status, _) = call(&b.app, &b.owner, "/ui/push/subscribe", subscription(bad)).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{bad}");
    }

    // Per person: the member's check says off for the owner's browser; their test is refused.
    let endpoint = serde_json::json!({ "endpoint": FCM });
    let (_, on) = call(&b.app, &b.owner, "/ui/push/check", endpoint.clone()).await;
    assert_eq!(serde_json::from_str::<Value>(&on).unwrap()["on"], true);
    let (_, on) = call(&b.app, &b.member, "/ui/push/check", endpoint.clone()).await;
    assert_eq!(serde_json::from_str::<Value>(&on).unwrap()["on"], false);
    let (status, _) = call(&b.app, &b.member, "/ui/push/test", endpoint.clone()).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Send a test: one encrypted message to that browser.
    let (status, _) = call(&b.app, &b.owner, "/ui/push/test", endpoint.clone()).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let sent = fake.sent.lock().unwrap().clone();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].endpoint, FCM);
    assert!(sent[0].authorization.starts_with("vapid t="));
    // Again right away: one test per browser every 10 s.
    let (status, _) = call(&b.app, &b.owner, "/ui/push/test", endpoint.clone()).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(fake.sent.lock().unwrap().len(), 1);

    // Turn off.
    let (status, _) = call(&b.app, &b.owner, "/ui/push/unsubscribe", endpoint).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(!service.is_subscribed(&owner_id, FCM));
    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test]
async fn push_calls_need_a_session_and_this_site() {
    let (service, _, dir) = push("gate");
    let b = TestBox::with(
        Settings::detached_with_push(service.clone()),
        false,
        |_, _| Vec::new(),
    );
    // No session.
    let req = axum::http::Request::post("/ui/push/subscribe")
        .header(header::HOST, "melissa.example.com")
        .header(header::CONTENT_TYPE, "application/json")
        .header("sec-fetch-site", "same-origin")
        .body(Body::from(subscription(FCM).to_string()))
        .unwrap();
    let (status, headers, _) = send(&b.app, req).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert!(headers[header::LOCATION]
        .to_str()
        .unwrap()
        .starts_with("/login"));
    // Another site.
    let mut req = as_(&b.owner, "POST", "/ui/push/subscribe")
        .body(Body::from(subscription(FCM).to_string()))
        .unwrap();
    req.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("application/json"),
    );
    req.headers_mut().insert(
        "sec-fetch-site",
        header::HeaderValue::from_static("cross-site"),
    );
    let (status, _, _) = send(&b.app, req).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(service.devices(&b.owner.view.person.id), 0);
    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test]
async fn a_new_needs_attention_item_goes_to_the_owners_browsers_once() {
    let (service, fake, dir) = push("attention");
    let auth = crate::auth::Auth::in_memory().with_cost(melissa_auth::Cost::Test);
    let (code, _) = auth.setup_code().unwrap().unwrap();
    let owner = auth
        .claim(&code, "ana", "owner-password", "test", "Test")
        .unwrap();
    let sub: melissa_push::Subscription = serde_json::from_value(subscription(FCM)).unwrap();
    service
        .subscribe(&owner.view.person.id, sub, "Firefox on Linux")
        .unwrap();
    let settings = Settings::detached_with_push(service);
    let (_, mcp, lead) = lead_parts(None, false);
    let ui = crate::ui::Ui::new(
        lead.clone(),
        crate::state::ClusterCache::new(mcp, Some(lead)),
        settings.clone(),
    )
    .with_auth(auth);
    settings.attention().install_refused(
        &crate::attention::InstallRefused {
            app: "nextcloud".into(),
            needed: 20 << 30,
            free: 12 << 30,
            total: 466 << 30,
            drive: None,
            update: false,
        },
        crate::attention::now_secs(),
    );
    // The check doesn't wait for the sends; the test does.
    ui.check_attention()
        .await
        .expect("something to notify")
        .await
        .unwrap();
    {
        let sent = fake.sent.lock().unwrap();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].endpoint, FCM);
        // Encrypted for the browser: the words aren't on the wire in the clear.
        assert!(!String::from_utf8_lossy(&sent[0].body).contains("Nextcloud"));
    }
    // The next check: nothing new, nothing sent.
    assert!(ui.check_attention().await.is_none());
    assert_eq!(fake.sent.lock().unwrap().len(), 1);
    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test]
async fn without_web_push_the_row_says_so() {
    let b = TestBox::new();
    let req = as_(&b.member, "GET", "/settings/account")
        .body(Body::empty())
        .unwrap();
    let (_, _, page) = send(&b.app, req).await;
    assert!(page.contains("Not available on this Melissa right now."));
    assert!(!page.contains("data-push=\"ready\""));
    let req = as_(&b.member, "GET", "/ui/push/key")
        .body(Body::empty())
        .unwrap();
    assert_eq!(send(&b.app, req).await.0, StatusCode::SERVICE_UNAVAILABLE);
}
