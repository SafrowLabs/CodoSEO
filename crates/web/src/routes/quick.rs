//! The no-signup audit (cloud only): `POST /audit` starts a 100-page quick crawl, `/audit/{id}`
//! is the public report that walks from waiting through running to a score and the top five
//! issues, and `POST /audit/{id}/unlock` emails a sign-in link that attaches the audited site to
//! a new account and queues its first full crawl.
//!
//! The report is keyed by the crawl id, so one cached report serves everyone who audits the
//! same domain within 24 hours. Only `quick` crawls are ever served here.

use std::collections::HashMap;

use askama::Template;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use axum::response::{AppendHeaders, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Form, Json, Router};
use codoseo_core::check::CheckId;
use codoseo_core::output::LiveRow;
use codoseo_core::output::StopReason;
use codoseo_core::plan::PlanLimits;
use codoseo_store::accounts::Account;
use codoseo_store::crawls::{self, Crawl, CrawlStatus, LiveFilter};
use codoseo_store::events::{self, EventKind};
use codoseo_store::quick::{
    self, Audit, ClaimOutcome, LimitWindow, Limits, Source, StartOutcome, StartRequest,
};
use serde::Deserialize;
use serde_json::json;
use time::OffsetDateTime;
use uuid::Uuid;

use super::audit_fix::{URLS_SHOWN, known_counts};
use super::graph::reach::{self, ReachView};
use super::graph::trees::{self, PageParams};
use super::sites::{FIRST_CRAWL_PRIORITY, check_public_target, parse_start_url, schedule_for};
use crate::abuse::{self, ClientIp};
use crate::auth::magic::{self, AuditLink, LinkOutcome};
use crate::auth::{email, session};
use crate::config::{Mode, UmamiConfig};
use crate::error::AppError;
use crate::free_audit::{self, FreeInput, FreeView, Limit};
use crate::render::{Hx, html, hx_redirect};
use crate::state::AppState;
use crate::turnstile::{self, Action};

pub const CLAIM_COOKIE: &str = "codoseo_audit";
/// Unclaimed audits live 7 days (spec section 6), and so does the cookie.
const CLAIM_TTL_SECS: i64 = 7 * 24 * 3600;
/// A visitor can audit several sites before unlocking one, so the cookie holds the claim tokens
/// of their last few audits, joined with `.` (tokens are URL-safe base64, which has no dot).
const MAX_CLAIM_TOKENS: usize = 5;
pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/audit", post(start))
        .route("/audit/{id}", get(report))
        .route("/audit/{id}/live", get(live))
        .route("/audit/{id}/unlock", post(unlock))
        .route("/audit/{id}/icon", get(icon))
        .route("/audit/{id}/graph.json", get(graph_data))
        .route("/audit/{id}/page.json", get(graph_page))
}

/// The no-signup audit, landing page, bot page and robots.txt exist on the cloud only.
pub fn require_cloud(state: &AppState) -> Result<(), AppError> {
    if state.config.mode == Mode::Cloud {
        Ok(())
    } else {
        Err(AppError::NotFound)
    }
}

/// The claim tokens in the visitor's cookie, oldest first.
fn claim_tokens(headers: &HeaderMap) -> Vec<String> {
    session::cookie(headers, CLAIM_COOKIE)
        .map(|v| {
            v.split('.')
                .filter(|t| !t.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// The cookie value after adding `new`: the last [`MAX_CLAIM_TOKENS`] tokens.
fn with_claim_token(mut tokens: Vec<String>, new: &str) -> String {
    tokens.push(new.to_owned());
    let skip = tokens.len().saturating_sub(MAX_CLAIM_TOKENS);
    tokens[skip..].join(".")
}

pub fn clear_claim_cookie(state: &AppState) -> HeaderValue {
    session::set_cookie(CLAIM_COOKIE, "", 0, state.config.secure_cookies())
}

#[derive(Deserialize)]
pub struct StartForm {
    url: String,
}

async fn start(
    State(state): State<AppState>,
    hx: Hx,
    headers: HeaderMap,
    ClientIp(ip): ClientIp,
    Form(form): Form<StartForm>,
) -> Result<Response, AppError> {
    require_cloud(&state)?;
    let target = parse_start_url(&form.url).and_then(|u| check_public_target(&u).map(|()| u));
    let url = match target {
        Ok(u) => u,
        Err(message) => {
            return super::landing::refuse(&state, &form.url, StatusCode::BAD_REQUEST, message);
        }
    };
    let domain = url.host_str().unwrap_or_default().to_ascii_lowercase();
    // Today's hash is stored; yesterday's is also counted, since a limit window can span
    // midnight and the salt changes then.
    let today = time::OffsetDateTime::now_utc().date();
    let hash_for = |day: time::Date| ip.map(|ip| abuse::ip_hash(&state.config.secret_key, ip, day));
    let ip_hash = hash_for(today);
    let previous_ip_hash = today.previous_day().and_then(hash_for);

    let claim_token = session::random_token();
    let outcome = quick::start(
        &state.pool,
        &StartRequest {
            domain: &domain,
            start_url: url.as_str(),
            claim_hash: &session::hash(&claim_token),
            ip_hash: ip_hash.as_deref(),
            previous_ip_hash: previous_ip_hash.as_deref(),
            limits: Limits::DEFAULT,
            source: Source::Web,
            agent_daily_budget: None,
        },
    )
    .await?;
    let (crawl_id, how, fresh) = match outcome {
        StartOutcome::Started { crawl_id } => (crawl_id, "started", true),
        StartOutcome::Cached { crawl_id } => (crawl_id, "cached", false),
        StartOutcome::Joined { crawl_id } => (crawl_id, "joined", false),
        // The website sets no agent budget, so this never happens here; say so if it does.
        StartOutcome::AgentBudgetReached { .. } => {
            return super::landing::refuse(
                &state,
                &form.url,
                StatusCode::SERVICE_UNAVAILABLE,
                "We can't start another audit right now. Please try again in a few minutes."
                    .to_owned(),
            );
        }
        StartOutcome::Limited {
            window,
            retry_after_secs,
        } => {
            let (limit, per) = match window {
                LimitWindow::Hour => (Limits::DEFAULT.per_hour, "an hour"),
                LimitWindow::Day => (Limits::DEFAULT.per_day, "a day"),
            };
            let message = format!(
                "The limit is {limit} audits {per} for each visitor, and you've used them. \
                 Try again in {}, or sign in to monitor your own site.",
                abuse::wait_text(retry_after_secs)
            );
            let mut res =
                super::landing::refuse(&state, &form.url, StatusCode::TOO_MANY_REQUESTS, message)?;
            res.headers_mut().insert(
                header::RETRY_AFTER,
                HeaderValue::from(retry_after_secs.max(1)),
            );
            return Ok(res);
        }
    };
    events::record(
        &state.pool,
        EventKind::AuditStarted,
        None,
        None,
        Some(json!({ "crawl_id": crawl_id, "domain": domain, "outcome": how })),
    )
    .await?;

    let to = format!("/audit/{crawl_id}");
    // Only the visitor whose submit created the audit holds its claim token.
    let cookies: Vec<(HeaderName, HeaderValue)> = if fresh {
        vec![(
            header::SET_COOKIE,
            session::set_cookie(
                CLAIM_COOKIE,
                &with_claim_token(claim_tokens(&headers), &claim_token),
                CLAIM_TTL_SECS,
                state.config.secure_cookies(),
            ),
        )]
    } else {
        Vec::new()
    };
    Ok(if hx.request {
        (AppendHeaders(cookies), [hx_redirect(&to)]).into_response()
    } else {
        (AppendHeaders(cookies), Redirect::to(&to)).into_response()
    })
}

/// The audit for `raw_id`, or the 404 every unservable id gets.
async fn load(state: &AppState, raw_id: &str) -> Result<Audit, AppError> {
    require_cloud(state)?;
    let id = Uuid::parse_str(raw_id).map_err(|_| AppError::NotFound)?;
    quick::get(&state.pool, id).await?.ok_or(AppError::NotFound)
}

/// A report that can't show a score, and why.
pub struct Notice {
    pub title: &'static str,
    pub message: String,
}

/// What `#audit-main` shows.
pub struct MainView {
    /// The domain's first letter, for the tile by the title when the site has no icon.
    pub initial: String,
    /// The site's own icon, served by us, when the audit found one.
    pub icon: Option<String>,
    pub id: Uuid,
    pub domain: String,
    /// The page the audit started from, when it isn't the site's homepage: reports are shared
    /// per domain for 24 hours, so a visitor can see another start page's audit.
    pub start_url: Option<String>,
    /// Waiting or running: the block polls itself every 2 s.
    pub polling: bool,
    /// Waiting vs running, for the headline.
    pub running: bool,
    pub pages_done: u32,
    /// `You're #3 in line.`, while waiting behind other audits.
    pub line: Option<String>,
    /// The audit as it runs, and once it is done.
    pub free: Option<FreeView>,
    pub notice: Option<Notice>,
    /// The bubble map and the AI reach flow, once the audit is done.
    pub graphs: Option<Graphs>,
    /// The share menu's links, once the audit is done.
    pub share: Option<Share>,
}

/// The share menu of a finished audit: the report's address, and each network's share link
/// with it filled in.
pub struct Share {
    pub url: String,
    /// What the menu says under its title: `Score 89 · example.com`.
    pub line: String,
    pub x: String,
    pub linkedin: String,
    pub facebook: String,
    pub whatsapp: String,
    pub email: String,
}

impl Share {
    pub fn new(base: &url::Url, id: Uuid, domain: &str, overall: Option<i16>) -> Share {
        let url = base
            .join(&format!("audit/{id}"))
            .map_or_else(|_| format!("/audit/{id}"), |u| u.to_string());
        let text = match overall {
            Some(o) => format!("{domain} scores {o}/100 for SEO and AI visibility on CodoSEO"),
            None => format!("The SEO and AI visibility audit of {domain} on CodoSEO"),
        };
        let enc =
            |s: &str| -> String { url::form_urlencoded::byte_serialize(s.as_bytes()).collect() };
        Share {
            x: format!(
                "https://x.com/intent/post?text={}&url={}",
                enc(&text),
                enc(&url)
            ),
            linkedin: format!(
                "https://www.linkedin.com/sharing/share-offsite/?url={}",
                enc(&url)
            ),
            facebook: format!("https://www.facebook.com/sharer/sharer.php?u={}", enc(&url)),
            whatsapp: format!("https://wa.me/?text={}", enc(&format!("{text}: {url}"))),
            email: format!(
                "mailto:?subject={}&body={}",
                enc(&text).replace('+', "%20"),
                enc(&format!("{text}:\n{url}")).replace('+', "%20")
            ),
            line: match overall {
                Some(o) => format!("Score {o} · {domain}"),
                None => domain.to_owned(),
            },
            url,
        }
    }
}

/// The pictures under the scores of a finished audit.
pub struct Graphs {
    /// Where the bubble map loads the crawl's graph from, and one page's links.
    pub map_src: String,
    pub map_page: String,
    /// `None` when the crawl stored no AI access report.
    pub reach: Option<Box<ReachView>>,
}

/// The unlock card's state.
pub struct UnlockCard {
    pub id: Uuid,
    pub email: String,
    pub error: Option<String>,
    pub sent: bool,
    /// What the card says about the free limit, for how far the audit got.
    pub limit: Limit,
    /// Turnstile's site key, when the form is gated.
    pub turnstile_site_key: Option<String>,
    /// "Continue with Google" is configured.
    pub google: bool,
}

impl UnlockCard {
    pub fn new(state: &AppState, crawl: &Crawl) -> UnlockCard {
        UnlockCard {
            id: crawl.id,
            email: String::new(),
            error: None,
            sent: false,
            limit: free_audit::limit(crawl),
            turnstile_site_key: state.config.turnstile.as_ref().map(|t| t.site_key.clone()),
            google: state.config.google.is_some(),
        }
    }
}

#[derive(Template)]
#[template(path = "quick/page.html")]
pub struct ReportPage {
    pub main: MainView,
    pub unlock: UnlockCard,
    pub umami: Option<UmamiConfig>,
}

#[derive(Template)]
#[template(path = "quick/live.html")]
pub struct MainPartial {
    pub main: MainView,
    pub unlock: UnlockCard,
}

#[derive(Template)]
#[template(path = "quick/unlock_form.html")]
pub struct UnlockPartial {
    pub unlock: UnlockCard,
}

/// The reader's place in the queue as a sentence. Position 1 is next.
fn line_text(position: Option<i64>) -> Option<String> {
    match position? {
        n if n <= 1 => Some("You're next in line.".to_owned()),
        n => Some(format!("You're #{n} in line.")),
    }
}

async fn main_view(state: &AppState, audit: &Audit) -> Result<MainView, AppError> {
    let crawl = &audit.crawl;
    let rows = if crawl.status == CrawlStatus::Running {
        crawls::newest_live_rows(
            &state.pool,
            crawl.id,
            LiveFilter::All,
            free_audit::ROWS_SHOWN,
        )
        .await?
    } else {
        Vec::new()
    };
    let (examples, elements) = if crawl.status == CrawlStatus::Done {
        let failing: Vec<CheckId> = crawl
            .summary()
            .map(|s| known_counts(&s).into_iter().map(|c| c.0).collect())
            .unwrap_or_default();
        let examples = codoseo_store::explorer::example_urls(
            &state.pool,
            crawl.id,
            &failing,
            URLS_SHOWN as i64,
        )
        .await?;
        // The elements behind the failing accessibility checks, as the site audit shows them.
        let elements = if failing.iter().any(|c| c.is_accessibility()) {
            codoseo_store::explorer::a11y_examples(
                &state.pool,
                crawl.id,
                crate::routes::audit_a11y::ELEMENT_PAGES,
            )
            .await?
        } else {
            HashMap::new()
        };
        (examples, elements)
    } else {
        (HashMap::new(), HashMap::new())
    };
    let mut view = build_main(audit, &rows, &examples, &elements);
    view.icon = codoseo_store::sites::icon_version(&state.pool, audit.site_id)
        .await?
        .map(|v| format!("/audit/{}/icon?v={v}", crawl.id));
    if view.polling && !view.running {
        view.line = line_text(quick::queue_position(&state.pool, crawl.id).await?);
    }
    if crawl.status == CrawlStatus::Done && view.free.is_some() {
        // A no-signup audit keeps its access report with the crawl, not in `ai_reports`.
        let reach = match crawl.access_report() {
            Some(report) => {
                let intent = codoseo_store::geo::get_intent(&state.pool, audit.site_id).await?;
                let refused = crawl.summary().and_then(|s| match s.stop_reason {
                    codoseo_core::output::StopReason::Blocked(why) => Some(why),
                    _ => None,
                });
                Some(Box::new(
                    reach::build(&audit.domain, "", &report, &intent)
                        .with_crawl_result(refused.as_deref()),
                ))
            }
            None => None,
        };
        view.share = Some(Share::new(
            &state.config.base_url,
            crawl.id,
            &audit.domain,
            crawl.overall_score,
        ));
        view.graphs = Some(Graphs {
            map_src: format!("/audit/{}/graph.json", crawl.id),
            map_page: format!("/audit/{}/page.json", crawl.id),
            reach,
        });
    }
    Ok(view)
}

fn build_main(
    audit: &Audit,
    rows: &[LiveRow],
    examples: &HashMap<CheckId, Vec<String>>,
    elements: &crate::routes::audit_a11y::A11yExamples,
) -> MainView {
    let crawl = &audit.crawl;
    let mut view = MainView {
        initial: audit
            .domain
            .trim_start_matches("www.")
            .chars()
            .next()
            .map(|c| c.to_ascii_uppercase().to_string())
            .unwrap_or_default(),
        icon: None,
        id: crawl.id,
        domain: audit.domain.clone(),
        start_url: start_page(&audit.start_url, &audit.domain),
        polling: false,
        running: false,
        pages_done: 0,
        line: None,
        free: None,
        notice: None,
        graphs: None,
        share: None,
    };
    let free = || {
        FreeView::build(FreeInput {
            crawl,
            origin: &audit.start_url,
            rows,
            examples,
            elements,
            now: OffsetDateTime::now_utc(),
        })
    };
    match crawl.status {
        CrawlStatus::Queued | CrawlStatus::Running => {
            view.polling = true;
            view.running = crawl.status == CrawlStatus::Running;
            view.pages_done = crawl.progress().map_or(0, |p| p.pages_done);
            view.free = Some(free());
        }
        CrawlStatus::Failed | CrawlStatus::Done => {
            view.notice = no_report_notice(crawl);
            if view.notice.is_none() && crawl.summary().is_some() && crawl.health_score.is_some() {
                view.free = Some(free());
            }
        }
    }
    view
}

/// Why an ended audit has no score to show: it failed, its robots.txt blocks crawlers, or it
/// found no pages. `None` while it is waiting or running, and when it has a report. The website
/// and the no-key MCP tools say the same thing.
pub(crate) fn no_report_notice(crawl: &Crawl) -> Option<Notice> {
    match crawl.status {
        CrawlStatus::Queued | CrawlStatus::Running => None,
        CrawlStatus::Failed => Some(failure_notice(crawl.failure_reason.as_deref())),
        CrawlStatus::Done => match (crawl.summary(), crawl.health_score) {
            (Some(summary), Some(_)) if summary.report_summary.pages > 0 => None,
            (Some(summary), _) if matches!(summary.stop_reason, StopReason::RobotsBlocked) => {
                Some(Notice {
                    title: "This site's robots.txt blocks crawlers",
                    message: "Its robots.txt forbids crawling the whole site, so CodoSEObot \
                              stayed out, as it always does. If you own the site and want an \
                              audit, allow CodoSEObot in robots.txt and try again."
                        .to_owned(),
                })
            }
            _ => Some(Notice {
                title: "We found nothing to audit",
                message: "The crawl finished without finding any pages. Check the address \
                          and try again."
                    .to_owned(),
            }),
        },
    }
}

/// The start URL when it is more than `https://{domain}/`.
fn start_page(start_url: &str, domain: &str) -> Option<String> {
    (start_url != format!("https://{domain}/")).then(|| start_url.to_owned())
}

fn failure_notice(reason: Option<&str>) -> Notice {
    let reason = reason.unwrap_or_default();
    if reason.starts_with(codoseo_core::output::BLOCKED_REASON_PREFIX) {
        Notice {
            title: "This site blocked our crawler",
            message: "It answered our requests with errors or a challenge page, so we couldn't \
                      audit it. If you own the site, allow CodoSEObot (see the bot page) and \
                      try again."
                .to_owned(),
        }
    } else if reason.starts_with(codoseo_core::output::UNREACHABLE_REASON_PREFIX) {
        Notice {
            title: "We couldn't reach this site",
            message: "It didn't answer, or the address doesn't exist. Check the address and \
                      that the site is online, then try again."
                .to_owned(),
        }
    } else if reason.contains("address not allowed") {
        Notice {
            title: "That address can't be audited",
            message: "It is private or internal, so we can't audit it.".to_owned(),
        }
    } else {
        Notice {
            title: "Something went wrong",
            message: "An unexpected error happened on our side. Try again in a moment.".to_owned(),
        }
    }
}

/// Headers the public report always carries: it is for one visitor, not for search engines.
fn report_headers() -> [(HeaderName, &'static str); 2] {
    [
        (header::CACHE_CONTROL, "no-store"),
        (HeaderName::from_static("x-robots-tag"), "noindex, nofollow"),
    ]
}

async fn report(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Response, AppError> {
    let audit = load(&state, &id).await?;
    let page = ReportPage {
        main: main_view(&state, &audit).await?,
        unlock: UnlockCard::new(&state, &audit.crawl),
        umami: state.config.umami.clone(),
    };
    Ok((report_headers(), html(&page)?).into_response())
}

/// The audited site's icon, as the audit's crawl found it.
async fn icon(State(state): State<AppState>, Path(id): Path<String>) -> Result<Response, AppError> {
    let audit = load(&state, &id).await?;
    let (content_type, bytes) = codoseo_store::sites::icon(&state.pool, audit.site_id)
        .await?
        .ok_or(AppError::NotFound)?;
    Ok(crate::render::icon_response(content_type, bytes))
}

/// A finished audit, for its bubble map's data: a 404 before it is done.
async fn finished(state: &AppState, raw_id: &str) -> Result<Audit, AppError> {
    let audit = load(state, raw_id).await?;
    if audit.crawl.status != CrawlStatus::Done {
        return Err(AppError::NotFound);
    }
    Ok(audit)
}

/// The audit's link graph, as the site graph's `data.json`.
async fn graph_data(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Response, AppError> {
    let audit = finished(&state, &id).await?;
    let data = trees::crawl_data(&state.pool, audit.crawl.id).await?;
    Ok((report_headers(), Json(data)).into_response())
}

/// One page of the audit's link graph, as the site graph's `page.json`.
async fn graph_page(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(params): Query<PageParams>,
) -> Result<Response, AppError> {
    let audit = finished(&state, &id).await?;
    let info = trees::crawl_page(&state.pool, audit.crawl.id, &params.h).await?;
    Ok((report_headers(), Json(info)).into_response())
}

async fn live(State(state): State<AppState>, Path(id): Path<String>) -> Result<Response, AppError> {
    let audit = load(&state, &id).await?;
    let main = main_view(&state, &audit).await?;
    // The coverage card is part of the block; its sign-in form keeps itself (`hx-preserve`).
    let unlock = UnlockCard::new(&state, &audit.crawl);
    let part = MainPartial { main, unlock };
    Ok((report_headers(), html(&part)?).into_response())
}

#[derive(Deserialize)]
pub struct UnlockForm {
    email: String,
    /// Added to the form by Cloudflare's Turnstile script.
    #[serde(rename = "cf-turnstile-response", default)]
    turnstile: Option<String>,
}

async fn unlock(
    State(state): State<AppState>,
    hx: Hx,
    Path(id): Path<String>,
    ClientIp(ip): ClientIp,
    Form(form): Form<UnlockForm>,
) -> Result<Response, AppError> {
    let audit = load(&state, &id).await?;
    let mut card = UnlockCard::new(&state, &audit.crawl);
    card.email = form.email.trim().to_owned();

    let mut status = StatusCode::OK;
    match email::parse(&form.email) {
        None => card.error = Some("That doesn't look like an email address.".to_owned()),
        Some(address) if abuse::is_disposable(address) => {
            card.error = Some(
                "Please use a permanent email address. Throwaway inboxes can't keep your \
                 report or your alerts."
                    .to_owned(),
            );
        }
        Some(address) => {
            let address = address.to_owned();
            // Cloudflare is only asked once the address is worth an email.
            let verdict =
                turnstile::verify(&state, Action::Unlock, form.turnstile.as_deref(), ip).await;
            if let Some((code, message)) = magic::turnstile_text(verdict) {
                status = code;
                card.error = Some(message.to_owned());
                card.email = address;
                return finish(&state, hx, &audit, status, card).await;
            }
            let outcome = magic::issue_link(
                &state,
                &address,
                "/app",
                Some(AuditLink {
                    crawl_id: audit.crawl.id,
                    domain: &audit.domain,
                    audit: report_audit(&audit.crawl),
                }),
                ip,
            )
            .await?;
            match outcome {
                LinkOutcome::Sent => {
                    events::record(
                        &state.pool,
                        EventKind::EmailGiven,
                        None,
                        Some(audit.site_id),
                        Some(json!({ "crawl_id": audit.crawl.id })),
                    )
                    .await?;
                    card.sent = true;
                }
                LinkOutcome::Throttled(slot) => {
                    status = StatusCode::TOO_MANY_REQUESTS;
                    card.error = Some(magic::throttle_text(slot).to_owned());
                }
                LinkOutcome::Blocked => card.error = Some(magic::blocked_text()),
            }
            card.email = address;
        }
    }
    finish(&state, hx, &audit, status, card).await
}

/// The unlock form's answer: the card alone for htmx, the whole report page otherwise.
async fn finish(
    state: &AppState,
    hx: Hx,
    audit: &Audit,
    status: StatusCode,
    card: UnlockCard,
) -> Result<Response, AppError> {
    if hx.request {
        return Ok((status, html(&UnlockPartial { unlock: card })?).into_response());
    }
    let page = ReportPage {
        main: main_view(state, audit).await?,
        unlock: card,
        umami: state.config.umami.clone(),
    };
    Ok((status, report_headers(), html(&page)?).into_response())
}

/// What the report email says about the audit: pages, scores once done, and the fix count.
fn report_audit(crawl: &Crawl) -> codoseo_notify::letters::Audit {
    let summary = crawl.summary();
    let done = crawl.status == CrawlStatus::Done;
    codoseo_notify::letters::Audit {
        pages: summary
            .as_ref()
            .map(|s| s.report_summary.pages)
            .or_else(|| crawl.live_progress().map(|l| l.progress.pages_done))
            .unwrap_or(0),
        scores: match (
            done,
            crawl.overall_score,
            crawl.geo_score,
            crawl.health_score,
        ) {
            (true, Some(o), Some(g), Some(s)) => Some([o, g, s]),
            _ => None,
        },
        fixes: if done {
            free_audit::fix_words(crawl)
        } else {
            String::new()
        },
        more_pages: free_audit::limit(crawl).more_pages,
    }
}

/// After a sign-in link from an audit is used: gives the account the audited site (see
/// [`quick::claim`]) and returns where to send them.
pub async fn attach_after_login(
    state: &AppState,
    account: &Account,
    audit_id: Uuid,
    headers: &HeaderMap,
) -> Result<String, AppError> {
    let claim_hashes: Vec<Vec<u8>> = claim_tokens(headers)
        .iter()
        .map(|t| session::hash(t))
        .collect();
    let limits = PlanLimits::for_plan(account.plan);
    let outcome = quick::claim(
        &state.pool,
        account.id,
        audit_id,
        &claim_hashes,
        limits.max_sites.map(i64::from),
        FIRST_CRAWL_PRIORITY,
        schedule_for(account.plan),
    )
    .await?;
    let (how, site) = match outcome {
        ClaimOutcome::Attached(s) => ("attached", Some(s)),
        ClaimOutcome::Created(s) => ("created", Some(s)),
        ClaimOutcome::Existing(s) => ("existing", Some(s)),
        ClaimOutcome::LimitReached(s) => ("limit", s),
        ClaimOutcome::NotFound => ("expired", None),
    };
    if matches!(how, "attached" | "created")
        && let Some(s) = &site
    {
        super::settings_alerts::default_rules_for_site(state, account.id, s.id).await;
    }
    events::record(
        &state.pool,
        EventKind::LinkClicked,
        Some(account.id),
        site.as_ref().map(|s| s.id),
        Some(json!({ "crawl_id": audit_id, "outcome": how })),
    )
    .await?;
    Ok(match site {
        Some(s) => format!("/s/{}/audit", s.id),
        None => "/app".to_owned(),
    })
}
