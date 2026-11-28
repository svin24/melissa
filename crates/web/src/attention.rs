//! Needs attention (owner, 2026-11-28; Penpot "Draft — Needs attention & alerts" and
//! "Draft — Disk space"): what Melissa can't fix alone, checked about once a minute by a
//! small task in the server ([`watch`]), shown on `/attention` and as the section bar's
//! status item (grey when all is fine, honey for a warning, red for something broken).
//!
//! Each item is one plain sentence and one action. Ongoing problems (a provider signed out,
//! an app failing, a full disk, a backup overdue or its drive missing, a recovery key not
//! confirmed, a rollback that didn't finish) go away by themselves when fixed; things that
//! happened (a failed backup, a failed update, an install refused for space) can be
//! dismissed. Sources:
//!
//! - provider sign-ins: the backend an agent runs on has no sign-in any more (the same live
//!   check as the agent menu: its CLI's login file is gone). Such agents also show "Sign-in
//!   expired" in the sidebar's Needs attention group (red);
//! - apps whose phase is `failing` (failed or crash-looping; red);
//! - the system disk (`melissa_settings::disk`): honey under 15 % or 20 GiB free, red under
//!   5 % or 5 GiB, the smaller threshold of each pair;
//! - backups (`crates/backup`'s `status.json`, read by the server: [`BackupFacts`]): the last
//!   run failed, none for more than 8 days, the drive missing, the recovery key not confirmed;
//! - updates (the host helper's `status.json`): a version that didn't start (held), a failed
//!   update in `last.json`, `datastore_error`;
//! - installs refused for space ([`Attention::install_refused`], from the deploy check).
//!
//! What is open, dismissed, recently resolved and already notified is kept in
//! `<state>/attention.json` (melissa-statefile), so dismissals stick across restarts and a
//! restart doesn't notify again. New items go out as Web Push notifications to the owner's
//! devices that turned them on (title and one sentence, never secrets or content).

use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

use melissa_settings::disk::{size_words, DiskProbe, Level};
use serde::{Deserialize, Serialize};

use crate::components::{StatusHint, StatusLevel};

/// How often the server looks.
pub const CHECK_EVERY: Duration = Duration::from_secs(60);
/// How long resolved items and recorded events stay listed.
const KEEP_SECS: u64 = 7 * 24 * 3600;
/// A dismissal outlives its item by this much (an item that comes back soon stays dismissed).
const DISMISS_KEEP_SECS: u64 = 30 * 24 * 3600;
/// An item that went away and came back within this time isn't notified again.
const RENOTIFY_SECS: u64 = 6 * 3600;
/// No backup for longer than this: overdue (owner, 2026-11-28).
const OVERDUE_SECS: u64 = 8 * 24 * 3600;

/// Where the Backups settings live.
pub const BACKUPS_URL: &str = "/settings/backups";
/// Where the Updates settings live.
pub const UPDATES_URL: &str = "/settings/updates";
/// Where to look for space ("Free space"): Usage and resources.
pub const FREE_SPACE_URL: &str = "/usage";

/// `attention.json`'s format.
pub static FORMAT: melissa_statefile::JsonFormat = melissa_statefile::Format {
    name: "needs attention",
    current: 1,
    migrations: &[],
    v1_marker: true,
};

/// Red or honey.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Warn,
    Broken,
}

impl Severity {
    pub(crate) fn level(self) -> StatusLevel {
        match self {
            Self::Warn => StatusLevel::Warn,
            Self::Broken => StatusLevel::Broken,
        }
    }
}

/// How the item's time leads its sentence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum When {
    /// No time.
    None,
    /// "Today, 03:12." (when it happened).
    At,
    /// "Since 10:42." (when Melissa first saw it).
    Since,
}

/// One thing that needs the owner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Item {
    /// Stable while it is the same problem (`disk:low`, `app:photos`, `backup:failed:<time>`).
    pub key: String,
    pub severity: Severity,
    pub title: String,
    /// One plain sentence (after the time, if any).
    pub body: String,
    pub when: When,
    /// Unix seconds for [`When::At`] / [`When::Since`].
    #[serde(default)]
    pub at: u64,
    /// The one action: label and where it leads (a same-origin path).
    pub action: Option<(String, String)>,
    /// It already happened: Dismiss takes it away.
    pub dismissable: bool,
}

/// Something that was open and isn't any more.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Resolved {
    pub key: String,
    pub title: String,
    pub at: u64,
    /// Dismissed by the owner (else it went away by itself).
    pub dismissed: bool,
}

/// What the backups report, as Needs attention needs it (the server reads `crates/backup`'s
/// `status.json` with its reader and fills this in).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BackupFacts {
    /// A backup drive is set up.
    pub configured: bool,
    /// Something runs now.
    pub running: bool,
    pub last_run: Option<BackupRun>,
    /// When the last backup finished with everything backed up.
    pub last_ok: Option<u64>,
    /// A scheduled backup waits because the drive isn't there.
    pub waiting_for_drive: bool,
    /// A new recovery key waits for the owner to confirm they kept it.
    pub key_pending: bool,
}

/// The last backup run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BackupRun {
    pub started: u64,
    pub finished: u64,
    pub ok: bool,
    /// The whole run failed (drive missing, wrong key), not just some apps.
    pub whole: bool,
    /// Apps (by name) that weren't backed up.
    pub failed_apps: Vec<String>,
    /// Apps that were.
    pub ok_apps: usize,
}

/// Reads the backup status (None: backups aren't on this install, or the status can't be
/// read).
pub type BackupFn = Arc<dyn Fn() -> Option<BackupFacts> + Send + Sync>;

/// Where Needs attention looks, besides the agents and apps.
#[derive(Clone)]
pub struct Sources {
    pub backup: Option<BackupFn>,
    pub disk: Option<DiskProbe>,
}

impl Sources {
    /// Nothing outside the agents and apps (tests, routers without a device).
    pub fn none() -> Self {
        Self {
            backup: None,
            disk: None,
        }
    }
}

/// What is kept in `attention.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct Saved {
    /// What was open at the last check (to record what went away while Melissa was off).
    open: Vec<Item>,
    /// Dismissed keys and when.
    dismissed: BTreeMap<String, u64>,
    /// Keys and when they were last open (notified once; again only after a while away).
    notified: BTreeMap<String, u64>,
    /// Resolved in the last days, newest first.
    resolved: Vec<Resolved>,
    /// Things that happened and aren't in any status file (an install refused for space).
    events: Vec<Item>,
    /// Backends Melissa has seen signed in: only those "need signing in again" (a provider
    /// never signed in is first-run setup's business, not an alert).
    signed_in: BTreeSet<String>,
}

struct State {
    saved: Saved,
    /// Agents whose provider sign-in is gone (`lead` or the helper's id).
    signed_out: BTreeSet<String>,
    /// The file is a newer Melissa's: read, never written.
    read_only: bool,
    /// The last check (unix seconds; not kept: the file is written only when what it holds
    /// changes, not every minute).
    checked: u64,
    /// When a check last saved (for [`NOTIFIED_SAVE_SECS`]).
    saved_at: u64,
}

/// An unchanged file is still saved this often while items stay open, so the times they were
/// last seen survive a restart (no repeat notification for them).
const NOTIFIED_SAVE_SECS: u64 = 3600;

struct Inner {
    file: Option<PathBuf>,
    sources: Sources,
    state: Mutex<State>,
    /// Moves whenever the status item or the sidebar's sign-in states change.
    changes: tokio::sync::watch::Sender<u64>,
    /// Run the periodic check (the server's; not in tests).
    watch: bool,
}

/// Needs attention's store. Cheap to clone.
#[derive(Clone)]
pub struct Attention {
    inner: Arc<Inner>,
}

impl Attention {
    /// The server's: kept in `file`, checked every [`CHECK_EVERY`] once the router is built.
    pub fn open(file: PathBuf, sources: Sources) -> Self {
        let (saved, read_only) = match melissa_statefile::read_json::<Saved>(&file, &FORMAT) {
            Ok(Some(l)) => (l.value, l.read_only),
            Ok(None) => (Saved::default(), false),
            Err(e) => {
                tracing::error!("{e}; Needs attention starts empty (dismissals are not kept)");
                (Saved::default(), e.is_newer())
            }
        };
        Self::build(Some(file), sources, saved, read_only, true)
    }

    /// Nothing kept and no periodic check (routers built for tests).
    pub fn in_memory(sources: Sources) -> Self {
        Self::build(None, sources, Saved::default(), false, false)
    }

    fn build(
        file: Option<PathBuf>,
        sources: Sources,
        saved: Saved,
        read_only: bool,
        watch: bool,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                file,
                sources,
                state: Mutex::new(State {
                    saved,
                    signed_out: BTreeSet::new(),
                    read_only,
                    checked: 0,
                    saved_at: 0,
                }),
                changes: tokio::sync::watch::Sender::new(0),
                watch,
            }),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        // A panic while holding the lock leaves plain data behind; keep using it.
        self.inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub(crate) fn sources(&self) -> &Sources {
        &self.inner.sources
    }

    pub(crate) fn watching(&self) -> bool {
        self.inner.watch
    }

    /// Wakes when the status item or the sign-in states change.
    pub(crate) fn changes(&self) -> tokio::sync::watch::Receiver<u64> {
        self.inner.changes.subscribe()
    }

    /// The status item: the owner's (others see nothing open).
    pub(crate) fn hint(&self, owner: bool) -> StatusHint {
        if !owner {
            return StatusHint::default();
        }
        hint_of(&self.state().saved.open)
    }

    /// Agents whose provider sign-in is gone (`lead` or a helper's id).
    pub(crate) fn signed_out(&self) -> BTreeSet<String> {
        self.state().signed_out.clone()
    }

    /// What is open now, worst first.
    pub(crate) fn open_items(&self) -> Vec<Item> {
        self.state().saved.open.clone()
    }

    /// Resolved in the last 7 days, newest first.
    pub(crate) fn resolved(&self) -> Vec<Resolved> {
        self.state().saved.resolved.clone()
    }

    /// When Melissa last looked (None: not yet).
    pub(crate) fn checked(&self) -> Option<u64> {
        Some(self.state().checked).filter(|c| *c > 0)
    }

    /// Remember the backends seen signed in now; returns every backend ever seen signed in.
    pub(crate) fn remember_signed_in(
        &self,
        now: impl IntoIterator<Item = String>,
    ) -> BTreeSet<String> {
        let mut st = self.state();
        let before = st.saved.signed_in.len();
        st.saved.signed_in.extend(now);
        if st.saved.signed_in.len() != before {
            self.save(&st);
        }
        st.saved.signed_in.clone()
    }

    /// Dismiss an open item that already happened. False: no such item, or it is an ongoing
    /// problem (those go away when fixed).
    pub(crate) fn dismiss(&self, key: &str, now: u64) -> bool {
        let mut st = self.state();
        let Some(pos) = st
            .saved
            .open
            .iter()
            .position(|i| i.key == key && i.dismissable)
        else {
            return false;
        };
        let item = st.saved.open.remove(pos);
        st.saved.dismissed.insert(item.key.clone(), now);
        st.saved.resolved.insert(
            0,
            Resolved {
                key: item.key,
                title: item.title,
                at: now,
                dismissed: true,
            },
        );
        self.save(&st);
        drop(st);
        self.touch();
        true
    }

    /// An install was refused because the system disk would be too full (the deploy check).
    /// Shown until dismissed or for 7 days.
    pub fn install_refused(&self, refusal: &InstallRefused, now: u64) {
        let app = crate::feed::display_app(&refusal.app);
        let mut body = format!(
            "Not enough space on the system disk ({} free, needs about {}).",
            size_words(refusal.free),
            size_words(refusal.needed)
        );
        if let Some((drive, free)) = &refusal.drive {
            body.push_str(&format!(" {drive} has {} free.", size_words(*free)));
        }
        let item = Item {
            key: format!("install:{}:{now}", refusal.app),
            severity: Severity::Warn,
            title: if refusal.update {
                format!("{app} didn't update")
            } else {
                format!("{app} didn't install")
            },
            body,
            when: When::At,
            at: now,
            action: Some(("Free space".into(), FREE_SPACE_URL.into())),
            dismissable: true,
        };
        let mut st = self.state();
        let same_app = format!("install:{}:", refusal.app);
        st.saved.events.retain(|e| !e.key.starts_with(&same_app));
        st.saved.events.push(item);
        // The next check (within a minute) shows it and notifies.
        self.save(&st);
    }

    fn touch(&self) {
        self.inner.changes.send_modify(|n| *n = n.wrapping_add(1));
    }

    fn save(&self, st: &State) {
        let Some(file) = &self.inner.file else {
            return;
        };
        if st.read_only {
            return;
        }
        if let Err(e) = melissa_statefile::save_json(file, &FORMAT, &st.saved, false) {
            tracing::warn!("Needs attention not saved: {e}");
        }
    }

    /// Take a check's result (`computed`: every problem now; `signed_out`: the agents whose
    /// sign-in is gone): record what went away, keep dismissals, save, wake live pages when
    /// something they show changed. Returns the items to notify about (new, not notified in
    /// the last hours).
    pub(crate) fn apply(
        &self,
        now: u64,
        computed: Vec<Item>,
        signed_out: BTreeSet<String>,
    ) -> Vec<Item> {
        let mut st = self.state();
        let before_hint = hint_of(&st.saved.open);
        let before_out = std::mem::replace(&mut st.signed_out, signed_out);
        let saved_at = st.saved_at;
        let saved = &mut st.saved;
        let before = (
            saved.events.len(),
            saved.dismissed.len(),
            saved.resolved.len(),
            saved.resolved.first().map(|r| (r.key.clone(), r.at)),
        );
        saved
            .events
            .retain(|e| now.saturating_sub(e.at) < KEEP_SECS);
        let mut all: Vec<Item> = Vec::new();
        for item in computed.into_iter().chain(saved.events.iter().cloned()) {
            if !all.iter().any(|i| i.key == item.key) {
                all.push(item);
            }
        }
        let keys: BTreeSet<String> = all.iter().map(|i| i.key.clone()).collect();
        // Dismissals: kept while their item is around and for a while after.
        saved
            .dismissed
            .retain(|k, at| keys.contains(k) || now.saturating_sub(*at) < DISMISS_KEEP_SECS);
        let mut open: Vec<Item> = all
            .into_iter()
            .filter(|i| !saved.dismissed.contains_key(&i.key))
            .map(|mut i| {
                // "Since": when Melissa first saw it.
                if i.when == When::Since {
                    i.at = saved
                        .open
                        .iter()
                        .find(|o| o.key == i.key)
                        .map_or(now, |o| o.at);
                }
                i
            })
            .collect();
        open.sort_by_key(|i| std::cmp::Reverse(i.severity));
        for old in &saved.open {
            if !open.iter().any(|i| i.key == old.key) && !saved.dismissed.contains_key(&old.key) {
                saved.resolved.insert(
                    0,
                    Resolved {
                        key: old.key.clone(),
                        title: old.title.clone(),
                        at: now,
                        dismissed: false,
                    },
                );
            }
        }
        saved
            .resolved
            .retain(|r| now.saturating_sub(r.at) < KEEP_SECS);
        let fresh: Vec<Item> = open
            .iter()
            .filter(|i| {
                saved
                    .notified
                    .get(&i.key)
                    .is_none_or(|t| now.saturating_sub(*t) > RENOTIFY_SECS)
            })
            .cloned()
            .collect();
        // When each open item was last seen (in memory every check; a new key is saved).
        let mut first_seen = false;
        for i in &open {
            first_seen |= saved.notified.insert(i.key.clone(), now).is_none();
        }
        let notified_before = saved.notified.len();
        saved
            .notified
            .retain(|_, t| now.saturating_sub(*t) < KEEP_SECS);
        let changed = saved.open != open;
        saved.open = open;
        let after = (
            saved.events.len(),
            saved.dismissed.len(),
            saved.resolved.len(),
            saved.resolved.first().map(|r| (r.key.clone(), r.at)),
        );
        // Written only when what it holds changed (not every minute), and hourly while items
        // stay open so their last-seen times survive a restart.
        let dirty = changed
            || first_seen
            || before != after
            || saved.notified.len() != notified_before
            || (!saved.open.is_empty() && now.saturating_sub(saved_at) >= NOTIFIED_SAVE_SECS);
        st.checked = now;
        let moved = changed || before_out != st.signed_out;
        if dirty {
            st.saved_at = now;
            self.save(&st);
        }
        let after_hint = hint_of(&st.saved.open);
        drop(st);
        if moved || before_hint != after_hint {
            self.touch();
        }
        fresh
    }
}

/// An install the deploy check refused (`melissa_cluster::SpaceRefusal`'s numbers).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallRefused {
    pub app: String,
    pub needed: u64,
    pub free: u64,
    pub total: u64,
    /// The drive with the most room: its name and free bytes.
    pub drive: Option<(String, u64)>,
    /// An update of an installed app (its new volumes didn't fit), else an install.
    pub update: bool,
}

fn hint_of(open: &[Item]) -> StatusHint {
    StatusHint {
        level: open
            .iter()
            .map(|i| i.severity.level())
            .max()
            .unwrap_or_default(),
        count: open.len(),
    }
}

// --- The checks -------------------------------------------------------------------------------

/// The system disk's item, if it is low or full.
pub(crate) fn disk_item(probe: &DiskProbe) -> Option<Item> {
    let drives = probe.drives();
    let space = probe.system_space(drives.as_ref())?;
    let (key, severity, title, after) = match space.level() {
        Level::Ok => return None,
        Level::Low => (
            "disk:low",
            Severity::Warn,
            "System disk almost full",
            "Apps can stop when it's full.",
        ),
        Level::Full => (
            "disk:full",
            Severity::Broken,
            "System disk full",
            "Apps can't save new files.",
        ),
    };
    Some(Item {
        key: key.into(),
        severity,
        title: title.into(),
        body: format!(
            "{} free of {}. {after}",
            size_words(space.free),
            size_words(space.total)
        ),
        when: When::None,
        at: 0,
        action: Some(("Free space".into(), FREE_SPACE_URL.into())),
        dismissable: false,
    })
}

/// The backups' items.
pub(crate) fn backup_items(b: &BackupFacts, now: u64) -> Vec<Item> {
    let open = |label: &str| Some((label.to_string(), BACKUPS_URL.to_string()));
    let mut out = Vec::new();
    if !b.configured {
        return out;
    }
    if let Some(run) = &b.last_run {
        let later_ok = b.last_ok.is_some_and(|ok| ok >= run.finished);
        if !run.ok && !later_ok && !b.running {
            let title = match run.failed_apps.as_slice() {
                [one] if !run.whole => {
                    format!("Backup failed for {}", crate::feed::display_app(one))
                }
                _ => "Backup failed".to_string(),
            };
            let body = if run.whole || run.ok_apps == 0 {
                "Nothing was backed up.".to_string()
            } else if run.ok_apps == 1 {
                "The other app is backed up.".to_string()
            } else {
                format!("The other {} apps are backed up.", run.ok_apps)
            };
            out.push(Item {
                key: format!("backup:failed:{}", run.started),
                severity: Severity::Broken,
                title,
                body,
                when: When::At,
                at: run.finished.max(run.started),
                action: open("Open Backups"),
                dismissable: true,
            });
        }
    }
    let last = b
        .last_ok
        .map(|t| format!("Last backup {}.", days_ago(now, t)))
        .unwrap_or_else(|| "No backup yet.".to_string());
    if b.waiting_for_drive {
        out.push(Item {
            key: "backup:drive".into(),
            severity: Severity::Warn,
            title: "Backup drive not connected".into(),
            body: format!("Plug in the backup drive to back up. {last}"),
            when: When::None,
            at: 0,
            action: open("Open Backups"),
            dismissable: false,
        });
    } else if !b.running
        && b.last_ok
            .is_some_and(|t| now.saturating_sub(t) > OVERDUE_SECS)
    {
        out.push(Item {
            key: "backup:overdue".into(),
            severity: Severity::Warn,
            title: "Backups are overdue".into(),
            body: last,
            when: When::None,
            at: 0,
            action: open("Open Backups"),
            dismissable: false,
        });
    }
    if b.key_pending {
        out.push(Item {
            key: "backup:key".into(),
            severity: Severity::Warn,
            title: "Recovery key not confirmed".into(),
            body: "Write down the backups' recovery key, then confirm it. Without it the \
                   backups can't be read."
                .into(),
            when: When::None,
            at: 0,
            action: open("Open Backups"),
            dismissable: false,
        });
    }
    out
}

/// "today", "yesterday", "9 days ago".
pub(crate) fn days_ago(now: u64, at: u64) -> String {
    match now.saturating_sub(at) / 86_400 {
        0 => "today".into(),
        1 => "yesterday".into(),
        n => format!("{n} days ago"),
    }
}

/// The updates' items, from the host helper's files.
pub(crate) fn update_items(state: &melissa_settings::updates::UpdateState) -> Vec<Item> {
    use melissa_settings::updates::HeldReason;
    let open = Some(("Open Updates".to_string(), UPDATES_URL.to_string()));
    let mut out = Vec::new();
    let running = state
        .status
        .as_ref()
        .and_then(|s| s.running.as_ref())
        .and_then(|r| r.version.clone());
    let held = state
        .status
        .as_ref()
        .and_then(|s| s.held.as_ref())
        .filter(|h| h.reason == HeldReason::Failed);
    if let Some(h) = held {
        let body = match (&h.version, &running) {
            (Some(v), Some(r)) => format!("{v} didn't start, so Melissa went back to {r}."),
            (Some(v), None) => format!("{v} didn't start, so Melissa went back."),
            _ => "The new version didn't start, so Melissa went back.".into(),
        };
        out.push(Item {
            key: format!("update:failed:{}", h.at),
            severity: Severity::Warn,
            title: "Update failed".into(),
            body,
            when: When::None,
            at: h.at,
            action: open.clone(),
            dismissable: true,
        });
    } else if let Some(l) = state.last.as_ref().filter(|l| {
        !l.ok
            && matches!(l.action.as_str(), "apply" | "auto")
            && matches!(
                l.kind.as_deref(),
                Some("download" | "no_start" | "not_running")
            )
    }) {
        let body = match l.kind.as_deref() {
            Some("download") => "The new version couldn't be downloaded. Melissa keeps running \
                                 the version she has."
                .to_string(),
            _ => "The new version didn't start, so Melissa went back.".to_string(),
        };
        out.push(Item {
            key: format!("update:failed:{}", l.at),
            severity: Severity::Warn,
            title: "Update failed".into(),
            body,
            when: When::At,
            at: l.at,
            action: open.clone(),
            dismissable: true,
        });
    }
    if state
        .status
        .as_ref()
        .is_some_and(|s| s.datastore_error.is_some())
    {
        out.push(Item {
            key: "update:datastore".into(),
            severity: Severity::Broken,
            title: "Going back to the earlier version didn't finish".into(),
            body: "Apps may not start until this is fixed. Updates says what to do.".into(),
            when: When::None,
            at: 0,
            action: open,
            dismissable: false,
        });
    }
    out
}

/// Who would use a signed-out provider.
#[derive(Default)]
struct SignInUsers {
    lead: Option<String>,
    helpers: Vec<String>,
    /// One of them has no provider to fall back to.
    stuck: bool,
}

/// The signed-out backend an agent would use (its current one, or one before it in its order
/// that it now skips), and whether it fell back to another one.
pub(crate) fn signed_out_backend(
    views: &[melissa_agent::lead::backends::BackendView],
) -> Option<(String, bool)> {
    let current = views.iter().position(|b| b.current);
    let upto = current.map_or(views.len(), |p| p + 1);
    let out = views[..upto]
        .iter()
        .find(|b| b.reason == Some("not_logged_in"))?;
    let fell_back = current.is_some_and(|p| views[p].name != out.name && views[p].available);
    Some((out.name.clone(), fell_back))
}

/// Who uses a signed-out provider: "Melissa", "Melissa and 2 helpers", "Research".
pub(crate) fn who_words(lead: Option<&str>, helpers: &[String]) -> String {
    match (lead, helpers) {
        (Some(l), []) => l.to_string(),
        (Some(l), [_]) => format!("{l} and 1 helper"),
        (Some(l), many) => format!("{l} and {} helpers", many.len()),
        (None, [one]) => one.clone(),
        (None, many) => format!("{} helpers", many.len()),
    }
}

impl crate::ui::Ui {
    /// Look at everything now: returns the problems and the agents whose sign-in is gone.
    pub(crate) async fn attention_now(&self, now: u64) -> (Vec<Item>, BTreeSet<String>) {
        let mut items = Vec::new();
        // Provider sign-ins: an agent's provider that it would use (its current one, or one
        // before it in its order that it skips) has no sign-in.
        let mut users: BTreeMap<String, SignInUsers> = BTreeMap::new();
        let mut signed_out = BTreeSet::new();
        let lead_views = self.lead.backends();
        let helpers: Vec<_> = self
            .lead
            .agents()
            .list()
            .into_iter()
            .filter_map(|a| Some((self.lead.agents().backends_of(&a.id).ok()?, a)))
            .collect();
        let seen_in = self.settings.attention().remember_signed_in(
            lead_views
                .iter()
                .chain(helpers.iter().flat_map(|(v, _)| v))
                .filter(|b| b.available)
                .map(|b| b.name.clone()),
        );
        let out_of = |views: &[melissa_agent::lead::backends::BackendView]| {
            signed_out_backend(views).filter(|(b, _)| seen_in.contains(b))
        };
        if let Some((b, fell_back)) = out_of(&lead_views) {
            signed_out.insert("lead".to_string());
            let u = users.entry(b).or_default();
            u.lead = Some(self.lead.agents().lead_name());
            u.stuck |= !fell_back;
        }
        for (views, a) in &helpers {
            if let Some((b, fell_back)) = out_of(views) {
                signed_out.insert(a.id.clone());
                let u = users.entry(b).or_default();
                u.helpers.push(a.name.clone());
                u.stuck |= !fell_back;
            }
        }
        for (backend, u) in users {
            let label = crate::feed::backend_label(&backend).to_string();
            let href = match self.settings.provider_of(&backend) {
                Some(p) => format!("/settings/providers?p={p}"),
                None => "/settings/providers".to_string(),
            };
            let who = who_words(u.lead.as_deref(), &u.helpers);
            let one = u.helpers.len() + usize::from(u.lead.is_some()) == 1;
            let body = match (u.stuck, one) {
                (true, _) => format!("{who} can't answer until then."),
                (false, true) => format!("{who} uses another provider until then."),
                (false, false) => format!("{who} use another provider until then."),
            };
            items.push(Item {
                key: format!("signin:{backend}"),
                severity: Severity::Broken,
                title: format!("{label} needs signing in again"),
                body,
                when: When::Since,
                at: 0,
                action: Some(("Reconnect".into(), href)),
                dismissable: false,
            });
        }
        // Apps that fail or keep restarting.
        let snap = self.cluster.get().await;
        if let crate::state::Apps::Known { installed } = &snap.apps {
            for app in installed.iter().filter(|a| a.phase == "failing") {
                let name = app.display_name();
                items.push(Item {
                    key: format!("app:{}", app.name),
                    severity: Severity::Broken,
                    title: format!("{name} stopped"),
                    body: "It keeps failing to start.".into(),
                    when: When::Since,
                    at: 0,
                    action: Some((
                        format!("Open {name}"),
                        format!("/cluster/apps/{}", app.name),
                    )),
                    dismissable: false,
                });
            }
        }
        let sources = self.settings.attention().sources().clone();
        let blocking = {
            let settings = self.settings.clone();
            tokio::task::spawn_blocking(move || {
                let mut out = Vec::new();
                if let Some(probe) = &sources.disk {
                    out.extend(disk_item(probe));
                }
                if let Some(read) = &sources.backup {
                    if let Some(b) = read() {
                        out.extend(backup_items(&b, now));
                    }
                }
                out.extend(update_items(&settings.update_state()));
                out
            })
            .await
            .unwrap_or_default()
        };
        items.extend(blocking);
        (items, signed_out)
    }

    /// One check: compute, store, notify the owner's devices about new items.
    /// One check. Notifying runs on its own (push services can be slow; the sends have their
    /// own deadline), so a check never waits for it; its handle is returned for tests.
    pub(crate) async fn check_attention(&self) -> Option<tokio::task::JoinHandle<()>> {
        let now = now_secs();
        let (items, signed_out) = self.attention_now(now).await;
        let fresh = self.settings.attention().apply(now, items, signed_out);
        if fresh.is_empty() || self.settings.push().is_none() {
            return None;
        }
        let ui = self.clone();
        Some(tokio::spawn(async move { ui.notify(&fresh).await }))
    }

    /// The owner's and admins' account ids.
    fn managers(&self) -> Vec<String> {
        self.auth
            .people()
            .into_iter()
            .filter(|p| p.manages())
            .map(|p| p.id)
            .collect()
    }

    /// A member asked for approval: tell the owner's and admins' devices. The card's title
    /// and the member's name only, never their chat; a click opens Needs attention.
    pub(crate) async fn notify_request(&self, c: &melissa_agent::tools::Confirmation) {
        let Some(push) = self.settings.push() else {
            return;
        };
        let managers = self.managers();
        if managers.is_empty() {
            return;
        }
        let who = c
            .member
            .as_deref()
            .and_then(|m| self.auth.person(m))
            .map_or_else(|| "A member".to_string(), |p| p.username);
        let a = crate::feed::approval_words(c.id, &c.tool, &c.reason, Some(&c.args), self);
        let title = format!("{who} asks: {}", a.title);
        // The call itself, not only the assistant's words for it (2026-11-28 review).
        let body = match &a.input {
            Some(Some(input)) => format!("Runs: {input}. Allow or decline it in Needs attention."),
            Some(None) => "No exact input given. Allow or decline it in Needs attention.".into(),
            None => "Allow or decline it in Needs attention.".into(),
        };
        let notice = melissa_push::Notice::new(
            &title,
            &body,
            crate::components::ATTENTION_URL,
            format!("request-{}", c.id),
        );
        push.notify(&managers, &notice).await;
    }

    /// Tell the owner's and admins' devices (Web Push, where they turned it on).
    /// The title and the sentence only (lock screens show them); a click opens the item's
    /// page (its action's), else Needs attention.
    async fn notify(&self, items: &[Item]) {
        let Some(push) = self.settings.push() else {
            return;
        };
        let owners = self.managers();
        if owners.is_empty() {
            return;
        }
        for i in items {
            let url = i
                .action
                .as_ref()
                .map_or(crate::components::ATTENTION_URL, |(_, href)| href.as_str());
            let notice = melissa_push::Notice::new(&i.title, &i.body, url, &i.key);
            push.notify(&owners, &notice).await;
        }
    }
}

// --- The page ---------------------------------------------------------------------------------

/// `GET /attention`; `POST /ui/attention/{key}/dismiss` (the owner's; things that already
/// happened only).
pub(crate) fn routes() -> axum::Router<crate::ui::Ui> {
    use axum::routing::{get, post};
    axum::Router::new()
        .route(crate::components::ATTENTION_URL, get(page))
        .route("/ui/attention/{key}/dismiss", post(dismiss))
}

/// Where Dismiss posts for `key`.
fn dismiss_url(key: &str) -> String {
    format!("/ui/attention/{key}/dismiss")
}

/// "just now", "4 min ago", "2 h ago", "3 days ago".
fn ago_words(now: u64, at: u64) -> String {
    match now.saturating_sub(at) {
        0..60 => "just now".into(),
        s @ 60..3600 => format!("{} min ago", s / 60),
        s @ 3600..86_400 => format!("{} h ago", s / 3600),
        s => match s / 86_400 {
            1 => "yesterday".into(),
            d => format!("{d} days ago"),
        },
    }
}

/// An item's sentence with its time in front: "Today, 03:12. Nothing was backed up.",
/// "Since 10:42. It keeps failing to start."
fn body_words(i: &Item, clock: &crate::feed::Clock) -> String {
    match i.when {
        When::None => i.body.clone(),
        When::At => format!("{}. {}", clock.date_time(i.at), i.body),
        When::Since => format!("Since {}. {}", clock.short_when(i.at), i.body),
    }
}

async fn page(axum::extract::State(ui): axum::extract::State<crate::ui::Ui>) -> maud::Markup {
    use crate::components::{
        attention_page, AttentionPage, AttentionRow, Avatar, Nav, ResolvedRow, WaitingRow,
        ATTENTION_TITLE,
    };
    let now = now_secs();
    let clock = crate::feed::Clock::default();
    // Routers without the sign-in gate (tests): the owner's view.
    let owner = crate::auth::signed_in().is_none_or(|p| p.manages());
    let store = ui.settings.attention();
    let (items, resolved) = if owner {
        (store.open_items(), store.resolved())
    } else {
        (Vec::new(), Vec::new())
    };
    let bodies: Vec<String> = items.iter().map(|i| body_words(i, &clock)).collect();
    let dismiss: Vec<Option<String>> = items
        .iter()
        .map(|i| i.dismissable.then(|| dismiss_url(&i.key)))
        .collect();
    let rows: Vec<AttentionRow<'_>> = items
        .iter()
        .enumerate()
        .map(|(n, i)| AttentionRow {
            level: i.severity.level(),
            title: &i.title,
            body: &bodies[n],
            // One filled button per view: the first row's, when it is broken.
            action: i.action.as_ref().map(|(l, h)| {
                (
                    l.as_str(),
                    h.as_str(),
                    n == 0 && i.severity == Severity::Broken,
                )
            }),
            dismiss: dismiss[n].as_deref(),
        })
        .collect();
    // Approvals waiting, each opening the chat that holds its card.
    let lead_task = ui.lead.task_id();
    let agents = ui.lead.agents();
    let lead_name = agents.lead_name();
    struct Waiting {
        title: String,
        sub: String,
        href: String,
        icon: Option<(String, String)>,
        /// A member's request: answered here (its id), with no way into their chat.
        request: Option<u64>,
        /// What a member's request really runs ([`crate::feed::Approval::input`]).
        input: Option<Option<String>>,
    }
    let secs = |t: std::time::SystemTime| {
        t.duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(now)
    };
    let waiting: Vec<Waiting> = ui
        .lead
        .confirmations()
        .pending()
        .into_iter()
        .filter(|_| owner)
        // A member's request shows once they asked for approval.
        .filter(|c| c.member.is_none() || c.asked.is_some())
        .map(|c| {
            let mut a = crate::feed::approval_words(c.id, &c.tool, &c.reason, Some(&c.args), &ui);
            if let Some(member) = &c.member {
                let who = ui
                    .auth
                    .person(member)
                    .map_or_else(|| "A member".to_string(), |p| p.username);
                let at = c.asked.map_or(now, secs);
                // The assistant's words are labelled as its; the call itself goes under.
                let said = if a.agent_words {
                    format!("The assistant's description: {}", a.consequence)
                } else {
                    a.consequence.clone()
                };
                return Waiting {
                    title: format!("{who} asks: {}", a.title),
                    sub: format!(
                        "Asked by {who} (member) in their chat with Melissa, {}. {said}",
                        ago_words(now, at),
                    ),
                    href: String::new(),
                    icon: None,
                    request: Some(c.id),
                    input: a.input.take(),
                };
            }
            let asked = secs(c.created);
            let helper = (c.task != lead_task)
                .then(|| agents.agent_of_task(c.task))
                .flatten()
                .and_then(|id| agents.get(&id));
            let (name, href, icon) = match &helper {
                Some(h) => (
                    h.name.clone(),
                    crate::pages::agent_href(&h.id),
                    Some((h.icon.shape.clone(), h.icon.color.clone())),
                ),
                None => (
                    lead_name.clone(),
                    crate::pages::MELISSA_CHAT_URL.to_string(),
                    None,
                ),
            };
            if let Some(h) = &helper {
                crate::feed::asked_by(&mut a, &h.id, &ui);
            }
            Waiting {
                title: a.title,
                sub: format!("Asked {} in {name}'s chat", ago_words(now, asked)),
                href,
                icon,
                request: None,
                input: None,
            }
        })
        .collect();
    let waiting_rows: Vec<WaitingRow<'_>> = waiting
        .iter()
        .map(|w| WaitingRow {
            avatar: match &w.icon {
                Some((shape, color)) => Avatar::Agent { shape, color },
                None => Avatar::Melissa,
            },
            title: &w.title,
            sub: &w.sub,
            href: &w.href,
            request: w.request,
            input: w.input.as_ref().map(Option::as_deref),
        })
        .collect();
    let when: Vec<String> = resolved
        .iter()
        .map(|r| {
            let verb = if r.dismissed { "Dismissed" } else { "Fixed" };
            // "Fixed today, 03:12", "Fixed 18 Nov, 10:00": only the day word is lowercased.
            let at = clock.date_time(r.at);
            let at = ["Today", "Yesterday"]
                .iter()
                .find_map(|d| {
                    at.strip_prefix(d)
                        .map(|rest| format!("{}{rest}", d.to_lowercase()))
                })
                .unwrap_or(at);
            format!("{verb} {at}")
        })
        .collect();
    let resolved_rows: Vec<ResolvedRow<'_>> = resolved
        .iter()
        .zip(&when)
        .map(|(r, w)| ResolvedRow {
            title: &r.title,
            when: w,
        })
        .collect();
    let checked = store
        .checked()
        .map(|c| format!("Last check {}.", ago_words(now, c)))
        .unwrap_or_default();
    let content = attention_page(&AttentionPage {
        rows: &rows,
        waiting: &waiting_rows,
        resolved: &resolved_rows,
        checked: &checked,
    });
    ui.framed(|f| {
        crate::pages::shell(
            f,
            ATTENTION_TITLE,
            crate::pages::rail_for(Nav::Attention, f, None),
            content,
        )
    })
    .await
}

async fn dismiss(
    axum::extract::State(ui): axum::extract::State<crate::ui::Ui>,
    axum::extract::Path(key): axum::extract::Path<String>,
    headers: axum::http::HeaderMap,
) -> axum::response::Response {
    use axum::{http::StatusCode, response::IntoResponse};
    if !crate::auth::signed_in().is_some_and(|p| p.manages()) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let store = ui.settings.attention();
    if !store.dismiss(&key, now_secs()) {
        return StatusCode::NOT_FOUND.into_response();
    }
    if crate::is_htmx(&headers) {
        // The row goes; the status item counts one less.
        crate::components::status_tab(&store.hint(true), true, true).into_response()
    } else {
        axum::response::Redirect::to(crate::components::ATTENTION_URL).into_response()
    }
}

/// Unix seconds now.
pub fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// The periodic check: about once a minute, the first one shortly after start (the cluster
/// and agents settle first). One task, no matter how many pages are open.
pub(crate) fn watch(ui: crate::ui::Ui) {
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(5)).await;
        let mut every = tokio::time::interval(CHECK_EVERY);
        every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            every.tick().await;
            ui.check_attention().await;
        }
    });
}

#[cfg(test)]
mod tests;
