//! Settings → Help (owner, 2026-11-28; Penpot "Draft — Troubleshooting"): the topic rows with
//! their checks list, and the diagnostics preview. A topic row is a setting row with a status
//! mark in front (like Needs attention's rows), a badge and one action; a topic with a problem
//! (or the one a link asked for) lists what Melissa checked below it, with a host command and
//! Copy where only the host can fix it. Fine topics stay one line. The diagnostics card shows
//! the exact text before it can be copied ("Show what's copied").

use maud::{html, Markup};

use super::{
    badge, command_block, disclosure, log_view,
    panel::{glyph, setting_card, Glyph},
    status_badge, Btn, LogLine, Mark, Tone,
};

/// How a topic stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TopicState {
    /// The checks run now.
    Checking,
    Fine,
    /// Something to look at, not broken ("Check this", honey).
    Check,
    /// Broken (red).
    Problem,
    /// Melissa couldn't tell.
    Unknown,
    /// Not on this install (no backup drive set up).
    NotSetUp,
}

impl TopicState {
    fn key(self) -> &'static str {
        match self {
            Self::Checking => "checking",
            Self::Fine => "fine",
            Self::Check => "warn",
            Self::Problem => "broken",
            Self::Unknown => "unknown",
            Self::NotSetUp => "off",
        }
    }

    fn badge(self) -> Markup {
        match self {
            Self::Checking => badge("Checking", Tone::Neutral),
            Self::Fine => status_badge("Fine", Tone::Ok, Mark::Dot),
            Self::Check => status_badge("Check this", Tone::Attention, Mark::Dot),
            Self::Problem => status_badge("Problem", Tone::Caution, Mark::Dot),
            Self::Unknown => badge("Couldn\u{2019}t tell", Tone::Neutral),
            Self::NotSetUp => badge("Not set up", Tone::Neutral),
        }
    }

    fn mark(self) -> Markup {
        match self {
            Self::Checking => glyph(Glyph::Refresh),
            Self::Fine => glyph(Glyph::Check),
            Self::Check | Self::Problem => glyph(Glyph::Warn),
            Self::Unknown | Self::NotSetUp => glyph(Glyph::Info),
        }
    }
}

/// One check's result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckResult {
    Ok,
    Fail,
    /// Couldn't tell.
    Unknown,
    /// A fact, neither good nor bad ("Open to this device only").
    Info,
}

/// One line of a topic's checks list.
pub struct HelpCheck<'a> {
    pub result: CheckResult,
    pub text: &'a str,
    /// What it means, in one sentence.
    pub detail: Option<&'a str>,
    /// An address or a name, shown monospaced.
    pub code: Option<&'a str>,
}

/// One Help topic.
pub struct HelpTopic<'a> {
    /// Its anchor: `help-<id>` (Needs attention links to `?topic=<id>#help-<id>`).
    pub id: &'a str,
    /// The problem as people say it ("Can't open Melissa from another device").
    pub title: &'a str,
    /// What Melissa found, one or two short sentences.
    pub summary: &'a str,
    pub state: TopicState,
    /// Shown below the row while `open` (owners only; members get none).
    pub checks: &'a [HelpCheck<'a>],
    /// A command for the host with Copy, and the line before it.
    pub command: Option<(&'a str, &'a str)>,
    /// The one action: label and where it leads. Disabled while checking.
    pub action: Option<(&'a str, &'a str)>,
    /// List the checks (a problem, or the topic a link asked for).
    pub open: bool,
}

/// The topics, as one card.
pub fn help_topics(topics: &[HelpTopic<'_>]) -> Markup {
    setting_card(None, html! { @for t in topics { (help_topic(t)) } })
}

fn result_words(r: CheckResult) -> (&'static str, Markup) {
    match r {
        CheckResult::Ok => ("Fine: ", glyph(Glyph::Check)),
        CheckResult::Fail => ("Problem: ", glyph(Glyph::Close)),
        CheckResult::Unknown => ("Couldn\u{2019}t tell: ", glyph(Glyph::Help)),
        CheckResult::Info => ("", glyph(Glyph::Info)),
    }
}

/// One topic row, and its checks list when open.
pub fn help_topic(t: &HelpTopic<'_>) -> Markup {
    let checking = t.state == TopicState::Checking;
    let show = t.open && !checking && (!t.checks.is_empty() || t.command.is_some());
    html! {
        div.setting-row.help-topic data-setting data-status=(t.state.key()) id={ "help-" (t.id) } {
            span.help-mark aria-hidden="true" { (t.state.mark()) }
            div.setting-text {
                h3.setting-title { (t.title) }
                p.setting-desc { (t.summary) }
            }
            div.setting-control {
                (t.state.badge())
                @if let Some((label, href)) = t.action {
                    @if checking {
                        button.(Btn::secondary().sm()) type="button" disabled aria-disabled="true" { (label) }
                    } @else {
                        a.(Btn::secondary().sm()) href=(href) { (label) }
                    }
                }
            }
            @if show {
                div.setting-extra.help-extra {
                    @if !t.checks.is_empty() {
                        ul.help-checks aria-label={ "What Melissa checked: " (t.title) } {
                            @for c in t.checks {
                                @let (said, mark) = result_words(c.result);
                                li data-result=(match c.result {
                                    CheckResult::Ok => "ok",
                                    CheckResult::Fail => "fail",
                                    CheckResult::Unknown => "unknown",
                                    CheckResult::Info => "info",
                                }) {
                                    span.help-check-mark aria-hidden="true" { (mark) }
                                    span.help-check-text {
                                        span.visually-hidden { (said) }
                                        span { (c.text) }
                                        @if let Some(code) = c.code { code { (code) } }
                                        @if let Some(d) = c.detail { span.setting-desc { (d) } }
                                    }
                                }
                            }
                        }
                    }
                    @if let Some((lead, cmd)) = t.command {
                        p.help-command-lead { (lead) }
                        (command_block(cmd))
                    }
                }
            }
        }
    }
}

/// DOM id of the diagnostics text (Copy takes the text from there).
pub const DIAGNOSTICS_TEXT_ID: &str = "help-diagnostics-text";

/// The diagnostics card: what it is, Copy diagnostics, what goes in and what stays out, and
/// the exact text behind "Show what's copied". `lines`: the text, already redacted.
pub fn help_diagnostics(lines: &[String], included: &str, left_out: &str) -> Markup {
    setting_card(
        None,
        html! {
            div.setting-row.help-diagnostics data-setting {
                div.setting-text {
                    h3.setting-title { "Copy diagnostics" }
                    p.setting-desc { "A text summary to paste when you ask someone for help." }
                }
                div.setting-control {
                    span.copied-flag role="status" {
                        span hidden { (status_badge("Copied", Tone::Ok, Mark::Dot)) }
                    }
                    button.copy-text.(Btn::secondary().sm()) type="button"
                        data-copy-from=(DIAGNOSTICS_TEXT_ID) { "Copy diagnostics" }
                }
                div.setting-extra {
                    p.setting-desc { (included) }
                    p.setting-desc { (left_out) }
                    p.setting-desc.copy-manual { "To copy it here, select the text below." }
                    (disclosure("Show what\u{2019}s copied", false, html! {
                        div id=(DIAGNOSTICS_TEXT_ID) {
                            (log_view(lines.iter().map(|l| LogLine { text: l, is_error: false })))
                        }
                    }))
                }
            }
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn topic<'a>(state: TopicState, checks: &'a [HelpCheck<'a>], open: bool) -> HelpTopic<'a> {
        HelpTopic {
            id: "remote",
            title: "Can\u{2019}t open Melissa from another device",
            summary: "Tailscale works.",
            state,
            checks,
            command: Some((
                "To open it, run this on the host:",
                "sudo firewall-cmd --reload",
            )),
            action: Some(("Open Tailscale", "/settings/tailscale")),
            open,
        }
    }

    #[test]
    fn a_problem_lists_its_checks_and_the_command() {
        let checks = [
            HelpCheck {
                result: CheckResult::Ok,
                text: "Melissa answers on this device",
                detail: None,
                code: None,
            },
            HelpCheck {
                result: CheckResult::Fail,
                text: "The host\u{2019}s firewall drops Melissa\u{2019}s ports",
                detail: Some("Other devices can\u{2019}t reach Melissa."),
                code: Some("<b>"),
            },
        ];
        let html = help_topic(&topic(TopicState::Problem, &checks, true)).into_string();
        assert!(html.contains("id=\"help-remote\"") && html.contains("data-status=\"broken\""));
        assert!(html.contains("Problem: ") && html.contains("help-checks"));
        assert!(html.contains("sudo firewall-cmd --reload") && html.contains("copy-code"));
        assert!(html.contains("href=\"/settings/tailscale\""));
        assert!(
            html.contains("&lt;b&gt;") && !html.contains("<b>"),
            "escaped"
        );
        // Closed: one line, no checks, no command.
        let closed = help_topic(&topic(TopicState::Fine, &checks, false)).into_string();
        assert!(!closed.contains("help-checks") && !closed.contains("firewall-cmd"));
    }

    #[test]
    fn checking_disables_the_action_and_hides_the_checks() {
        let html = help_topic(&topic(TopicState::Checking, &[], true)).into_string();
        assert!(html.contains("Checking") && html.contains("disabled"));
        assert!(!html.contains("href=\"/settings/tailscale\"") && !html.contains("firewall-cmd"));
    }

    #[test]
    fn the_diagnostics_show_what_is_copied() {
        let lines = vec!["Melissa 26.11.3".to_string(), "<script>".to_string()];
        let html = help_diagnostics(&lines, "Included: versions.", "Left out: keys.").into_string();
        assert!(html.contains("data-copy-from=\"help-diagnostics-text\""));
        assert!(html.contains("Show what\u{2019}s copied") && html.contains("Melissa 26.11.3"));
        assert!(html.contains("&lt;script&gt;") && !html.contains("<script>"));
    }
}
