//! Needs attention (owner, 2026-11-28; Penpot "Draft — Needs attention & alerts"): the
//! section bar's status item (a dot and a count, grey when all is fine, honey for a warning,
//! red for something broken) and the `/attention` page's rows. The rows are setting rows with
//! a tone mark in front; the empty state, buttons and cards are the existing ones.

use maud::{html, Markup};

use super::{
    agent::{avatar, Avatar},
    csrf_field, disclosure, empty_state, page_header,
    panel::{glyph, setting_card, Glyph},
    Btn,
};

/// Where the status item leads.
pub const ATTENTION_URL: &str = "/attention";
/// DOM id of the status item (live updates replace it).
pub const STATUS_TAB_ID: &str = "tab-status";

/// How bad the worst open item is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub enum StatusLevel {
    /// Nothing needs the owner.
    #[default]
    Fine,
    /// Will break or needs a hand (honey).
    Warn,
    /// Broken now (red).
    Broken,
}

impl StatusLevel {
    fn key(self) -> &'static str {
        match self {
            Self::Fine => "fine",
            Self::Warn => "warn",
            Self::Broken => "broken",
        }
    }
}

/// What the status item shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StatusHint {
    pub level: StatusLevel,
    /// Open items in all.
    pub count: usize,
}

/// The section bar's status item: a dot (and the count when something is open), the word
/// "Status" under it on the phone's tab bar. `current`: the Needs attention page is open.
/// `oob`: as a live update. Without script it is a plain link with the count in its text.
pub fn status_tab(s: &StatusHint, current: bool, oob: bool) -> Markup {
    let words = match s.count {
        0 => "Nothing needs you".to_string(),
        1 => "Needs attention: 1 problem".to_string(),
        n => format!("Needs attention: {n} problems"),
    };
    html! {
        a.tab.tab-status id=(STATUS_TAB_ID) href=(ATTENTION_URL) title=(words)
            data-status=(s.level.key()) aria-current=[current.then_some("page")]
            hx-swap-oob=[oob.then_some("true")] {
            span.tab-icon.status-mark {
                span.dot aria-hidden="true" {}
                @if s.count > 0 { span.status-count aria-hidden="true" { (s.count) } }
            }
            span.tab-label { "Status" }
            span.visually-hidden { ": " (words) }
        }
    }
}

/// One open problem on the Needs attention page.
pub struct AttentionRow<'a> {
    /// Red (broken) or honey (warning).
    pub level: StatusLevel,
    pub title: &'a str,
    /// One plain sentence (or two).
    pub body: &'a str,
    /// The one action: (label, where it leads, filled). One filled button per view.
    pub action: Option<(&'a str, &'a str, bool)>,
    /// Where Dismiss posts, for things that already happened (a failed backup or update).
    pub dismiss: Option<&'a str>,
}

/// One approval waiting, as a row that opens the chat with its card.
pub struct WaitingRow<'a> {
    pub avatar: Avatar<'a>,
    pub title: &'a str,
    /// "Asked 10 min ago in Research's chat".
    pub sub: &'a str,
    pub href: &'a str,
    /// A member's request (its confirmation id): Allow and Decline right here, and no way
    /// into the member's chat (`href` is unused).
    pub request: Option<u64>,
    /// A member's request to run an agent's own tool: what the call really runs (monospace),
    /// Some(None) when the agent gave no input. None: no such line.
    pub input: Option<Option<&'a str>>,
}

/// Something that was open in the last days and is not any more.
pub struct ResolvedRow<'a> {
    pub title: &'a str,
    /// "Fixed today at 10:42", "Dismissed yesterday at 09:12".
    pub when: &'a str,
}

/// Everything the page shows.
pub struct AttentionPage<'a> {
    pub rows: &'a [AttentionRow<'a>],
    pub waiting: &'a [WaitingRow<'a>],
    pub resolved: &'a [ResolvedRow<'a>],
    /// "Last check 2 min ago." (empty before the first check).
    pub checked: &'a str,
}

/// The page's lead line and title.
pub const ATTENTION_TITLE: &str = "Needs attention";

/// The Needs attention page's content: open problems, then approvals waiting, then what was
/// resolved lately (closed). With nothing open: the empty state.
pub fn attention_page(p: &AttentionPage<'_>) -> Markup {
    let nothing = p.rows.is_empty() && p.waiting.is_empty();
    let lead = if nothing {
        "Things Melissa can't fix alone show up here."
    } else {
        "Things Melissa can't fix alone. Each goes away when it's fixed. Melissa checks apps, \
         disk and backups every few minutes."
    };
    html! {
        div.page-pad.attention-page {
            (page_header(ATTENTION_TITLE, Some(lead)))
            @if nothing {
                (empty_state("Nothing needs you", &format!(
                    "Melissa checks apps, disk, backups and sign-ins every few minutes.{}{}",
                    if p.checked.is_empty() { "" } else { " " },
                    p.checked
                )))
            }
            @if !p.rows.is_empty() {
                (setting_card(None, html! {
                    @for r in p.rows { (attention_row(r)) }
                }))
            }
            @if !p.waiting.is_empty() {
                (setting_card(Some("Waiting for your decision"), html! {
                    @for w in p.waiting { (waiting_row(w)) }
                }))
            }
            @if !p.resolved.is_empty() {
                (disclosure(
                    &format!("Resolved in the last 7 days ({})", p.resolved.len()),
                    false,
                    html! {
                        ul.attention-history {
                            @for r in p.resolved {
                                li { span { (r.title) } " " span.quiet { (r.when) } }
                            }
                        }
                    },
                ))
            }
        }
    }
}

fn attention_row(r: &AttentionRow<'_>) -> Markup {
    html! {
        div.setting-row.attention-row data-setting data-status=(r.level.key()) {
            span.attention-mark aria-hidden="true" { (glyph(Glyph::Warn)) }
            div.setting-text {
                p.setting-title {
                    span.visually-hidden { (match r.level { StatusLevel::Broken => "Broken: ", _ => "Warning: " }) }
                    (r.title)
                }
                p.setting-desc { (r.body) }
            }
            div.setting-control {
                @if let Some((label, href, primary)) = r.action {
                    @let look = if primary { Btn::primary() } else { Btn::secondary() };
                    a.(look) href=(href) { (label) }
                }
                @if let Some(action) = r.dismiss {
                    form method="post" action=(action) hx-post=(action) hx-target="closest .attention-row"
                        hx-swap="outerHTML" {
                        (csrf_field())
                        button.(Btn::ghost().icon()) type="submit" title="Dismiss" {
                            (glyph(Glyph::Close))
                            span.visually-hidden { "Dismiss: " (r.title) }
                        }
                    }
                }
            }
        }
    }
}

fn waiting_row(w: &WaitingRow<'_>) -> Markup {
    html! {
        div.setting-row.attention-row data-setting {
            span.attention-mark aria-hidden="true" { (avatar(&w.avatar, "av-sm")) }
            div.setting-text {
                p.setting-title { (w.title) }
                p.setting-desc { (w.sub) }
                @match w.input {
                    Some(Some(text)) => p.setting-desc.approval-input { "Runs: " code { (text) } },
                    Some(None) => p.setting-desc { "The assistant didn't give the exact input." },
                    None => {},
                }
            }
            div.setting-control {
                @if let Some(id) = w.request {
                    // Plain posts: the answer comes back to this page.
                    form method="post" action={ "/ui/confirmations/" (id) "/approve?back=attention" } {
                        (csrf_field())
                        button.(Btn::primary()) type="submit" { "Allow" }
                    }
                    form method="post" action={ "/ui/confirmations/" (id) "/deny?back=attention" } {
                        (csrf_field())
                        button.(Btn::secondary()) type="submit" { "Decline" }
                    }
                } @else {
                    a.(Btn::secondary()) href=(w.href) { "Open chat" }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_status_item_says_its_state_in_words() {
        let fine = status_tab(&StatusHint::default(), false, false).into_string();
        assert!(fine.contains("data-status=\"fine\"") && fine.contains("Nothing needs you"));
        assert!(!fine.contains("status-count"), "{fine}");
        let broken = status_tab(
            &StatusHint {
                level: StatusLevel::Broken,
                count: 3,
            },
            true,
            true,
        )
        .into_string();
        assert!(broken.contains("data-status=\"broken\""), "{broken}");
        assert!(broken.contains("Needs attention: 3 problems"));
        assert!(broken.contains("aria-current=\"page\"") && broken.contains("hx-swap-oob"));
        assert!(broken.contains("href=\"/attention\""));
    }

    #[test]
    fn rows_have_one_action_and_dismiss_only_when_given() {
        let rows = [
            AttentionRow {
                level: StatusLevel::Broken,
                title: "Backup failed",
                body: "Today, 03:12.",
                action: Some(("Open Backups", "/settings/backups", true)),
                dismiss: Some("/ui/attention/backup/dismiss"),
            },
            AttentionRow {
                level: StatusLevel::Warn,
                title: "System disk almost full",
                body: "12 GiB free of 466 GiB.",
                action: Some(("Free space", "/usage", false)),
                dismiss: None,
            },
        ];
        let html = attention_page(&AttentionPage {
            rows: &rows,
            waiting: &[],
            resolved: &[],
            checked: "",
        })
        .into_string();
        assert_eq!(html.matches("Dismiss: ").count(), 1, "{html}");
        assert_eq!(html.matches("btn-primary").count(), 1, "{html}");
        assert!(!html.contains("Nothing needs you"));
        let empty = attention_page(&AttentionPage {
            rows: &[],
            waiting: &[],
            resolved: &[ResolvedRow {
                title: "Backup failed",
                when: "Dismissed today, 09:00",
            }],
            checked: "Last check 2 min ago.",
        })
        .into_string();
        assert!(empty.contains("Nothing needs you") && empty.contains("Last check 2 min ago."));
        assert!(empty.contains("Resolved in the last 7 days (1)"));
    }
}
