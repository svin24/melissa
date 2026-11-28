//! Needs attention (owner, 2026-11-28): the page, the section bar's status item, Dismiss
//! (the owner's, past events only) and the sidebar's "Sign-in expired", through the router.

use std::collections::BTreeSet;

use crate::attention::{Item, Severity, When};

use super::*;

fn item(key: &str, severity: Severity, dismissable: bool, title: &str) -> Item {
    Item {
        key: key.into(),
        severity,
        title: title.into(),
        body: "Something plain.".into(),
        when: When::None,
        at: 0,
        action: Some(("Open Backups".into(), "/settings/backups".into())),
        dismissable,
    }
}

#[tokio::test]
async fn the_owner_sees_the_items_and_dismisses_what_already_happened() {
    let settings = Settings::detached();
    settings.attention().apply(
        100,
        vec![
            item("backup:failed:1", Severity::Broken, true, "Backup failed"),
            item("disk:low", Severity::Warn, false, "System disk almost full"),
        ],
        BTreeSet::new(),
    );
    let b = TestBox::with(settings, false, |_, _| Vec::new());
    let get = |s: &melissa_auth::NewSession, uri: &str| {
        send(&b.app, as_(s, "GET", uri).body(Body::empty()).unwrap())
    };

    let (status, _, page) = get(&b.owner, "/attention").await;
    assert_eq!(status, StatusCode::OK);
    assert!(page.contains("Backup failed") && page.contains("System disk almost full"));
    assert_eq!(page.matches("Dismiss: ").count(), 1, "only the past event");
    // The status item: red, two open.
    assert!(page.contains("data-status=\"broken\""), "{page}");
    assert!(page.contains("Needs attention: 2 problems"));
    assert!(page.contains("id=\"tab-status\" href=\"/attention\""));

    // An admin sees what the owner sees.
    let (status, _, admins) = get(&b.admin, "/attention").await;
    assert_eq!(status, StatusCode::OK);
    assert!(admins.contains("Backup failed") && admins.contains("Needs attention: 2 problems"));
    // A member can't open it (2026-11-28), and their chat shows no status item.
    let (status, _, theirs) = get(&b.member, "/attention").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(!theirs.contains("Backup failed"));
    let (_, _, chat) = get(&b.member, "/chat").await;
    assert!(
        !chat.contains("tab-status") && !chat.contains("Backup failed"),
        "{chat}"
    );
    let req = as_(&b.member, "POST", "/ui/attention/backup:failed:1/dismiss")
        .body(Body::empty())
        .unwrap();
    assert_eq!(send(&b.app, req).await.0, StatusCode::FORBIDDEN);

    // An ongoing problem can't be dismissed.
    let req = as_(&b.owner, "POST", "/ui/attention/disk:low/dismiss")
        .body(Body::empty())
        .unwrap();
    assert_eq!(send(&b.app, req).await.0, StatusCode::NOT_FOUND);
    // htmx: the row goes, the status item counts one less (honey now).
    let req = as_(&b.owner, "POST", "/ui/attention/backup:failed:1/dismiss")
        .header("hx-request", "true")
        .body(Body::empty())
        .unwrap();
    let (status, _, html) = send(&b.app, req).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        html.contains("hx-swap-oob") && html.contains("data-status=\"warn\""),
        "{html}"
    );
    let (_, _, page) = get(&b.owner, "/attention").await;
    assert!(!page.contains("Dismiss: "));
    assert!(page.contains("Resolved in the last 7 days (1)"));
}

#[tokio::test]
async fn an_empty_list_says_nothing_needs_you_and_approvals_link_to_their_chat() {
    let b = TestBox::new();
    let get = |uri: &str| {
        send(
            &b.app,
            as_(&b.owner, "GET", uri).body(Body::empty()).unwrap(),
        )
    };
    let (_, _, page) = get("/attention").await;
    assert!(page.contains("Nothing needs you"), "{page}");
    assert!(page.contains("data-status=\"fine\""));
    let _pending = b.lead.confirmations().request(
        b.lead.task_id(),
        "touch",
        &serde_json::json!({}),
        "because",
    );
    let (_, _, page) = get("/attention").await;
    assert!(page.contains("Waiting for your decision"), "{page}");
    assert!(page.contains("Asked just now in Melissa's chat"));
    assert!(page.contains("href=\"/chat\""));
    assert!(!page.contains("empty-state"));
}

#[tokio::test]
async fn a_signed_out_provider_turns_red_and_its_agents_say_so() {
    let fx = SettingsFixture::new("attention-signin");
    let settings = fx.settings(HostKind::Other, false);
    let (board, mcp, lead) = lead_parts(None, true);
    let ui = crate::ui::Ui::new(
        lead.clone(),
        crate::state::ClusterCache::new(mcp.clone(), Some(lead.clone())),
        settings.clone(),
    );
    // Never seen signed in: first-run setup's business, no alert.
    ui.check_attention().await;
    assert!(settings.attention().open_items().is_empty());
    assert!(settings.attention().signed_out().is_empty());
    // Signed in once (an earlier check), gone now: needs signing in again.
    settings
        .attention()
        .remember_signed_in(["stuck".to_string()]);
    ui.check_attention().await;
    let open = settings.attention().open_items();
    let signin = open
        .iter()
        .find(|i| i.key == "signin:stuck")
        .unwrap_or_else(|| panic!("{open:?}"));
    assert_eq!(signin.severity, Severity::Broken);
    // Melissa's first provider has no sign-in; she answers on the next one meanwhile.
    assert_eq!(signin.body, "Melissa uses another provider until then.");
    assert_eq!(
        signin.action,
        Some(("Reconnect".into(), "/settings/providers?p=claude".into()))
    );
    let (auth, session) = crate::auth::testing::owner();
    let app = crate::auth::testing::signed_in(
        router_with_settings(board, mcp, lead, settings, auth),
        &session,
    );
    let (_, _, page) = send(&app, get("/chat")).await;
    assert!(page.contains("Sign-in expired"), "{page}");
    assert!(page.contains("data-status=\"broken\""));
}
