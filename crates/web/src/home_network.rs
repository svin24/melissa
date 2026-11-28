//! Home network HTTPS (MVP item 3) and app links by name (MVP item 4), 2026-11-28: the
//! server's side of `melissa_settings::home_network`.
//!
//! - **Listeners** ([`spawn`]): while the owner has it on and root's helper opened the ports
//!   with a certificate in place ([`HomeNetworkControl::serving`]), Melissa listens on
//!   0.0.0.0:7383 (HTTPS, TLS terminated here with rustls) and 0.0.0.0:7380 (plain HTTP, the
//!   certificate page only). Both close when it is turned off. The leaf certificate is read
//!   again when root replaces it (a new LAN address, renewal).
//! - **The certificate page** (`GET /certificate[?device=]`, `GET /certificate/ca.crt`,
//!   `GET /certificate/check.svg`): public, read-only, no data beyond the CA's public
//!   certificate and its fingerprint. On the main router too (Settings' "Show the steps here").
//!   The plain listener serves nothing else (and the assets); no state-changing routes.
//! - **Apps by name** ([`apps_layer`]): on the HTTPS listener, `<app>.<name>.local` (marked by
//!   the front layer) is passed to that app's NodePort on 127.0.0.1 (only a port in the app
//!   range, `FIRST_PORT..=LAST_PORT`), only while "Apps open to" is Home network in force; the
//!   TLS server name must match the Host (front layer). WebSocket tunnels hold a connection
//!   slot and are closed when the switch goes off or "Apps open to" narrows.
//! - **Cookies through the proxy**: Melissa's own cookies (`melissa_*`, with or without a
//!   `__Host-`/`__Secure-` prefix: the session and the looks) are taken out of the Cookie
//!   header an app gets, and every Set-Cookie from an app loses its Domain attribute, so the
//!   cookies an app sets through the proxy are host-only on its own name: never sent to
//!   Melissa or to another app. Not covered: script in an app's page can still set a cookie
//!   for `.<name>.local` itself (`document.cookie`), and `*.<name>.local` is one site for
//!   SameSite. Melissa's session cookie over HTTPS is `__Host-` (host-only, and a cookie with a
//!   Domain can't take its name), so such a cookie can at most change a look preference.

use std::{
    net::{Ipv4Addr, SocketAddr},
    sync::{Arc, Mutex},
    time::{Duration, SystemTime},
};

use axum::{
    body::Body,
    extract::{ConnectInfo, Query, Request, State},
    http::{header, HeaderMap, HeaderValue, StatusCode, Uri},
    middleware::{self, Next},
    response::{IntoResponse, Redirect, Response},
    routing::get,
    Router,
};
use maud::Markup;
use melissa_settings::{
    app_access::{AppAccess, AppAccessControl, FIRST_PORT, LAST_PORT},
    home_network::{HomeNetworkControl, CERT_PAGE, HTTPS_PORT, HTTP_PORT},
};
use serde::Deserialize;

use crate::{
    components::{self, CertCheck, CertPage, DeviceChoice},
    front::{AppHost, Front, TlsSni},
    state::Apps,
    ui::Ui,
};

/// The CA certificate (DER), public.
pub const CA_URL: &str = "/certificate/ca.crt";
/// A tiny image "Check it works" loads from the HTTPS address: it loads only where the
/// browser trusts the certificate.
pub const CHECK_URL: &str = "/certificate/check.svg";
/// At most this many connections at once on each listener.
const MAX_CONNECTIONS: usize = 256;
/// The TLS handshake must finish within this.
const HANDSHAKE: Duration = Duration::from_secs(10);
/// How often the listeners look at the state without being told (and the certificate's
/// address and expiry are checked: every [`REFRESH_EVERY`]).
const LOOK_EVERY: Duration = Duration::from_secs(30);
const REFRESH_EVERY: Duration = Duration::from_secs(600);
/// How often open WebSocket tunnels are checked against the switch and "Apps open to".
const TUNNEL_CHECK: Duration = Duration::from_secs(2);

// --- The certificate page ---------------------------------------------------------------------

/// The devices the page has steps for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Device {
    Android,
    Iphone,
    Windows,
    Macos,
    Linux,
}

impl Device {
    const ALL: [Self; 5] = [
        Self::Android,
        Self::Iphone,
        Self::Windows,
        Self::Macos,
        Self::Linux,
    ];

    fn key(self) -> &'static str {
        match self {
            Self::Android => "android",
            Self::Iphone => "iphone",
            Self::Windows => "windows",
            Self::Macos => "macos",
            Self::Linux => "linux",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Android => "Android",
            Self::Iphone => "iPhone",
            Self::Windows => "Windows",
            Self::Macos => "macOS",
            Self::Linux => "Linux",
        }
    }

    fn phone(self) -> bool {
        matches!(self, Self::Android | Self::Iphone)
    }

    fn parse(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|d| d.key() == key)
    }

    /// A guess from the browser (never stored).
    pub(crate) fn guess(user_agent: &str) -> Self {
        let ua = user_agent.to_ascii_lowercase();
        if ua.contains("iphone") || ua.contains("ipad") || ua.contains("ipod") {
            Self::Iphone
        } else if ua.contains("android") {
            Self::Android
        } else if ua.contains("windows") {
            Self::Windows
        } else if ua.contains("mac os x") || ua.contains("macintosh") {
            Self::Macos
        } else {
            Self::Linux
        }
    }

    /// The steps (owner-reviewed copy, board 4b) and the note on other browsers.
    pub(crate) fn steps(self, name: &str) -> (Vec<String>, String) {
        let file = format!("{name}-ca.crt");
        let (steps, note): ([String; 4], String) = match self {
            Self::Android => (
                [
                    "Download Melissa's certificate.".into(),
                    "Open Settings → Security and privacy → More security settings → Install a \
                     certificate → CA certificate, then \u{201c}Install anyway\u{201d}."
                        .into(),
                    format!("Pick {file} from Downloads."),
                    "Come back here and tap Check it works.".into(),
                ],
                "Chrome uses it. Firefox: Settings → About Firefox, tap the logo 5 times → \
                 Secret settings → \u{201c}Use third party CA certificates\u{201d}. Some apps \
                 ignore your certificates."
                    .into(),
            ),
            Self::Iphone => (
                [
                    "Download Melissa's certificate and tap Allow.".into(),
                    format!(
                        "Open Settings → General → VPN and Device Management → Melissa {name} → \
                         Install."
                    ),
                    format!(
                        "Open Settings → General → About → Certificate Trust Settings and turn \
                         on Melissa {name}."
                    ),
                    "Come back here and tap Check it works.".into(),
                ],
                "Safari and every browser on iPhone use it once step 3 is done. Without step 3 \
                 the profile is installed but not trusted."
                    .into(),
            ),
            Self::Windows => (
                [
                    "Download Melissa's certificate.".into(),
                    "Open the file → Install Certificate → Current User → \u{201c}Place all \
                     certificates in\u{201d}: Trusted Root Certification Authorities → Finish → \
                     Yes."
                        .into(),
                    "Close and open your browser again.".into(),
                    "Come back here and click Check it works.".into(),
                ],
                "Edge and Chrome use it. Firefox: Settings → Privacy and security → \
                 Certificates → View Certificates → Authorities → Import."
                    .into(),
            ),
            Self::Macos => (
                [
                    "Download Melissa's certificate.".into(),
                    "Open the file. Keychain Access adds it to \u{201c}login\u{201d}.".into(),
                    format!(
                        "Double-click \u{201c}Melissa {name}\u{201d} → Trust → \u{201c}When using \
                         this certificate\u{201d}: Always Trust. Close it and enter your Mac \
                         password."
                    ),
                    "Come back here and click Check it works.".into(),
                ],
                "Safari and Chrome use it. Firefox: Settings → Privacy and security → \
                 Certificates → View Certificates → Authorities → Import."
                    .into(),
            ),
            Self::Linux => (
                [
                    "Download Melissa's certificate.".into(),
                    "In Firefox or Chrome: Settings → Privacy and security → Certificates → \
                     Authorities → Import, and tick \u{201c}Trust this certificate to identify \
                     websites\u{201d}."
                        .into(),
                    format!(
                        "For every app on this computer instead (Fedora): sudo trust anchor {file}"
                    ),
                    "Come back here and click Check it works.".into(),
                ],
                "Debian or Ubuntu: copy it to /usr/local/share/ca-certificates/ and run sudo \
                 update-ca-certificates."
                    .into(),
            ),
        };
        (steps.into(), note)
    }
}

#[derive(Deserialize, Default)]
pub(crate) struct CertQuery {
    device: Option<String>,
}

fn not_here() -> Response {
    (StatusCode::NOT_FOUND, crate::pages::not_found()).into_response()
}

/// The certificate page's content for `home` (pure, for tests).
pub(crate) fn cert_page(home: &HomeNetworkControl, device: Device) -> Markup {
    let view = home.view();
    let name = home.name();
    let host = home.host();
    let (steps, note) = device.steps(name);
    let hrefs: Vec<(Device, String)> = Device::ALL
        .into_iter()
        .map(|d| (d, format!("{CERT_PAGE}?device={}", d.key())))
        .collect();
    let devices: Vec<DeviceChoice<'_>> = hrefs
        .iter()
        .map(|(d, href)| DeviceChoice {
            label: d.label(),
            href,
            current: *d == device,
        })
        .collect();
    let image = format!("{}{CHECK_URL}", view.address);
    let body = components::cert_page_body(&CertPage {
        name,
        host: &host,
        kind: if device.phone() { "phone" } else { "computer" },
        device: device.label(),
        devices: &devices,
        steps: &steps,
        note: &note,
        fingerprint: view.fingerprint.as_deref(),
        download: CA_URL,
        check: CertCheck {
            image: &image,
            open: &view.address,
        },
    });
    components::page("Melissa's certificate", body)
}

async fn certificate(
    State(home): State<Option<HomeNetworkControl>>,
    headers: HeaderMap,
    Query(q): Query<CertQuery>,
) -> Response {
    let Some(home) = home.filter(HomeNetworkControl::serving) else {
        return not_here();
    };
    let device = q
        .device
        .as_deref()
        .and_then(Device::parse)
        .unwrap_or_else(|| {
            Device::guess(
                headers
                    .get(header::USER_AGENT)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or_default(),
            )
        });
    let mut res = cert_page(&home, device).into_response();
    // "Check it works" loads one image from the HTTPS address: this page only.
    let csp = format!(
        "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' {}; \
         connect-src 'self'; frame-ancestors 'none'; form-action 'self'; base-uri 'none'",
        home.https_url(&home.host())
    );
    if let Ok(v) = HeaderValue::from_str(&csp) {
        res.headers_mut().insert(header::CONTENT_SECURITY_POLICY, v);
    }
    res.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    res
}

async fn ca_certificate(State(home): State<Option<HomeNetworkControl>>) -> Response {
    let Some(home) = home.filter(HomeNetworkControl::serving) else {
        return not_here();
    };
    let Some(der) = home.ca_der() else {
        return not_here();
    };
    let disposition = format!("attachment; filename=\"{}-ca.crt\"", home.name());
    let mut res = (
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/x-x509-ca-cert"),
            ),
            (header::CACHE_CONTROL, HeaderValue::from_static("no-cache")),
        ],
        der,
    )
        .into_response();
    if let Ok(v) = HeaderValue::from_str(&disposition) {
        res.headers_mut().insert(header::CONTENT_DISPOSITION, v);
    }
    res
}

/// One transparent pixel: loads only where the browser trusts the certificate.
async fn check_image() -> Response {
    (
        [
            (header::CONTENT_TYPE, "image/svg+xml"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="1" height="1"/>"#,
    )
        .into_response()
}

/// The certificate routes (public), for the main router and the plain listener.
pub(crate) fn cert_routes(home: Option<HomeNetworkControl>) -> Router {
    Router::new()
        .route(CERT_PAGE, get(certificate))
        .route(CA_URL, get(ca_certificate))
        .route(CHECK_URL, get(check_image))
        .with_state(home)
}

/// The plain listener's whole router: the certificate page, the assets, `/` to the page.
fn plain_router(home: HomeNetworkControl) -> Router {
    let app = cert_routes(Some(home.clone()))
        .route("/", get(|| async { Redirect::to(CERT_PAGE) }))
        .route("/assets/{*path}", get(crate::asset))
        .fallback(|| async { not_here() })
        .layer(middleware::from_fn(crate::looks::layer))
        .layer(middleware::from_fn(crate::security));
    crate::front::wrap(app, Front::cert_page(home))
}

// --- Apps by name -----------------------------------------------------------------------------

/// On the HTTPS listener: a request for `<app>.<name>.local` goes to that app (the rest
/// passes on to Melissa).
pub(crate) async fn apps_layer(State(ui): State<Ui>, req: Request, next: Next) -> Response {
    let Some(AppHost(app)) = req.extensions().get::<AppHost>().cloned() else {
        return next.run(req).await;
    };
    let open = ui
        .settings
        .app_access()
        .map(|c| c.view().for_links())
        .unwrap_or_default();
    if open != AppAccess::HomeNetwork {
        return (
            StatusCode::FORBIDDEN,
            crate::pages::error_page(
                "Not open to the home network",
                "Apps open to this device or the tailnet only. The owner can change it in \
                 Settings → Apps.",
            ),
        )
            .into_response();
    }
    let snap = ui.cluster.get().await;
    let port = match &snap.apps {
        Apps::Known { installed } => installed
            .iter()
            .find(|a| a.name == app)
            .and_then(|a| a.port),
        _ => None,
    };
    let node_port = port.and_then(|p| node_port(p, ui.settings.app_port_offset()));
    let Some(node_port) = node_port else {
        return (
            StatusCode::NOT_FOUND,
            crate::pages::error_page("No such app", "No app with a web page has this name."),
        )
            .into_response();
    };
    proxy(req, node_port).await
}

/// The NodePort inside for an app's host `port`: only in the app range, never Melissa's own
/// ports or k3s's.
fn node_port(port: u16, offset: i32) -> Option<u16> {
    u16::try_from(i32::from(port) - offset)
        .ok()
        .filter(|p| (FIRST_PORT..=LAST_PORT).contains(p))
}

/// Headers that belong to one connection (RFC 9110 7.6.1), not passed on.
const HOP_BY_HOP: &[&str] = &[
    "connection",
    "keep-alive",
    "proxy-connection",
    "te",
    "trailer",
    "transfer-encoding",
    "proxy-authorization",
    "proxy-authenticate",
];

fn upgrade_of(headers: &HeaderMap) -> Option<HeaderValue> {
    let wants = headers
        .get(header::CONNECTION)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| {
            v.split(',')
                .any(|t| t.trim().eq_ignore_ascii_case("upgrade"))
        });
    wants
        .then(|| headers.get(header::UPGRADE).cloned())
        .flatten()
}

fn strip_hop_by_hop(headers: &mut HeaderMap) {
    // Names listed in Connection are hop-by-hop too.
    let listed: Vec<String> = headers
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(|t| t.trim().to_ascii_lowercase())
        .filter(|t| !t.is_empty())
        .collect();
    for name in HOP_BY_HOP
        .iter()
        .copied()
        .chain(listed.iter().map(String::as_str))
    {
        headers.remove(name);
    }
    headers.remove(header::UPGRADE);
}

/// One of Melissa's own cookies (the session, the looks), with or without a name prefix.
fn melissa_cookie(name: &str) -> bool {
    let name = name.trim();
    let bare = name
        .strip_prefix("__Host-")
        .or_else(|| name.strip_prefix("__Secure-"))
        .unwrap_or(name);
    bare.starts_with("melissa_")
}

/// The Cookie header an app gets: without Melissa's cookies (gone when none is left).
fn strip_melissa_cookies(headers: &mut HeaderMap) {
    let kept: Vec<String> = headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .map(str::trim)
        .filter(|pair| !pair.is_empty())
        .filter(|pair| !melissa_cookie(pair.split('=').next().unwrap_or_default()))
        .map(str::to_string)
        .collect();
    headers.remove(header::COOKIE);
    if let Ok(v) = HeaderValue::from_str(&kept.join("; ")) {
        if !kept.is_empty() {
            headers.insert(header::COOKIE, v);
        }
    }
}

/// Every Set-Cookie from an app made host-only (its Domain attribute dropped): a cookie set
/// through the proxy stays on the app's own name.
fn host_only_cookies(headers: &mut HeaderMap) {
    let cookies: Vec<HeaderValue> = headers
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|v| {
            // Not text: dropped rather than passed on unread.
            let text = v.to_str().ok()?;
            let parts: Vec<&str> = text
                .split(';')
                .enumerate()
                .filter(|(i, attr)| {
                    *i == 0
                        || !attr
                            .split('=')
                            .next()
                            .unwrap_or_default()
                            .trim()
                            .eq_ignore_ascii_case("domain")
                })
                .map(|(_, a)| a)
                .collect();
            HeaderValue::from_str(&parts.join(";")).ok()
        })
        .collect();
    headers.remove(header::SET_COOKIE);
    for c in cookies {
        headers.append(header::SET_COOKIE, c);
    }
}

/// A connection's place among [`MAX_CONNECTIONS`]. Every request carries a clone, so a
/// WebSocket tunnel keeps the place after its connection hands over.
#[derive(Clone)]
struct Slot(#[allow(dead_code)] Arc<tokio::sync::OwnedSemaphorePermit>);

/// A listener's WebSocket tunnels to apps, closed together ([`Tunnels::close`]) when the
/// switch goes off or "Apps open to" narrows.
#[derive(Clone, Default)]
struct Tunnels(Arc<Mutex<tokio::task::JoinSet<()>>>);

impl Tunnels {
    fn set(&self) -> std::sync::MutexGuard<'_, tokio::task::JoinSet<()>> {
        let mut set = self.0.lock().unwrap_or_else(|e| e.into_inner());
        while set.try_join_next().is_some() {}
        set
    }

    fn spawn(&self, task: impl std::future::Future<Output = ()> + Send + 'static) {
        self.set().spawn(task);
    }

    fn len(&self) -> usize {
        self.set().len()
    }

    fn close(&self) {
        self.set().abort_all();
    }
}

/// Open tunnels may stay while the listener serves and apps are open to the home network.
fn tunnels_may_stay(serving: bool, access: Option<&AppAccessControl>) -> bool {
    serving && access.is_some_and(|a| a.view().for_links() == AppAccess::HomeNetwork)
}

type Client =
    hyper_util::client::legacy::Client<hyper_util::client::legacy::connect::HttpConnector, Body>;

fn client() -> &'static Client {
    static CLIENT: std::sync::OnceLock<Client> = std::sync::OnceLock::new();
    CLIENT.get_or_init(|| {
        hyper_util::client::legacy::Client::builder(hyper_util::rt::TokioExecutor::new())
            .build_http()
    })
}

/// Pass the request to 127.0.0.1:`port` with the browser's Host, and say it came over HTTPS
/// from the visitor's address. Upgrades (WebSocket) are carried through.
async fn proxy(mut req: Request, port: u16) -> Response {
    let peer = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|c| c.0.ip());
    let host = req.headers().get(header::HOST).cloned();
    let upgrade = upgrade_of(req.headers());
    let slot = req.extensions().get::<Slot>().cloned();
    let tunnels = req.extensions().get::<Tunnels>().cloned();
    if upgrade.is_some() && tunnels.is_none() {
        // Only the listener tracks tunnels (and closes them).
        return StatusCode::BAD_REQUEST.into_response();
    }
    let path = req
        .uri()
        .path_and_query()
        .map_or("/", |p| p.as_str())
        .to_string();
    let Ok(uri) = format!("http://127.0.0.1:{port}{path}").parse::<Uri>() else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let downstream = upgrade.is_some().then(|| hyper::upgrade::on(&mut req));
    let (mut parts, body) = req.into_parts();
    parts.uri = uri;
    parts.version = axum::http::Version::HTTP_11;
    let h = &mut parts.headers;
    strip_hop_by_hop(h);
    strip_melissa_cookies(h);
    h.remove(crate::front::VIA);
    h.insert("x-forwarded-proto", HeaderValue::from_static("https"));
    if let Some(host) = host {
        h.insert("x-forwarded-host", host);
    }
    if let Some(ip) = peer.and_then(|ip| HeaderValue::from_str(&ip.to_string()).ok()) {
        h.insert("x-forwarded-for", ip);
    }
    if let Some(u) = &upgrade {
        h.insert(header::CONNECTION, HeaderValue::from_static("upgrade"));
        h.insert(header::UPGRADE, u.clone());
    }
    // Nothing of this server's request state goes along.
    parts.extensions = Default::default();
    let answer = match tokio::time::timeout(
        Duration::from_secs(60),
        client().request(Request::from_parts(parts, body)),
    )
    .await
    {
        Ok(Ok(r)) => r,
        Ok(Err(e)) => {
            tracing::debug!("app by name: {e}");
            return (
                StatusCode::BAD_GATEWAY,
                crate::pages::error_page("App not answering", "The app isn't answering right now."),
            )
                .into_response();
        }
        Err(_) => return StatusCode::GATEWAY_TIMEOUT.into_response(),
    };
    let mut answer = answer;
    if answer.status() == StatusCode::SWITCHING_PROTOCOLS {
        let (Some(downstream), Some(tunnels)) = (downstream, tunnels) else {
            return StatusCode::BAD_GATEWAY.into_response();
        };
        let upstream = hyper::upgrade::on(&mut answer);
        let (mut parts, _) = answer.into_parts();
        host_only_cookies(&mut parts.headers);
        tunnels.spawn(async move {
            // The connection's slot stays taken while the tunnel is open.
            let _slot = slot;
            let (Ok(down), Ok(up)) = (downstream.await, upstream.await) else {
                return;
            };
            let mut down = hyper_util::rt::TokioIo::new(down);
            let mut up = hyper_util::rt::TokioIo::new(up);
            let _ = tokio::io::copy_bidirectional(&mut down, &mut up).await;
        });
        let mut res = Response::from_parts(parts, Body::empty());
        // Keep Connection/Upgrade on a 101: they are the switch.
        res.headers_mut().remove(header::TRANSFER_ENCODING);
        return res;
    }
    let (mut parts, body) = answer.into_parts();
    strip_hop_by_hop(&mut parts.headers);
    host_only_cookies(&mut parts.headers);
    Response::from_parts(parts, Body::new(body))
}

// --- Listeners --------------------------------------------------------------------------------

/// The leaf certificate root's helper wrote, read again when the file changes.
struct Leaf {
    home: HomeNetworkControl,
    cache: Mutex<Option<(SystemTime, Arc<rustls::sign::CertifiedKey>)>>,
}

impl std::fmt::Debug for Leaf {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Leaf")
    }
}

impl Leaf {
    fn load(&self) -> Option<Arc<rustls::sign::CertifiedKey>> {
        use rustls::pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer};
        let (cert, key) = self.home.leaf_files();
        let modified = std::fs::metadata(&cert).and_then(|m| m.modified()).ok()?;
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((at, k)) = cache.as_ref() {
            if *at == modified {
                return Some(k.clone());
            }
        }
        let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_file_iter(&cert)
            .ok()?
            .collect::<Result<_, _>>()
            .ok()?;
        let key = PrivateKeyDer::from_pem_file(&key).ok()?;
        let signer = rustls::crypto::ring::sign::any_supported_type(&key).ok()?;
        let loaded = Arc::new(rustls::sign::CertifiedKey::new(certs, signer));
        *cache = Some((modified, loaded.clone()));
        Some(loaded)
    }
}

impl rustls::server::ResolvesServerCert for Leaf {
    fn resolve(
        &self,
        _hello: rustls::server::ClientHello<'_>,
    ) -> Option<Arc<rustls::sign::CertifiedKey>> {
        let k = self.load();
        if k.is_none() {
            tracing::warn!("home network: the certificate can't be read");
        }
        k
    }
}

fn tls_config(home: &HomeNetworkControl) -> Result<Arc<rustls::ServerConfig>, rustls::Error> {
    let resolver = Arc::new(Leaf {
        home: home.clone(),
        cache: Mutex::new(None),
    });
    let mut config = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()?
    .with_no_client_auth()
    .with_cert_resolver(resolver);
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Arc::new(config))
}

/// Accept connections until dropped (aborting the task closes the socket and every
/// connection it carries; the tunnels are the owner's to close). `tls`: terminate TLS first.
/// Each connection, and each WebSocket tunnel it hands over to, holds one of `slots`.
async fn accept_loop(
    listener: tokio::net::TcpListener,
    tls: Option<tokio_rustls::TlsAcceptor>,
    app: Router,
    slots: Arc<tokio::sync::Semaphore>,
    tunnels: Tunnels,
) {
    let mut conns = tokio::task::JoinSet::new();
    loop {
        while conns.try_join_next().is_some() {}
        let Ok(slot) = slots.clone().acquire_owned().await else {
            return;
        };
        let slot = Slot(Arc::new(slot));
        let (tcp, peer) = match listener.accept().await {
            Ok(c) => c,
            Err(e) => {
                tracing::debug!("home network accept: {e}");
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        let (tls, app, tunnels) = (tls.clone(), app.clone(), tunnels.clone());
        conns.spawn(async move {
            let held = Held { slot, tunnels };
            match tls {
                Some(acceptor) => {
                    let Ok(Ok(stream)) =
                        tokio::time::timeout(HANDSHAKE, acceptor.accept(tcp)).await
                    else {
                        return;
                    };
                    // Without a server name (an IP address) the Host header decides.
                    let sni = stream
                        .get_ref()
                        .1
                        .server_name()
                        .map(str::to_ascii_lowercase);
                    serve_connection(stream, app, peer, sni, held).await;
                }
                None => serve_connection(tcp, app, peer, None, held).await,
            }
        });
    }
}

/// What a connection's requests carry for the proxy: its slot and the listener's tunnels.
#[derive(Clone)]
struct Held {
    slot: Slot,
    tunnels: Tunnels,
}

/// HTTP/1.1 on one connection, with the peer's address and the TLS server name on every
/// request.
async fn serve_connection<IO>(
    io: IO,
    app: Router,
    peer: SocketAddr,
    sni: Option<String>,
    held: Held,
) where
    IO: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    use tower::ServiceExt;
    let svc = app.map_request(move |mut req: Request<hyper::body::Incoming>| {
        req.extensions_mut().insert(ConnectInfo(peer));
        req.extensions_mut().insert(TlsSni(sni.clone()));
        req.extensions_mut().insert(held.slot.clone());
        req.extensions_mut().insert(held.tunnels.clone());
        req
    });
    let svc = hyper_util::service::TowerToHyperService::new(svc);
    let _ = hyper::server::conn::http1::Builder::new()
        .timer(hyper_util::rt::TokioTimer::new())
        .header_read_timeout(Duration::from_secs(30))
        .serve_connection(hyper_util::rt::TokioIo::new(io), svc)
        .with_upgrades()
        .await;
}

/// The two listeners while they run, and the HTTPS listener's tunnels.
struct Running {
    tasks: Vec<tokio::task::JoinHandle<()>>,
    tunnels: Tunnels,
}

impl Drop for Running {
    fn drop(&mut self) {
        for t in &self.tasks {
            t.abort();
        }
        self.tunnels.close();
    }
}

async fn bind(port: u16) -> std::io::Result<tokio::net::TcpListener> {
    tokio::net::TcpListener::bind(SocketAddr::from((Ipv4Addr::UNSPECIFIED, port))).await
}

async fn start(home: &HomeNetworkControl, app: &Router) -> std::io::Result<Running> {
    let https = bind(HTTPS_PORT).await?;
    let http = bind(HTTP_PORT).await?;
    let acceptor =
        tokio_rustls::TlsAcceptor::from(tls_config(home).map_err(std::io::Error::other)?);
    let app = crate::front::wrap(app.clone(), Front::home_network(home.clone()));
    let tunnels = Tunnels::default();
    let slots = || Arc::new(tokio::sync::Semaphore::new(MAX_CONNECTIONS));
    Ok(Running {
        tasks: vec![
            tokio::spawn(accept_loop(
                https,
                Some(acceptor),
                app,
                slots(),
                tunnels.clone(),
            )),
            // The certificate page proxies nothing; its tunnels stay empty.
            tokio::spawn(accept_loop(
                http,
                None,
                plain_router(home.clone()),
                slots(),
                Tunnels::default(),
            )),
        ],
        tunnels,
    })
}

/// Run the home network listeners for `app` (the full router) as long as the server runs:
/// open while [`HomeNetworkControl::serving`], closed otherwise; keep the certificate's LAN
/// address and expiry current while on; and close the apps' WebSocket tunnels as soon as
/// apps are no longer open to the home network (`access`).
pub fn spawn(home: HomeNetworkControl, app: Router, access: Option<AppAccessControl>) {
    let refresher = home.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(REFRESH_EVERY).await;
            refresher.refresh().await;
        }
    });
    tokio::spawn(async move {
        let mut changed = home.subscribe();
        let mut running: Option<Running> = None;
        loop {
            let want = home.serving();
            match (want, running.is_some()) {
                (true, false) => match start(&home, &app).await {
                    Ok(r) => {
                        tracing::info!(
                            "home network: listening on {HTTPS_PORT} (HTTPS) and {HTTP_PORT} \
                             (certificate page)"
                        );
                        running = Some(r);
                    }
                    Err(e) => tracing::warn!("home network: cannot listen: {e}"),
                },
                (false, true) => {
                    running = None;
                    tracing::info!("home network: stopped listening");
                }
                _ => {}
            }
            let next_look = tokio::time::Instant::now() + LOOK_EVERY;
            loop {
                tokio::select! {
                    r = changed.changed() => {
                        if r.is_err() { return }
                        break;
                    }
                    _ = tokio::time::sleep_until(next_look) => break,
                    _ = tokio::time::sleep(TUNNEL_CHECK) => {
                        if let Some(r) = &running {
                            if r.tunnels.len() > 0
                                && !tunnels_may_stay(home.serving(), access.as_ref())
                            {
                                tracing::info!("home network: closing the apps' open connections");
                                r.tunnels.close();
                            }
                        }
                    }
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_guess_from_the_browser() {
        for (ua, d) in [
            (
                "Mozilla/5.0 (iPhone; CPU iPhone OS 17_0 like Mac OS X)",
                Device::Iphone,
            ),
            ("Mozilla/5.0 (Linux; Android 14; Pixel 8)", Device::Android),
            ("Mozilla/5.0 (Windows NT 10.0; Win64; x64)", Device::Windows),
            (
                "Mozilla/5.0 (Macintosh; Intel Mac OS X 14_0)",
                Device::Macos,
            ),
            ("Mozilla/5.0 (X11; Fedora; Linux x86_64)", Device::Linux),
            ("", Device::Linux),
        ] {
            assert_eq!(Device::guess(ua), d, "{ua}");
        }
        assert_eq!(Device::parse("macos"), Some(Device::Macos));
        assert_eq!(Device::parse("beos"), None);
    }

    #[test]
    fn steps_name_this_melissa() {
        let (steps, _) = Device::Iphone.steps("melissa-box");
        assert_eq!(steps.len(), 4);
        assert!(steps[1].contains("Melissa melissa-box"));
        let (steps, _) = Device::Linux.steps("melissa-box");
        assert!(steps[2].ends_with("sudo trust anchor melissa-box-ca.crt"));
    }

    /// A real TLS connection to the listener: the certificate from root's helper, the server
    /// name and the peer on each request, the front's checks.
    #[tokio::test]
    async fn https_listener_serves_with_the_leaf_and_checks_the_name() {
        use melissa_settings::home_network::{ensure_certificate, Parts, CA_CERT_FILE};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        struct Never;
        impl melissa_settings::home_network::Applier for Never {
            fn apply(&self) -> melissa_agent::BoxFuture<'_, Result<(), String>> {
                Box::pin(async { Err("not in this test".to_string()) })
            }
        }
        let dir = std::env::temp_dir().join(format!("melissa-web-tls-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for d in ["ca", "tls"] {
            std::fs::create_dir_all(dir.join(d)).unwrap();
        }
        ensure_certificate(
            &dir.join("ca"),
            &dir.join("tls"),
            "melissa-box",
            Some(melissa_settings::home_network::Lan {
                ip: Ipv4Addr::new(192, 168, 1, 20),
                prefix: 24,
            }),
            0,
            SystemTime::now(),
        )
        .unwrap();
        let home = HomeNetworkControl::new(Parts {
            setting: dir.join("home-network.toml"),
            status: dir.join("status.json"),
            tls_dir: dir.join("tls"),
            host_file: dir.join("lan.json"),
            request_dir: None,
            name: "melissa-box".into(),
            http_port: 7380,
            https_port: 7383,
            applier: Arc::new(Never),
            audit: None,
        });
        let app = Router::new().route(
            "/",
            get(|req: Request| async move {
                format!(
                    "sni={:?} peer={}",
                    req.extensions().get::<TlsSni>().and_then(|s| s.0.clone()),
                    req.extensions()
                        .get::<ConnectInfo<SocketAddr>>()
                        .map(|c| c.0.ip().to_string())
                        .unwrap_or_default()
                )
            }),
        );
        let app = crate::front::wrap(app, Front::home_network(home.clone()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let acceptor = tokio_rustls::TlsAcceptor::from(tls_config(&home).unwrap());
        let server = tokio::spawn(accept_loop(
            listener,
            Some(acceptor),
            app,
            Arc::new(tokio::sync::Semaphore::new(MAX_CONNECTIONS)),
            Tunnels::default(),
        ));

        let mut roots = rustls::RootCertStore::empty();
        roots
            .add(rustls::pki_types::CertificateDer::from(
                std::fs::read(dir.join("tls").join(CA_CERT_FILE)).unwrap(),
            ))
            .unwrap();
        let client = rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
        let connector = tokio_rustls::TlsConnector::from(Arc::new(client));
        let get_as = |sni: &'static str, host: &'static str| {
            let connector = connector.clone();
            async move {
                let tcp = tokio::net::TcpStream::connect(addr).await.unwrap();
                let name = rustls::pki_types::ServerName::try_from(sni).unwrap();
                let mut tls = connector.connect(name, tcp).await.unwrap();
                tls.write_all(
                    format!("GET / HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n")
                        .as_bytes(),
                )
                .await
                .unwrap();
                let mut out = String::new();
                tls.read_to_string(&mut out).await.unwrap_or_default();
                out
            }
        };
        let out = get_as("melissa-box.local", "melissa-box.local:7383").await;
        assert!(out.starts_with("HTTP/1.1 200"), "{out}");
        assert!(
            out.contains("sni=Some(\"melissa-box.local\") peer=127.0.0.1"),
            "{out}"
        );
        // The same certificate covers the apps' names.
        let out = get_as("nextcloud.melissa-box.local", "melissa-box.local").await;
        assert!(
            out.starts_with("HTTP/1.1 421"),
            "Host differs from the TLS name: {out}"
        );
        // A name it doesn't cover: the client refuses the certificate.
        let tcp = tokio::net::TcpStream::connect(addr).await.unwrap();
        let name = rustls::pki_types::ServerName::try_from("example.com").unwrap();
        assert!(connector.connect(name, tcp).await.is_err());
        server.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hop_by_hop_headers_stay_here() {
        let mut h = HeaderMap::new();
        h.insert(
            header::CONNECTION,
            HeaderValue::from_static("keep-alive, x-secret"),
        );
        h.insert("x-secret", HeaderValue::from_static("1"));
        h.insert("keep-alive", HeaderValue::from_static("timeout=5"));
        h.insert(header::ACCEPT, HeaderValue::from_static("*/*"));
        assert_eq!(upgrade_of(&h), None);
        strip_hop_by_hop(&mut h);
        assert_eq!(h.len(), 1, "{h:?}");
        let mut h = HeaderMap::new();
        h.insert(header::CONNECTION, HeaderValue::from_static("Upgrade"));
        h.insert(header::UPGRADE, HeaderValue::from_static("websocket"));
        assert_eq!(
            upgrade_of(&h).as_ref().map(|v| v.as_bytes()),
            Some(&b"websocket"[..])
        );
    }

    #[test]
    fn the_proxy_reaches_only_the_app_range() {
        assert_eq!(node_port(30001, 0), Some(30001));
        assert_eq!(node_port(31001, 1000), Some(30001));
        assert_eq!(node_port(30079, 0), Some(30079));
        assert_eq!(node_port(30080, 0), None);
        assert_eq!(node_port(29999, 0), None);
        assert_eq!(node_port(7381, 0), None, "Melissa's own port");
        assert_eq!(node_port(6443, 0), None, "k3s's API");
        assert_eq!(node_port(30001, 30001), None);
        assert_eq!(node_port(100, 1000), None);
    }

    #[test]
    fn apps_never_get_melissas_cookies() {
        let mut h = HeaderMap::new();
        h.append(
            header::COOKIE,
            HeaderValue::from_static(
                "__Host-melissa_session=s1; app_sid=a1; melissa_session=s2; melissa_theme=dark",
            ),
        );
        h.append(
            header::COOKIE,
            HeaderValue::from_static("__Secure-melissa_x=1; lang=en; melissa=keep"),
        );
        strip_melissa_cookies(&mut h);
        let all: Vec<&str> = h
            .get_all(header::COOKIE)
            .iter()
            .map(|v| v.to_str().unwrap())
            .collect();
        assert_eq!(all, ["app_sid=a1; lang=en; melissa=keep"]);
        // Only Melissa's: no Cookie header at all.
        let mut h = HeaderMap::new();
        h.insert(
            header::COOKIE,
            HeaderValue::from_static("__Host-melissa_session=s1"),
        );
        strip_melissa_cookies(&mut h);
        assert!(h.get(header::COOKIE).is_none());
    }

    #[test]
    fn an_apps_cookies_stay_on_its_own_name() {
        let mut h = HeaderMap::new();
        for c in [
            "sid=1; Domain=.melissa-box.local; Path=/; Secure; HttpOnly",
            "x=2; path=/; DOMAIN=melissa-box.local",
            "y=3; Max-Age=60",
            "domain=4; Path=/",
        ] {
            h.append(header::SET_COOKIE, HeaderValue::from_static(c));
        }
        host_only_cookies(&mut h);
        let all: Vec<&str> = h
            .get_all(header::SET_COOKIE)
            .iter()
            .map(|v| v.to_str().unwrap())
            .collect();
        assert_eq!(
            all,
            [
                "sid=1; Path=/; Secure; HttpOnly",
                "x=2; path=/",
                "y=3; Max-Age=60",
                "domain=4; Path=/",
            ]
        );
    }

    #[tokio::test]
    async fn websocket_tunnels_hold_a_slot_and_close_on_demand() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        // The app: answers the upgrade, then echoes.
        let upstream = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let app_port = upstream.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut s, _) = upstream.accept().await.unwrap();
            let mut seen = Vec::new();
            let mut buf = [0u8; 1024];
            while !seen.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = s.read(&mut buf).await.unwrap();
                assert!(n > 0);
                seen.extend_from_slice(&buf[..n]);
            }
            let req = String::from_utf8_lossy(&seen).to_ascii_lowercase();
            assert!(req.contains("upgrade: websocket"), "{req}");
            assert!(!req.contains("melissa_session"), "{req}");
            s.write_all(
                b"HTTP/1.1 101 Switching Protocols\r\nConnection: upgrade\r\nUpgrade: websocket\r\n\r\n",
            )
            .await
            .unwrap();
            loop {
                let n = s.read(&mut buf).await.unwrap_or(0);
                if n == 0 || s.write_all(&buf[..n]).await.is_err() {
                    return;
                }
            }
        });

        // Melissa's listener, proxying everything to the app.
        let app = Router::new().fallback(move |req: Request| proxy(req, app_port));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let slots = Arc::new(tokio::sync::Semaphore::new(4));
        let tunnels = Tunnels::default();
        let server = tokio::spawn(accept_loop(
            listener,
            None,
            app,
            slots.clone(),
            tunnels.clone(),
        ));

        let mut c = tokio::net::TcpStream::connect(addr).await.unwrap();
        c.write_all(
            b"GET /ws HTTP/1.1\r\nHost: nextcloud.melissa-box.local\r\nConnection: Upgrade\r\n\
              Upgrade: websocket\r\nCookie: __Host-melissa_session=s1\r\n\r\n",
        )
        .await
        .unwrap();
        let mut head = Vec::new();
        let mut buf = [0u8; 1024];
        while !head.windows(4).any(|w| w == b"\r\n\r\n") {
            let n = c.read(&mut buf).await.unwrap();
            assert!(n > 0);
            head.extend_from_slice(&buf[..n]);
        }
        assert!(
            head.starts_with(b"HTTP/1.1 101"),
            "{:?}",
            String::from_utf8_lossy(&head)
        );
        c.write_all(b"ping").await.unwrap();
        let n = c.read(&mut buf).await.unwrap();
        assert_eq!(&buf[..n], b"ping");

        // The connection handed over; the tunnel still holds its slot.
        tokio::time::sleep(Duration::from_millis(100)).await;
        // (One more slot is always taken: the accept loop holds it for the next connection.)
        assert_eq!(tunnels.len(), 1);
        assert_eq!(slots.available_permits(), 2, "the tunnel counts");

        // "Apps open to" narrowed (or the switch went off): closed, the slot back.
        tunnels.close();
        let n = tokio::time::timeout(Duration::from_secs(5), c.read(&mut buf))
            .await
            .expect("the tunnel closes")
            .unwrap_or(0);
        assert_eq!(n, 0);
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(tunnels.len(), 0);
        assert_eq!(slots.available_permits(), 3);
        server.abort();
    }

    #[tokio::test]
    async fn tunnels_stay_only_while_apps_are_open_to_the_home_network() {
        use melissa_settings::app_access::{write_status, Applier, Status};
        assert!(!tunnels_may_stay(true, None));
        let dir = std::env::temp_dir().join(format!("melissa-web-tunnels-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        /// Root's helper: puts the setting in force.
        struct Root(std::path::PathBuf, std::path::PathBuf);
        impl Applier for Root {
            fn apply(&self) -> melissa_agent::BoxFuture<'_, Result<(), String>> {
                Box::pin(async move {
                    let wanted = melissa_settings::app_access::read_setting(&self.0)?;
                    let status = Status {
                        wanted,
                        open_to: Some(wanted),
                        verified: true,
                        errors: Vec::new(),
                        at: 1,
                    };
                    write_status(&self.1, &status).map_err(|e| e.to_string())
                })
            }
        }
        let (setting, status) = (dir.join("app-access.toml"), dir.join("status.json"));
        let access = AppAccessControl::new(
            setting.clone(),
            status.clone(),
            Arc::new(Root(setting, status)),
            None,
        );
        assert!(!tunnels_may_stay(true, Some(&access)), "this device only");
        access.set(AppAccess::HomeNetwork, "test").await.unwrap();
        assert!(tunnels_may_stay(true, Some(&access)));
        assert!(!tunnels_may_stay(false, Some(&access)), "switch off");
        access.set(AppAccess::Tailnet, "test").await.unwrap();
        assert!(!tunnels_may_stay(true, Some(&access)), "narrowed");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
