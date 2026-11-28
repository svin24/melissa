//! Settings → Backups (owner design "Draft — Backups", 2026-11-28): the owner only; every
//! action is a fixed-name request file for root's backup unit or the host helper, and only
//! for values the page listed.

use melissa_auth::NewSession;
use serde_json::{json, Value};

use super::*;

const DATA: &str = "44444444-4444-4444-8444-444444444444";
const STICK: &str = "BBBB-0002";
const SYSTEM: &str = "22222222-2222-4222-8222-222222222222";

struct Box_ {
    app: Router,
    owner: NewSession,
    member: NewSession,
    fx: SettingsFixture,
}

impl Box_ {
    fn path(&self, p: &str) -> std::path::PathBuf {
        self.fx.dir.join(p)
    }

    fn requests(&self) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(self.path("backup-request"))
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }

    fn host_requests(&self) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(self.path("update-request"))
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }

    fn clear(&self) {
        for d in ["backup-request", "update-request"] {
            for e in std::fs::read_dir(self.path(d)).unwrap().flatten() {
                std::fs::remove_file(e.path()).unwrap();
            }
        }
    }

    /// drives.json: the hoststatus fixture, shared, `backup` the chosen drive (connected or not).
    fn drives(&self, backup: Option<(&str, bool)>) {
        let mut d: Value = serde_json::from_str(include_str!(
            "../../../../hoststatus/testdata/drives-format1.json"
        ))
        .unwrap();
        d["drives_shared"] = json!(true);
        d["updated"] = json!(melissa_backup::now() as u64);
        if let Some((id, connected)) = backup {
            for x in d["drives"].as_array_mut().unwrap() {
                if x["id"] == id {
                    x["backup"] = json!(true);
                    x["connected"] = json!(connected);
                    x["container_path"] = json!(format!("/run/melissa-backup/{id}"));
                }
            }
        }
        std::fs::write(self.path("update/drives.json"), d.to_string()).unwrap();
    }

    /// snapshots.json as root writes it: `runs` as given.
    fn listed(&self, runs: Value) {
        // The repository of [`ready`].
        let s = json!({"format": 1, "updated": 2_000, "repo_id": "r1", "runs": runs});
        std::fs::write(self.path("backup-status/snapshots.json"), s.to_string()).unwrap();
    }

    /// The list for [`backed_up`]: the run at 1000 (photos only when it worked) and an older
    /// one at 500 that holds photos.
    fn listed_backed_up(&self, ok_app: bool) {
        let mut apps = vec![json!({"name": "notes", "bytes": 5})];
        if ok_app {
            apps.push(json!({"name": "photos", "bytes": 7}));
        }
        self.listed(json!([
            {"time": 1_000, "melissa_version": "0.1.0", "complete": ok_app, "state": true,
             "apps": apps, "bytes": 10_000_012},
            {"time": 500, "melissa_version": "0.1.0", "complete": true, "state": true,
             "apps": [{"name": "notes", "bytes": 4}, {"name": "photos", "bytes": 6}],
             "bytes": 9_000_000},
        ]));
    }

    fn status(&self, s: Value) {
        let mut s = s;
        s["version"] = json!(1);
        std::fs::write(self.path("backup-status/status.json"), s.to_string()).unwrap();
    }
}

fn backups_box(name: &str) -> Box_ {
    backups_box_with(name, crate::Reinstalls::default())
}

fn backups_box_with(name: &str, reinstalls: crate::Reinstalls) -> Box_ {
    let mut fx = SettingsFixture::new(name);
    fx.backups = true;
    fx.reinstalls = reinstalls;
    for d in [
        "backup-request",
        "backup-status",
        "update",
        "update-request",
    ] {
        std::fs::create_dir_all(fx.dir.join(d)).unwrap();
    }
    let t = TestBox::with(fx.settings(HostKind::Container, false), false, |_, _| {
        Vec::new()
    });
    Box_ {
        app: t.app,
        owner: t.owner,
        member: t.member,
        fx,
    }
}

fn get(s: &NewSession, uri: &str) -> axum::http::Request<Body> {
    as_(s, "GET", uri).body(Body::empty()).unwrap()
}

/// A form post as htmx sends it.
fn post(s: &NewSession, uri: &str, body: &str) -> axum::http::Request<Body> {
    as_(s, "POST", uri)
        .header("hx-request", "true")
        .body(Body::from(body.to_string()))
        .unwrap()
}

fn ready() -> Value {
    json!({
        "target": format!("/run/melissa-backup/{DATA}"),
        "encrypted": true,
        "ready": true,
        "repo_id": "r1",
        "schedule": {"every": "weekly", "day": "sun", "hour": 3},
        "retention": {"daily": 0, "weekly": 4, "monthly": 6},
        "recovery_key_pending": false,
    })
}

fn backed_up(ok_app: bool) -> Value {
    let mut s = ready();
    s["last_ok"] = json!(1_000);
    s["last_backup"] = json!({
        "trigger": "scheduled", "started": 1_000, "finished": 1_200, "ok": ok_app,
        "error": null,
        "items": [
            {"item": "item:state", "ok": true, "snapshots": ["s1"], "bytes_added": 10_000_000},
            {"item": "app:notes", "ok": true, "mode": "dump", "snapshots": ["s2"], "bytes_added": 5},
            {"item": "app:photos", "ok": ok_app, "mode": "stop",
             "snapshots": if ok_app { json!(["s3"]) } else { json!([]) },
             "message": "pod not ready"},
        ],
    });
    s
}

#[tokio::test]
async fn members_never_see_or_reach_it() {
    let b = backups_box("backups-member");
    b.drives(Some((DATA, true)));
    b.status(backed_up(true));
    for uri in [
        "/settings/backups",
        "/ui/settings/backups",
        "/ui/settings/backups/recovery-key",
    ] {
        let (status, _, _) = send(&b.app, get(&b.member, uri)).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{uri}");
    }
    for (uri, body) in [
        ("/ui/settings/backups/drive", format!("drive={DATA}")),
        ("/ui/settings/backups/run", String::new()),
        (
            "/ui/settings/backups/restore",
            "app=notes&confirm=RESTORE".into(),
        ),
        ("/ui/settings/backups/scan", String::new()),
    ] {
        let (status, _, _) = send(&b.app, post(&b.member, uri, &body)).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{uri}");
    }
    assert!(b.requests().is_empty() && b.host_requests().is_empty());
    // Not in a member's Settings list either.
    let (_, _, page) = send(&b.app, get(&b.member, "/settings")).await;
    assert!(!page.contains("href=\"/settings/backups\""));
}

#[tokio::test]
async fn setup_goes_drive_then_encryption_then_schedule() {
    let b = backups_box("backups-setup");
    // No drive list yet: said, not faked.
    let (status, _, page) = send(&b.app, get(&b.owner, "/settings/backups")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        page.contains("doesn&#39;t list its drives") || page.contains("doesn't list its drives"),
        "{page}"
    );

    // Step 1: every drive listed; the unusable ones disabled with the reason.
    b.drives(None);
    let (_, _, page) = send(&b.app, get(&b.owner, "/settings/backups")).await;
    assert!(
        page.contains("href=\"/settings/backups\""),
        "listed in Settings"
    );
    assert!(page.contains("Choose a drive for backups"));
    assert!(page.contains(&format!("value=\"{DATA}\"")));
    assert!(page.contains("Melissa runs on this disk"));
    assert!(page.contains("The host already uses this disk (at /srv/data)"));
    assert!(page.contains("same id"));
    assert!(page.contains("Connected"));
    // A system disk, an unusable one, a made-up or bad id never become a request.
    for id in [
        SYSTEM,
        STICK,
        "nope",
        "../../etc",
        "55555555-5555-4555-8555-555555555555",
    ] {
        let (status, _, region) = send(
            &b.app,
            post(
                &b.owner,
                "/ui/settings/backups/drive",
                &format!("drive={id}"),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{id}");
        assert!(
            region.contains("Choose one of the drives that can be used."),
            "{id}"
        );
    }
    assert!(b.host_requests().is_empty());
    // A usable one: the host helper's fixed-name request.
    let (_, _, region) = send(
        &b.app,
        post(
            &b.owner,
            "/ui/settings/backups/drive",
            &format!("drive={DATA}"),
        ),
    )
    .await;
    assert_eq!(b.host_requests(), vec![format!("backup-drive-use-{DATA}")]);
    assert!(region.contains("Getting Data ready"), "{region}");
    assert!(
        region.contains("hx-trigger=\"every 3s\"") || region.contains("every 3s"),
        "polls"
    );
    assert!(b.fx.audit().contains("backup drive requested"));
    b.clear();

    // Step 2: the helper made it the backup drive. Encryption on by default.
    b.drives(Some((DATA, true)));
    let (_, _, page) = send(&b.app, get(&b.owner, "/settings/backups")).await;
    assert!(page.contains("Encrypt backups") && page.contains("name=\"encrypt\" value=\"on\""));
    // Off: the warning, also about app passwords.
    let (_, _, region) = send(
        &b.app,
        post(&b.owner, "/ui/settings/backups/encryption", ""),
    )
    .await;
    assert!(
        region.contains("App passwords are left out of the backup"),
        "{region}"
    );
    assert!(region.contains("name=\"encrypt\" value=\"off\""));
    // Continue: root's config (this drive, encrypted) and init.
    let (_, _, region) = send(
        &b.app,
        post(&b.owner, "/ui/settings/backups/setup", "encrypt=on"),
    )
    .await;
    assert_eq!(b.requests(), vec!["config.json".to_string(), "init".into()]);
    let config: Value = serde_json::from_str(
        &std::fs::read_to_string(b.path("backup-request/config.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        config["target"],
        json!(format!("/run/melissa-backup/{DATA}"))
    );
    assert_eq!(config["encrypted"], json!(true));
    assert!(region.contains("Setting up Data"), "{region}");
    b.clear();

    // Root made the key: masked in the page (never in its first HTML), shown, copied or
    // downloaded by a POST that needs the password again; never cached; Continue needs the
    // tick.
    let key = melissa_backup::key::RecoveryKey::generate().unwrap();
    melissa_backup::status::offer_key(&b.path("backup-status"), &key).unwrap();
    let mut s = ready();
    s["recovery_key_pending"] = json!(true);
    b.status(s);
    let (_, h, page) = send(&b.app, get(&b.owner, "/settings/backups")).await;
    assert!(!page.contains(key.expose()), "masked until Show");
    assert!(page.contains("hx-post=\"/ui/settings/backups/recovery-key/reveal\""));
    assert!(page.contains("data-reload-on-back"));
    assert_eq!(h.get(header::CACHE_CONTROL).unwrap(), "no-store");
    assert!(page.contains("I saved the recovery key") && page.contains("required"));
    assert!(crate::auth::sensitive(
        &axum::http::Method::POST,
        "/ui/settings/backups/recovery-key/reveal"
    ));
    assert!(crate::auth::sensitive(
        &axum::http::Method::POST,
        "/ui/settings/backups/recovery-key"
    ));
    let (status, h, shown) = send(
        &b.app,
        post(&b.owner, "/ui/settings/backups/recovery-key/reveal", ""),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(h.get(header::CACHE_CONTROL).unwrap(), "no-store");
    assert!(shown.contains(key.expose()));
    // Not from another site.
    let mut cross = as_(&b.owner, "POST", "/ui/settings/backups/recovery-key/reveal")
        .body(Body::empty())
        .unwrap();
    cross.headers_mut().insert(
        "sec-fetch-site",
        axum::http::HeaderValue::from_static("cross-site"),
    );
    let (status, _, body) = send(&b.app, cross).await;
    assert_ne!(status, StatusCode::OK);
    assert!(!body.contains(key.expose()));
    // A GET reads nothing.
    let (status, _, body) = send(&b.app, get(&b.owner, "/ui/settings/backups/recovery-key")).await;
    assert_ne!(status, StatusCode::OK);
    assert!(!body.contains(key.expose()));
    let (status, h, text) = send(
        &b.app,
        post(&b.owner, "/ui/settings/backups/recovery-key", ""),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(h.get(header::CACHE_CONTROL).unwrap(), "no-store");
    assert!(h
        .get(header::CONTENT_DISPOSITION)
        .unwrap()
        .to_str()
        .unwrap()
        .starts_with("attachment"));
    assert!(text.contains(key.expose()));
    let (_, _, region) = send(&b.app, post(&b.owner, "/ui/settings/backups/key-saved", "")).await;
    assert!(region.contains("Tick"), "{region}");
    assert!(b.requests().is_empty());
    send(
        &b.app,
        post(&b.owner, "/ui/settings/backups/key-saved", "saved=on"),
    )
    .await;
    assert_eq!(b.requests(), vec!["ack-key".to_string()]);
    // Confirmed: refused at once, although root hasn't removed the file yet.
    for uri in [
        "/ui/settings/backups/recovery-key",
        "/ui/settings/backups/recovery-key/reveal",
    ] {
        let (status, _, body) = send(&b.app, post(&b.owner, uri, "")).await;
        assert_eq!(status, StatusCode::GONE, "{uri}");
        assert!(!body.contains(key.expose()));
    }
    b.clear();
    std::fs::remove_file(b.path("backup-status/recovery-key.txt")).unwrap();
    let (status, _, _) = send(
        &b.app,
        post(&b.owner, "/ui/settings/backups/recovery-key", ""),
    )
    .await;
    assert_eq!(status, StatusCode::GONE, "gone once confirmed");

    // Step 3: weekly on Sunday at 03:00 by default, keep 4 weekly and 6 monthly.
    b.status(ready());
    b.listed(json!([]));
    let (_, _, page) = send(&b.app, get(&b.owner, "/settings/backups")).await;
    assert!(page.contains("When to back up") && page.contains("Turn on backups"));
    assert!(page.contains("4 weekly and 6 monthly"), "{page}");
    // Only listed values.
    for body in [
        "day=sun&hour=25&recent=4&monthly=6",
        "day=someday&hour=03&recent=4&monthly=6",
        "day=sun&hour=03&recent=400&monthly=6",
    ] {
        let (_, _, region) = send(&b.app, post(&b.owner, "/ui/settings/backups/start", body)).await;
        assert!(region.contains("Pick from the lists."), "{body}");
    }
    assert!(b.requests().is_empty());
    send(
        &b.app,
        post(
            &b.owner,
            "/ui/settings/backups/start",
            "day=daily&hour=02&recent=7&monthly=3",
        ),
    )
    .await;
    assert_eq!(b.requests(), vec!["config.json".to_string(), "run".into()]);
    let config: Value = serde_json::from_str(
        &std::fs::read_to_string(b.path("backup-request/config.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(config["schedule"], json!({"every": "daily", "hour": 2}));
    assert_eq!(
        config["retention"],
        json!({"daily": 7, "weekly": 0, "monthly": 3})
    );
}

#[tokio::test]
async fn help_links_to_this_page_and_never_copies_the_drive() {
    // The backups' status as the server gives Needs attention and Help (`backup::attention_facts`
    // reads it from root's status file; here: set up, the drive away).
    let mut fx = SettingsFixture::new("backups-help");
    fx.backups = true;
    fx.attention = crate::Attention::in_memory(crate::Sources {
        backup: Some(std::sync::Arc::new(|| {
            Some(crate::BackupFacts {
                configured: true,
                last_ok: Some(1_000),
                waiting_for_drive: true,
                ..Default::default()
            })
        })),
        disk: None,
    });
    for d in [
        "backup-request",
        "backup-status",
        "update",
        "update-request",
    ] {
        std::fs::create_dir_all(fx.dir.join(d)).unwrap();
    }
    let t = TestBox::with(fx.settings(HostKind::Container, false), false, |_, _| {
        Vec::new()
    });
    let b = Box_ {
        app: t.app,
        owner: t.owner,
        member: t.member,
        fx,
    };
    b.drives(Some((DATA, false)));
    b.status(backed_up(true));
    let (_, _, page) = send(&b.app, get(&b.owner, "/settings/help")).await;
    let topic = &page[page.find("id=\"help-backup\"").expect("the backup topic")..];
    let topic = &topic[..topic.find("id=\"help-update\"").unwrap_or(topic.len())];
    assert!(topic.contains("href=\"/settings/backups\""), "{topic}");
    assert!(topic.contains("Open Backups"), "{topic}");
    // The link opens the page.
    let (status, _, backups) = send(&b.app, get(&b.owner, "/settings/backups")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(backups.contains("Drive not connected"), "{backups}");
    // The diagnostics say "the backup drive", whatever its label.
    let diag = &page[page.find("id=\"help-diagnostics-text\"").unwrap()..];
    let diag = &diag[..diag.find("</pre>").unwrap()];
    assert!(
        diag.contains("the backup drive isn\u{2019}t connected"),
        "{diag}"
    );
}

#[tokio::test]
async fn the_status_names_a_failed_app_and_a_missing_drive() {
    let b = backups_box("backups-status");
    b.drives(Some((DATA, true)));
    b.status(backed_up(false));
    b.listed_backed_up(false);
    let (_, _, page) = send(&b.app, get(&b.owner, "/settings/backups")).await;
    assert!(page.contains("photos"), "{page}");
    assert!(page.contains("Back up now"));
    assert!(page.contains("Database dump"));
    // Back up now: one request; asking twice changes nothing.
    send(&b.app, post(&b.owner, "/ui/settings/backups/run", "")).await;
    let (_, _, region) = send(&b.app, post(&b.owner, "/ui/settings/backups/run", "")).await;
    assert_eq!(b.requests(), vec!["run".to_string()]);
    assert!(region.contains("Backing up"), "{region}");
    b.clear();

    // The drive is away: said, and Back up now isn't offered as pressable.
    b.drives(Some((DATA, false)));
    let (_, _, page) = send(&b.app, get(&b.owner, "/settings/backups")).await;
    assert!(page.contains("Drive not connected"), "{page}");
    send(&b.app, post(&b.owner, "/ui/settings/backups/run", "")).await;
    assert!(b.requests().is_empty());
}

#[tokio::test]
async fn restoring_an_app_takes_the_word_and_a_listed_app() {
    let b = backups_box("backups-restore");
    b.drives(Some((DATA, true)));
    b.status(backed_up(false));
    // Before root's list is there: asked for, and the last run's apps are offered.
    let (_, _, page) = send(&b.app, get(&b.owner, "/settings/backups")).await;
    assert_eq!(b.requests(), vec!["list".to_string()]);
    assert!(page.contains("Restore an app") && page.contains("Type <strong>RESTORE</strong>"));
    b.clear();
    b.listed_backed_up(false);
    let (_, _, page) = send(&b.app, get(&b.owner, "/settings/backups")).await;
    assert!(
        b.requests().is_empty(),
        "the list is there: not asked again"
    );
    assert!(page.contains("7 days"), "the safety copy is said");
    assert!(page.contains("Restore everything") && !page.contains("later version"));
    assert!(
        page.contains(r#"value="500""#),
        "an older backup can be chosen: {page}"
    );
    let snapshot = "a string from snapshots, not a time";
    for (body, why) in [
        (
            "app=notes&at=latest&confirm=restore",
            "Type RESTORE to confirm.",
        ),
        ("app=notes&confirm=", "Type RESTORE to confirm."),
        // Not in that backup, not an app, a path.
        ("app=mail&at=latest&confirm=RESTORE", "doesn"),
        ("app=mail&at=500&confirm=RESTORE", "doesn"),
        ("app=..%2Fetc&at=latest&confirm=RESTORE", "doesn"),
        // A time root didn't list, or not a time at all.
        (
            "app=notes&at=999&confirm=RESTORE",
            "Choose a backup from the list.",
        ),
        (
            "app=notes&at=-500&confirm=RESTORE",
            "Choose a backup from the list.",
        ),
        (
            "app=notes&at=500%2F..&confirm=RESTORE",
            "Choose a backup from the list.",
        ),
    ] {
        let (status, _, region) =
            send(&b.app, post(&b.owner, "/ui/settings/backups/restore", body)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(region.contains(why), "{body}: {region}");
        assert!(!region.contains(snapshot));
    }
    assert!(b.requests().is_empty());
    // photos from the older backup that holds it.
    let (_, _, region) = send(
        &b.app,
        post(
            &b.owner,
            "/ui/settings/backups/restore",
            "app=photos&at=500&confirm=RESTORE",
        ),
    )
    .await;
    assert_eq!(b.requests(), vec!["restore-photos@500".to_string()]);
    assert!(region.contains("Restoring photos"), "{region}");
    // "Latest" is sent as the run root's rule means: the newest that holds the app (photos
    // failed in the run at 1000, so 500).
    for (body, want) in [
        ("app=photos&at=latest&confirm=RESTORE", "restore-photos@500"),
        ("app=notes&at=latest&confirm=RESTORE", "restore-notes@1000"),
    ] {
        b.clear();
        send(&b.app, post(&b.owner, "/ui/settings/backups/restore", body)).await;
        assert_eq!(b.requests(), vec![want.to_string()], "{body}");
    }
    // A list of another repository (an older drive's) is never used.
    b.clear();
    let s = std::fs::read_to_string(b.path("backup-status/snapshots.json")).unwrap();
    std::fs::write(
        b.path("backup-status/snapshots.json"),
        s.replace("\"r1\"", "\"other\""),
    )
    .unwrap();
    let (_, _, region) = send(
        &b.app,
        post(
            &b.owner,
            "/ui/settings/backups/restore",
            "app=notes&at=1000&confirm=RESTORE",
        ),
    )
    .await;
    assert!(
        region.contains("Choose a backup from the list."),
        "{region}"
    );
    assert!(b.requests().is_empty());
}

/// Backups that aren't encrypted: Restore everything says what it keeps and needs the tick,
/// in Settings and on the first-run page; the request says the owner confirmed it.
#[tokio::test]
async fn restoring_everything_unencrypted_needs_the_tick() {
    let b = backups_box("backups-restore-all-plain");
    b.drives(Some((DATA, true)));
    let mut s = backed_up(true);
    s["encrypted"] = json!(false);
    b.status(s);
    b.listed(json!([
        {"time": 1_000, "melissa_version": null, "complete": true, "state": true,
         "apps": [{"name": "notes", "bytes": 1}], "bytes": 1},
    ]));
    let (_, _, page) = send(&b.app, get(&b.owner, "/settings/backups")).await;
    assert!(
        page.contains("This backup isn\u{2019}t encrypted, so anyone who had the drive could have changed it.")
            && page.contains("name=\"unencrypted\"")
            && page.contains("Starts fresh")
            && page.contains("Sign-ins, AI providers, agents and their permissions"),
        "{page}"
    );
    let url = "/ui/settings/backups/restore-all";
    let (_, _, region) = send(&b.app, post(&b.owner, url, "at=latest&confirm=RESTORE")).await;
    assert!(region.contains("Tick the box"), "{region}");
    assert!(b.requests().is_empty());
    send(
        &b.app,
        post(&b.owner, url, "at=latest&confirm=RESTORE&unencrypted=on"),
    )
    .await;
    assert_eq!(
        b.requests(),
        vec!["restore-all-unencrypted@1000".to_string()]
    );
}

#[tokio::test]
async fn restoring_everything_takes_the_word_a_listed_backup_and_no_newer_release() {
    let b = backups_box("backups-restore-all");
    b.drives(Some((DATA, true)));
    b.status(backed_up(true));
    b.listed(json!([
        {"time": 3_000, "melissa_version": "999.0.0", "complete": true, "state": true,
         "apps": [], "bytes": 1},
        {"time": 2_000, "melissa_version": "0.0.1", "complete": true, "state": false,
         "apps": [{"name": "notes", "bytes": 1}], "bytes": 1},
        {"time": 1_000, "melissa_version": null, "complete": true, "state": true,
         "apps": [{"name": "notes", "bytes": 1}], "bytes": 1},
    ]));
    let (_, _, page) = send(&b.app, get(&b.owner, "/settings/backups")).await;
    assert!(page.contains("made by a newer Melissa"), "{page}");
    // Apps come back after one more yes (PLAN Q113d): said before anything is asked.
    assert!(
        page.contains("once you say yes, installs each again"),
        "{page}"
    );
    for (body, why) in [
        ("at=1000&confirm=", "Type RESTORE to confirm."),
        ("at=4000&confirm=RESTORE", "Choose a backup from the list."),
        (
            "at=3000&confirm=RESTORE",
            "A newer Melissa made that backup",
        ),
        ("at=2000&confirm=RESTORE", "holds no copy of Melissa"),
        // The latest is the newer release's.
        (
            "at=latest&confirm=RESTORE",
            "A newer Melissa made that backup",
        ),
    ] {
        let (status, _, region) = send(
            &b.app,
            post(&b.owner, "/ui/settings/backups/restore-all", body),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(region.contains(why), "{body}: {region}");
    }
    assert!(b.requests().is_empty());
    // Members can't.
    let (status, _, _) = send(
        &b.app,
        post(
            &b.member,
            "/ui/settings/backups/restore-all",
            "at=1000&confirm=RESTORE",
        ),
    )
    .await;
    assert_ne!(status, StatusCode::OK);
    assert!(b.requests().is_empty());
    let (_, _, region) = send(
        &b.app,
        post(
            &b.owner,
            "/ui/settings/backups/restore-all",
            "at=1000&confirm=RESTORE",
        ),
    )
    .await;
    assert_eq!(b.requests(), vec!["restore-all@1000".to_string()]);
    assert!(region.contains("Restoring the whole device"), "{region}");
    // While it waits, nothing else is taken.
    send(&b.app, post(&b.owner, "/ui/settings/backups/run", "")).await;
    assert_eq!(b.requests(), vec!["restore-all@1000".to_string()]);
    b.clear();
    // Root at work: its step in words; the server goes away on the way.
    let mut s = backed_up(true);
    s["running"] = json!({"action": "restore-all", "started": melissa_backup::now(),
        "step": "restoring app notes"});
    b.status(s);
    let (_, _, page) = send(&b.app, get(&b.owner, "/settings/backups")).await;
    assert!(page.contains("Restoring notes\u{2026}"), "{page}");
    // Done: the result, and an app the fresh cluster lacks is named.
    let now = melissa_backup::now();
    let mut s = backed_up(true);
    s["last_restore"] = json!({"trigger": "owner", "started": now - 60, "finished": now,
    "ok": false, "error": null, "items": [
        {"item": "item:state", "ok": true},
        {"item": "app:notes", "ok": false, "message": "not installed"},
        {"item": "app:<b>x</b>", "ok": false},
    ]});
    b.status(s);
    let (_, _, page) = send(&b.app, get(&b.owner, "/settings/backups")).await;
    assert!(page.contains("but not every app yet: notes."), "{page}");
    assert!(
        !page.contains("<b>x</b>") && !page.contains("&lt;b&gt;x"),
        "{page}"
    );
}

#[tokio::test]
async fn a_malicious_backup_list_is_dropped_not_shown() {
    let b = backups_box("backups-evil-list");
    b.drives(Some((DATA, true)));
    b.status(backed_up(true));
    b.listed(json!([
        {"time": 1_000, "melissa_version": "0.1.0", "complete": true, "state": true,
         "apps": [{"name": "notes", "bytes": 1}], "bytes": 1},
        // A bad app name, a bad release, no time, a repeated time: each run dropped.
        {"time": 900, "melissa_version": "0.1.0", "complete": true, "state": true,
         "apps": [{"name": "../../etc", "bytes": 1}], "bytes": 1},
        {"time": 800, "melissa_version": "<script>alert(1)</script>", "complete": true,
         "state": true, "apps": [], "bytes": 1},
        {"time": -5, "melissa_version": null, "complete": true, "state": true,
         "apps": [], "bytes": 1},
        {"time": 1_000, "melissa_version": null, "complete": true, "state": true,
         "apps": [{"name": "evil", "bytes": 1}], "bytes": 1},
    ]));
    let (status, _, page) = send(&b.app, get(&b.owner, "/settings/backups")).await;
    assert_eq!(status, StatusCode::OK);
    for bad in [
        "../../etc",
        "alert(1)",
        "evil",
        r#"value="900""#,
        r#"value="800""#,
        r#"value="-5""#,
    ] {
        assert!(!page.contains(bad), "{bad}");
    }
    for body in [
        "app=..%2F..%2Fetc&at=900&confirm=RESTORE",
        "app=evil&at=1000&confirm=RESTORE",
    ] {
        send(&b.app, post(&b.owner, "/ui/settings/backups/restore", body)).await;
    }
    send(
        &b.app,
        post(
            &b.owner,
            "/ui/settings/backups/restore-all",
            "at=800&confirm=RESTORE",
        ),
    )
    .await;
    assert!(b.requests().is_empty());
    // Not JSON at all, or far too big: no list (and asked again), never a crash.
    std::fs::write(b.path("backup-status/snapshots.json"), "{not json").unwrap();
    let (status, _, _) = send(&b.app, get(&b.owner, "/settings/backups")).await;
    assert_eq!(status, StatusCode::OK);
    let big = format!(
        r#"{{"format":1,"runs":[],"pad":"{}"}}"#,
        "x".repeat(5 * 1024 * 1024)
    );
    std::fs::write(b.path("backup-status/snapshots.json"), big).unwrap();
    let (status, _, _) = send(&b.app, get(&b.owner, "/settings/backups")).await;
    assert_eq!(status, StatusCode::OK);
}

/// Make a request file look `secs` old.
fn age(path: &std::path::Path, secs: u64) {
    let f = std::fs::File::options().write(true).open(path).unwrap();
    f.set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(secs))
        .unwrap();
}

#[tokio::test]
async fn requests_nobody_answers_are_said_and_can_be_withdrawn() {
    let b = backups_box("backups-stale");
    b.drives(Some((DATA, true)));
    b.status(backed_up(true));
    b.listed_backed_up(true);
    // Root's unit isn't running: "run" waits for good.
    send(&b.app, post(&b.owner, "/ui/settings/backups/run", "")).await;
    let (_, _, page) = send(&b.app, get(&b.owner, "/settings/backups")).await;
    assert!(page.contains("Backing up"), "fresh: it waits");
    age(&b.path("backup-request/run"), 11 * 60);
    let (_, _, page) = send(&b.app, get(&b.owner, "/settings/backups")).await;
    assert!(page.contains("The backup service didn"), "{page}");
    assert!(!page.contains("Backing up\u{2026}"), "no longer waits");
    // Updates' requests in the host's directory are never touched.
    std::fs::write(b.path("update-request/check"), "").unwrap();
    age(&b.path("update-request/check"), 3600);
    let (_, _, region) = send(&b.app, post(&b.owner, "/ui/settings/backups/withdraw", "")).await;
    assert!(b.requests().is_empty());
    assert_eq!(b.host_requests(), vec!["check".to_string()]);
    assert!(!region.contains("didn"), "{region}");
    assert!(b.fx.audit().contains("unanswered requests withdrawn: run"));
    b.clear();

    // Getting a drive ready has Cancel, which takes the drive request back.
    b.drives(None);
    send(
        &b.app,
        post(
            &b.owner,
            "/ui/settings/backups/drive",
            &format!("drive={DATA}"),
        ),
    )
    .await;
    let (_, _, page) = send(&b.app, get(&b.owner, "/settings/backups")).await;
    assert!(page.contains("/ui/settings/backups/cancel-drive"), "{page}");
    let (_, _, region) = send(
        &b.app,
        post(&b.owner, "/ui/settings/backups/cancel-drive", ""),
    )
    .await;
    assert!(b.host_requests().is_empty());
    assert!(region.contains("Choose a drive for backups"), "{region}");

    // A run root left behind when it died (older than the unit may run) doesn't count.
    b.drives(Some((DATA, true)));
    let mut s = backed_up(true);
    s["running"] = json!({"action": "backup", "started": melissa_backup::now() - 13 * 3600, "step": "app notes"});
    b.status(s);
    let (_, _, page) = send(&b.app, get(&b.owner, "/settings/backups")).await;
    assert!(!page.contains("Backing up\u{2026}"), "{page}");
}

#[tokio::test]
async fn nothing_changes_while_a_run_holds_the_drive() {
    let b = backups_box("backups-busy");
    b.drives(Some((DATA, true)));
    let mut s = backed_up(true);
    s["running"] =
        json!({"action": "backup", "started": melissa_backup::now() - 60, "step": "app notes"});
    b.status(s);
    for (uri, body) in [
        (
            "/ui/settings/backups/drive",
            format!("drive={}", "33333333-3333-4333-8333-333333333333"),
        ),
        ("/ui/settings/backups/setup", "encrypt=on".to_string()),
        (
            "/ui/settings/backups/start",
            "day=sun&hour=03&recent=4&monthly=6".to_string(),
        ),
    ] {
        let (_, _, region) = send(&b.app, post(&b.owner, uri, &body)).await;
        assert!(
            region.contains("backing up or restoring"),
            "{uri}: {region}"
        );
    }
    assert!(b.requests().is_empty() && b.host_requests().is_empty());
}

#[tokio::test]
async fn an_unreadable_status_is_said_not_guessed() {
    let b = backups_box("backups-unreadable");
    b.drives(Some((DATA, true)));
    std::fs::write(b.path("backup-status/status.json"), "{not json").unwrap();
    let (_, h, page) = send(&b.app, get(&b.owner, "/settings/backups")).await;
    assert_eq!(h.get(header::CACHE_CONTROL).unwrap(), "no-store");
    assert!(
        page.contains("couldn&#39;t read the backup status")
            || page.contains("couldn't read the backup status"),
        "{page}"
    );
    assert!(!page.contains("Encrypt backups") && !page.contains("Turn on backups"));
}

/// A plain form post (the first-run restore's forms answer with a redirect).
fn form(s: &NewSession, uri: &str, body: &str) -> axum::http::Request<Body> {
    as_(s, "POST", uri)
        .body(Body::from(body.to_string()))
        .unwrap()
}

fn location(h: &axum::http::HeaderMap) -> String {
    h.get(header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string()
}

/// The first-run Backup step from backups that aren't encrypted: what comes back and what
/// starts fresh, and the tick is required (refused without it, sent as
/// `restore-all-unencrypted@t` with it).
#[tokio::test]
async fn first_run_unencrypted_restore_needs_the_tick() {
    let b = backups_box("backups-first-run-plain");
    b.drives(Some((DATA, true)));
    let mut s = ready();
    s["encrypted"] = json!(false);
    s["last_adopt"] = json!({"at": melissa_backup::now(), "ok": true});
    b.status(s);
    b.listed(json!([
        {"time": 2_000, "melissa_version": "0.0.1", "complete": true, "state": true,
         "apps": [{"name": "notes", "bytes": 1}], "bytes": 1},
    ]));
    let (_, _, page) = send(&b.app, get(&b.owner, "/setup/restore")).await;
    assert!(
        page.contains("Starts fresh")
            && page.contains("Chats and files, as they were in that backup")
            && page.contains("name=\"unencrypted\"")
            && page.contains("With the account you just made"),
        "{page}"
    );
    assert!(
        !page.contains("the backup\u{2019}s accounts replace"),
        "{page}"
    );
    let url = "/ui/setup/restore/start";
    let (_, h, _) = send(&b.app, form(&b.owner, url, "at=2000&confirm=RESTORE")).await;
    assert_eq!(location(&h), "/setup/restore?e=plain");
    let (_, _, page) = send(&b.app, get(&b.owner, "/setup/restore?e=plain")).await;
    assert!(page.contains("Tick the box"), "{page}");
    assert!(b.requests().is_empty());
    send(
        &b.app,
        form(&b.owner, url, "at=2000&confirm=RESTORE&unencrypted=on"),
    )
    .await;
    assert_eq!(
        b.requests(),
        vec!["restore-all-unencrypted@2000".to_string()]
    );
}

#[tokio::test]
async fn first_run_restore_goes_drive_key_backup_restore_check() {
    let b = backups_box("backups-first-run");
    // Members never.
    let (status, _, _) = send(
        &b.app,
        form(&b.member, "/ui/setup/restore/drive", "drive=x"),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Drive: the drives Melissa may use, as radio rows.
    b.drives(None);
    let (status, h, page) = send(&b.app, get(&b.owner, "/setup/restore")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(h.get(header::CACHE_CONTROL).unwrap(), "no-store");
    assert!(
        page.contains("Use this drive") && page.contains("Data"),
        "{page}"
    );
    assert!(page.contains("aria-current=\"step\"><span class=\"step-n\" aria-hidden=\"true\">2"));
    for id in [SYSTEM, "nope", "../x"] {
        let (status, h, _) = send(
            &b.app,
            form(&b.owner, "/ui/setup/restore/drive", &format!("drive={id}")),
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert_eq!(location(&h), "/setup/restore?e=drive", "{id}");
    }
    let (_, _, page) = send(&b.app, get(&b.owner, "/setup/restore?e=drive")).await;
    assert!(page.contains("Choose one of the drives that can be used."));
    let (_, _, page) = send(
        &b.app,
        get(&b.owner, "/setup/restore?e=%3Cb%3Ezqxj%3C%2Fb%3E"),
    )
    .await;
    assert!(!page.contains("zqxj"), "only fixed codes are said");
    assert!(b.host_requests().is_empty());
    send(
        &b.app,
        form(
            &b.owner,
            "/ui/setup/restore/drive",
            &format!("drive={DATA}"),
        ),
    )
    .await;
    assert_eq!(b.host_requests(), vec![format!("backup-drive-use-{DATA}")]);
    let (_, _, page) = send(&b.app, get(&b.owner, "/setup/restore")).await;
    assert!(
        page.contains("Getting the drive ready") && page.contains("every 3s"),
        "{page}"
    );
    // The poll: its region while the stage holds, a reload once it moved on.
    let (_, h, region) = send(&b.app, get(&b.owner, "/ui/setup/restore?s=getting-drive")).await;
    assert!(h.get("hx-redirect").is_none() && region.contains("Getting the drive ready"));
    let (_, h, _) = send(&b.app, get(&b.owner, "/ui/setup/restore?s=drive")).await;
    assert_eq!(h.get("hx-redirect").unwrap(), "/setup/restore");
    // Cancel takes the request back.
    send(&b.app, form(&b.owner, "/ui/setup/restore/cancel-drive", "")).await;
    assert!(b.host_requests().is_empty());

    // Key: the drive is ready; the typed key goes to root in a 0600 file, nowhere else.
    b.drives(Some((DATA, true)));
    let (_, _, page) = send(&b.app, get(&b.owner, "/setup/restore")).await;
    assert!(
        page.contains("Recovery key") && page.contains("Open the backups"),
        "{page}"
    );
    assert!(crate::auth::sensitive(
        &axum::http::Method::POST,
        "/ui/setup/restore/key"
    ));
    let typed = "ABCD-EFGH-JKLM-NPQR-STUV-WXYZ-2345-6789-ABCD";
    let (status, h, _) = send(
        &b.app,
        form(&b.owner, "/ui/setup/restore/key", &format!("key={typed}")),
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(location(&h), "/setup/restore");
    assert_eq!(b.requests(), vec!["adopt.json".to_string()]);
    let path = b.path("backup-request/adopt.json");
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
    let adopt: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(adopt["key"], json!(typed));
    assert_eq!(
        adopt["target"],
        json!(format!("/run/melissa-backup/{DATA}"))
    );
    assert!(!b.fx.audit().contains(typed) && b.fx.audit().contains("use the backups on"));
    let (_, _, page) = send(&b.app, get(&b.owner, "/setup/restore")).await;
    assert!(
        page.contains("Opening the backups") && !page.contains(typed),
        "{page}"
    );
    b.clear();
    // A wrong key: said in fixed words (never root's text), and tried again.
    let now = melissa_backup::now();
    let not_yet = |adopt: Value| {
        let mut s = ready();
        s["ready"] = json!(false);
        s["target"] = json!(null);
        s["last_adopt"] = adopt;
        s
    };
    b.status(not_yet(
        json!({"at": now, "ok": false, "error": "wrong_key",
        "message": "/secret/path said no"}),
    ));
    let (_, _, page) = send(&b.app, get(&b.owner, "/setup/restore")).await;
    assert!(
        page.contains("open these backups. Check it for typos."),
        "{page}"
    );
    assert!(!page.contains("/secret/path"));
    // Too many: no new try until root's time.
    b.status(not_yet(
        json!({"at": now, "ok": false, "error": "rate_limited",
        "retry_after": now + 600}),
    ));
    let (_, _, page) = send(&b.app, get(&b.owner, "/setup/restore")).await;
    assert!(page.contains("Too many wrong recovery keys"), "{page}");
    assert!(
        !page.contains("form=\"setup-restore-key\""),
        "the button is off"
    );
    let (_, h, _) = send(&b.app, form(&b.owner, "/ui/setup/restore/key", "key=x")).await;
    assert_eq!(location(&h), "/setup/restore?e=limited");
    assert!(b.requests().is_empty());

    // Adopted: root's list is read (asked for when it isn't there yet).
    let mut s = ready();
    s["last_adopt"] = json!({"at": now, "ok": true});
    b.status(s);
    let (_, _, page) = send(&b.app, get(&b.owner, "/setup/restore")).await;
    assert!(page.contains("Reading the list of backups"), "{page}");
    assert_eq!(b.requests(), vec!["list".to_string()]);
    b.clear();
    b.listed(json!([
        {"time": 3_000, "melissa_version": "999.0.0", "complete": true, "state": true,
         "apps": [], "bytes": 1},
        {"time": 2_000, "melissa_version": "0.0.1", "complete": true, "state": true,
         "apps": [{"name": "notes", "bytes": 1}], "bytes": 2_000_000_000},
        {"time": 1_000, "melissa_version": "0.0.1", "complete": false, "state": false,
         "apps": [], "bytes": 1},
    ]));
    let (_, _, page) = send(&b.app, get(&b.owner, "/setup/restore")).await;
    assert!(
        page.contains("Newer Melissa") && page.contains("No settings"),
        "{page}"
    );
    assert!(
        page.contains(r#"value="2000" checked"#),
        "the newest that can be: {page}"
    );
    assert!(page.contains("1 app"), "{page}");
    for (body, code) in [
        ("at=2000&confirm=", "confirm"),
        ("at=latest&confirm=RESTORE", "choose"),
        ("at=2500&confirm=RESTORE", "choose"),
        ("at=3000&confirm=RESTORE", "newer"),
        ("at=1000&confirm=RESTORE", "no-state"),
    ] {
        let (_, h, _) = send(&b.app, form(&b.owner, "/ui/setup/restore/start", body)).await;
        assert_eq!(location(&h), format!("/setup/restore?e={code}"), "{body}");
    }
    assert!(b.requests().is_empty());
    send(
        &b.app,
        form(
            &b.owner,
            "/ui/setup/restore/start",
            "at=2000&confirm=RESTORE",
        ),
    )
    .await;
    assert_eq!(b.requests(), vec!["restore-all@2000".to_string()]);
    let (_, _, page) = send(&b.app, get(&b.owner, "/setup/restore")).await;
    assert!(
        page.contains("Starting the restore") && page.contains("every 3s"),
        "{page}"
    );
    b.clear();

    // Root at work, then done: what came back, each part in words.
    let mut s = ready();
    s["running"] =
        json!({"action": "restore-all", "started": now, "step": "starting a fresh cluster"});
    b.status(s);
    let (_, _, page) = send(&b.app, get(&b.owner, "/setup/restore")).await;
    assert!(page.contains("Starting a fresh cluster"), "{page}");
    let mut s = ready();
    s["last_restore"] = json!({"trigger": "owner", "started": now - 60, "finished": now,
    "ok": false, "error": null, "items": [
        {"item": "item:state", "ok": true},
        {"item": "cluster", "ok": true},
        {"item": "start", "ok": true},
        {"item": "app:notes", "ok": false, "message": melissa_backup::run::whole::NOT_INSTALLED},
        {"item": "app:<i>x</i>", "ok": false},
    ]});
    b.status(s);
    let (_, _, page) = send(&b.app, get(&b.owner, "/setup/restore")).await;
    assert!(
        page.contains("Settings, people and chats") && page.contains("Not installed yet"),
        "{page}"
    );
    assert!(page.contains("Open Melissa"));
    assert!(
        !page.contains("<i>x</i>") && !page.contains("&lt;i&gt;"),
        "{page}"
    );
}

// --- Re-installing a whole restore's apps (PLAN Q113 (d), Option A) ----------------------------

/// One deploy: (app, agent, person it was installed for, who deployed it).
type Deployed = (String, Option<String>, String, String);

/// The deploy path, in memory: what was deployed, for whom, with which agent.
#[derive(Default)]
struct FakeApps {
    installed: std::sync::Mutex<std::collections::BTreeSet<String>>,
    deployed: std::sync::Mutex<Vec<Deployed>>,
    /// These fail to deploy.
    broken: std::collections::BTreeSet<String>,
}

impl crate::AppReinstall for FakeApps {
    fn installed<'a>(&'a self, app: &'a str) -> crate::ReinstallFuture<'a, bool> {
        Box::pin(async move { Ok(self.installed.lock().unwrap().contains(app)) })
    }
    fn volumes_ready<'a>(&'a self, _app: &'a str) -> crate::ReinstallFuture<'a, bool> {
        Box::pin(async move { Ok(true) })
    }
    fn reinstall<'a>(
        &'a self,
        app: &'a str,
        spec: &'a str,
        agent: Option<&'a str>,
        installed_for: Option<&'a str>,
    ) -> crate::ReinstallFuture<'a, ()> {
        Box::pin(async move {
            assert!(melissa_appspec::AppSpec::from_text(spec).is_ok());
            assert!(melissa_agent::requester_is_owner(), "deployed as the owner");
            let deployer = melissa_agent::PERSON_ID
                .try_with(Clone::clone)
                .unwrap_or_default();
            self.deployed.lock().unwrap().push((
                app.into(),
                agent.map(Into::into),
                installed_for.unwrap_or_default().into(),
                deployer,
            ));
            if self.broken.contains(app) {
                return Err("the image can't be pulled".into());
            }
            self.installed.lock().unwrap().insert(app.into());
            Ok(())
        })
    }
}

const REINSTALL_SPEC: &str =
    r#"{"description":"An app","containers":[{"name":"web","image":"ghcr.io/example/app:1.0"}]}"#;

/// One confirmation for the whole list, with the password again; each app deployed through
/// the deploy path, then its data restored; a failure doesn't stop the others; every outcome
/// shown; the backup's person only when that person exists.
#[tokio::test]
async fn a_whole_restores_apps_come_back_after_one_confirmation() {
    use melissa_backup::reinstall::{save, LeftOut, Reinstall, ReinstallApp, REINSTALL_FORMAT};
    let fake = Arc::new(FakeApps {
        broken: ["wiki".to_string()].into(),
        ..FakeApps::default()
    });
    let fast = crate::ReinstallTiming {
        poll: Duration::from_millis(10),
        volumes: Duration::from_secs(5),
        taken: Duration::from_secs(5),
        restore: Duration::from_secs(10),
    };
    let b = backups_box_with(
        "backups-reinstall",
        crate::Reinstalls::new(Some(fake.clone())).with_timing(fast),
    );
    assert!(crate::auth::sensitive(
        &axum::http::Method::POST,
        "/ui/settings/backups/reinstall"
    ));
    b.drives(Some((DATA, true)));
    let now = melissa_backup::now();
    let mut s = backed_up(true);
    s["last_restore"] = json!({"trigger": "owner", "started": now - 60, "finished": now - 30,
    "ok": false, "error": null, "items": [
        {"item": "item:state", "ok": true},
        {"item": "cluster", "ok": true},
        {"item": "start", "ok": true},
        {"item": "app:notes", "ok": false, "message": melissa_backup::run::whole::NOT_INSTALLED},
        {"item": "app:wiki", "ok": false, "message": melissa_backup::run::whole::NOT_INSTALLED},
        {"item": "app:chat", "ok": false, "message": melissa_backup::run::whole::NOT_INSTALLED},
    ]});
    b.status(s.clone());
    let member_id = b.member.view.person.id.clone();
    let owner_id = b.owner.view.person.id.clone();
    let app = |name: &str, agent: Option<&str>, person: Option<&str>| ReinstallApp {
        name: name.into(),
        spec: REINSTALL_SPEC.into(),
        agent: agent.map(Into::into),
        installed_for: person.map(Into::into),
    };
    let list = Reinstall {
        format: REINSTALL_FORMAT,
        created: now - 30,
        time: 1_000,
        encrypted: true,
        apps: vec![
            app("notes", Some("agent-1"), Some(&member_id)),
            app("wiki", None, None),
            app("chat", None, Some("someone-gone")),
        ],
        left_out: vec![
            LeftOut {
                name: "photos".into(),
                why: "its spec: unknown field".into(),
            },
            LeftOut {
                name: "<script>alert(1)</script>".into(),
                why: "x".into(),
            },
        ],
    };
    save(&b.path("backup-status"), &list).unwrap();

    // Shown in Settings → Backups and the first-run Check: one question for the whole list.
    let (_, _, page) = send(&b.app, get(&b.owner, "/settings/backups")).await;
    assert!(
        page.contains("Apps from the backup")
            && page.contains("Re-install these 3 apps: notes, wiki, chat?"),
        "{page}"
    );
    assert!(page.contains("Can\u{2019}t re-install") && page.contains("photos"));
    assert!(!page.contains("alert(1)"), "a bad name is never shown");
    // Each app's spec, in a deploy confirmation's words.
    assert!(
        page.contains("isolation: ") && page.contains("ghcr.io/example/app:1.0"),
        "{page}"
    );
    assert!(
        !page.contains("without the gVisor sandbox"),
        "encrypted: no ticks"
    );
    let (_, _, setup) = send(&b.app, get(&b.owner, "/setup/restore")).await;
    assert!(
        setup.contains("Re-install these 3 apps") && setup.contains("Open Melissa"),
        "{setup}"
    );
    // Members can't; a stale list is refused.
    let url = format!("/ui/settings/backups/reinstall?list={}", now - 30);
    let (status, _, _) = send(&b.app, post(&b.member, &url, "confirm=RESTORE")).await;
    assert_ne!(status, StatusCode::OK);
    let (_, _, region) = send(
        &b.app,
        post(
            &b.owner,
            "/ui/settings/backups/reinstall?list=5",
            "confirm=RESTORE",
        ),
    )
    .await;
    assert!(region.contains("The list changed"), "{region}");
    let (_, _, region) = send(&b.app, post(&b.owner, &url, "confirm=nope")).await;
    assert!(region.contains("Type RESTORE to confirm"), "{region}");
    assert!(fake.deployed.lock().unwrap().is_empty());

    // Yes: root's side answers each restore request as it comes. A second confirmation
    // meanwhile (a double click) starts nothing more.
    let (status, _, region) = send(&b.app, post(&b.owner, &url, "confirm=RESTORE")).await;
    let (_, _, again) = send(&b.app, post(&b.owner, &url, "confirm=RESTORE")).await;
    assert!(
        again.contains("re-installing apps already") || again.contains("installed already"),
        "{again}"
    );
    assert_eq!(status, StatusCode::OK);
    assert!(
        region.contains("every 3s"),
        "polls while it works: {region}"
    );
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let mut restored = Vec::new();
    loop {
        for r in b.requests() {
            let Some(app) = r
                .strip_prefix("restore-")
                .and_then(|r| r.strip_suffix("@1000"))
                .map(str::to_string)
            else {
                continue;
            };
            std::fs::remove_file(b.path("backup-request").join(&r)).unwrap();
            let t = melissa_backup::now();
            s["last_restore"] = json!({"trigger": "owner", "started": t, "finished": t,
                "ok": true, "error": null, "items": [{"item": format!("app:{app}"), "ok": true}]});
            b.status(s.clone());
            restored.push(app);
        }
        let (_, _, region) = send(
            &b.app,
            get(&b.owner, "/ui/settings/backups/reinstall/region"),
        )
        .await;
        if region.contains("Not every app came back") {
            // Every outcome, in fixed words.
            assert!(
                region.contains("Installed again, with its data"),
                "{region}"
            );
            assert!(
                region.contains("Melissa couldn\u{2019}t install it"),
                "{region}"
            );
            assert!(!region.contains("pulled"), "no raw error text: {region}");
            assert!(!region.contains("every 3s"), "{region}");
            break;
        }
        assert!(std::time::Instant::now() < deadline, "{region}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // The broken one didn't stop chat; only installed apps had their data restored.
    assert_eq!(restored, ["notes", "chat"]);
    let deployed = fake.deployed.lock().unwrap().clone();
    // Always deployed by the owner; the backup's person is only who it is for.
    assert_eq!(
        deployed,
        [
            (
                "notes".into(),
                Some("agent-1".into()),
                member_id.clone(),
                owner_id.clone()
            ),
            ("wiki".into(), None, owner_id.clone(), owner_id.clone()),
            // That person doesn't exist after the restore: the owner's.
            ("chat".into(), None, owner_id.clone(), owner_id.clone()),
        ]
    );
}

/// From backups that aren't encrypted: the confirmation says so, and an app that would run
/// without gVisor needs its own tick; without it, it is left out.
#[tokio::test]
async fn an_unencrypted_list_needs_a_tick_for_each_app_without_gvisor() {
    use melissa_backup::reinstall::{save, Reinstall, ReinstallApp, REINSTALL_FORMAT};
    const STANDARD: &str = r#"{"description":"An app","isolation":"standard","containers":[{"name":"web","image":"ghcr.io/example/app:1.0"}]}"#;
    let fake = Arc::new(FakeApps::default());
    let fast = crate::ReinstallTiming {
        poll: Duration::from_millis(10),
        volumes: Duration::from_secs(5),
        taken: Duration::from_secs(1),
        restore: Duration::from_secs(1),
    };
    let b = backups_box_with(
        "backups-reinstall-plain",
        crate::Reinstalls::new(Some(fake.clone())).with_timing(fast),
    );
    b.drives(Some((DATA, true)));
    b.status(backed_up(true));
    let now = melissa_backup::now();
    let app = |name: &str, spec: &str| ReinstallApp {
        name: name.into(),
        spec: spec.into(),
        agent: None,
        installed_for: None,
    };
    let list = Reinstall {
        format: REINSTALL_FORMAT,
        created: now - 30,
        time: 1_000,
        encrypted: false,
        apps: vec![
            app("sealed", REINSTALL_SPEC),
            app("raw", STANDARD),
            app("rawok", STANDARD),
        ],
        left_out: vec![],
    };
    save(&b.path("backup-status"), &list).unwrap();
    let (_, _, page) = send(&b.app, get(&b.owner, "/settings/backups")).await;
    assert!(
        page.contains("aren\u{2019}t encrypted")
            && page.contains("name=\"standard-raw\"")
            && page.contains("name=\"standard-rawok\"")
            && !page.contains("name=\"standard-sealed\""),
        "{page}"
    );
    let url = format!("/ui/settings/backups/reinstall?list={}", now - 30);
    let (status, _, _) = send(
        &b.app,
        post(&b.owner, &url, "confirm=RESTORE&standard-rawok=on"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let (_, _, region) = send(
            &b.app,
            get(&b.owner, "/ui/settings/backups/reinstall/region"),
        )
        .await;
        if region.contains("Not every app came back") {
            assert!(region.contains("that wasn\u{2019}t confirmed"), "{region}");
            break;
        }
        assert!(std::time::Instant::now() < deadline, "{region}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let deployed: Vec<String> = fake
        .deployed
        .lock()
        .unwrap()
        .iter()
        .map(|d| d.0.clone())
        .collect();
    assert_eq!(deployed, ["sealed", "rawok"]);
}
