//! Settings → Help (owner, 2026-11-28): the owner's six topics and Copy diagnostics, a member's
//! three topics without checks, host commands or diagnostics, Check again, and the section's
//! place (Melissa group, above About, found by search). Through the sign-in gate.

use melissa_auth::NewSession;

use super::*;

async fn get_as(app: &Router, s: &NewSession, uri: &str) -> (StatusCode, String) {
    let (status, _, body) = send(app, as_(s, "GET", uri).body(Body::empty()).unwrap()).await;
    (status, body)
}

#[tokio::test]
async fn the_owner_sees_six_topics_and_the_diagnostics() {
    let t = TestBox::new();
    // A warning with things that must never be copied (its message ships in the test binary,
    // so only the second pass stands between it and the copy).
    crate::diagnostics::log_tail().push(crate::diagnostics::Captured {
        at: 1,
        level: tracing::Level::WARN,
        target: "melissa_web::auth",
        message: Some(
            "sign-in for ana from 203.0.113.5 password=hunter2 https://login.example.com/x".into(),
        ),
        fields: vec![("user", None), ("status", Some("401".into()))],
        more_fields: 0,
    });
    let (status, page) = get_as(&t.app, &t.owner, "/settings/help").await;
    assert_eq!(status, StatusCode::OK);
    assert!(page.contains("<h1 class=\"settings-here\" tabindex=\"-1\">Help</h1>"));
    for id in crate::settings::help::TOPICS {
        assert!(page.contains(&format!("id=\"help-{id}\"")), "{id}");
    }
    assert!(page.contains("Check again") && page.contains("Copy diagnostics"));
    assert!(page.contains("Show what\u{2019}s copied"));
    // The checks ran (the page waits for them): no topic still says "Checking".
    assert!(!page.contains("data-status=\"checking\""), "{page}");
    let diag = &page[page.find("id=\"help-diagnostics-text\"").unwrap()..];
    let diag = &diag[..diag.find("</pre>").unwrap()];
    assert!(diag.contains("Melissa "), "{diag}");
    assert!(diag.contains("--- last "), "{diag}");
    for leak in [
        "hunter2",
        "203.0.113.5",
        "login.example.com",
        ">ana",
        " ana ",
    ] {
        assert!(!diag.contains(leak), "{leak} in {diag}");
    }
    assert!(
        diag.contains("[person]") && diag.contains("[address]"),
        "{diag}"
    );
    assert!(
        diag.contains(
            "WARN melissa_web::auth: sign-in for [person] from [address] password=[left out]"
        ) && diag.contains("user=[left out] status=401"),
        "{diag}"
    );
}

#[tokio::test]
async fn a_member_sees_three_topics_and_no_diagnostics() {
    let t = TestBox::new();
    let (status, page) = get_as(&t.app, &t.member, "/settings/help").await;
    assert_eq!(status, StatusCode::OK);
    for id in ["remote", "sign-in", "apps"] {
        assert!(page.contains(&format!("id=\"help-{id}\"")), "{id}");
    }
    for id in ["disk", "backup", "update"] {
        assert!(!page.contains(&format!("id=\"help-{id}\"")), "{id}");
    }
    for no in [
        "Copy diagnostics",
        "help-checks",
        "sudo ",
        "Check again",
        "Open Providers",
    ] {
        assert!(!page.contains(no), "{no}");
    }
    assert!(page.contains("ana hears about disk space, backups and updates."));
    // Check again is the owner's: a member's post changes nothing.
    let req = as_(&t.member, "POST", "/ui/settings/help/check")
        .body(Body::empty())
        .unwrap();
    let (status, h, _) = send(&t.app, req).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(h[header::LOCATION], "/settings/help");
}

#[tokio::test]
async fn check_again_shows_checking_then_the_result() {
    let t = TestBox::new();
    let req = as_(&t.owner, "POST", "/ui/settings/help/check")
        .header("hx-request", "true")
        .body(Body::empty())
        .unwrap();
    let (status, _, region) = send(&t.app, req).await;
    assert_eq!(status, StatusCode::OK);
    assert!(region.contains("data-status=\"checking\"") && region.contains("disabled"));
    assert!(region.contains("hx-get=\"/ui/settings/help\""), "it polls");
    assert!(region.contains("Checking\u{2026}") && region.contains("hx-swap-oob"));
    // The poll gets the result once the checks are done.
    let mut done = String::new();
    for _ in 0..100 {
        let (_, r) = get_as(&t.app, &t.owner, "/ui/settings/help").await;
        if !r.contains("data-status=\"checking\"") {
            done = r;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(
        done.contains("id=\"help-update\"") && !done.contains("hx-trigger"),
        "{done}"
    );
    assert!(done.contains("Checked just now"));
}

#[tokio::test]
async fn a_topic_link_lists_its_checks() {
    let t = TestBox::new();
    let (_, page) = get_as(&t.app, &t.owner, &crate::help_topic_href("remote")).await;
    let remote = &page[page.find("id=\"help-remote\"").unwrap()..];
    let remote = &remote[..remote.find("id=\"help-sign-in\"").unwrap()];
    assert!(
        remote.contains("Melissa answers on this device"),
        "{remote}"
    );
    // Without the host helper's report: said, not guessed.
    assert!(remote.contains("Couldn\u{2019}t tell what the host\u{2019}s firewall does"));
}

#[tokio::test]
async fn help_sits_above_about_and_search_finds_it() {
    let t = TestBox::new();
    for s in [&t.owner, &t.member] {
        let (_, page) = get_as(&t.app, s, "/settings/about").await;
        let help = page
            .find("href=\"/settings/help\"")
            .expect("Help in the list");
        let about = page.find("href=\"/settings/about\"").unwrap();
        assert!(help < about);
        let row = &page[..help];
        let row = &row[row.rfind("<li").unwrap()..];
        assert!(
            row.contains("firewall") && row.contains("troubleshoot"),
            "{row}"
        );
    }
}
