//! Components of Settings → Backups and first-run setup's Start step (owner design "Draft —
//! Backups", 2026-11-28; approved new pieces only): the radio list (COMPONENT-SPEC 2.3, rich
//! rows with a native radio: drives, Start fresh / Restore), the recovery key in a larger mono
//! block with Copy, a checkbox, and the setup steps inside a Settings section (the existing
//! stepper above a heading). Part of the fixed component library (`components.rs`); a separate
//! file only to keep the diff apart from other work there.

use maud::{html, Markup};

use super::{glyph, status_badge, stepper, Glyph, Mark, Tone};

/// One row of a [`radio_list`].
pub struct RadioRow<'a> {
    pub value: &'a str,
    pub title: &'a str,
    /// A word beside the title ("Connected"), with a dot.
    pub badge: Option<(&'a str, Tone)>,
    /// The second line: facts, or why the row can't be chosen.
    pub sub: &'a str,
    /// A glyph before the text (a drive).
    pub icon: Option<Glyph>,
    pub checked: bool,
    /// Can't be chosen: the row stays visible, its radio disabled and `sub` says why.
    pub disabled: bool,
}

/// One value from a few rich rows (COMPONENT-SPEC 2.3 "radio list"): a `fieldset` with its
/// `legend` (read by screen readers, shown only when `show_legend`), each row a `label` holding
/// a native radio, so the whole row is the hit area and arrow keys move the choice. Rows that
/// can't be chosen stay listed, disabled, with the reason as their second line. Part of the
/// form it sits in (no script).
pub fn radio_list(name: &str, legend: &str, show_legend: bool, rows: &[RadioRow<'_>]) -> Markup {
    html! {
        fieldset.radio-list {
            legend.visually-hidden[!show_legend].radio-legend[show_legend] { (legend) }
            @for r in rows {
                label.radio-row {
                    input type="radio" name=(name) value=(r.value) checked[r.checked]
                        disabled[r.disabled] required;
                    @if let Some(g) = r.icon { span.radio-icon { (glyph(g)) } }
                    span.radio-text {
                        span.radio-title {
                            (r.title)
                            @if let Some((word, tone)) = r.badge {
                                " " (status_badge(word, tone, Mark::Dot))
                            }
                        }
                        @if !r.sub.is_empty() { span.radio-sub { (r.sub) } }
                    }
                }
            }
        }
    }
}

/// A [`key_block`].
pub struct KeyBlock<'a> {
    /// `None`: masked, the page doesn't hold it.
    pub key: Option<&'a str>,
    /// Where Show (htmx, the block back with the key) and Copy (`Accept: text/plain`) fetch
    /// it: a POST that asks for the password again (the setup password card's reveal).
    pub reveal: &'a str,
}

/// A recovery key, shown once: a larger monospaced block. Masked until Show; Copy takes the
/// key from the server straight into the clipboard (`.copy-secret`, like the setup password),
/// or from the block once shown (`.copy-code`); both only where the clipboard works. The key
/// wraps between its groups on a phone.
pub fn key_block(k: &KeyBlock<'_>) -> Markup {
    let look = super::Btn::secondary().sm();
    html! {
        div.md-code.command.key-block {
            @match k.key {
                Some(key) => {
                    pre tabindex="0" aria-label="Recovery key" { code { (key) } }
                    button.copy-code.(look) type="button" aria-label="Copy recovery key" { "Copy" }
                }
                None => {
                    pre aria-label="Recovery key, hidden" { code { "••••-••••-••••-••••-••••-••••-••••-••••-••••" } }
                    div.key-actions {
                        button.(super::Btn::ghost().sm()) type="button" hx-post=(k.reveal)
                            hx-target="closest .key-block" hx-swap="outerHTML"
                            hx-disabled-elt="this" { "Show key" }
                        button.copy-secret.(look) type="button" data-copy-url=(k.reveal)
                            aria-label="Copy recovery key" { "Copy" }
                    }
                }
            }
        }
    }
}

/// A button that posts a plain form (no htmx): the answer replaces the page or is a download
/// (the recovery key file, "Start fresh instead"). `fields`: hidden name/value pairs.
pub fn post_button(action: &str, look: super::Btn, label: &str) -> Markup {
    post_button_with(action, look, label, &[])
}

pub fn post_button_with(
    action: &str,
    look: super::Btn,
    label: &str,
    fields: &[(&str, &str)],
) -> Markup {
    html! {
        form.inline method="post" action=(action) {
            (super::csrf_field())
            @for (name, value) in fields { input type="hidden" name=(name) value=(value); }
            button.(look) type="submit" { (label) }
        }
    }
}

/// Fields shown but not usable yet (a step that waits for something), with the reason above
/// them: a disabled `fieldset` disables every control inside it, without a frame of its own.
pub fn disabled_fieldset(reason: &str, content: Markup) -> Markup {
    html! {
        (super::notice(reason, Tone::Attention))
        fieldset.plain-fieldset disabled { (content) }
    }
}

/// Marks a page the browser must load again when it brings it back from its back/forward
/// cache (Backups: the state changes, a revealed key must not come back). melissa.js reads it.
pub fn reload_on_back() -> Markup {
    html! { span hidden data-reload-on-back {} }
}

/// A checkbox with its label (`label.check`, the whole label is the hit area). `required`: the
/// form can't be sent until it is ticked (the browser says so; the server checks again).
pub fn check_box(name: &str, label: &str, required: bool) -> Markup {
    html! {
        label.check {
            input type="checkbox" name=(name) value="on" required[required];
            span { (label) }
        }
    }
}

/// Setup steps inside a Settings section (Backups' Drive, Encryption, Schedule): the existing
/// stepper, the step's heading, one optional line under it and the step's content.
pub fn section_steps(
    steps: &[&str],
    current: usize,
    heading: &str,
    lead: Option<&str>,
    content: Markup,
) -> Markup {
    html! {
        div.section-steps {
            (stepper(steps, current))
            h2.setting-heading { (heading) }
            @if let Some(l) = lead { p.setting-lead { (l) } }
            (content)
        }
    }
}
