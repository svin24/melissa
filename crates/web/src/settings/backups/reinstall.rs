//! Re-installing the apps a whole-device restore listed (owner decision 2026-11-28, PLAN Q113
//! (d), Option A).
//!
//! Root checks each backed-up app's saved settings (`app.json`: strict parse, names and paths,
//! the spec) and writes the checked list to its status directory
//! (`melissa_backup::reinstall`). Here the owner sees ONE confirmation for the whole list, with
//! the password again (the route is sensitive, `crate::auth::sensitive`). On yes each app goes
//! through the normal deploy path ([`AppReinstall`], the server's `melissa_cluster::Reinstaller`:
//! the spec's checks, isolation and gVisor, ports, the disk check), Melissa waits until its
//! volumes are bound, then asks root for `restore-<app>@<t>` and waits for its outcome. One app
//! after another; a failure on one never stops the others; every outcome is shown.
//!
//! The person an app was installed for comes from the backup only when that person exists
//! after the restore, otherwise the owner; its agent only when that agent exists (the deploy
//! path checks it; otherwise the workspace is the owner's).

use std::{
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use axum::{
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use melissa_appspec::valid_app_name;
use melissa_backup::{reinstall::load_reinstall, request::Request};
use serde::Deserialize;

use super::{busy_flash, no_store, BackupEnv, Facts};
use crate::{
    components::Tone,
    is_htmx,
    settings::backup_pages::{self as bp, ReinstallRow, ReinstallView},
    ui::Ui,
};

/// The list is offered this long after the whole restore wrote it.
const SHOWN_SECS: i64 = 7 * 86_400;

/// What [`AppReinstall`] returns: errors are for the log only (never shown).
pub type ReinstallFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, String>> + Send + 'a>>;

/// The server's deploy path for a listed app (`melissa_cluster::Reinstaller`).
pub trait AppReinstall: Send + Sync {
    /// Is `app` deployed now?
    fn installed<'a>(&'a self, app: &'a str) -> ReinstallFuture<'a, bool>;
    /// Are all of `app`'s volumes bound (a restore can find where their data goes)?
    fn volumes_ready<'a>(&'a self, app: &'a str) -> ReinstallFuture<'a, bool>;
    /// Deploy `app` from `spec` as the owner; `agent` kept only when it exists. The person it
    /// is for is the task-local `melissa_agent::PERSON_ID` (set by the caller).
    fn reinstall<'a>(
        &'a self,
        app: &'a str,
        spec: &'a str,
        agent: Option<&'a str>,
    ) -> ReinstallFuture<'a, ()>;
}

/// How the job waits (shorter in tests).
#[derive(Debug, Clone, Copy)]
pub struct ReinstallTiming {
    pub poll: Duration,
    /// For an app's volumes to be bound after the deploy.
    pub volumes: Duration,
    /// For root to take the restore request.
    pub taken: Duration,
    /// For the restore to finish.
    pub restore: Duration,
}

impl Default for ReinstallTiming {
    fn default() -> Self {
        Self {
            poll: Duration::from_secs(3),
            volumes: Duration::from_secs(600),
            taken: Duration::from_secs(900),
            // Root's unit may run up to 12 hours (`TimeoutStartSec=12h`).
            restore: Duration::from_secs(12 * 3600 + 600),
        }
    }
}

/// The deploy path and the one job (shared by every clone of the settings).
#[derive(Clone, Default)]
pub struct Reinstalls {
    apps: Option<Arc<dyn AppReinstall>>,
    job: Arc<Mutex<Option<Job>>>,
    timing: ReinstallTiming,
}

impl std::fmt::Debug for Reinstalls {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Reinstalls")
            .field("apps", &self.apps.is_some())
            .field("timing", &self.timing)
            .finish_non_exhaustive()
    }
}

impl Reinstalls {
    pub fn new(apps: Option<Arc<dyn AppReinstall>>) -> Self {
        Self {
            apps,
            ..Self::default()
        }
    }

    #[must_use]
    pub fn with_timing(mut self, timing: ReinstallTiming) -> Self {
        self.timing = timing;
        self
    }

    fn job(&self) -> Option<Job> {
        self.job.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn set(&self, i: usize, step: Step) {
        if let Some(j) = self.job.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            if let Some(r) = j.rows.get_mut(i) {
                r.1 = step;
            }
        }
    }

    fn finish(&self) {
        if let Some(j) = self.job.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            j.done = true;
        }
    }
}

#[derive(Clone)]
struct Job {
    /// The list it was started for (its `created`).
    list: i64,
    rows: Vec<(String, Step)>,
    done: bool,
}

/// Where an app is, and how it ended (fixed words; the reasons go to the log).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Step {
    /// Listed, not installed (before the confirmation).
    Listed,
    /// Its saved settings didn't pass root's checks: never offered.
    LeftOut,
    Waiting,
    Installing,
    Restoring,
    Done,
    /// Installed again meanwhile (by hand): left as it is.
    Installed,
    NotInstalled,
    NoVolumes,
    NotRestored,
    NotTaken,
}

impl Step {
    fn row(self, name: &str) -> ReinstallRow {
        let (desc, badge): (&'static str, (&'static str, Tone, bool)) = match self {
            Self::Listed => (
                "Not installed since the restore.",
                ("Not installed", Tone::Attention, false),
            ),
            Self::LeftOut => (
                "Its saved settings didn\u{2019}t pass Melissa\u{2019}s checks. Install it again from Apps.",
                ("Can\u{2019}t re-install", Tone::Caution, false),
            ),
            Self::Waiting => ("Next in line.", ("Waiting", Tone::Neutral, false)),
            Self::Installing => (
                "Installing it with its settings from the backup.",
                ("Installing", Tone::Attention, true),
            ),
            Self::Restoring => (
                "Putting its data back from the backup.",
                ("Restoring", Tone::Attention, true),
            ),
            Self::Done => (
                "Installed again, with its data from the backup.",
                ("Back", Tone::Ok, false),
            ),
            Self::Installed => (
                "It was installed again meanwhile, so Melissa left it as it is. Restore its data in Settings \u{2192} Backups if you want.",
                ("Already installed", Tone::Neutral, false),
            ),
            Self::NotInstalled => (
                "Melissa couldn\u{2019}t install it. Install it again from Apps, then restore its data in Settings \u{2192} Backups.",
                ("Not installed", Tone::Caution, false),
            ),
            Self::NoVolumes => (
                "Installed, but its storage didn\u{2019}t get ready. Restore its data in Settings \u{2192} Backups once it runs.",
                ("Not restored", Tone::Caution, false),
            ),
            Self::NotRestored => (
                "Installed, but its data didn\u{2019}t come back. History has the reason. Restore it again in Settings \u{2192} Backups.",
                ("Not restored", Tone::Caution, false),
            ),
            Self::NotTaken => (
                "Installed, but the backup service didn\u{2019}t answer. Restore its data in Settings \u{2192} Backups later.",
                ("Not restored", Tone::Caution, false),
            ),
        };
        ReinstallRow {
            name: name.to_string(),
            desc,
            badge,
        }
    }

    fn ended_well(self) -> bool {
        matches!(self, Self::Done | Self::Installed)
    }
}

/// The question of the one confirmation.
fn question(names: &[&str]) -> String {
    match names {
        [one] => format!("Re-install this app: {one}?"),
        _ => format!(
            "Re-install these {} apps: {}?",
            names.len(),
            names.join(", ")
        ),
    }
}

/// The card, when a whole restore listed apps (`None`: nothing to show).
pub(crate) async fn view(
    _ui: &Ui,
    env: &BackupEnv,
    error: Option<&'static str>,
) -> Option<ReinstallView> {
    let apps = env.reinstalls.apps.as_ref()?;
    let list = match load_reinstall(&env.status_dir) {
        Ok(Some(l)) => l,
        Ok(None) => return None,
        Err(e) => {
            tracing::warn!("backup: the reinstall list: {e}");
            return None;
        }
    };
    let action = format!("{}?list={}", bp::REINSTALL_URL, list.created);
    if let Some(job) = env.reinstalls.job().filter(|j| j.list == list.created) {
        let rows = job.rows.iter().map(|(n, s)| s.row(n)).collect();
        let notice = job.done.then(|| {
            if job.rows.iter().all(|(_, s)| s.ended_well()) {
                (
                    "Every app from the backup is back, with its data.",
                    Tone::Ok,
                )
            } else {
                (
                    "Not every app came back. Each row says what to do.",
                    Tone::Caution,
                )
            }
        });
        return Some(ReinstallView {
            rows,
            confirm: None,
            action,
            blocked: None,
            notice,
            error,
            working: !job.done,
            live: !job.done,
        });
    }
    if melissa_backup::now() - list.created > SHOWN_SECS {
        return None;
    }
    let mut rows = Vec::new();
    let mut pending: Vec<&str> = Vec::new();
    let mut unreachable = false;
    for a in &list.apps {
        match apps.installed(&a.name).await {
            Ok(false) => {
                pending.push(&a.name);
                rows.push(Step::Listed.row(&a.name));
            }
            Ok(true) => {}
            Err(e) => {
                tracing::warn!(app = %a.name, "backup: is it installed: {e}");
                unreachable = true;
            }
        }
    }
    for l in list.left_out.iter().filter(|l| valid_app_name(&l.name)) {
        rows.push(Step::LeftOut.row(&l.name));
    }
    if rows.is_empty() && !unreachable {
        return None;
    }
    let blocked = if unreachable {
        Some("Melissa can\u{2019}t reach the apps\u{2019} cluster yet. This card looks again by itself.")
    } else if busy_flash(&Facts::read(env)).is_some() {
        Some("Melissa is backing up or restoring. This card looks again when it\u{2019}s done.")
    } else {
        None
    };
    Some(ReinstallView {
        confirm: (blocked.is_none() && !pending.is_empty()).then(|| question(&pending)),
        rows,
        action,
        blocked,
        notice: None,
        error,
        working: false,
        live: blocked.is_some(),
    })
}

fn region(v: Option<ReinstallView>) -> Response {
    match v {
        Some(v) => no_store(bp::reinstall_region(&v).into_response()),
        // Nothing to show any more: an empty region (it stops polling).
        None => no_store(maud::html! { div id=(bp::REINSTALL_ID) {} }.into_response()),
    }
}

/// `GET /ui/settings/backups/reinstall/region`: the card (its poll).
pub(crate) async fn poll(State(ui): State<Ui>) -> Response {
    let Some(env) = ui.settings.parts().backups.as_ref() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    region(view(&ui, env, None).await)
}

#[derive(Deserialize)]
pub(crate) struct StartQuery {
    /// The list the confirmation was asked for (its `created`).
    list: i64,
}

/// One app of the job, as decided at the confirmation.
struct Item {
    name: String,
    spec: String,
    agent: Option<String>,
    /// The person it is installed for: the backup's when that person exists, else the owner.
    person: String,
}

/// `POST /ui/settings/backups/reinstall?list=<created>` (owner, password again): re-install
/// every listed app that is still missing, then restore its data, one after another.
pub(crate) async fn start(
    State(ui): State<Ui>,
    headers: HeaderMap,
    Query(q): Query<StartQuery>,
) -> Response {
    let Some(env) = ui.settings.parts().backups.as_ref() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let shown = &ui;
    let refuse = |why: &'static str| async move { region(view(shown, env, Some(why)).await) };
    let Some(apps) = env.reinstalls.apps.clone() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Some(owner) = crate::auth::signed_in().filter(|p| p.is_owner()) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let list = match load_reinstall(&env.status_dir) {
        Ok(Some(l)) if l.created == q.list => l,
        _ => return refuse("The list changed. Look at it again, then confirm.").await,
    };
    if env.reinstalls.job().is_some_and(|j| !j.done) {
        return refuse("Melissa is re-installing apps already.").await;
    }
    if busy_flash(&Facts::read(env)).is_some() {
        return refuse("Melissa is backing up or restoring. Try again when it\u{2019}s done.")
            .await;
    }
    let mut items = Vec::new();
    for a in list.apps {
        match apps.installed(&a.name).await {
            Ok(false) => {}
            Ok(true) => continue,
            Err(e) => {
                tracing::warn!(app = %a.name, "backup: is it installed: {e}");
                return refuse("Melissa can\u{2019}t reach the apps\u{2019} cluster yet. Try again in a minute.").await;
            }
        }
        let person = a
            .installed_for
            .filter(|id| ui.auth.person(id).is_some())
            .unwrap_or_else(|| owner.id.clone());
        items.push(Item {
            name: a.name,
            spec: a.spec,
            agent: a.agent,
            person,
        });
    }
    if items.is_empty() {
        return refuse("Every app from the list is installed already.").await;
    }
    {
        let mut job = env.reinstalls.job.lock().unwrap_or_else(|e| e.into_inner());
        *job = Some(Job {
            list: list.created,
            rows: items
                .iter()
                .map(|i| (i.name.clone(), Step::Waiting))
                .collect(),
            done: false,
        });
    }
    tracing::info!(
        apps = items.len(),
        "backup: re-installing the apps of a whole restore"
    );
    tokio::spawn(run(env.clone(), apps, items, list.time));
    let v = view(&ui, env, None).await;
    if is_htmx(&headers) {
        region(v)
    } else {
        axum::response::Redirect::to(bp::BACKUPS_URL).into_response()
    }
}

/// The job: each app in turn; a failure goes on to the next.
async fn run(env: BackupEnv, apps: Arc<dyn AppReinstall>, items: Vec<Item>, time: i64) {
    for (i, item) in items.iter().enumerate() {
        env.reinstalls.set(i, Step::Installing);
        let step = one(&env, &*apps, item, time, |s| env.reinstalls.set(i, s)).await;
        tracing::info!(app = %item.name, outcome = ?step, "backup: re-install");
        env.reinstalls.set(i, step);
    }
    env.reinstalls.finish();
}

async fn one(
    env: &BackupEnv,
    apps: &dyn AppReinstall,
    item: &Item,
    time: i64,
    progress: impl Fn(Step),
) -> Step {
    let t = env.reinstalls.timing;
    let name = item.name.as_str();
    match apps.installed(name).await {
        Ok(true) => return Step::Installed,
        Ok(false) => {}
        Err(e) => {
            tracing::warn!(app = name, "backup: re-install: {e}");
            return Step::NotInstalled;
        }
    }
    let deploy = melissa_agent::PERSON_ID.scope(
        item.person.clone(),
        apps.reinstall(name, &item.spec, item.agent.as_deref()),
    );
    if let Err(e) = deploy.await {
        tracing::warn!(app = name, "backup: re-install: {e}");
        return Step::NotInstalled;
    }
    // local-path binds a volume when the first pod is scheduled: wait for that.
    let since = Instant::now();
    loop {
        match apps.volumes_ready(name).await {
            Ok(true) => break,
            Ok(false) => {}
            Err(e) => tracing::warn!(app = name, "backup: re-install volumes: {e}"),
        }
        if since.elapsed() >= t.volumes {
            return Step::NoVolumes;
        }
        tokio::time::sleep(t.poll).await;
    }
    progress(Step::Restoring);
    let request = Request::RestoreApp {
        app: name.to_string(),
        at: Some(time),
    };
    let asked = melissa_backup::now();
    let requester = env.requester();
    if let Err(e) = requester.ask(&request, "owner") {
        tracing::warn!(app = name, "backup: re-install restore request: {e}");
        return Step::NotTaken;
    }
    let tag = format!("app:{name}");
    let since = Instant::now();
    loop {
        if let Ok(s) = requester.status() {
            if let Some(r) = s
                .last_restore
                .filter(|r| r.started >= asked && r.finished >= r.started)
            {
                if let Some(item) = r.items.iter().find(|i| i.item == tag) {
                    return if item.ok {
                        Step::Done
                    } else {
                        Step::NotRestored
                    };
                }
            }
        }
        let waiting = env.waiting().iter().any(|n| *n == request.file_name());
        if waiting && since.elapsed() >= t.taken {
            let path = env.request_dir.join(request.file_name());
            let _ = std::fs::remove_file(path);
            return Step::NotTaken;
        }
        if since.elapsed() >= t.restore {
            return Step::NotRestored;
        }
        tokio::time::sleep(t.poll).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_question_names_every_app() {
        assert_eq!(question(&["notes"]), "Re-install this app: notes?");
        assert_eq!(
            question(&["notes", "wiki"]),
            "Re-install these 2 apps: notes, wiki?"
        );
    }
}
