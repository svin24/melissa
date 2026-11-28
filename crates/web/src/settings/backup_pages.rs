//! Settings → Backups' markup, assembled only from `components` (owner design "Draft —
//! Backups", 2026-11-28). The view structs are filled by `backups.rs`.

use maud::{html, Markup};

use super::pages::{frame_head, Flash};
use crate::{
    components::{
        actions, announce_oob, announcer, busy_button, check_box, danger_confirm, disclosure,
        facts, inline_form, inline_select_with, key_block, link_button, live_region, narrow_only,
        notice, plain_action, post_button, progress_bar, radio_list, reload_on_back, section_steps,
        select_field, select_field_at, setting_card, setting_card_with, setting_row,
        setting_row_with, settings_head, settings_head_busy, settings_tools_oob, setup_submit,
        status_badge, toggle, wide_only, Btn, Choice, DangerConfirm, Glyph, KeyBlock, Mark,
        RadioRow, SettingsHead, Toggle, Tone,
    },
    pages::Frame,
};

/// The Backups section.
pub const BACKUPS_URL: &str = "/settings/backups";
/// DOM id of the Backups region.
pub const BACKUPS_ID: &str = "backups-settings";
const SAID_ID: &str = "backups-said";
const REGION_URL: &str = "/ui/settings/backups";
const CHANGE_URL: &str = "/settings/backups?drive=1";
const SCAN_URL: &str = "/ui/settings/backups/scan";
pub const WITHDRAW_URL: &str = "/ui/settings/backups/withdraw";
pub const CANCEL_DRIVE_URL: &str = "/ui/settings/backups/cancel-drive";
pub const KEY_REVEAL_URL: &str = "/ui/settings/backups/recovery-key/reveal";
const DRIVE_URL: &str = "/ui/settings/backups/drive";
const ENCRYPTION_URL: &str = "/ui/settings/backups/encryption";
const SETUP_URL: &str = "/ui/settings/backups/setup";
pub const KEY_URL: &str = "/ui/settings/backups/recovery-key";
const KEY_SAVED_URL: &str = "/ui/settings/backups/key-saved";
const START_URL: &str = "/ui/settings/backups/start";
const RUN_URL: &str = "/ui/settings/backups/run";
const WHEN_URL: &str = "/ui/settings/backups/when";
const KEEP_URL: &str = "/ui/settings/backups/keep";
const RESTORE_URL: &str = "/ui/settings/backups/restore";
pub const RESTORE_ALL_URL: &str = "/ui/settings/backups/restore-all";
/// Re-install the apps a whole restore listed (POST, with `?list=<created>`), and its region.
pub const REINSTALL_URL: &str = "/ui/settings/backups/reinstall";
pub const REINSTALL_REGION_URL: &str = "/ui/settings/backups/reinstall/region";
/// DOM id of the re-install region (Settings → Backups and the first-run restore's Check).
pub const REINSTALL_ID: &str = "backup-reinstall";
/// The setup steps (the existing stepper).
const STEPS: [&str; 3] = ["Drive", "Encryption", "Schedule"];

/// The head bar's Back up now.
#[derive(Default)]
pub enum HeadState {
    /// Setup: nothing in the head bar.
    #[default]
    None,
    /// "6 h ago" and Back up now.
    Ready(String),
    /// A backup runs: "Backing up…" with the spinner.
    Busy,
    /// Can't start now (the drive is away, a restore runs): the button, not pressable.
    Disabled(String),
}

/// One drive in the Drive step.
pub struct DriveRowView {
    pub id: String,
    pub title: String,
    pub connected: bool,
    pub sub: String,
    pub disabled: bool,
    pub checked: bool,
}

pub struct DriveStep {
    pub rows: Vec<DriveRowView>,
    /// The container sees the host's drives (else "run install.sh again").
    pub shared: bool,
    /// The last drive request failed: (words, the helper's message for Details).
    pub failed: Option<(String, String)>,
    pub scanning: bool,
    /// Backups are set up already: Cancel goes back to them.
    pub cancel: bool,
    pub can_continue: bool,
    pub error: Option<String>,
}

pub struct EncryptionStep {
    pub drive: String,
    pub encrypt: bool,
    pub connected: bool,
    /// Root's last refusal (a drive that isn't empty), for Details.
    pub problem: Option<String>,
}

/// When backups run (Updates' pattern).
pub struct WhenView {
    /// `daily`, `mon` … `sun`, or `off`.
    pub day: &'static str,
    pub hour: String,
    pub hours: Vec<(String, String)>,
    pub device_time: String,
    pub locked: Option<&'static str>,
}

/// How many backups are kept.
pub struct KeepView {
    pub recent: String,
    pub recent_choices: Vec<(String, String)>,
    pub monthly: String,
    pub monthly_choices: Vec<(String, String)>,
    /// "4 weekly and 6 monthly backups. Older ones are removed."
    pub words: String,
    pub locked: bool,
}

pub struct ScheduleStep {
    pub when: WhenView,
    pub keep: KeepView,
    pub drive: String,
}

/// The status card.
pub struct LastCard {
    pub desc: String,
    pub badge: (&'static str, Tone, bool),
    /// A backup runs: what it does now, and when it started.
    pub progress: Option<(String, Option<String>)>,
    pub below: Option<String>,
    pub notice: Option<(String, Tone)>,
    pub retry: bool,
    pub choose_drive: bool,
    pub next: Option<String>,
    /// History: (label, value).
    pub history: Vec<(String, String)>,
}

impl Default for LastCard {
    fn default() -> Self {
        Self {
            desc: String::new(),
            badge: ("Not backed up yet", Tone::Neutral, false),
            progress: None,
            below: None,
            notice: None,
            retry: false,
            choose_drive: false,
            next: None,
            history: Vec::new(),
        }
    }
}

/// One app's row: how it is backed up and its last result.
pub struct AppRowView {
    pub name: String,
    pub how: String,
    pub badge: (&'static str, Tone, bool),
}

/// One backup to restore from: (`latest` or its Unix time, "Today at 03:00 · complete",
/// can be chosen).
pub type RunChoice = (String, String, bool);

pub struct RestoreCard {
    /// Apps the backups hold (each backup is checked again when the form is sent).
    pub apps: Vec<String>,
    /// The backups, newest first ("The latest backup" first).
    pub runs: Vec<RunChoice>,
    /// When the latest backup was made.
    pub latest: Option<String>,
    /// Why nothing can be restored now.
    pub blocked: Option<String>,
    /// The last restore's outcome (a day long).
    pub result: Option<(String, Tone)>,
    /// The restore form was refused: why.
    pub error: Option<String>,
    /// The Restore everything form was refused: why.
    pub whole_error: Option<String>,
    /// The backups aren't encrypted: Restore everything needs this tick (field name, words).
    pub plain: Option<(&'static str, &'static str)>,
}

pub struct NormalView {
    pub card: LastCard,
    pub apps: Vec<AppRowView>,
    pub when: WhenView,
    pub keep: KeepView,
    pub locked: Option<&'static str>,
    pub encryption: String,
    pub drive: String,
    pub restore: RestoreCard,
}

pub struct RestoringView {
    pub app: String,
    pub started: String,
    pub step: String,
    /// The whole device (Melissa stops and starts on the way).
    pub whole: bool,
}

pub enum BackupsBody {
    Unavailable(&'static str),
    Drive(DriveStep),
    GettingDrive(String),
    Encryption(EncryptionStep),
    SettingUp(String),
    /// The key is masked here; Show and Copy fetch it ([`key_shown`]).
    Key {
        error: Option<String>,
    },
    Schedule(ScheduleStep),
    Restoring(RestoringView),
    Normal(Box<NormalView>),
}

impl Default for BackupsBody {
    fn default() -> Self {
        Self::Unavailable("")
    }
}

#[derive(Default)]
pub struct BackupsView {
    pub body: BackupsBody,
    pub head: HeadState,
    pub flash: Option<Flash>,
    /// The region polls itself (something runs).
    pub live: bool,
    /// The Drive step was opened with Change drive (its poll keeps it).
    pub change_drive: bool,
    /// Requests nobody answered: who didn't (Withdraw takes them back).
    pub stale: Option<String>,
    /// Read out when a poll finds the work done.
    pub announce: Option<String>,
    /// The apps a whole restore listed for re-installing (its own region, above).
    pub reinstall: Option<ReinstallView>,
}

/// The apps of a whole-device restore, offered for re-installing (PLAN Q113 (d)): one row per
/// app, one confirmation for the whole list, then each app's progress and outcome.
pub struct ReinstallView {
    pub rows: Vec<ReinstallRow>,
    /// The one confirmation, when it can be asked.
    pub confirm: Option<ReinstallConfirm>,
    /// Where the confirmation posts (with the list it was asked for).
    pub action: String,
    /// Why it can't be asked now (fixed words).
    pub blocked: Option<&'static str>,
    /// The outcome of the whole list, once done.
    pub notice: Option<(&'static str, Tone)>,
    /// A refused confirmation (fixed words).
    pub error: Option<&'static str>,
    /// Apps are being installed and restored now.
    pub working: bool,
    /// The region polls itself.
    pub live: bool,
}

/// The one confirmation of a re-install: every app with its spec in a deploy confirmation's
/// words, RESTORE typed, and a tick per app that would run without gVisor from backups that
/// aren't encrypted.
pub struct ReinstallConfirm {
    /// "Re-install these 3 apps: …?"
    pub question: String,
    /// App name, what its spec does (`AppSpec::summary`).
    pub apps: Vec<(String, String)>,
    /// Field name, label: the ticks (each its own app's).
    pub allow: Vec<(String, String)>,
    /// The backups aren't encrypted.
    pub plain: bool,
}

pub struct ReinstallRow {
    pub name: String,
    pub desc: &'static str,
    /// Badge words, tone, spinning.
    pub badge: (&'static str, Tone, bool),
}

/// The re-install card in its region (polled while apps are being installed).
pub fn reinstall_region(v: &ReinstallView) -> Markup {
    live_region(
        REINSTALL_ID,
        REINSTALL_REGION_URL,
        3,
        v.live,
        setting_card_with(
            Some("Apps from the backup"),
            Some("These apps were in the backup. Melissa can install each again and put its data back."),
            html! {
                @for r in &v.rows {
                    (setting_row_with(
                        html! { (r.name) },
                        Some(html! { (r.desc) }),
                        status_badge(r.badge.0, r.badge.1, if r.badge.2 { Mark::Spin } else { Mark::None }),
                        None,
                    ))
                }
                (setting_row_with(
                    html! { @if v.working { "In progress" } @else if v.notice.is_some() { "Outcome" } @else { "Re-install" } },
                    None,
                    html! {},
                    Some(html! {
                        @if let Some(e) = v.error { (notice(e, Tone::Caution)) }
                        @if let Some((text, tone)) = &v.notice { (notice(text, *tone)) }
                        @if v.working {
                            p.quiet { "Melissa installs one app at a time, then puts its data back. You can close this page." }
                        }
                        @if let Some(b) = v.blocked { p.quiet { (b) } }
                        @if let Some(c) = &v.confirm {
                            (reinstall_confirm(c, &v.action, v.error))
                        }
                    }),
                ))
            },
        ),
    )
}

/// Words of the re-install confirmation for backups that aren't encrypted.
pub const REINSTALL_PLAIN: &str = "These backups aren\u{2019}t encrypted, so anyone who had the drive could have changed these settings. Check each app above. An app that would run without the gVisor sandbox needs its own tick; without it, Melissa leaves that app out.";

fn reinstall_confirm(c: &ReinstallConfirm, action: &str, error: Option<&str>) -> Markup {
    let mut facts: Vec<(&str, &str)> = vec![("Re-install", c.question.as_str())];
    facts.extend(c.apps.iter().map(|(n, w)| (n.as_str(), w.as_str())));
    facts.push((
        "Then",
        "Melissa puts each app\u{2019}s data back from the backup, one app at a time",
    ));
    if c.plain {
        facts.push(("Not encrypted", REINSTALL_PLAIN));
    }
    danger_confirm(&DangerConfirm {
        label: "Re-install apps",
        facts: &facts,
        fields: (!c.allow.is_empty()).then(|| {
            html! {
                @for (name, label) in &c.allow { (check_box(name, label, false)) }
            }
        }),
        word: super::backups::RESTORE_WORD,
        action,
        target: REINSTALL_ID,
        error,
    })
}

impl BackupsView {
    pub fn unavailable(why: &'static str) -> Self {
        Self {
            body: BackupsBody::Unavailable(why),
            ..Self::default()
        }
    }
}

pub fn backups_page(f: &Frame<'_>, v: &BackupsView) -> Markup {
    let head = SettingsHead {
        lead: None,
        tools: tools(v),
    };
    frame_head(
        f,
        "Backups",
        None,
        head,
        html! {
            (reload_on_back()) (announcer(SAID_ID))
            @if let Some(r) = &v.reinstall { (reinstall_region(r)) }
            (body(v))
        },
    )
}

/// The revealed key, in place of the masked block (`POST .../recovery-key/reveal`).
pub fn key_shown(key: &str) -> Markup {
    key_block(&KeyBlock {
        key: Some(key),
        reveal: KEY_REVEAL_URL,
    })
}

/// The region for htmx answers and its poll, with the head bar's tools out of band.
pub fn backups_region(v: &BackupsView) -> Markup {
    html! {
        (body(v))
        (settings_tools_oob(tools(v).unwrap_or_default()))
        @if let Some(t) = &v.announce { (announce_oob(SAID_ID, t)) }
    }
}

/// What a finished poll reads out: the status card's word and notice.
pub fn announcement(v: &BackupsView) -> String {
    match &v.body {
        BackupsBody::Normal(n) => match &n.card.notice {
            Some((t, _)) => format!("{}. {t}", n.card.badge.0),
            None => n.card.badge.0.to_string(),
        },
        BackupsBody::Key { .. } => "Your recovery key is ready.".into(),
        BackupsBody::Encryption(_) => "The drive is ready.".into(),
        _ => String::new(),
    }
}

fn tools(v: &BackupsView) -> Option<Markup> {
    let look = Btn::secondary().sm();
    match &v.head {
        HeadState::None => None,
        HeadState::Ready(checked) => Some(settings_head(
            checked,
            RUN_URL,
            BACKUPS_ID,
            "Back up now",
            look,
        )),
        HeadState::Busy => Some(settings_head_busy("", "Backing up\u{2026}", look, true)),
        HeadState::Disabled(checked) => {
            Some(settings_head_busy(checked, "Back up now", look, false))
        }
    }
}

fn body(v: &BackupsView) -> Markup {
    let url = if v.change_drive {
        "/ui/settings/backups?drive=1"
    } else {
        REGION_URL
    };
    let content = html! {
        @if let Some(fl) = &v.flash { (notice(&fl.text, fl.tone)) }
        @if let Some(s) = &v.stale {
            (notice(s, Tone::Caution))
            (actions(plain_action(WITHDRAW_URL, BACKUPS_ID, "Withdraw requests", false)))
        }
        @match &v.body {
            BackupsBody::Unavailable(why) => (setting_card(None, setting_row("Backups", Some(why), html! {}))),
            BackupsBody::Drive(d) => (drive_step(d)),
            BackupsBody::GettingDrive(name) => (section_steps(&STEPS, 0, "Choose a drive for backups", None, html! {
                (progress_bar(&format!("Getting {name} ready\u{2026}"), "", 0, 0))
                p.quiet { "This takes up to a minute." }
                (actions(plain_action(CANCEL_DRIVE_URL, BACKUPS_ID, "Cancel", false)))
            })),
            BackupsBody::Encryption(e) => (encryption_step(e)),
            BackupsBody::SettingUp(name) => (section_steps(&STEPS, 1, "Encryption", None, html! {
                (progress_bar(&format!("Setting up {name}\u{2026}"), "", 0, 0))
                p.quiet { "This takes about a minute." }
            })),
            BackupsBody::Key { error } => (key_step(error.as_deref())),
            BackupsBody::Schedule(s) => (schedule_step(s)),
            BackupsBody::Restoring(r) => (restoring(r)),
            BackupsBody::Normal(n) => (normal(n)),
        }
    };
    live_region(BACKUPS_ID, url, 3, v.live, content)
}

fn drive_step(d: &DriveStep) -> Markup {
    let rows: Vec<RadioRow<'_>> = d
        .rows
        .iter()
        .map(|r| RadioRow {
            value: &r.id,
            title: &r.title,
            badge: r.connected.then_some(("Connected", Tone::Ok)),
            sub: &r.sub,
            icon: Some(Glyph::Server),
            checked: r.checked,
            disabled: r.disabled,
        })
        .collect();
    section_steps(
        &STEPS,
        0,
        "Choose a drive for backups",
        Some("Melissa copies her settings, chats and every app\u{2019}s data there. Plug in a drive to see it here."),
        html! {
            @if !d.shared {
                (notice("Melissa can\u{2019}t see the host\u{2019}s drives yet. Run install.sh again on the host, then open this page again.", Tone::Attention))
            }
            @if let Some((text, details)) = &d.failed {
                (notice(text, Tone::Caution))
                (disclosure("Details", false, html! { p.quiet { (details) } }))
            }
            @if let Some(e) = &d.error { (notice(e, Tone::Caution)) }
            @if d.scanning {
                (progress_bar("Looking for drives\u{2026}", "", 0, 0))
            } @else if rows.is_empty() {
                (notice("No drives found. Plug one in, then look again.", Tone::Info))
            } @else {
                form.stack #backup-drive-form method="post" action=(DRIVE_URL) hx-post=(DRIVE_URL)
                    hx-target={ "#" (BACKUPS_ID) } hx-swap="outerHTML" {
                    (crate::components::csrf_field())
                    (radio_list("drive", "Drive", false, &rows))
                }
            }
            (actions(html! {
                @if d.can_continue { (setup_submit("backup-drive-form", "Continue")) }
                @else { (busy_button(Btn::primary(), "Continue")) }
                @if !d.scanning { (plain_action(SCAN_URL, BACKUPS_ID, "Look again", false)) }
                @if d.cancel { (link_button(Btn::link(), BACKUPS_URL, "Cancel")) }
            }))
        },
    )
}

fn encryption_step(e: &EncryptionStep) -> Markup {
    const LABEL: &str = "Encrypt backups";
    section_steps(
        &STEPS,
        1,
        "Encryption",
        None,
        html! {
            @if let Some(p) = &e.problem {
                (notice(&format!("Melissa couldn\u{2019}t set up {}. It may hold other files: choose an empty drive, or one with no other data.", e.drive), Tone::Caution))
                (disclosure("Details", false, html! { p.quiet { (p) } }))
            }
            @if !e.connected {
                (notice(&format!("Plug in {} to go on.", e.drive), Tone::Attention))
            }
            (setting_card(None, setting_row_with(
                html! { (LABEL) },
                Some(html! {
                    @if e.encrypt { "Recommended. Without the recovery key nobody can read the drive." }
                    @else { "Off." }
                }),
                toggle(&Toggle {
                    action: ENCRYPTION_URL,
                    target: BACKUPS_ID,
                    label: LABEL,
                    on: e.encrypt,
                    locked: None,
                }),
                (!e.encrypt).then(|| notice(
                    "Without encryption, anyone who has this drive can read Melissa\u{2019}s settings, chats, the cluster\u{2019}s keys and every app\u{2019}s data. App passwords are left out of the backup, so restored apps keep the passwords they have then.",
                    Tone::Attention,
                )),
            )))
            @if e.encrypt {
                p.quiet { "Next, Melissa makes a recovery key and shows it once." }
            }
            form #backup-setup-form method="post" action=(SETUP_URL) hx-post=(SETUP_URL)
                hx-target={ "#" (BACKUPS_ID) } hx-swap="outerHTML" {
                (crate::components::csrf_field())
                input type="hidden" name="encrypt" value=(if e.encrypt { "on" } else { "off" });
            }
            (actions(html! {
                @if e.connected { (setup_submit("backup-setup-form", "Continue")) }
                @else { (busy_button(Btn::primary(), "Continue")) }
                (link_button(Btn::link(), CHANGE_URL, "Back"))
            }))
        },
    )
}

fn key_step(error: Option<&str>) -> Markup {
    section_steps(
        &STEPS,
        1,
        "Your recovery key",
        Some("Melissa shows it only until you confirm you saved it, and asks for your password first. You need it to restore, also on a new device. Keep it somewhere other than this device: on paper or in a password manager."),
        html! {
            (key_block(&KeyBlock { key: None, reveal: KEY_REVEAL_URL }))
            (actions(post_button(KEY_URL, Btn::secondary().sm(), "Download as a file")))
            @if let Some(e) = error { (notice(e, Tone::Caution)) }
            form.stack #backup-key-form method="post" action=(KEY_SAVED_URL) hx-post=(KEY_SAVED_URL)
                hx-target={ "#" (BACKUPS_ID) } hx-swap="outerHTML" {
                (crate::components::csrf_field())
                (check_box("saved", "I saved the recovery key", true))
            }
            (actions(setup_submit("backup-key-form", "Continue")))
        },
    )
}

fn choices(list: &[(String, String)]) -> Vec<Choice<'_>> {
    list.iter()
        .map(|(value, label)| Choice {
            value,
            label,
            enabled: true,
        })
        .collect()
}

fn day_choices(current: &str) -> Vec<Choice<'static>> {
    let mut out: Vec<Choice<'static>> = melissa_settings::updates::UpdateDay::ALL
        .iter()
        .map(|d| Choice {
            value: d.as_str(),
            label: d.label(),
            enabled: true,
        })
        .collect();
    if current == "off" {
        out.push(Choice {
            value: "off",
            label: "Only when asked",
            enabled: true,
        });
    }
    out
}

/// The When selects (day and hour).
fn when_fields(w: &WhenView) -> Markup {
    let days = day_choices(w.day);
    let hours = choices(&w.hours);
    let busy = w.locked.is_some();
    html! {
        (inline_select_with("day", "How often", &days, w.day, busy))
        (inline_select_with("hour", "Time", &hours, &w.hour, busy))
    }
}

/// The Keep selects.
fn keep_fields(k: &KeepView) -> Markup {
    let recent = choices(&k.recent_choices);
    let monthly = choices(&k.monthly_choices);
    html! {
        (inline_select_with("recent", "Recent backups kept", &recent, &k.recent, k.locked))
        (inline_select_with("monthly", "Monthly backups kept", &monthly, &k.monthly, k.locked))
    }
}

fn when_desc(w: &WhenView) -> Markup {
    html! { "Around this time. Device time (" (w.device_time) ")." }
}

fn schedule_step(s: &ScheduleStep) -> Markup {
    section_steps(
        &STEPS,
        2,
        "When to back up",
        None,
        html! {
            form #backup-start-form method="post" action=(START_URL) hx-post=(START_URL)
                hx-target={ "#" (BACKUPS_ID) } hx-swap="outerHTML" {
                (crate::components::csrf_field())
                (setting_card(None, html! {
                    (setting_row_with(html! { "When" }, Some(when_desc(&s.when)), when_fields(&s.when), None))
                    (setting_row_with(html! { "Keep" }, Some(html! { (s.keep.words) }), keep_fields(&s.keep), None))
                }))
            }
            p.quiet { "Backups go to " (s.drive) ". The first one starts as soon as you turn backups on." }
            (actions(setup_submit("backup-start-form", "Turn on backups")))
        },
    )
}

fn restoring(r: &RestoringView) -> Markup {
    setting_card_with(
        Some("Restore"),
        None,
        setting_row_with(
            html! { @if r.whole { "Restoring the whole device" } @else { "Restoring " (r.app) } },
            Some(html! { (r.started) }),
            wide_only(status_badge("Restoring", Tone::Attention, Mark::Spin)),
            Some(html! {
                (narrow_only(status_badge("Restoring", Tone::Attention, Mark::Spin)))
                (progress_bar(&r.step, "", 0, 0))
                @if r.whole {
                    p.quiet { "Melissa stops and starts again on the way: this page goes away for a few minutes and comes back by itself. Then sign in with your password from the backup." }
                } @else {
                    p.quiet { (r.app) " is stopped until this finishes. Other apps keep running. You can close this page." }
                }
            }),
        ),
    )
}

fn normal(n: &NormalView) -> Markup {
    let c = &n.card;
    let badge = status_badge(
        c.badge.0,
        c.badge.1,
        if c.badge.2 { Mark::Spin } else { Mark::None },
    );
    let history: Vec<(&str, Markup)> = c
        .history
        .iter()
        .map(|(k, v)| (k.as_str(), html! { (v) }))
        .collect();
    let buttons = c.retry || c.choose_drive;
    html! {
        (setting_card(None, setting_row_with(
            html! { "Last backup" },
            Some(html! { (c.desc) }),
            wide_only(badge.clone()),
            Some(html! {
                (narrow_only(badge))
                @if let Some((label, started)) = &c.progress {
                    @if let Some(s) = started { p.quiet { (s) } }
                    (progress_bar(label, "", 0, 0))
                }
                @if let Some(b) = &c.below { p.quiet { (b) } }
                @if let Some((text, tone)) = &c.notice { (notice(text, *tone)) }
                @if buttons {
                    (actions(html! {
                        @if c.retry { (plain_action(RUN_URL, BACKUPS_ID, "Try again", false)) }
                        @if c.choose_drive { (link_button(Btn::secondary(), CHANGE_URL, "Choose another drive")) }
                    }))
                }
                @if let Some(next) = &c.next { p.quiet { (next) } }
                @if !history.is_empty() { (disclosure("History", false, facts(&history))) }
            }),
        )))
        (setting_card_with(Some("Apps"), Some("Each app is backed up the way that keeps its data whole."), html! {
            @if n.apps.is_empty() {
                (setting_row("No apps backed up yet", Some("They show here after the first backup."), html! {}))
            }
            @for a in &n.apps {
                (setting_row_with(
                    html! { (a.name) },
                    Some(html! { (a.how) }),
                    status_badge(a.badge.0, a.badge.1, if a.badge.2 { Mark::Spin } else { Mark::None }),
                    None,
                ))
            }
        }))
        (setting_card_with(Some("Schedule"), n.locked, html! {
            (setting_row_with(html! { "When" }, Some(when_desc(&n.when)), inline_form(WHEN_URL, BACKUPS_ID, when_fields(&n.when)), None))
            (setting_row_with(html! { "Keep" }, Some(html! { (n.keep.words) }), inline_form(KEEP_URL, BACKUPS_ID, keep_fields(&n.keep)), None))
            (setting_row("Encryption", Some(&n.encryption), html! {}))
            (setting_row("Drive", Some(&n.drive),
                if n.locked.is_some() { busy_button(Btn::secondary().sm(), "Change drive") }
                else { link_button(Btn::secondary().sm(), CHANGE_URL, "Change drive") }))
        }))
        (restore_card(&n.restore))
    }
}

fn restore_card(r: &RestoreCard) -> Markup {
    const LABEL: &str = "Restore an app";
    const WHOLE: &str = "Restore everything";
    let latest = r.latest.as_deref().unwrap_or("the latest backup");
    let replaced = format!(
        "The app\u{2019}s data, with the copy from the backup you choose (the latest is from {latest})"
    );
    let lost = "Changes in the app since that backup";
    let app_choices: Vec<Choice<'_>> = r
        .apps
        .iter()
        .map(|a| Choice {
            value: a,
            label: a,
            enabled: true,
        })
        .collect();
    let run_choices: Vec<Choice<'_>> = r
        .runs
        .iter()
        .map(|(value, label, enabled)| Choice {
            value,
            label,
            enabled: *enabled,
        })
        .collect();
    let backup_field = html! {
        (select_field_at("at", "Backup", &run_choices, Some("latest")))
    };
    setting_card_with(
        Some("Restore"),
        None,
        html! {
            (setting_row_with(
                html! { (LABEL) },
                Some(html! { "Put one app\u{2019}s data back as it was in a backup." }),
                html! {
                    @if r.blocked.is_some() { (busy_button(Btn::secondary().sm(), LABEL)) }
                },
                Some(html! {
                    @if let Some((text, tone)) = &r.result { (notice(text, *tone)) }
                    @if let Some(b) = &r.blocked {
                        p.quiet { (b) }
                    } @else {
                        (danger_confirm(&DangerConfirm {
                            label: LABEL,
                            facts: &[
                                ("Replaced", &replaced),
                                ("Lost", lost),
                                ("Meanwhile", "The app is stopped while its data is copied back"),
                                ("Kept", "A safety copy of the data it replaces, for 7 days"),
                            ],
                            fields: Some(html! {
                                (select_field("app", "App", &app_choices))
                                (backup_field)
                            }),
                            word: super::backups::RESTORE_WORD,
                            action: RESTORE_URL,
                            target: BACKUPS_ID,
                            error: r.error.as_deref(),
                        }))
                    }
                }),
            ))
            (setting_row_with(
                html! { (WHOLE) },
                Some(html! {
                    @if r.plain.is_some() {
                        "Chats and files, as they were in a backup. The backups aren\u{2019}t encrypted, so nothing else comes back."
                    } @else {
                        "Melissa\u{2019}s settings, people and chats, as they were in a backup."
                    }
                }),
                html! {
                    @if r.blocked.is_some() { (busy_button(Btn::danger_quiet().sm(), WHOLE)) }
                },
                Some(html! {
                    @if let Some(b) = &r.blocked {
                        p.quiet { (b) }
                    } @else {
                        (danger_confirm(&DangerConfirm {
                            label: WHOLE,
                            facts: if r.plain.is_some() { &[
                                ("Comes back", super::backups::PLAIN_COMES_BACK),
                                ("Starts fresh", super::backups::PLAIN_FRESH),
                                ("Apps", "The cluster starts fresh, without apps. Afterwards Melissa lists the backup\u{2019}s apps and, once you say yes, installs each again with its data"),
                                ("Lost", "Chats and files changed since that backup"),
                                ("Meanwhile", "Melissa stops and starts again: this page goes away for a few minutes. Sign in afterwards with your password now"),
                                ("Kept", "A safety copy of the chats and files it replaces and of the old cluster with its apps, for 7 days"),
                                ("Tailscale", "Needs signing in again"),
                            ] } else { &[
                                ("Replaced", "Melissa\u{2019}s settings, people and chats, with the copies from that backup"),
                                ("Apps", "The cluster starts fresh, without apps. Afterwards Melissa lists the backup\u{2019}s apps and, once you say yes, installs each again with its data"),
                                ("Lost", "Everything changed since that backup"),
                                ("Meanwhile", "Melissa stops and starts again: this page goes away for a few minutes. Sign in afterwards with the password from then"),
                                ("Kept", "A safety copy of Melissa\u{2019}s settings and of the old cluster with its apps, for 7 days"),
                                ("Tailscale", "Needs signing in again"),
                            ] },
                            fields: Some(html! {
                                (backup_field)
                                @if let Some((name, words)) = r.plain { (check_box(name, words, true)) }
                            }),
                            word: super::backups::RESTORE_WORD,
                            action: RESTORE_ALL_URL,
                            target: BACKUPS_ID,
                            error: r.whole_error.as_deref(),
                        }))
                    }
                }),
            ))
        },
    )
}
