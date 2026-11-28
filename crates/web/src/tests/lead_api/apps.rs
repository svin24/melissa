//! The Apps list by person (2026-11-22): the owner sees every app and can show one person's;
//! a member sees only their own, in the list, its JSON and every app route. Checked on the
//! server with real sessions through the sign-in gate.

use melissa_auth::NewSession;

use super::*;

/// A box with an owner (`ana`) and a member (`bob`), and three apps: Jellyfin installed for
/// the owner, Minecraft for the member, Forgejo from before anyone was recorded.
fn box3() -> TestBox {
    box3_with(Vec::new())
}

/// [`box3`] with more tools.
fn box3_with(extra: Vec<Arc<dyn Tool>>) -> TestBox {
    let settings = Settings::detached();
    let opens = settings.app_people().clone();
    TestBox::with(settings, false, move |owner, member| {
        // Who can open each (2026-11-28): each person's own; Forgejo nobody's but the owner's
        // and admins'. (An app without a setting would be everyone's.)
        use melissa_settings::app_people::WhoOpens;
        for (app, who) in [
            ("jellyfin", Some(&owner.view.person.id)),
            ("minecraft", Some(&member.view.person.id)),
            ("forgejo", None),
        ] {
            let who = match who {
                Some(p) => WhoOpens::Only { person: p.clone() },
                None => WhoOpens::Chosen { people: Vec::new() },
            };
            opens.set(app, who).unwrap();
        }
        let list = serde_json::json!({"apps": [
            {"app": "jellyfin", "phase": "ready", "kind": "media", "port": 30001,
             "url": "http://203.0.113.10:30001", "installed_for": owner.view.person.id},
            {"app": "minecraft", "phase": "ready", "kind": "games",
             "ports": [{"name": "game", "port": 30002, "protocol": "tcp", "web": false}],
             "installed_for": member.view.person.id},
            {"app": "forgejo", "phase": "stopped", "kind": "developer"},
        ]});
        let nodes = serde_json::json!({"nodes": [{"name": "device-1", "ready": true}]});
        [
            Arc::new(Fixed("list_apps", list)) as Arc<dyn Tool>,
            Arc::new(Fixed("cluster_health", nodes)),
        ]
        .into_iter()
        .chain(extra)
        .collect()
    })
}

/// An htmx request as `s`.
fn req(s: &NewSession, method: &str, uri: &str) -> axum::http::Request<Body> {
    as_(s, method, uri)
        .header("hx-request", "true")
        .body(Body::empty())
        .unwrap()
}

async fn page(app: &Router, s: &NewSession, uri: &str) -> (StatusCode, String) {
    let (status, _, body) = send(app, req(s, "GET", uri)).await;
    (status, body)
}

async fn api(app: &Router, s: &NewSession, uri: &str) -> (StatusCode, Value) {
    let (status, _, body) = send(app, req(s, "GET", uri)).await;
    (status, serde_json::from_str(&body).unwrap_or(Value::Null))
}

fn names(v: &Value) -> Vec<String> {
    v["apps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["app"].as_str().unwrap().to_string())
        .collect()
}

#[tokio::test]
async fn the_owner_sees_every_app_with_whose_it_is_and_a_filter() {
    let b = box3();
    let (status, body) = page(&b.app, &b.owner, "/cluster").await;
    assert_eq!(status, StatusCode::OK);
    for app in ["Jellyfin", "Minecraft", "Forgejo"] {
        assert!(
            body.contains(&format!("<span class=\"app-row-name\">{app}</span>")),
            "{app}"
        );
    }
    // Grouped by kind, in order.
    let at = |s: &str| body.find(s).unwrap_or_else(|| panic!("no {s}"));
    assert!(at(">Games<") < at(">Media<") && at(">Media<") < at(">Developer<"));
    // Whose each is: a member's name, the owner's own, nobody known.
    assert!(body.contains("Installed by </span>bob"));
    assert!(body.contains("Installed by </span>ana"));
    assert!(body.contains("Installed by </span>Unknown"));
    // The filter: Everyone (current), Me, bob, Unknown; labelled, swapping the list in place.
    assert!(body.contains("<nav class=\"show-filter\" aria-labelledby=\"apps-show-label\">"));
    assert!(body.contains("id=\"apps-by-everyone\" href=\"/cluster?by=everyone\""));
    assert!(body.contains("hx-get=\"/ui/cluster/apps?by=me\""));
    let bob = &b.member.view.person.id;
    assert!(body.contains(&format!("hx-get=\"/ui/cluster/apps?by={bob}\"")));
    assert!(body.contains("hx-get=\"/ui/cluster/apps?by=unknown\""));
    assert!(body.contains(
        "hx-target=\"#cluster-apps\" hx-swap=\"outerHTML\" aria-current=\"true\">Everyone"
    ));
    assert!(body.contains("3 apps"));

    // One person's apps, in the fragment the filter swaps in.
    let (_, frag) = page(&b.app, &b.owner, &format!("/ui/cluster/apps?by={bob}")).await;
    assert!(frag.starts_with("<div id=\"cluster-apps\""));
    assert!(frag.contains("Minecraft") && !frag.contains("Jellyfin") && !frag.contains("Forgejo"));
    assert!(frag.contains(&format!(
        "hx-get=\"/ui/cluster/apps?by={bob}\" hx-trigger=\"every"
    )));
    assert!(frag.contains("1 app<"));
    let (_, frag) = page(&b.app, &b.owner, "/ui/cluster/apps?by=unknown").await;
    assert!(frag.contains("Forgejo") && !frag.contains("Minecraft"));
    let (_, frag) = page(&b.app, &b.owner, "/cluster?by=me").await;
    assert!(frag.contains("Jellyfin") && !frag.contains("Minecraft"));

    // The JSON says the same.
    let (status, v) = api(&b.app, &b.owner, "/api/apps").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["k3s"], "ready");
    assert_eq!(names(&v), ["jellyfin", "minecraft", "forgejo"]);
    let mc = &v["apps"][1];
    assert_eq!(mc["installed_for"]["name"], "bob");
    assert_eq!(mc["kind"], "games");
    assert!(v["apps"][2]["installed_for"].is_null());
    let (_, v) = api(&b.app, &b.owner, &format!("/api/apps?by={bob}")).await;
    assert_eq!(names(&v), ["minecraft"]);

    // Every app's details are the owner's to open, force delete included.
    for app in ["jellyfin", "minecraft", "forgejo"] {
        let (status, body) = page(&b.app, &b.owner, &format!("/cluster/apps/{app}")).await;
        assert_eq!(status, StatusCode::OK, "{app}");
        assert!(body.contains("Force delete"), "{app}");
    }
}

#[tokio::test]
async fn a_member_sees_and_reaches_only_their_own_apps() {
    let b = box3();
    let (status, body) = page(&b.app, &b.member, "/cluster").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("Minecraft"));
    assert!(
        !body.contains("Jellyfin") && !body.contains("Forgejo"),
        "{body}"
    );
    // No filter and no names: they are all theirs.
    assert!(body.contains("Your apps"));
    assert!(!body.contains("show-filter") && !body.contains("Installed by"));
    assert!(body.contains("1 app<"));
    // Asking for someone else's changes nothing.
    let owner = &b.owner.view.person.id;
    for uri in [
        "/cluster?by=everyone".to_string(),
        format!("/ui/cluster/apps?by={owner}"),
        "/ui/cluster/apps?by=unknown".to_string(),
    ] {
        let (_, body) = page(&b.app, &b.member, &uri).await;
        assert!(body.contains("Minecraft"), "{uri}");
        assert!(
            !body.contains("Jellyfin") && !body.contains("Forgejo"),
            "{uri}"
        );
    }
    let (status, v) = api(&b.app, &b.member, "/api/apps?by=everyone").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(names(&v), ["minecraft"]);

    // Their own app's details, without force delete (the owner's).
    let (status, body) = page(&b.app, &b.member, "/cluster/apps/minecraft").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("<h2>Minecraft</h2>"));
    assert!(!body.contains("Force delete"));
    let (status, _) = page(&b.app, &b.member, "/ui/apps/minecraft/logs").await;
    assert_eq!(status, StatusCode::OK);

    // Apps "Who can open it" doesn't give them are refused at the gate.
    for app in ["jellyfin", "forgejo"] {
        for uri in [
            format!("/cluster/apps/{app}"),
            format!("/ui/apps/{app}"),
            format!("/ui/apps/{app}/logs"),
            format!("/api/apps/{app}"),
            format!("/api/apps/{app}/logs"),
        ] {
            let (status, _) = page(&b.app, &b.member, &uri).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{uri}");
        }
    }
    // Changing an app is the owner's and admins' (2026-11-28), even their own: stop, start,
    // its icon, its network, force delete.
    for app in ["minecraft", "jellyfin"] {
        for uri in [
            format!("/ui/apps/{app}/stop"),
            format!("/ui/apps/{app}/start"),
            format!("/ui/apps/{app}/icon"),
            format!("/ui/apps/{app}/network/internet"),
            format!("/ui/apps/{app}/force-delete"),
        ] {
            let (status, _, _) = send(&b.app, req(&b.member, "POST", &uri)).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{uri}");
        }
    }
}

/// Melissa's chat stream for `s` (a member's: their own chat's), from where its page ends.
async fn stream_as(b: &TestBox, s: &NewSession) -> Body {
    let uri = if s.view.person.manages() {
        let (since, epoch) = (b.lead.events().last_seq(), b.lead.events().epoch());
        format!("/ui/stream?since={since}&epoch={epoch}")
    } else {
        let mine = b.lead.agents().personal_chat(&s.view.person.id).unwrap().id;
        let log = b.lead.agents().events_of(&mine).unwrap();
        format!(
            "/ui/agents/{mine}/stream?since={}&epoch={}",
            log.last_seq(),
            log.epoch()
        )
    };
    let res = b.app.clone().oneshot(req(s, "GET", &uri)).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    res.into_body()
}

/// SSE frames from `body` until one matches `found` (each within 5 s), joined.
async fn frames_until(body: &mut Body, found: impl Fn(&str) -> bool) -> String {
    let mut all = String::new();
    while !found(&all) {
        let frame = tokio::time::timeout(Duration::from_secs(5), body.frame())
            .await
            .expect("an SSE frame within 5 s")
            .expect("stream still open")
            .unwrap();
        all.push_str(std::str::from_utf8(&frame.into_data().unwrap()).unwrap());
    }
    all
}

/// The live details panel (merge of the Apps list with live settings, 2026-11-22): the chat's
/// stream runs outside the request's sign-in scope, yet a member's updates still hold only
/// their own apps. A device rename reaches both open panels and headers without a reload.
#[tokio::test]
async fn live_details_updates_keep_each_persons_apps() {
    let b = box3();
    let mut owner = stream_as(&b, &b.owner).await;
    let mut member = stream_as(&b, &b.member).await;

    let mut rename = req(&b.owner, "POST", "/ui/settings/device-name");
    *rename.body_mut() = Body::from("name=Den+box");
    let (status, _, _) = send(&b.app, rename).await;
    assert_eq!(status, StatusCode::OK);

    let services = |f: &str| {
        f.find("innerHTML:#details-apps")
            .is_some_and(|i| f[i..].contains("Den box"))
    };
    let frames = frames_until(&mut owner, services).await;
    assert!(
        frames.contains("Jellyfin") && frames.contains("Minecraft") && frames.contains("Forgejo"),
        "{frames}"
    );
    // A member's own chat (2026-11-28): the apps it looks after (none yet), nobody else's.
    let frames = frames_until(&mut member, services).await;
    assert!(
        !frames.contains("Jellyfin") && !frames.contains("Forgejo"),
        "{frames}"
    );

    // Melissa hands both people's apps to a helper: the panel's recent activity names them
    // (a member never sees Melissa's chat).
    let ada = b
        .lead
        .agents()
        .registry()
        .create("Ada", "stuck", None, "the user")
        .unwrap()
        .id;
    for app in ["jellyfin", "minecraft"] {
        b.lead.events().push(LeadEvent::WorkspaceReassigned {
            workspace: app.into(),
            from: None,
            to: ada.clone(),
            by: "lead".into(),
        });
    }
    let activity = |f: &str| -> Option<String> {
        let i = f.rfind("innerHTML:#details-activity")?;
        let rest = &f[i..];
        Some(rest[..rest.find("</ul>").unwrap_or(rest.len())].to_string())
    };
    let done = |f: &str| activity(f).is_some_and(|a| a.contains("Ada looks after Minecraft now"));
    let frames = frames_until(&mut owner, done).await;
    assert!(
        activity(&frames)
            .unwrap()
            .contains("Ada looks after Jellyfin now"),
        "{frames}"
    );
}

/// `set_app_network` as a recorder: each call's arguments.
struct RecordNetwork(Arc<std::sync::Mutex<Vec<Value>>>);
impl Tool for RecordNetwork {
    fn spec(&self) -> melissa_agent::tools::ToolSpec {
        melissa_agent::tools::ToolSpec {
            name: "set_app_network",
            description: "test",
            labels: melissa_agent::tools::Labels::READ_ONLY,
            params: serde_json::json!({"type": "object"}),
        }
    }
    fn call<'a>(
        &'a self,
        args: Value,
    ) -> BoxFuture<'a, Result<Value, melissa_agent::tools::ToolError>> {
        self.0.lock().unwrap().push(args);
        Box::pin(async { Ok(serde_json::json!({"changed": true})) })
    }
}

/// The Network card (owner design N1, 2026-11-24): the owner gets switches, Add link and
/// remove; a member sees the same facts read-only and can't post. Each owner action sends
/// `set_app_network` the one change it names.
#[tokio::test]
async fn the_network_card_is_the_owners_to_change_and_a_members_to_read() {
    let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    let view = serde_json::json!({
        "app": "minecraft", "internet": true, "lan": false,
        "links": [{"app": "postgres", "port": "db", "active": true, "problem": null,
                   "ports": [{"name": "db", "port": 5432, "protocol": "tcp"}]}],
        "incoming": [],
        "link_options": [{"app": "ollama", "ports": [{"name": "api", "port": 11434, "protocol": "tcp"}]}],
    });
    let b = box3_with(vec![
        Arc::new(Fixed("app_network", view)) as Arc<dyn Tool>,
        Arc::new(RecordNetwork(calls.clone())),
    ]);

    let (_, body) = page(&b.app, &b.owner, "/cluster/apps/minecraft").await;
    assert!(body.contains("id=\"app-network\""), "{body}");
    assert!(body.contains("action=\"/ui/apps/minecraft/network/internet\""));
    assert!(body.contains("action=\"/ui/apps/minecraft/network/lan\""));
    assert!(body.contains(">Add link<") && body.contains("Remove link to Postgres"));
    assert!(
        body.contains("db · 5432") && body.contains("DNS and Minecraft's web ports always work.")
    );

    let (status, body) = page(&b.app, &b.member, "/cluster/apps/minecraft").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("id=\"app-network\"") && body.contains("db · 5432"));
    assert!(body.contains("<span class=\"net-value\">On</span>"));
    for owner_only in ["/network/internet", "Add link", "Remove link", "net-add"] {
        assert!(!body.contains(owner_only), "{owner_only}");
    }

    let post = |s: &NewSession, uri: &str, form: &str| {
        let mut req = req(s, "POST", uri);
        *req.body_mut() = Body::from(form.to_string());
        req
    };
    let base = "/ui/apps/minecraft/network";
    let (status, _, _) = send(
        &b.app,
        post(&b.member, &format!("{base}/internet"), "enabled=on"),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(calls.lock().unwrap().is_empty());

    for (path, form) in [
        ("/lan", "enabled=on"),
        ("/internet", ""),
        ("/links", "app=ollama&port=ollama%2Fapi"),
        ("/links/remove", "app=postgres&port=db"),
    ] {
        let (status, _, body) = send(&b.app, post(&b.owner, &format!("{base}{path}"), form)).await;
        assert_eq!(status, StatusCode::OK, "{path}: {body}");
        assert!(
            body.starts_with("<section class=\"app-card net-card\" id=\"app-network\""),
            "{path}"
        );
    }
    assert_eq!(
        *calls.lock().unwrap(),
        [
            serde_json::json!({"app": "minecraft", "lan": true}),
            serde_json::json!({"app": "minecraft", "internet": false}),
            serde_json::json!({"app": "minecraft", "add_links": [{"app": "ollama", "port": "api"}]}),
            serde_json::json!({"app": "minecraft", "remove_links": [{"app": "postgres", "port": "db"}]}),
        ]
    );
}
