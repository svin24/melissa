//! Settings → Help (owner, 2026-11-28; Penpot "Draft — Troubleshooting"): six common problems,
//! each with a short sentence, what Melissa checked and its result, and one action. Always
//! listed (unlike Needs attention, which shows only what is broken), so someone who "can't open
//! Melissa on my phone" finds the answer even when Melissa sees nothing wrong. Checks only read;
//! nothing here changes a setting.
//!
//! - `GET /settings/help[?topic=<id>]`: the page. The owner's checks run when it opens (a result
//!   younger than a minute is reused, so a phone reload doesn't run them again), and the page
//!   waits a moment for them; if they take longer it shows "Checking" and polls
//!   `GET /ui/settings/help` (the region). `?topic=` lists that topic's checks
//!   (Needs attention and other pages link to `?topic=<id>#help-<id>`).
//! - `POST /ui/settings/help/check` (Check again): runs them now (and asks the host helper for
//!   a fresh `network.json`); htmx gets the region in its checking state, a plain form a
//!   redirect once they are done.
//!
//! Members see three topics (opening Melissa, their agents, their apps), worked out for them,
//! with no checks list, host commands or diagnostics; the owner hears about the rest.
//!
//! Host commands (firewalld, the host's own Tailscale) are shown with Copy only where Melissa
//! can't fix it herself: the owner-approved `tailscale serve` exception, extended to Help
//! (2026-11-28). The firewall state comes from the host helper's `network.json` (root reads
//! it); without it the page says it couldn't tell.
//!
//! "Copy diagnostics" (owner only): `crate::diagnostics`.

use std::{
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex,
    },
    time::{Duration, SystemTime},
};

use axum::{
    extract::{Query, State},
    http::HeaderMap,
    response::{IntoResponse, Redirect, Response},
};
use melissa_hoststatus::network::{self, Firewalld, Network, Ufw};
use melissa_settings::{
    disk::{size_words, Level},
    tailscale::{serve::Serve, Management, State as TsState},
    updates::HostKind,
};
use serde::Deserialize;

use super::pages;
use crate::{
    attention::{self, days_ago, now_secs, Severity, BACKUPS_URL, FREE_SPACE_URL, UPDATES_URL},
    components::{CheckResult, TopicState},
    is_htmx,
    state::Apps,
    ui::Ui,
};

/// The section.
pub const HELP_URL: &str = "/settings/help";
/// The region (polled while the checks run).
pub const REGION_URL: &str = "/ui/settings/help";
/// Check again.
pub const CHECK_URL: &str = "/ui/settings/help/check";
/// DOM id of the region.
pub const HELP_ID: &str = "help";
/// A result younger than this is shown again without checking.
const FRESH_SECS: u64 = 60;
/// How long the page waits for the checks before it shows "Checking".
const PAGE_WAIT: Duration = Duration::from_secs(3);
/// How long Check again without script waits before it redirects.
const FORM_WAIT: Duration = Duration::from_secs(15);
/// How long Check again waits for the host helper's fresh `network.json`.
const NETWORK_WAIT: Duration = Duration::from_secs(3);

/// The topics' ids (their anchors are `help-<id>`).
pub const TOPICS: [&str; 6] = ["remote", "sign-in", "apps", "disk", "backup", "update"];

/// Where a page links for help with `topic` (one of [`TOPICS`]).
pub fn topic_href(topic: &str) -> String {
    format!("{HELP_URL}?topic={topic}#help-{topic}")
}

/// One check, as worked out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Check {
    pub result: CheckResult,
    pub text: String,
    pub detail: Option<String>,
    pub code: Option<String>,
    /// What the diagnostics say about it: fixed words and numbers only, never a name, an
    /// address or a label (the text can hold the backup drive's label or an app's name).
    pub fact: String,
}

impl Check {
    /// A check with fixed words (they are its diagnostics fact too).
    fn new(result: CheckResult, text: &'static str) -> Self {
        Self::said(result, text.to_string(), text)
    }

    /// A check whose words are put together; `fact` says the same for the diagnostics without
    /// names, labels or addresses.
    fn said(result: CheckResult, text: String, fact: impl Into<String>) -> Self {
        Self {
            result,
            text,
            detail: None,
            code: None,
            fact: fact.into(),
        }
    }

    fn detail(mut self, d: impl Into<String>) -> Self {
        self.detail = Some(d.into());
        self
    }

    fn code(mut self, c: impl Into<String>) -> Self {
        self.code = Some(c.into());
        self
    }
}

/// One topic, as worked out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Topic {
    pub id: &'static str,
    pub title: &'static str,
    pub summary: String,
    pub state: TopicState,
    pub checks: Vec<Check>,
    /// The line before the command, and the command.
    pub command: Option<(String, String)>,
    pub action: Option<(String, String)>,
}

/// The six titles, in order.
fn title(id: &str) -> &'static str {
    match id {
        "remote" => "Can\u{2019}t open Melissa from another device",
        "sign-in" => "An agent can\u{2019}t sign in",
        "apps" => "An app won\u{2019}t start",
        "disk" => "The disk is full",
        "backup" => "The backup drive isn\u{2019}t found",
        _ => "An update failed or rolled back",
    }
}

/// What the owner's checks found, and when.
#[derive(Debug, Clone)]
pub(crate) struct Report {
    pub at: u64,
    pub topics: Vec<Topic>,
    /// The diagnostics: the fixed facts and the log tail as of the check, redacted.
    pub diagnostics: Vec<String>,
}

/// The last result and whether checks run now (one run at a time).
#[derive(Default)]
pub(crate) struct Cache {
    last: Mutex<Option<Report>>,
    running: AtomicBool,
}

impl Cache {
    fn last(&self) -> Option<Report> {
        self.last.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn store(&self, r: Report) {
        *self.last.lock().unwrap_or_else(|e| e.into_inner()) = Some(r);
    }

    fn running(&self) -> bool {
        self.running.load(Ordering::Acquire)
    }
}

/// Start the checks in the background unless they run already.
fn start(ui: &Ui) {
    start_after(ui, None);
}

/// [`start`], first waiting (up to [`NETWORK_WAIT`]) for a `network.json` newer than `before`
/// when `net_before` is given (Check again just asked the helper for one).
fn start_after(ui: &Ui, net_before: Option<Option<SystemTime>>) {
    let cache = &ui.settings.help_cache();
    if cache.running.swap(true, Ordering::AcqRel) {
        return;
    }
    let ui = ui.clone();
    tokio::spawn(async move {
        if let Some(before) = net_before {
            wait_for_network(Path::new(network::FILE), before, NETWORK_WAIT).await;
        }
        let report = gather(&ui).await;
        let cache = ui.settings.help_cache();
        cache.store(report);
        cache.running.store(false, Ordering::Release);
    });
}

/// Wait up to `max` for running checks to finish.
async fn wait(ui: &Ui, max: Duration) {
    let until = tokio::time::Instant::now() + max;
    while ui.settings.help_cache().running() && tokio::time::Instant::now() < until {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// A fresh result, or start the checks (and wait `max` for them).
async fn fresh_or_start(ui: &Ui, max: Duration) -> Option<Report> {
    let fresh = |r: &Report| now_secs().saturating_sub(r.at) < FRESH_SECS;
    let cache = ui.settings.help_cache();
    if !cache.running() {
        if let Some(r) = cache.last().filter(fresh) {
            return Some(r);
        }
        start(ui);
    }
    wait(ui, max).await;
    if cache.running() {
        None
    } else {
        cache.last()
    }
}

fn is_owner() -> bool {
    crate::auth::signed_in().is_none_or(|p| p.is_owner())
}

// --- The checks -----------------------------------------------------------------------------

/// Work every topic out (the owner's view).
pub(crate) async fn gather(ui: &Ui) -> Report {
    let now = now_secs();
    let net = network_report(ui);
    let topics = vec![
        remote(ui, net.as_ref()).await,
        sign_in(ui, None),
        apps(ui, None).await,
        disk(ui),
        backup(ui, now),
        update(ui, now),
    ];
    let facts = facts(ui, &topics);
    let names: Vec<String> = ui.auth.people().into_iter().map(|p| p.username).collect();
    // Reading the executable (is a message fixed text?) takes a moment: off the async threads.
    let log = tokio::task::spawn_blocking(|| {
        let events = crate::diagnostics::log_tail().events();
        crate::diagnostics::log_lines(&events, &crate::diagnostics::shipped)
    })
    .await
    .unwrap_or_default();
    Report {
        at: now,
        topics,
        diagnostics: crate::diagnostics::text(&facts, &log, &names),
    }
}

/// The host helper's `network.json`, on a container install.
fn network_report(ui: &Ui) -> Option<Network> {
    (ui.settings.parts().updates.kind == HostKind::Container)
        .then(|| network::read(Path::new(network::FILE)))
        .flatten()
}

/// Ask the host helper for a fresh `network.json` (read-only on the host; it usually lands
/// within a second or two). `Some(the file's time before)` when asked, `None` when there is no
/// helper to ask.
fn ask_network(ui: &Ui) -> Option<Option<SystemTime>> {
    let env = &ui.settings.parts().updates;
    if env.kind != HostKind::Container || !env.helper_installed() {
        return None;
    }
    let before = modified(Path::new(network::FILE));
    let path = env.request_dir.join(network::REQUEST);
    match std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&path)
    {
        Ok(_) => Some(before),
        Err(e) => {
            tracing::warn!(error.kind = %io_kind(&e), "Help: couldn't ask the host helper for the network facts");
            None
        }
    }
}

/// An I/O error's kind as one word (`permission_denied`), for the log.
fn io_kind(e: &std::io::Error) -> String {
    format!("{:?}", e.kind()).to_ascii_lowercase()
}

fn modified(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// Wait until `path` is newer than `before` (written again), at most `max`; the checks then
/// read the old file (or none) and say what they can.
async fn wait_for_network(path: &Path, before: Option<SystemTime>, max: Duration) -> bool {
    let until = tokio::time::Instant::now() + max;
    loop {
        let now = modified(path);
        if now.is_some() && now != before {
            return true;
        }
        if tokio::time::Instant::now() >= until {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// The firewalld command that lets podman's published ports through again (install.sh prints
/// the same; README, "firewalld").
const FIREWALLD_FIX: &str = "sudo sed -i 's/^StrictForwardPorts=.*/StrictForwardPorts=no/' \
                             /etc/firewalld/firewalld.conf && sudo firewall-cmd --reload";

/// "Can't open Melissa from another device": this device, the home network, the host's
/// firewall, Tailscale and its HTTPS.
async fn remote(ui: &Ui, net: Option<&Network>) -> Topic {
    let mut checks = vec![Check::new(
        CheckResult::Ok,
        "Melissa answers on this device",
    )];
    let mut command = None;
    // A way in for other devices that works: the home network or HTTPS on the tailnet.
    let mut route: Option<String> = None;
    let lan = net.map(|n| !n.loopback_only());
    match net {
        Some(n) if n.loopback_only() => checks.push(
            Check::new(CheckResult::Info, "The page is open to this device only")
                .detail("Other devices open Melissa through Tailscale."),
        ),
        Some(n) => {
            let mut c = Check::new(CheckResult::Ok, "The page is open on your home network");
            if let Some(p) = n.ui_port {
                c = c.detail(format!("Port {p} on this computer, over plain HTTP."));
            }
            checks.push(c);
        }
        None => checks.push(
            Check::new(
                CheckResult::Unknown,
                "Couldn\u{2019}t tell whether the page is open on your home network",
            )
            .detail("The host doesn\u{2019}t report it on this install."),
        ),
    }
    let firewall_blocks = match net {
        Some(n) => match (n.firewalld, n.ufw) {
            (Firewalld::Strict, _) => {
                checks.push(
                    Check::new(
                        CheckResult::Fail,
                        "The host\u{2019}s firewall drops Melissa\u{2019}s ports",
                    )
                    .detail("firewalld runs with StrictForwardPorts=yes."),
                );
                command = Some((
                    "To let them through, run this on the host:".to_string(),
                    FIREWALLD_FIX.to_string(),
                ));
                true
            }
            (Firewalld::Unknown, _) | (_, Ufw::Unknown) => {
                checks.push(Check::new(
                    CheckResult::Unknown,
                    "Couldn\u{2019}t tell what the host\u{2019}s firewall does",
                ));
                false
            }
            (_, Ufw::On) => {
                checks.push(
                    Check::new(
                        CheckResult::Unknown,
                        "ufw runs on the host. Melissa can\u{2019}t tell whether it lets her ports through",
                    ),
                );
                false
            }
            (Firewalld::On, Ufw::Off) => {
                checks.push(Check::new(
                    CheckResult::Ok,
                    "The host\u{2019}s firewall lets Melissa\u{2019}s ports through",
                ));
                false
            }
            (Firewalld::Off, Ufw::Off) => {
                checks.push(Check::new(
                    CheckResult::Ok,
                    "No firewall on the host blocks Melissa\u{2019}s ports",
                ));
                false
            }
        },
        None => {
            checks.push(
                Check::new(
                    CheckResult::Unknown,
                    "Couldn\u{2019}t tell what the host\u{2019}s firewall does",
                )
                .detail("Only the host can read it."),
            );
            false
        }
    };
    if lan == Some(true) && !firewall_blocks {
        route = Some("Other devices on your home network can open Melissa.".into());
    }
    let control = ui.settings.parts().tailscale.clone();
    // Tailscale off is a problem only when the home network isn't a way in either.
    let off_result = if route.is_none() {
        CheckResult::Fail
    } else {
        CheckResult::Info
    };
    match &control {
        None => checks.push(Check::new(
            CheckResult::Info,
            "Melissa doesn\u{2019}t run Tailscale on this install",
        )),
        Some(c) if c.management() == Management::Host => {
            checks.push(
                Check::new(CheckResult::Unknown, "The host runs its own Tailscale")
                    .detail("Melissa can\u{2019}t see whether it serves her page."),
            );
            if command.is_none() {
                command = Some((
                    "If other devices can\u{2019}t open Melissa, run this on the host:".into(),
                    format!("sudo tailscale serve --bg http://127.0.0.1:{}", c.ui_port()),
                ));
            }
        }
        Some(c) if c.management() == Management::Unavailable => checks.push(Check::new(
            CheckResult::Info,
            "Melissa doesn\u{2019}t run Tailscale on this install",
        )),
        Some(c) => match c.state().await {
            TsState::Connected(_) => {
                checks.push(Check::new(CheckResult::Ok, "Tailscale is connected"));
                match c.serve_state().await {
                    Serve::On { url } => {
                        checks.push(
                            Check::new(CheckResult::Ok, "HTTPS on your tailnet is on")
                                .code(url.clone()),
                        );
                        route = Some(format!("Open {url} on a device in your tailnet."));
                    }
                    Serve::Off => {
                        checks.push(
                            Check::new(off_result, "HTTPS on your tailnet is off").detail(
                                "Turn on \u{201c}Open Melissa from your other devices\u{201d} \
                                 in Tailscale settings.",
                            ),
                        );
                    }
                    Serve::NeedsHttps(_) => {
                        checks.push(Check::new(
                            CheckResult::Fail,
                            "Your tailnet doesn\u{2019}t allow HTTPS yet",
                        ));
                    }
                    Serve::TurningOn => checks.push(Check::new(
                        CheckResult::Unknown,
                        "HTTPS on your tailnet is turning on",
                    )),
                    Serve::Unavailable => {}
                }
            }
            TsState::Off | TsState::NotManaged => {
                checks.push(Check::new(off_result, "Melissa\u{2019}s Tailscale is off"));
            }
            TsState::Starting => checks.push(Check::new(
                CheckResult::Unknown,
                "Melissa\u{2019}s Tailscale is starting",
            )),
            other => {
                checks.push(
                    Check::new(
                        CheckResult::Fail,
                        "Melissa\u{2019}s Tailscale isn\u{2019}t connected",
                    )
                    .detail(other.sentence()),
                );
            }
        },
    }
    let failed = checks.iter().find(|c| c.result == CheckResult::Fail);
    let (state, summary) = match (failed, &route) {
        (Some(f), _) => (TopicState::Problem, sentence(&f.text)),
        (None, Some(r)) => (TopicState::Fine, r.clone()),
        (None, None) => (
            TopicState::Unknown,
            "Melissa couldn\u{2019}t tell whether other devices reach her.".to_string(),
        ),
    };
    // A problem on one way in, and the way that works ("... Tailscale works").
    let summary = match (state, &route) {
        (TopicState::Problem, Some(r)) => format!("{summary} {r}"),
        _ => summary,
    };
    Topic {
        id: "remote",
        title: title("remote"),
        summary,
        state,
        checks,
        command,
        action: control
            .filter(|c| c.management() == Management::Melissa)
            .map(|_| ("Open Tailscale".into(), pages::TAILSCALE_URL.into())),
    }
}

/// `s` for the diagnostics when it is one short word of lowercase letters, digits, `_` and `-`
/// (a backend's id), else `instead`.
fn fact_word(s: &str, instead: &str) -> String {
    let ok = (1..=32).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-');
    if ok { s } else { instead }.to_string()
}

/// `s` for the diagnostics when it is plain words, numbers and a version (letters, digits,
/// spaces and `.,:()'’+-`, at most 120 characters), else `instead`. Only for text Melissa puts
/// together from fixed words and versions; never for names or labels.
fn fact_text(s: &str, instead: &str) -> String {
    let ok = s.chars().count() <= 120
        && s.chars().all(|c| {
            c.is_ascii_alphanumeric()
                || matches!(
                    c,
                    ' ' | '.' | ',' | ':' | '(' | ')' | '\'' | '\u{2019}' | '+' | '-'
                )
        });
    if ok { s } else { instead }.to_string()
}

/// A check's words as a sentence.
fn sentence(text: &str) -> String {
    if text.ends_with('.') {
        text.to_string()
    } else {
        format!("{text}.")
    }
}

/// "An agent can't sign in": the providers the agents use. `member`: their id (their helpers
/// and Melissa only, no checks list).
fn sign_in(ui: &Ui, member: Option<&str>) -> Topic {
    use std::collections::BTreeMap;
    #[derive(Default)]
    struct Users {
        lead: Option<String>,
        helpers: Vec<String>,
        stuck: bool,
    }
    let lead_views = ui.lead.backends();
    let agents = ui.lead.agents();
    let helpers: Vec<_> = agents
        .list()
        .into_iter()
        .filter(|a| member.is_none_or(|m| a.creator.as_deref() == Some(m)))
        .filter_map(|a| Some((agents.backends_of(&a.id).ok()?, a)))
        .collect();
    let mut out: BTreeMap<String, Users> = BTreeMap::new();
    if let Some((b, fell_back)) = attention::signed_out_backend(&lead_views) {
        let u = out.entry(b).or_default();
        u.lead = Some(agents.lead_name());
        u.stuck |= !fell_back;
    }
    for (views, a) in &helpers {
        if let Some((b, fell_back)) = attention::signed_out_backend(views) {
            let u = out.entry(b).or_default();
            u.helpers.push(a.name.clone());
            u.stuck |= !fell_back;
        }
    }
    // What each agent runs on now.
    let mut in_use: Vec<(String, bool, Option<&'static str>)> = Vec::new();
    for v in lead_views
        .iter()
        .chain(helpers.iter().flat_map(|(v, _)| v.iter()))
        .filter(|b| b.current)
    {
        if !in_use.iter().any(|(n, _, _)| *n == v.name) {
            in_use.push((v.name.clone(), v.available, v.reason));
        }
    }
    let mut checks: Vec<Check> = Vec::new();
    for (name, available, reason) in &in_use {
        let label = crate::feed::backend_label(name);
        let id = fact_word(name, "a provider");
        let (result, rest) = match (available, reason) {
            (true, _) => (CheckResult::Ok, "is ready"),
            (false, Some("not_logged_in")) => (CheckResult::Fail, "needs signing in again"),
            (false, Some("not_installed")) => (CheckResult::Fail, "isn\u{2019}t installed"),
            (false, _) => (CheckResult::Unknown, "isn\u{2019}t ready"),
        };
        checks.push(Check::said(
            result,
            format!("{label} {rest}"),
            format!("{id} {rest}"),
        ));
    }
    for b in out.keys() {
        if !in_use.iter().any(|(n, _, _)| n == b) {
            let label = crate::feed::backend_label(b);
            let id = fact_word(b, "a provider");
            checks.push(Check::said(
                CheckResult::Fail,
                format!("{label} needs signing in again"),
                format!("{id} needs signing in again"),
            ));
        }
    }
    let n_helpers = helpers.len();
    let everyone = match (member.is_some(), n_helpers) {
        (true, 0) => "Melissa can answer.".to_string(),
        (true, _) => "Melissa and your helpers can answer.".to_string(),
        (false, 0) => "Melissa can answer.".to_string(),
        (false, 1) => "Melissa and 1 helper can answer.".to_string(),
        (false, n) => format!("Melissa and {n} helpers can answer."),
    };
    let first = out.iter().next();
    let (state, summary, action) = match first {
        Some((backend, u)) => {
            let label = crate::feed::backend_label(backend);
            let who = attention::who_words(u.lead.as_deref(), &u.helpers);
            let one = u.helpers.len() + usize::from(u.lead.is_some()) == 1;
            let then = match (u.stuck, one) {
                (true, _) => format!("{who} can\u{2019}t answer until then."),
                (false, true) => format!("{who} uses another provider until then."),
                (false, false) => format!("{who} use another provider until then."),
            };
            let href = match ui.settings.provider_of(backend) {
                Some(p) => format!("/settings/providers?p={p}"),
                None => "/settings/providers".to_string(),
            };
            let action = if member.is_some() {
                ("Open chat".to_string(), "/".to_string())
            } else {
                ("Sign in again".to_string(), href)
            };
            let state = if u.stuck {
                TopicState::Problem
            } else {
                TopicState::Check
            };
            (
                state,
                format!("{label} needs signing in again. {then}"),
                action,
            )
        }
        None if member.is_some() => (
            TopicState::Fine,
            everyone,
            ("Open chat".to_string(), "/".to_string()),
        ),
        None => (
            TopicState::Fine,
            everyone,
            (
                "Open Providers".to_string(),
                "/settings/providers".to_string(),
            ),
        ),
    };
    Topic {
        id: "sign-in",
        title: title("sign-in"),
        summary,
        state,
        checks,
        command: None,
        action: Some(action),
    }
}

/// "An app won't start": the apps this person sees.
async fn apps(ui: &Ui, member: Option<&str>) -> Topic {
    let snap = ui.cluster.get().await;
    let mut checks = Vec::new();
    let open_apps = ("Open Apps".to_string(), "/cluster".to_string());
    let (state, summary, action) = match &snap.apps {
        Apps::Known { installed } => {
            let cx = ui.apps_cx(None);
            let mine: Vec<_> = installed
                .iter()
                .filter(|a| {
                    member.is_none()
                        || cx.looker.may_see(
                            crate::app_list::person_of(a, &cx.owners).as_deref(),
                            &a.name,
                        )
                })
                .collect();
            // The apps that aren't running by name; the running ones as a count.
            let ready = mine.iter().filter(|a| a.phase == "ready").count();
            for a in mine.iter().filter(|a| a.phase != "ready") {
                let name = a.display_name();
                // The diagnostics name no app (an app's name can be the owner's own words).
                let (result, rest) = match a.phase.as_str() {
                    "failing" => (CheckResult::Fail, " keeps failing to start"),
                    "starting" => (CheckResult::Info, " is starting"),
                    "stopped" | "stopping" => (CheckResult::Info, " is stopped"),
                    _ => (CheckResult::Unknown, ": state unknown"),
                };
                checks.push(Check::said(
                    result,
                    format!("{name}{rest}"),
                    format!("an app{rest}"),
                ));
            }
            match (ready, checks.is_empty()) {
                (0, _) => {}
                (1, true) => checks.push(Check::new(CheckResult::Ok, "The app is running")),
                (n, true) => {
                    let t = format!("All {n} apps are running");
                    checks.push(Check::said(CheckResult::Ok, t.clone(), t));
                }
                (1, false) => checks.push(Check::new(CheckResult::Ok, "1 other app is running")),
                (n, false) => {
                    let t = format!("{n} other apps are running");
                    checks.push(Check::said(CheckResult::Ok, t.clone(), t));
                }
            }
            let failing: Vec<_> = mine.iter().filter(|a| a.phase == "failing").collect();
            let running: Vec<String> = mine
                .iter()
                .filter(|a| a.phase == "ready")
                .map(|a| a.display_name())
                .collect();
            match failing.as_slice() {
                [] if mine.is_empty() => (TopicState::Fine, "No apps yet.".to_string(), open_apps),
                [] => {
                    let words = if running.len() == mine.len() {
                        match running.as_slice() {
                            [one] => format!("{one} is running."),
                            [a, b] if member.is_some() => format!("{a} and {b} are running."),
                            _ => format!("All {} apps are running.", running.len()),
                        }
                    } else {
                        format!("{} of {} apps are running.", running.len(), mine.len())
                    };
                    (TopicState::Fine, words, open_apps)
                }
                [one] => {
                    let name = one.display_name();
                    (
                        TopicState::Problem,
                        format!("{name} keeps failing to start."),
                        (
                            format!("Open {name}"),
                            format!("/cluster/apps/{}", one.name),
                        ),
                    )
                }
                many => (
                    TopicState::Problem,
                    format!("{} apps keep failing to start.", many.len()),
                    open_apps,
                ),
            }
        }
        Apps::Unreachable => {
            checks.push(Check::new(
                CheckResult::Fail,
                "The app platform doesn\u{2019}t answer",
            ));
            (
                TopicState::Problem,
                "The app platform doesn\u{2019}t answer, so apps can\u{2019}t start.".into(),
                open_apps,
            )
        }
        Apps::NotSetUp => (
            TopicState::NotSetUp,
            "Apps don\u{2019}t run on this install.".into(),
            open_apps,
        ),
        Apps::Unknown => (
            TopicState::Unknown,
            "Melissa couldn\u{2019}t tell yet. Try again in a minute.".into(),
            open_apps,
        ),
    };
    Topic {
        id: "apps",
        title: title("apps"),
        summary,
        state,
        checks,
        command: None,
        action: Some(action),
    }
}

/// "The disk is full": the system disk.
fn disk(ui: &Ui) -> Topic {
    let probe = ui.settings.attention().sources().disk.clone();
    let space = probe
        .as_ref()
        .and_then(|p| p.system_space(p.drives().as_ref()));
    let (state, summary, checks) = match space {
        Some(s) => {
            let words = format!(
                "{} free of {} on the system disk.",
                size_words(s.free),
                size_words(s.total)
            );
            let (state, result, more) = match s.level() {
                Level::Ok => (TopicState::Fine, CheckResult::Ok, ""),
                Level::Low => (
                    TopicState::Check,
                    CheckResult::Fail,
                    " Apps can stop when it\u{2019}s full.",
                ),
                Level::Full => (
                    TopicState::Problem,
                    CheckResult::Fail,
                    " Apps can\u{2019}t save new files.",
                ),
            };
            (
                state,
                format!("{words}{more}"),
                vec![{
                    let t = words.trim_end_matches('.').to_string();
                    Check::said(result, t.clone(), t)
                }],
            )
        }
        None => (
            TopicState::Unknown,
            "Melissa couldn\u{2019}t read the system disk\u{2019}s free space.".to_string(),
            vec![Check::new(
                CheckResult::Unknown,
                "Couldn\u{2019}t read the free space",
            )],
        ),
    };
    Topic {
        id: "disk",
        title: title("disk"),
        summary,
        state,
        checks,
        command: None,
        action: Some(("Open Disk space".into(), FREE_SPACE_URL.into())),
    }
}

/// "The backup drive isn't found": the backups' status and the drive.
fn backup(ui: &Ui, now: u64) -> Topic {
    let sources = ui.settings.attention().sources().clone();
    let open = Some(("Open Backups".to_string(), BACKUPS_URL.to_string()));
    let facts = sources.backup.as_ref().and_then(|read| read());
    let drive = sources
        .disk
        .as_ref()
        .and_then(|p| p.drives())
        .and_then(|d| d.drives.into_iter().find(|d| d.backup));
    let mut checks = Vec::new();
    let (state, summary, action) = match facts {
        None => (
            TopicState::NotSetUp,
            "Backups aren\u{2019}t on this install.".to_string(),
            None,
        ),
        Some(b) if !b.configured => (
            TopicState::NotSetUp,
            "No backup drive is set up.".to_string(),
            open,
        ),
        Some(b) => {
            let name = drive
                .as_ref()
                .map(|d| d.name())
                .unwrap_or_else(|| "The backup drive".into());
            // The diagnostics never carry the drive's label.
            if b.waiting_for_drive || drive.as_ref().is_some_and(|d| !d.connected) {
                checks.push(Check::said(
                    CheckResult::Fail,
                    format!("{name} isn\u{2019}t connected"),
                    "the backup drive isn\u{2019}t connected",
                ));
            } else {
                checks.push(Check::said(
                    CheckResult::Ok,
                    format!("{name} is connected"),
                    "the backup drive is connected",
                ));
            }
            match b.last_ok {
                Some(t) => {
                    let t = format!("Last backup {}", days_ago(now, t));
                    checks.push(Check::said(CheckResult::Ok, t.clone(), t));
                }
                None => checks.push(Check::new(CheckResult::Info, "No backup yet")),
            }
            if b.last_run.as_ref().is_some_and(|r| !r.ok) {
                checks.push(Check::new(CheckResult::Fail, "The last backup failed"));
            }
            if b.key_pending {
                checks.push(Check::new(
                    CheckResult::Fail,
                    "The recovery key isn\u{2019}t confirmed",
                ));
            }
            let items = attention::backup_items(&b, now);
            let worst = items.iter().max_by_key(|i| i.severity);
            match worst {
                Some(i) => (
                    if i.severity == Severity::Broken {
                        TopicState::Problem
                    } else {
                        TopicState::Check
                    },
                    format!("{}. {}", i.title, i.body),
                    open,
                ),
                None => {
                    let last = b
                        .last_ok
                        .map(|t| format!(" Last backup {}.", days_ago(now, t)))
                        .unwrap_or_default();
                    (
                        TopicState::Fine,
                        format!("{name} is connected.{last}"),
                        open,
                    )
                }
            }
        }
    };
    Topic {
        id: "backup",
        title: title("backup"),
        summary,
        state,
        checks,
        command: None,
        action,
    }
}

/// "An update failed or rolled back": the host helper's update status.
fn update(ui: &Ui, now: u64) -> Topic {
    let version = ui.settings.parts().release.version.clone();
    let state = ui.settings.update_state();
    let items = attention::update_items(&state);
    let running = format!("{version} is running");
    let mut checks = vec![Check::said(
        CheckResult::Ok,
        running.clone(),
        fact_text(&running, "this version is running"),
    )];
    let just = state.status.as_ref().and_then(|s| s.just_updated.as_ref());
    if let Some(j) = just {
        let t = format!("The last update went fine {}", days_ago(now, j.at));
        checks.push(Check::said(CheckResult::Ok, t.clone(), t));
    }
    for i in &items {
        checks.push(
            Check::said(
                CheckResult::Fail,
                i.title.clone(),
                fact_text(&i.title, "an update problem"),
            )
            .detail(i.body.clone()),
        );
    }
    let (topic_state, summary) = match items.iter().max_by_key(|i| i.severity) {
        Some(i) => (
            if i.severity == Severity::Broken {
                TopicState::Problem
            } else {
                TopicState::Check
            },
            i.body.clone(),
        ),
        None => (
            TopicState::Fine,
            match just {
                Some(j) => format!(
                    "{version} is running. The last update went fine {}.",
                    days_ago(now, j.at)
                ),
                None => format!("{version} is running."),
            },
        ),
    };
    Topic {
        id: "update",
        title: title("update"),
        summary,
        state: topic_state,
        checks,
        command: None,
        action: Some(("Open Updates".into(), UPDATES_URL.into())),
    }
}

// --- Diagnostics ------------------------------------------------------------------------------

/// The diagnostics' fixed facts: versions, the checks, disk and memory. Built only from known
/// fields (redacted again when shown).
fn facts(ui: &Ui, topics: &[Topic]) -> Vec<String> {
    let parts = ui.settings.parts();
    let release = &parts.release;
    let kind = match parts.updates.kind {
        HostKind::Container => "container install",
        HostKind::Nix => "Nix install",
        HostKind::Other => "run from source",
    };
    let channel = if release.version.contains("-edge") {
        "edge"
    } else if release.version.contains("-beta") {
        "beta"
    } else {
        "stable"
    };
    let mut out = vec![format!(
        "Melissa {} ({channel}) · {kind} · {}",
        release.version,
        std::env::consts::ARCH
    )];
    let mut host = Vec::new();
    if let Some(up) = uptime() {
        host.push(format!("uptime {up}"));
    }
    if let Some((used, total)) = memory() {
        host.push(format!(
            "memory {} of {}",
            size_words(used),
            size_words(total)
        ));
    }
    if !host.is_empty() {
        out.push(host.join(" · "));
    }
    out.extend(topic_facts(topics));
    out
}

/// Each topic's state and its checks' facts; never the summaries or the checks' words, which
/// can hold the backup drive's label, app names or the tailnet address.
fn topic_facts(topics: &[Topic]) -> Vec<String> {
    let mut out = Vec::new();
    for t in topics {
        out.push(format!("{}: {}", t.title, state_word(t.state)));
        for c in &t.checks {
            let mark = match c.result {
                CheckResult::Ok => "ok",
                CheckResult::Fail => "problem",
                CheckResult::Unknown => "couldn't tell",
                CheckResult::Info => "info",
            };
            out.push(format!("  {mark}: {}", c.fact));
        }
    }
    out
}

fn state_word(s: TopicState) -> &'static str {
    match s {
        TopicState::Checking => "checking",
        TopicState::Fine => "fine",
        TopicState::Check => "check this",
        TopicState::Problem => "problem",
        TopicState::Unknown => "couldn't tell",
        TopicState::NotSetUp => "not set up",
    }
}

/// "3 days", "5 h" from `/proc/uptime`.
fn uptime() -> Option<String> {
    let text = std::fs::read_to_string("/proc/uptime").ok()?;
    let secs: f64 = text.split_whitespace().next()?.parse().ok()?;
    let secs = secs as u64;
    Some(match secs {
        0..3600 => format!("{} min", secs / 60),
        3600..86_400 => format!("{} h", secs / 3600),
        _ => format!("{} days", secs / 86_400),
    })
}

/// Memory in use and in all (bytes) from `/proc/meminfo`.
fn memory() -> Option<(u64, u64)> {
    let text = std::fs::read_to_string("/proc/meminfo").ok()?;
    let kib = |key: &str| -> Option<u64> {
        text.lines()
            .find(|l| l.starts_with(key))?
            .split_whitespace()
            .nth(1)?
            .parse::<u64>()
            .ok()
            .map(|k| k * 1024)
    };
    let total = kib("MemTotal:")?;
    let available = kib("MemAvailable:")?;
    Some((total.saturating_sub(available), total))
}

// --- The page ---------------------------------------------------------------------------------

#[derive(Deserialize, Default)]
pub(super) struct HelpQuery {
    #[serde(default)]
    topic: Option<String>,
}

/// The member's three topics, worked out for them now (no checks list).
async fn member_topics(ui: &Ui, me: &str) -> Vec<Topic> {
    let remote = {
        let route = match &ui.settings.parts().tailscale {
            Some(c) if c.management() == Management::Melissa => match c.serve_state().await {
                Serve::On { url } => Some(url),
                _ => None,
            },
            _ => None,
        };
        let owner = owner_name(ui);
        Topic {
            id: "remote",
            title: title("remote"),
            summary: match &route {
                Some(url) => format!("Melissa is on at {url} on your tailnet."),
                None => format!("Ask {owner} to set up access from your other devices."),
            },
            state: if route.is_some() {
                TopicState::Fine
            } else {
                TopicState::Unknown
            },
            checks: Vec::new(),
            command: None,
            action: None,
        }
    };
    let mut sign_in = sign_in(ui, Some(me));
    sign_in.checks.clear();
    let mut apps = apps(ui, Some(me)).await;
    apps.checks.clear();
    vec![remote, sign_in, apps]
}

/// The owner's username ("the owner" if there is none).
fn owner_name(ui: &Ui) -> String {
    ui.auth
        .people()
        .into_iter()
        .find(|p| p.is_owner())
        .map(|p| p.username)
        .unwrap_or_else(|| "the owner".into())
}

/// The view: the topics (or the checking state) and, for the owner, the diagnostics.
fn view(report: Option<&Report>, topic: Option<&str>) -> pages::HelpView {
    let checked = report
        .map(|r| match now_secs().saturating_sub(r.at) {
            0..60 => "Checked just now".to_string(),
            s => format!("Checked {} min ago", s / 60),
        })
        .unwrap_or_default();
    pages::HelpView {
        topics: report.map_or_else(checking_topics, |r| r.topics.clone()),
        checking: report.is_none(),
        checked,
        open: topic.filter(|t| TOPICS.contains(t)).map(str::to_string),
        diagnostics: report.map(|r| r.diagnostics.clone()),
        member_note: None,
    }
}

/// Every topic while the checks run.
fn checking_topics() -> Vec<Topic> {
    let words = [
        "Checking ports and HTTPS\u{2026}",
        "Checking providers\u{2026}",
        "Checking apps\u{2026}",
        "Checking the disk\u{2026}",
        "Checking backups\u{2026}",
        "Checking updates\u{2026}",
    ];
    let actions = [
        ("Open Tailscale", pages::TAILSCALE_URL),
        ("Open Providers", "/settings/providers"),
        ("Open Apps", "/cluster"),
        ("Open Disk space", FREE_SPACE_URL),
        ("Open Backups", BACKUPS_URL),
        ("Open Updates", UPDATES_URL),
    ];
    TOPICS
        .iter()
        .zip(words)
        .zip(actions)
        .map(|((id, w), (l, h))| Topic {
            id,
            title: title(id),
            summary: w.to_string(),
            state: TopicState::Checking,
            checks: Vec::new(),
            command: None,
            action: Some((l.to_string(), h.to_string())),
        })
        .collect()
}

async fn member_view(ui: &Ui, me: &str) -> pages::HelpView {
    pages::HelpView {
        topics: member_topics(ui, me).await,
        checking: false,
        checked: String::new(),
        open: None,
        diagnostics: None,
        member_note: Some(format!(
            "{} hears about disk space, backups and updates.",
            owner_name(ui)
        )),
    }
}

pub(super) async fn page(State(ui): State<Ui>, Query(q): Query<HelpQuery>) -> Response {
    let v = match crate::auth::signed_in().filter(|p| !p.is_owner()) {
        Some(p) => member_view(&ui, &p.id).await,
        None => {
            let report = fresh_or_start(&ui, PAGE_WAIT).await;
            view(report.as_ref(), q.topic.as_deref())
        }
    };
    ui.framed(|f| pages::help_page(f, &v)).await.into_response()
}

/// `GET /ui/settings/help`: the region (polled while the checks run).
pub(super) async fn region(State(ui): State<Ui>, Query(q): Query<HelpQuery>) -> Response {
    if !is_owner() {
        let me = crate::auth::signed_in().map(|p| p.id).unwrap_or_default();
        return pages::help_region(&member_view(&ui, &me).await).into_response();
    }
    let cache = ui.settings.help_cache();
    let report = if cache.running() { None } else { cache.last() };
    if report.is_none() && !cache.running() {
        start(&ui);
    }
    pages::help_region(&view(report.as_ref(), q.topic.as_deref())).into_response()
}

/// `POST /ui/settings/help/check`: Check again.
pub(super) async fn check(State(ui): State<Ui>, headers: HeaderMap) -> Response {
    if !is_owner() {
        return Redirect::to(HELP_URL).into_response();
    }
    let net_before = ask_network(&ui);
    start_after(&ui, net_before);
    if is_htmx(&headers) {
        return pages::help_region(&view(None, None)).into_response();
    }
    wait(&ui, FORM_WAIT).await;
    Redirect::to(HELP_URL).into_response()
}

/// The value of Help's row in the phone's Settings list: how many topics have a problem.
pub(super) fn list_value(ui: &Ui) -> String {
    match ui.settings.help_cache().last() {
        Some(r) => {
            let n = r
                .topics
                .iter()
                .filter(|t| matches!(t.state, TopicState::Problem | TopicState::Check))
                .count();
            match n {
                0 => "Fine".into(),
                1 => "1 problem".into(),
                n => format!("{n} problems"),
            }
        }
        None => "Not checked yet".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn topic_links_have_an_anchor() {
        assert_eq!(
            topic_href("remote"),
            "/settings/help?topic=remote#help-remote"
        );
        for t in TOPICS {
            assert!(!title(t).is_empty());
        }
        assert_eq!(checking_topics().len(), 6);
    }

    #[test]
    fn sentences_end_once() {
        assert_eq!(sentence("Tailscale is off"), "Tailscale is off.");
        assert_eq!(sentence("Done."), "Done.");
    }

    #[test]
    fn the_facts_carry_no_labels_names_or_addresses() {
        let topic = Topic {
            id: "backup",
            title: title("backup"),
            summary: "Alex\u{2019}s Passport is connected. Open https://box.example-tailnet.ts.net"
                .into(),
            state: TopicState::Problem,
            checks: vec![
                Check::said(
                    CheckResult::Fail,
                    "Alex\u{2019}s Passport isn\u{2019}t connected".into(),
                    "the backup drive isn\u{2019}t connected",
                ),
                Check::new(CheckResult::Ok, "Tailscale is connected")
                    .code("https://box.example-tailnet.ts.net"),
            ],
            command: Some(("Run this:".into(), "sudo tailscale serve --bg".into())),
            action: Some(("Open Backups".into(), BACKUPS_URL.into())),
        };
        let out = topic_facts(&[topic]).join("\n");
        assert_eq!(
            out,
            "The backup drive isn\u{2019}t found: problem\n  \
             problem: the backup drive isn\u{2019}t connected\n  ok: Tailscale is connected"
        );
    }

    #[test]
    fn fact_words_keep_only_plain_text() {
        assert_eq!(fact_word("claude-session", "a provider"), "claude-session");
        for bad in ["Alex", "my provider", "x@y", ""] {
            assert_eq!(fact_word(bad, "a provider"), "a provider", "{bad}");
        }
        assert_eq!(
            fact_text("0.0.2-edge.3 is running", "x"),
            "0.0.2-edge.3 is running"
        );
        for bad in ["Rolled back on nas.lan/x", "mail a@b.example", "\u{1b}[1m"] {
            assert_eq!(fact_text(bad, "x"), "x", "{bad}");
        }
    }

    #[tokio::test]
    async fn check_again_waits_for_a_fresh_network_file() {
        let dir = std::env::temp_dir().join(format!("melissa-help-net-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("network.json");
        // No file yet: it lands after a moment, and the wait ends then.
        let before = modified(&file);
        let writer = {
            let file = file.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(200)).await;
                std::fs::write(&file, "{}").unwrap();
            })
        };
        let started = std::time::Instant::now();
        assert!(wait_for_network(&file, before, Duration::from_secs(3)).await);
        assert!(started.elapsed() < Duration::from_secs(2));
        writer.await.unwrap();
        // The helper doesn't answer: the wait gives up after `max`.
        let before = modified(&file);
        let started = std::time::Instant::now();
        assert!(!wait_for_network(&file, before, Duration::from_millis(300)).await);
        assert!(started.elapsed() >= Duration::from_millis(300));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
