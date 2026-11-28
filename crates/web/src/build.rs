//! Which build a page came from, so an open tab never mixes markup from one build with the CSS
//! and scripts of another (2026-11-28, DECISIONS "Versioned assets and stale tabs").
//!
//! - [`ID`] names this build: a hash of the release version and every embedded asset, so two
//!   builds with different assets (or versions) always differ, development builds included.
//! - Pages link the assets at `/assets/<id>/<path>` ([`asset_url`]), cached for good: a new
//!   build is a new URL. The plain `/assets/<path>` still serves (bookmarks, the service
//!   worker's icon, pages from before this).
//! - Every page carries the id (`<meta name="melissa-build">`); melissa.js sends it with each
//!   htmx request ([`HEADER`]). A request from another build gets `HX-Refresh: true`
//!   ([`layer`]): htmx reloads the page, unless there is text not sent yet, when melissa.js shows
//!   the update notice instead. The chat's stream names the build when it connects, so a tab
//!   that reconnects after an update finds out too.

use std::sync::LazyLock;

use axum::{
    extract::Request,
    http::{HeaderName, HeaderValue},
    middleware::Next,
    response::Response,
};
use sha2::{Digest, Sha256};

/// The request header with the page's build id (melissa.js sets it on htmx requests), also on
/// the answer to a request from another build.
pub(crate) const HEADER: HeaderName = HeaderName::from_static("x-melissa-build");

/// Hex digits in an id.
const ID_LEN: usize = 16;

/// This build's id: the first 16 hex digits of a SHA-256 over the version and the embedded
/// assets (by path, in order).
pub(crate) static ID: LazyLock<String> = LazyLock::new(|| {
    let mut paths: Vec<_> = crate::Assets::iter().collect();
    paths.sort();
    let mut h = Sha256::new();
    h.update(melissa_version::BUILD.as_bytes());
    for path in paths {
        if let Some(file) = crate::Assets::get(&path) {
            h.update((path.len() as u64).to_le_bytes());
            h.update(path.as_bytes());
            h.update(file.metadata.sha256_hash());
        }
    }
    h.finalize()
        .iter()
        .take(ID_LEN / 2)
        .map(|b| format!("{b:02x}"))
        .collect()
});

/// The URL of an embedded asset (`melissa.css`, `fonts/...`) for this build.
pub(crate) fn asset_url(path: &str) -> String {
    format!("/assets/{}/{path}", *ID)
}

/// `<id>/<path>` split into the id and the path, when it starts with something shaped like an
/// id (any build's, so a stale tab's links still serve).
pub(crate) fn split_versioned(path: &str) -> Option<(&str, &str)> {
    let (id, rest) = path.split_once('/')?;
    (id.len() == ID_LEN && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
        .then_some((id, rest))
}

/// Whether an htmx request comes from a page of another build: its id differs, or it has none
/// (a page from before ids, whose script doesn't send one). Not htmx: never.
fn stale(req: &Request) -> bool {
    let h = req.headers();
    crate::is_htmx(h)
        // A history restore asks for a whole page: that page is current anyway.
        && !h.contains_key("hx-history-restore-request")
        && h.get(&HEADER).is_none_or(|v| v.as_bytes() != ID.as_bytes())
}

/// Middleware: the request runs as usual (what it did stays done), and a page of another build
/// is told to reload (`HX-Refresh: true`, with this build's id so melissa.js knows why).
pub(crate) async fn layer(req: Request, next: Next) -> Response {
    let stale = stale(&req);
    let mut res = next.run(req).await;
    if stale {
        let h = res.headers_mut();
        h.insert(
            HeaderName::from_static("hx-refresh"),
            HeaderValue::from_static("true"),
        );
        if let Ok(v) = HeaderValue::from_str(&ID) {
            h.insert(HEADER, v);
        }
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn id_is_hex_of_its_length() {
        assert_eq!(ID.len(), ID_LEN);
        assert_eq!(
            split_versioned(&format!("{}/melissa.css", *ID)),
            Some((ID.as_str(), "melissa.css"))
        );
    }

    #[test]
    fn only_id_shaped_prefixes_are_versions() {
        assert_eq!(split_versioned("melissa.css"), None);
        assert_eq!(split_versioned("fonts/Atkinson.woff2"), None);
        assert_eq!(split_versioned("logos/cline.svg"), None);
        assert_eq!(
            split_versioned("0123456789abcdef/fonts/x.woff2"),
            Some(("0123456789abcdef", "fonts/x.woff2"))
        );
        assert_eq!(split_versioned("0123456789ABCDEF/melissa.css"), None);
    }
}
