//! Settings → Remote access (2026-11-28, owner draft "Home network HTTPS"; was Settings →
//! Tailscale): the Home network card, then a Tailscale card leading to its page (unchanged,
//! one level down).
//!
//! "Open Melissa on your home network" (`melissa_settings::home_network`): the switch turned on
//! opens a form in place (`GET /settings/remote?home=on` without script) with the address,
//! what the certificate covers, the port and the password again; `POST
//! /ui/settings/remote/home-network/on` (`password`; strict same-origin, checked there)
//! turns it on. `POST /ui/settings/remote/home-network` (the switch, `enabled=on` or nothing)
//! opens that form, or turns it off at once (no confirmation: it only narrows who can reach
//! Melissa). Both audited `settings.home_network`, actor the person.
//!
//! While on: the address (Copy, Open) and the fallback by LAN address, "Set up a phone or
//! laptop" with a QR code of the certificate page (by LAN address: no name lookup needed on
//! the phone) and its address for laptops, and "Melissa's certificate" with Download and the
//! fingerprint. When the device moved to a network its certificate doesn't cover: a row
//! saying so with "Make a new certificate" (`GET /settings/remote?home=new-certificate`, a
//! form with the password, `POST /ui/settings/remote/home-network/new-certificate`; audited).

use axum::{
    extract::{Extension, Form, Query, State},
    http::{HeaderMap, StatusCode},
    response::Response,
};
use melissa_auth::AuthError;
use melissa_settings::{
    home_network::{HomeNetworkControl, HomeNetworkError, CERT_PAGE},
    tailscale::State as TsState,
};
use serde::Deserialize;

use super::pages::{self, Flash, REMOTE_URL};
use crate::{
    auth::{
        pages::{blocking, say, src, Source},
        session_cookie, Viewer,
    },
    components::{HomeNetworkCard, HomeNetworkOn, Tone},
    is_htmx,
    setup_password::{from_this_page, no_store},
    ui::Ui,
};

/// What the card shows, owned (the component borrows from it).
enum Card {
    Unavailable,
    Off {
        failed: bool,
    },
    Form {
        address: String,
        covers: String,
        port: u16,
        password_error: Option<String>,
    },
    On {
        view: melissa_settings::home_network::View,
        host: String,
    },
    NewCertificate {
        host: String,
        moved_to: Option<String>,
        password_error: Option<String>,
    },
}

/// Where the On card's "Make a new certificate" leads (the form, also without script).
const NEW_CA_FORM: &str = "/settings/remote?home=new-certificate";

impl Card {
    fn of(home: Option<&HomeNetworkControl>, failed: bool) -> Self {
        let Some(home) = home else {
            return Self::Unavailable;
        };
        let view = home.view();
        if view.on {
            Self::On {
                view,
                host: home.host(),
            }
        } else {
            Self::Off { failed }
        }
    }

    fn form(home: &HomeNetworkControl, password_error: Option<String>) -> Self {
        let host = home.host();
        let covers = crate::components::covers(&host);
        Self::Form {
            address: home.https_url(&host),
            covers,
            port: home.https_port(),
            password_error,
        }
    }

    fn new_certificate(home: &HomeNetworkControl, password_error: Option<String>) -> Self {
        Self::NewCertificate {
            host: home.host(),
            moved_to: home.view().moved_to.map(|ip| ip.to_string()),
            password_error,
        }
    }

    fn render<T>(&self, show: impl FnOnce(&HomeNetworkCard<'_>) -> T) -> T {
        match self {
            Self::Unavailable => show(&HomeNetworkCard::Unavailable),
            Self::Off { failed } => show(&HomeNetworkCard::Off { failed: *failed }),
            Self::Form {
                address,
                covers,
                port,
                password_error,
            } => show(&HomeNetworkCard::Form {
                address,
                covers,
                port: *port,
                password_error: password_error.as_deref(),
                cancel: REMOTE_URL,
            }),
            Self::NewCertificate {
                host,
                moved_to,
                password_error,
            } => show(&HomeNetworkCard::NewCertificate {
                host,
                moved_to: moved_to.as_deref(),
                password_error: password_error.as_deref(),
                cancel: REMOTE_URL,
            }),
            Self::On { view, host } => {
                let moved = view.moved_to.map(|ip| ip.to_string());
                show(&HomeNetworkCard::On(HomeNetworkOn {
                    address: &view.address,
                    fallback: view.fallback.as_deref(),
                    qr: view.cert_page_ip.as_deref().unwrap_or(&view.cert_page),
                    cert_page: &view.cert_page,
                    steps: CERT_PAGE,
                    download: crate::home_network::CA_URL,
                    fingerprint: view.fingerprint.as_deref(),
                    host,
                    problem: view.problem.as_deref(),
                    moved: moved.as_deref().map(|ip| (ip, NEW_CA_FORM)),
                }))
            }
        }
    }
}

/// The Tailscale card's line and whether it is connected.
async fn tailscale_line(ui: &Ui) -> (String, bool) {
    match ui.settings.tailscale() {
        Some(c) => match c.cached_state().await {
            TsState::Connected(n) => (format!("Connected as {}.", n.name), true),
            s => (s.sentence(), false),
        },
        None => (TsState::NotManaged.sentence(), false),
    }
}

async fn answer(ui: &Ui, headers: &HeaderMap, card: Card, flash: Option<Flash>) -> Response {
    let body = if is_htmx(headers) {
        card.render(|c| pages::remote_home_region(c, flash.as_ref()))
    } else {
        let (line, connected) = tailscale_line(ui).await;
        ui.framed(|f| {
            card.render(|c| pages::remote_page(f, c, flash.as_ref(), Some((&line, connected))))
        })
        .await
    };
    no_store(StatusCode::OK, body)
}

#[derive(Deserialize, Default)]
pub(super) struct PageQuery {
    #[serde(default)]
    home: Option<String>,
}

pub(super) async fn page(
    State(ui): State<Ui>,
    headers: HeaderMap,
    Query(q): Query<PageQuery>,
) -> Response {
    let home = ui.settings.home_network();
    let card = match (home, q.home.as_deref()) {
        (Some(h), Some("on")) if !h.setting() => Card::form(h, None),
        (Some(h), Some("new-certificate")) if h.setting() => Card::new_certificate(h, None),
        _ => Card::of(home, false),
    };
    // Not the region alone: a plain page (or the panel swap).
    let mut headers = headers;
    headers.remove("hx-request");
    answer(&ui, &headers, card, None).await
}

#[derive(Deserialize)]
pub(super) struct SwitchIn {
    #[serde(default)]
    enabled: Option<String>,
}

fn actor(viewer: Option<&Extension<Viewer>>) -> String {
    viewer.map_or_else(|| "ui".to_string(), |Extension(v)| v.name().to_string())
}

fn flash_for(e: &HomeNetworkError) -> Flash {
    let text = match e {
        HomeNetworkError::Save(_) => "Couldn't save this. Try again.".to_string(),
        HomeNetworkError::Apply(why) => format!("Couldn't turn it on. {why}"),
    };
    Flash {
        text,
        tone: Tone::Caution,
    }
}

/// The switch: on opens the form (nothing changes yet); off turns it off.
pub(super) async fn switch(
    State(ui): State<Ui>,
    viewer: Option<Extension<Viewer>>,
    headers: HeaderMap,
    Form(form): Form<SwitchIn>,
) -> Response {
    let Some(home) = ui.settings.home_network().cloned() else {
        return no_store(StatusCode::NOT_FOUND, "Not available on this device.");
    };
    if form.enabled.as_deref() == Some("on") {
        let card = if home.setting() {
            Card::of(Some(&home), false)
        } else {
            Card::form(&home, None)
        };
        return answer(&ui, &headers, card, None).await;
    }
    let flash = match home.set(false, &actor(viewer.as_ref())).await {
        Ok(_) => None,
        Err(e) => {
            tracing::warn!("home network off: {e}");
            Some(Flash {
                text: "Couldn't close the home network ports. Try again.".into(),
                tone: Tone::Caution,
            })
        }
    };
    answer(&ui, &headers, Card::of(Some(&home), false), flash).await
}

#[derive(Deserialize)]
pub(super) struct OnIn {
    #[serde(default)]
    password: String,
}

/// The password again, checked like any sign-in try. `Err`: what the field says.
async fn password_again(
    ui: &Ui,
    source: &Source,
    headers: &HeaderMap,
    password: &str,
) -> Result<(), String> {
    let checked = match session_cookie(headers) {
        Some(token) => {
            let (auth, src, pw) = (ui.auth.clone(), src(source), password.to_string());
            blocking(move || auth.reauth(&token, &pw, &src)).await
        }
        None => Err(AuthError::WrongCredentials),
    };
    checked.map(|_| ()).map_err(|e| match e {
        AuthError::WrongCredentials => "That password is not right.".to_string(),
        e => say(&e),
    })
}

/// "Make a new certificate" (while on), with the password: a new CA for the network this
/// device is on now. Every device installs it again.
pub(super) async fn new_certificate(
    State(ui): State<Ui>,
    viewer: Option<Extension<Viewer>>,
    source: Source,
    headers: HeaderMap,
    Form(form): Form<OnIn>,
) -> Response {
    if !from_this_page(&headers) {
        return no_store(StatusCode::FORBIDDEN, "Not from this page.");
    }
    let Some(home) = ui.settings.home_network().cloned() else {
        return no_store(StatusCode::NOT_FOUND, "Not available on this device.");
    };
    if !home.setting() {
        return answer(&ui, &headers, Card::of(Some(&home), false), None).await;
    }
    if let Err(text) = password_again(&ui, &source, &headers, &form.password).await {
        return answer(
            &ui,
            &headers,
            Card::new_certificate(&home, Some(text)),
            None,
        )
        .await;
    }
    let flash = match home.new_certificate(&actor(viewer.as_ref())).await {
        Ok(_) => Flash {
            text: "New certificate made. Install it again on each phone or laptop.".into(),
            tone: Tone::Ok,
        },
        Err(e) => {
            tracing::warn!("home network new certificate: {e}");
            Flash {
                text: match e {
                    HomeNetworkError::Save(_) => "Couldn't save this. Try again.".to_string(),
                    HomeNetworkError::Apply(why) => {
                        format!("Couldn't make a new certificate. {why}")
                    }
                },
                tone: Tone::Caution,
            }
        }
    };
    answer(&ui, &headers, Card::of(Some(&home), false), Some(flash)).await
}

/// Turn on: the password again, checked here (it counts like any sign-in try).
pub(super) async fn turn_on(
    State(ui): State<Ui>,
    viewer: Option<Extension<Viewer>>,
    source: Source,
    headers: HeaderMap,
    Form(form): Form<OnIn>,
) -> Response {
    if !from_this_page(&headers) {
        return no_store(StatusCode::FORBIDDEN, "Not from this page.");
    }
    let Some(home) = ui.settings.home_network().cloned() else {
        return no_store(StatusCode::NOT_FOUND, "Not available on this device.");
    };
    if let Err(text) = password_again(&ui, &source, &headers, &form.password).await {
        return answer(&ui, &headers, Card::form(&home, Some(text)), None).await;
    }
    let (card, flash) = match home.set(true, &actor(viewer.as_ref())).await {
        Ok(_) => (
            Card::of(Some(&home), false),
            Some(Flash {
                text: "Turned on. Set up each phone or laptop once.".into(),
                tone: Tone::Ok,
            }),
        ),
        Err(e) => {
            tracing::warn!("home network on: {e}");
            (Card::of(Some(&home), true), Some(flash_for(&e)))
        }
    };
    answer(&ui, &headers, card, flash).await
}
