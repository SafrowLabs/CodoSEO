//! Two emailed links that act on a person's behalf, and only once they press a button (mail
//! scanners and link previews open every link, so a GET must change nothing):
//!
//! * `/monitoring/request?url=...` (cloud only): the link the no-key MCP tool `start_monitoring`
//!   hands an agent for its user. The tool itself sends no email. Here the person signs in with
//!   Google or GitHub and presses one button (no email at all), or types their own address,
//!   behind Turnstile and the email caps, and the confirmation link below is emailed.
//! * `/monitoring/start/{token}` (cloud only): that confirmation link. The POST signs the person in (creating a Free account when the address has none),
//!   adds the site with its weekly crawls and first crawl, and shows an API key once.
//! * `/monitoring/resume/{token}`: the link in the "Keep monitoring?" email. It does not sign the
//!   visitor in; the token is the only credential, it works once, and all it can do is un-pause
//!   the account it was issued for.

use askama::Template;
use axum::Form;
use axum::Router;
use axum::extract::{Path, Query, State};
use axum::http::{StatusCode, header};
use axum::response::{AppendHeaders, IntoResponse, Response};
use axum::routing::get;
use codoseo_core::plan::PlanLimits;
use codoseo_notify::letters;
use codoseo_store::accounts::{SignIn, SignInOutcome};
use codoseo_store::api_keys::{self, CreateKeyOutcome};
use codoseo_store::auth::{
    TokenPurpose, consume_token, live_token_payload, token_is_live, unconsume_token,
};
use codoseo_store::events::{self, EventKind};
use codoseo_store::quick::{MonitoringCaps, MonitoringSlot, Requester, create_monitoring_token};
use codoseo_store::sites::{self, CreateOutcome, Site};
use codoseo_store::suppressions::{self, Scope};
use serde::Deserialize;
use serde_json::json;

use super::quick::require_cloud;
use super::sites::{FIRST_CRAWL_PRIORITY, schedule_for};
use crate::abuse::{self, ClientIp};
use crate::agent::anon::{START_TTL, public_target};
use crate::agent::keys;
use crate::auth::{CurrentUser, email, magic, session, signup_policy};
use crate::error::AppError;
use crate::render::html;
use crate::state::AppState;
use crate::turnstile::{self, Action};
use crate::unsubscribe::Unsubscribe;

/// Where the `start_monitoring` tool sends the user (with `?url=`).
pub const REQUEST_PATH: &str = "/monitoring/request";

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/monitoring/resume/{token}", get(confirm).post(resume))
        .route("/monitoring/start/{token}", get(start_confirm).post(start))
        .route(REQUEST_PATH, get(request_page).post(request))
        .route(
            "/monitoring/request/start",
            axum::routing::post(start_signed_in),
        )
}

// ---- /monitoring/request: the person asks for the confirmation email themselves ----

#[derive(Template)]
#[template(path = "monitoring/request.html")]
struct RequestPage {
    domain: String,
    /// The site address, carried through the form.
    url: String,
    email: String,
    error: Option<String>,
    /// The email went out: show "check your email" instead of the form.
    sent: bool,
    /// Turnstile's site key, when the form is gated.
    turnstile_site_key: Option<String>,
    /// Signed in: no email is needed, one button starts monitoring on this account.
    signed_in: bool,
    google: bool,
    github: bool,
    /// This page's own path and query, to come back to after signing in.
    next: String,
}

impl RequestPage {
    fn new(state: &AppState, url: &url::Url, email: String, signed_in: bool) -> RequestPage {
        let mut next = url::Url::parse("http://x/").expect("a constant");
        next.set_path(REQUEST_PATH);
        next.query_pairs_mut().append_pair("url", url.as_str());
        RequestPage {
            domain: domain_of(url),
            url: url.to_string(),
            email,
            error: None,
            sent: false,
            turnstile_site_key: state.config.turnstile.as_ref().map(|t| t.site_key.clone()),
            signed_in,
            google: state.config.google.is_some(),
            github: state.config.github.is_some(),
            next: format!("{}?{}", next.path(), next.query().unwrap_or_default()),
        }
    }
}

#[derive(Deserialize)]
struct RequestQuery {
    #[serde(default)]
    url: String,
}

#[derive(Deserialize)]
struct RequestForm {
    url: String,
    email: String,
    /// Added to the form by Cloudflare's Turnstile script.
    #[serde(rename = "cf-turnstile-response", default)]
    turnstile: Option<String>,
}

/// The form: which site, and an email field. Reads only.
async fn request_page(
    State(state): State<AppState>,
    user: Option<CurrentUser>,
    Query(q): Query<RequestQuery>,
) -> Result<Response, AppError> {
    require_cloud(&state)?;
    let url = public_target(&q.url).map_err(AppError::BadRequest)?;
    let signed_in = user.is_some();
    let email = user.map(|u| u.account.email).unwrap_or_default();
    let page = RequestPage::new(&state, &url, email, signed_in);
    Ok(([(header::CACHE_CONTROL, "no-store")], html(&page)?).into_response())
}

fn domain_of(url: &url::Url) -> String {
    url.host_str().unwrap_or_default().to_ascii_lowercase()
}

/// Checks the address, the bot check and the caps, then emails the confirmation link.
async fn request(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    Form(form): Form<RequestForm>,
) -> Result<Response, AppError> {
    require_cloud(&state)?;
    let url = public_target(&form.url).map_err(AppError::BadRequest)?;
    let domain = domain_of(&url);
    let mut page = RequestPage::new(&state, &url, form.email.trim().to_owned(), false);
    let mut status = StatusCode::OK;
    match email::parse(&form.email) {
        None => page.error = Some("That doesn't look like an email address.".to_owned()),
        Some(address) if abuse::is_disposable(address) => {
            page.error = Some(
                "Please use a permanent email address. Throwaway inboxes can't keep a site's \
                 alerts."
                    .to_owned(),
            );
        }
        Some(address) => {
            // Cloudflare is only asked once the address is worth an email.
            let verdict =
                turnstile::verify(&state, Action::Monitor, form.turnstile.as_deref(), ip).await;
            if let Some((code, message)) = magic::turnstile_text(verdict) {
                status = code;
                page.error = Some(message.to_owned());
            } else {
                match send_confirmation(&state, &url, &domain, address, ip).await? {
                    Ok(()) => page.sent = true,
                    Err((code, message)) => {
                        status = code;
                        page.error = Some(message);
                    }
                }
            }
        }
    }
    Ok((status, [(header::CACHE_CONTROL, "no-store")], html(&page)?).into_response())
}

#[derive(Deserialize)]
struct StartForm {
    url: String,
}

/// Signed in (by Google, GitHub or an earlier link): the account's address is already proven,
/// so no email is sent. Adds the site to the account and shows a key once.
async fn start_signed_in(
    State(state): State<AppState>,
    user: CurrentUser,
    Form(form): Form<StartForm>,
) -> Result<Response, AppError> {
    require_cloud(&state)?;
    let url = public_target(&form.url).map_err(AppError::BadRequest)?;
    let domain = domain_of(&url).trim_end_matches('.').to_owned();
    add_site_and_key(
        &state,
        &user.account,
        url.as_str(),
        domain,
        String::new(),
        false,
    )
    .await
}

/// Stores a start-monitoring token and emails its link to `address`, unless the address opted
/// out or a cap is reached; then the status and the words for the form.
async fn send_confirmation(
    state: &AppState,
    url: &url::Url,
    domain: &str,
    address: &str,
    ip: Option<std::net::IpAddr>,
) -> Result<Result<(), (StatusCode, String)>, AppError> {
    let canonical = email::canonical(address);
    if suppressions::blocks_all(&state.pool, &canonical).await? {
        return Ok(Err((StatusCode::OK, magic::blocked_text())));
    }
    let token = session::random_token();
    let hashes = ip.map(|ip| abuse::ip_hashes(&state.config.secret_key, ip));
    let slot = create_monitoring_token(
        &state.pool,
        &canonical,
        hashes.as_ref().map(|(today, prev)| Requester {
            ip_hash: today,
            previous_ip_hash: prev.as_deref(),
        }),
        &session::hash(&token),
        json!({
            "email": address,
            "canonical": canonical,
            "start_url": url.as_str(),
            "domain": domain,
            "source": "agent",
        }),
        START_TTL,
        MonitoringCaps::with_daily(state.config.mcp.daily_emails),
    )
    .await?;
    let refusal = match slot {
        MonitoringSlot::Created => None,
        MonitoringSlot::AddressCapReached | MonitoringSlot::AddressDayCapReached => Some(
            "We've already sent several emails to that address recently. Check your inbox and \
             spam folder, or try again later.",
        ),
        MonitoringSlot::IpCapReached => Some(
            "Several of these emails were asked for from your connection in the last hour, \
             which is the limit. Try again in an hour.",
        ),
        MonitoringSlot::DailyCapReached | MonitoringSlot::HourlyCapReached => {
            Some("We can't send more of these emails right now. Sign in and add your site instead.")
        }
    };
    if let Some(message) = refusal {
        return Ok(Err((StatusCode::TOO_MANY_REQUESTS, message.to_owned())));
    }

    let mut link = state.config.base_url.clone();
    link.set_path(&format!("/monitoring/start/{token}"));
    // Whoever typed the address may not be its owner: the owner can stop every email.
    let opt_out = state.unsubscribe.link(
        &state.config.base_url,
        &Unsubscribe {
            address: address.to_owned(),
            scope: Scope::All,
            account_id: None,
        },
    );
    let email = letters::confirm_monitoring(
        &state.email_images(),
        domain,
        link.as_str(),
        opt_out.as_str(),
    )
    .email(address)
    .map_err(|e| AppError::internal(format!("the confirmation email did not render: {e}")))?;
    if let Err(e) = state.mailer.send(email).await {
        // The page reads the same either way; a broken mail server is for the operator.
        tracing::error!(error = %e, "could not send the start-monitoring link");
    }
    // The email is out, so the page says so even when this note can't be kept.
    if let Err(error) = events::record(
        &state.pool,
        EventKind::EmailGiven,
        None,
        None,
        Some(json!({ "source": "agent", "domain": domain })),
    )
    .await
    {
        tracing::error!(%error, "could not record the email_given event");
    }
    Ok(Ok(()))
}

#[derive(Template)]
#[template(path = "monitoring/resume.html")]
struct ResumePage {
    /// `Confirm` (the button), `Resumed` (done) or `Expired`.
    view: ResumeView,
    token: String,
}

enum ResumeView {
    Confirm,
    Resumed,
    Expired,
}

/// The page behind the emailed link: a button when the token is still good, a friendly dead
/// end otherwise. Reads only.
async fn confirm(
    State(state): State<AppState>,
    Path(token): Path<String>,
) -> Result<Response, AppError> {
    let live = token_is_live(
        &state.pool,
        TokenPurpose::ResumeMonitoring,
        &session::hash(&token),
    )
    .await?;
    if live {
        return Ok(html(&ResumePage {
            view: ResumeView::Confirm,
            token,
        })?
        .into_response());
    }
    Ok((
        StatusCode::GONE,
        html(&ResumePage {
            view: ResumeView::Expired,
            token,
        })?,
    )
        .into_response())
}

async fn resume(
    State(state): State<AppState>,
    Path(token): Path<String>,
) -> Result<Response, AppError> {
    // Using the token and lifting the pause happen together or not at all.
    let mut tx = state.pool.begin().await?;
    let account = consume_token(
        &mut *tx,
        TokenPurpose::ResumeMonitoring,
        &session::hash(&token),
    )
    .await?
    .and_then(|used| used.account_id);
    let Some(account) = account else {
        return Ok((
            StatusCode::GONE,
            html(&ResumePage {
                view: ResumeView::Expired,
                token,
            })?,
        )
            .into_response());
    };
    codoseo_store::accounts::resume_monitoring(&mut *tx, account).await?;
    tx.commit().await?;
    Ok(html(&ResumePage {
        view: ResumeView::Resumed,
        token,
    })?
    .into_response())
}

// ---- /monitoring/start/{token} ---------------------------------------------------------------

/// What the start page shows.
pub enum StartView {
    /// The button. Names the site and address the link was made for.
    Confirm {
        domain: String,
        email: String,
    },
    /// Unknown, expired or already used. A signed-in visitor gets the settings link instead of
    /// the sign-in button.
    Expired {
        signed_in: bool,
    },
    Done(Box<StartDone>),
}

/// What confirming did.
pub struct StartDone {
    pub domain: String,
    pub email: String,
    pub site: SiteNote,
    /// The site's audit screen, when the account has the site.
    pub audit_href: Option<String>,
    /// The key just minted; `None` when the account is at its key limit.
    pub key: Option<MintedKey>,
    pub key_limit: i64,
    pub mcp_url: String,
}

pub enum SiteNote {
    /// New site, first crawl queued.
    Added,
    /// The account already monitored this domain; nothing was queued.
    Existing,
    /// The plan has no room: the site was not added.
    PlanFull { max_sites: u32 },
}

/// The key as the result page shows it, once.
pub struct MintedKey {
    pub key: String,
    /// The Claude Code command with the key filled in.
    pub command: String,
    /// A `mcpServers` entry for MCP clients that take JSON.
    pub json: String,
}

#[derive(Template)]
#[template(path = "monitoring/start.html")]
struct StartPage {
    view: StartView,
    token: String,
}

/// The page behind the emailed link: a button while the token is good, a dead end otherwise.
/// Reads only.
async fn start_confirm(
    State(state): State<AppState>,
    user: Option<CurrentUser>,
    Path(token): Path<String>,
) -> Result<Response, AppError> {
    require_cloud(&state)?;
    let payload = live_token_payload(
        &state.pool,
        TokenPurpose::StartMonitoring,
        &session::hash(&token),
    )
    .await?;
    let Some(payload) = payload else {
        return expired(token, user.is_some());
    };
    let text = |k: &str| payload[k].as_str().unwrap_or_default().to_owned();
    let page = StartPage {
        view: StartView::Confirm {
            domain: text("domain"),
            email: text("email"),
        },
        token,
    };
    Ok(([(header::CACHE_CONTROL, "no-store")], html(&page)?).into_response())
}

fn expired(token: String, signed_in: bool) -> Result<Response, AppError> {
    Ok((
        StatusCode::GONE,
        [(header::CACHE_CONTROL, "no-store")],
        html(&StartPage {
            view: StartView::Expired { signed_in },
            token,
        })?,
    )
        .into_response())
}

/// Confirms: uses the token (once), signs the person in, adds the site, mints a key and shows it.
/// If anything fails after the token is used, the token is made usable again, so the link in
/// their inbox still works; what had already been done (the account, the site) is reused by the
/// retry.
async fn start(
    State(state): State<AppState>,
    user: Option<CurrentUser>,
    Path(token): Path<String>,
) -> Result<Response, AppError> {
    require_cloud(&state)?;
    let hash = session::hash(&token);
    let used = consume_token(&state.pool, TokenPurpose::StartMonitoring, &hash).await?;
    let Some(payload) = used.and_then(|u| u.payload) else {
        return expired(token, user.is_some());
    };
    match confirm_start(&state, token, &payload).await {
        Ok(response) => Ok(response),
        Err(error) => {
            tracing::error!(%error, "start-monitoring confirmation failed; making its link usable again");
            if let Err(e) = unconsume_token(&state.pool, TokenPurpose::StartMonitoring, &hash).await
            {
                tracing::error!(error = %e, "could not make the start-monitoring link usable again");
            }
            Err(error)
        }
    }
}

async fn confirm_start(
    state: &AppState,
    token: String,
    payload: &serde_json::Value,
) -> Result<Response, AppError> {
    let text = |k: &str| -> Result<String, AppError> {
        payload[k]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| AppError::internal(format!("start-monitoring token without {k}")))
    };
    let (address, start_url) = (text("email")?, text("start_url")?);
    // Defensive: a link is only ever issued for a host without a trailing dot.
    let domain = text("domain")?.trim_end_matches('.').to_owned();

    let canonical = email::canonical(&address);
    let outcome = codoseo_store::accounts::sign_in(
        &state.pool,
        &SignIn {
            email: &address,
            canonical: &canonical,
            github_id: None,
            google_id: None,
        },
        signup_policy(state),
    )
    .await?;
    let account = match outcome {
        SignInOutcome::Existing(a) | SignInOutcome::Created(a) => a,
        SignInOutcome::SignupsClosed => return Err(magic::signups_closed()),
    };
    // Opening a link from one of our emails counts as activity for the inactivity check.
    codoseo_store::accounts::record_email_click(&state.pool, account.id).await?;
    // The link is the sign-in: the session starts with the page that shows the key.
    add_site_and_key(state, &account, &start_url, domain, token, true).await
}

/// Adds the site to `account` (unless it is there, or the plan is full), mints one API key and
/// shows it once. `sign_in` also starts a session, for a visitor who came by the emailed link;
/// someone already signed in keeps theirs.
async fn add_site_and_key(
    state: &AppState,
    account: &codoseo_store::accounts::Account,
    start_url: &str,
    domain: String,
    token: String,
    sign_in: bool,
) -> Result<Response, AppError> {
    let address = account.email.clone();
    let max_sites = PlanLimits::for_plan(account.plan).max_sites;
    let owned = |sites: &[Site]| sites.iter().find(|s| s.domain == domain).cloned();
    let mut site = owned(&sites::list_for_account(&state.pool, account.id).await?);
    let note = match site {
        Some(_) => SiteNote::Existing,
        None => {
            let created = sites::create_checked(
                &state.pool,
                account.id,
                &domain,
                start_url,
                schedule_for(account.plan),
                max_sites.map(i64::from),
                FIRST_CRAWL_PRIORITY,
                // Marks the first crawl, so the funnel counts it as an agent's.
                Some("agent"),
            )
            .await?;
            match created {
                CreateOutcome::Created(new) => {
                    super::settings_alerts::default_rules_for_site(state, account.id, new.id).await;
                    site = Some(new);
                    SiteNote::Added
                }
                // The same link used twice at once: the other request added it first.
                CreateOutcome::Duplicate => {
                    site = owned(&sites::list_for_account(&state.pool, account.id).await?);
                    SiteNote::Existing
                }
                CreateOutcome::LimitReached => SiteNote::PlanFull {
                    max_sites: max_sites.unwrap_or_default(),
                },
            }
        }
    };
    events::record(
        &state.pool,
        EventKind::LinkClicked,
        Some(account.id),
        site.as_ref().map(|s| s.id),
        Some(json!({
            "source": "agent",
            "domain": domain,
            "outcome": match note {
                SiteNote::Added => "added",
                SiteNote::Existing => "existing",
                SiteNote::PlanFull { .. } => "limit",
            },
        })),
    )
    .await?;

    let mcp_url = keys::mcp_url(&state.config)?;
    // The session first and the key last: the key is the one thing that can't be shown again,
    // so nothing that can fail comes after it but rendering the page.
    let cookie = match sign_in {
        true => Some(session::start(state, account.id).await?),
        false => None,
    };
    let key = keys::generate();
    let created = api_keys::create(
        &state.pool,
        account.id,
        "Agent (start_monitoring)",
        &key.hash,
        &key.prefix,
        api_keys::MAX_LIVE_KEYS,
    )
    .await?;
    let new_key_id = match &created {
        CreateKeyOutcome::Created(k) => Some(k.id),
        CreateKeyOutcome::LimitReached => None,
    };
    let shown = new_key_id.map(|_| MintedKey {
        command: keys::claude_command(&mcp_url, &key.plaintext),
        json: keys::mcp_servers_json(&mcp_url, &key.plaintext),
        key: key.plaintext,
    });

    let page = StartPage {
        view: StartView::Done(Box::new(StartDone {
            audit_href: site.as_ref().map(|s| format!("/s/{}/audit", s.id)),
            domain,
            email: address,
            site: note,
            key: shown,
            key_limit: api_keys::MAX_LIVE_KEYS,
            mcp_url,
        })),
        token,
    };
    let body = match html(&page) {
        Ok(body) => body,
        Err(error) => {
            // A key nobody saw is worthless: take it back, so the retry mints the one shown.
            if let Some(id) = new_key_id
                && let Err(e) = api_keys::revoke(&state.pool, account.id, id).await
            {
                tracing::error!(error = %e, "could not revoke a key that was never shown");
            }
            return Err(error);
        }
    };
    // The key is on this page, once: nothing may cache it, and the session cookie goes with it.
    let no_store = (
        header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    Ok(match cookie {
        Some(cookie) => (
            AppendHeaders([(header::SET_COOKIE, cookie), no_store]),
            body,
        )
            .into_response(),
        None => (AppendHeaders([no_store]), body).into_response(),
    })
}
