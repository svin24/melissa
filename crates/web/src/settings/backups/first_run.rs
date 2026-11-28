//! "Restore from a backup" in first-run setup (`/setup/restore`, owner design board 9b): put a
//! whole device back from a backup drive, on a fresh install or any time after the claim.
//!
//! The same requests as Settings → Backups, and the same checks: the drive through the host
//! helper ([`use_drive`]), then `adopt.json` with the recovery key the owner typed (0600, root
//! reads and deletes it; wrong keys are rate limited by root), then root's list of backups
//! (`snapshots.json`, checked on reading), then `restore-all[@t]` ([`check_restore_all`]).
//!
//! - `GET /setup/restore`: the page at its stage (Drive, Key, Backup, Restore, Check).
//! - `GET /ui/setup/restore?s=<stage>`: its region, polled while root or the helper works; a
//!   new stage reloads the page (`HX-Redirect`) so the stepper follows. While Melissa restarts
//!   the poll fails quietly; once she is back the sign-in page comes (the backup's people).
//! - `POST /ui/setup/restore/{drive|cancel-drive|key|start}`: plain forms answering with a
//!   redirect to the page; a refusal travels as a fixed code (`?e=`), never as typed text.
//!
//! Every POST is sensitive (the password again) and owner only. Names shown from a backup (the
//! apps of a run and of the restore's report) are checked as app names first.

use axum::{
    extract::{Form, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Redirect, Response},
};
use jiff::Zoned;
use maud::{html, Markup};
use melissa_backup::{
    request::{AdoptRequest, Request},
    run::{whole, STATE_TAG},
    status::AdoptError,
};
use serde::Deserialize;

use super::{
    ask, check_restore_all, drive_name, list_if_missing, moment, rescan_if_old, run_facts,
    size_words, use_drive, whole_refusal, whole_restoring, BackupEnv, DriveRefused, Facts,
    WholeRefused, PLAIN_COMES_BACK, PLAIN_FIELD, PLAIN_FRESH, PLAIN_TICK, RESTORE_SHOWN_SECS,
    RESTORE_WORD,
};
use crate::{
    components::{
        busy_button, check_box, csrf_field, facts, link_button, live_region, notice, post_button,
        progress_bar, radio_list, setup_actions_with, setup_page, setup_submit, status_badge,
        text_field, text_field_checked, Btn, Glyph, Mark, PostAction, RadioRow, SetupActions, Tone,
    },
    settings::{
        backup_pages::{reinstall_region, ReinstallView},
        updates::local_now,
    },
    time_format::Hours,
    ui::Ui,
};

pub(crate) const PAGE_URL: &str = "/setup/restore";
pub(crate) const REGION_URL: &str = "/ui/setup/restore";
pub(crate) const DRIVE_URL: &str = "/ui/setup/restore/drive";
pub(crate) const CANCEL_DRIVE_URL: &str = "/ui/setup/restore/cancel-drive";
pub(crate) const KEY_URL: &str = "/ui/setup/restore/key";
pub(crate) const START_URL: &str = "/ui/setup/restore/start";
const REGION_ID: &str = "setup-restore";
/// The setup's Start step's form ("Start fresh instead").
const SETUP_START_URL: &str = "/ui/setup/start";
const STEPS: [&str; 6] = ["Start", "Drive", "Key", "Backup", "Restore", "Check"];
/// A wrong key is said for this long (root keeps `last_adopt` until the next try).
const ADOPT_SHOWN_SECS: i64 = 15 * 60;
/// A recovery key is 9 groups of 4 and dashes; anything much longer isn't one.
const MAX_KEY_LEN: usize = 128;

/// Where the page is, from root's and the helper's files.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Stage {
    /// Backups don't work on this install, or root's status can't be read.
    Unavailable(&'static str),
    Drive,
    /// The host helper is getting drive `id` ready.
    GettingDrive(String),
    Key,
    /// Root is trying the key.
    Checking,
    /// Root is reading the list of backups.
    Listing,
    Backup,
    /// Busy with something else (a run started in Settings).
    Busy,
    Restoring,
    Check,
}

impl Stage {
    /// Its name in the poll (`?s=`).
    fn key(&self) -> &'static str {
        match self {
            Self::Unavailable(_) => "unavailable",
            Self::Drive => "drive",
            Self::GettingDrive(_) => "getting-drive",
            Self::Key => "key",
            Self::Checking => "checking",
            Self::Listing => "listing",
            Self::Backup => "backup",
            Self::Busy => "busy",
            Self::Restoring => "restoring",
            Self::Check => "check",
        }
    }

    /// Its place in [`STEPS`].
    fn index(&self) -> usize {
        match self {
            Self::Unavailable(_) | Self::Drive | Self::GettingDrive(_) => 1,
            Self::Key | Self::Checking => 2,
            Self::Listing | Self::Backup | Self::Busy => 3,
            Self::Restoring => 4,
            Self::Check => 5,
        }
    }

    /// Root or the helper is working (or root may be writing its status right now): the region
    /// looks again.
    fn live(&self) -> bool {
        matches!(
            self,
            Self::Unavailable(_)
                | Self::GettingDrive(_)
                | Self::Checking
                | Self::Listing
                | Self::Busy
                | Self::Restoring
        )
    }
}

/// The last whole-device restore, while it is shown.
fn whole_result(f: &Facts) -> Option<&melissa_backup::status::Report> {
    f.status.last_restore.as_ref().filter(|r| {
        melissa_backup::now() - r.finished.max(r.started) < RESTORE_SHOWN_SECS
            && r.items.iter().any(|i| i.item == STATE_TAG)
    })
}

fn stage(f: &Facts) -> Stage {
    if f.status_error.is_some() {
        return Stage::Unavailable(
            "Melissa couldn't read the backup status. Try again in a minute.",
        );
    }
    if f.restoring_all().is_some() {
        return Stage::Restoring;
    }
    if whole_result(f).is_some() {
        return Stage::Check;
    }
    if f.asked(melissa_backup::request::ADOPT_REQUEST) {
        return Stage::Checking;
    }
    if f.status.running.is_some() || f.backing_up() || f.restoring().is_some() || f.asked("init") {
        return Stage::Busy;
    }
    if f.set_up() {
        return if f.snapshots.is_some() {
            Stage::Backup
        } else {
            Stage::Listing
        };
    }
    if let Some(id) = f.drive_waiting.clone() {
        return Stage::GettingDrive(id);
    }
    if f.target().is_some() {
        return Stage::Key;
    }
    Stage::Drive
}

// --- What a stage shows ---------------------------------------------------------------------

/// A refusal from the last form, by its fixed code.
fn refusal(code: Option<&str>) -> Option<&'static str> {
    let code = code?;
    match code {
        "drive" => Some("Choose one of the drives that can be used."),
        "failed" => Some("Couldn't ask for that. Try again."),
        "key-long" => Some("That is not a recovery key. Check it for typos."),
        "limited" => Some("Too many wrong recovery keys. Wait a few minutes, then try again."),
        c => WholeRefused::ALL
            .into_iter()
            .find(|w| w.code() == c)
            .map(WholeRefused::words),
    }
}

/// Root's word on the last key, while it is fresh: what to say, and until when no new try is
/// taken (rate limited).
fn adopt_words(f: &Facts, now: i64) -> (Option<&'static str>, Option<i64>) {
    let Some(a) = f
        .status
        .last_adopt
        .as_ref()
        .filter(|a| !a.ok && now - a.at < ADOPT_SHOWN_SECS)
    else {
        return (None, None);
    };
    let wait = a.retry_after.filter(|t| *t > now);
    // Fixed words per kind: root's message may hold a path or an error's text.
    let words = match a.error {
        Some(AdoptError::WrongKey) => {
            "The recovery key doesn't open these backups. Check it for typos."
        }
        Some(AdoptError::RateLimited) => {
            "Too many wrong recovery keys. Wait a few minutes, then try again."
        }
        Some(AdoptError::NotMelissa) => {
            "There are no Melissa backups on this drive. Choose another drive."
        }
        Some(AdoptError::DriveMissing) => "The drive isn't connected. Plug it in and try again.",
        Some(AdoptError::Other) | None => {
            "Melissa couldn't open the backups. History has the reason."
        }
    };
    (Some(words), wait)
}

fn drive_rows(f: &Facts) -> Vec<(String, String, String, bool, bool)> {
    let Some(d) = f.drives.as_ref().filter(|d| d.drives_shared) else {
        return Vec::new();
    };
    d.drives
        .iter()
        .filter(|x| !x.system && (x.usable || x.backup))
        .map(|x| {
            let ok = x.usable && x.connected && melissa_hoststatus::valid_id(&x.id);
            let mut sub = size_words(x.size_bytes);
            if !x.connected {
                sub.push_str(" · not connected");
            }
            (x.id.clone(), drive_name(x), sub, x.connected, ok)
        })
        .collect()
}

fn drive_step(f: &Facts, error: Option<&str>) -> Markup {
    let names = drive_rows(f);
    let first = names.iter().position(|r| r.4);
    let rows: Vec<RadioRow<'_>> = names
        .iter()
        .enumerate()
        .map(|(i, (id, title, sub, connected, ok))| RadioRow {
            value: id,
            title,
            badge: connected.then_some(("Connected", Tone::Ok)),
            sub,
            icon: Some(Glyph::Server),
            checked: Some(i) == first,
            disabled: !ok,
        })
        .collect();
    html! {
        p.quiet { "Plug in the drive that holds Melissa's backups, then choose it." }
        @if let Some(e) = error { (notice(e, Tone::Caution)) }
        @if rows.is_empty() {
            (notice("No drive found. Plug in the backup drive; this page looks again by itself.", Tone::Attention))
        } @else {
            form.stack #setup-restore-drive method="post" action=(DRIVE_URL) {
                (csrf_field())
                (radio_list("drive", "Drive", false, &rows))
            }
        }
        (actions_row(
            if first.is_some() {
                setup_submit("setup-restore-drive", "Use this drive")
            } else {
                busy_button(Btn::primary(), "Use this drive")
            },
            true,
        ))
    }
}

fn key_step(f: &Facts, error: Option<&str>, now: i64, hours: Hours, zoned: &Zoned) -> Markup {
    let (said, wait) = adopt_words(f, now);
    let drive = f.backup_drive().map(drive_name).unwrap_or_default();
    let error = error.or(said);
    html! {
        p.quiet { "Enter the recovery key you saved when backups were set up on " (drive) "." }
        @if let Some(t) = wait {
            (notice(&format!("Too many wrong recovery keys. Try again after {}.",
                super::lower_first(&moment(t, zoned, hours))), Tone::Caution))
        }
        form.stack #setup-restore-key method="post" action=(KEY_URL) {
            (csrf_field())
            (text_field_checked("key", "Recovery key", "",
                Some("Nine groups of four letters and digits. Leave it empty if the backups aren't encrypted."),
                if wait.is_some() { None } else { error }))
        }
        (actions_row(
            if wait.is_some() {
                busy_button(Btn::primary(), "Open the backups")
            } else {
                setup_submit("setup-restore-key", "Open the backups")
            },
            true,
        ))
    }
}

fn backup_step(
    f: &Facts,
    error: Option<&str>,
    release: &str,
    hours: Hours,
    zoned: &Zoned,
) -> Markup {
    let runs = f
        .snapshots
        .as_ref()
        .map(|s| s.runs.as_slice())
        .unwrap_or_default();
    // (time, when, facts, badge, can be chosen)
    type Row = (String, String, String, Option<(&'static str, Tone)>, bool);
    let words: Vec<Row> = runs
        .iter()
        .map(|r| {
            let why = whole_refusal(r, release);
            let mut sub = run_facts(r);
            if !r.complete {
                sub.push_str(" · not complete");
            }
            let badge = match why {
                Some(WholeRefused::Newer) => Some(("Newer Melissa", Tone::Caution)),
                Some(_) => Some(("No settings", Tone::Caution)),
                None => None,
            };
            (
                r.time.to_string(),
                moment(r.time, zoned, hours),
                sub,
                badge,
                why.is_none(),
            )
        })
        .collect();
    let first = words.iter().position(|w| w.4);
    let rows: Vec<RadioRow<'_>> = words
        .iter()
        .enumerate()
        .map(|(i, (value, title, sub, badge, ok))| RadioRow {
            value,
            title,
            badge: *badge,
            sub,
            icon: None,
            checked: Some(i) == first,
            disabled: !ok,
        })
        .collect();
    let plain = !f.status.encrypted;
    let apps = (
        "Apps",
        html! { "Afterwards: Melissa lists them and, once you say yes, installs each again with its data" },
    );
    let tailscale = ("Tailscale", html! { "Needs signing in again" });
    let what: Vec<(&str, Markup)> = if plain {
        vec![
            ("Comes back", html! { (PLAIN_COMES_BACK) }),
            ("Starts fresh", html! { (PLAIN_FRESH) }),
            apps,
            ("Sign in", html! { "With the account you just made" }),
            tailscale,
            (
                "Kept",
                html! { "A safety copy of this device\u{2019}s chats and files as they are now, for 7 days" },
            ),
        ]
    } else {
        vec![
            (
                "Comes back",
                html! { "Melissa\u{2019}s settings, people and chats, as they were then" },
            ),
            apps,
            (
                "Sign in",
                html! { "With the owner password from then: the backup\u{2019}s accounts replace the one you just made" },
            ),
            tailscale,
            (
                "Kept",
                html! { "A safety copy of this device\u{2019}s settings as they are now, for 7 days" },
            ),
        ]
    };
    html! {
        @if let Some(e) = error { (notice(e, Tone::Caution)) }
        @if rows.is_empty() {
            (notice("This drive holds no backups Melissa can restore. Choose another drive, or start fresh.", Tone::Attention))
        } @else {
            form.stack #setup-restore-run method="post" action=(START_URL) {
                (csrf_field())
                (radio_list("at", "Backup", true, &rows))
                (facts(&what))
                @if plain { (check_box(PLAIN_FIELD, PLAIN_TICK, true)) }
                (text_field("confirm", &format!("Type {RESTORE_WORD} to confirm"), "", "", "text", None))
            }
        }
        (actions_row(
            if first.is_some() {
                setup_submit("setup-restore-run", "Restore")
            } else {
                busy_button(Btn::primary(), "Restore")
            },
            true,
        ))
    }
}

/// "Restored", or why not in fixed words (root's text goes to History).
fn item_words(item: &melissa_backup::status::ItemResult) -> Option<(String, Markup)> {
    let label = match item.item.as_str() {
        STATE_TAG => "Settings, people and chats".to_string(),
        "cluster" => "The apps\u{2019} cluster".to_string(),
        "start" => "Melissa".to_string(),
        other => {
            let app = other.strip_prefix("app:")?;
            // A name from the backup: shown only when it is an app name.
            if !melissa_appspec::valid_app_name(app) {
                return None;
            }
            app.to_string()
        }
    };
    let (word, tone) = if item.ok {
        ("Restored", Tone::Ok)
    } else if item.message.as_deref() == Some(whole::NOT_INSTALLED) {
        ("Not installed yet", Tone::Attention)
    } else {
        ("Not restored", Tone::Caution)
    };
    Some((label, status_badge(word, tone, Mark::Dot)))
}

fn check_step(f: &Facts, reinstall: Option<&ReinstallView>) -> Markup {
    let Some(r) = whole_result(f) else {
        return html! {};
    };
    let rows: Vec<(String, Markup)> = r.items.iter().filter_map(item_words).collect();
    let rows: Vec<(&str, Markup)> = rows.iter().map(|(k, v)| (k.as_str(), v.clone())).collect();
    let not_installed = r
        .items
        .iter()
        .any(|i| i.message.as_deref() == Some(whole::NOT_INSTALLED));
    html! {
        @if r.ok {
            (notice("Melissa is back as she was in the backup.", Tone::Ok))
        } @else {
            (notice("Not everything came back. History in Settings has the reasons.", Tone::Caution))
        }
        (facts(&rows))
        @if let Some(v) = reinstall {
            (reinstall_region(v))
        } @else if not_installed {
            p.quiet { "Install the apps marked \u{201c}Not installed yet\u{201d} again from Apps, then restore each in Settings \u{2192} Backups." }
        }
        p.quiet { "Tailscale needs signing in again: Settings \u{2192} Tailscale." }
        (setup_actions_with(&SetupActions {
            primary: link_button(Btn::primary(), "/", "Open Melissa"),
            ..SetupActions::default()
        }))
    }
}

/// The step's buttons: its primary one, "Start fresh instead" (before anything is restored)
/// and Back to Start.
fn actions_row(primary: Markup, fresh: bool) -> Markup {
    let back = crate::settings::setup::SetupStep::Start.href();
    let fields: &[(&str, &str)] = &[("start", "fresh")];
    setup_actions_with(&SetupActions {
        primary,
        secondary: fresh.then_some(PostAction {
            action: SETUP_START_URL,
            label: "Start fresh instead",
            fields,
        }),
        back: Some(&back),
        ..SetupActions::default()
    })
}

fn working(title: &str, text: &str, cancel: bool) -> Markup {
    html! {
        (progress_bar(title, "", 0, 0))
        p.quiet { (text) }
        @if cancel {
            (post_button(CANCEL_DRIVE_URL, Btn::secondary().sm(), "Cancel"))
        }
    }
}

fn body(
    ui: &Ui,
    f: &Facts,
    s: &Stage,
    error: Option<&str>,
    hours: Hours,
    reinstall: Option<&ReinstallView>,
) -> Markup {
    let zoned = local_now();
    let now = melissa_backup::now();
    let release = ui.settings.parts().release.version.clone();
    match s {
        Stage::Unavailable(why) => html! {
            (notice(why, Tone::Attention))
            (actions_row(html! {}, true))
        },
        Stage::Drive => drive_step(f, error),
        Stage::GettingDrive(id) => {
            let name = f
                .drives
                .as_ref()
                .and_then(|d| d.drives.iter().find(|x| &x.id == id))
                .map(drive_name)
                .unwrap_or_else(|| "the drive".into());
            working(
                "Getting the drive ready\u{2026}",
                &format!("Melissa is getting {name} ready. This takes a few seconds."),
                true,
            )
        }
        Stage::Key => key_step(f, error, now, hours, &zoned),
        Stage::Checking => working(
            "Opening the backups\u{2026}",
            "Melissa is trying the recovery key. This takes up to a minute.",
            false,
        ),
        Stage::Listing => working(
            "Reading the list of backups\u{2026}",
            "Melissa is reading which backups the drive holds.",
            false,
        ),
        Stage::Busy => working(
            "Busy with the backup drive\u{2026}",
            "A backup or restore is running. This page goes on when it's done.",
            false,
        ),
        Stage::Backup => backup_step(f, error, &release, hours, &zoned),
        Stage::Restoring => {
            let r = whole_restoring(f, &zoned, hours);
            html! {
                (status_badge("Restoring", Tone::Attention, Mark::Spin))
                (progress_bar(&r.step, "", 0, 0))
                p.quiet { (r.started) }
                p.quiet { "Melissa stops and starts again on the way: this page goes away for a few minutes and comes back by itself. Then sign in with the owner password from the backup." }
            }
        }
        Stage::Check => check_step(f, reinstall),
    }
}

fn region(
    ui: &Ui,
    f: &Facts,
    s: &Stage,
    error: Option<&str>,
    hours: Hours,
    reinstall: Option<&ReinstallView>,
) -> Markup {
    live_region(
        REGION_ID,
        &format!("{REGION_URL}?s={}", s.key()),
        3,
        s.live(),
        body(ui, f, s, error, hours, reinstall),
    )
}

// --- Handlers -------------------------------------------------------------------------------

#[derive(Deserialize, Default)]
pub(crate) struct PollQuery {
    /// The stage the polling region shows.
    #[serde(default)]
    s: Option<String>,
}

/// `GET /setup/restore[?e=<code>]` (owner only: setup checks).
pub(crate) async fn page(ui: &Ui, headers: &HeaderMap, e: Option<&str>) -> Response {
    let hours = Hours::pick(ui.settings.prefs().time_format, headers);
    let Some(env) = ui.settings.parts().backups.as_ref() else {
        let content = html! {
            (notice("Restoring from a backup works on the container install only.", Tone::Attention))
            (actions_row(html! {}, true))
        };
        return no_store(setup_page(&STEPS, 1, "Restore from a backup", content));
    };
    rescan_if_old(ui);
    list_if_missing(ui, true);
    let f = Facts::read(env);
    let s = stage(&f);
    let reinstall = if matches!(s, Stage::Check) {
        super::reinstall::view(ui, env, None).await
    } else {
        None
    };
    let content = region(ui, &f, &s, refusal(e), hours, reinstall.as_ref());
    no_store(setup_page(
        &STEPS,
        s.index(),
        "Restore from a backup",
        content,
    ))
}

/// `GET /ui/setup/restore?s=<stage>`: the region, or a reload when the stage moved on.
pub(crate) async fn poll(
    State(ui): State<Ui>,
    headers: HeaderMap,
    Query(q): Query<PollQuery>,
) -> Response {
    if let Some(r) = crate::settings::setup::owner_only() {
        return r;
    }
    let Some(env) = ui.settings.parts().backups.as_ref() else {
        return reload();
    };
    list_if_missing(&ui, true);
    let f = Facts::read(env);
    let s = stage(&f);
    if q.s.as_deref() != Some(s.key()) {
        return reload();
    }
    let hours = Hours::pick(ui.settings.prefs().time_format, &headers);
    no_store(region(&ui, &f, &s, None, hours, None))
}

fn reload() -> Response {
    let mut res = StatusCode::NO_CONTENT.into_response();
    res.headers_mut()
        .insert("hx-redirect", HeaderValue::from_static(PAGE_URL));
    super::no_store(res)
}

fn no_store(m: Markup) -> Response {
    super::no_store(m.into_response())
}

fn back(code: Option<&str>) -> Response {
    match code {
        Some(c) => Redirect::to(&format!("{PAGE_URL}?e={c}")).into_response(),
        None => Redirect::to(PAGE_URL).into_response(),
    }
}

/// The env and facts, or the answer when there are none (owner only).
fn facts_for(ui: &Ui) -> Result<(&BackupEnv, Facts), Box<Response>> {
    if let Some(r) = crate::settings::setup::owner_only() {
        return Err(Box::new(r));
    }
    let env = ui
        .settings
        .parts()
        .backups
        .as_ref()
        .ok_or_else(|| Box::new(back(None)))?;
    Ok((env, Facts::read(env)))
}

#[derive(Deserialize, Default)]
pub(crate) struct DriveForm {
    #[serde(default)]
    drive: String,
}

/// `POST /ui/setup/restore/drive` (`drive`): make it the backup drive (the host helper).
pub(crate) async fn drive(State(ui): State<Ui>, Form(form): Form<DriveForm>) -> Response {
    let (env, f) = match facts_for(&ui) {
        Ok(x) => x,
        Err(r) => return *r,
    };
    if stage(&f) != Stage::Drive {
        return back(None);
    }
    match use_drive(&ui, env, &f, &form.drive) {
        Ok(()) => back(None),
        Err(DriveRefused::NotListed) => back(Some("drive")),
        Err(DriveRefused::Failed) => back(Some("failed")),
    }
}

/// `POST /ui/setup/restore/cancel-drive`: take back the drive request.
pub(crate) async fn cancel_drive(State(ui): State<Ui>) -> Response {
    let (env, _) = match facts_for(&ui) {
        Ok(x) => x,
        Err(r) => return *r,
    };
    if let Err(e) = env.withdraw(&env.drive_requests()) {
        tracing::warn!("backup drive request: {e}");
        return back(Some("failed"));
    }
    back(None)
}

#[derive(Deserialize, Default)]
pub(crate) struct KeyForm {
    #[serde(default)]
    key: String,
}

/// `POST /ui/setup/restore/key` (`key`, empty for unencrypted backups): ask root to use the
/// backups on the drive (`adopt.json`, 0600). The key is never logged, audited or sent back.
pub(crate) async fn key(State(ui): State<Ui>, Form(form): Form<KeyForm>) -> Response {
    let (_, f) = match facts_for(&ui) {
        Ok(x) => x,
        Err(r) => return *r,
    };
    if stage(&f) != Stage::Key {
        return back(None);
    }
    let Some(target) = f.target() else {
        return back(None);
    };
    if adopt_words(&f, melissa_backup::now()).1.is_some() {
        return back(Some("limited"));
    }
    let typed = form.key.trim();
    if typed.len() > MAX_KEY_LEN {
        return back(Some("key-long"));
    }
    let req = Request::Adopt(AdoptRequest {
        target,
        key: (!typed.is_empty()).then(|| typed.to_string()),
    });
    match ask(&ui, &[req]) {
        Ok(()) => back(None),
        Err(()) => back(Some("failed")),
    }
}

#[derive(Deserialize, Default)]
pub(crate) struct StartForm {
    #[serde(default)]
    at: String,
    #[serde(default)]
    confirm: String,
    /// The tick for backups that aren't encrypted.
    #[serde(default)]
    unencrypted: Option<String>,
}

/// `POST /ui/setup/restore/start` (`at`, `confirm` = RESTORE): restore the whole device from
/// that backup (`restore-all@<t>`), checked as Settings checks it.
pub(crate) async fn start(State(ui): State<Ui>, Form(form): Form<StartForm>) -> Response {
    let (_, f) = match facts_for(&ui) {
        Ok(x) => x,
        Err(r) => return *r,
    };
    // A backup is always chosen here: "latest" isn't offered.
    if form.at.trim().is_empty() || form.at.trim() == "latest" {
        return back(Some(WholeRefused::Choose.code()));
    }
    let release = ui.settings.parts().release.version.clone();
    let plain_ok = form.unencrypted.as_deref() == Some("on");
    let request = match check_restore_all(&f, &form.confirm, &form.at, plain_ok, &release) {
        Ok(r) => r,
        Err(why) => return back(Some(why.code())),
    };
    match ask(&ui, &[request]) {
        Ok(()) => back(None),
        Err(()) => back(Some("failed")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refusals_are_fixed_words_only() {
        assert_eq!(refusal(None), None);
        assert_eq!(refusal(Some("<script>")), None);
        assert_eq!(refusal(Some("newer")), Some(WholeRefused::Newer.words()));
        for w in WholeRefused::ALL {
            assert_eq!(refusal(Some(w.code())), Some(w.words()));
        }
    }

    #[test]
    fn a_name_from_a_backup_is_shown_only_when_it_is_an_app_name() {
        let ok = melissa_backup::status::ItemResult::ok("app:notes");
        assert_eq!(item_words(&ok).map(|w| w.0), Some("notes".into()));
        let bad = melissa_backup::status::ItemResult::ok("app:../etc<b>");
        assert!(item_words(&bad).is_none());
        let other = melissa_backup::status::ItemResult::ok("weird");
        assert!(item_words(&other).is_none());
    }
}
