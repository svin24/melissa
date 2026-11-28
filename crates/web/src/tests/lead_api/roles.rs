//! Members and admins (DECISIONS 2026-11-28): who may use which route, enforced by the
//! sign-in gate and the handlers, for each role. The agents' tools are checked in
//! `melissa_agent::tools::people_tests`.

use melissa_auth::NewSession;

use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Who {
    Member,
    Admin,
    Owner,
}

async fn status(b: &TestBox, s: &NewSession, method: &str, uri: &str) -> StatusCode {
    let mut req = as_(s, method, uri)
        .header("hx-request", "true")
        .body(Body::empty())
        .unwrap();
    // A form that takes the password over plain HTTP is accepted only from this device (a
    // transport rule, not a role one): ask as from this device.
    if crate::auth::takes_password(uri) {
        req.headers_mut()
            .insert(header::HOST, header::HeaderValue::from_static("localhost"));
    }
    // The status only: a stream's body never ends.
    b.app.clone().oneshot(req).await.unwrap().status()
}

fn session(b: &TestBox, who: Who) -> &NewSession {
    match who {
        Who::Member => &b.member,
        Who::Admin => &b.admin,
        Who::Owner => &b.owner,
    }
}

/// The matrix: each route, and the roles that may use it. A refusal is a 403 from the gate
/// or the handler; anything else means it was let through.
#[tokio::test]
async fn each_role_reaches_exactly_its_routes() {
    use Who::*;
    let b = TestBox::new();
    let bob = b.member.view.person.id.clone();
    let cy = b.admin.view.person.id.clone();
    let mine = b.lead.agents().personal_chat(&bob).unwrap().id;
    let theirs = b.lead.agents().personal_chat(&cy).unwrap().id;
    let (c, _rx) = b
        .lead
        .confirmations()
        .request(7, "deploy_app", &serde_json::json!({}), "r");
    let all: &[Who] = &[Member, Admin, Owner];
    let managers: &[Who] = &[Admin, Owner];
    let owner: &[Who] = &[Owner];
    let routes: Vec<(&str, String, &[Who])> = vec![
        // Everyone's: their chat, their account, the apps list.
        ("GET", "/chat".into(), all),
        ("GET", "/settings".into(), all),
        ("GET", "/settings/account".into(), all),
        ("GET", "/settings/about".into(), all),
        ("GET", "/cluster".into(), all),
        ("GET", "/api/apps".into(), all),
        // A member's own chat; someone else's is the owner's and admins' only.
        ("GET", format!("/agents/{mine}"), all),
        ("GET", format!("/agents/{theirs}"), managers),
        ("GET", format!("/api/files/{theirs}"), managers),
        ("POST", format!("/ui/agents/{theirs}/cancel"), managers),
        // The household's chat with Melissa and everything around it.
        ("GET", "/agents/lead".into(), managers),
        ("GET", "/ui/stream".into(), managers),
        ("GET", "/api/lead/status".into(), managers),
        ("GET", "/api/agents".into(), managers),
        ("GET", "/chats".into(), managers),
        ("GET", "/api/files/melissa".into(), managers),
        ("POST", "/ui/cancel".into(), managers),
        // Approvals: answered by the owner and admins only.
        ("GET", "/approvals".into(), managers),
        ("GET", "/attention".into(), managers),
        ("GET", "/api/confirmations".into(), managers),
        (
            "POST",
            format!("/api/confirmations/{}/always", c.id),
            managers,
        ),
        // Settings beyond their account; Usage; agents.
        ("GET", "/settings/people".into(), managers),
        ("GET", "/settings/providers".into(), managers),
        ("GET", "/settings/agents".into(), managers),
        ("GET", "/settings/permissions".into(), managers),
        ("GET", "/settings/apps".into(), managers),
        ("GET", "/settings/updates".into(), managers),
        ("GET", "/settings/developer".into(), managers),
        ("GET", "/usage".into(), managers),
        ("GET", "/settings/agents/new".into(), managers),
        ("POST", "/ui/people/invites".into(), managers),
        // Changing an app.
        ("POST", "/ui/apps/nextcloud/stop".into(), managers),
        ("POST", "/ui/apps/nextcloud/people".into(), managers),
        (
            "POST",
            "/ui/apps/nextcloud/network/internet".into(),
            managers,
        ),
        // Updates: the owner's and admins'.
        ("GET", "/settings/updates".into(), managers),
        ("POST", "/ui/settings/updates/apply".into(), managers),
        ("POST", "/ui/settings/updates/rollback".into(), managers),
        // Help: everyone reads it; Check again (and the diagnostics) are the owner's.
        ("GET", "/settings/help".into(), all),
        ("GET", "/ui/settings/help".into(), all),
        // Backups and restoring: the owner's alone, not admins' (2026-11-28 review).
        ("GET", "/settings/backups".into(), owner),
        ("GET", "/ui/settings/backups".into(), owner),
        ("POST", "/ui/settings/backups/run".into(), owner),
        ("POST", "/ui/settings/backups/restore".into(), owner),
        ("POST", "/ui/settings/backups/restore-all".into(), owner),
        ("POST", "/ui/settings/backups/reinstall".into(), owner),
        ("POST", "/ui/settings/backups/recovery-key".into(), owner),
        (
            "POST",
            "/ui/settings/backups/recovery-key/reveal".into(),
            owner,
        ),
        ("GET", "/setup/restore".into(), owner),
        ("GET", "/ui/setup/restore".into(), owner),
        ("POST", "/ui/setup/restore/key".into(), owner),
        ("POST", "/ui/setup/restore/start".into(), owner),
        // Remote access (home network HTTPS): the owner's and admins'; turning it on and a
        // new certificate take the password in their own forms.
        ("GET", "/settings/remote".into(), managers),
        (
            "POST",
            "/ui/settings/remote/home-network/on".into(),
            managers,
        ),
        (
            "POST",
            "/ui/settings/remote/home-network/new-certificate".into(),
            managers,
        ),
        ("POST", "/ui/settings/remote/home-network".into(), managers),
        ("GET", "/settings/tailscale".into(), managers),
        // The certificate page: public (no sign-in needed; on 7380 its own listener).
        ("GET", "/certificate".into(), all),
        ("GET", "/certificate/ca.crt".into(), all),
        // Resetting the device: the owner's alone.
        ("GET", "/settings/reset".into(), owner),
        ("POST", "/api/settings/reset".into(), &[]),
    ];
    for (method, uri, may) in &routes {
        for who in [Member, Admin, Owner] {
            // Never actually reset (the owner's route is checked as a GET above).
            if *method == "POST" && uri.contains("/reset") && who == Owner {
                continue;
            }
            let got = status(&b, session(&b, who), method, uri).await;
            if may.contains(&who) {
                // Let through (401 here is "your password again", not a refusal).
                assert!(
                    got != StatusCode::FORBIDDEN,
                    "{who:?} {method} {uri}: {got}"
                );
            } else {
                assert_eq!(got, StatusCode::FORBIDDEN, "{who:?} {method} {uri}");
            }
        }
    }
    // The certificate page answers without any sign-in, and Remote access asks for one.
    let anon = |uri: &str| {
        axum::http::Request::builder()
            .uri(uri)
            .header(header::HOST, "melissa.example.com")
            .body(Body::empty())
            .unwrap()
    };
    let got = b.app.clone().oneshot(anon("/certificate")).await.unwrap();
    assert!(got.status() != StatusCode::FORBIDDEN && got.status() != StatusCode::UNAUTHORIZED);
    assert!(!got.status().is_redirection(), "{}", got.status());
    let got = b
        .app
        .clone()
        .oneshot(anon("/settings/remote"))
        .await
        .unwrap();
    assert!(
        got.status() == StatusCode::UNAUTHORIZED || got.status().is_redirection(),
        "{}",
        got.status()
    );
    // Help: an admin reads the topics, never the diagnostics or the owner's checks.
    let req = as_(&b.admin, "GET", "/settings/help")
        .body(Body::empty())
        .unwrap();
    let (_, _, page) = send(&b.app, req).await;
    assert!(!page.contains("Copy diagnostics"), "{page}");
    // The gate marks restoring owner-only (the handlers check `owner_only()` again).
    for uri in [
        "/ui/settings/backups/restore",
        "/ui/settings/backups/restore-all",
        "/ui/settings/backups/reinstall",
        "/ui/settings/backups/recovery-key",
    ] {
        assert!(crate::auth::need(uri) == crate::auth::Need::Owner, "{uri}");
    }
    // Approve: never a member, not even with the request in front of them.
    let got = status(
        &b,
        &b.member,
        "POST",
        &format!("/ui/confirmations/{}/approve", c.id),
    )
    .await;
    assert_eq!(got, StatusCode::FORBIDDEN);
    assert!(b.lead.confirmations().get(c.id).is_some());
    let got = status(
        &b,
        &b.admin,
        "POST",
        &format!("/ui/confirmations/{}/approve", c.id),
    )
    .await;
    assert_eq!(got, StatusCode::OK);
    assert!(b.lead.confirmations().get(c.id).is_none());
}

/// A member's chat stream (`/ui/agents/<theirs>/stream`), opened where the page ends.
async fn member_stream(b: &TestBox) -> (Body, String) {
    let bob = b.member.view.person.id.clone();
    let mine = b.lead.agents().personal_chat(&bob).unwrap().id;
    let log = b.lead.agents().events_of(&mine).unwrap();
    let uri = format!(
        "/ui/agents/{mine}/stream?since={}&epoch={}",
        log.last_seq(),
        log.epoch()
    );
    let res = b
        .app
        .clone()
        .oneshot(as_(&b.member, "GET", &uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    (res.into_body(), mine)
}

/// The next SSE frame within 5 s (None: the stream ended).
async fn frame(body: &mut Body) -> Option<String> {
    let f = tokio::time::timeout(Duration::from_secs(5), body.frame())
        .await
        .expect("an SSE frame (or the end) within 5 s")?
        .unwrap();
    Some(String::from_utf8_lossy(&f.into_data().unwrap()).into_owned())
}

/// Every event of a member's stream is worked out as the member, also after the request that
/// opened it is over: the sidebar never turns into the owner's (2026-11-28 review).
#[tokio::test]
async fn a_members_stream_shows_their_sidebar_past_the_first_event() {
    let b = TestBox::new();
    let (mut body, mine) = member_stream(&b).await;
    // The owner's helper: the roster changes for everyone's streams.
    b.lead
        .agents()
        .registry()
        .create("Ledger", "stuck", None, "lead")
        .unwrap();
    // Then a message in bob's own chat: an event the member's stream must send.
    let log = b.lead.agents().events_of(&mine).unwrap();
    log.push(LeadEvent::UserMessage {
        owner_msg: None,
        turn: 1,
        text: "Hello from bob".into(),
        attachments: vec![],
        scheduled: None,
    });
    let mut all = String::new();
    while !all.contains("Hello from bob") {
        all.push_str(&frame(&mut body).await.expect("stream still open"));
    }
    for leak in ["Ledger", "Lead agent", "Needs attention"] {
        assert!(!all.contains(leak), "{leak} in a member's stream: {all}");
    }
}

/// A stream ends when its viewer no longer may see it: signed out, or made a member.
#[tokio::test]
async fn streams_end_when_the_session_or_role_goes() {
    let b = TestBox::new();
    // Signed out: bob's chat stream ends at its next wake.
    let (mut body, mine) = member_stream(&b).await;
    b.auth.sign_out(&b.member.token, "test");
    let log = b.lead.agents().events_of(&mine).unwrap();
    log.push(LeadEvent::UserMessage {
        owner_msg: None,
        turn: 1,
        text: "after sign-out".into(),
        attachments: vec![],
        scheduled: None,
    });
    let mut seen = String::new();
    while let Some(f) = frame(&mut body).await {
        seen.push_str(&f);
    }
    assert!(!seen.contains("after sign-out"), "{seen}");
    // Made a member: an admin's stream of Melissa's chat ends.
    let (since, epoch) = (b.lead.events().last_seq(), b.lead.events().epoch());
    let res = b
        .app
        .clone()
        .oneshot(
            as_(
                &b.admin,
                "GET",
                &format!("/ui/stream?since={since}&epoch={epoch}"),
            )
            .body(Body::empty())
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let mut body = res.into_body();
    let cy = b.admin.view.person.id.clone();
    let ana = b.owner.view.person.id.clone();
    b.auth
        .set_role(&cy, melissa_auth::Role::Member, &ana, "test")
        .unwrap();
    b.lead.events().push(LeadEvent::UserMessage {
        owner_msg: None,
        turn: 1,
        text: "for managers".into(),
        attachments: vec![],
        scheduled: None,
    });
    let mut seen = String::new();
    while let Some(f) = frame(&mut body).await {
        seen.push_str(&f);
    }
    assert!(!seen.contains("for managers"), "{seen}");
}

/// Whoever answers a member's request sees what it really runs, apart from the assistant's
/// words for it (2026-11-28 review: the confused deputy).
#[tokio::test]
async fn a_members_request_shows_the_command_it_runs() {
    let b = TestBox::new();
    let bob = b.member.view.person.id.clone();
    let (c, _rx) = b.lead.confirmations().request_member(
        7,
        "agent:execute",
        &serde_json::json!({
            "title": "Tidy up old images",
            "input": {"command": "rm -rf /var/lib/melissa"}
        }),
        "destructive action",
        &bob,
    );
    b.lead.confirmations().set_asked(c.id, &bob, true).unwrap();
    let req = as_(&b.owner, "GET", "/attention")
        .body(Body::empty())
        .unwrap();
    let (_, _, page) = send(&b.app, req).await;
    assert!(page.contains("bob asks: Run a command?"), "{page}");
    assert!(
        page.contains("The assistant&#39;s description: Tidy up old images")
            || page.contains("The assistant's description: Tidy up old images"),
        "{page}"
    );
    assert!(
        page.contains("<code>rm -rf /var/lib/melissa</code>"),
        "{page}"
    );
}

/// Roles: the owner and admins give them, the password is asked again (People is
/// sensitive), and the owner's never changes.
#[tokio::test]
async fn roles_are_given_by_the_owner_and_admins_and_never_the_owners() {
    let b = TestBox::new();
    let bob = b.member.view.person.id.clone();
    let ana = b.owner.view.person.id.clone();
    let role = |s: &NewSession, id: &str, role: &str| {
        let req = as_(s, "POST", &format!("/ui/people/{id}/role"))
            .header("hx-request", "true")
            .body(Body::from(format!("role={role}")))
            .unwrap();
        send(&b.app, req)
    };
    // A member gives nobody a role.
    assert_eq!(
        role(&b.member, &bob, "admin").await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(b.auth.role_of(&bob), Some(melissa_auth::Role::Member));
    // The owner's role can't be changed, not by an admin either.
    let (_, _, body) = role(&b.admin, &ana, "member").await;
    assert!(
        body.contains("The owner can't be removed or changed."),
        "{body}"
    );
    assert_eq!(b.auth.role_of(&ana), Some(melissa_auth::Role::Owner));
    // An admin makes bob an admin; he reaches People now.
    let (status, _, body) = role(&b.admin, &bob, "admin").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("bob is an admin now."), "{body}");
    let req = as_(&b.member, "GET", "/settings/people")
        .body(Body::empty())
        .unwrap();
    assert_eq!(send(&b.app, req).await.0, StatusCode::OK);
    // The People page: a role select on everyone's row but the owner's and the viewer's.
    let req = as_(&b.owner, "GET", "/settings/people")
        .body(Body::empty())
        .unwrap();
    let (_, _, page) = send(&b.app, req).await;
    assert_eq!(
        page.matches("name=\"role\"").count(),
        3,
        "two rows and the invite"
    );
    assert!(page.contains("As an admin"));
    // An invite as an admin gives the admin role.
    let req = as_(&b.owner, "POST", "/ui/people/invites")
        .header("hx-request", "true")
        .body(Body::from("role=admin"))
        .unwrap();
    assert_eq!(send(&b.app, req).await.0, StatusCode::OK);
    assert!(b
        .auth
        .invites()
        .iter()
        .any(|i| i.role == melissa_auth::Role::Admin));
}

/// Removing a person: their chat goes, their helpers move to the owner, their files are kept
/// 5 days, the apps only they could open become the owner's; the confirm says so.
#[tokio::test]
async fn removing_a_person_deletes_their_chat_and_moves_their_helpers() {
    let b = TestBox::new();
    let bob = b.member.view.person.id.clone();
    let ana = b.owner.view.person.id.clone();
    let mine = b.lead.agents().personal_chat(&bob).unwrap().id;
    // A helper made for bob (his message started the turn that made it).
    let helper = melissa_agent::PERSON_ID
        .sync_scope(bob.clone(), || {
            b.lead
                .agents()
                .registry()
                .create("Homework", "stuck", None, "lead")
        })
        .unwrap()
        .id;
    assert_eq!(
        b.lead.agents().registry().get(&helper).unwrap().creator,
        Some(bob.clone())
    );
    let req = as_(&b.owner, "GET", "/settings/people")
        .body(Body::empty())
        .unwrap();
    let (_, _, page) = send(&b.app, req).await;
    assert!(
        page.contains(
            "Remove bob? They&#39;re signed out at once. Their chats are deleted; their helpers \
         move to the owner. Their files are kept for 5 days, then removed."
        ) || page.contains(
            "Remove bob? They're signed out at once. Their chats are deleted; their helpers \
         move to the owner. Their files are kept for 5 days, then removed."
        ),
        "{page}"
    );
    let req = as_(&b.owner, "POST", &format!("/ui/people/{bob}/remove"))
        .header("hx-request", "true")
        .body(Body::empty())
        .unwrap();
    assert_eq!(send(&b.app, req).await.0, StatusCode::OK);
    assert!(b.lead.agents().personal_of(&bob).is_none());
    assert!(b.lead.agents().registry().get(&mine).is_none());
    assert_eq!(
        b.lead.agents().registry().get(&helper).unwrap().creator,
        Some(ana)
    );
}
