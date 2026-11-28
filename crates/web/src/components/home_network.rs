//! Home network HTTPS and app links by name (2026-11-28, owner drafts "Home network HTTPS"
//! and "App links by name"): the Home network card of Settings → Remote access with its QR
//! block, the Tailscale summary card under it, the public certificate page, the Address card
//! of an app's details, the address line (Copy, Open) both use, and the "Set up this device"
//! notice.
//!
//! Part of the fixed component library (`components.rs`). The card is one region
//! (`#home-network`) its switch and forms swap whole. Without script: the switch has its own
//! Save (the [`toggle`] component), Cancel is a link, the forms post and the page comes back;
//! Copy needs the clipboard (hidden without it), "Check it works" is a plain link to the HTTPS
//! address (the browser's own warning means "not yet"), and the notice stays.

use maud::{html, Markup};
use qrcode::{types::Color, EcLevel, QrCode};

use super::{
    actions, badge, facts, glyph, link_button, notice, people::password_checked, setting_card,
    setting_row, setting_row_full, setting_row_with, settings_form, status_badge, toggle, Btn,
    Glyph, Mark, Toggle, Tone,
};

/// The Home network card's region id.
pub const HOME_NETWORK_ID: &str = "home-network";
/// The switch posts here (`enabled=on` or nothing).
pub const HOME_NETWORK_SWITCH: &str = "/ui/settings/remote/home-network";
/// The Turn on form posts here (`password`).
pub const HOME_NETWORK_ON: &str = "/ui/settings/remote/home-network/on";
/// The id of the "Set up this device" notice (melissa.js hides it for good on "I did this").
pub const CERT_NOTICE_ID: &str = "cert-notice";

/// "Make a new certificate" posts here (`password`).
pub const HOME_NETWORK_NEW_CA: &str = "/ui/settings/remote/home-network/new-certificate";

const TITLE: &str = "Open Melissa on your home network";

/// What Melissa's certificate covers, in words (its CA may name only `<name>.local`, the names
/// below it and this device's home network subnet).
pub fn covers(host: &str) -> String {
    format!("{host}, its apps and this device's address on your home network")
}

// --- Small parts ------------------------------------------------------------------------------

/// A QR code as inline SVG (made here, no image request): dark modules on a light square
/// with the standard quiet zone. `label`: what scanning it opens, for screen readers.
pub fn qr_code(data: &str, label: &str) -> Markup {
    // Medium error correction: a phone camera at arm's length on a screen.
    let Ok(code) = QrCode::with_error_correction_level(data.as_bytes(), EcLevel::M) else {
        // Too long for a QR code (never for a URL Melissa makes): the text says the address.
        return html! {};
    };
    let width = code.width();
    let quiet = 4;
    let size = width + 2 * quiet;
    let mut d = String::new();
    for (i, c) in code.to_colors().iter().enumerate() {
        if *c == Color::Dark {
            let (x, y) = (i % width + quiet, i / width + quiet);
            d.push_str(&format!("M{x} {y}h1v1h-1z"));
        }
    }
    html! {
        svg.qr viewBox={ "0 0 " (size) " " (size) } role="img" aria-label=(label)
            shape-rendering="crispEdges" {
            rect.qr-paper width=(size) height=(size) {}
            path.qr-ink d=(d) {}
        }
    }
}

/// An address with Copy (where the clipboard works) and Open (a new tab). `what`: the
/// address's name for screen readers ("Nextcloud on the home network").
pub fn address_line(url: &str, what: &str) -> Markup {
    let link = url.starts_with("https://") || url.starts_with("http://");
    html! {
        div.addr-line {
            code.addr { (url) }
            button.copy-code.(Btn::secondary().sm()) type="button" {
                "Copy" span.visually-hidden { " " (what) }
            }
            @if link {
                a.(Btn::secondary().sm()) href=(url) target="_blank" rel="noreferrer" {
                    "Open" span.visually-hidden { " " (what) " (opens in a new tab)" }
                }
            }
        }
    }
}

/// "This browser hasn't opened Melissa over HTTPS yet": Set up this device (the certificate
/// page) and a button that hides it in this browser (`dismiss`: "I did this", "Not now").
pub fn cert_notice(text: &str, setup: &str, dismiss: &str) -> Markup {
    html! {
        div.notice.tone-info.cert-notice id=(CERT_NOTICE_ID) role="note" {
            p { (text) }
            div.cert-notice-actions {
                a.(Btn::secondary().sm()) href=(setup) { "Set up this device" }
                button.(Btn::ghost().sm()) type="button" data-cert-notice data-script-only {
                    (dismiss)
                }
            }
        }
    }
}

// --- Settings → Remote access -----------------------------------------------------------------

/// The Home network card.
pub enum HomeNetworkCard<'a> {
    /// Not on this install (no root helper or no usable name).
    Unavailable,
    /// Off. `failed`: the last try didn't work (its notice is above).
    Off {
        failed: bool,
    },
    /// The switch was turned on: what happens, and the password.
    Form {
        address: &'a str,
        /// "melissa-box.local, its apps and 192.0.2.10".
        covers: &'a str,
        port: u16,
        password_error: Option<&'a str>,
        /// Where Cancel leads (the page without the form).
        cancel: &'a str,
    },
    On(HomeNetworkOn<'a>),
    /// "Make a new certificate": what it means, and the password.
    NewCertificate {
        /// `<name>.local`.
        host: &'a str,
        /// The device's new LAN address, if known.
        moved_to: Option<&'a str>,
        password_error: Option<&'a str>,
        cancel: &'a str,
    },
}

/// The card while on.
pub struct HomeNetworkOn<'a> {
    pub address: &'a str,
    /// The address by LAN address, for devices that can't look up `.local` names.
    pub fallback: Option<&'a str>,
    /// What the QR code opens (the certificate page, by LAN address when known).
    pub qr: &'a str,
    /// The certificate page by name, for laptops.
    pub cert_page: &'a str,
    /// The certificate page on this origin ("Show the steps here").
    pub steps: &'a str,
    /// The CA certificate's download.
    pub download: &'a str,
    pub fingerprint: Option<&'a str>,
    /// `<name>.local`.
    pub host: &'a str,
    /// Why it isn't serving (shown above the rows).
    pub problem: Option<&'a str>,
    /// The device's LAN address when the certificate can't name it (it moved to another
    /// network), and where "Make a new certificate" leads.
    pub moved: Option<(&'a str, &'a str)>,
}

fn switch(on: bool, locked: Option<&str>) -> Markup {
    toggle(&Toggle {
        action: HOME_NETWORK_SWITCH,
        target: HOME_NETWORK_ID,
        label: TITLE,
        on,
        locked,
    })
}

/// The card in its region, after an optional message about the last action.
pub fn home_network_card(c: &HomeNetworkCard<'_>, flash: Option<(&str, Tone)>) -> Markup {
    let body = match c {
        HomeNetworkCard::Unavailable => setting_card(
            None,
            setting_row(TITLE, Some("Not available on this install."), html! {}),
        ),
        HomeNetworkCard::Off { failed } => setting_card(
            None,
            setting_row(
                TITLE,
                Some(if *failed {
                    "Off."
                } else {
                    "Off. Phones and laptops at home open Melissa over HTTPS after they install \
                     Melissa's certificate once. No internet needed."
                }),
                switch(false, None),
            ),
        ),
        HomeNetworkCard::Form {
            address,
            covers,
            port,
            password_error,
            cancel,
        } => setting_card(
            None,
            setting_row_full(
                Some(TITLE),
                html! {
                    p.setting-desc {
                        "Phones and laptops at home open Melissa over HTTPS after they install \
                         Melissa's certificate once."
                    }
                    (facts(&[
                        ("Address", html! { code { (address) } }),
                        ("Certificate", html! {
                            "Melissa makes her own. It only works for " (covers) "."
                        }),
                        ("Port", html! {
                            (port) " on this device, open to the home network only while this is on."
                        }),
                    ]))
                    (settings_form(
                        HOME_NETWORK_ON,
                        HOME_NETWORK_ID,
                        "Turn on",
                        Some(cancel),
                        password_checked(
                            "password",
                            "Your password",
                            Some("Asked again because this opens Melissa to the home network."),
                            *password_error,
                        ),
                    ))
                },
            ),
        ),
        HomeNetworkCard::On(on) => html! {
            @if let Some(p) = on.problem { (notice(p, Tone::Caution)) }
            (setting_card(None, html! {
                @if let Some((ip, href)) = on.moved {
                    (setting_row_with(
                        html! { "This device moved to another network" },
                        Some(html! {
                            "It is now at " (ip) ", which Melissa's certificate doesn't cover. \
                             Devices still open " (on.host) " by name. A new certificate covers "
                            (ip) ", but every phone and laptop installs it again."
                        }),
                        link_button(Btn::secondary(), href, "Make a new certificate"),
                        None,
                    ))
                }
                (setting_row_with(
                    html! { (TITLE) },
                    Some(html! { "On. Devices with Melissa's certificate open it at:" }),
                    switch(true, None),
                    Some(html! {
                        (address_line(on.address, "Melissa's home network address"))
                        @if let Some(f) = on.fallback {
                            p.quiet.small {
                                "Where a device can't find " (on.host) ", use " code { (f) } "."
                            }
                        }
                    }),
                ))
                (setting_row_with(
                    html! { "Set up a phone or laptop" },
                    Some(html! { "Once per device. About a minute." }),
                    html! {},
                    Some(html! {
                        div.qr-block {
                            (qr_code(on.qr, "QR code: the page with Melissa's certificate"))
                            div.qr-text {
                                p {
                                    "Scan this with the phone's camera. It opens a page with \
                                     Melissa's certificate and the steps for that phone."
                                }
                                p { "On a laptop, open " code { (on.cert_page) } }
                                p { a href=(on.steps) { "Show the steps here" } }
                            }
                        }
                    }),
                ))
                (setting_row_with(
                    html! { "Melissa's certificate" },
                    Some(html! { "Only works for " (covers(on.host)) "." }),
                    link_button(Btn::secondary(), on.download, "Download"),
                    on.fingerprint.map(|f| html! {
                        p.quiet.small { "Fingerprint (SHA-256), shown on both screens so you can compare:" }
                        code.fingerprint { (f) }
                    }),
                ))
            }))
        },
        HomeNetworkCard::NewCertificate {
            host,
            moved_to,
            password_error,
            cancel,
        } => setting_card(
            None,
            setting_row_full(
                Some("Make a new certificate"),
                html! {
                    p.setting-desc {
                        "Melissa makes a new certificate for " (host) ", its apps and "
                        @match moved_to {
                            Some(ip) => { (ip) }
                            None => { "this device's address" }
                        }
                        ". The old one stops working: every phone and laptop installs the new \
                         one, the same way as the first time."
                    }
                    (settings_form(
                        HOME_NETWORK_NEW_CA,
                        HOME_NETWORK_ID,
                        "Make a new certificate",
                        Some(cancel),
                        password_checked(
                            "password",
                            "Your password",
                            Some("Asked again because every device must trust the new certificate."),
                            *password_error,
                        ),
                    ))
                },
            ),
        ),
    };
    html! {
        div #(HOME_NETWORK_ID) {
            @if let Some((text, tone)) = flash { (notice(text, tone)) }
            (body)
        }
    }
}

/// The Tailscale card under it: the state in one line and a way to its page.
pub fn tailscale_summary(sentence: &str, connected: bool, href: &str) -> Markup {
    setting_card(
        None,
        setting_row_with(
            html! { "Tailscale" },
            Some(html! { (sentence) }),
            actions(html! {
                @if connected { (status_badge("Connected", Tone::Ok, Mark::Dot)) }
                (link_button(Btn::secondary(), href, "Open Tailscale settings"))
            }),
            None,
        ),
    )
}

// --- The certificate page ---------------------------------------------------------------------

/// One device choice.
pub struct DeviceChoice<'a> {
    pub label: &'a str,
    pub href: &'a str,
    pub current: bool,
}

/// "Check it works": the image on the HTTPS address the script loads, and where the link
/// leads without script (and "Open Melissa" after).
pub struct CertCheck<'a> {
    pub image: &'a str,
    pub open: &'a str,
}

/// The public certificate page (no sign-in, no data).
pub struct CertPage<'a> {
    /// `melissa-box`.
    pub name: &'a str,
    /// `<name>.local`.
    pub host: &'a str,
    /// "computer" or "phone".
    pub kind: &'a str,
    /// The chosen device's name ("Windows").
    pub device: &'a str,
    pub devices: &'a [DeviceChoice<'a>],
    pub steps: &'a [String],
    /// Known exceptions for this device (other browsers).
    pub note: &'a str,
    pub fingerprint: Option<&'a str>,
    pub download: &'a str,
    pub check: CertCheck<'a>,
}

pub fn cert_page_body(p: &CertPage<'_>) -> Markup {
    html! {
        article.cert-page {
            p.cert-who { "Melissa · " (p.name) }
            h1 { "Open Melissa securely on this " (p.kind) }
            p {
                "Install Melissa's certificate once. It only works for " (covers(p.host)) "."
            }
            nav.cert-devices aria-label="Device" {
                ul.segmented {
                    @for d in p.devices {
                        li {
                            a.seg href=(d.href) aria-current=[d.current.then_some("true")] { (d.label) }
                        }
                    }
                }
            }
            h2.visually-hidden { "Steps for " (p.device) }
            ol.cert-steps {
                @for (n, s) in p.steps.iter().enumerate() {
                    li { span.cert-step-n aria-hidden="true" { (n + 1) } span { (s) } }
                }
            }
            @if !p.note.is_empty() { p.quiet.small { (p.note) } }
            @if let Some(f) = p.fingerprint {
                p.quiet.small { "Fingerprint (SHA-256). It should match the one on Melissa's settings page:" }
                code.fingerprint { (f) }
            }
            div.action-row {
                a.(Btn::primary()) href=(p.download) download { "Download the certificate" }
                a.(Btn::secondary()) href=(p.check.open) data-cert-check=(p.check.image) {
                    "Check it works"
                }
            }
            div.cert-result #cert-not-yet hidden role="status" {
                p.notice.tone-caution {
                    (glyph(Glyph::Warn))
                    "Not yet. This browser doesn't trust Melissa's certificate. Check step 2, \
                     then close and open the browser again."
                }
            }
            div.cert-result #cert-works hidden role="status" {
                p.notice.tone-ok {
                    (glyph(Glyph::Check))
                    "It works. This " (p.kind) " trusts Melissa's certificate."
                }
                div.action-row {
                    a.(Btn::primary()) href=(p.check.open) { "Open Melissa" }
                }
                p.quiet.small { "Address: " (p.check.open) ". Bookmark it." }
            }
        }
    }
}

// --- An app's Address card --------------------------------------------------------------------

/// One network's row in the Address card.
pub struct AddressRow<'a> {
    /// "Home network", "Tailnet", "This device".
    pub network: &'a str,
    /// The address (None: this network can't open apps now).
    pub url: Option<&'a str>,
    /// Why it's off ("Apps open to your tailnet only."), or a note under the address.
    pub note: Option<&'a str>,
    /// Under the row: the "Set up this device" notice.
    pub notice: Option<Markup>,
    /// Off because of "Apps open to": a Change link (for the owner).
    pub by_access: bool,
}

/// The Address card of an app's details: where it opens on each network.
pub struct AddressCard<'a> {
    pub app: &'a str,
    /// "Home network".
    pub open_to: &'a str,
    /// Settings → Apps (the owner only).
    pub change: Option<&'a str>,
    pub rows: &'a [AddressRow<'a>],
}

pub fn address_card(c: &AddressCard<'_>) -> Markup {
    html! {
        section.app-card aria-labelledby="app-address-h" {
            h3 #app-address-h { "Address" }
            p.quiet.small {
                "Apps open to: " (c.open_to) "."
                @if let Some(href) = c.change {
                    " Change it in " a href=(href) { "Settings → Apps" } "."
                }
            }
            ul.addr-rows {
                @for r in c.rows {
                    li.addr-row {
                        span.addr-net { (r.network) }
                        @match r.url {
                            Some(url) => {
                                (address_line(url, &format!("{} on {}", c.app, r.network.to_lowercase())))
                                @if let Some(n) = r.note { p.quiet.small { (n) } }
                            }
                            None => {
                                div.addr-off {
                                    (badge("Off", Tone::Neutral))
                                    @if let Some(n) = r.note { span.quiet.small { (n) } }
                                    @if let Some(href) = c.change.filter(|_| r.by_access) {
                                        a href=(href) { "Change" span.visually-hidden { " who may open apps" } }
                                    }
                                }
                            }
                        }
                        @if let Some(n) = &r.notice { (n) }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qr_code_is_an_svg_of_dark_squares() {
        let svg = qr_code("http://192.0.2.10:7380/certificate", "QR").into_string();
        assert!(svg.starts_with("<svg class=\"qr\" viewBox=\"0 0 "), "{svg}");
        assert!(
            svg.contains("M4 4h1v1h-1z"),
            "the finder pattern's corner: {svg}"
        );
        assert!(!svg.contains("style"), "no inline styles under the CSP");
    }

    #[test]
    fn address_line_only_links_web_addresses() {
        let l = address_line("https://nextcloud.melissa-box.local:7383", "Nextcloud").into_string();
        assert!(l.contains("href=\"https://nextcloud.melissa-box.local:7383\""));
        let l = address_line("javascript:alert(1)", "x").into_string();
        assert!(!l.contains("href="), "{l}");
    }
}
