//! Home network HTTPS and app links by name (2026-11-28): Settings → Remote access, the
//! public certificate page, the home network listener's front checks and the app by name.

use std::{path::PathBuf, time::SystemTime};

use melissa_settings::{
    app_access::AppAccess,
    home_network::{
        ensure_certificate, read_host_lan, read_setting_file, write_status, Applier,
        HomeNetworkControl, Parts, Status,
    },
};

use super::*;
use crate::{
    front::{AppHost, Front, TlsSni},
    state::HomeLinks,
};

/// Root's unit, in the test: the certificate (a real one, from a test CA) and the status.
struct FakeRoot {
    dir: PathBuf,
}

impl FakeRoot {
    fn setting(&self) -> PathBuf {
        self.dir.join("config").join("home-network.toml")
    }
}

impl Applier for FakeRoot {
    fn apply(&self) -> melissa_agent::BoxFuture<'_, Result<(), String>> {
        Box::pin(async move {
            let setting = read_setting_file(&self.setting()).unwrap_or_default();
            let on = setting.enabled;
            let cert = if on {
                Some(
                    ensure_certificate(
                        &self.dir.join("ca"),
                        &self.dir.join("tls"),
                        "melissa-box",
                        read_host_lan(&self.dir.join("lan.json")),
                        setting.ca_round,
                        SystemTime::now(),
                    )?
                    .0,
                )
            } else {
                None
            };
            let s = Status {
                wanted: on,
                open: on,
                verified: true,
                certificate: cert,
                errors: Vec::new(),
                at: 0,
            };
            write_status(&self.dir.join("home-status.json"), &s).map_err(|e| e.to_string())
        })
    }
}

fn home_control(fx: &SettingsFixture) -> HomeNetworkControl {
    let dir = fx.dir.clone();
    std::fs::create_dir_all(dir.join("ca")).unwrap();
    std::fs::create_dir_all(dir.join("tls")).unwrap();
    std::fs::create_dir_all(dir.join("config")).unwrap();
    std::fs::write(
        dir.join("lan.json"),
        r#"{"format":1,"ipv4":"192.168.1.20","updated":1}"#,
    )
    .unwrap();
    HomeNetworkControl::new(Parts {
        setting: dir.join("config").join("home-network.toml"),
        status: dir.join("home-status.json"),
        tls_dir: dir.join("tls"),
        host_file: dir.join("lan.json"),
        request_dir: None,
        name: "melissa-box".into(),
        http_port: 7380,
        https_port: 7383,
        applier: Arc::new(FakeRoot { dir: dir.clone() }),
        audit: Some(melissa_agent::AuditLog::new(dir.join("audit.jsonl"))),
    })
}

fn local_post(uri: &str, body: &str) -> axum::http::Request<Body> {
    // Over plain HTTP a password is taken from this device only.
    axum::http::Request::post(uri)
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .header(header::HOST, "127.0.0.1:7381")
        .header("hx-request", "true")
        .header("sec-fetch-site", "same-origin")
        .body(Body::from(body.to_string()))
        .unwrap()
}

#[tokio::test]
async fn remote_access_turns_the_home_network_on_with_the_password() {
    let mut fx = SettingsFixture::new("home-network-on");
    let home = home_control(&fx);
    fx.home_network = Some(home.clone());
    let (app, _) = app_with(Some(fx.settings(HostKind::Container, false)));

    // The section: Remote access, the Home network card off, Tailscale under it.
    let (status, _, html) = send(&app, get("/settings/remote")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(html.contains("Remote access"), "{html}");
    assert!(html.contains("Open Melissa on your home network"), "{html}");
    assert!(html.contains("Off. Phones and laptops at home"), "{html}");
    assert!(html.contains("Open Tailscale settings"), "{html}");
    assert!(html.contains("href=\"/settings/tailscale\""), "{html}");

    // The switch on: the form, nothing saved yet.
    let (_, _, region) = send(
        &app,
        htmx_post("/ui/settings/remote/home-network", "enabled=on"),
    )
    .await;
    assert!(
        region.contains("https://melissa-box.local:7383"),
        "{region}"
    );
    assert!(
        region.contains("melissa-box.local, its apps and this device"),
        "{region}"
    );
    assert!(
        region.contains("autocomplete=\"current-password\""),
        "{region}"
    );
    assert!(!home.setting());

    // A wrong password: said at the field, still off.
    let (_, _, region) = send(
        &app,
        local_post("/ui/settings/remote/home-network/on", "password=nope"),
    )
    .await;
    assert!(region.contains("That password is not right."), "{region}");
    assert!(!home.setting());

    // From another device over plain HTTP: refused before the password is looked at.
    let req = axum::http::Request::post("/ui/settings/remote/home-network/on")
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .header(header::HOST, "192.168.1.20:7381")
        .header("sec-fetch-site", "same-origin")
        .body(Body::from("password=x"))
        .unwrap();
    assert_eq!(send(&app, req).await.0, StatusCode::FORBIDDEN);

    // Right: on, with the address, the QR code (by LAN address), the fingerprint.
    let body = format!("password={}", crate::auth::testing::PASSWORD);
    let (status, h, region) = send(
        &app,
        local_post("/ui/settings/remote/home-network/on", &body),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(h.get(header::CACHE_CONTROL).unwrap(), "no-store");
    assert!(home.setting() && home.serving());
    assert!(region.contains("Turned on."), "{region}");
    assert!(region.contains("<code class=\"addr\">https://melissa-box.local:7383</code>"));
    assert!(
        region.contains("https://192.168.1.20:7383"),
        "the fallback: {region}"
    );
    assert!(region.contains("<svg class=\"qr\""), "{region}");
    assert!(
        region.contains("aria-label=\"QR code: the page with Melissa&#39;s certificate\"")
            || region.contains("aria-label=\"QR code: the page with Melissa's certificate\""),
        "{region}"
    );
    assert!(
        region.contains("http://melissa-box.local:7380/certificate"),
        "{region}"
    );
    let fp = home.view().fingerprint.unwrap();
    assert!(region.contains(&fp), "{region}");
    let log = fx.audit();
    assert!(log.contains("settings.home_network"), "{log}");
    assert!(
        log.contains("home network HTTPS: on (was off); applied"),
        "{log}"
    );
    assert!(!region.contains("Make a new certificate"), "{region}");

    // The device moved to another network: the CA isn't widened, the card says so.
    std::fs::write(
        fx.dir.join("lan.json"),
        r#"{"format":1,"ipv4":"10.0.0.7","prefix":24,"updated":2}"#,
    )
    .unwrap();
    home.set(true, "test").await.unwrap();
    let (_, _, html) = send(&app, get("/settings/remote")).await;
    assert!(
        html.contains("This device moved to another network"),
        "{html}"
    );
    assert!(html.contains("It is now at 10.0.0.7"), "{html}");
    assert!(
        html.contains("href=\"/settings/remote?home=new-certificate\""),
        "{html}"
    );
    assert!(
        !html.contains("https://10.0.0.7:7383"),
        "no fallback the certificate can't serve: {html}"
    );
    // "Make a new certificate": a form with the password first.
    let (_, _, html) = send(&app, get("/settings/remote?home=new-certificate")).await;
    assert!(
        html.contains("every phone and laptop installs the new"),
        "{html}"
    );
    assert!(
        html.contains("action=\"/ui/settings/remote/home-network/new-certificate\""),
        "{html}"
    );
    let (_, _, region) = send(
        &app,
        local_post(
            "/ui/settings/remote/home-network/new-certificate",
            "password=nope",
        ),
    )
    .await;
    assert!(region.contains("That password is not right."), "{region}");
    assert_eq!(home.view().fingerprint.as_deref(), Some(fp.as_str()));
    let (_, _, region) = send(
        &app,
        local_post("/ui/settings/remote/home-network/new-certificate", &body),
    )
    .await;
    assert!(region.contains("New certificate made."), "{region}");
    let new_fp = home.view().fingerprint.unwrap();
    assert_ne!(new_fp, fp);
    assert!(region.contains(&new_fp), "{region}");
    assert!(region.contains("https://10.0.0.7:7383"), "{region}");
    assert!(!region.contains("This device moved"), "{region}");
    assert!(
        fx.audit()
            .contains("home network HTTPS: new certificate; new CA"),
        "{}",
        fx.audit()
    );

    // The switch off: at once, no password.
    let (_, _, region) = send(&app, htmx_post("/ui/settings/remote/home-network", "")).await;
    assert!(region.contains("Off. Phones and laptops"), "{region}");
    assert!(!home.setting() && !home.serving());

    // The Settings list says what is on; Tailscale's page is one level down.
    let (_, _, html) = send(&app, get("/settings/tailscale")).await;
    assert!(
        html.contains("Tailscale · Remote access · Settings"),
        "{html}"
    );
}

#[tokio::test]
async fn certificate_page_is_public_and_read_only() {
    let mut fx = SettingsFixture::new("home-network-cert");
    let home = home_control(&fx);
    fx.home_network = Some(home.clone());
    // Signed out: the page needs no session.
    let (board, mcp, lead) = lead_parts(None, false);
    let app = router_with_settings(
        board,
        mcp,
        lead,
        fx.settings(HostKind::Container, false),
        melissa_auth::Auth::in_memory(),
    );

    // Off: nothing there.
    assert_eq!(
        send(&app, get("/certificate")).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        send(&app, get("/certificate/ca.crt")).await.0,
        StatusCode::NOT_FOUND
    );

    home.set(true, "test").await.unwrap();
    let req = axum::http::Request::get("/certificate")
        .header(
            header::USER_AGENT,
            "Mozilla/5.0 (iPhone; CPU iPhone OS 17_0)",
        )
        .body(Body::empty())
        .unwrap();
    let (status, h, html) = send(&app, req).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        html.contains("Open Melissa securely on this phone"),
        "{html}"
    );
    assert!(html.contains("Melissa · melissa-box"), "{html}");
    assert!(
        html.contains("turn on Melissa melissa-box"),
        "iPhone steps: {html}"
    );
    assert!(html.contains(&home.view().fingerprint.unwrap()));
    assert!(
        html.contains("data-cert-check=\"https://melissa-box.local:7383/certificate/check.svg\"")
    );
    // No form, no session, nothing to post.
    assert!(!html.contains("<form"), "{html}");
    let csp = h
        .get(header::CONTENT_SECURITY_POLICY)
        .unwrap()
        .to_str()
        .unwrap();
    assert!(
        csp.contains("img-src 'self' https://melissa-box.local:7383;"),
        "{csp}"
    );
    // The device choice is a link.
    let (_, _, html) = send(&app, get("/certificate?device=windows")).await;
    assert!(
        html.contains("Trusted Root Certification Authorities"),
        "{html}"
    );
    assert!(
        html.contains("Open Melissa securely on this computer"),
        "{html}"
    );

    // The CA's certificate: DER, a download named after this Melissa.
    let res = app
        .clone()
        .oneshot(get("/certificate/ca.crt"))
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(
        res.headers().get(header::CONTENT_TYPE).unwrap(),
        "application/x-x509-ca-cert"
    );
    assert_eq!(
        res.headers().get(header::CONTENT_DISPOSITION).unwrap(),
        "attachment; filename=\"melissa-box-ca.crt\""
    );
    let der = res.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(der[0], 0x30, "DER");
    assert_eq!(
        melissa_settings::home_network::fingerprint(&der),
        home.view().fingerprint.unwrap()
    );

    // Nothing state-changing: a post is not a route here.
    let req = axum::http::Request::post("/certificate")
        .header(header::HOST, "127.0.0.1")
        .body(Body::empty())
        .unwrap();
    assert_ne!(send(&app, req).await.0, StatusCode::OK);
}

/// The home network listener's front: names, the TLS server name, HTTPS, no HSTS.
#[tokio::test]
async fn home_network_front_checks_names() {
    let fx = SettingsFixture::new("home-network-front");
    let home = home_control(&fx);
    home.set(true, "test").await.unwrap();
    let probe = Router::new().route(
        "/",
        axum::routing::get(|req: axum::extract::Request| async move {
            format!(
                "proto={:?} app={:?}",
                req.headers().get("x-forwarded-proto"),
                req.extensions().get::<AppHost>().map(|a| a.0.clone())
            )
        }),
    );
    let app = crate::front::wrap(probe.clone(), Front::home_network(home.clone()));
    let req = |host: &str, sni: Option<&str>| {
        let mut r = axum::http::Request::get("/")
            .header(header::HOST, host)
            .header("x-forwarded-proto", "http")
            .body(Body::empty())
            .unwrap();
        r.extensions_mut().insert(TlsSni(sni.map(str::to_string)));
        r
    };
    // Melissa's name, the LAN address in the certificate: Melissa, over HTTPS, no HSTS.
    for (host, sni) in [
        ("melissa-box.local:7383", Some("melissa-box.local")),
        ("192.168.1.20:7383", None),
    ] {
        let (status, h, body) = send(&app, req(host, sni)).await;
        assert_eq!(status, StatusCode::OK, "{host}");
        assert!(body.contains("proto=Some(\"https\") app=None"), "{body}");
        assert!(h.get(header::STRICT_TRANSPORT_SECURITY).is_none());
    }
    // An app below the name.
    let (status, _, body) = send(
        &app,
        req(
            "nextcloud.melissa-box.local:7383",
            Some("nextcloud.melissa-box.local"),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("app=Some(\"nextcloud\")"), "{body}");
    // Other names, other addresses, two labels deep, or a Host other than the TLS name.
    for (host, sni) in [
        ("other.local", None),
        ("example.com", None),
        ("192.168.1.21:7383", None),
        ("a.b.melissa-box.local", None),
        ("melissa-box.local", Some("nextcloud.melissa-box.local")),
        ("nextcloud.melissa-box.local", Some("melissa-box.local")),
    ] {
        let (status, _, _) = send(&app, req(host, sni)).await;
        assert_eq!(status, StatusCode::MISDIRECTED_REQUEST, "{host} {sni:?}");
    }
    // The certificate page's plain listener: names only, never an app, never HTTPS.
    let plain = crate::front::wrap(probe, Front::cert_page(home.clone()));
    let (status, _, body) = send(&plain, req("melissa-box.local:7380", None)).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("proto=None"), "{body}");
    let (status, _, _) = send(&plain, req("nextcloud.melissa-box.local:7380", None)).await;
    assert_eq!(status, StatusCode::MISDIRECTED_REQUEST);
}

/// `<app>.<name>.local` reaches the app only while apps are open to the home network.
#[tokio::test]
async fn apps_by_name_follow_app_access() {
    let mut fx = SettingsFixture::new("home-network-apps");
    let home = home_control(&fx);
    home.set(true, "test").await.unwrap();
    fx.home_network = Some(home.clone());
    let settings = fx.settings(HostKind::Container, false);
    let (board, mcp, lead) = lead_parts(None, false);
    let app = router_with_settings(
        board,
        mcp,
        lead,
        settings.clone(),
        melissa_auth::Auth::in_memory(),
    );
    let as_app = || {
        let mut r = axum::http::Request::get("/")
            .header(header::HOST, "nextcloud.melissa-box.local:7383")
            .body(Body::empty())
            .unwrap();
        r.extensions_mut().insert(AppHost("nextcloud".into()));
        r
    };
    // Apps open to this device only: refused, Melissa's own pages not shown instead.
    let (status, _, html) = send(&app, as_app()).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(html.contains("Settings → Apps"), "{html}");
    // Open to the home network: no such app in the list here.
    settings
        .app_access()
        .unwrap()
        .set(AppAccess::HomeNetwork, "test")
        .await
        .unwrap();
    let (status, _, _) = send(&app, as_app()).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[test]
fn home_links_name_apps_on_the_home_network_only() {
    let links = HomeLinks {
        host: "melissa-box.local".into(),
        https_port: 7383,
        lan_ip: Some("192.168.1.20".into()),
    };
    assert_eq!(links.name("nextcloud"), "nextcloud.melissa-box.local");
    assert_eq!(
        links.link("nextcloud"),
        "https://nextcloud.melissa-box.local:7383"
    );
    assert!(links.visiting(Some("melissa-box.local:7383")));
    assert!(links.visiting(Some("192.168.1.20:7383")));
    assert!(!links.visiting(Some("127.0.0.1:7381")));
    assert!(!links.visiting(Some("100.64.0.10:8080")));
    assert!(!links.visiting(None));
    assert!(links.by_name(Some("Melissa-Box.local:7383")));
    assert!(!links.by_name(Some("192.168.1.20:7383")));
}

#[test]
fn address_rows_follow_apps_open_to() {
    use crate::apps::{address_rows, NetFacts};
    let links = HomeLinks {
        host: "melissa-box.local".into(),
        https_port: 7383,
        lan_ip: Some("192.168.1.20".into()),
    };
    let facts = |open, home: Option<&'static HomeLinks>, by_name| NetFacts {
        app: "nextcloud",
        port: 31001,
        node_port: 30001,
        open,
        home,
        lan_ip: Some("192.168.1.20".into()),
        tailnet_ip: Some("100.64.0.10".into()),
        by_name,
        notice_dismissed: false,
    };
    let links: &'static HomeLinks = Box::leak(Box::new(links));
    let rows = address_rows(&facts(AppAccess::HomeNetwork, Some(links), false));
    let urls: Vec<_> = rows.iter().map(|r| r.url.clone()).collect();
    assert_eq!(
        urls,
        [
            Some("https://nextcloud.melissa-box.local:7383".to_string()),
            Some("http://100.64.0.10:30001".to_string()),
            Some("http://localhost:31001".to_string()),
        ]
    );
    assert!(rows[0].notice, "not opened by name: the notice");
    let rows = address_rows(&facts(AppAccess::HomeNetwork, Some(links), true));
    assert!(!rows[0].notice);
    // Home network HTTPS off: the plain address on the LAN.
    let rows = address_rows(&facts(AppAccess::HomeNetwork, None, false));
    assert_eq!(rows[0].url.as_deref(), Some("http://192.168.1.20:31001"));
    // Tailnet only: home is Off with why.
    let rows = address_rows(&facts(AppAccess::Tailnet, Some(links), false));
    assert_eq!(rows[0].url, None);
    assert_eq!(rows[0].note, Some("Apps open to your tailnet only."));
    assert!(rows[1].url.is_some());
    // This device only: both Off.
    let rows = address_rows(&facts(AppAccess::ThisDevice, Some(links), false));
    assert_eq!((rows[0].url.clone(), rows[1].url.clone()), (None, None));
    assert_eq!(rows[2].url.as_deref(), Some("http://localhost:31001"));
}

/// The apps list and an app's details with links by name: the name in the list, the Address
/// card, and the notice for a page that didn't come by the name.
#[tokio::test]
async fn apps_list_and_details_use_names_on_the_home_network() {
    let (b, _fx) = named_box("home-network-list").await;
    let page = |host: &'static str, uri: &'static str| {
        let req = at(&b.owner, host, uri, None);
        let app = b.app.clone();
        async move { send(&app, req).await.2 }
    };
    // By the name: names, no notice.
    let html = page("melissa-box.local:7383", "/ui/cluster/apps").await;
    assert!(
        html.contains("href=\"https://jellyfin.melissa-box.local:7383\""),
        "{html}"
    );
    assert!(html.contains(">jellyfin.melissa-box.local<"), "{html}");
    assert!(
        html.contains("minecraft.melissa-box.local:30002 (TCP)"),
        "{html}"
    );
    assert!(!html.contains("cert-notice"), "{html}");
    // By the LAN address: names, and the notice.
    let html = page("192.168.1.20:7383", "/ui/cluster/apps").await;
    assert!(html.contains("Set up this device"), "{html}");
    assert!(html.contains("Not now"), "{html}");
    // On this device: the plain links as before.
    let html = page("127.0.0.1:7381", "/ui/cluster/apps").await;
    assert!(html.contains("href=\"http://127.0.0.1:30001\""), "{html}");

    // Details: the Address card, the header's Open by name.
    let html = page("192.168.1.20:7383", "/cluster/apps/jellyfin").await;
    assert!(html.contains("Apps open to: Home network."), "{html}");
    assert!(
        html.contains("<code class=\"addr\">https://jellyfin.melissa-box.local:7383</code>"),
        "{html}"
    );
    assert!(
        html.contains("<code class=\"addr\">http://localhost:30001</code>"),
        "{html}"
    );
    assert!(
        html.contains("This browser hasn't opened Melissa over HTTPS yet"),
        "{html}"
    );
    assert!(html.contains("I did this"), "{html}");
    // Dismissed in this browser: gone.
    let req = at(
        &b.owner,
        "192.168.1.20:7383",
        "/cluster/apps/jellyfin",
        Some("melissa_cert=done"),
    );
    let html = send(&b.app, req).await.2;
    assert!(!html.contains("I did this"), "{html}");
}

/// A GET as `s` at `host` (`cookie`: one more).
fn at(
    s: &melissa_auth::NewSession,
    host: &str,
    uri: &str,
    cookie: Option<&str>,
) -> axum::http::Request<Body> {
    let mut cookies = format!("{}={}", crate::auth::COOKIE_PLAIN, s.token);
    if let Some(c) = cookie {
        cookies.push_str("; ");
        cookies.push_str(c);
    }
    axum::http::Request::get(uri)
        .header(header::HOST, host)
        .header(header::COOKIE, cookies)
        .header(crate::auth::CSRF_HEADER, s.view.csrf.clone())
        .header("sec-fetch-site", "same-origin")
        .body(Body::empty())
        .unwrap()
}

/// A box whose apps open to the home network with home network HTTPS on, and two apps.
async fn named_box(tag: &str) -> (TestBox, SettingsFixture) {
    let mut fx = SettingsFixture::new(tag);
    let home = home_control(&fx);
    home.set(true, "test").await.unwrap();
    fx.home_network = Some(home);
    let settings = fx.settings(HostKind::Container, false);
    settings
        .app_access()
        .unwrap()
        .set(AppAccess::HomeNetwork, "test")
        .await
        .unwrap();
    let b = TestBox::with(settings, false, |owner, _| {
        let list = serde_json::json!({"apps": [
            {"app": "jellyfin", "phase": "ready", "kind": "media", "port": 30001,
             "url": "http://192.168.1.20:30001", "installed_for": owner.view.person.id},
            {"app": "minecraft", "phase": "ready", "kind": "games",
             "ports": [{"name": "game", "port": 30002, "protocol": "tcp", "web": false}],
             "installed_for": owner.view.person.id},
        ]});
        let status = serde_json::json!({"app": "jellyfin", "phase": "ready", "port": 30001,
            "url": "http://192.168.1.20:30001", "installed": true, "device": "device-1",
            "version": "10.9", "replicas": 1, "ready_replicas": 1, "pods": []});
        let nodes = serde_json::json!({"nodes": [{"name": "device-1", "ready": true}]});
        vec![
            Arc::new(Fixed("list_apps", list)) as Arc<dyn Tool>,
            Arc::new(Fixed("app_status", status)),
            Arc::new(Fixed("cluster_health", nodes)),
        ]
    });
    (b, fx)
}

/// Not a check: writes the main states' pages to `$MELISSA_SHOTS_HTML` for screenshots
/// (`cargo nextest run -p melissa-web dump_home_network_pages --run-ignored only`).
#[tokio::test]
#[ignore]
async fn dump_home_network_pages() {
    let Ok(out) = std::env::var("MELISSA_SHOTS_HTML") else {
        return;
    };
    let out = PathBuf::from(out);
    std::fs::create_dir_all(&out).unwrap();
    let save =
        |name: &str, html: &str| std::fs::write(out.join(format!("{name}.html")), html).unwrap();

    let (b, fx) = named_box("home-network-dump").await;
    let home = fx.home_network.clone().unwrap();
    let get_as = |host: &'static str, uri: String, cookie: Option<&'static str>| {
        let req = at(&b.owner, host, &uri, cookie);
        let app = b.app.clone();
        async move { send(&app, req).await.2 }
    };
    save(
        "lan-remote-on",
        &get_as("127.0.0.1:7381", "/settings/remote".into(), None).await,
    );
    save(
        "lan-cert-windows",
        &get_as(
            "192.168.1.20:7380",
            "/certificate?device=windows".into(),
            None,
        )
        .await,
    );
    save(
        "lan-cert-iphone",
        &get_as(
            "192.168.1.20:7380",
            "/certificate?device=iphone".into(),
            None,
        )
        .await,
    );
    save(
        "lan-apps-by-name",
        &get_as("192.168.1.20:7383", "/cluster".into(), None).await,
    );
    save(
        "lan-app-address",
        &get_as("192.168.1.20:7383", "/cluster/apps/jellyfin".into(), None).await,
    );
    save(
        "lan-app-address-trusted",
        &get_as(
            "melissa-box.local:7383",
            "/cluster/apps/jellyfin".into(),
            Some("melissa_cert=done"),
        )
        .await,
    );
    // The device moved to another network, and the new certificate's form.
    std::fs::write(
        fx.dir.join("lan.json"),
        r#"{"format":1,"ipv4":"10.0.0.7","prefix":24,"updated":2}"#,
    )
    .unwrap();
    home.set(true, "test").await.unwrap();
    save(
        "lan-remote-moved",
        &get_as("127.0.0.1:7381", "/settings/remote".into(), None).await,
    );
    save(
        "lan-remote-newcert",
        &get_as(
            "127.0.0.1:7381",
            "/settings/remote?home=new-certificate".into(),
            None,
        )
        .await,
    );
    // The form, and off.
    home.set(false, "test").await.unwrap();
    save(
        "lan-remote-off",
        &get_as("127.0.0.1:7381", "/settings/remote".into(), None).await,
    );
    save(
        "lan-remote-form",
        &get_as("127.0.0.1:7381", "/settings/remote?home=on".into(), None).await,
    );
}
