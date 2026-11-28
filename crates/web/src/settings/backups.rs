//! Settings → Backups (owner design "Draft — Backups", 2026-11-28; docs/design/BACKUPS-2026-11-28.md).
//!
//! The server never backs anything up itself (the privilege split): it leaves fixed-name request
//! files for root's `melissa-backup.service` in `backup-request` (`melissa_backup::request`) and
//! reads root's `status.json` (and, once, the new recovery key) from `backup-status`; drives come
//! from the host helper's `drives.json` (`melissa_hoststatus`), chosen with an empty
//! `backup-drive-use-<uuid>` file in the update request directory. Every request is checked here
//! against what Melissa listed (a listed, usable drive id; an app name from the last backup; the
//! typed word), and again by root and the host helper, which act on names only.
//!
//! What the page shows follows the real state, so setup resumes by itself:
//! 1. **Drive**: no backup drive yet (or "Change drive"): the drives as radio rows, the ones that
//!    can't be used disabled with the reason. Choosing one asks the host helper to mount it.
//! 2. **Encryption**: the drive is there but has no backups of this device: encryption on by
//!    default; Continue asks root to set the drive up (`config.json` + `init`). With encryption
//!    the recovery key is shown once (larger, Copy, Download) until "I saved the recovery key"
//!    sends `ack-key`.
//! 3. **Schedule**: set up, never backed up: When (Updates' pattern) and Keep; "Turn on backups"
//!    saves them and starts the first backup (`run`).
//!
//! Then the status (last backup, next, Back up now with the Updates head bar's busy and disabled
//! states), each app with how it is backed up and its last result, the schedule, encryption, the
//! drive, and Restore (one app, the typed word RESTORE; root keeps the replaced data for 7 days).
//! "Restore everything" and picking an older backup are shown disabled with the reason: root has
//! no request for them yet (PLAN Q113).
//!
//! Routes (owner only, `crate::auth::OWNER_PREFIXES`; restore and the key also need the password
//! again): `GET /settings/backups[?drive=1]`, `GET /ui/settings/backups[?drive=1]` (the region,
//! polled while something runs), `POST /ui/settings/backups/{scan|drive|cancel-drive|encryption|
//! setup|key-saved|start|run|when|keep|restore|withdraw}`, `POST /ui/settings/backups/recovery-key`
//! (the key as a text file) and `.../recovery-key/reveal` (Show, Copy), both same-page only and
//! only until the owner confirmed the key. Every answer is `no-store`.
//!
//! Requests nobody takes (root's unit or the host's helper not running) stop counting after
//! [`PENDING_STALE_SECS`]: the page says who didn't answer and offers to withdraw them. A
//! `running` in the status older than the unit may run is left over from a run that died.

use std::path::{Path as FsPath, PathBuf};

use axum::{
    extract::{Form, Query, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
};
use jiff::Zoned;
use melissa_agent::AuditLog;
use melissa_backup::{
    config::{ConfigRequest, Day, Retention, Schedule, MAX_CONFIG_BYTES},
    request::{Request, Requester, CONFIG_REQUEST},
    snapshots::{
        compare_versions, latest_whole, latest_with_app, load_snapshots, RunInfo, Snapshots,
    },
    status::{Report, Status},
};
use melissa_hoststatus::{Drive, DriveRequest, Drives, Reason};
use melissa_settings::updates::{ago, now_secs, UpdateDay};
use serde::Deserialize;

use super::{
    backup_pages::{
        self as bp, AppRowView, BackupsBody, BackupsView, DriveRowView, DriveStep, EncryptionStep,
        HeadState, KeepView, LastCard, NormalView, RestoreCard, RestoringView, RunChoice,
        ScheduleStep, WhenView,
    },
    pages::Flash,
    updates::{local_now, moment_words, utc_offset, when_words, zoned},
};
use crate::{components::Tone, is_htmx, time_format::Hours, ui::Ui};

/// The word a restore asks for (always the same: app names can be long).
pub(crate) const RESTORE_WORD: &str = "RESTORE";
/// How long a finished restore's result stays on the page.
const RESTORE_SHOWN_SECS: i64 = 86_400;
/// A failed drive request is shown this long.
const DRIVE_FAILURE_SHOWN_SECS: u64 = 600;
/// Ask the host helper to look for drives again when its list is older than this.
const RESCAN_AFTER_SECS: u64 = 300;
/// "Keep" choices: the recent backups (weekly or daily, as the schedule runs) and monthly.
const WEEKLY_KEEP: [u32; 3] = [2, 4, 8];
const DAILY_KEEP: [u32; 2] = [7, 14];
const MONTHLY_KEEP: [u32; 4] = [0, 3, 6, 12];
/// A request root or the host helper hasn't taken for this long is left over (the unit or the
/// helper isn't running): it no longer keeps the page waiting, and the page says so (like
/// Updates, `melissa_settings::updates::PENDING_STALE_SECS`).
const PENDING_STALE_SECS: u64 = melissa_settings::updates::PENDING_STALE_SECS;
/// `status.running` this old is left over from a run that died: the unit is stopped after
/// `TimeoutStartSec=12h` (melissa-backup.service), so no run lasts longer.
const RUNNING_STALE_SECS: i64 = 12 * 3600 + 600;

/// Where Settings → Backups reads and writes (the container's directories; temporary ones in
/// tests). `None` in [`super::SettingsParts`]: not a container install.
#[derive(Debug, Clone)]
pub struct BackupEnv {
    /// Requests for root's backup unit (`melissa_backup::REQUEST_DIR`).
    pub request_dir: PathBuf,
    /// Root's status and the one-time recovery key (`melissa_backup::STATUS_DIR`).
    pub status_dir: PathBuf,
    /// The host helper's drive list (`melissa_hoststatus::DRIVES_FILE`).
    pub drives_file: PathBuf,
    /// Requests for the host helper (`melissa_hoststatus::REQUEST_DIR`).
    pub host_request_dir: PathBuf,
    pub audit: Option<AuditLog>,
    /// Re-installing the apps a whole restore listed ([`reinstall`]).
    pub reinstalls: reinstall::Reinstalls,
}

impl BackupEnv {
    /// This install's, where root's backup unit is (the container); else `None`.
    pub fn system(audit: Option<AuditLog>) -> Option<Self> {
        FsPath::new(melissa_backup::REQUEST_DIR)
            .is_dir()
            .then(|| Self {
                request_dir: melissa_backup::REQUEST_DIR.into(),
                status_dir: melissa_backup::STATUS_DIR.into(),
                drives_file: melissa_hoststatus::DRIVES_FILE.into(),
                host_request_dir: melissa_hoststatus::REQUEST_DIR.into(),
                audit,
                reinstalls: reinstall::Reinstalls::default(),
            })
    }

    /// With the server's deploy path for re-installing a whole restore's apps.
    #[must_use]
    pub fn with_reinstall(mut self, apps: std::sync::Arc<dyn reinstall::AppReinstall>) -> Self {
        self.reinstalls = reinstall::Reinstalls::new(Some(apps));
        self
    }

    fn requester(&self) -> Requester {
        Requester::new(&self.request_dir, &self.status_dir, self.audit.clone())
    }

    /// The names of the requests root hasn't taken yet (not the temporary dot files, not the
    /// left-over ones).
    fn waiting(&self) -> Vec<String> {
        names(&self.request_dir, Age::Fresh)
    }

    /// Requests left over for longer than [`PENDING_STALE_SECS`]: root's and the host
    /// helper's backup ones (the host's directory also holds Updates' requests: not those).
    fn stale(&self) -> Vec<(PathBuf, String)> {
        let mine = names(&self.request_dir, Age::Stale)
            .into_iter()
            .filter(|n| n == CONFIG_REQUEST || Request::from_name(n).is_some())
            .map(|n| (self.request_dir.join(&n), n));
        let host = names(&self.host_request_dir, Age::Stale)
            .into_iter()
            .filter(|n| host_request_name(n))
            .map(|n| (self.host_request_dir.join(&n), n));
        mine.chain(host).collect()
    }

    /// Take back requests nobody answered (and, for Cancel, the drive request): only the
    /// fixed names this page leaves.
    fn withdraw(&self, paths: &[(PathBuf, String)]) -> Result<(), String> {
        for (path, _) in paths {
            match std::fs::remove_file(path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(format!("removing {}: {e}", path.display())),
            }
        }
        Ok(())
    }

    /// The settings change root hasn't taken yet (the server's own file).
    fn pending_config(&self, waiting: &[String]) -> Option<ConfigRequest> {
        if !waiting.iter().any(|n| n == CONFIG_REQUEST) {
            return None;
        }
        let path = self.request_dir.join(CONFIG_REQUEST);
        let meta = std::fs::symlink_metadata(&path).ok()?;
        if !meta.is_file() || meta.len() > MAX_CONFIG_BYTES {
            return None;
        }
        serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
    }

    /// A drive the host helper was asked to use and hasn't answered yet.
    fn drive_waiting(&self) -> Option<String> {
        names(&self.host_request_dir, Age::Fresh)
            .into_iter()
            .find_map(|n| {
                n.strip_prefix("backup-drive-use-")
                    .filter(|id| melissa_hoststatus::valid_id(id))
                    .map(str::to_string)
            })
    }

    /// The drive requests waiting for the host helper (Cancel takes them back).
    fn drive_requests(&self) -> Vec<(PathBuf, String)> {
        names(&self.host_request_dir, Age::Any)
            .into_iter()
            .filter(|n| n.starts_with("backup-drive-use-") && host_request_name(n))
            .map(|n| (self.host_request_dir.join(&n), n))
            .collect()
    }

    fn scan_waiting(&self) -> bool {
        names(&self.host_request_dir, Age::Fresh)
            .iter()
            .any(|n| n == "drives-scan")
    }

    /// Leave a request for the host helper (an empty file; it acts on the name only).
    fn ask_host(&self, r: &DriveRequest) -> Result<(), String> {
        let name = r.file_name().map_err(|e| e.to_string())?;
        let path = self.host_request_dir.join(name);
        std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)
            .map(|_| ())
            .map_err(|e| format!("writing {}: {e}", path.display()))
    }
}

/// The host helper's request names this page leaves.
fn host_request_name(n: &str) -> bool {
    n == "drives-scan"
        || n.strip_prefix("backup-drive-use-")
            .is_some_and(melissa_hoststatus::valid_id)
}

/// Which requests [`names`] lists, by age.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Age {
    /// Younger than [`PENDING_STALE_SECS`] (a time in the future counts as young).
    Fresh,
    /// Older.
    Stale,
    Any,
}

/// Plain file names in `dir` of that age (none when it can't be read).
fn names(dir: &FsPath, age: Age) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let now = std::time::SystemTime::now();
    let fresh = |e: &std::fs::DirEntry| {
        e.metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| now.duration_since(t).ok())
            .is_none_or(|a| a.as_secs() <= PENDING_STALE_SECS)
    };
    let mut out: Vec<String> = entries
        .filter_map(Result::ok)
        .filter(|e| match age {
            Age::Fresh => fresh(e),
            Age::Stale => !fresh(e),
            Age::Any => true,
        })
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| !n.starts_with('.'))
        .collect();
    out.sort();
    out
}

pub(crate) mod first_run;
pub mod reinstall;

// --- What is known now -----------------------------------------------------------------------

/// Everything the page is made from, read once per request (Settings and the first-run
/// restore page).
pub(crate) struct Facts {
    status: Status,
    status_error: Option<String>,
    drives: Option<Drives>,
    drives_error: Option<String>,
    waiting: Vec<String>,
    pending_config: Option<ConfigRequest>,
    drive_waiting: Option<String>,
    scanning: bool,
    /// The one-time recovery key's file is there (its contents are read only when it is
    /// revealed, [`reveal_key`]).
    key_waiting: bool,
    /// Requests nobody took for [`PENDING_STALE_SECS`].
    stale: Vec<(PathBuf, String)>,
    /// Root's list of the backups on the drive (`snapshots.json`, checked on reading: runs
    /// that fail a check are dropped).
    snapshots: Option<Snapshots>,
}

impl Facts {
    fn read(env: &BackupEnv) -> Self {
        let requester = env.requester();
        let (mut status, status_error) = match requester.status() {
            Ok(s) => (s, None),
            Err(e) => (Status::default(), Some(e.to_string())),
        };
        // A run that died (root crashed, the unit was killed) left `running` behind.
        if status
            .running
            .as_ref()
            .is_some_and(|r| melissa_backup::now().saturating_sub(r.started) > RUNNING_STALE_SECS)
        {
            status.running = None;
        }
        let (drives, drives_error) = match melissa_hoststatus::read(&env.drives_file) {
            Ok(d) => (d, None),
            Err(e) => (None, Some(e.to_string())),
        };
        let key_waiting = status.recovery_key_pending
            && std::fs::symlink_metadata(env.status_dir.join(melissa_backup::status::KEY_FILE))
                .is_ok_and(|m| m.is_file());
        let waiting = env.waiting();
        let snapshots = match load_snapshots(&env.status_dir) {
            // Only a list of the repository set up now (an older drive's list is never shown).
            Ok(s) => s.filter(|s| s.repo_id.is_some() && s.repo_id == status.repo_id),
            Err(e) => {
                tracing::warn!("backup list: {e}");
                None
            }
        };
        Self {
            snapshots,
            status,
            status_error,
            drives,
            drives_error,
            pending_config: env.pending_config(&waiting),
            waiting,
            drive_waiting: env.drive_waiting(),
            scanning: env.scan_waiting(),
            key_waiting,
            stale: env.stale(),
        }
    }

    fn asked(&self, name: &str) -> bool {
        self.waiting.iter().any(|n| n == name)
    }

    fn backup_drive(&self) -> Option<&Drive> {
        self.drives.as_ref()?.backup_drive()
    }

    /// The backup drive's target, when the helper reports one Melissa may use.
    fn target(&self) -> Option<PathBuf> {
        self.backup_drive().and_then(Drive::target)
    }

    /// Root's backups are on the backup drive the helper reports.
    fn set_up(&self) -> bool {
        self.status.ready && self.target().is_some() && self.status.target == self.target()
    }

    /// The schedule and retention as they will be (a change root hasn't taken yet counts).
    fn schedule(&self) -> Schedule {
        self.pending_config
            .as_ref()
            .and_then(|c| c.schedule)
            .or(self.status.schedule)
            .unwrap_or_default()
    }

    fn retention(&self) -> Retention {
        self.pending_config
            .as_ref()
            .and_then(|c| c.retention)
            .or(self.status.retention)
            .unwrap_or_default()
    }

    /// A backup runs or was asked for.
    fn backing_up(&self) -> bool {
        self.status
            .running
            .as_ref()
            .is_some_and(|r| r.action == "backup")
            || self.asked("run")
    }

    /// A whole-device restore runs or was asked for: from the run of that time (`None`: the
    /// latest).
    fn restoring_all(&self) -> Option<Option<i64>> {
        if self
            .status
            .running
            .as_ref()
            .is_some_and(|r| r.action == melissa_backup::run::whole::ACTION)
        {
            return Some(None);
        }
        self.waiting
            .iter()
            .find_map(|n| match Request::from_name(n) {
                Some(Request::RestoreAll { at, .. }) => Some(at),
                _ => None,
            })
    }

    /// The run of `at` (latest: `None`, the newest with Melissa's state: root's rule for a
    /// whole restore, [`latest_whole`]) in root's list.
    fn run(&self, at: Option<i64>) -> Option<&RunInfo> {
        let runs = &self.snapshots.as_ref()?.runs;
        match at {
            None => latest_whole(runs),
            Some(t) => runs.iter().find(|r| r.time == t),
        }
    }

    /// The run of `at` for `app` (latest: `None`, the newest that holds it: root's rule for an
    /// app's restore, [`latest_with_app`]).
    fn app_run(&self, app: &str, at: Option<i64>) -> Option<&RunInfo> {
        let runs = &self.snapshots.as_ref()?.runs;
        match at {
            None => latest_with_app(runs, app),
            Some(t) => runs.iter().find(|r| r.time == t),
        }
    }

    /// The app being restored (running or asked for).
    fn restoring(&self) -> Option<String> {
        if let Some(app) = self
            .status
            .running
            .as_ref()
            .and_then(|r| r.action.strip_prefix("restore "))
        {
            return Some(app.to_string());
        }
        self.waiting
            .iter()
            .find_map(|n| match Request::from_name(n) {
                Some(Request::RestoreApp { app, .. }) => Some(app),
                _ => None,
            })
    }
}

/// Which part of setup, or the status, the page shows.
#[derive(Debug, PartialEq, Eq)]
enum Stage {
    Unavailable(&'static str),
    Drive,
    GettingDrive(String),
    Encryption,
    SettingUp,
    Key,
    Schedule,
    Restoring(String),
    /// The whole device is being put back (Melissa stops and starts on the way).
    RestoringAll,
    Normal,
}

fn stage(f: &Facts, change_drive: bool) -> Stage {
    if f.drives.is_none() {
        return Stage::Unavailable(if f.drives_error.is_some() {
            "Melissa couldn't read the host's list of drives. Run install.sh again on the host."
        } else {
            "This host doesn't list its drives for Melissa yet. Run install.sh again on the host."
        });
    }
    if f.status_error.is_some() {
        // Never a setup step or "Off" made up from a status that couldn't be read.
        return Stage::Unavailable(
            "Melissa couldn't read the backup status. Try again in a minute.",
        );
    }
    if let Some(id) = &f.drive_waiting {
        return Stage::GettingDrive(id.clone());
    }
    if f.restoring_all().is_some() {
        return Stage::RestoringAll;
    }
    if let Some(app) = f.restoring() {
        return Stage::Restoring(app);
    }
    if change_drive || f.target().is_none() {
        return Stage::Drive;
    }
    let init_running = f
        .status
        .running
        .as_ref()
        .is_some_and(|r| r.action == "init");
    if init_running || f.asked("init") {
        return Stage::SettingUp;
    }
    if !f.set_up() {
        return Stage::Encryption;
    }
    if f.key_waiting && !f.asked("ack-key") {
        return Stage::Key;
    }
    if f.status.last_backup.is_none() && f.status.running.is_none() && !f.asked("run") {
        return Stage::Schedule;
    }
    Stage::Normal
}

// --- Words -------------------------------------------------------------------------------------

/// "4 TB", "51 GB", "640 MB" (decimal units, like disk makers; a non-breaking space).
pub(crate) fn size_words(bytes: u64) -> String {
    const UNITS: [(u64, &str); 3] = [
        (1_000_000_000_000, "TB"),
        (1_000_000_000, "GB"),
        (1_000_000, "MB"),
    ];
    for (size, unit) in UNITS {
        if bytes >= size {
            let tenths = bytes * 10 / size;
            return if tenths >= 100 || tenths.is_multiple_of(10) {
                format!("{}\u{a0}{unit}", (bytes + size / 2) / size)
            } else {
                format!("{}.{}\u{a0}{unit}", tenths / 10, tenths % 10)
            };
        }
    }
    format!("{}\u{a0}MB", bytes.div_ceil(1_000_000).max(1))
}

/// "took 14 min", "took under a minute", "took 1 h 5 min".
fn took_words(secs: i64) -> String {
    let m = secs.max(0) / 60;
    match m {
        0 => "took under a minute".into(),
        1..=59 => format!("took {m}\u{a0}min"),
        _ if m % 60 == 0 => format!("took {}\u{a0}h", m / 60),
        _ => format!("took {}\u{a0}h {}\u{a0}min", m / 60, m % 60),
    }
}

/// "Today at 03:12", "Yesterday at 03:12", "26 Nov at 03:12".
fn moment(secs: i64, now: &Zoned, hours: Hours) -> String {
    let words = moment_words(u64::try_from(secs).unwrap_or(0), now, hours);
    let words = words.strip_prefix("on ").unwrap_or(&words);
    let mut chars = words.chars();
    match chars.next() {
        Some(c) => c.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// A drive's name: its label, else the disk's model.
pub(crate) fn drive_name(d: &Drive) -> String {
    d.label
        .clone()
        .filter(|l| !l.trim().is_empty())
        .or_else(|| d.model.clone().filter(|m| !m.trim().is_empty()))
        .unwrap_or_else(|| "Unnamed drive".into())
}

/// "4 TB · 2.1 TB free".
fn drive_facts(d: &Drive) -> String {
    match d.free_bytes {
        Some(free) => format!("{} · {} free", size_words(d.size_bytes), size_words(free)),
        None => size_words(d.size_bytes),
    }
}

/// Why a drive can't be chosen, in words; None: it can.
fn drive_reason(d: &Drive) -> Option<String> {
    if d.usable {
        return None;
    }
    Some(match d.reason {
        Some(Reason::System) => {
            "Melissa runs on this disk, so a backup here is lost with it".into()
        }
        Some(Reason::InUse) => match d.mounted_at.first() {
            Some(at) => format!("The host already uses this disk (at {at})"),
            None => "The host already uses this disk".into(),
        },
        Some(Reason::NotConnected) => "Not connected. Plug it in to use it.".into(),
        Some(Reason::TooSmall) => "Too small: backups need at least 8\u{a0}GB".into(),
        Some(Reason::ReadOnly) => "Read-only: Melissa can't write to it".into(),
        Some(Reason::UnsupportedFs) => match d.fstype.as_str() {
            "crypto_LUKS" => "Encrypted: unlock it on the host first".into(),
            "vfat" => "FAT can't hold backups. Use ext4, xfs, btrfs, exFAT or NTFS.".into(),
            _ => "Its format can't hold backups. Use ext4, xfs, btrfs, exFAT or NTFS.".into(),
        },
        Some(Reason::Other) | None => "Can't be used for backups".into(),
    })
}

/// How many listed filesystems have this id (the host helper refuses a copied drive).
fn copies(drives: &Drives, id: &str) -> usize {
    drives.drives.iter().filter(|d| d.id == id).count()
}

/// The drive radio rows: every drive the host lists, usable ones first.
fn drive_rows(f: &Facts) -> Vec<DriveRowView> {
    let Some(drives) = &f.drives else {
        return Vec::new();
    };
    let current = drives.backup_drive().map(|d| d.id.clone());
    let mut rows: Vec<DriveRowView> = drives
        .drives
        .iter()
        .map(|d| {
            let reason = drive_reason(d).or_else(|| {
                (copies(drives, &d.id) > 1)
                    .then(|| "Two drives have the same id (a copied drive): unplug one".into())
            });
            let disabled = reason.is_some() || !drives.drives_shared || !d.connected;
            let mut sub = match &reason {
                Some(r) if matches!(d.reason, Some(Reason::System | Reason::InUse)) => r.clone(),
                Some(r) => format!("{} · {r}", size_words(d.size_bytes)),
                None => drive_facts(d),
            };
            if reason.is_none() && d.fs_warning() {
                let fs = if d.fstype == "ntfs" { "NTFS" } else { "exFAT" };
                sub.push_str(&format!(
                    " · {fs}: works, but less safe if unplugged during a backup"
                ));
            }
            DriveRowView {
                id: d.id.clone(),
                title: drive_name(d),
                connected: d.connected,
                sub,
                disabled,
                checked: false,
            }
        })
        .collect();
    rows.sort_by_key(|r| r.disabled);
    let pick = current
        .filter(|c| rows.iter().any(|r| &r.id == c && !r.disabled))
        .or_else(|| rows.iter().find(|r| !r.disabled).map(|r| r.id.clone()));
    for r in &mut rows {
        r.checked = Some(&r.id) == pick.as_ref();
    }
    rows
}

/// How an app is backed up, from its last run's mode.
fn how_words(mode: Option<&str>) -> &'static str {
    match mode {
        Some("dump") => "Database dump",
        Some("live") => "Copied",
        Some("skip") => "Left out (its settings say so)",
        _ => "Paused briefly while copied",
    }
}

/// "Backing up nextcloud (3 of 5)…" and the like, from root's step.
fn backup_step_words(step: &str, apps: &[String]) -> String {
    match step {
        "Melissa's settings and data" => "Copying Melissa's settings and chats\u{2026}".into(),
        "the cluster" => "Copying the system's settings\u{2026}".into(),
        "removing old backups" => "Removing old backups\u{2026}".into(),
        s => match s.strip_prefix("app ") {
            Some(app) => match apps.iter().position(|a| a == app) {
                Some(i) => format!("Backing up {app} ({} of {})\u{2026}", i + 1, apps.len()),
                None => format!("Backing up {app}\u{2026}"),
            },
            None => "Backing up\u{2026}".into(),
        },
    }
}

/// Root's whole-device restore steps (`melissa_backup::run::whole`), in words.
pub(crate) fn restore_all_step_words(step: &str) -> String {
    use melissa_backup::run::whole as w;
    match step {
        w::STEP_FETCHING => "Reading and checking the backup\u{2026}".into(),
        w::STEP_STOPPING => "Stopping Melissa\u{2026}".into(),
        w::STEP_STATE => "Putting back Melissa's settings, people and chats\u{2026}".into(),
        w::STEP_CLUSTER => "Starting a fresh cluster\u{2026}".into(),
        w::STEP_STARTING => "Starting Melissa\u{2026}".into(),
        w::STEP_DONE => "Finishing\u{2026}".into(),
        s => match s
            .strip_prefix(w::STEP_APP)
            .map(str::trim)
            .filter(|a| melissa_appspec::valid_app_name(a))
        {
            Some(app) => format!("Restoring {app}\u{2026}"),
            None => "Restoring\u{2026}".into(),
        },
    }
}

fn restore_step_words(step: &str, app: &str) -> String {
    match step {
        "reading the backup" => "Reading the backup\u{2026}".into(),
        "stopping the app" => format!("Stopping {app}\u{2026}"),
        "loading the dump" => format!("Loading {app}'s database\u{2026}"),
        _ => format!("Restoring {app}\u{2026}"),
    }
}

/// The apps of a report, in its order.
fn report_apps(r: &Report) -> Vec<String> {
    r.items
        .iter()
        .filter_map(|i| i.item.strip_prefix("app:").map(str::to_string))
        .collect()
}

/// "nextcloud wasn't backed up. The other 4 apps are." and its tone; None when all went well.
fn failure_words(r: &Report) -> Option<(String, Tone)> {
    if let Some(e) = &r.error {
        let text = if e.contains("not connected") {
            "The last backup didn't run: the drive wasn't connected.".to_string()
        } else {
            "The last backup didn't run. History has the reason.".to_string()
        };
        return Some((text, Tone::Caution));
    }
    let failed = |prefix: &str| -> Vec<String> {
        r.items
            .iter()
            .filter(|i| !i.ok)
            .filter_map(|i| i.item.strip_prefix(prefix).map(str::to_string))
            .collect()
    };
    let apps = failed("app:");
    let all_apps = report_apps(r).len();
    let own = r
        .items
        .iter()
        .any(|i| !i.ok && (i.item == "item:state" || i.item == "item:k3s"));
    let listing = r.items.iter().any(|i| !i.ok && i.item == "apps");
    let retention = r.items.iter().any(|i| !i.ok && i.item == "retention");
    let mut parts = Vec::new();
    if own {
        parts.push("Melissa's own settings weren't backed up.".to_string());
    }
    if listing {
        parts.push("Melissa couldn't list the apps, so they weren't backed up.".to_string());
    }
    match apps.as_slice() {
        [] => {}
        [one] => {
            let others = all_apps.saturating_sub(1);
            parts.push(match others {
                0 => format!("{one} wasn't backed up."),
                1 => format!("{one} wasn't backed up. The other app is."),
                n => format!("{one} wasn't backed up. The other {n} apps are."),
            });
        }
        many => parts.push(format!(
            "{} and {} weren't backed up.",
            many[..many.len() - 1].join(", "),
            many[many.len() - 1]
        )),
    }
    if parts.is_empty() && retention {
        return Some((
            "Old backups couldn't be removed. The backup itself is complete.".into(),
            Tone::Attention,
        ));
    }
    (!parts.is_empty()).then(|| (parts.join(" "), Tone::Caution))
}

// --- The view ----------------------------------------------------------------------------------

fn when_view(f: &Facts, hours: Hours, locked: Option<&'static str>) -> WhenView {
    let (day, hour) = match f.schedule() {
        Schedule::Weekly { day, hour } => (day_key(day), hour),
        Schedule::Daily { hour } => ("daily", hour),
        Schedule::Off => ("off", 3),
    };
    WhenView {
        day,
        hour: format!("{hour:02}"),
        hours: (0..24u8)
            .map(|h| (format!("{h:02}"), hours.hour(h)))
            .collect(),
        device_time: utc_offset(&local_now()),
        locked,
    }
}

fn day_key(d: Day) -> &'static str {
    match d {
        Day::Mon => "mon",
        Day::Tue => "tue",
        Day::Wed => "wed",
        Day::Thu => "thu",
        Day::Fri => "fri",
        Day::Sat => "sat",
        Day::Sun => "sun",
    }
}

fn day_from(d: UpdateDay) -> Option<Day> {
    Some(match d {
        UpdateDay::Daily => return None,
        UpdateDay::Mon => Day::Mon,
        UpdateDay::Tue => Day::Tue,
        UpdateDay::Wed => Day::Wed,
        UpdateDay::Thu => Day::Thu,
        UpdateDay::Fri => Day::Fri,
        UpdateDay::Sat => Day::Sat,
        UpdateDay::Sun => Day::Sun,
    })
}

/// The recent backups kept: daily ones when backups run every day, else weekly ones.
fn recent_kept(s: Schedule, r: Retention) -> u32 {
    let (n, default) = match s {
        Schedule::Daily { .. } => (r.daily, DAILY_KEEP[0]),
        _ => (r.weekly, WEEKLY_KEEP[1]),
    };
    if n == 0 {
        default
    } else {
        n
    }
}

fn keep_view(f: &Facts, locked: bool) -> KeepView {
    let s = f.schedule();
    let r = f.retention();
    let daily = matches!(s, Schedule::Daily { .. });
    let recent = recent_kept(s, r);
    let word = if daily { "daily" } else { "weekly" };
    let mut recent_list: Vec<u32> = if daily {
        DAILY_KEEP.to_vec()
    } else {
        WEEKLY_KEEP.to_vec()
    };
    if !recent_list.contains(&recent) {
        recent_list.push(recent);
        recent_list.sort_unstable();
    }
    let mut monthly_list = MONTHLY_KEEP.to_vec();
    if !monthly_list.contains(&r.monthly) {
        monthly_list.push(r.monthly);
        monthly_list.sort_unstable();
    }
    let words = match r.monthly {
        0 => format!("{recent} {word} backups. Older ones are removed."),
        m => format!("{recent} {word} and {m} monthly backups. Older ones are removed."),
    };
    KeepView {
        recent: recent.to_string(),
        recent_choices: recent_list
            .iter()
            .map(|n| (n.to_string(), format!("{n} {word}")))
            .collect(),
        monthly: r.monthly.to_string(),
        monthly_choices: monthly_list
            .iter()
            .map(|n| {
                (
                    n.to_string(),
                    if *n == 0 {
                        "No monthly".to_string()
                    } else {
                        format!("{n} monthly")
                    },
                )
            })
            .collect(),
        words,
        locked,
    }
}

/// The whole-device restore in progress (Settings and the first-run page).
pub(crate) fn whole_restoring(f: &Facts, now: &Zoned, hours: Hours) -> RestoringView {
    let running = f
        .status
        .running
        .as_ref()
        .filter(|r| r.action == melissa_backup::run::whole::ACTION);
    RestoringView {
        app: "Melissa".into(),
        started: running
            .map(|r| format!("Started {}", lower_first(&moment(r.started, now, hours))))
            .unwrap_or_else(|| "Starting\u{2026}".into()),
        step: running.map_or_else(
            || "Starting the restore\u{2026}".into(),
            |r| restore_all_step_words(&r.step),
        ),
        whole: true,
    }
}

/// Requests nobody took: who didn't answer (root's unit or the host's helper).
fn stale_words(f: &Facts) -> Option<String> {
    if f.stale.is_empty() {
        return None;
    }
    let host = f.stale.iter().any(|(_, n)| host_request_name(n));
    let root = f.stale.iter().any(|(_, n)| !host_request_name(n));
    Some(match (root, host) {
        (true, true) => "The backup service and the host's helper didn't answer for over 10 minutes. Withdraw the requests and try again; if it happens again, run install.sh again on the host.".into(),
        (false, true) => "The host's helper didn't answer for over 10 minutes. Withdraw the request and try again; if it happens again, run install.sh again on the host.".into(),
        _ => "The backup service didn't answer for over 10 minutes. Withdraw the requests and try again; if it happens again, restart Melissa.".into(),
    })
}

fn view(ui: &Ui, headers: &HeaderMap, change_drive: bool, mut opts: ViewOpts) -> BackupsView {
    let Some(env) = ui.settings.parts().backups.as_ref() else {
        return BackupsView::unavailable("Backups work on the container install only.");
    };
    let hours = Hours::pick(ui.settings.prefs().time_format, headers);
    let now = local_now();
    let f = Facts::read(env);
    if let Some(e) = &f.status_error {
        tracing::warn!("backup status: {e}");
    }
    let st = stage(&f, change_drive);
    let mut v = BackupsView {
        flash: opts.flash.take(),
        change_drive: change_drive && st == Stage::Drive,
        // Root may be writing it right now: look again.
        live: f.status_error.is_some(),
        stale: stale_words(&f),
        ..BackupsView::default()
    };
    let drive = f.backup_drive();
    let name = drive.map(drive_name).unwrap_or_else(|| "the drive".into());
    match st {
        Stage::Unavailable(why) => v.body = BackupsBody::Unavailable(why),
        Stage::Drive => {
            let drives = f.drives.as_ref();
            let failed = drives
                .and_then(|d| d.last.as_ref())
                .filter(|l| l.action == "use" && !l.ok)
                .filter(|l| now_secs().saturating_sub(l.at) < DRIVE_FAILURE_SHOWN_SECS)
                .map(|l| {
                    let which = drives
                        .and_then(|d| d.drives.iter().find(|x| Some(&x.id) == l.id.as_ref()))
                        .map(drive_name)
                        .unwrap_or_else(|| "that drive".into());
                    let text = if l.busy {
                        format!("Melissa couldn't use {which} now: a backup or another drive change runs. Try again when it's done.")
                    } else {
                        format!("Melissa couldn't use {which}.")
                    };
                    (text, l.message.clone())
                });
            let rows = drive_rows(&f);
            v.live = f.scanning;
            v.body = BackupsBody::Drive(DriveStep {
                can_continue: rows.iter().any(|r| !r.disabled) && !f.scanning,
                rows,
                shared: drives.is_some_and(|d| d.drives_shared),
                failed,
                scanning: f.scanning,
                cancel: f.set_up(),
                error: opts.error,
            });
        }
        Stage::GettingDrive(id) => {
            let which = f
                .drives
                .as_ref()
                .and_then(|d| d.drives.iter().find(|x| x.id == id))
                .map(drive_name)
                .unwrap_or_else(|| "the drive".into());
            v.live = true;
            v.body = BackupsBody::GettingDrive(which);
        }
        Stage::Encryption => {
            v.body = BackupsBody::Encryption(EncryptionStep {
                drive: name,
                encrypt: opts.encrypt.unwrap_or(true),
                connected: drive.is_some_and(|d| d.connected),
                problem: f.status.problem.clone(),
            });
        }
        Stage::SettingUp => {
            v.live = true;
            v.body = BackupsBody::SettingUp(name);
        }
        Stage::Key => {
            // Masked: Show, Copy and Download each ask for the password again (sensitive
            // POSTs), so the key is never in the page's first HTML.
            v.body = BackupsBody::Key { error: opts.error };
        }
        Stage::Schedule => {
            v.body = BackupsBody::Schedule(ScheduleStep {
                when: when_view(&f, hours, None),
                keep: keep_view(&f, false),
                drive: name,
            });
        }
        Stage::Restoring(app) => {
            v.live = true;
            let running = f
                .status
                .running
                .as_ref()
                .filter(|r| r.action.starts_with("restore "));
            v.head = HeadState::Disabled(String::new());
            v.body = BackupsBody::Restoring(RestoringView {
                started: running
                    .map(|r| format!("Started {}", lower_first(&moment(r.started, &now, hours))))
                    .unwrap_or_else(|| "Starting\u{2026}".into()),
                step: running.map_or_else(
                    || format!("Restoring {app}\u{2026}"),
                    |r| restore_step_words(&r.step, &app),
                ),
                app,
                whole: false,
            });
        }
        Stage::RestoringAll => {
            v.live = true;
            v.head = HeadState::Disabled(String::new());
            v.body = BackupsBody::Restoring(whole_restoring(&f, &now, hours));
        }
        Stage::Normal => {
            let release = ui.settings.parts().release.version.clone();
            let (body, head, live) = normal(&f, drive, &name, &now, hours, opts, &release);
            v.body = BackupsBody::Normal(Box::new(body));
            v.head = head;
            v.live = live;
        }
    }
    v
}

/// What a page or a handler asks of [`view`] beyond the state.
#[derive(Default)]
struct ViewOpts {
    flash: Option<Flash>,
    /// The Encryption step's switch (None: on).
    encrypt: Option<bool>,
    /// A step's form was refused: why.
    error: Option<String>,
    /// The restore form was refused: why (it opens again).
    restore_error: Option<String>,
    /// The Restore everything form was refused: why (it opens again).
    whole_error: Option<String>,
}

/// Why a backup can't be restored as a whole device here, if it can't.
pub(crate) fn whole_refusal(run: &RunInfo, release: &str) -> Option<WholeRefused> {
    if !run.state {
        return Some(WholeRefused::NoState);
    }
    run.melissa_version
        .as_deref()
        .and_then(|v| compare_versions(v, release))
        .is_some_and(|o| o == std::cmp::Ordering::Greater)
        .then_some(WholeRefused::Newer)
}

/// "3 apps · 1.2 GB".
pub(crate) fn run_facts(r: &RunInfo) -> String {
    let apps = r.apps.len();
    format!(
        "{apps} app{} · {}",
        if apps == 1 { "" } else { "s" },
        size_words(r.bytes)
    )
}

/// The backup choices: "The latest backup", then every backup on root's list ("Today at 03:00 ·
/// 3 apps", "… · not complete"); a backup a newer Melissa made can't be chosen.
pub(crate) fn run_choices(f: &Facts, now: &Zoned, hours: Hours, release: &str) -> Vec<RunChoice> {
    let mut out = vec![("latest".to_string(), "The latest backup".to_string(), true)];
    let Some(s) = &f.snapshots else {
        return out;
    };
    for r in &s.runs {
        let mut label = format!("{} · {}", moment(r.time, now, hours), run_facts(r));
        if !r.complete {
            label.push_str(" · not complete");
        }
        let newer = whole_refusal(r, release) == Some(WholeRefused::Newer);
        if newer {
            label.push_str(" · made by a newer Melissa");
        }
        out.push((r.time.to_string(), label, !newer));
    }
    out
}

/// A backup choice from a form: `latest` or the Unix time of a backup on root's list (exactly,
/// digits only). `Err`: neither.
pub(crate) fn parse_at(f: &Facts, at: &str) -> Result<Option<i64>, ()> {
    let at = at.trim();
    if at.is_empty() || at == "latest" {
        return Ok(None);
    }
    if !at.bytes().all(|b| b.is_ascii_digit()) || at.len() > 12 {
        return Err(());
    }
    let t: i64 = at.parse().map_err(|_| ())?;
    f.run(Some(t)).map(|_| Some(t)).ok_or(())
}

fn normal(
    f: &Facts,
    drive: Option<&Drive>,
    name: &str,
    now: &Zoned,
    hours: Hours,
    opts: ViewOpts,
    release: &str,
) -> (NormalView, HeadState, bool) {
    let st = &f.status;
    let connected = drive.is_some_and(|d| d.connected);
    let busy = f.backing_up();
    let last = st.last_backup.as_ref();
    let apps_order: Vec<String> = last.map(report_apps).unwrap_or_default();

    // The status card.
    let mut card = LastCard::default();
    if let Some(r) = last {
        let mut desc = format!(
            "{} · {}",
            moment(r.finished.max(r.started), now, hours),
            took_words(r.finished - r.started)
        );
        let added: u64 = r.items.iter().map(|i| i.bytes_added).sum();
        if added > 0 {
            desc.push_str(&format!(" · {} new", size_words(added)));
        }
        card.desc = desc;
    } else {
        card.desc = "Not backed up yet.".into();
    }
    let failure = last.and_then(failure_words);
    if busy {
        card.badge = ("Backing up", Tone::Attention, true);
        let step = st
            .running
            .as_ref()
            .filter(|r| r.action == "backup")
            .map_or_else(
                || "Starting the backup\u{2026}".to_string(),
                |r| backup_step_words(&r.step, &apps_order),
            );
        let started = st
            .running
            .as_ref()
            .filter(|r| r.action == "backup")
            .map(|r| format!("Started {} · to {name}", moment(r.started, now, hours)));
        card.progress = Some((step, started));
        card.below = Some(
            "Apps keep running. An app that is paused while it's copied is back in about a minute. You can close this page."
                .into(),
        );
    } else if st.waiting_for_drive.is_some() || !connected {
        // The drive is away: that is what the owner can act on (an app's failure stays in its
        // row and in History).
        card.badge = ("Drive not connected", Tone::Attention, false);
        card.notice = Some((
            if st.waiting_for_drive.is_some() {
                format!(
                    "Plug in {name} to back up. Melissa starts the missed backup as soon as it's connected."
                )
            } else {
                format!("Plug in {name} to back up. The next backup runs when it's connected.")
            },
            Tone::Attention,
        ));
        card.choose_drive = true;
    } else if let Some((text, tone)) = failure.clone() {
        card.badge = if tone == Tone::Caution {
            ("Failed", Tone::Caution, false)
        } else {
            ("Backed up", Tone::Ok, false)
        };
        card.notice = Some((text, tone));
        card.retry = tone == Tone::Caution && connected;
    } else if last.is_some() {
        card.badge = ("Backed up", Tone::Ok, false);
    } else {
        card.badge = ("Not backed up yet", Tone::Neutral, false);
    }
    if !busy {
        card.next = Some(match (f.schedule(), st.next_due) {
            (Schedule::Off, _) => {
                "Scheduled backups are off: Melissa backs up when you ask.".into()
            }
            (_, Some(t)) => match zoned(u64::try_from(t).unwrap_or(0), now.time_zone()) {
                Some(z) if z > *now => format!("Next: {}, to {name}.", when_words(&z, now, hours)),
                _ => format!("Next: soon, to {name}."),
            },
            (_, None) => format!("Next: at the next scheduled time, to {name}."),
        });
    }
    // History: every fact, and the reasons in the root unit's own words.
    let mut history: Vec<(String, String)> = Vec::new();
    if let Some(r) = last {
        history.push((
            "Last backup".into(),
            format!(
                "{} · {}",
                moment(r.started, now, hours),
                if r.ok { "complete" } else { "not complete" }
            ),
        ));
    }
    if let Some(ok) = st.last_ok {
        if last.is_none_or(|r| !r.ok) {
            history.push(("Last complete backup".into(), moment(ok, now, hours)));
        }
    }
    if let Some(r) = &st.last_restore {
        history.push((
            "Last restore".into(),
            format!(
                "{} · {}",
                moment(r.finished.max(r.started), now, hours),
                if r.ok { "done" } else { "didn't finish" }
            ),
        ));
    }
    if let Some(r) = last {
        if let Some(e) = &r.error {
            history.push(("Reason".into(), e.clone()));
        }
        for i in r.items.iter().filter(|i| !i.ok) {
            let who = match i.item.as_str() {
                "item:state" | "item:k3s" => "Melissa".to_string(),
                "retention" => "Old backups".to_string(),
                "apps" => "Apps".to_string(),
                other => other.strip_prefix("app:").unwrap_or(other).to_string(),
            };
            history.push((who, i.message.clone().unwrap_or_else(|| "failed".into())));
        }
        if r.secrets_left_out {
            history.push((
                "App passwords".into(),
                "left out (the backups aren't encrypted)".into(),
            ));
        }
    }
    if let Some(p) = &st.problem {
        history.push(("Last request".into(), p.clone()));
    }
    card.history = history;

    // Apps: Melissa's own row first, then each app of the last run.
    let mut apps = Vec::new();
    if let Some(r) = last {
        let current = st
            .running
            .as_ref()
            .filter(|_| busy)
            .and_then(|x| x.step.strip_prefix("app ").map(str::to_string));
        let own_ok = r
            .items
            .iter()
            .filter(|i| i.item == "item:state" || i.item == "item:k3s")
            .all(|i| i.ok);
        let own_busy = busy
            && st.running.as_ref().is_some_and(|x| {
                x.step == "Melissa's settings and data" || x.step == "the cluster"
            });
        apps.push(AppRowView {
            name: "Melissa".into(),
            how: "Settings, chats and helpers · copied".into(),
            badge: row_badge(own_busy, own_ok, r.error.is_some()),
        });
        for i in r.items.iter().filter(|i| i.item.starts_with("app:")) {
            let app = i.item.trim_start_matches("app:").to_string();
            let mut how = how_words(i.mode.as_deref()).to_string();
            if !i.ok {
                how = format!("{how} · not backed up this time");
            }
            apps.push(AppRowView {
                badge: row_badge(current.as_deref() == Some(app.as_str()), i.ok, false),
                name: app,
                how,
            });
        }
    }

    // Restore: the apps of every backup on root's list (or of the last run before the list
    // is there); each choice is checked against the chosen backup when the form is sent.
    let mut restorable: Vec<String> = match &f.snapshots {
        Some(s) => s
            .runs
            .iter()
            .flat_map(|r| r.apps.iter().map(|a| a.name.clone()))
            .collect(),
        None => last
            .map(|r| {
                r.items
                    .iter()
                    .filter(|i| i.ok && !i.snapshots.is_empty())
                    .filter_map(|i| i.item.strip_prefix("app:").map(str::to_string))
                    .collect()
            })
            .unwrap_or_default(),
    };
    restorable.sort();
    restorable.dedup();
    let restore_blocked = if busy {
        Some("You can restore when the backup is done.".to_string())
    } else if !connected {
        Some(format!("Plug in {name} to restore."))
    } else if restorable.is_empty() {
        Some("No app has a backup to restore yet.".to_string())
    } else {
        None
    };
    let result = st
        .last_restore
        .as_ref()
        .filter(|r| melissa_backup::now() - r.finished.max(r.started) < RESTORE_SHOWN_SECS)
        .map(|r| {
            let at = moment(r.finished.max(r.started), now, hours);
            let whole = r
                .items
                .iter()
                .any(|i| i.item == melissa_backup::run::STATE_TAG);
            if r.ok && whole {
                (
                    format!(
                        "The whole device was restored {}. The settings and data it replaced are kept for 7 days.",
                        lower_first(&at)
                    ),
                    Tone::Ok,
                )
            } else if r.ok {
                (
                    format!(
                        "The restore finished {}. The app runs again. The data it replaced is kept for 7 days.",
                        lower_first(&at)
                    ),
                    Tone::Ok,
                )
            } else if whole {
                let failed: Vec<&str> = r
                    .items
                    .iter()
                    .filter(|i| !i.ok)
                    .filter_map(|i| i.item.strip_prefix("app:"))
                    .filter(|a| melissa_appspec::valid_app_name(a))
                    .collect();
                (
                    if failed.is_empty() {
                        format!(
                            "The whole device restore didn't finish ({}). History has the reason.",
                            lower_first(&at)
                        )
                    } else {
                        format!(
                            "The device was restored {}, but not every app yet: {}. Apps from the backup, above, installs them again with their data.",
                            lower_first(&at),
                            failed.join(", ")
                        )
                    },
                    Tone::Caution,
                )
            } else {
                (
                    format!(
                        "The restore didn't finish ({}). History has the reason.",
                        lower_first(&at)
                    ),
                    Tone::Caution,
                )
            }
        });
    if let Some(r) = st.last_restore.as_ref().filter(|r| !r.ok) {
        if let Some(e) = &r.error {
            card.history.push(("Restore problem".into(), e.clone()));
        }
    }
    // Said mid-sentence ("the copy from today at 10:36").
    let latest = last.map(|r| lower_first(&moment(r.started, now, hours)));

    let head = if busy {
        HeadState::Busy
    } else if !connected {
        HeadState::Disabled(
            last.map(|r| ago(u64::try_from(r.finished).unwrap_or(0), now_secs()))
                .unwrap_or_default(),
        )
    } else {
        HeadState::Ready(
            last.map(|r| ago(u64::try_from(r.finished).unwrap_or(0), now_secs()))
                .unwrap_or_default(),
        )
    };
    let locked = busy.then_some("You can change these when the backup is done.");
    let encrypted = st.encrypted;
    let view = NormalView {
        card,
        apps,
        when: when_view(f, hours, locked),
        keep: keep_view(f, locked.is_some()),
        locked,
        encryption: if encrypted {
            "On. Restoring needs the recovery key you saved.".into()
        } else {
            "Off. Anyone who has the drive can read these backups. App passwords are left out of them.".into()
        },
        drive: drive.map_or_else(
            || name.to_string(),
            |d| {
                let mut s = format!("{} · {}", drive_name(d), drive_facts(d));
                if !d.connected {
                    s.push_str(" · not connected");
                }
                s
            },
        ),
        restore: RestoreCard {
            apps: restorable,
            latest,
            blocked: restore_blocked,
            result,
            runs: run_choices(f, now, hours, release),
            error: opts.restore_error,
            whole_error: opts.whole_error,
            plain: (!f.status.encrypted).then_some((PLAIN_FIELD, PLAIN_TICK)),
        },
    };
    (view, head, busy)
}

fn lower_first(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) if !s.starts_with(|ch: char| ch.is_ascii_digit()) => {
            f.to_lowercase().chain(c).collect()
        }
        _ => s.to_string(),
    }
}

fn row_badge(busy: bool, ok: bool, run_failed: bool) -> (&'static str, Tone, bool) {
    if busy {
        ("Backing up", Tone::Attention, true)
    } else if ok && !run_failed {
        ("Backed up", Tone::Ok, false)
    } else {
        ("Failed", Tone::Caution, false)
    }
}

/// The Settings list's value for Backups.
pub(super) fn list_word(ui: &Ui) -> &'static str {
    let Some(env) = ui.settings.parts().backups.as_ref() else {
        return "Not available";
    };
    let f = Facts::read(env);
    if f.drives.is_none() {
        return "Not available";
    }
    if !f.set_up() {
        return "Off";
    }
    if f.backing_up() {
        return "Backing up";
    }
    match f.status.last_backup.as_ref().and_then(failure_words) {
        Some((_, Tone::Caution)) => "Failed",
        _ if f.status.waiting_for_drive.is_some() => "Waiting for drive",
        _ => "On",
    }
}

// --- Handlers ----------------------------------------------------------------------------------

#[derive(Deserialize, Default)]
pub(super) struct PageQuery {
    #[serde(default)]
    drive: Option<String>,
}

impl PageQuery {
    fn change(&self) -> bool {
        self.drive.as_deref() == Some("1")
    }
}

/// Every Backups answer is `no-store` (the state changes under it, and a revealed key must not
/// come back from a cache); the page also reloads when the browser brings it back from its
/// back/forward cache (`data-reload-on-back`, melissa.js).
pub(super) fn no_store(mut res: Response) -> Response {
    res.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}

/// The region alone (htmx answers and its poll).
fn reply(v: &BackupsView) -> Response {
    no_store(bp::backups_region(v).into_response())
}

async fn full_page(ui: &Ui, mut v: BackupsView) -> Response {
    if let Some(env) = ui.settings.parts().backups.as_ref() {
        v.reinstall = reinstall::view(ui, env, None).await;
    }
    no_store(ui.framed(|f| bp::backups_page(f, &v)).await.into_response())
}

/// Answer a form: the region for htmx, the whole page otherwise.
async fn answer(ui: &Ui, headers: &HeaderMap, change: bool, opts: ViewOpts) -> Response {
    let v = view(ui, headers, change, opts);
    if is_htmx(headers) {
        return reply(&v);
    }
    full_page(ui, v).await
}

/// `GET /settings/backups`. The drive list is asked for again when it is old (a drive plugged
/// in since shows up).
pub(super) async fn page(
    State(ui): State<Ui>,
    Query(q): Query<PageQuery>,
    headers: HeaderMap,
) -> Response {
    rescan_if_old(&ui);
    list_if_missing(&ui, false);
    let v = view(&ui, &headers, q.change(), ViewOpts::default());
    full_page(&ui, v).await
}

/// `GET /ui/settings/backups`: the region (its poll while something runs).
pub(super) async fn region(
    State(ui): State<Ui>,
    Query(q): Query<PageQuery>,
    headers: HeaderMap,
) -> Response {
    let mut v = view(&ui, &headers, q.change(), ViewOpts::default());
    if !v.live {
        v.announce = Some(bp::announcement(&v));
    }
    reply(&v)
}

/// Ask root for its list of the backups (`list`) when the drive is set up and there is none
/// yet (root writes it after every run and adopt; this covers older installs). `always`: also
/// before this device made a backup (the first-run restore, after an adopt).
pub(crate) fn list_if_missing(ui: &Ui, always: bool) {
    let Some(env) = ui.settings.parts().backups.as_ref() else {
        return;
    };
    let f = Facts::read(env);
    if f.set_up()
        && (always || f.status.last_backup.is_some())
        && f.snapshots.is_none()
        && !f.asked("list")
        && f.stale.is_empty()
    {
        if let Err(e) = env.requester().ask(&Request::List, "ui") {
            tracing::warn!("backup list request: {e}");
        }
    }
}

fn rescan_if_old(ui: &Ui) {
    let Some(env) = ui.settings.parts().backups.as_ref() else {
        return;
    };
    let old = match melissa_hoststatus::read(&env.drives_file) {
        Ok(Some(d)) => now_secs().saturating_sub(d.updated) > RESCAN_AFTER_SECS,
        _ => false,
    };
    if old && !env.scan_waiting() {
        if let Err(e) = env.ask_host(&DriveRequest::Scan) {
            tracing::warn!("drive scan request: {e}");
        }
    }
}

fn not_here() -> Option<Flash> {
    Some(Flash {
        text: "Backups work on the container install only.".into(),
        tone: Tone::Attention,
    })
}

fn failed_flash() -> Option<Flash> {
    Some(Flash {
        text: "Couldn't ask for that. Try again.".into(),
        tone: Tone::Caution,
    })
}

/// Leave `requests` for root, in order; the first failure stops.
fn ask(ui: &Ui, requests: &[Request]) -> Result<(), ()> {
    let Some(env) = ui.settings.parts().backups.as_ref() else {
        return Err(());
    };
    let r = env.requester();
    for req in requests {
        if let Err(e) = r.ask(req, "ui") {
            tracing::warn!("backup request {}: {e}", req.file_name());
            return Err(());
        }
    }
    ui.settings.audit(
        "settings.backup",
        "ui",
        &requests
            .iter()
            .map(Request::describe)
            .collect::<Vec<_>>()
            .join("; "),
        None,
    );
    Ok(())
}

/// `POST /ui/settings/backups/scan`: look for drives again.
pub(super) async fn scan(State(ui): State<Ui>, headers: HeaderMap) -> Response {
    let flash = match ui.settings.parts().backups.as_ref() {
        None => not_here(),
        Some(env) => env.ask_host(&DriveRequest::Scan).err().and_then(|e| {
            tracing::warn!("drive scan request: {e}");
            failed_flash()
        }),
    };
    answer(
        &ui,
        &headers,
        true,
        ViewOpts {
            flash,
            ..ViewOpts::default()
        },
    )
    .await
}

/// `POST /ui/settings/backups/withdraw`: take back the requests nobody answered for
/// [`PENDING_STALE_SECS`] (fixed names only).
pub(super) async fn withdraw(State(ui): State<Ui>, headers: HeaderMap) -> Response {
    let flash = match ui.settings.parts().backups.as_ref() {
        None => not_here(),
        Some(env) => {
            let stale = env.stale();
            match env.withdraw(&stale) {
                Ok(()) => {
                    if !stale.is_empty() {
                        let names: Vec<&str> = stale.iter().map(|(_, n)| n.as_str()).collect();
                        ui.settings.audit(
                            "settings.backup",
                            "ui",
                            &format!("unanswered requests withdrawn: {}", names.join(", ")),
                            None,
                        );
                    }
                    None
                }
                Err(e) => {
                    tracing::warn!("withdrawing backup requests: {e}");
                    failed_flash()
                }
            }
        }
    };
    answer(
        &ui,
        &headers,
        false,
        ViewOpts {
            flash,
            ..ViewOpts::default()
        },
    )
    .await
}

/// `POST /ui/settings/backups/cancel-drive`: "Getting the drive ready" takes too long: take the
/// drive request back (the helper may still have mounted it; the list says).
pub(super) async fn cancel_drive(State(ui): State<Ui>, headers: HeaderMap) -> Response {
    let flash = match ui.settings.parts().backups.as_ref() {
        None => not_here(),
        Some(env) => env.withdraw(&env.drive_requests()).err().and_then(|e| {
            tracing::warn!("cancelling the drive request: {e}");
            failed_flash()
        }),
    };
    answer(
        &ui,
        &headers,
        true,
        ViewOpts {
            flash,
            ..ViewOpts::default()
        },
    )
    .await
}

#[derive(Deserialize, Default)]
pub(super) struct DriveForm {
    #[serde(default)]
    drive: String,
}

/// `POST /ui/settings/backups/drive` (`drive` = a filesystem UUID from the list): ask the host
/// helper to use it. Only an id the helper listed as usable and connected becomes a request.
/// Why a drive wasn't asked for.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum DriveRefused {
    /// Not exactly one usable, connected, non-system drive with this id.
    NotListed,
    /// The request couldn't be written.
    Failed,
}

/// Ask the host helper to make drive `id` the backup drive (Settings and the first-run restore
/// page). Exactly one listed filesystem with this id (a copied drive is refused, as the helper
/// does); a drive that already is Melissa's needs nothing.
pub(crate) fn use_drive(ui: &Ui, env: &BackupEnv, f: &Facts, id: &str) -> Result<(), DriveRefused> {
    let id = id.trim();
    let listed = f.drives.as_ref().and_then(|d| {
        (d.drives_shared && copies(d, id) == 1)
            .then(|| d.drives.iter().find(|x| x.id == id))
            .flatten()
    });
    let drive = listed
        .filter(|d| melissa_hoststatus::valid_id(&d.id) && d.usable && d.connected && !d.system)
        .ok_or(DriveRefused::NotListed)?;
    if drive.backup && drive.target().is_some() {
        return Ok(());
    }
    match env.ask_host(&DriveRequest::Use(drive.id.clone())) {
        Ok(()) => {
            ui.settings.audit(
                "settings.backup",
                "ui",
                &format!("backup drive requested: {}", drive.id),
                None,
            );
            Ok(())
        }
        Err(e) => {
            tracing::warn!("backup drive request: {e}");
            Err(DriveRefused::Failed)
        }
    }
}

pub(super) async fn choose_drive(
    State(ui): State<Ui>,
    headers: HeaderMap,
    Form(form): Form<DriveForm>,
) -> Response {
    let Some(env) = ui.settings.parts().backups.as_ref() else {
        return answer(
            &ui,
            &headers,
            false,
            ViewOpts {
                flash: not_here(),
                ..ViewOpts::default()
            },
        )
        .await;
    };
    let f = Facts::read(env);
    if let Some(flash) = busy_flash(&f) {
        // The host helper refuses a new drive while a run holds the old one.
        return answer(
            &ui,
            &headers,
            true,
            ViewOpts {
                flash: Some(flash),
                ..ViewOpts::default()
            },
        )
        .await;
    }
    let flash = match use_drive(&ui, env, &f, &form.drive) {
        Ok(()) => None,
        Err(DriveRefused::NotListed) => {
            return answer(
                &ui,
                &headers,
                true,
                ViewOpts {
                    error: Some("Choose one of the drives that can be used.".into()),
                    ..ViewOpts::default()
                },
            )
            .await;
        }
        Err(DriveRefused::Failed) => failed_flash(),
    };
    answer(
        &ui,
        &headers,
        false,
        ViewOpts {
            flash,
            ..ViewOpts::default()
        },
    )
    .await
}

#[derive(Deserialize, Default)]
pub(super) struct SwitchForm {
    #[serde(default)]
    enabled: String,
}

/// `POST /ui/settings/backups/encryption` (`enabled=on` or nothing): the Encryption step's
/// switch. Nothing is saved until Continue; the step shows the choice (and the warning).
pub(super) async fn encryption(
    State(ui): State<Ui>,
    headers: HeaderMap,
    Form(form): Form<SwitchForm>,
) -> Response {
    answer(
        &ui,
        &headers,
        false,
        ViewOpts {
            encrypt: Some(form.enabled == "on"),
            ..ViewOpts::default()
        },
    )
    .await
}

#[derive(Deserialize, Default)]
pub(super) struct SetupForm {
    #[serde(default)]
    encrypt: String,
}

/// `POST /ui/settings/backups/setup` (`encrypt` = on|off): point root at the backup drive with
/// this encryption and set it up (`config.json`, then `init`).
pub(super) async fn setup(
    State(ui): State<Ui>,
    headers: HeaderMap,
    Form(form): Form<SetupForm>,
) -> Response {
    let encrypt = form.encrypt != "off";
    let Some(env) = ui.settings.parts().backups.as_ref() else {
        return answer(
            &ui,
            &headers,
            false,
            ViewOpts {
                flash: not_here(),
                ..ViewOpts::default()
            },
        )
        .await;
    };
    let f = Facts::read(env);
    if let Some(flash) = busy_flash(&f) {
        return answer(
            &ui,
            &headers,
            false,
            ViewOpts {
                encrypt: Some(encrypt),
                flash: Some(flash),
                ..ViewOpts::default()
            },
        )
        .await;
    }
    let target = f
        .backup_drive()
        .filter(|d| d.connected)
        .and_then(Drive::target);
    let Some(target) = target else {
        return answer(
            &ui,
            &headers,
            false,
            ViewOpts {
                encrypt: Some(encrypt),
                flash: Some(Flash {
                    text: "Plug in the drive first.".into(),
                    tone: Tone::Attention,
                }),
                ..ViewOpts::default()
            },
        )
        .await;
    };
    let config = ConfigRequest {
        target: Some(target),
        encrypted: Some(encrypt),
        ..ConfigRequest::default()
    };
    let flash = ask(&ui, &[Request::Config(config), Request::Init])
        .err()
        .and_then(|()| failed_flash());
    answer(
        &ui,
        &headers,
        false,
        ViewOpts {
            flash,
            encrypt: Some(encrypt),
            ..ViewOpts::default()
        },
    )
    .await
}

/// The one-time key, while the owner hasn't confirmed it: gone once `ack-key` was asked for
/// (root may not have removed the file yet).
fn pending_key(env: &BackupEnv) -> Option<melissa_backup::key::RecoveryKey> {
    if env.waiting().iter().any(|n| n == "ack-key") {
        return None;
    }
    env.requester().pending_key().ok().flatten()
}

/// `POST /ui/settings/backups/recovery-key/reveal` (password again; same page only): the key,
/// for Show (htmx: the key block with the key) or Copy (`Accept: text/plain`: the bare key).
/// Audited (never the key).
pub(super) async fn reveal_key(
    State(ui): State<Ui>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    if let Some(r) = super::setup::owner_only() {
        return no_store(r);
    }
    if !crate::setup_password::from_this_page(&headers) {
        return no_store((StatusCode::FORBIDDEN, "cross-site request rejected").into_response());
    }
    let Some(key) = ui.settings.parts().backups.as_ref().and_then(pending_key) else {
        return no_store(StatusCode::GONE.into_response());
    };
    let copy = body.split(|b| *b == b'&').any(|p| p == b"purpose=copy");
    ui.settings.audit(
        "settings.backup",
        "ui",
        if copy {
            "recovery key copied"
        } else {
            "recovery key shown"
        },
        None,
    );
    let text = headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("text/plain"));
    if text {
        return no_store(
            (
                [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
                key.expose().to_string(),
            )
                .into_response(),
        );
    }
    no_store(bp::key_shown(key.expose()).into_response())
}

/// `POST /ui/settings/backups/recovery-key` (password again; same page only): the new key as a
/// small text file (the key, the device's name and the date), while the owner hasn't
/// confirmed it; 410 after.
pub(super) async fn recovery_key(State(ui): State<Ui>, headers: HeaderMap) -> Response {
    // The owner's alone (not admins'), also behind the gate (2026-11-28).
    if let Some(r) = super::setup::owner_only() {
        return no_store(r);
    }
    if !crate::setup_password::from_this_page(&headers) {
        return no_store((StatusCode::FORBIDDEN, "cross-site request rejected").into_response());
    }
    let Some(key) = ui.settings.parts().backups.as_ref().and_then(pending_key) else {
        return no_store(StatusCode::GONE.into_response());
    };
    let device = ui
        .settings
        .device_name()
        .unwrap_or_else(|| "this device".into());
    let date = local_now().strftime("%Y-%m-%d").to_string();
    let text = format!(
        "Melissa recovery key\n\n{}\n\nDevice: {device}\nMade: {date}\n\nYou need this key to restore Melissa's backups, also on a new device.\nKeep it somewhere other than this device.\n",
        key.expose()
    );
    ui.settings
        .audit("settings.backup", "ui", "recovery key downloaded", None);
    (
        [
            (header::CONTENT_TYPE, "text/plain; charset=utf-8"),
            (
                header::CONTENT_DISPOSITION,
                "attachment; filename=\"melissa-recovery-key.txt\"",
            ),
            (header::CACHE_CONTROL, "no-store"),
        ],
        text,
    )
        .into_response()
}

#[derive(Deserialize, Default)]
pub(super) struct SavedForm {
    #[serde(default)]
    saved: String,
}

/// `POST /ui/settings/backups/key-saved` (`saved=on`): the owner has the key; root removes
/// the server's readable copy (`ack-key`).
pub(super) async fn key_saved(
    State(ui): State<Ui>,
    headers: HeaderMap,
    Form(form): Form<SavedForm>,
) -> Response {
    if form.saved != "on" {
        return answer(
            &ui,
            &headers,
            false,
            ViewOpts {
                error: Some("Tick \u{201c}I saved the recovery key\u{201d} first.".into()),
                ..ViewOpts::default()
            },
        )
        .await;
    }
    let flash = ask(&ui, &[Request::AckKey])
        .err()
        .and_then(|()| failed_flash());
    answer(
        &ui,
        &headers,
        false,
        ViewOpts {
            flash,
            ..ViewOpts::default()
        },
    )
    .await
}

#[derive(Deserialize, Default)]
pub(super) struct WhenForm {
    #[serde(default)]
    day: String,
    #[serde(default)]
    hour: String,
}

#[derive(Deserialize, Default)]
pub(super) struct KeepForm {
    #[serde(default)]
    recent: String,
    #[serde(default)]
    monthly: String,
}

#[derive(Deserialize, Default)]
pub(super) struct StartForm {
    #[serde(default)]
    day: String,
    #[serde(default)]
    hour: String,
    #[serde(default)]
    recent: String,
    #[serde(default)]
    monthly: String,
}

/// A schedule from the When selects (fixed lists only).
fn parse_when(day: &str, hour: &str, current: Schedule) -> Option<Schedule> {
    let hour = hour.trim();
    if hour.len() != 2 || !hour.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let hour: u8 = hour.parse().ok().filter(|h| *h <= 23)?;
    match day.trim() {
        "off" if current == Schedule::Off => Some(Schedule::Off),
        d => {
            let d = UpdateDay::parse(d)?;
            Some(match day_from(d) {
                None => Schedule::Daily { hour },
                Some(day) => Schedule::Weekly { day, hour },
            })
        }
    }
}

/// Retention from the Keep selects: only the listed numbers (or the ones in force now).
fn parse_keep(recent: &str, monthly: &str, s: Schedule, now: Retention) -> Option<Retention> {
    let recent: u32 = recent.trim().parse().ok()?;
    let monthly: u32 = monthly.trim().parse().ok()?;
    let daily = matches!(s, Schedule::Daily { .. });
    let list: &[u32] = if daily { &DAILY_KEEP } else { &WEEKLY_KEEP };
    if !(list.contains(&recent) || recent == recent_kept(s, now)) {
        return None;
    }
    if !(MONTHLY_KEEP.contains(&monthly) || monthly == now.monthly) {
        return None;
    }
    let r = if daily {
        Retention {
            daily: recent,
            weekly: 0,
            monthly,
        }
    } else {
        Retention {
            daily: 0,
            weekly: recent,
            monthly,
        }
    };
    r.validate().ok().map(|()| r)
}

/// Retention for a new schedule: the recent ones follow it (daily or weekly), monthly stays.
fn retention_for(s: Schedule, now: Retention, before: Schedule) -> Retention {
    let was_daily = matches!(before, Schedule::Daily { .. });
    let is_daily = matches!(s, Schedule::Daily { .. });
    if was_daily == is_daily {
        return now;
    }
    if is_daily {
        Retention {
            daily: DAILY_KEEP[0],
            weekly: 0,
            monthly: now.monthly,
        }
    } else {
        Retention {
            daily: 0,
            weekly: WEEKLY_KEEP[1],
            monthly: now.monthly,
        }
    }
}

fn pick_flash() -> Option<Flash> {
    Some(Flash {
        text: "Pick from the lists.".into(),
        tone: Tone::Caution,
    })
}

/// Why settings can't change now (a backup or restore runs).
fn busy_flash(f: &Facts) -> Option<Flash> {
    let busy = f.status.running.is_some()
        || f.backing_up()
        || f.restoring().is_some()
        || f.restoring_all().is_some()
        || f.asked("init")
        || f.asked(melissa_backup::request::ADOPT_REQUEST);
    busy.then(|| Flash {
        text: "Melissa is backing up or restoring. Try again when it's done.".into(),
        tone: Tone::Attention,
    })
}

/// `POST /ui/settings/backups/start` (`day`, `hour`, `recent`, `monthly`): save the schedule and
/// what to keep, and start the first backup.
pub(super) async fn start(
    State(ui): State<Ui>,
    headers: HeaderMap,
    Form(form): Form<StartForm>,
) -> Response {
    let Some(env) = ui.settings.parts().backups.as_ref() else {
        return answer(
            &ui,
            &headers,
            false,
            ViewOpts {
                flash: not_here(),
                ..ViewOpts::default()
            },
        )
        .await;
    };
    let f = Facts::read(env);
    let flash = match parse_when(&form.day, &form.hour, f.schedule())
        .and_then(|s| parse_keep(&form.recent, &form.monthly, s, f.retention()).map(|r| (s, r)))
    {
        None => pick_flash(),
        Some(_) if busy_flash(&f).is_some() => busy_flash(&f),
        Some(_) if !f.set_up() => Some(Flash {
            text: "Set up the drive first.".into(),
            tone: Tone::Attention,
        }),
        Some((s, r)) => {
            let config = ConfigRequest {
                schedule: Some(s),
                retention: Some(r),
                ..ConfigRequest::default()
            };
            ask(&ui, &[Request::Config(config), Request::Run])
                .err()
                .and_then(|()| failed_flash())
        }
    };
    answer(
        &ui,
        &headers,
        false,
        ViewOpts {
            flash,
            ..ViewOpts::default()
        },
    )
    .await
}

/// `POST /ui/settings/backups/run`: back up now.
pub(super) async fn run(State(ui): State<Ui>, headers: HeaderMap) -> Response {
    let Some(env) = ui.settings.parts().backups.as_ref() else {
        return answer(
            &ui,
            &headers,
            false,
            ViewOpts {
                flash: not_here(),
                ..ViewOpts::default()
            },
        )
        .await;
    };
    let f = Facts::read(env);
    let flash = if let Some(b) = busy_flash(&f) {
        if f.backing_up() {
            None
        } else {
            Some(b)
        }
    } else if !f.set_up() {
        Some(Flash {
            text: "Set up the drive first.".into(),
            tone: Tone::Attention,
        })
    } else if !f.backup_drive().is_some_and(|d| d.connected) {
        Some(Flash {
            text: "Plug in the drive first.".into(),
            tone: Tone::Attention,
        })
    } else {
        ask(&ui, &[Request::Run])
            .err()
            .and_then(|()| failed_flash())
    };
    answer(
        &ui,
        &headers,
        false,
        ViewOpts {
            flash,
            ..ViewOpts::default()
        },
    )
    .await
}

/// `POST /ui/settings/backups/when` (`day` = daily|mon..sun, `hour` = 00..23).
pub(super) async fn when(
    State(ui): State<Ui>,
    headers: HeaderMap,
    Form(form): Form<WhenForm>,
) -> Response {
    let Some(env) = ui.settings.parts().backups.as_ref() else {
        return answer(
            &ui,
            &headers,
            false,
            ViewOpts {
                flash: not_here(),
                ..ViewOpts::default()
            },
        )
        .await;
    };
    let f = Facts::read(env);
    let before = f.schedule();
    let flash = match parse_when(&form.day, &form.hour, before) {
        None => pick_flash(),
        Some(_) if busy_flash(&f).is_some() => busy_flash(&f),
        Some(s) => {
            let config = ConfigRequest {
                schedule: Some(s),
                retention: Some(retention_for(s, f.retention(), before)),
                ..ConfigRequest::default()
            };
            ask(&ui, &[Request::Config(config)])
                .err()
                .and_then(|()| failed_flash())
        }
    };
    answer(
        &ui,
        &headers,
        false,
        ViewOpts {
            flash,
            ..ViewOpts::default()
        },
    )
    .await
}

/// `POST /ui/settings/backups/keep` (`recent`, `monthly`).
pub(super) async fn keep(
    State(ui): State<Ui>,
    headers: HeaderMap,
    Form(form): Form<KeepForm>,
) -> Response {
    let Some(env) = ui.settings.parts().backups.as_ref() else {
        return answer(
            &ui,
            &headers,
            false,
            ViewOpts {
                flash: not_here(),
                ..ViewOpts::default()
            },
        )
        .await;
    };
    let f = Facts::read(env);
    let flash = match parse_keep(&form.recent, &form.monthly, f.schedule(), f.retention()) {
        None => pick_flash(),
        Some(_) if busy_flash(&f).is_some() => busy_flash(&f),
        Some(r) => {
            let config = ConfigRequest {
                retention: Some(r),
                ..ConfigRequest::default()
            };
            ask(&ui, &[Request::Config(config)])
                .err()
                .and_then(|()| failed_flash())
        }
    };
    answer(
        &ui,
        &headers,
        false,
        ViewOpts {
            flash,
            ..ViewOpts::default()
        },
    )
    .await
}

#[derive(Deserialize, Default)]
pub(super) struct RestoreForm {
    #[serde(default)]
    app: String,
    /// `latest` or a backup's Unix time from root's list.
    #[serde(default)]
    at: String,
    #[serde(default)]
    confirm: String,
}

/// `POST /ui/settings/backups/restore` (`app`, `at`, `confirm` = RESTORE): restore one app
/// from a backup. The backup must be on root's list and hold the app (before the list is
/// there: the latest backup, from the last run's report); root checks again and keeps the data
/// it replaces for 7 days.
pub(super) async fn restore(
    State(ui): State<Ui>,
    headers: HeaderMap,
    Form(form): Form<RestoreForm>,
) -> Response {
    if let Some(r) = super::setup::owner_only() {
        return r;
    }
    let Some(env) = ui.settings.parts().backups.as_ref() else {
        return answer(
            &ui,
            &headers,
            false,
            ViewOpts {
                flash: not_here(),
                ..ViewOpts::default()
            },
        )
        .await;
    };
    let f = Facts::read(env);
    let app = form.app.trim();
    let at = parse_at(&f, &form.at);
    // On root's list, "latest" is sent as the run it means there (the same rule as root's).
    let mut chosen = at.ok().flatten();
    let known = match (&at, &f.snapshots) {
        (Err(()), _) => false,
        (Ok(at), Some(_)) => match f.app_run(app, *at) {
            Some(r) if r.apps.iter().any(|a| a.name == app) => {
                chosen = Some(r.time);
                true
            }
            _ => false,
        },
        (Ok(_), None) => f.status.last_backup.as_ref().is_some_and(|r| {
            r.items.iter().any(|i| {
                i.ok && !i.snapshots.is_empty() && i.item.strip_prefix("app:") == Some(app)
            })
        }),
    };
    let refused = if at.is_err() {
        Some("Choose a backup from the list.")
    } else if !melissa_appspec::valid_app_name(app) || !known {
        Some("That backup doesn't hold this app. Choose another app or backup.")
    } else if form.confirm.trim() != RESTORE_WORD {
        Some("Type RESTORE to confirm.")
    } else if busy_flash(&f).is_some() {
        Some("Melissa is backing up or restoring. Try again when it's done.")
    } else if !f.backup_drive().is_some_and(|d| d.connected) {
        Some("Plug in the drive first.")
    } else {
        None
    };
    if let Some(why) = refused {
        return answer(
            &ui,
            &headers,
            false,
            ViewOpts {
                restore_error: Some(why.into()),
                ..ViewOpts::default()
            },
        )
        .await;
    }
    let flash = ask(
        &ui,
        &[Request::RestoreApp {
            app: app.to_string(),
            at: chosen,
        }],
    )
    .err()
    .and_then(|()| failed_flash());
    answer(
        &ui,
        &headers,
        false,
        ViewOpts {
            flash,
            ..ViewOpts::default()
        },
    )
    .await
}

#[derive(Deserialize, Default)]
pub(super) struct RestoreAllForm {
    #[serde(default)]
    at: String,
    #[serde(default)]
    confirm: String,
    /// The tick for a backup that isn't encrypted ([`PLAIN_FIELD`]).
    #[serde(default)]
    unencrypted: Option<String>,
}

/// The tick a whole restore from backups that aren't encrypted needs.
pub(crate) const PLAIN_FIELD: &str = "unencrypted";
/// Its words.
pub(crate) const PLAIN_TICK: &str = "This backup isn\u{2019}t encrypted, so anyone who had the drive could have changed it. Restore only its chats and files.";
/// What a whole restore from backups that aren't encrypted brings back (PLAN Q113 (e)).
pub(crate) const PLAIN_COMES_BACK: &str = "Chats and files, as they were in that backup. Each app\u{2019}s data comes back when you install it again";
/// What starts fresh instead (stays as it is on this device).
pub(crate) const PLAIN_FRESH: &str = "Sign-ins, AI providers, agents and their permissions, schedules and device settings. Melissa keeps this device\u{2019}s, because anyone who had the drive could have changed them";

/// Why a whole-device restore wasn't asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WholeRefused {
    Confirm,
    Plain,
    Choose,
    Listing,
    NoState,
    Newer,
    Busy,
    Plug,
}

impl WholeRefused {
    pub(crate) const ALL: [Self; 8] = [
        Self::Confirm,
        Self::Plain,
        Self::Choose,
        Self::Listing,
        Self::NoState,
        Self::Newer,
        Self::Busy,
        Self::Plug,
    ];

    pub(crate) fn words(self) -> &'static str {
        match self {
            Self::Confirm => "Type RESTORE to confirm.",
            Self::Plain => "This backup isn't encrypted. Tick the box to restore it anyway.",
            Self::Choose => "Choose a backup from the list.",
            Self::Listing => "Melissa is still reading the list of backups. Try again in a minute.",
            Self::NoState => {
                "That backup holds no copy of Melissa's settings, so it can't restore the whole device. Choose another."
            }
            Self::Newer => {
                "A newer Melissa made that backup. Update this one first, or choose an older backup."
            }
            Self::Busy => "Melissa is backing up or restoring. Try again when it's done.",
            Self::Plug => "Plug in the backup drive first.",
        }
    }

    /// Its short name in a redirect (`?e=`): fixed words only, never what was typed.
    pub(crate) fn code(self) -> &'static str {
        match self {
            Self::Confirm => "confirm",
            Self::Plain => "plain",
            Self::Choose => "choose",
            Self::Listing => "listing",
            Self::NoState => "no-state",
            Self::Newer => "newer",
            Self::Busy => "busy",
            Self::Plug => "plug",
        }
    }
}

/// Why a whole-device restore can't be asked for now (Settings and the first-run page), or the
/// request to send: the backup chosen ("latest" resolved by root's rule, [`latest_whole`], and
/// sent as its time) and, for backups that aren't encrypted, the owner's tick.
pub(crate) fn check_restore_all(
    f: &Facts,
    confirm: &str,
    at: &str,
    plain_ok: bool,
    release: &str,
) -> Result<Request, WholeRefused> {
    if confirm.trim() != RESTORE_WORD {
        return Err(WholeRefused::Confirm);
    }
    let unencrypted = !f.status.encrypted;
    if unencrypted && !plain_ok {
        return Err(WholeRefused::Plain);
    }
    let at = parse_at(f, at).map_err(|()| WholeRefused::Choose)?;
    let run = f.run(at).ok_or(WholeRefused::Listing)?;
    if let Some(why) = whole_refusal(run, release) {
        return Err(why);
    }
    if busy_flash(f).is_some() {
        return Err(WholeRefused::Busy);
    }
    if !f.backup_drive().is_some_and(|d| d.connected) || !f.set_up() {
        return Err(WholeRefused::Plug);
    }
    Ok(Request::RestoreAll {
        at: Some(run.time),
        unencrypted,
    })
}

/// `POST /ui/settings/backups/restore-all` (`at`, `confirm` = RESTORE; password again): put the
/// whole device back as it was in a backup on root's list. Root stops Melissa, keeps a 7-day
/// safety copy, restores her settings, starts a fresh cluster and restores every app.
pub(super) async fn restore_all(
    State(ui): State<Ui>,
    headers: HeaderMap,
    Form(form): Form<RestoreAllForm>,
) -> Response {
    if let Some(r) = super::setup::owner_only() {
        return r;
    }
    let Some(env) = ui.settings.parts().backups.as_ref() else {
        return answer(
            &ui,
            &headers,
            false,
            ViewOpts {
                flash: not_here(),
                ..ViewOpts::default()
            },
        )
        .await;
    };
    let f = Facts::read(env);
    let release = ui.settings.parts().release.version.clone();
    let plain_ok = form.unencrypted.as_deref() == Some("on");
    let request = match check_restore_all(&f, &form.confirm, &form.at, plain_ok, &release) {
        Ok(r) => r,
        Err(why) => {
            return answer(
                &ui,
                &headers,
                false,
                ViewOpts {
                    whole_error: Some(why.words().into()),
                    ..ViewOpts::default()
                },
            )
            .await;
        }
    };
    let flash = ask(&ui, &[request]).err().and_then(|()| failed_flash());
    answer(
        &ui,
        &headers,
        false,
        ViewOpts {
            flash,
            ..ViewOpts::default()
        },
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use melissa_backup::status::{ItemResult, Running};

    fn report(items: Vec<ItemResult>) -> Report {
        Report {
            trigger: "scheduled".into(),
            started: 100,
            finished: 940,
            ok: items.iter().all(|i| i.ok),
            items,
            ..Report::default()
        }
    }

    fn app_item(name: &str, ok: bool) -> ItemResult {
        ItemResult {
            mode: Some("dump".into()),
            snapshots: vec!["ab12".into()],
            ..if ok {
                ItemResult::ok(format!("app:{name}"))
            } else {
                ItemResult::failed(format!("app:{name}"), "boom")
            }
        }
    }

    #[test]
    fn sizes_and_durations_read_well() {
        assert_eq!(size_words(4_000_787_030_016), "4\u{a0}TB");
        assert_eq!(size_words(2_100_000_000_000), "2.1\u{a0}TB");
        assert_eq!(size_words(51_200_000_000), "51\u{a0}GB");
        assert_eq!(size_words(640_000_000), "640\u{a0}MB");
        assert_eq!(size_words(12), "1\u{a0}MB");
        assert_eq!(took_words(30), "took under a minute");
        assert_eq!(took_words(14 * 60 + 5), "took 14\u{a0}min");
        assert_eq!(took_words(65 * 60), "took 1\u{a0}h 5\u{a0}min");
    }

    #[test]
    fn a_failed_app_is_named_and_the_others_counted() {
        let r = report(vec![
            ItemResult::ok("item:state"),
            app_item("nextcloud", true),
            app_item("photos", false),
            app_item("notes", true),
            ItemResult::ok("retention"),
        ]);
        let (text, tone) = failure_words(&r).unwrap();
        assert_eq!(text, "photos wasn't backed up. The other 2 apps are.");
        assert_eq!(tone, Tone::Caution);
        let ok = report(vec![app_item("a", true)]);
        assert_eq!(failure_words(&ok), None);
        let ret = report(vec![
            app_item("a", true),
            ItemResult::failed("retention", "x"),
        ]);
        assert_eq!(failure_words(&ret).unwrap().1, Tone::Attention);
        let missing = Report {
            error: Some("the backup drive is not connected: /x".into()),
            ..Report::default()
        };
        assert!(failure_words(&missing)
            .unwrap()
            .0
            .contains("wasn't connected"));
    }

    #[test]
    fn steps_in_words_count_the_apps() {
        let apps = vec!["nextcloud".to_string(), "photos".to_string()];
        assert_eq!(
            backup_step_words("app photos", &apps),
            "Backing up photos (2 of 2)\u{2026}"
        );
        assert_eq!(
            backup_step_words("app new", &apps),
            "Backing up new\u{2026}"
        );
        assert_eq!(
            restore_step_words("stopping the app", "notes"),
            "Stopping notes\u{2026}"
        );
    }

    #[test]
    fn when_and_keep_take_only_the_listed_values() {
        let weekly = Schedule::default();
        assert_eq!(
            parse_when("sun", "03", weekly),
            Some(Schedule::Weekly {
                day: Day::Sun,
                hour: 3
            })
        );
        assert_eq!(
            parse_when("daily", "23", weekly),
            Some(Schedule::Daily { hour: 23 })
        );
        for (d, h) in [("sun", "24"), ("sun", "3"), ("funday", "03"), ("off", "03")] {
            assert_eq!(parse_when(d, h, weekly), None, "{d} {h}");
        }
        assert_eq!(parse_when("off", "03", Schedule::Off), Some(Schedule::Off));
        let r = Retention::default();
        assert_eq!(
            parse_keep("8", "12", weekly, r),
            Some(Retention {
                daily: 0,
                weekly: 8,
                monthly: 12
            })
        );
        assert_eq!(parse_keep("5", "6", weekly, r), None);
        assert_eq!(parse_keep("4", "7", weekly, r), None);
        let daily = Schedule::Daily { hour: 3 };
        assert_eq!(
            parse_keep("14", "0", daily, r),
            Some(Retention {
                daily: 14,
                weekly: 0,
                monthly: 0
            })
        );
        // Switching to daily: the recent ones follow, monthly stays.
        assert_eq!(
            retention_for(daily, r, weekly),
            Retention {
                daily: 7,
                weekly: 0,
                monthly: 6
            }
        );
        assert_eq!(retention_for(weekly, r, weekly), r);
    }

    fn facts() -> Facts {
        Facts {
            status: Status::default(),
            status_error: None,
            drives: Some(
                melissa_hoststatus::parse(include_str!(
                    "../../../hoststatus/testdata/drives-format1.json"
                ))
                .unwrap(),
            ),
            drives_error: None,
            waiting: Vec::new(),
            pending_config: None,
            drive_waiting: None,
            scanning: false,
            key_waiting: false,
            stale: Vec::new(),
            snapshots: None,
        }
    }

    #[test]
    fn the_stage_follows_the_real_state() {
        let mut f = facts();
        f.drives = None;
        assert!(matches!(stage(&f, false), Stage::Unavailable(_)));
        // An unreadable status is never a setup step.
        let mut f = facts();
        f.status_error = Some("bad".into());
        assert!(matches!(stage(&f, false), Stage::Unavailable(_)));
        let mut f = facts();
        let target = f.target();
        if target.is_none() {
            assert_eq!(stage(&f, false), Stage::Drive);
            return;
        }
        assert_eq!(stage(&f, false), Stage::Encryption);
        assert_eq!(stage(&f, true), Stage::Drive);
        f.waiting.push("init".into());
        assert_eq!(stage(&f, false), Stage::SettingUp);
        f.waiting.clear();
        f.status.ready = true;
        f.status.target = target;
        f.status.recovery_key_pending = true;
        f.key_waiting = true;
        assert_eq!(stage(&f, false), Stage::Key);
        f.waiting.push("ack-key".into());
        assert_eq!(stage(&f, false), Stage::Schedule);
        f.waiting = vec!["run".into()];
        assert_eq!(stage(&f, false), Stage::Normal);
        f.waiting = vec!["restore-notes".into()];
        assert_eq!(stage(&f, false), Stage::Restoring("notes".into()));
        f.waiting.clear();
        f.status.running = Some(Running {
            action: "restore photos".into(),
            started: 1,
            step: "stopping the app".into(),
        });
        assert_eq!(stage(&f, false), Stage::Restoring("photos".into()));
        f.drive_waiting = Some("abcd".into());
        assert_eq!(stage(&f, false), Stage::GettingDrive("abcd".into()));
    }

    #[test]
    fn drive_rows_explain_why_a_drive_cant_be_used() {
        let f = facts();
        let rows = drive_rows(&f);
        assert!(!rows.is_empty());
        // Usable rows first, at most one chosen, never a disabled one.
        let first_disabled = rows.iter().position(|r| r.disabled).unwrap_or(rows.len());
        assert!(rows[first_disabled..].iter().all(|r| r.disabled));
        assert!(rows.iter().filter(|r| r.checked).count() <= 1);
        assert!(rows.iter().all(|r| !(r.checked && r.disabled)));
        let drives = f.drives.as_ref().unwrap();
        for d in &drives.drives {
            let row = rows.iter().find(|r| r.id == d.id).unwrap();
            if !d.usable {
                assert!(row.disabled, "{}", d.id);
                assert!(!row.sub.is_empty());
            }
            if d.reason == Some(Reason::InUse) {
                assert!(
                    row.sub
                        .contains("The host already uses this disk (at /srv/data)"),
                    "{}",
                    row.sub
                );
            } else if d.system {
                assert!(row.sub.contains("Melissa runs on this disk"), "{}", row.sub);
            }
            if d.id.starts_with("55555555") {
                assert!(row.disabled && row.sub.contains("same id"), "{}", row.sub);
            }
        }
    }
}
