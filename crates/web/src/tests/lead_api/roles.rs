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
    let req = as_(s, method, uri)
        .header("hx-request", "true")
        .body(Body::empty())
        .unwrap();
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
                assert!(
                    got != StatusCode::FORBIDDEN && got != StatusCode::UNAUTHORIZED,
                    "{who:?} {method} {uri}: {got}"
                );
            } else {
                assert_eq!(got, StatusCode::FORBIDDEN, "{who:?} {method} {uri}");
            }
        }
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
