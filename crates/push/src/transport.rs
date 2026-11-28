//! Where a push message goes: only the browser vendors' push services (owner-approved
//! third-party calls, docs/PLAN.md section 6), checked when a subscription is saved and again
//! before every request, so a crafted subscription can't make Melissa call anything else on
//! the network (no requests to the LAN, loopback or other hosts).
//!
//! The real client is hyper + rustls with the system's root certificates (already in the
//! build): HTTPS only, HTTP/1.1, no redirects, [`TIMEOUT`], at most [`MAX_BODY`] of answer.

use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited};
use hyper::{header, Method, Request, Uri};
use hyper_rustls::{HttpsConnector, HttpsConnectorBuilder};
use hyper_util::{
    client::legacy::{connect::HttpConnector, Client},
    rt::TokioExecutor,
};

use crate::PushError;

/// Push services a subscription may point at: exact hosts, and `*.`-suffixes.
pub const ALLOWED_HOSTS: &[&str] = &[
    // Chrome, Edge on Android, other Chromium browsers.
    "fcm.googleapis.com",
    // Firefox.
    "updates.push.services.mozilla.com",
    // Safari (macOS, iOS home-screen web apps).
    "*.push.apple.com",
    // Edge on Windows.
    "*.notify.windows.com",
];
pub const TIMEOUT: Duration = Duration::from_secs(10);
pub const MAX_BODY: usize = 16 * 1024;
/// The longest endpoint URL accepted.
pub const MAX_ENDPOINT: usize = 1024;

/// The endpoint's origin (`https://host`, the VAPID audience) if it is an allowed push
/// service on the default port, else why not.
pub fn check_endpoint(endpoint: &str) -> Result<String, PushError> {
    if endpoint.len() > MAX_ENDPOINT || endpoint.chars().any(|c| c.is_control()) {
        return Err(PushError::NotAllowed);
    }
    let uri: Uri = endpoint.parse().map_err(|_| PushError::NotAllowed)?;
    let host = uri
        .host()
        .ok_or(PushError::NotAllowed)?
        .to_ascii_lowercase();
    let auth = uri.authority().map(|a| a.as_str()).unwrap_or("");
    let ok = uri.scheme_str() == Some("https")
        && uri.port_u16().is_none_or(|p| p == 443)
        && !auth.contains('@')
        && host_allowed(&host);
    if ok {
        Ok(format!("https://{host}"))
    } else {
        Err(PushError::NotAllowed)
    }
}

fn host_allowed(host: &str) -> bool {
    ALLOWED_HOSTS.iter().any(|a| match a.strip_prefix("*.") {
        Some(suffix) => host
            .strip_suffix(suffix)
            .is_some_and(|label| label.ends_with('.') && label.len() > 1 && valid_labels(label)),
        None => host == *a,
    })
}

/// `wns2-by3p.` and the like: DNS labels only.
fn valid_labels(prefix: &str) -> bool {
    prefix
        .strip_suffix('.')
        .unwrap_or(prefix)
        .split('.')
        .all(|l| !l.is_empty() && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
}

/// One push message, ready to send.
#[derive(Debug, Clone)]
pub struct Outgoing {
    pub endpoint: String,
    pub authorization: String,
    pub body: Vec<u8>,
    /// Seconds the push service keeps it for an offline browser.
    pub ttl: u32,
    /// `normal` or `high`.
    pub urgency: &'static str,
}

/// Sends one push message; the answer's status code. Tests use a fake.
pub trait Transport: Send + Sync {
    fn send(
        &self,
        msg: Outgoing,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<u16, PushError>> + Send + '_>>;
}

/// The real client.
#[derive(Clone)]
pub struct Https {
    client: Client<HttpsConnector<HttpConnector>, Full<Bytes>>,
}

impl Https {
    pub fn new() -> Result<Self, PushError> {
        let connector = HttpsConnectorBuilder::new()
            .with_native_roots()
            .map_err(|e| PushError::Io(format!("no root certificates: {e}")))?
            .https_only()
            .enable_http1()
            .build();
        Ok(Self {
            client: Client::builder(TokioExecutor::new()).build(connector),
        })
    }

    async fn call(&self, msg: Outgoing) -> Result<u16, PushError> {
        check_endpoint(&msg.endpoint)?;
        let uri: Uri = msg.endpoint.parse().map_err(|_| PushError::NotAllowed)?;
        let mut auth = header::HeaderValue::from_str(&msg.authorization)
            .map_err(|_| PushError::Crypto("authorization"))?;
        auth.set_sensitive(true);
        let request = Request::builder()
            .method(Method::POST)
            .uri(uri)
            .header(header::USER_AGENT, "melissa")
            .header(header::AUTHORIZATION, auth)
            .header(header::CONTENT_TYPE, "application/octet-stream")
            .header(header::CONTENT_ENCODING, "aes128gcm")
            .header("ttl", msg.ttl.to_string())
            .header("urgency", msg.urgency)
            .body(Full::new(Bytes::from(msg.body)))
            .map_err(|_| PushError::NotAllowed)?;
        let work = async {
            let res = self
                .client
                .request(request)
                .await
                .map_err(|e| PushError::Io(format!("couldn't reach the push service: {e}")))?;
            let status = res.status().as_u16();
            // Read (and drop) a bounded answer so the connection can be reused.
            let _ = Limited::new(res.into_body(), MAX_BODY).collect().await;
            Ok(status)
        };
        tokio::time::timeout(TIMEOUT, work)
            .await
            .map_err(|_| PushError::Io("the push service didn't answer in time".into()))?
    }
}

impl Transport for Https {
    fn send(
        &self,
        msg: Outgoing,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<u16, PushError>> + Send + '_>>
    {
        Box::pin(self.call(msg))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_vendors_push_services_are_allowed() {
        for ok in [
            "https://fcm.googleapis.com/fcm/send/abc:def",
            "https://updates.push.services.mozilla.com/wpush/v2/gAAAA",
            "https://web.push.apple.com/QGm2",
            "https://wns2-by3p.notify.windows.com/w/?token=x",
            "https://FCM.googleapis.com:443/x",
        ] {
            assert!(check_endpoint(ok).is_ok(), "{ok}");
        }
        assert_eq!(
            check_endpoint("https://web.push.apple.com/x").unwrap(),
            "https://web.push.apple.com"
        );
        for bad in [
            "http://fcm.googleapis.com/x",
            "https://fcm.googleapis.com:8443/x",
            "https://fcm.googleapis.com.evil.example/x",
            "https://evilfcm.googleapis.com/x",
            "https://push.apple.com/x",
            "https://.push.apple.com/x",
            "https://a..push.apple.com/x",
            "https://user@fcm.googleapis.com/x",
            "https://127.0.0.1/x",
            "https://192.168.1.10/x",
            "https://localhost/x",
            "https://example.com/x",
            "file:///etc/passwd",
            "not a url",
            "",
        ] {
            assert!(check_endpoint(bad).is_err(), "{bad}");
        }
        let long = format!("https://fcm.googleapis.com/{}", "a".repeat(MAX_ENDPOINT));
        assert!(check_endpoint(&long).is_err());
    }
}
