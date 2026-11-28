//! The `restore-all[@t]` request: restore the whole device from one backup run, as root.
//!
//! The device keeps its name and settings and gets a fresh cluster and Tailscale identity
//! (owner decision 2026-11-28, PLAN Q113a). In order, each step written to `status.json`
//! (`running.step`) before it starts, so the page can follow while the server is down:
//!
//! 1. Checks, before anything stops: the run exists and has `item:state`; it was not made by a
//!    newer Melissa than this one (an unknown release is allowed and noted in the report);
//!    backups that aren't encrypted need the owner's explicit yes (`restore-all-unencrypted`).
//! 2. [`STEP_FETCHING`]: Melissa's state downloaded into staging and checked
//!    ([`Device::stage_state`]), still before anything stops: a bad backup changes nothing.
//! 3. [`STEP_STOPPING`]: the server and k3s stopped and k3s's leftovers killed, as the factory
//!    reset does ([`melissa_settings::factory_reset`]). Tailscale keeps running for now.
//! 4. [`STEP_STATE`]: [`Device::place_state`] (replaced directories kept 7 days; a part that
//!    fails puts the earlier ones back). Only once the state is in place: Tailscale logged out
//!    and stopped.
//! 5. [`STEP_CLUSTER`]: k3s's directory moved aside as a 7-day safety copy, the cluster and
//!    Tailscale identity removed ([`FRESH_CLUSTER_WIPE`]), k3s started.
//! 6. [`STEP_STARTING`]: the server started (and Tailscale, if it ran). Whatever failed after
//!    the server was stopped, this step always runs.
//! 7. `restoring app <name>` for each app of the run: restored from that run when it is
//!    deployed; an app that isn't (the fresh cluster has none) is listed for the server to
//!    offer re-installing (`reinstall.json`).
//! 8. [`STEP_DONE`].
//!
//! From backups that aren't encrypted only the chats and files come back
//! ([`crate::inventory::PLAIN_RESTORED`], an allowlist; owner decision 2026-11-28, PLAN Q113
//! (e)): everything else is this device's, and nothing from the drive gives an agent new
//! powers.
//!
//! A run killed in the middle leaves [`MARKER_FILE`]: the next start of the unit starts
//! Melissa again and records the restore as cut short.

use std::path::PathBuf;

use melissa_appspec::valid_app_name;
use melissa_settings::factory_reset::{
    clear_targets, kill_leftovers, unmount_below, Host, CLUSTER_START, FRESH_CLUSTER_EMPTY,
    FRESH_CLUSTER_WIPE, RESTORE_STOP, SERVER_UNIT,
};
use serde::{Deserialize, Serialize};

use super::{app_tag, fail, Device, StagedState, FILES_TAG, STATE_TAG};
use crate::{
    apps::{Cluster, EXPORT_FILE},
    at, fsutil,
    reinstall::{self, LeftOut, Reinstall, ReinstallApp, REINSTALL_FILE},
    snapshots::{compare_versions, latest_whole, runs_of},
    status::{ItemResult, Report},
    BackupError,
};

/// k3s's whole directory (datastore, volumes, TLS): moved aside, never restored.
pub const K3S_DIR: &str = "/var/lib/rancher/k3s";
/// `running.action` while it runs.
pub const ACTION: &str = "restore-all";
/// `running.step` values, in order (the page words them).
pub const STEP_FETCHING: &str = "reading the backup";
pub const STEP_STOPPING: &str = "stopping Melissa";
pub const STEP_STATE: &str = "restoring Melissa's settings and data";
pub const STEP_CLUSTER: &str = "starting a fresh cluster";
pub const STEP_STARTING: &str = "starting Melissa";
/// Followed by a space and the app's name.
pub const STEP_APP: &str = "restoring app";
pub const STEP_DONE: &str = "done";
/// In the config directory while the device is taken apart (root 0600).
pub const MARKER_FILE: &str = "restore-all.json";
const TAILSCALE_UNIT: &str = "melissa-tailscaled.service";
/// The report's words for an app the fresh cluster doesn't have yet.
pub const NOT_INSTALLED: &str = "not installed on the fresh cluster: deploy it again from \
                                 its spec in the backup, then restore it from this backup";
/// The refusal of a whole restore from backups that aren't encrypted, without the owner's yes.
pub const PLAIN_NOT_CONFIRMED: &str = "these backups aren't encrypted, so anyone who had the \
                                       drive could have changed them: confirm that first";

#[derive(Debug, Serialize, Deserialize)]
struct Marker {
    started: i64,
    time: i64,
}

/// What the checks found.
struct Plan {
    time: i64,
    apps: Vec<String>,
    notes: Vec<String>,
    /// The backups are encrypted (else the device keeps its sign-ins and providers).
    encrypted: bool,
}

impl Device<'_> {
    /// Restore the whole device from the run at `at_time` (the latest with Melissa's state
    /// when `None`, [`latest_whole`]). `unencrypted_ok`: the owner confirmed backups that
    /// aren't encrypted. The report has one item per part (`item:state`, `cluster`, `start`,
    /// `app:<name>`).
    pub fn restore_all(&self, at_time: Option<i64>, unencrypted_ok: bool, trigger: &str) -> Report {
        let started = crate::now();
        let mut report = Report {
            trigger: trigger.into(),
            started,
            ..Report::default()
        };
        let Some(host) = self.host else {
            return fail(
                report,
                BackupError::Failed("this device's services can't be reached from here".into()),
            );
        };
        let plan = match self.plan_restore_all(at_time, unencrypted_ok) {
            Ok(p) => p,
            Err(e) => return fail(report, e),
        };
        let say = |step: &str| {
            tracing::info!("backup: restore of the whole device: {step}");
            self.running(ACTION, started, step);
        };
        // Downloaded and checked before anything stops.
        say(STEP_FETCHING);
        let staged = match self.stage_state(Some(plan.time), !plan.encrypted, &self.root) {
            Ok(s) => s,
            Err(e) => {
                report
                    .items
                    .push(ItemResult::failed(STATE_TAG, e.to_string()));
                return fail(report, e);
            }
        };
        if let Err(e) = self.write_marker(started, plan.time) {
            staged.clean();
            return fail(report, e);
        }
        let tailscale_ran = host.unit_active(TAILSCALE_UNIT);

        say(STEP_STOPPING);
        let offline = self.restore_offline(host, &plan, &staged, &say, &mut report.items);
        staged.clean();

        // Whatever happened: Melissa runs again.
        say(STEP_STARTING);
        let mut units: Vec<&str> = Vec::new();
        if offline.is_err() {
            units.extend_from_slice(CLUSTER_START);
        }
        units.push(SERVER_UNIT);
        if tailscale_ran {
            units.push(TAILSCALE_UNIT);
        }
        let start = host.start_units(&units);
        if let Err(e) = fsutil::remove_any(&self.config_dir().join(MARKER_FILE)) {
            tracing::warn!("backup: {e}");
        }
        report.items.push(match &start {
            Ok(()) => ItemResult::ok("start"),
            Err(e) => ItemResult::failed("start", format!("starting Melissa: {e}")),
        });
        if let Err(e) = offline {
            return fail(report, e);
        }
        if let Err(e) = start {
            return fail(
                report,
                BackupError::Failed(format!("starting Melissa: {e}")),
            );
        }

        self.restore_apps(&plan, &say, &mut report.items);
        say(STEP_DONE);
        report.finished = crate::now();
        report.ok = report.items.iter().all(|i| i.ok);
        report
    }

    fn plan_restore_all(
        &self,
        at_time: Option<i64>,
        unencrypted_ok: bool,
    ) -> Result<Plan, BackupError> {
        let config = self.config()?;
        if !config.encrypted && !unencrypted_ok {
            return Err(BackupError::Invalid(PLAIN_NOT_CONFIRMED.into()));
        }
        let repo = self.open(&config)?;
        let runs = runs_of(&self.engine.snapshots(&repo, &[])?);
        let run = match at_time {
            Some(t) => runs
                .into_iter()
                .find(|r| r.time == t)
                .ok_or_else(|| BackupError::Invalid(format!("there is no backup from {t}")))?,
            None => latest_whole(&runs).cloned().ok_or_else(|| {
                BackupError::Invalid(
                    "there is no backup of Melissa's settings and data to restore".into(),
                )
            })?,
        };
        if !run.state {
            return Err(BackupError::Invalid(
                "this backup has no copy of Melissa's settings and data, so it can't restore \
                 the whole device"
                    .into(),
            ));
        }
        let mut notes = Vec::new();
        match (
            run.melissa_version.as_deref(),
            self.melissa_version.as_deref(),
        ) {
            (Some(made), Some(running)) => match compare_versions(made, running) {
                Some(std::cmp::Ordering::Greater) => {
                    return Err(BackupError::Invalid(format!(
                        "this backup was made by Melissa {made}, newer than this device's \
                         {running}: update Melissa first, then restore"
                    )))
                }
                Some(_) => {}
                None => notes.push(format!(
                    "made by Melissa {made}, this device runs {running} (not comparable)"
                )),
            },
            (None, _) => notes.push("the backup does not say which Melissa made it".into()),
            (Some(made), None) => notes.push(format!(
                "made by Melissa {made}; this device's version is unknown"
            )),
        }
        let apps = run
            .apps
            .into_iter()
            .map(|a| a.name)
            .filter(|a| valid_app_name(a))
            .collect();
        if !config.encrypted {
            notes.push(
                "the backups aren't encrypted: only the chats and files came back; sign-ins, \
                 providers, agents, permissions, schedules and device settings are this \
                 device's"
                    .into(),
            );
        }
        Ok(Plan {
            time: run.time,
            apps,
            notes,
            encrypted: config.encrypted,
        })
    }

    /// Steps 3 to 5 (the server is down meanwhile).
    fn restore_offline(
        &self,
        host: &dyn Host,
        plan: &Plan,
        staged: &StagedState,
        say: &dyn Fn(&str),
        items: &mut Vec<ItemResult>,
    ) -> Result<(), BackupError> {
        // Tailscale keeps running (and signed in) until the restored state is in place.
        let first: Vec<&str> = RESTORE_STOP
            .iter()
            .copied()
            .filter(|u| *u != TAILSCALE_UNIT)
            .collect();
        host.stop_units(&first)
            .map_err(|e| BackupError::Failed(format!("stopping Melissa: {e}")))?;
        kill_leftovers(host);

        say(STEP_STATE);
        match self.place_state(staged, &self.root) {
            Ok(_) => {
                if let Err(e) = host.tailscale_logout() {
                    tracing::warn!("backup: Tailscale not logged out: {e}");
                }
                if RESTORE_STOP.contains(&TAILSCALE_UNIT) {
                    host.stop_units(&[TAILSCALE_UNIT])
                        .map_err(|e| BackupError::Failed(format!("stopping Tailscale: {e}")))?;
                }
                let mut notes = plan.notes.clone();
                notes.push(format!(
                    "the replaced data is kept for {} days next to it",
                    fsutil::PRE_RESTORE_DAYS
                ));
                items.push(ItemResult {
                    message: Some(notes.join("; ")),
                    ..ItemResult::ok(STATE_TAG)
                });
            }
            Err(e) => {
                items.push(ItemResult::failed(STATE_TAG, e.to_string()));
                return Err(e);
            }
        }

        say(STEP_CLUSTER);
        match self.fresh_cluster(host) {
            Ok(kept) => items.push(ItemResult {
                message: kept.map(|p| {
                    format!(
                        "the old cluster is kept for {} days in {}",
                        fsutil::PRE_RESTORE_DAYS,
                        p.display()
                    )
                }),
                ..ItemResult::ok("cluster")
            }),
            Err(e) => {
                items.push(ItemResult::failed("cluster", e.to_string()));
                return Err(e);
            }
        }
        host.start_units(CLUSTER_START)
            .map_err(|e| BackupError::Failed(format!("starting the cluster: {e}")))
    }

    /// k3s's directory aside (a safety copy), the cluster and Tailscale identity gone, the
    /// directories made again. Returns the safety copy.
    fn fresh_cluster(&self, host: &dyn Host) -> Result<Option<PathBuf>, BackupError> {
        let k3s = at(&self.root, K3S_DIR);
        let mut kept = None;
        if let Ok(meta) = k3s.symlink_metadata() {
            if meta.file_type().is_symlink() {
                return Err(BackupError::Invalid(format!(
                    "{} is a symlink; not moving it",
                    k3s.display()
                )));
            }
            unmount_below(host, &k3s, false).map_err(BackupError::Failed)?;
            let pre = fsutil::pre_restore_path(&k3s, &fsutil::stamp(crate::now()));
            std::fs::rename(&k3s, &pre)
                .map_err(crate::io(format!("moving {} aside", k3s.display())))?;
            kept = Some(pre);
        }
        clear_targets(&self.root, host, FRESH_CLUSTER_WIPE, true)
            .map_err(|e| BackupError::Failed(e.to_string()))?;
        clear_targets(&self.root, host, FRESH_CLUSTER_EMPTY, false)
            .map_err(|e| BackupError::Failed(e.to_string()))?;
        if let Err(e) = host.restore_layout() {
            tracing::warn!("backup: directories not made again: {e}");
        }
        Ok(kept)
    }

    /// Step 6: each app of the run, once the fresh cluster answers.
    fn restore_apps(&self, plan: &Plan, say: &dyn Fn(&str), items: &mut Vec<ItemResult>) {
        let Some(first) = plan.apps.first() else {
            return;
        };
        let Some(cluster) = self.cluster else {
            for app in &plan.apps {
                items.push(ItemResult::failed(
                    app_tag(app),
                    "no cluster on this device",
                ));
            }
            return;
        };
        say(&format!("{STEP_APP} {first}"));
        let ready = self.wait_for_cluster(cluster);
        let mut list = Reinstall {
            created: crate::now(),
            time: plan.time,
            encrypted: plan.encrypted,
            ..Reinstall::default()
        };
        for app in &plan.apps {
            say(&format!("{STEP_APP} {app}"));
            let tag = app_tag(app);
            let item = match (&ready, cluster.app(app)) {
                (Err(e), _) => ItemResult::failed(&tag, format!("the cluster did not answer: {e}")),
                (Ok(()), Err(e)) => ItemResult::failed(&tag, e.to_string()),
                (Ok(()), Ok(None)) => {
                    // The server deploys it again once the owner says yes (PLAN Q113 (d)).
                    match self.reinstall_entry(app, plan.time) {
                        Ok(entry) => list.apps.push(entry),
                        Err(why) => {
                            tracing::warn!(app, "backup: not offered for reinstalling: {why}");
                            list.left_out.push(LeftOut {
                                name: app.clone(),
                                why,
                            });
                        }
                    }
                    ItemResult::failed(&tag, NOT_INSTALLED)
                }
                (Ok(()), Ok(Some(_))) => self.restore_app_of_run(app, plan.time),
            };
            items.push(item);
        }
        let status_dir = self.status_dir();
        let saved = if list.apps.is_empty() && list.left_out.is_empty() {
            match std::fs::remove_file(status_dir.join(REINSTALL_FILE)) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(BackupError::Failed(
                    format!("removing the old reinstall list: {e}"),
                )),
                _ => Ok(()),
            }
        } else {
            reinstall::save(&status_dir, &list)
        };
        if let Err(e) = saved {
            items.push(ItemResult::failed("reinstall-list", e.to_string()));
        }
    }

    /// The checked entry for `app` from its `app.json` in the run at `time`: only that file
    /// is read from the snapshot (at most 1 MiB), then checked as a restore checks it.
    fn reinstall_entry(&self, app: &str, time: i64) -> Result<ReinstallApp, String> {
        if !valid_app_name(app) {
            return Err("not an app name".into());
        }
        let config = self.config().map_err(|e| e.to_string())?;
        let repo = self.open(&config).map_err(|e| e.to_string())?;
        let files = self
            .pick(&repo, &[app_tag(app), FILES_TAG.into()], Some(time))
            .map_err(|e| e.to_string())?;
        let path = self.app_meta_dir(app).join(EXPORT_FILE);
        let text = self
            .engine
            .read_file(&repo, &files.id, &path, 1 << 20)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "the app backup has no app.json".to_string())?;
        reinstall::entry_of(app, &text, &self.storage_root())
    }

    /// One app from the run at `time`, as one report item.
    fn restore_app_of_run(&self, app: &str, time: i64) -> ItemResult {
        let staging = self.staging().join(format!("restore-{app}"));
        let mut parts = Vec::new();
        let result = self.restore_app_inner(app, Some(time), &staging, &mut parts, &|_| {});
        let _ = fsutil::remove_any(&staging);
        let tag = app_tag(app);
        match result {
            Err(e) => ItemResult::failed(tag, e.to_string()),
            Ok(()) if parts.iter().all(|p| p.ok) => ItemResult::ok(tag),
            Ok(()) => ItemResult::failed(
                tag,
                parts
                    .iter()
                    .filter(|p| !p.ok)
                    .map(|p| format!("{}: {}", p.item, p.message.as_deref().unwrap_or("failed")))
                    .collect::<Vec<_>>()
                    .join("; "),
            ),
        }
    }

    /// Wait (at most [`Device::cluster_wait`]) until the cluster lists its apps.
    fn wait_for_cluster(&self, cluster: &dyn Cluster) -> Result<(), BackupError> {
        let until = std::time::Instant::now() + self.cluster_wait;
        loop {
            match cluster.apps() {
                Ok(_) => return Ok(()),
                Err(e) if std::time::Instant::now() >= until => return Err(e),
                Err(_) => std::thread::sleep(std::time::Duration::from_secs(5)),
            }
        }
    }

    fn write_marker(&self, started: i64, time: i64) -> Result<(), BackupError> {
        let text = serde_json::to_vec(&Marker { started, time })
            .map_err(|e| BackupError::Failed(e.to_string()))?;
        fsutil::ensure_dir(&self.config_dir(), 0o700)?;
        fsutil::write_atomic(&self.config_dir().join(MARKER_FILE), &text, 0o600, false)
    }

    /// At every start ([`Device::begin`]): a whole-device restore that was killed while
    /// Melissa was stopped gets her started again, and is recorded as cut short.
    pub(crate) fn finish_interrupted_restore(&self) {
        let path = self.config_dir().join(MARKER_FILE);
        if path.symlink_metadata().is_err() {
            return;
        }
        let Some(host) = self.host else {
            return;
        };
        tracing::warn!("backup: a restore of the whole device was cut short; starting Melissa");
        let marker: Option<Marker> = fsutil::read_small(&path, 4096)
            .ok()
            .flatten()
            .and_then(|t| serde_json::from_str(&t).ok());
        let mut units: Vec<&str> = CLUSTER_START.to_vec();
        units.push(SERVER_UNIT);
        if let Err(e) = host.start_units(&units) {
            tracing::warn!("backup: starting Melissa again: {e}");
        }
        if let Err(e) = fsutil::remove_any(&path) {
            tracing::warn!("backup: {e}");
        }
        let report = Report {
            trigger: "owner".into(),
            started: marker.map_or(0, |m| m.started),
            finished: crate::now(),
            ok: false,
            error: Some(
                "the restore of the whole device was cut short; Melissa was started again. \
                 Try the restore again."
                    .into(),
            ),
            ..Report::default()
        };
        if let Err(e) = self.update_status(|s| {
            s.running = None;
            s.last_restore = Some(report);
        }) {
            tracing::warn!("backup status: {e}");
        }
    }
}
