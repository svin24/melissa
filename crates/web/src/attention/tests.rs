use super::*;

fn item(key: &str, severity: Severity, dismissable: bool) -> Item {
    Item {
        key: key.into(),
        severity,
        title: format!("Title {key}"),
        body: "Body.".into(),
        when: When::None,
        at: 0,
        action: None,
        dismissable,
    }
}

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("melissa-attention-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("attention.json")
}

#[test]
fn red_wins_and_the_count_is_every_open_item() {
    let a = Attention::in_memory(Sources::none());
    assert_eq!(a.hint(true), StatusHint::default());
    let fresh = a.apply(
        100,
        vec![
            item("disk:low", Severity::Warn, false),
            item("app:photos", Severity::Broken, false),
        ],
        BTreeSet::new(),
    );
    assert_eq!(fresh.len(), 2, "both are new");
    let hint = a.hint(true);
    assert_eq!(hint.level, StatusLevel::Broken);
    assert_eq!(hint.count, 2);
    assert_eq!(a.open_items()[0].key, "app:photos", "worst first");
    assert_eq!(a.hint(false), StatusHint::default(), "only the owner's");
}

#[test]
fn the_file_is_written_when_its_content_changes_not_every_check() {
    let file = temp("writes");
    let a = Attention::open(file.clone(), Sources::none());
    let disk = vec![item("disk:low", Severity::Warn, false)];
    // Nothing open, nothing to keep: no file.
    a.apply(100, vec![], BTreeSet::new());
    assert!(!file.exists());
    // A new item: written.
    a.apply(160, disk.clone(), BTreeSet::new());
    assert!(file.exists());
    std::fs::remove_file(&file).unwrap();
    // The same again a minute later: not written; the check time is still known.
    a.apply(220, disk.clone(), BTreeSet::new());
    assert!(!file.exists());
    assert_eq!(a.checked(), Some(220));
    // Still open an hour on: written once, so a restart doesn't notify it again.
    a.apply(160 + NOTIFIED_SAVE_SECS, disk.clone(), BTreeSet::new());
    assert!(file.exists());
    let again = Attention::open(file.clone(), Sources::none());
    assert!(again
        .apply(200 + NOTIFIED_SAVE_SECS, disk, BTreeSet::new())
        .is_empty());
    // Resolved: written.
    std::fs::remove_file(&file).unwrap();
    again.apply(300 + NOTIFIED_SAVE_SECS, vec![], BTreeSet::new());
    assert!(file.exists());
}

#[test]
fn ongoing_items_resolve_by_themselves_and_past_ones_can_be_dismissed() {
    let file = temp("dismiss");
    let a = Attention::open(file.clone(), Sources::none());
    let backup = item("backup:failed:50", Severity::Broken, true);
    let disk = item("disk:low", Severity::Warn, false);
    a.apply(100, vec![backup.clone(), disk.clone()], BTreeSet::new());
    assert!(!a.dismiss("disk:low", 110), "ongoing: not dismissable");
    assert!(a.dismiss("backup:failed:50", 110));
    assert_eq!(a.hint(true).count, 1);
    // The status still says the backup failed: it stays dismissed, across a restart too.
    let a = Attention::open(file.clone(), Sources::none());
    let fresh = a.apply(200, vec![backup, disk], BTreeSet::new());
    assert!(fresh.is_empty(), "nothing new: no second notification");
    assert_eq!(a.hint(true).count, 1);
    // The disk got space again: resolved by itself.
    a.apply(300, vec![], BTreeSet::new());
    assert_eq!(a.hint(true), StatusHint::default());
    let resolved = a.resolved();
    assert_eq!(resolved.len(), 2);
    assert!(!resolved[0].dismissed && resolved[0].key == "disk:low");
    assert!(resolved[1].dismissed);
    // Gone from the list after 7 days.
    a.apply(300 + KEEP_SECS, vec![], BTreeSet::new());
    assert!(a.resolved().is_empty());
    std::fs::remove_dir_all(file.parent().unwrap()).ok();
}

#[test]
fn an_item_that_comes_back_soon_is_not_notified_again() {
    let a = Attention::in_memory(Sources::none());
    let app = item("app:photos", Severity::Broken, false);
    assert_eq!(a.apply(0, vec![app.clone()], BTreeSet::new()).len(), 1);
    a.apply(60, vec![], BTreeSet::new());
    assert!(a.apply(120, vec![app.clone()], BTreeSet::new()).is_empty());
    a.apply(180, vec![], BTreeSet::new());
    assert_eq!(
        a.apply(180 + RENOTIFY_SECS + 1, vec![app], BTreeSet::new())
            .len(),
        1
    );
}

#[test]
fn since_keeps_the_first_time_it_was_seen() {
    let a = Attention::in_memory(Sources::none());
    let mut app = item("app:photos", Severity::Broken, false);
    app.when = When::Since;
    a.apply(1000, vec![app.clone()], BTreeSet::new());
    a.apply(2000, vec![app], BTreeSet::new());
    assert_eq!(a.open_items()[0].at, 1000);
}

#[test]
fn signed_out_agents_wake_live_pages() {
    let a = Attention::in_memory(Sources::none());
    let mut rx = a.changes();
    a.apply(1, vec![], BTreeSet::from(["lead".to_string()]));
    assert!(rx.has_changed().unwrap());
    rx.mark_unchanged();
    a.apply(2, vec![], BTreeSet::from(["lead".to_string()]));
    assert!(!rx.has_changed().unwrap(), "no change: no wake-up");
    assert!(a.signed_out().contains("lead"));
}

#[test]
fn a_refused_install_shows_until_dismissed() {
    let a = Attention::in_memory(Sources::none());
    a.install_refused(
        &InstallRefused {
            app: "nextcloud".into(),
            needed: 20 << 30,
            free: 12 << 30,
            total: 466 << 30,
            drive: Some(("WD Elements".into(), 1900 << 30)),
            update: false,
        },
        500,
    );
    let fresh = a.apply(510, vec![], BTreeSet::new());
    assert_eq!(fresh.len(), 1);
    let i = &a.open_items()[0];
    assert_eq!(i.title, "Nextcloud didn't install");
    assert!(
        i.body.contains("12 GiB free, needs about 20 GiB"),
        "{}",
        i.body
    );
    assert!(
        i.body.contains("WD Elements has 1900 GiB free."),
        "{}",
        i.body
    );
    assert!(a.dismiss(&i.key, 520));
    a.apply(530, vec![], BTreeSet::new());
    assert_eq!(a.hint(true).count, 0);
}

#[test]
fn disk_levels_become_items() {
    let dir = temp("disk");
    let dir = dir.parent().unwrap().to_path_buf();
    let drives = dir.join("drives.json");
    let probe = DiskProbe {
        drives_file: drives.clone(),
        system_paths: vec![],
    };
    assert!(disk_item(&probe).is_none(), "unknown: nothing");
    let write = |free: u64| {
        std::fs::write(
            &drives,
            format!(
                r#"{{"drives":[],"system_free_bytes":{free},"system_size_bytes":{}}}"#,
                500u64 << 30
            ),
        )
        .unwrap();
    };
    write(100 << 30);
    assert!(disk_item(&probe).is_none());
    write(12 << 30);
    let low = disk_item(&probe).unwrap();
    assert_eq!(
        (low.key.as_str(), low.severity),
        ("disk:low", Severity::Warn)
    );
    assert_eq!(
        low.body,
        "12 GiB free of 500 GiB. Apps can stop when it's full."
    );
    write(3 << 30);
    let full = disk_item(&probe).unwrap();
    assert_eq!(full.severity, Severity::Broken);
    assert_eq!(full.title, "System disk full");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn backup_items_from_the_status() {
    let day = 86_400;
    let now = 100 * day;
    let off = BackupFacts::default();
    assert!(backup_items(&off, now).is_empty(), "not set up: nothing");
    let failed = BackupFacts {
        configured: true,
        last_run: Some(BackupRun {
            started: now - 3600,
            finished: now - 3000,
            ok: false,
            whole: false,
            failed_apps: vec!["photos".into()],
            ok_apps: 4,
        }),
        last_ok: Some(now - 2 * day),
        ..BackupFacts::default()
    };
    let items = backup_items(&failed, now);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].title, "Backup failed for Photos");
    assert_eq!(items[0].body, "The other 4 apps are backed up.");
    assert!(items[0].dismissable && items[0].severity == Severity::Broken);
    // A later good backup clears it.
    let fixed = BackupFacts {
        last_ok: Some(now - 100),
        ..failed.clone()
    };
    assert!(backup_items(&fixed, now).is_empty());
    let overdue = BackupFacts {
        configured: true,
        last_ok: Some(now - 9 * day),
        key_pending: true,
        ..BackupFacts::default()
    };
    let items = backup_items(&overdue, now);
    let keys: Vec<&str> = items.iter().map(|i| i.key.as_str()).collect();
    assert_eq!(keys, ["backup:overdue", "backup:key"]);
    assert_eq!(items[0].body, "Last backup 9 days ago.");
    let away = BackupFacts {
        waiting_for_drive: true,
        ..overdue
    };
    let items = backup_items(&away, now);
    assert_eq!(items[0].title, "Backup drive not connected");
    assert_eq!(
        items[0].body,
        "Plug in the backup drive to back up. Last backup 9 days ago."
    );
    assert!(
        !items.iter().any(|i| i.key == "backup:overdue"),
        "one or the other"
    );
}

#[test]
fn update_items_from_the_helper() {
    let dir = temp("updates");
    let dir = dir.parent().unwrap().to_path_buf();
    std::fs::write(
        dir.join("status.json"),
        r#"{"image":"localhost/melissa:latest","running":{"version":"0.0.4"},
            "held":{"version":"0.0.5","reason":"failed","at":1000},
            "datastore_error":"restore failed"}"#,
    )
    .unwrap();
    let state = melissa_settings::updates::read_state(&dir);
    let items = update_items(&state);
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].key, "update:failed:1000");
    assert_eq!(
        items[0].body,
        "0.0.5 didn't start, so Melissa went back to 0.0.4."
    );
    assert!(items[0].dismissable);
    assert_eq!(items[1].key, "update:datastore");
    assert!(!items[1].dismissable && items[1].severity == Severity::Broken);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_signed_out_provider_is_the_one_an_agent_would_use() {
    use melissa_agent::lead::backends::BackendView;
    let view = |name: &str, reason: Option<&'static str>, current: bool| BackendView {
        name: name.into(),
        available: reason.is_none(),
        reason,
        current,
        model: None,
        effort: None,
        fast: false,
        models: None,
    };
    // Skipped for a later one: signed out, fell back.
    let v = [
        view("claude", Some("not_logged_in"), false),
        view("grok", None, true),
    ];
    assert_eq!(signed_out_backend(&v), Some(("claude".into(), true)));
    // A provider after the current one doesn't matter.
    let v = [
        view("grok", None, true),
        view("claude", Some("not_logged_in"), false),
    ];
    assert_eq!(signed_out_backend(&v), None);
    // Nothing usable: stuck on it.
    let v = [
        view("claude", Some("not_logged_in"), false),
        view("gone", Some("not_installed"), false),
    ];
    assert_eq!(signed_out_backend(&v), Some(("claude".into(), false)));
}

#[test]
fn who_uses_a_provider_in_words() {
    assert_eq!(who_words(Some("Melissa"), &[]), "Melissa");
    assert_eq!(
        who_words(Some("Melissa"), &["A".into(), "B".into()]),
        "Melissa and 2 helpers"
    );
    assert_eq!(who_words(None, &["Research".into()]), "Research");
}
