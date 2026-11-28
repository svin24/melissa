//! The unit's new requests on a temporary tree, with a stand-in for restic (snapshots in
//! memory, their files in a store directory), a fake cluster and a fake system (the factory
//! reset's `Host`). The real-restic tests are in `tests/restic.rs`.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use melissa_agent::AuditLog;

use super::{
    adopt::{ATTEMPTS_FILE, MAX_WRONG_KEYS, WRONG_KEY_WINDOW},
    whole::{self, MARKER_FILE, NOT_INSTALLED},
    Device, KEY_FILE,
};
use crate::{
    apps::{AppInfo, Cluster, SecretData, Volume},
    at,
    config::{ConfigRequest, Retention},
    engine::{Added, BackupEngine, Repo, Snapshot, Source},
    key::RecoveryKey,
    request::{AdoptRequest, Request, Requester, ADOPT_REQUEST},
    snapshots::load_snapshots,
    status::{AdoptError, Status},
    test_support::scratch,
    BackupError, DRIVES_DIR,
};
use melissa_settings::factory_reset::Host;

// --- stand-ins ----------------------------------------------------------------------------------

/// restic: snapshots in memory, the files of each copied into `store/<id>/<absolute path>`.
struct FakeEngine {
    store: PathBuf,
    snaps: RefCell<Vec<Snapshot>>,
    /// The password that opens the repository (set by init).
    key: RefCell<Option<String>>,
    calls: RefCell<Vec<String>>,
    /// Recorded when this file still exists while a key is tried.
    watch: RefCell<Option<PathBuf>>,
    n: Cell<u32>,
}

impl FakeEngine {
    fn new(store: PathBuf) -> Self {
        Self {
            store,
            snaps: RefCell::default(),
            key: RefCell::default(),
            calls: RefCell::default(),
            watch: RefCell::default(),
            n: Cell::new(0),
        }
    }

    fn next_id(&self) -> String {
        self.n.set(self.n.get() + 1);
        format!("{:08x}", self.n.get())
    }

    fn opens(&self, repo: &Repo) -> Result<(), BackupError> {
        let given = repo
            .password_file
            .as_ref()
            .map(|p| std::fs::read_to_string(p).unwrap().trim().to_string());
        if *self.key.borrow() == given {
            Ok(())
        } else {
            Err(BackupError::WrongKey)
        }
    }

    fn add(&self, time: i64, tags: &[&str]) {
        let id = self.next_id();
        self.snaps.borrow_mut().push(Snapshot {
            id,
            time,
            tags: tags.iter().map(|t| (*t).to_string()).collect(),
            paths: vec![],
            bytes: 1,
        });
    }

    fn repo_id_calls(&self) -> usize {
        self.calls
            .borrow()
            .iter()
            .filter(|c| c.starts_with("repo_id"))
            .count()
    }
}

fn copy_into(src: &Path, dst: &Path, excludes: &[PathBuf]) {
    if excludes.iter().any(|e| e == src) {
        return;
    }
    let Ok(meta) = src.symlink_metadata() else {
        return;
    };
    if meta.is_dir() {
        std::fs::create_dir_all(dst).unwrap();
        for e in std::fs::read_dir(src).unwrap().flatten() {
            copy_into(&e.path(), &dst.join(e.file_name()), excludes);
        }
    } else if meta.is_file() {
        std::fs::create_dir_all(dst.parent().unwrap()).unwrap();
        std::fs::copy(src, dst).unwrap();
    } else if meta.file_type().is_symlink() {
        // As restic does: a symlink is kept as one.
        std::fs::create_dir_all(dst.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(std::fs::read_link(src).unwrap(), dst).unwrap();
    }
}

impl BackupEngine for FakeEngine {
    fn init(&self, repo: &Repo) -> Result<String, BackupError> {
        *self.key.borrow_mut() = repo
            .password_file
            .as_ref()
            .map(|p| std::fs::read_to_string(p).unwrap().trim().to_string());
        std::fs::create_dir_all(&repo.path).unwrap();
        std::fs::write(repo.path.join("config"), "x").unwrap();
        Ok("repo-1".into())
    }

    fn repo_id(&self, repo: &Repo) -> Result<String, BackupError> {
        let there = self.watch.borrow().as_ref().is_some_and(|p| p.exists());
        self.calls.borrow_mut().push(
            if there {
                "repo_id (the request file was still there)"
            } else {
                "repo_id"
            }
            .into(),
        );
        self.opens(repo)?;
        Ok("repo-1".into())
    }

    fn backup_paths(
        &self,
        repo: &Repo,
        source: &Source<'_>,
        paths: &[PathBuf],
        excludes: &[PathBuf],
    ) -> Result<Added, BackupError> {
        self.opens(repo)?;
        let id = self.next_id();
        for p in paths {
            let rel = p.strip_prefix("/").unwrap();
            copy_into(p, &self.store.join(&id).join(rel), excludes);
        }
        self.snaps.borrow_mut().push(Snapshot {
            id: id.clone(),
            time: source.time,
            tags: source.tags.to_vec(),
            paths: vec![],
            bytes: 10,
        });
        Ok(Added {
            snapshot: Some(id),
            bytes_added: 10,
            ..Added::default()
        })
    }

    fn backup_command(
        &self,
        repo: &Repo,
        source: &Source<'_>,
        _file: &str,
        _argv: &[String],
    ) -> Result<Added, BackupError> {
        self.opens(repo)?;
        let id = self.next_id();
        self.snaps.borrow_mut().push(Snapshot {
            id: id.clone(),
            time: source.time,
            tags: source.tags.to_vec(),
            paths: vec![],
            bytes: 5,
        });
        Ok(Added {
            snapshot: Some(id),
            ..Added::default()
        })
    }

    fn snapshots(&self, repo: &Repo, tags: &[String]) -> Result<Vec<Snapshot>, BackupError> {
        self.opens(repo)?;
        let mut out: Vec<Snapshot> = self
            .snaps
            .borrow()
            .iter()
            .filter(|s| s.has_tags(tags))
            .cloned()
            .collect();
        out.sort_by_key(|s| s.time);
        Ok(out)
    }

    fn restore(&self, repo: &Repo, snapshot: &str, target: &Path) -> Result<(), BackupError> {
        self.opens(repo)?;
        copy_into(&self.store.join(snapshot), target, &[]);
        Ok(())
    }

    fn dump_into(
        &self,
        _repo: &Repo,
        _snapshot: &str,
        _file: &str,
        _consumer: &mut std::process::Command,
    ) -> Result<(), BackupError> {
        Ok(())
    }

    fn forget(&self, _repo: &Repo, _retention: &Retention) -> Result<usize, BackupError> {
        Ok(0)
    }

    fn read_file(
        &self,
        repo: &Repo,
        snapshot: &str,
        path: &Path,
        max: u64,
    ) -> Result<Option<String>, BackupError> {
        self.opens(repo)?;
        let rel = path.strip_prefix("/").unwrap();
        match std::fs::read_to_string(self.store.join(snapshot).join(rel)) {
            Ok(t) if t.len() as u64 > max => Err(BackupError::Invalid("too large".into())),
            Ok(t) => Ok(Some(t)),
            Err(_) => Ok(None),
        }
    }
}

/// The step `status.json` shows now.
fn step_in(status_dir: &Path) -> String {
    Status::load(status_dir)
        .ok()
        .and_then(|s| s.running)
        .map(|r| r.step)
        .unwrap_or_default()
}

/// The system: every call logged with the step the status showed at that moment.
struct FakeHost {
    status_dir: PathBuf,
    calls: RefCell<Vec<String>>,
    mounts: RefCell<Vec<PathBuf>>,
    stuck: RefCell<Vec<PathBuf>>,
    fail_stop: Cell<bool>,
    tailscale: Cell<bool>,
}

impl FakeHost {
    fn new(status_dir: PathBuf) -> Self {
        Self {
            status_dir,
            calls: RefCell::default(),
            mounts: RefCell::default(),
            stuck: RefCell::default(),
            fail_stop: Cell::new(false),
            tailscale: Cell::new(false),
        }
    }

    fn log(&self, what: &str) {
        let step = step_in(&self.status_dir);
        self.calls.borrow_mut().push(format!("{what} @ {step}"));
    }

    fn calls(&self) -> Vec<String> {
        self.calls.borrow().clone()
    }
}

impl Host for FakeHost {
    fn unit_active(&self, unit: &str) -> bool {
        unit == "melissa-tailscaled.service" && self.tailscale.get()
    }
    fn tailscale_logout(&self) -> Result<(), String> {
        self.log("tailscale logout");
        Ok(())
    }
    fn stop_units(&self, units: &[&str]) -> Result<(), String> {
        self.log(&format!("stop {}", units.join(" ")));
        if self.fail_stop.get() {
            Err("systemctl failed".into())
        } else {
            Ok(())
        }
    }
    fn own_cgroup(&self) -> Option<String> {
        Some("/system.slice/melissa-backup.service".into())
    }
    fn kill_cgroup(&self, _cgroup: &str) {}
    fn kill_shims(&self) {
        self.log("kill leftovers");
    }
    fn mounts(&self) -> Result<Vec<PathBuf>, String> {
        Ok(self.mounts.borrow().clone())
    }
    fn unmount(&self, path: &Path) -> Result<(), String> {
        if self.stuck.borrow().iter().any(|s| s == path) {
            return Err("busy".into());
        }
        self.mounts.borrow_mut().retain(|m| m != path);
        Ok(())
    }
    fn journal_detach(&self) -> Result<(), String> {
        Ok(())
    }
    fn journal_attach(&self) {}
    fn restore_layout(&self) -> Result<(), String> {
        Ok(())
    }
    fn start_units(&self, units: &[&str]) -> Result<(), String> {
        self.log(&format!("start {}", units.join(" ")));
        Ok(())
    }
    fn sleep(&self, _d: Duration) {}
}

/// A cluster whose apps are a map; `app` is logged with the step at that moment.
struct FakeCluster {
    status_dir: PathBuf,
    apps: RefCell<BTreeMap<String, AppInfo>>,
    calls: RefCell<Vec<String>>,
}

impl Cluster for FakeCluster {
    fn apps(&self) -> Result<Vec<String>, BackupError> {
        Ok(self.apps.borrow().keys().cloned().collect())
    }
    fn app(&self, app: &str) -> Result<Option<AppInfo>, BackupError> {
        let step = step_in(&self.status_dir);
        self.calls.borrow_mut().push(format!("app {app} @ {step}"));
        Ok(self.apps.borrow().get(app).cloned())
    }
    fn secrets(&self, _app: &str, _names: &[String]) -> Result<Vec<SecretData>, BackupError> {
        Ok(vec![])
    }
    fn apply_secrets(&self, _app: &str, _s: &[SecretData]) -> Result<(), BackupError> {
        Ok(())
    }
    fn scale(&self, _app: &str, _replicas: i32) -> Result<(), BackupError> {
        Ok(())
    }
    fn wait_stopped(&self, _app: &str, _t: Duration) -> Result<(), BackupError> {
        Ok(())
    }
    fn ready_pod(&self, app: &str, _c: &str, _t: Duration) -> Result<Option<String>, BackupError> {
        Ok(Some(format!("{app}-pod")))
    }
    fn exec_argv(&self, _a: &str, _p: &str, _c: &str, command: &[String], _s: bool) -> Vec<String> {
        command.to_vec()
    }
}

fn app_info(root: &Path, name: &str) -> AppInfo {
    let spec = serde_json::json!({
        "description": "An app",
        "containers": [{"name": "web", "image": "ghcr.io/example/app:1.0",
                        "mounts": [{"volume": "data", "path": "/data"}]}],
        "volumes": [{"name": "data", "size": "1Gi"}],
    });
    AppInfo {
        app: name.into(),
        spec_text: Some(spec.to_string()),
        labels: BTreeMap::new(),
        annotations: BTreeMap::new(),
        replicas: 1,
        volumes: vec![Volume {
            volume: "data".into(),
            pvc: format!("{name}-data"),
            path: volume_path(root, name),
        }],
    }
}

fn volume_path(root: &Path, app: &str) -> PathBuf {
    at(root, crate::apps::LOCAL_PATH_ROOT).join(format!("pvc-{app}-data"))
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// Melissa's state, k3s's directory, Tailscale's state and the cluster's settings.
fn device_fixture(root: &Path) {
    write(&root.join("var/lib/melissa/device.json"), "dev-1");
    let etc = root.join("var/lib/melissa-container/etc-melissa");
    write(&etc.join("providers.toml"), "[old]");
    write(&etc.join("server.toml"), "[this install]");
    write(&etc.join("cluster.toml"), "role = 'agent'");
    write(
        &root.join("var/lib/melissa-tailscale/tailscaled.state"),
        "node key",
    );
    write(&root.join("var/lib/rancher/k3s/server/token"), "K10::old");
}

fn device<'a>(root: &Path, engine: &'a FakeEngine) -> Device<'a> {
    let mut d = Device::new(root, engine);
    d.require_mounted = false;
    d.cluster_wait = Duration::ZERO;
    d
}

/// Set up an encrypted drive at `<root>/run/melissa-backup/usb1`.
fn set_up(d: &Device<'_>, root: &Path) -> PathBuf {
    let drive = at(root, DRIVES_DIR).join("usb1");
    std::fs::create_dir_all(&drive).unwrap();
    d.handle(&Request::Config(ConfigRequest {
        target: Some(drive.clone()),
        ..Default::default()
    }))
    .unwrap();
    d.handle(&Request::Init).unwrap();
    drive
}

/// Captures what `tracing` writes.
#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl Write for Captured {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

// --- the list -----------------------------------------------------------------------------------

#[test]
fn a_run_writes_the_list_with_the_release_and_list_writes_it_again() {
    let root = scratch("run-list");
    device_fixture(&root);
    let engine = FakeEngine::new(root.join("store"));
    let mut d = device(&root, &engine);
    d.melissa_version = Some("0.4.0".into());
    set_up(&d, &root);
    d.handle(&Request::Run).unwrap();
    let list = load_snapshots(&d.status_dir()).unwrap().expect("a list");
    assert_eq!(list.runs.len(), 1);
    let run = &list.runs[0];
    assert!(run.state && run.complete, "{run:?}");
    assert_eq!(run.melissa_version.as_deref(), Some("0.4.0"));
    assert!(run.bytes > 0);
    // Every snapshot of the run has the release and the run's app count.
    for s in engine.snaps.borrow().iter() {
        assert!(s.tags.contains(&"melissa-version:0.4.0".into()), "{s:?}");
        assert!(s.tags.contains(&"melissa-apps:0".into()), "{s:?}");
    }
    std::fs::remove_file(d.status_dir().join(crate::snapshots::SNAPSHOTS_FILE)).unwrap();
    d.handle(&Request::List).unwrap();
    assert_eq!(
        load_snapshots(&d.status_dir()).unwrap().unwrap().runs.len(),
        1
    );
}

// --- adopt --------------------------------------------------------------------------------------

#[test]
fn adopting_a_drive_checks_the_key_limits_tries_and_never_leaks_it() {
    let old_root = scratch("adopt-old");
    device_fixture(&old_root);
    let engine = FakeEngine::new(old_root.join("store"));
    let old = device(&old_root, &engine);
    let old_drive = set_up(&old, &old_root);
    let key = RecoveryKey::load(&old.config_dir().join(KEY_FILE))
        .unwrap()
        .unwrap();
    old.handle(&Request::Run).unwrap();
    let wrong = RecoveryKey::from_entropy(&[1; 20]);

    // A wrong key on a device that is set up leaves its key and settings alone.
    let before = old.config().unwrap();
    let o = old.adopt_request(
        &AdoptRequest {
            target: old_drive.clone(),
            key: Some(wrong.expose().into()),
        },
        crate::now(),
    );
    assert_eq!(o.error, Some(AdoptError::WrongKey));
    assert_eq!(old.config().unwrap(), before);
    assert_eq!(
        RecoveryKey::load(&old.config_dir().join(KEY_FILE)).unwrap(),
        Some(key.clone())
    );
    assert!(!old.config_dir().join("key.adopting").exists());

    // The drive goes to a new device.
    let root = scratch("adopt-new");
    let drive = at(&root, DRIVES_DIR).join("usb1");
    std::fs::create_dir_all(drive.parent().unwrap()).unwrap();
    std::fs::rename(&old_drive, &drive).unwrap();
    let d = device(&root, &engine);
    let req_dir = d.request_dir();
    std::fs::create_dir_all(&req_dir).unwrap();
    let audit = root.join("audit.jsonl");
    let requester = Requester::new(&req_dir, d.status_dir(), Some(AuditLog::new(&audit)));
    *engine.watch.borrow_mut() = Some(req_dir.join(ADOPT_REQUEST));

    // Through the request file and the unit, with a wrong key, the journal captured.
    let logs = Captured::default();
    let writer = logs.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || writer.clone())
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .finish();
    let wrong_req = AdoptRequest {
        target: drive.clone(),
        key: Some(wrong.expose().into()),
    };
    tracing::subscriber::with_default(subscriber, || {
        requester
            .ask(&Request::Adopt(wrong_req.clone()), "owner")
            .unwrap();
        d.unit(&jiff::Zoned::now()).unwrap();
    });
    // The request file went before the key was tried.
    assert_eq!(
        engine
            .calls
            .borrow()
            .iter()
            .filter(|c| c.contains("still there"))
            .count(),
        0,
        "{:?}",
        engine.calls.borrow()
    );
    assert!(!req_dir.join(ADOPT_REQUEST).exists());
    let s = Status::load(&d.status_dir()).unwrap();
    let last = s.last_adopt.clone().unwrap();
    assert!(!last.ok);
    assert_eq!(last.error, Some(AdoptError::WrongKey));
    assert!(last.message.is_some());
    // The key is nowhere: status, audit, journal (also not without its dashes).
    let journal = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
    assert!(journal.contains("adopting"), "{journal}");
    for text in [
        read(&d.status_dir().join(crate::status::STATUS_FILE)),
        read(&audit),
        journal,
    ] {
        for k in [&wrong, &key] {
            assert!(!text.contains(k.expose()), "{text}");
            assert!(!text.contains(&k.expose().replace('-', "")), "{text}");
            assert!(!text.contains(&k.expose()[..9]), "{text}");
        }
    }
    // Nothing changed on this device.
    assert_eq!(d.config().unwrap().target, None);
    assert!(!d.config_dir().join(KEY_FILE).exists());

    // Four more wrong keys reach the limit; the sixth isn't even tried, nor is the right one.
    let t0 = crate::now();
    for i in 1..i64::try_from(MAX_WRONG_KEYS).unwrap() {
        let o = d.adopt_request(&wrong_req, t0 + i);
        assert_eq!(o.error, Some(AdoptError::WrongKey));
    }
    let tried = engine.repo_id_calls();
    let o = d.adopt_request(&wrong_req, t0 + 10);
    assert_eq!(o.error, Some(AdoptError::RateLimited));
    let until = o.retry_after.unwrap();
    assert!(until > t0 && until <= t0 + WRONG_KEY_WINDOW, "{until}");
    let right = AdoptRequest {
        target: drive.clone(),
        key: Some(key.expose().to_lowercase().replace('-', " ")),
    };
    assert_eq!(
        d.adopt_request(&right, t0 + 11).error,
        Some(AdoptError::RateLimited)
    );
    assert_eq!(engine.repo_id_calls(), tried, "not tried while limited");
    let attempts = d.config_dir().join(ATTEMPTS_FILE);
    use std::os::unix::fs::MetadataExt;
    assert_eq!(attempts.metadata().unwrap().mode() & 0o777, 0o600);
    assert!(!read(&attempts).contains(key.expose()));

    // Typos and a missing key are wrong keys too, without asking restic.
    let window_over = t0 + WRONG_KEY_WINDOW + 20;
    for typed in [Some("not a key"), None] {
        let o = d.adopt_request(
            &AdoptRequest {
                target: drive.clone(),
                key: typed.map(str::to_string),
            },
            window_over,
        );
        assert_eq!(o.error, Some(AdoptError::WrongKey));
        assert!(!o.message.unwrap().contains("not a key"));
    }
    assert_eq!(engine.repo_id_calls(), tried);

    // Once the window has passed, the right key works (and clears the count).
    let o = d.adopt_request(&right, window_over);
    assert!(o.ok, "{o:?}");
    assert!(!attempts.exists());
    // Through the unit: the list of runs is written too.
    requester.ask(&Request::Adopt(right), "owner").unwrap();
    d.unit(&jiff::Zoned::now()).unwrap();
    let s = Status::load(&d.status_dir()).unwrap();
    assert!(s.last_adopt.unwrap().ok);
    assert!(s.ready);
    let c = d.config().unwrap();
    assert_eq!(c.target.as_deref(), Some(drive.as_path()));
    assert_eq!(c.repo_id.as_deref(), Some("repo-1"));
    assert_eq!(
        RecoveryKey::load(&d.config_dir().join(KEY_FILE)).unwrap(),
        Some(key)
    );
    let list = load_snapshots(&d.status_dir()).unwrap().expect("a list");
    assert_eq!(list.runs.len(), 1);
    // Adopting never wrote to the drive.
    let on_drive: Vec<String> = std::fs::read_dir(&drive)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(on_drive.len(), 2, "{on_drive:?}");
}

#[test]
fn adopting_says_what_is_wrong_with_the_drive() {
    let root = scratch("adopt-drive");
    let engine = FakeEngine::new(root.join("store"));
    let d = device(&root, &engine);
    let drives = at(&root, DRIVES_DIR);
    std::fs::create_dir_all(drives.join("empty")).unwrap();
    for (target, error) in [
        (drives.join("empty"), AdoptError::NotMelissa),
        (drives.join("gone"), AdoptError::DriveMissing),
        (PathBuf::from("/etc"), AdoptError::Other),
        (drives.join("a/../../x"), AdoptError::Other),
    ] {
        let o = d.adopt_request(
            &AdoptRequest {
                target: target.clone(),
                key: None,
            },
            crate::now(),
        );
        assert_eq!(o.error, Some(error), "{target:?}: {o:?}");
    }
    assert_eq!(engine.repo_id_calls(), 0);
}

/// Someone with the drive puts an unencrypted repository and a marker saying "not encrypted"
/// on it: adopt never ignores a typed key, never turns this device's encryption off and never
/// removes its key.
#[test]
fn a_tampered_marker_never_turns_encryption_off() {
    let root = scratch("adopt-downgrade");
    let engine = FakeEngine::new(root.join("store"));
    let d = device(&root, &engine);
    let drive = set_up(&d, &root);
    let key = RecoveryKey::load(&d.config_dir().join(KEY_FILE))
        .unwrap()
        .unwrap();
    let before = d.config().unwrap();
    assert!(before.encrypted);
    // The attacker's repository opens without a password; the marker says so.
    *engine.key.borrow_mut() = None;
    let m = crate::marker::read(&drive).unwrap().unwrap();
    crate::marker::write(&drive, &crate::marker::Marker::new(&m.repo_id, false)).unwrap();

    for typed in [Some(key.expose().to_string()), None] {
        let o = d.adopt_request(
            &AdoptRequest {
                target: drive.clone(),
                key: typed.clone(),
            },
            crate::now(),
        );
        assert!(!o.ok, "{typed:?}: {o:?}");
        assert_eq!(d.config().unwrap(), before, "{typed:?}");
        assert_eq!(
            RecoveryKey::load(&d.config_dir().join(KEY_FILE)).unwrap(),
            Some(key.clone()),
            "{typed:?}"
        );
    }
    // Directly too.
    let mut c = before.clone();
    assert!(d.adopt(&mut c, Some(key.clone())).is_err());
    assert!(d.adopt(&mut c, None).is_err());
    assert_eq!(d.config().unwrap(), before);

    // A new device without encrypted backups may use an unencrypted drive (no key typed).
    let root2 = scratch("adopt-plain-new");
    let d2 = device(&root2, &engine);
    let drive2 = at(&root2, DRIVES_DIR).join("usb1");
    std::fs::create_dir_all(drive2.parent().unwrap()).unwrap();
    std::fs::rename(&drive, &drive2).unwrap();
    let o = d2.adopt_request(
        &AdoptRequest {
            target: drive2,
            key: None,
        },
        crate::now(),
    );
    assert!(o.ok, "{o:?}");
    assert!(!d2.config().unwrap().encrypted);
}

// --- restore everything -------------------------------------------------------------------------

/// A device with two apps, backed up (release 0.4.0), then changed.
fn backed_up<'a>(
    root: &Path,
    engine: &'a FakeEngine,
    cluster: &'a FakeCluster,
    host: &'a FakeHost,
) -> Device<'a> {
    backed_up_with(root, engine, cluster, host, true)
}

/// State files of [`backed_up_with`] (below `/var/lib/melissa`): the first four are chats and
/// files (an unencrypted restore brings them back), the rest start fresh.
const PLAIN_FIXTURE: &[&str] = &[
    "lead/transcript.jsonl",
    "agents/d-1.a2/transcript.jsonl",
    "threads/a__b.jsonl",
    "files/boxes/box1/notes.txt",
    "lead/backend.json",
    "agents/registry.json",
    "permissions.json",
    "schedules.json",
    "agent-users.json",
    "work/lead/CLAUDE.md",
];

fn backed_up_with<'a>(
    root: &Path,
    engine: &'a FakeEngine,
    cluster: &'a FakeCluster,
    host: &'a FakeHost,
    encrypted: bool,
) -> Device<'a> {
    device_fixture(root);
    let etc = root.join("var/lib/melissa-container/etc-melissa");
    let changing = |when: &str| {
        let state = root.join("var/lib/melissa");
        write(&state.join("auth/users.json"), &format!("people {when}"));
        write(&etc.join("providers.toml"), &format!("[providers {when}]"));
        write(&etc.join("ui.toml"), &format!("[ui {when}]"));
        for f in PLAIN_FIXTURE {
            write(&state.join(f), &format!("{f} {when}"));
        }
    };
    changing("then");
    for app in ["notes", "wiki"] {
        write(
            &volume_path(root, app).join("data.txt"),
            &format!("{app} v1"),
        );
        cluster
            .apps
            .borrow_mut()
            .insert(app.into(), app_info(root, app));
    }
    let mut d = device(root, engine);
    d.cluster = Some(cluster);
    d.host = Some(host);
    d.melissa_version = Some("0.4.0".into());
    if encrypted {
        set_up(&d, root);
    } else {
        let drive = at(root, DRIVES_DIR).join("usb1");
        std::fs::create_dir_all(&drive).unwrap();
        d.handle(&Request::Config(ConfigRequest {
            target: Some(drive),
            encrypted: Some(false),
            ..Default::default()
        }))
        .unwrap();
        d.handle(&Request::Init).unwrap();
    }
    d.handle(&Request::Run).unwrap();
    // Afterwards: the device changes, and one app is not on the (fresh) cluster.
    changing("now");
    write(&root.join("var/lib/melissa/device.json"), "dev-2");
    write(&volume_path(root, "notes").join("data.txt"), "notes v2");
    cluster.apps.borrow_mut().remove("wiki");
    cluster.calls.borrow_mut().clear();
    d
}

fn harness(name: &str) -> (PathBuf, FakeEngine, FakeCluster, FakeHost) {
    let root = scratch(name);
    let status_dir = at(&root, crate::STATUS_DIR);
    let engine = FakeEngine::new(root.join("store"));
    let cluster = FakeCluster {
        status_dir: status_dir.clone(),
        apps: RefCell::default(),
        calls: RefCell::default(),
    };
    (root, engine, cluster, FakeHost::new(status_dir))
}

#[test]
fn everything_is_restored_in_order_with_a_fresh_cluster() {
    let (root, engine, cluster, host) = harness("restore-all");
    let d = backed_up(&root, &engine, &cluster, &host);
    host.tailscale.set(true);
    let report = d.restore_all(None, false, "owner");

    let items: Vec<&str> = report.items.iter().map(|i| i.item.as_str()).collect();
    assert_eq!(
        items,
        ["item:state", "cluster", "start", "app:notes", "app:wiki"],
        "{report:#?}"
    );
    assert!(report.items[..4].iter().all(|i| i.ok), "{report:#?}");
    assert_eq!(report.items[4].message.as_deref(), Some(NOT_INSTALLED));
    assert!(!report.ok && report.error.is_none());
    assert_eq!(report.trigger, "owner");
    // The app the fresh cluster lacks is offered for reinstalling, with its checked spec.
    let list = crate::reinstall::load_reinstall(&d.status_dir())
        .unwrap()
        .unwrap();
    let names: Vec<&str> = list.apps.iter().map(|a| a.name.as_str()).collect();
    assert_eq!(names, ["wiki"]);
    assert!(melissa_appspec::AppSpec::from_text(&list.apps[0].spec).is_ok());
    assert!(list.time > 0 && list.left_out.is_empty());
    assert_eq!(
        host.calls(),
        [
            // Tailscale stays signed in until the restored state is in place.
            "stop melissa-server.service melissa-kubeconfig.service k3s.service \
             @ stopping Melissa",
            "kill leftovers @ stopping Melissa",
            "tailscale logout @ restoring Melissa's settings and data",
            "stop melissa-tailscaled.service @ restoring Melissa's settings and data",
            "start melissa-app-access.service k3s.service melissa-kubeconfig.service \
             @ starting a fresh cluster",
            "start melissa-server.service melissa-tailscaled.service @ starting Melissa",
        ]
    );
    assert_eq!(
        *cluster.calls.borrow(),
        [
            "app notes @ restoring app notes",
            // (the app restore looks at it once more)
            "app notes @ restoring app notes",
            "app wiki @ restoring app wiki"
        ]
    );
    assert_eq!(step_in(&d.status_dir()), whole::STEP_DONE);
    // Melissa's state is the backup's; this install's own file stays.
    assert_eq!(read(&root.join("var/lib/melissa/device.json")), "dev-1");
    let etc = root.join("var/lib/melissa-container/etc-melissa");
    assert_eq!(read(&etc.join("server.toml")), "[this install]");
    // A fresh cluster and Tailscale identity; the old cluster kept aside for seven days.
    assert!(!etc.join("cluster.toml").exists());
    assert!(!root.join("var/lib/melissa-tailscale").exists());
    assert!(!root.join("var/lib/rancher/k3s/server").exists());
    let aside: Vec<String> = std::fs::read_dir(root.join("var/lib/rancher"))
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        aside.iter().any(|n| n.starts_with("k3s.pre-restore-")),
        "{aside:?}"
    );
    // The installed app has the backup's data.
    assert_eq!(
        read(&volume_path(&root, "notes").join("data.txt")),
        "notes v1"
    );
    assert!(!d.config_dir().join(MARKER_FILE).exists());

    // Through the request: recorded as the last restore, nothing running.
    d.handle(&Request::RestoreAll {
        at: None,
        unencrypted: false,
    })
    .unwrap();
    let s = Status::load(&d.status_dir()).unwrap();
    assert!(s.running.is_none());
    assert_eq!(s.last_restore.unwrap().items.len(), 5);
}

#[test]
fn a_tampered_app_json_is_never_offered_for_reinstalling() {
    let (root, engine, cluster, host) = harness("restore-all-tampered");
    let d = backed_up(&root, &engine, &cluster, &host);
    // Every copy of wiki's app.json on the "drive": a spec that isn't one, a path outside.
    let mut n = 0;
    for snap in std::fs::read_dir(root.join("store")).unwrap().flatten() {
        let rel = d.app_meta_dir("wiki").join(crate::apps::EXPORT_FILE);
        let f = snap.path().join(rel.strip_prefix("/").unwrap());
        if f.exists() {
            let mut v: serde_json::Value = serde_json::from_str(&read(&f)).unwrap();
            v["spec"] = serde_json::json!("{\"containers\": \"rm -rf /\"}");
            std::fs::write(&f, v.to_string()).unwrap();
            n += 1;
        }
    }
    assert!(n > 0, "the fixture holds wiki's app.json");
    d.restore_all(None, false, "owner");
    let list = crate::reinstall::load_reinstall(&d.status_dir())
        .unwrap()
        .unwrap();
    assert!(list.apps.is_empty());
    assert_eq!(list.left_out.len(), 1);
    assert_eq!(list.left_out[0].name, "wiki");
}

/// Backups that aren't encrypted: refused without the owner's explicit yes; with it, the
/// device keeps its own people, passwords, sessions and AI provider settings.
#[test]
fn an_unencrypted_backup_needs_a_yes_and_never_brings_sign_ins() {
    let (root, engine, cluster, host) = harness("restore-all-plain");
    let d = backed_up_with(&root, &engine, &cluster, &host, false);
    let report = d.restore_all(None, false, "owner");
    assert_eq!(report.error.as_deref(), Some(whole::PLAIN_NOT_CONFIRMED));
    assert!(host.calls().is_empty(), "nothing stopped");

    let report = d.restore_all(None, true, "owner");
    assert!(report.error.is_none(), "{report:#?}");
    assert!(report.items[0]
        .message
        .as_deref()
        .is_some_and(|m| m.contains("only the chats and files")));
    // Only chats and files are the backup's (PLAN Q113 (e)); everything else is this
    // device's: sign-ins, providers, permissions, schedules, agents, device settings.
    let state = root.join("var/lib/melissa");
    for (i, f) in PLAIN_FIXTURE.iter().enumerate() {
        let want = if i < 4 { "then" } else { "now" };
        assert_eq!(read(&state.join(f)), format!("{f} {want}"), "{f}");
    }
    assert_eq!(read(&state.join("device.json")), "dev-2");
    assert_eq!(read(&state.join("auth/users.json")), "people now");
    let etc = root.join("var/lib/melissa-container/etc-melissa");
    assert_eq!(read(&etc.join("providers.toml")), "[providers now]");
    assert_eq!(read(&etc.join("ui.toml")), "[ui now]");
    // Every conversation whose chat came back counts as tainted.
    for conv in ["lead", "agents/d-1.a2"] {
        assert!(
            state.join(conv).join(super::TAINT_MARKER).is_file(),
            "{conv}"
        );
    }
    // What it replaced is kept as a safety copy (the chats as they were on this device).
    let copies: Vec<PathBuf> = std::fs::read_dir(state.parent().unwrap())
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.to_string_lossy().contains("melissa.pre-restore-"))
        .collect();
    assert_eq!(copies.len(), 1, "{copies:?}");
    assert_eq!(
        read(&copies[0].join("lead/transcript.jsonl")),
        "lead/transcript.jsonl now"
    );
    // etc-melissa is untouched: no safety copy of it.
    assert!(!std::fs::read_dir(etc.parent().unwrap())
        .unwrap()
        .flatten()
        .any(|e| e
            .file_name()
            .to_string_lossy()
            .contains("etc-melissa.pre-restore-")));
    // The list for re-installing says the backups aren't encrypted.
    let list = crate::reinstall::load_reinstall(&d.status_dir())
        .unwrap()
        .unwrap();
    assert!(!list.encrypted);

    // An encrypted backup brings them back as they were.
    let (root, engine, cluster, host) = harness("restore-all-sealed");
    let d = backed_up(&root, &engine, &cluster, &host);
    assert!(d.restore_all(None, false, "owner").error.is_none());
    let state = root.join("var/lib/melissa");
    assert_eq!(read(&state.join("auth/users.json")), "people then");
    for f in PLAIN_FIXTURE {
        assert_eq!(read(&state.join(f)), format!("{f} then"), "{f}");
    }
    assert!(!state.join("lead").join(super::TAINT_MARKER).exists());
}

/// The state is downloaded and checked before anything stops: a backup whose state holds a
/// symlink changes nothing on the device.
#[test]
fn a_bad_state_backup_is_refused_before_anything_stops() {
    let (root, engine, cluster, host) = harness("restore-all-link");
    let d = backed_up(&root, &engine, &cluster, &host);
    let mut n = 0;
    for snap in std::fs::read_dir(root.join("store")).unwrap().flatten() {
        let live = root.join("var/lib/melissa");
        let dir = snap.path().join(live.strip_prefix("/").unwrap());
        if dir.join("device.json").exists() {
            std::os::unix::fs::symlink("/etc/shadow", dir.join("evil")).unwrap();
            n += 1;
        }
    }
    assert!(n > 0);
    let report = d.restore_all(None, false, "owner");
    assert!(
        report
            .error
            .as_deref()
            .is_some_and(|e| e.contains("symlink")),
        "{report:#?}"
    );
    assert!(host.calls().is_empty(), "{:?}", host.calls());
    assert_eq!(read(&root.join("var/lib/melissa/device.json")), "dev-2");
    assert!(!d.config_dir().join(MARKER_FILE).exists());
}

/// A state directory that can't be swapped in puts the ones before it back.
#[test]
fn a_failed_second_swap_rolls_back_the_first() {
    let (root, engine, cluster, host) = harness("restore-all-rollback");
    let d = backed_up(&root, &engine, &cluster, &host);
    // The second state directory is a symlink now: never replaced.
    let state = crate::inventory::BACKUP_STATE;
    let first = root.join(state[0].trim_start_matches('/'));
    let second = root.join(state[1].trim_start_matches('/'));
    let moved = root.join("elsewhere");
    std::fs::rename(&second, &moved).unwrap();
    std::os::unix::fs::symlink(&moved, &second).unwrap();
    let before: Vec<String> = std::fs::read_dir(&first)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    let report = d.restore_all(None, false, "owner");
    assert!(report.error.is_some(), "{report:#?}");
    let state = report
        .items
        .iter()
        .find(|i| i.item == super::STATE_TAG)
        .unwrap();
    assert!(!state.ok);
    // The first directory is this device's again, with nothing left beside it.
    let mut after: Vec<String> = std::fs::read_dir(&first)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    after.sort();
    let mut before = before;
    before.sort();
    assert_eq!(after, before);
    assert_eq!(read(&root.join("var/lib/melissa/device.json")), "dev-2");
    let parent = first.parent().unwrap();
    assert!(!std::fs::read_dir(parent)
        .unwrap()
        .flatten()
        .any(|e| e.file_name().to_string_lossy().contains(".pre-restore-")));
    // Tailscale was never logged out; Melissa started again.
    assert!(!host.calls().iter().any(|c| c.contains("tailscale logout")));
    assert!(host
        .calls()
        .last()
        .unwrap()
        .contains("melissa-server.service @ starting Melissa"));
}

#[test]
fn a_newer_backup_or_one_without_melissa_is_refused_before_anything_stops() {
    let (root, engine, cluster, host) = harness("restore-all-refused");
    let mut d = backed_up(&root, &engine, &cluster, &host);
    d.melissa_version = Some("0.3.9".into());
    let report = d.restore_all(None, false, "owner");
    assert!(
        report.error.as_deref().is_some_and(|e| e.contains("newer")),
        "{report:#?}"
    );
    // A run with only an app, and a run that doesn't exist.
    d.melissa_version = Some("0.4.0".into());
    engine.add(1_000, &["app:notes", "part:files"]);
    let report = d.restore_all(Some(1_000), false, "owner");
    assert!(
        report
            .error
            .as_deref()
            .is_some_and(|e| e.contains("settings and data")),
        "{report:#?}"
    );
    assert!(d.restore_all(Some(77), false, "owner").error.is_some());
    assert!(host.calls().is_empty(), "{:?}", host.calls());
    assert_eq!(read(&root.join("var/lib/melissa/device.json")), "dev-2");

    // An unknown release on either side is allowed, and said.
    d.melissa_version = None;
    let report = d.restore_all(None, false, "owner");
    assert!(report.error.is_none(), "{report:#?}");
    assert!(report.items[0]
        .message
        .as_deref()
        .is_some_and(|m| m.contains("unknown")));
}

#[test]
fn melissa_is_started_again_whatever_fails() {
    // Stopping fails.
    let (root, engine, cluster, host) = harness("restore-all-stop");
    let d = backed_up(&root, &engine, &cluster, &host);
    host.fail_stop.set(true);
    let report = d.restore_all(None, false, "owner");
    assert!(report
        .error
        .as_deref()
        .is_some_and(|e| e.contains("stopping")));
    let calls = host.calls();
    assert_eq!(
        calls.last().unwrap(),
        "start melissa-app-access.service k3s.service melissa-kubeconfig.service \
         melissa-server.service @ starting Melissa"
    );
    assert_eq!(read(&root.join("var/lib/melissa/device.json")), "dev-2");
    assert!(!d.config_dir().join(MARKER_FILE).exists());

    // Something of k3s's stays mounted: the old cluster stays, Melissa starts again.
    let (root, engine, cluster, host) = harness("restore-all-mount");
    let d = backed_up(&root, &engine, &cluster, &host);
    let mount = root.join("var/lib/rancher/k3s/agent/containerd/x");
    host.mounts.borrow_mut().push(mount.clone());
    host.stuck.borrow_mut().push(mount);
    let report = d.restore_all(None, false, "owner");
    assert!(report.error.is_some(), "{report:#?}");
    let cluster_item = report.items.iter().find(|i| i.item == "cluster").unwrap();
    assert!(!cluster_item.ok);
    assert!(root.join("var/lib/rancher/k3s/server/token").exists());
    assert!(host
        .calls()
        .last()
        .unwrap()
        .contains("melissa-server.service @ starting Melissa"));
    assert!(cluster.calls.borrow().is_empty(), "no app restored");
}

#[test]
fn a_restore_cut_short_starts_melissa_at_the_next_start() {
    let (root, engine, _cluster, host) = harness("restore-all-killed");
    let mut d = device(&root, &engine);
    d.host = Some(&host);
    write(
        &d.config_dir().join(MARKER_FILE),
        r#"{"started": 5, "time": 4}"#,
    );
    let _lock = d.begin().unwrap();
    assert_eq!(
        host.calls(),
        [
            "start melissa-app-access.service k3s.service melissa-kubeconfig.service \
          melissa-server.service @ "
        ]
    );
    assert!(!d.config_dir().join(MARKER_FILE).exists());
    let s = Status::load(&d.status_dir()).unwrap();
    let r = s.last_restore.unwrap();
    assert!(!r.ok && r.error.unwrap().contains("cut short"));
    assert_eq!(r.started, 5);
}
