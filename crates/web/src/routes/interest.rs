//! `/interest` (cloud only): "Need bigger or JavaScript crawls? Tell us". Neither crawls past
//! the Pro plan's page cap nor pages that need JavaScript exist yet; this form counts who wants
//! them before either is built. Linked from the pricing section, `/billing`, `/account` and an
//! audit that stopped at the page limit.
//!
//! Signed in, the account's address and plan are used. Signed out, the form asks for an email
//! and is gated like the other public email forms: Turnstile (its own action), throwaway
//! domains and suppressed addresses refused, and a per-client cap. It never sends an email.
//! Asking again from the same address updates that address's row.

use askama::Template;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Form, Router};
use codoseo_core::plan::{Plan, PlanLimits};
use codoseo_store::interest::{self, NewInterest, Recorded, SizeBucket};
use codoseo_store::quick::Requester;
use codoseo_store::suppressions;
use serde::Deserialize;

use crate::abuse::{self, ClientIp};
use crate::auth::{CurrentUser, email, magic};
use crate::error::AppError;
use crate::fmt;
use crate::layout::{Screen, Shell};
use crate::render::{Hx, html};
use crate::routes::quick::require_cloud;
use crate::state::AppState;
use crate::turnstile::{self, Action};

pub const PATH: &str = "/interest";

/// Longest note kept, in characters.
pub const NOTE_MAX: usize = 500;

pub fn routes() -> Router<AppState> {
    Router::new().route(PATH, get(page).post(submit))
}

/// Where the form was opened from, as stored. Anything else is `direct`.
const SOURCES: [&str; 4] = ["pricing", "billing", "account", "audit"];

fn source(from: Option<&str>) -> &'static str {
    SOURCES
        .into_iter()
        .find(|s| Some(*s) == from)
        .unwrap_or("direct")
}

fn size_label(b: SizeBucket) -> &'static str {
    match b {
        SizeBucket::To50k => "10,000 to 50,000",
        SizeBucket::To250k => "50,000 to 250,000",
        SizeBucket::Over250k => "More than 250,000",
    }
}

fn plan_name(plan: Plan) -> &'static str {
    match plan {
        Plan::Free => "Free",
        Plan::Lite => "Lite",
        Plan::Pro => "Pro",
        Plan::SelfHosted => "Self-hosted",
    }
}

/// `10,000`: the largest crawl a cloud plan offers today.
fn pro_pages() -> String {
    fmt::thousands(PlanLimits::for_plan(Plan::Pro).max_pages.unwrap_or(10_000))
}

pub struct SizeOption {
    pub value: &'static str,
    pub label: &'static str,
    pub selected: bool,
}

/// The form, or the thanks once it was sent.
pub struct Card {
    pub source: &'static str,
    /// The signed-in account's address; `None` signed out, when the form asks for one.
    pub account_email: Option<String>,
    /// The paragraph under the heading, worded for the plan.
    pub lead: String,
    /// `10,000`, for the "bigger crawls" box.
    pub pro_pages: String,
    pub email: String,
    pub bigger: bool,
    pub js: bool,
    pub sizes: Vec<SizeOption>,
    pub note: String,
    pub note_max: usize,
    pub error: Option<String>,
    pub done: bool,
    /// Turnstile's site key, signed out and when the form is gated.
    pub turnstile_site_key: Option<String>,
}

impl Card {
    fn new(state: &AppState, user: Option<&CurrentUser>, source: &'static str) -> Card {
        let pro = pro_pages();
        let not_yet = "Crawls bigger than that, and pages that only show their content after \
                       JavaScript runs, are not available yet.";
        let lead = match user.map(|u| u.account.plan) {
            Some(Plan::Pro) => format!(
                "Your Pro plan crawls up to {pro} pages each time, the most we offer today. \
                 {not_yet}"
            ),
            Some(plan) => match PlanLimits::for_plan(plan).max_pages {
                Some(n) if plan != Plan::SelfHosted => format!(
                    "Your {} plan crawls up to {} pages each time, and Pro up to {pro}. {not_yet}",
                    plan_name(plan),
                    fmt::thousands(n)
                ),
                _ => format!("Pro crawls up to {pro} pages each time. {not_yet}"),
            },
            None => format!(
                "Our biggest plan crawls up to {pro} pages each time, and reads pages without \
                 running JavaScript. Bigger crawls and pages that need JavaScript are not \
                 available yet."
            ),
        };
        Card {
            source,
            account_email: user.map(|u| u.account.email.clone()),
            lead,
            pro_pages: pro,
            email: String::new(),
            bigger: false,
            js: false,
            sizes: sizes(None),
            note: String::new(),
            note_max: NOTE_MAX,
            error: None,
            done: false,
            turnstile_site_key: match user {
                Some(_) => None,
                None => state.config.turnstile.as_ref().map(|t| t.site_key.clone()),
            },
        }
    }
}

fn sizes(selected: Option<SizeBucket>) -> Vec<SizeOption> {
    SizeBucket::ALL
        .into_iter()
        .map(|b| SizeOption {
            value: b.as_str(),
            label: size_label(b),
            selected: selected == Some(b),
        })
        .collect()
}

/// Signed in: inside the app.
#[derive(Template)]
#[template(path = "interest/page.html")]
pub struct InterestPage {
    pub shell: Shell,
    pub card: Card,
}

/// Signed out: a page of its own, with Turnstile.
#[derive(Template)]
#[template(path = "interest/solo.html")]
pub struct InterestSolo {
    pub card: Card,
}

/// The card alone, for htmx.
#[derive(Template)]
#[template(path = "interest/card_partial.html")]
pub struct CardPartial {
    pub card: Card,
}

#[derive(Deserialize)]
pub struct PageQuery {
    from: Option<String>,
}

async fn page(
    State(state): State<AppState>,
    user: Option<CurrentUser>,
    Query(q): Query<PageQuery>,
) -> Result<Response, AppError> {
    require_cloud(&state)?;
    let card = Card::new(&state, user.as_ref(), source(q.from.as_deref()));
    respond(&state, user.as_ref(), Hx::default(), StatusCode::OK, card).await
}

async fn respond(
    state: &AppState,
    user: Option<&CurrentUser>,
    hx: Hx,
    status: StatusCode,
    card: Card,
) -> Result<Response, AppError> {
    let body = if hx.partial() {
        html(&CardPartial { card })?
    } else if let Some(user) = user {
        let shell = Shell::load(state, user, None, Screen::Billing).await?;
        html(&InterestPage { shell, card })?
    } else {
        html(&InterestSolo { card })?
    };
    Ok((status, body).into_response())
}

#[derive(Deserialize)]
pub struct InterestForm {
    #[serde(default)]
    bigger: Option<String>,
    #[serde(default)]
    js: Option<String>,
    #[serde(default)]
    size: Option<String>,
    #[serde(default)]
    note: Option<String>,
    /// Signed out only; a signed-in request uses the account's address.
    #[serde(default)]
    email: Option<String>,
    #[serde(default)]
    from: Option<String>,
    /// Added to the form by Cloudflare's Turnstile script.
    #[serde(rename = "cf-turnstile-response", default)]
    turnstile: Option<String>,
}

const TICK_ONE: &str = "Tick at least one: bigger crawls, or pages that need JavaScript.";
const THROWAWAY: &str = "Please use a permanent email address, so we can reach you.";
const IP_CAP: &str = "Several requests came from your connection in the last hour, which is \
                      the limit. Try again in an hour.";

async fn submit(
    State(state): State<AppState>,
    user: Option<CurrentUser>,
    hx: Hx,
    ClientIp(ip): ClientIp,
    Form(form): Form<InterestForm>,
) -> Result<Response, AppError> {
    require_cloud(&state)?;
    let user = user.as_ref();
    let mut card = Card::new(&state, user, source(form.from.as_deref()));
    card.bigger = form.bigger.is_some();
    card.js = form.js.is_some();
    let size = match form.size.as_deref().map(str::trim).unwrap_or("") {
        "" => None,
        slug => Some(
            SizeBucket::parse(slug)
                .ok_or_else(|| AppError::BadRequest("Choose a size from the list.".to_owned()))?,
        ),
    };
    card.sizes = sizes(size);
    let note = form.note.as_deref().map(str::trim).unwrap_or("");
    card.note = note.to_owned();
    card.email = form.email.as_deref().unwrap_or("").trim().to_owned();

    let refuse = |mut card: Card, status: StatusCode, message: &str| {
        card.error = Some(message.to_owned());
        respond(&state, user, hx.clone(), status, card)
    };
    if !card.bigger && !card.js {
        return refuse(card, StatusCode::OK, TICK_ONE).await;
    }
    if note.chars().count() > NOTE_MAX {
        let message = format!("Keep the note to {NOTE_MAX} characters or fewer.");
        return refuse(card, StatusCode::OK, &message).await;
    }

    let (address, requester_hashes) = match user {
        Some(u) => (u.account.email.clone(), None),
        None => {
            let Some(address) = email::parse(&card.email).map(str::to_owned) else {
                return refuse(
                    card,
                    StatusCode::OK,
                    "That doesn't look like an email address.",
                )
                .await;
            };
            if abuse::is_disposable(&address) {
                return refuse(card, StatusCode::OK, THROWAWAY).await;
            }
            // Cloudflare is only asked once the rest of the form is fine.
            let verdict =
                turnstile::verify(&state, Action::Interest, form.turnstile.as_deref(), ip).await;
            if let Some((status, message)) = magic::turnstile_text(verdict) {
                return refuse(card, status, message).await;
            }
            if suppressions::blocks_all(&state.pool, &email::canonical(&address)).await? {
                return refuse(card, StatusCode::OK, &magic::blocked_text()).await;
            }
            let hashes = ip.map(|ip| abuse::ip_hashes(&state.config.secret_key, ip));
            (address, hashes)
        }
    };
    let canonical = email::canonical(&address);
    let requester = requester_hashes.as_ref().map(|(today, prev)| Requester {
        ip_hash: today,
        previous_ip_hash: prev.as_deref(),
    });
    let outcome = interest::record(
        &state.pool,
        &NewInterest {
            account_id: user.map(CurrentUser::id),
            email: &address,
            canonical: &canonical,
            wants_bigger: card.bigger,
            wants_js: card.js,
            size,
            note: (!note.is_empty()).then_some(note),
            source: card.source,
            plan: user.map(|u| u.account.plan),
        },
        requester,
        interest::PER_IP_HOUR,
    )
    .await?;
    match outcome {
        Recorded::IpCapReached => refuse(card, StatusCode::TOO_MANY_REQUESTS, IP_CAP).await,
        Recorded::Saved | Recorded::Kept => {
            tracing::info!(
                source = card.source,
                signed_in = user.is_some(),
                bigger = card.bigger,
                js = card.js,
                "crawl interest recorded"
            );
            card.done = true;
            respond(&state, user, hx, StatusCode::OK, card).await
        }
    }
}
