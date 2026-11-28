use std::{cell::RefCell, sync::Arc};

use rustls::{
    client::{danger::ServerCertVerifier, WebPkiServerVerifier},
    pki_types::{pem::PemObject, CertificateDer, ServerName, UnixTime},
    RootCertStore,
};

use super::*;
use crate::test_support::scratch;

const NOW: u64 = 1_795_000_000; // 2026-11-18

fn at(secs: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(secs)
}

#[test]
fn civil_dates() {
    assert_eq!(civil(0), (1970, 1, 1));
    assert_eq!(civil(11_016), (2000, 2, 29));
    assert_eq!(civil(20_785), (2026, 11, 28));
    assert_eq!(civil(-1), (1969, 12, 31));
}

#[test]
fn names() {
    assert_eq!(valid_name("Melissa-Box").as_deref(), Some("melissa-box"));
    assert_eq!(valid_name("box.local").as_deref(), Some("box"));
    for bad in [
        "",
        "-box",
        "box-",
        "a.b",
        "localhost",
        "bo x",
        &"a".repeat(64),
    ] {
        assert_eq!(valid_name(bad), None, "{bad}");
    }
    assert!(valid_label("nextcloud"));
    assert!(!valid_label("NextCloud"));
}

#[test]
fn host_ip_must_be_private_v4() {
    let dir = scratch("hn-ip");
    let f = dir.join("lan.json");
    for (text, want) in [
        (
            r#"{"ipv4":"192.168.1.20"}"#,
            Some(Ipv4Addr::new(192, 168, 1, 20)),
        ),
        (
            r#"{"ipv4":"10.1.2.3","updated":5}"#,
            Some(Ipv4Addr::new(10, 1, 2, 3)),
        ),
        (
            r#"{"ipv4":"172.31.0.9"}"#,
            Some(Ipv4Addr::new(172, 31, 0, 9)),
        ),
        (r#"{"ipv4":"172.32.0.9"}"#, None),
        (r#"{"ipv4":"203.0.113.5"}"#, None),
        (r#"{"ipv4":"100.64.0.2"}"#, None),
        (r#"{"ipv4":null}"#, None),
        ("not json", None),
    ] {
        std::fs::write(&f, text).unwrap();
        assert_eq!(read_host_ip(&f), want, "{text}");
    }
    assert_eq!(read_host_ip(&dir.join("missing")), None);
}

#[test]
fn setting_round_trips_and_refuses_odd_files() {
    let dir = scratch("hn-setting");
    let f = dir.join(FILE_NAME);
    assert_eq!(read_setting(&f), Ok(false), "missing: off");
    write_setting(&f, true).unwrap();
    assert_eq!(read_setting(&f), Ok(true));
    std::fs::write(&f, "enabled = \"yes\"\n").unwrap();
    assert!(read_setting(&f).is_err());
    std::fs::write(&f, "enabled = true\nmore = 1\n").unwrap();
    assert!(read_setting(&f).is_err());
    let link = dir.join("link.toml");
    std::os::unix::fs::symlink(&f, &link).unwrap();
    assert!(read_setting(&link)
        .unwrap_err()
        .contains("not a regular file"));
}

// --- the filter ----------------------------------------------------------------------------

/// What `nft list table` prints for [`ruleset`] (set elements sorted, counters added).
fn listing(open: bool) -> String {
    let mut rules = String::from("\t\tiifname \"lo\" accept comment \"melissa:inside\"\n");
    if open {
        rules.push_str(
            "\t\tiifname != { \"cni0\", \"tailscale0\" } ip saddr { 10.0.0.0/8, 169.254.0.0/16, 172.16.0.0/12, 192.168.0.0/16 } accept comment \"melissa:home_network\"\n\
             \t\tiifname != { \"cni0\", \"tailscale0\" } ip6 saddr { fc00::/7, fe80::/10 } accept comment \"melissa:home_network\"\n",
        );
    }
    format!(
        "table inet melissa_home_network {{\n\
         \tchain prerouting {{\n\
         \t\ttype filter hook prerouting priority mangle; policy accept;\n\
         \t\ttcp dport {{ 7380, 7383 }} jump lan_ports\n\
         \t}}\n\n\
         \tchain lan_ports {{\n\
         {rules}\
         \t\tcounter packets 0 bytes 0 drop comment \"melissa:drop\"\n\
         \t}}\n\
         }}\n"
    )
}

#[test]
fn ruleset_opens_only_the_home_network_and_verifies() {
    let open = ruleset(true);
    assert!(open.contains("tcp dport { 7380, 7383 } jump lan_ports"));
    assert!(open.contains("iifname != { \"cni0\", \"tailscale0\" } ip saddr { 10.0.0.0/8"));
    assert!(open.contains("delete table inet melissa_home_network"));
    let shut = ruleset(false);
    assert!(!shut.contains(OPEN));
    assert!(shut.contains("counter drop comment \"melissa:drop\""));
    assert_eq!(verify(&listing(true), true), Ok(()));
    assert_eq!(verify(&listing(false), false), Ok(()));
    assert!(
        verify(&listing(true), false).is_err(),
        "open when it should be shut"
    );
    assert!(
        verify(&listing(false), true).is_err(),
        "shut when it should be open"
    );
    assert!(verify("", false).is_err());
}

/// An nft that keeps what was loaded and lists the matching fixture; `fail_open`: loading the
/// open table fails.
struct FakeNft {
    loaded: RefCell<Option<bool>>,
    fail_open: bool,
}

impl Nft for FakeNft {
    fn load(&self, script: &str) -> Result<(), String> {
        let open = script.contains(OPEN);
        if open && self.fail_open {
            return Err("nft failed".into());
        }
        *self.loaded.borrow_mut() = Some(open);
        Ok(())
    }

    fn list(&self) -> Result<String, String> {
        self.loaded
            .borrow()
            .map(listing)
            .ok_or_else(|| "no table".to_string())
    }
}

fn fake(fail_open: bool) -> FakeNft {
    FakeNft {
        loaded: RefCell::new(None),
        fail_open,
    }
}

fn inputs<'a>(setting: Result<bool, String>, ca: &'a Path, tls: &'a Path) -> Inputs<'a> {
    Inputs {
        setting,
        name: Some("melissa-box".into()),
        host_ip: Some(Ipv4Addr::new(192, 168, 1, 20)),
        ca_dir: ca,
        tls_dir: tls,
        now: at(NOW),
    }
}

#[test]
fn apply_issues_and_opens_only_when_on() {
    let dir = scratch("hn-apply");
    let (ca, tls) = (dir.join("ca"), dir.join("tls"));
    let nft = fake(false);
    let s = apply(&nft, inputs(Ok(false), &ca, &tls));
    assert!(s.ok() && !s.open, "{s:?}");
    assert!(s.certificate.is_none());
    assert!(!ca.exists(), "no CA until it is turned on");

    let s = apply(&nft, inputs(Ok(true), &ca, &tls));
    assert!(s.ok() && s.open, "{s:?}");
    let cert = s.certificate.unwrap();
    assert_eq!(cert.name, "melissa-box");
    assert_eq!(cert.ip, Some(Ipv4Addr::new(192, 168, 1, 20)));

    // An unreadable setting: shut (fail closed), the certificate stays for later.
    let s = apply(&nft, inputs(Err("bad".into()), &ca, &tls));
    assert!(!s.open && s.verified && !s.ok());
    assert!(s.certificate.is_some());
}

#[test]
fn apply_fails_closed() {
    let dir = scratch("hn-closed");
    let (ca, tls) = (dir.join("ca"), dir.join("tls"));
    let s = apply(&fake(true), inputs(Ok(true), &ca, &tls));
    assert!(!s.open && s.verified && !s.ok(), "{s:?}");
    let mut no_name = inputs(Ok(true), &ca, &tls);
    no_name.name = None;
    let s = apply(&fake(false), no_name);
    assert!(!s.open && !s.ok());
}

// --- the certificates ------------------------------------------------------------------------

fn verifier(tls: &Path) -> Arc<WebPkiServerVerifier> {
    let mut roots = RootCertStore::empty();
    roots
        .add(CertificateDer::from(
            std::fs::read(tls.join(CA_CERT_FILE)).unwrap(),
        ))
        .unwrap();
    WebPkiServerVerifier::builder_with_provider(
        Arc::new(roots),
        Arc::new(rustls::crypto::ring::default_provider()),
    )
    .build()
    .unwrap()
}

fn check(v: &WebPkiServerVerifier, leaf: &CertificateDer<'_>, name: &str) -> Result<(), String> {
    v.verify_server_cert(
        leaf,
        &[],
        &ServerName::try_from(name.to_string()).unwrap(),
        &[],
        UnixTime::since_unix_epoch(Duration::from_secs(NOW + 86_400)),
    )
    .map(|_| ())
    .map_err(|e| e.to_string())
}

fn leaf(tls: &Path) -> CertificateDer<'static> {
    CertificateDer::from_pem_file(tls.join(CERT_FILE)).unwrap()
}

#[test]
fn the_leaf_verifies_for_the_name_its_apps_and_the_address() {
    let dir = scratch("hn-leaf");
    let (ca, tls) = (dir.join("ca"), dir.join("tls"));
    let ip = Some(Ipv4Addr::new(192, 168, 1, 20));
    let (info, changed) = ensure_certificate(&ca, &tls, "melissa-box", ip, at(NOW)).unwrap();
    assert!(changed);
    let v = verifier(&tls);
    let l = leaf(&tls);
    for ok in [
        "melissa-box.local",
        "nextcloud.melissa-box.local",
        "192.168.1.20",
    ] {
        assert_eq!(check(&v, &l, ok), Ok(()), "{ok}");
    }
    for bad in [
        "other.local",
        "a.b.melissa-box.local",
        "192.168.1.21",
        "example.com",
    ] {
        assert!(check(&v, &l, bad).is_err(), "{bad}");
    }
    assert_eq!(info.ca_fingerprint.len(), 32 * 3 - 1);
    let ca_der = std::fs::read(tls.join(CA_CERT_FILE)).unwrap();
    assert_eq!(fingerprint(&ca_der), info.ca_fingerprint);

    // File modes: the CA key root only; the leaf key for the group.
    use std::os::unix::fs::PermissionsExt;
    let mode = |p: PathBuf| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(ca.join(CA_KEY_FILE)), 0o600);
    assert_eq!(mode(tls.join(KEY_FILE)), 0o640);
    assert!(
        !tls.join(CA_KEY_FILE).exists(),
        "the CA key never goes to the server"
    );
}

#[test]
fn the_ca_cannot_vouch_for_other_names_or_addresses() {
    let dir = scratch("hn-constraint");
    let (ca, tls) = (dir.join("ca"), dir.join("tls"));
    ensure_certificate(&ca, &tls, "melissa-box", None, at(NOW)).unwrap();
    // Someone with the CA key signs for names outside the constraint: devices refuse them.
    let key =
        rcgen::KeyPair::from_pem(&std::fs::read_to_string(ca.join(CA_KEY_FILE)).unwrap()).unwrap();
    let issuer = rcgen::Issuer::new(ca_params("melissa-box", days_of(at(NOW))), key);
    let v = verifier(&tls);
    for name in [
        "example.com",
        "203.0.113.7",
        "fd00::1",
        "melissa-box.local.example.com",
    ] {
        let p = rcgen::CertificateParams::new(vec![name.to_string()]).unwrap();
        let k = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
        let mut p = p;
        p.not_before = rcgen::date_time_ymd(2026, 1, 1);
        p.not_after = rcgen::date_time_ymd(2027, 1, 1);
        let forged = p.signed_by(&k, &issuer).unwrap();
        let err = check(&v, forged.der(), name).unwrap_err();
        assert!(
            err.contains("NameConstraint") || err.contains("name constraint"),
            "{name}: {err}"
        );
    }
    // The name constraint is critical (fail closed on a device that can't read it).
    let ca_der = std::fs::read(tls.join(CA_CERT_FILE)).unwrap();
    let oid_critical = [0x06, 0x03, 0x55, 0x1d, 0x1e, 0x01, 0x01, 0xff];
    assert!(ca_der
        .windows(oid_critical.len())
        .any(|w| w == oid_critical));
}

#[test]
fn issued_again_only_when_something_changed() {
    let dir = scratch("hn-again");
    let (ca, tls) = (dir.join("ca"), dir.join("tls"));
    let a = Some(Ipv4Addr::new(192, 168, 1, 20));
    let b = Some(Ipv4Addr::new(10, 0, 0, 7));
    let (first, _) = ensure_certificate(&ca, &tls, "melissa-box", a, at(NOW)).unwrap();
    let pem = std::fs::read(tls.join(CERT_FILE)).unwrap();
    let (_, changed) = ensure_certificate(&ca, &tls, "melissa-box", a, at(NOW + 86_400)).unwrap();
    assert!(!changed);
    assert_eq!(std::fs::read(tls.join(CERT_FILE)).unwrap(), pem);

    // The LAN address moved: a new leaf from the same CA, so devices keep trusting it.
    let (moved, changed) = ensure_certificate(&ca, &tls, "melissa-box", b, at(NOW)).unwrap();
    assert!(changed);
    assert_eq!(moved.ca_fingerprint, first.ca_fingerprint);
    assert_eq!(check(&verifier(&tls), &leaf(&tls), "10.0.0.7"), Ok(()));

    // A public address is never put in.
    let (public, _) = ensure_certificate(
        &ca,
        &tls,
        "melissa-box",
        Some(Ipv4Addr::new(203, 0, 113, 5)),
        at(NOW),
    )
    .unwrap();
    assert_eq!(public.ip, None);

    // A month before it expires: issued again.
    let late = NOW + (LEAF_DAYS as u64 - 20) * 86_400;
    let (_, changed) = ensure_certificate(&ca, &tls, "melissa-box", None, at(late)).unwrap();
    assert!(changed);

    // The host was renamed: a new CA (devices install it again).
    let (renamed, changed) = ensure_certificate(&ca, &tls, "other-box", None, at(NOW)).unwrap();
    assert!(changed);
    assert_ne!(renamed.ca_fingerprint, first.ca_fingerprint);
}

// --- the server's control ----------------------------------------------------------------------

struct FakeRoot {
    nft: std::sync::Mutex<Option<bool>>,
    ca: PathBuf,
    tls: PathBuf,
    setting: PathBuf,
    status: PathBuf,
}

impl Applier for FakeRoot {
    fn apply(&self) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move {
            struct N<'a>(&'a std::sync::Mutex<Option<bool>>);
            impl Nft for N<'_> {
                fn load(&self, script: &str) -> Result<(), String> {
                    *self.0.lock().unwrap() = Some(script.contains(OPEN));
                    Ok(())
                }
                fn list(&self) -> Result<String, String> {
                    Ok(listing(self.0.lock().unwrap().unwrap_or(false)))
                }
            }
            let s = apply(
                &N(&self.nft),
                Inputs {
                    setting: read_setting(&self.setting),
                    name: Some("melissa-box".into()),
                    host_ip: Some(Ipv4Addr::new(192, 168, 1, 20)),
                    ca_dir: &self.ca,
                    tls_dir: &self.tls,
                    now: SystemTime::now(),
                },
            );
            write_status(&self.status, &s).map_err(|e| e.to_string())
        })
    }
}

#[tokio::test]
async fn the_control_turns_it_on_and_off() {
    let dir = scratch("hn-control");
    let root = Arc::new(FakeRoot {
        nft: std::sync::Mutex::new(None),
        ca: dir.join("ca"),
        tls: dir.join("tls"),
        setting: dir.join(FILE_NAME),
        status: dir.join("status.json"),
    });
    let c = HomeNetworkControl::new(Parts {
        setting: root.setting.clone(),
        status: root.status.clone(),
        tls_dir: root.tls.clone(),
        host_file: dir.join("lan.json"),
        request_dir: None,
        name: "melissa-box".into(),
        http_port: HTTP_PORT,
        https_port: HTTPS_PORT,
        applier: root.clone(),
        audit: None,
    });
    let mut changes = c.subscribe();
    let v = c.view();
    assert!(!v.on && !v.serving && v.problem.is_none() && v.fingerprint.is_none());
    assert_eq!(v.address, "https://melissa-box.local:7383");
    assert_eq!(v.cert_page, "http://melissa-box.local:7380/certificate");

    let v = c.set(true, "owner").await.unwrap();
    assert!(v.on && v.serving, "{v:?}");
    assert_eq!(v.fallback.as_deref(), Some("https://192.168.1.20:7383"));
    assert_eq!(
        v.cert_page_ip.as_deref(),
        Some("http://192.168.1.20:7380/certificate")
    );
    assert!(v.fingerprint.is_some());
    assert!(c.ca_der().is_some());
    assert!(changes.has_changed().unwrap());
    changes.mark_unchanged();

    let v = c.set(false, "owner").await.unwrap();
    assert!(!v.on && !v.serving);
    assert_eq!(*root.nft.lock().unwrap(), Some(false), "ports shut");
    assert!(changes.has_changed().unwrap());
    assert_eq!(c.https_url("192.168.1.20"), "https://192.168.1.20:7383");
}
