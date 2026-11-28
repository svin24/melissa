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

    fn status(&self, s: Value) {
        let mut s = s;
        s["version"] = json!(1);
        std::fs::write(self.path("backup-status/status.json"), s.to_string()).unwrap();
    }
}

fn backups_box(name: &str) -> Box_ {
    let mut fx = SettingsFixture::new(name);
    fx.backups = true;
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

    // Root made the key: shown once, never cached, downloadable; Continue needs the tick.
    let key = melissa_backup::key::RecoveryKey::generate().unwrap();
    melissa_backup::status::offer_key(&b.path("backup-status"), &key).unwrap();
    let mut s = ready();
    s["recovery_key_pending"] = json!(true);
    b.status(s);
    let (_, h, page) = send(&b.app, get(&b.owner, "/settings/backups")).await;
    assert!(page.contains(key.expose()), "the key is shown");
    assert_eq!(h.get(header::CACHE_CONTROL).unwrap(), "no-store");
    assert!(page.contains("I saved the recovery key") && page.contains("required"));
    let (status, h, text) = send(&b.app, get(&b.owner, "/ui/settings/backups/recovery-key")).await;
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
    b.clear();
    std::fs::remove_file(b.path("backup-status/recovery-key.txt")).unwrap();
    let (status, _, _) = send(&b.app, get(&b.owner, "/ui/settings/backups/recovery-key")).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "gone once confirmed");

    // Step 3: weekly on Sunday at 03:00 by default, keep 4 weekly and 6 monthly.
    b.status(ready());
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
async fn the_status_names_a_failed_app_and_a_missing_drive() {
    let b = backups_box("backups-status");
    b.drives(Some((DATA, true)));
    b.status(backed_up(false));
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
    let (_, _, page) = send(&b.app, get(&b.owner, "/settings/backups")).await;
    assert!(page.contains("Restore an app") && page.contains("Type <strong>RESTORE</strong>"));
    assert!(page.contains("7 days"), "the safety copy is said");
    assert!(page.contains("Restore everything") && page.contains("comes in a later version"));
    for (body, why) in [
        ("app=notes&confirm=restore", "Type RESTORE to confirm."),
        ("app=notes&confirm=", "Type RESTORE to confirm."),
        // Not in the last backup (photos failed), not an app, a path.
        ("app=photos&confirm=RESTORE", "Choose an app from the list."),
        ("app=mail&confirm=RESTORE", "Choose an app from the list."),
        (
            "app=..%2Fetc&confirm=RESTORE",
            "Choose an app from the list.",
        ),
    ] {
        let (status, _, region) =
            send(&b.app, post(&b.owner, "/ui/settings/backups/restore", body)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(region.contains(why), "{body}: {region}");
    }
    assert!(b.requests().is_empty());
    let (_, _, region) = send(
        &b.app,
        post(
            &b.owner,
            "/ui/settings/backups/restore",
            "app=notes&confirm=RESTORE",
        ),
    )
    .await;
    assert_eq!(b.requests(), vec!["restore-notes".to_string()]);
    assert!(region.contains("Restoring notes"), "{region}");
}
