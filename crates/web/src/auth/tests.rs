use super::*;

#[test]
fn paths_are_public_member_or_owner() {
    for p in [
        "/login",
        "/claim",
        "/healthz",
        "/reset-status",
        "/assets/melissa.css",
        "/invite/abc",
        "/mcp/tok",
    ] {
        assert_eq!(need(p), Need::Public, "{p}");
    }
    // Members: their own chat, account and apps (each agent or app checked in the gate).
    for p in [
        "/",
        "/chat",
        "/settings",
        "/settings/account",
        "/settings/about",
        "/reauth",
        "/logout",
        "/ui/account/password",
        "/cluster",
        "/api/apps",
        "/api/apps/nextcloud",
        "/agents/d-0a1b2c3d.a3",
        "/ui/agents/d-0a1b2c3d.a3/messages",
        "/ui/files/d-0a1b2c3d.a3/upload",
        "/ui/confirmations/4/ask",
    ] {
        assert_eq!(need(p), Need::Member, "{p}");
    }
    // Everything else is the owner's and admins' (a new path too, until it is listed).
    for p in [
        "/ui/stream",
        "/api/lead/status",
        "/settings/agents",
        "/settings/developer",
        "/settings/about/rust-crates",
        "/api/host/setup-code",
        "/loginx",
        "/settings/peoplex",
        "/attention",
        "/approvals",
        "/usage",
        "/chats",
        "/api/confirmations",
        "/ui/confirmations/4/approve",
        "/ui/confirmations/4/always",
        "/ui/agents/d-0a1b2c3d.a3/backend",
        "/settings/people",
        "/ui/people/invites",
        "/settings/providers",
        "/settings/providers/add",
        "/ui/settings/providers/claude/key",
        "/api/settings/providers",
        "/settings/apps",
        "/ui/settings/apps",
        "/settings/tailscale",
        "/ui/settings/tailscale/sign-in",
        "/settings/updates",
        "/api/settings/updates/apply",
        "/ui/settings/restart",
        "/ui/apps/nextcloud/force-delete",
        "/api/apps/nextcloud/force-delete",
        "/api/usage/providers",
        "/api/threads",
        "/api/threads/lead/d-0a1b2c3d.a1",
    ] {
        assert_eq!(need(p), Need::Manager, "{p}");
    }
    // The owner's alone: resetting the device.
    for p in [
        "/settings/reset",
        "/ui/settings/reset",
        "/api/settings/reset",
    ] {
        assert_eq!(need(p), Need::Owner, "{p}");
    }
}

/// A member's request names only what they may: a POST where only a GET is theirs (or the
/// other way round) is the owner's and admins'.
#[test]
fn a_members_paths_depend_on_the_method() {
    let (get, post) = (Method::GET, Method::POST);
    assert!(member_path(&get, "/api/apps/nextcloud").is_some());
    assert!(member_path(&post, "/api/apps/nextcloud").is_none());
    assert!(member_path(&post, "/ui/agents/x/messages").is_some());
    assert!(member_path(&get, "/ui/agents/x/messages").is_none());
    assert!(member_path(&post, "/ui/confirmations/4/deny").is_some());
    assert!(member_path(&post, "/ui/confirmations/4/approve").is_none());
    // A file box's keep time is the owner's and admins' (its GET path is a file's).
    assert!(member_path(&post, "/ui/files/d.a3/retention").is_none());
    assert!(member_path(&get, "/settings").is_some());
    assert!(member_path(&post, "/settings").is_none());
    assert_eq!(
        member_path(&get, "/ui/apps/minecraft"),
        Some(MemberPath::App("minecraft"))
    );
    assert_eq!(
        member_path(&post, "/api/files/d.a3/f1/delete"),
        Some(MemberPath::Agent("d.a3"))
    );
}

#[test]
fn sensitive_actions_are_mutations_only() {
    let post = Method::POST;
    for p in [
        "/ui/apps/x/setup-password/reveal",
        "/ui/apps/x/setup-password/dismiss",
        "/ui/apps/x/force-delete",
        "/ui/settings/apps",
        "/ui/settings/tailscale/sign-in",
        "/ui/settings/tailscale/enable",
        "/ui/settings/providers/claude",
        "/api/settings/providers/claude",
        "/ui/people/invites",
        "/ui/settings/reset",
        "/api/settings/reset",
    ] {
        assert!(sensitive(&post, p), "{p}");
        assert!(!sensitive(&Method::GET, p), "{p}");
    }
    for p in [
        "/ui/messages",
        "/ui/apps/x/setup-password",
        "/ui/settings/files",
        "/ui/account/password",
    ] {
        assert!(!sensitive(&post, p), "{p}");
    }
}

#[test]
fn next_stays_on_this_site() {
    assert_eq!(safe_next(Some("/settings?x=1")), "/settings?x=1");
    for bad in [
        "//evil.example",
        "https://evil.example",
        "/\\evil",
        "evil",
        "/login?next=/x",
        "/reauth",
    ] {
        assert_eq!(safe_next(Some(bad)), "/", "{bad}");
    }
    assert_eq!(safe_next(None), "/");
}

#[test]
fn cookies_are_read_by_either_name() {
    let mut h = HeaderMap::new();
    h.insert(
        header::COOKIE,
        HeaderValue::from_static("a=1; melissa_session=tok; b=2"),
    );
    assert_eq!(session_cookie(&h).as_deref(), Some("tok"));
    let mut h = HeaderMap::new();
    h.insert(
        header::COOKIE,
        HeaderValue::from_static("__Host-melissa_session=sec"),
    );
    assert_eq!(session_cookie(&h).as_deref(), Some("sec"));
    assert_eq!(session_cookie(&HeaderMap::new()), None);
    // Plain HTTP: no prefix, no Secure; HTTPS: both.
    let plain = set_cookie(&HeaderMap::new(), Some("t"));
    assert_eq!(
        plain,
        "melissa_session=t; Path=/; HttpOnly; SameSite=Strict; Max-Age=2592000"
    );
    let mut tls = HeaderMap::new();
    tls.insert("x-forwarded-proto", HeaderValue::from_static("https"));
    let secure = set_cookie(&tls, Some("t"));
    assert!(secure
        .to_str()
        .unwrap()
        .starts_with("__Host-melissa_session=t; Path=/;"));
    assert!(secure.to_str().unwrap().ends_with("; Secure"));
    assert!(set_cookie(&tls, None)
        .to_str()
        .unwrap()
        .contains("Max-Age=0"));
}

#[test]
fn multipart_token_must_be_the_first_part() {
    let good = b"--B\r\nContent-Disposition: form-data; name=\"_csrf\"\r\n\r\ntok\r\n--B\r\n";
    assert!(multipart_token_ok(good, "B", "tok"));
    assert!(!multipart_token_ok(good, "B", "other"));
    assert!(!multipart_token_ok(good, "C", "tok"));
    let second = b"--B\r\nContent-Disposition: form-data; name=\"text\"\r\n\r\nhi\r\n--B\r\nContent-Disposition: form-data; name=\"_csrf\"\r\n\r\ntok\r\n";
    assert!(!multipart_token_ok(second, "B", "tok"));
}
