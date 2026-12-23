//! `/s/{site}/list-checks`: check a list of URLs ("list mode"). The owner pastes or uploads
//! addresses, usually the old ones after a migration or redesign, and the worker fetches exactly
//! those, following each one's redirects and no link on any page. The results say in plain words
//! where each address ends up.
//!
//! A list check is not a crawl and is kept apart from crawls everywhere
//! ([`codoseo_store::list_checks`]): it never becomes the latest crawl, and nothing reads it but
//! these screens.
//!
//! - `GET /s/{site}/list-checks`: the form and the site's recent list checks.
//! - `POST /s/{site}/list-checks/preview`: reads the pasted text or the uploaded file (bounded,
//!   text only, never stored). Lines it can't take are shown back with the reason before anything
//!   starts; when every line is taken, the check starts at once.
//! - `POST /s/{site}/list-checks`: starts a check of the addresses the preview took.
//! - `GET /s/{site}/list-checks/{id}`: the results, or how far it has got while it runs.
//! - `GET /s/{site}/list-checks/{id}/export.csv`: the results as CSV.
//!
//! In the hosted app only addresses on the site's own hosts are taken (the same host rules as its
//! crawl scope), since its access settings and politeness are tied to them. Its paths to skip and
//! keep to do not apply: the owner listed these exact addresses, and each is fetched as listed
//! (no query parameter stripped). A list check counts as a manual crawl against the plan's allowance,
//! and the cloud caps how many an account starts in an hour and a day.

use askama::Template;
use axum::Router;
use axum::extract::{DefaultBodyLimit, Multipart, Path, Query, State};
use axum::http::{HeaderName, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use codoseo_core::list_check::{CSV_COLUMNS, ListResult, ListSummary, Verdict, indexability_words};
use codoseo_core::page::Indexability;
use codoseo_core::plan::PlanLimits;
use codoseo_crawler::list::{InputKind, ListRules, MAX_URL_LEN, ParsedList, Rejection, parse_list};
use codoseo_crawler::scope::SiteScope;
use codoseo_store::crawls::ManualWindow;
use codoseo_store::list_checks::{self, CapWindow, ListCheck, ListStatus, StartCaps, StartOutcome};
use codoseo_store::sites::Site;
use serde::Deserialize;
use time::OffsetDateTime;
use url::Url;
use uuid::Uuid;

use crate::auth::{CurrentUser, load_site};
use crate::config::Mode;
use crate::crawl_policy::{allowance_phrase, plan_name, until};
use crate::error::AppError;
use crate::fmt;
use crate::layout::{Screen, Shell};
use crate::render::{Hx, html};
use crate::routes::audit::site_id;
use crate::routes::exports::file_name;
use crate::routes::exports::table::{Cell, Row, csv_chunk};
use crate::state::AppState;

/// The most addresses one list check takes, whatever the plan.
pub const HARD_MAX_URLS: u32 = 2_000;
/// The largest upload, and the most pasted text, read.
pub const MAX_INPUT_BYTES: usize = 512 * 1024;
/// The whole request, both fields and the form's framing: a larger body is refused before it is
/// read.
pub(crate) const MAX_BODY_BYTES: usize = 2 * MAX_INPUT_BYTES + 64 * 1024;
/// The most text Start takes: what the preview can hand it, [`HARD_MAX_URLS`] normalised
/// addresses of up to [`MAX_URL_LEN`] characters each, one per line. Percent-encoding can make
/// that larger than the raw input the preview read.
const MAX_START_TEXT: usize = HARD_MAX_URLS as usize * (MAX_URL_LEN + 1);
/// Start's whole request: the text form-encoded (at most three bytes a character) and framing.
const MAX_START_BODY: usize = 3 * MAX_START_TEXT + 64 * 1024;
/// Rejected lines listed one by one in the preview; the rest are counted.
const SHOWN_REJECTED: usize = 200;
/// List checks the history shows: every one a site keeps.
const HISTORY: i64 = list_checks::KEEP_PER_SITE;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/s/{site}/list-checks", get(index).post(start))
        .route(
            "/s/{site}/list-checks/preview",
            post(preview).layer(DefaultBodyLimit::max(MAX_BODY_BYTES)),
        )
        .route("/s/{site}/list-checks/{id}", get(results))
        .route("/s/{site}/list-checks/{id}/export.csv", get(export))
        .route("/s/{site}/list-checks/{id}/cancel", post(cancel))
}

/// One line the preview didn't take.
pub struct RejectedView {
    pub line: usize,
    pub text: String,
    pub reason: &'static str,
    /// What to do about it, or what it repeats.
    pub hint: String,
}

/// What the preview made of the input.
pub struct PreviewView {
    /// `238 addresses ready to check`.
    pub ready: String,
    /// `Check 238 addresses`.
    pub start_label: String,
    pub accepted: usize,
    /// The addresses taken, one per line, posted back by Start.
    pub accepted_text: String,
    /// `3 lines can't be checked` and the counts by reason.
    pub rejected_title: String,
    pub rejected_counts: Vec<String>,
    pub rejected: Vec<RejectedView>,
    /// Rejected lines past those listed.
    pub rejected_more: usize,
    /// What starting it costs on a plan with a limited allowance, said before it starts:
    /// `This uses your 1 manual crawl for this week. You can run another on Dec 9.`
    pub confirm: Option<String>,
    /// Start is offered (the allowance is not used up).
    pub can_start: bool,
}

/// One list check in the history, or the one in flight.
pub struct HistoryRow {
    pub href: String,
    /// `2h ago`
    pub when: String,
    /// `Dec 2, 14:05 UTC`
    pub when_full: String,
    /// `queued`, `running`, `done`, `failed`, for the dot.
    pub state: &'static str,
    pub badge_class: &'static str,
    pub label: &'static str,
    /// `240 addresses`
    pub urls: String,
    /// `212 land on a live page · 20 broken`, or the failure reason.
    pub detail: String,
}

#[derive(Template)]
#[template(path = "list_checks/index.html")]
pub struct ListIndexPage {
    pub shell: Shell,
    pub base: String,
    pub domain: String,
    /// `500`: the most addresses one check takes on this plan.
    pub cap: String,
    pub max_kb: usize,
    /// The plan's manual allowance, which a list check uses.
    pub allowance: Option<String>,
    /// The textarea's text, after an error.
    pub text: String,
    pub error: Option<String>,
    pub preview: Option<PreviewView>,
    pub active: Option<HistoryRow>,
    pub history: Vec<HistoryRow>,
    /// List checks a site keeps.
    pub keep: i64,
}

/// The progress card of a list check in flight, polled every 2 s; the page reloads when it ends.
#[derive(Template)]
#[template(path = "list_checks/status.html")]
pub struct StatusCard {
    pub poll_url: String,
    /// Where Cancel posts; `None` once a cancel was asked for.
    pub cancel_url: Option<String>,
    /// `queued` or `running`.
    pub state: &'static str,
    pub title: String,
    pub detail: String,
    /// 0 to 100.
    pub pct: u32,
}

/// One filter above the results.
pub struct FilterChip {
    pub label: String,
    pub count: String,
    pub href: String,
    pub active: bool,
    pub tone: &'static str,
}

/// One listed address in the results.
pub struct ResultRow {
    pub n: i32,
    pub url: String,
    pub verdict: String,
    /// `ok`, `warn`, `err`.
    pub tone: &'static str,
    /// The final status, or empty when no response came.
    pub status: String,
    pub status_tone: &'static str,
    /// Each redirect `(status, url)`, then the final response, when it redirected.
    pub hops: Vec<(String, String)>,
    /// Where it ended, when that is not the address itself.
    pub final_url: Option<String>,
    /// A final response came.
    pub answered: bool,
    /// `Yes`, or why not; empty without a final page.
    pub indexable: String,
    pub indexable_ok: bool,
    /// `3`, or empty when the final page was not fetched as HTML.
    pub issues: String,
    /// The failing checks' slugs, for the tooltip.
    pub issues_title: String,
    pub note: Option<String>,
}

#[derive(Template)]
#[template(path = "list_checks/results.html")]
pub struct ListResultsPage {
    pub shell: Shell,
    pub base: String,
    pub domain: String,
    pub id: Uuid,
    /// `Dec 2, 14:05 UTC`
    pub started: String,
    pub urls: String,
    pub status: Option<StatusCard>,
    pub failure: Option<String>,
    /// Why a cancelled check has fewer results, or none.
    pub notice: Option<String>,
    /// The summary line, once done.
    pub summary: Option<String>,
    pub filters: Vec<FilterChip>,
    /// The filter's name when one is on.
    pub filtered: Option<String>,
    pub rows: Vec<ResultRow>,
}

fn base_of(site: &Site) -> String {
    format!("/s/{}", site.id)
}

/// The most addresses one check takes for `user`: the plan's page cap, at most
/// [`HARD_MAX_URLS`].
fn cap_for(user: &CurrentUser) -> u32 {
    PlanLimits::for_plan(user.account.plan)
        .max_pages
        .unwrap_or(HARD_MAX_URLS)
        .min(HARD_MAX_URLS)
}

/// What the site's list may hold: its own hosts (with its subdomain setting), up to the cap. The
/// crawl settings' paths to skip and keep to do not apply: the list is explicit.
async fn rules_for(
    state: &AppState,
    user: &CurrentUser,
    site: &Site,
) -> Result<(ListRules, bool), AppError> {
    let start = Url::parse(&site.start_url).map_err(AppError::internal)?;
    let settings = codoseo_store::sites::crawl_settings(&state.pool, user.id(), site.id)
        .await?
        .unwrap_or_default();
    Ok((
        ListRules {
            scope: Some(SiteScope::new(&start).with_subdomains(settings.subdomains)),
            base: Some(start),
            max_urls: cap_for(user) as usize,
        },
        settings.subdomains,
    ))
}

async fn index(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(site): Path<String>,
) -> Result<Response, AppError> {
    let site = load_site(&state, &user, site_id(&site)?).await?;
    render_index(&state, &user, &site, String::new(), None, None).await
}

async fn render_index(
    state: &AppState,
    user: &CurrentUser,
    site: &Site,
    text: String,
    error: Option<String>,
    preview: Option<PreviewView>,
) -> Result<Response, AppError> {
    let base = base_of(site);
    let checks = list_checks::history(&state.pool, site.id, HISTORY).await?;
    let now = OffsetDateTime::now_utc();
    let active = checks
        .iter()
        .find(|c| c.is_active())
        .map(|c| history_row(&base, c, now));
    let history = checks
        .iter()
        .filter(|c| !c.is_active())
        .map(|c| history_row(&base, c, now))
        .collect();
    let shell = Shell::load(state, user, Some(site), Screen::ListChecks).await?;
    Ok(html(&ListIndexPage {
        shell,
        base,
        domain: site.domain.clone(),
        cap: fmt::thousands(cap_for(user)),
        max_kb: MAX_INPUT_BYTES / 1024,
        allowance: allowance_note(state, site, user).await?,
        text,
        error,
        preview,
        active,
        history,
        keep: list_checks::KEEP_PER_SITE,
    })?
    .into_response())
}

/// `A list check counts as a manual crawl. Free plan: 1 manual crawl a week · available now`;
/// `None` on plans without an allowance.
async fn allowance_note(
    state: &AppState,
    site: &Site,
    user: &CurrentUser,
) -> Result<Option<String>, AppError> {
    let plan = user.account.plan;
    let allowance = PlanLimits::for_plan(plan).manual_crawls;
    let (Some(window), Some(phrase)) = (
        ManualWindow::for_allowance(allowance),
        allowance_phrase(allowance),
    ) else {
        return Ok(None);
    };
    let now = OffsetDateTime::now_utc();
    let since = now - window.window;
    let used = codoseo_store::crawls::manual_count_since(&state.pool, site.id, since).await?;
    let when = if used < window.max {
        "available now".to_owned()
    } else {
        let oldest = codoseo_store::crawls::oldest_manual_since(&state.pool, site.id, since)
            .await?
            .unwrap_or(now);
        format!("next one available {}", until(oldest + window.window - now))
    };
    Ok(Some(format!(
        "A list check counts as a manual crawl. {} plan: {phrase} · {when}",
        plan_name(plan)
    )))
}

/// On a plan whose manual crawls are limited: what starting a list check costs, in plain words,
/// and whether one is available now. `None` when the plan has no limit (it starts at once).
async fn allowance_cost(
    state: &AppState,
    site: &Site,
    user: &CurrentUser,
) -> Result<Option<(String, bool)>, AppError> {
    let plan = user.account.plan;
    let allowance = PlanLimits::for_plan(plan).manual_crawls;
    let Some(window) = ManualWindow::for_allowance(allowance) else {
        return Ok(None);
    };
    let per = if window.window >= time::Duration::days(7) {
        "week"
    } else {
        "day"
    };
    let now = OffsetDateTime::now_utc();
    let since = now - window.window;
    let used = codoseo_store::crawls::manual_count_since(&state.pool, site.id, since).await?;
    if used >= window.max {
        let oldest = codoseo_store::crawls::oldest_manual_since(&state.pool, site.id, since)
            .await?
            .unwrap_or(now);
        return Ok(Some((
            format!(
                "A list check counts as a manual crawl, and your {} plan's are used up for this \
                 {per}. The next one is available {}.",
                plan_name(plan),
                until(oldest + window.window - now)
            ),
            false,
        )));
    }
    let text = if window.max == 1 {
        format!(
            "This uses your 1 manual crawl for this {per}. You can run another on {}.",
            fmt::date(now + window.window)
        )
    } else {
        let left = window.max - used - 1;
        format!(
            "This uses 1 of your {} manual crawls a {per}; {left} left after this.",
            window.max
        )
    };
    Ok(Some((text, true)))
}

fn history_row(base: &str, c: &ListCheck, now: OffsetDateTime) -> HistoryRow {
    let (state, badge_class, label) = match c.status {
        ListStatus::Queued => ("queued", "t-warn", "Waiting"),
        ListStatus::Running => ("running", "t-muted", "Checking"),
        ListStatus::Done => ("done", "t-ok", "Done"),
        ListStatus::Failed => ("failed", "t-err", "Failed"),
        ListStatus::Cancelled => ("cancelled", "t-muted", "Cancelled"),
    };
    let detail = match (&c.status, &c.summary, &c.progress) {
        (ListStatus::Done | ListStatus::Cancelled, Some(s), _) => short_summary(s),
        (ListStatus::Failed | ListStatus::Cancelled, _, _) => {
            c.failure_reason.clone().unwrap_or_default()
        }
        (ListStatus::Running, _, Some(p)) => format!(
            "{} of {} checked",
            fmt::thousands(p.done),
            fmt::thousands(p.total)
        ),
        _ => String::new(),
    };
    let n = c.url_count;
    HistoryRow {
        href: format!("{base}/list-checks/{}", c.id),
        when: fmt::ago_from(c.created_at, now),
        when_full: fmt::datetime(c.created_at),
        state,
        badge_class,
        label,
        urls: format!(
            "{} address{}",
            fmt::thousands(n),
            if n == 1 { "" } else { "es" }
        ),
        detail,
    }
}

/// `212 live · 20 broken · 8 chains` for the history.
fn short_summary(s: &ListSummary) -> String {
    let mut parts = vec![format!("{} live", fmt::thousands(s.live()))];
    let broken = s.count(Verdict::Broken) + s.count(Verdict::RedirectsToError);
    if broken > 0 {
        parts.push(format!("{} broken", fmt::thousands(broken)));
    }
    let chains = s.count(Verdict::RedirectChain);
    if chains > 0 {
        parts.push(format!(
            "{} chain{}",
            fmt::thousands(chains),
            if chains == 1 { "" } else { "s" }
        ));
    }
    // Chains are among the live ones.
    let other = s.total.saturating_sub(s.live() + broken);
    if other > 0 {
        parts.push(format!("{} other", fmt::thousands(other)));
    }
    parts.join(" · ")
}

/// What the form sent: pasted text and an uploaded file, at most one of them.
pub(crate) struct Input {
    pub(crate) text: String,
    pub(crate) file: Option<(String, InputKind)>,
}

/// Why a form could not be read: most often a body past [`MAX_BODY_BYTES`], cut off unread.
fn unreadable() -> String {
    format!(
        "The list could not be read. A pasted list or a file can be up to {} KB.",
        MAX_INPUT_BYTES / 1024
    )
}

/// Reads a field up to `MAX_INPUT_BYTES`, refusing past it without reading the rest.
async fn read_bounded(
    field: &mut axum::extract::multipart::Field<'_>,
    what: &str,
) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    while let Some(chunk) = field.chunk().await.map_err(|_| unreadable())? {
        if bytes.len() + chunk.len() > MAX_INPUT_BYTES {
            return Err(format!(
                "The {what} is over {} KB. Split the list and check it in parts.",
                MAX_INPUT_BYTES / 1024
            ));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

/// Text only: UTF-8 with no NUL byte (a spreadsheet or an image is not a list).
fn as_text(bytes: Vec<u8>, what: &str) -> Result<String, String> {
    let text = String::from_utf8(bytes).map_err(|_| {
        format!("The {what} isn't plain text. Save it as a .txt or .csv file and try again.")
    })?;
    if text.contains('\0') {
        return Err(format!(
            "The {what} isn't plain text. Save it as a .txt or .csv file and try again."
        ));
    }
    Ok(text)
}

pub(crate) async fn read_input(mut multipart: Multipart) -> Result<Input, String> {
    let mut input = Input {
        text: String::new(),
        file: None,
    };
    while let Some(mut field) = multipart.next_field().await.map_err(|_| unreadable())? {
        match field.name() {
            Some("urls") => {
                let bytes = read_bounded(&mut field, "pasted list").await?;
                input.text = as_text(bytes, "pasted list")?;
            }
            Some("file") => {
                let name = field.file_name().unwrap_or_default().to_ascii_lowercase();
                let bytes = read_bounded(&mut field, "file").await?;
                if bytes.is_empty() && name.is_empty() {
                    // No file chosen.
                    continue;
                }
                let ext = name.rsplit_once('.').map(|(_, e)| e.to_owned());
                let kind = match ext.as_deref() {
                    Some("csv") => InputKind::Csv,
                    Some("txt" | "text" | "tsv" | "list") | None => InputKind::Lines,
                    Some(_) => {
                        return Err("Upload a .txt or .csv file, or paste the list.".to_owned());
                    }
                };
                input.file = Some((as_text(bytes, "file")?, kind));
            }
            _ => {}
        }
    }
    Ok(input)
}

/// The preview of what `parsed` took and didn't.
fn preview_of(parsed: &ParsedList, domain: &str, cap: u32, subdomains: bool) -> PreviewView {
    let accepted = parsed.urls.len();
    let total_rejected = parsed.rejected_total();
    let lines = |n: usize| {
        if n == 1 {
            "1 line".to_owned()
        } else {
            format!("{} lines", fmt::thousands(n as i64))
        }
    };
    let rejected = parsed
        .rejected
        .iter()
        .take(SHOWN_REJECTED)
        .map(|r| RejectedView {
            line: r.line,
            text: r.text.clone(),
            reason: r.why.reason(),
            hint: hint(r.why, r.first_line, domain, cap, subdomains),
        })
        .collect::<Vec<_>>();
    let rejected_more = total_rejected - rejected.len();
    PreviewView {
        ready: match accepted {
            0 => "No address to check".to_owned(),
            1 => "1 address ready to check".to_owned(),
            n => format!("{} addresses ready to check", fmt::thousands(n as i64)),
        },
        start_label: match accepted {
            1 => "Check 1 address".to_owned(),
            n => format!("Check {} addresses", fmt::thousands(n as i64)),
        },
        accepted,
        accepted_text: parsed
            .urls
            .iter()
            .map(Url::as_str)
            .collect::<Vec<_>>()
            .join("\n"),
        rejected_title: format!("{} can't be checked", lines(total_rejected)),
        rejected_counts: parsed
            .counts
            .iter()
            .map(|(why, n)| format!("{}: {}", why.reason(), fmt::thousands(*n as i64)))
            .collect(),
        rejected,
        rejected_more,
        confirm: None,
        can_start: accepted > 0,
    }
}

fn hint(why: Rejection, first: Option<usize>, domain: &str, cap: u32, subdomains: bool) -> String {
    match why {
        Rejection::NotThisSite if subdomains => {
            format!("Only addresses on {domain} and its subdomains can be checked here")
        }
        Rejection::NotThisSite => format!("Only addresses on {domain} can be checked here"),
        Rejection::NotAWebAddress => "Start it with / or https://".to_owned(),
        Rejection::Duplicate => match first {
            Some(line) => format!("Same address as line {line}"),
            None => "Already in the list".to_owned(),
        },
        Rejection::OverTheLimit => format!(
            "One check takes up to {} addresses on your plan",
            fmt::thousands(cap)
        ),
        Rejection::NoBase => "Start it with / or https://".to_owned(),
    }
}

async fn preview(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(site): Path<String>,
    multipart: Multipart,
) -> Result<Response, AppError> {
    let site = load_site(&state, &user, site_id(&site)?).await?;
    let _slot = match before_reading(&state, &user, &site).await? {
        Ok(slot) => slot,
        Err(response) => return Ok(response),
    };
    let input = match read_input(multipart).await {
        Ok(input) => input,
        Err(e) => return render_index(&state, &user, &site, String::new(), Some(e), None).await,
    };
    let has_text = !input.text.trim().is_empty();
    let (text, kind) = match (has_text, input.file) {
        (true, Some(_)) => {
            return render_index(
                &state,
                &user,
                &site,
                input.text,
                Some("Paste a list or upload a file, not both. Nothing was checked.".to_owned()),
                None,
            )
            .await;
        }
        (_, Some(file)) => file,
        (true, None) => (input.text, InputKind::Lines),
        (false, None) => {
            return render_index(
                &state,
                &user,
                &site,
                String::new(),
                Some("Paste some addresses or choose a file first.".to_owned()),
                None,
            )
            .await;
        }
    };
    let (rules, subdomains) = rules_for(&state, &user, &site).await?;
    let parsed = parse_list(&text, kind, &rules);
    let confirm = allowance_cost(&state, &site, &user).await?;
    if parsed.rejected_total() == 0 && !parsed.urls.is_empty() && confirm.is_none() {
        return queue(&state, &user, &site, &parsed).await;
    }
    let mut view = preview_of(&parsed, &site.domain, cap_for(&user), subdomains);
    if let Some((text, available)) = confirm {
        view.confirm = Some(text);
        view.can_start &= available;
    }
    render_index(&state, &user, &site, String::new(), None, Some(view)).await
}

/// Start, from the preview: the addresses it took, checked again.
async fn start(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(site): Path<String>,
    body: axum::body::Body,
) -> Result<Response, AppError> {
    // Nothing of the body is read until the site is the user's and a start could go ahead.
    let site = load_site(&state, &user, site_id(&site)?).await?;
    let _slot = match before_reading(&state, &user, &site).await? {
        Ok(slot) => slot,
        Err(response) => return Ok(response),
    };
    let Ok(bytes) = axum::body::to_bytes(body, MAX_START_BODY).await else {
        return render_index(
            &state,
            &user,
            &site,
            String::new(),
            Some(unreadable()),
            None,
        )
        .await;
    };
    let urls = url::form_urlencoded::parse(&bytes)
        .find(|(k, _)| k == "urls")
        .map(|(_, v)| v.into_owned())
        .unwrap_or_default();
    drop(bytes);
    if urls.len() > MAX_START_TEXT {
        return render_index(
            &state,
            &user,
            &site,
            String::new(),
            Some(format!(
                "The list is longer than {} addresses can be. Split it and check it in parts.",
                fmt::thousands(HARD_MAX_URLS)
            )),
            None,
        )
        .await;
    }
    let (rules, subdomains) = rules_for(&state, &user, &site).await?;
    let parsed = parse_list(&urls, InputKind::Lines, &rules);
    if parsed.urls.is_empty() || parsed.rejected_total() > 0 {
        // The settings changed since the preview, or the form was edited: show it again.
        let view = preview_of(&parsed, &site.domain, cap_for(&user), subdomains);
        return render_index(&state, &user, &site, String::new(), None, Some(view)).await;
    }
    queue(&state, &user, &site, &parsed).await
}

/// The caps and the allowance a start of `user`'s runs under.
fn start_limits(state: &AppState, user: &CurrentUser) -> (StartCaps, Option<ManualWindow>) {
    let caps = match state.config.mode {
        Mode::Cloud => StartCaps::CLOUD,
        Mode::SelfHost => StartCaps::NONE,
    };
    let allowance = PlanLimits::for_plan(user.account.plan).manual_crawls;
    (caps, ManualWindow::for_allowance(allowance))
}

/// Why a start is refused, in plain words.
fn refusal_text(outcome: &StartOutcome, user: &CurrentUser) -> String {
    let plan = user.account.plan;
    let now = OffsetDateTime::now_utc();
    match outcome {
        StartOutcome::AccountCap { window, frees_at } => {
            let (n, per) = match window {
                CapWindow::Hour => (list_checks::STARTS_PER_HOUR, "an hour"),
                CapWindow::Day => (list_checks::STARTS_PER_DAY, "a day"),
            };
            format!(
                "An account can start {n} list checks {per}. The next one is available {}.",
                until(*frees_at - now)
            )
        }
        StartOutcome::LimitReached { frees_at } => {
            let allowance = PlanLimits::for_plan(plan).manual_crawls;
            let phrase = allowance_phrase(allowance).unwrap_or_else(|| "manual crawls".to_owned());
            format!(
                "A list check counts as a manual crawl, and your {} plan includes {phrase}. The \
                 next one is available {}.",
                plan_name(plan),
                until(*frees_at - now)
            )
        }
        _ => "A list check of this site is already under way. When it finishes, you can start \
              the next one."
            .to_owned(),
    }
}

/// Before any list is read: one of the account's few reading slots, and whether a start could
/// go ahead at all. `Err` is the response to send instead, without reading the body.
async fn before_reading(
    state: &AppState,
    user: &CurrentUser,
    site: &Site,
) -> Result<Result<ReadSlot, Response>, AppError> {
    let Some(slot) = reading_slot(user.id()) else {
        let page = render_index(
            state,
            user,
            site,
            String::new(),
            Some("Another list is being read for your account. Try again in a moment.".to_owned()),
            None,
        )
        .await?;
        return Ok(Err((StatusCode::TOO_MANY_REQUESTS, page).into_response()));
    };
    let (caps, allowance) = start_limits(state, user);
    match list_checks::precheck(&state.pool, user.id(), site.id, caps, allowance).await? {
        None => Ok(Ok(slot)),
        Some(StartOutcome::NotFound) => Err(AppError::NotFound),
        Some(refusal) => {
            let text = refusal_text(&refusal, user);
            Ok(Err(render_index(
                state,
                user,
                site,
                String::new(),
                Some(text),
                None,
            )
            .await?))
        }
    }
}

/// Lists being read (preview and Start) per account, in this process.
static READING: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<Uuid, usize>>> =
    std::sync::LazyLock::new(Default::default);
/// The most lists one account may have read at once.
pub const MAX_READS_PER_ACCOUNT: usize = 2;

/// One of an account's [`MAX_READS_PER_ACCOUNT`] slots, given back when dropped.
pub struct ReadSlot(Uuid);

impl Drop for ReadSlot {
    fn drop(&mut self) {
        let mut map = READING.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(n) = map.get_mut(&self.0) {
            *n -= 1;
            if *n == 0 {
                map.remove(&self.0);
            }
        }
    }
}

/// Takes one of the account's reading slots, if one is free.
#[doc(hidden)]
pub fn reading_slot(account: Uuid) -> Option<ReadSlot> {
    let mut map = READING.lock().unwrap_or_else(|e| e.into_inner());
    let n = map.entry(account).or_insert(0);
    if *n >= MAX_READS_PER_ACCOUNT {
        return None;
    }
    *n += 1;
    Some(ReadSlot(account))
}

/// Queues the check and goes to its page, or shows why it can't start.
async fn queue(
    state: &AppState,
    user: &CurrentUser,
    site: &Site,
    parsed: &ParsedList,
) -> Result<Response, AppError> {
    let (caps, allowance) = start_limits(state, user);
    let urls: Vec<String> = parsed.urls.iter().map(|u| u.as_str().to_owned()).collect();
    let outcome =
        list_checks::start(&state.pool, user.id(), site.id, &urls, caps, allowance).await?;
    let refusal = match outcome {
        StartOutcome::Queued(id) => {
            return Ok(Redirect::to(&format!("{}/list-checks/{id}", base_of(site))).into_response());
        }
        StartOutcome::NotFound => return Err(AppError::NotFound),
        other => refusal_text(&other, user),
    };
    // The list stays in the box, so nothing typed is lost.
    let text = urls.join("\n");
    render_index(state, user, site, text, Some(refusal), None).await
}

#[derive(Deserialize)]
struct ResultsQuery {
    verdict: Option<String>,
    /// `status`: only the progress card (its poll).
    part: Option<String>,
}

fn check_id(raw: &str) -> Result<Uuid, AppError> {
    raw.parse().map_err(|_| AppError::NotFound)
}

async fn load_check(
    state: &AppState,
    user: &CurrentUser,
    site: &str,
    id: &str,
) -> Result<(Site, ListCheck), AppError> {
    let site = load_site(state, user, site_id(site)?).await?;
    let check = list_checks::get(&state.pool, site.id, check_id(id)?)
        .await?
        .ok_or(AppError::NotFound)?;
    Ok((site, check))
}

fn status_card(base: &str, c: &ListCheck) -> Option<StatusCard> {
    let poll_url = format!("{base}/list-checks/{}?part=status", c.id);
    let cancel_url = (!c.cancel_requested).then(|| format!("{base}/list-checks/{}/cancel", c.id));
    match c.status {
        ListStatus::Queued => Some(StatusCard {
            poll_url,
            cancel_url,
            state: "queued",
            title: "Waiting for the checker".to_owned(),
            detail: "It starts as soon as the checker is free, and after any crawl of this site \
                     that is running."
                .to_owned(),
            pct: 0,
        }),
        ListStatus::Running => {
            let p = c.progress.unwrap_or_default();
            let total = if p.total == 0 {
                u32::try_from(c.url_count).unwrap_or(0)
            } else {
                p.total
            };
            Some(StatusCard {
                poll_url,
                state: "running",
                title: if c.cancel_requested {
                    "Stopping after the address being checked".to_owned()
                } else {
                    "Checking the addresses".to_owned()
                },
                cancel_url,
                detail: format!(
                    "{} of {} checked",
                    fmt::thousands(p.done),
                    fmt::thousands(total)
                ),
                pct: (p.done * 100).checked_div(total).unwrap_or(0).min(99),
            })
        }
        ListStatus::Done | ListStatus::Failed | ListStatus::Cancelled => None,
    }
}

async fn results(
    State(state): State<AppState>,
    user: CurrentUser,
    hx: Hx,
    Path((site, id)): Path<(String, String)>,
    Query(q): Query<ResultsQuery>,
) -> Result<Response, AppError> {
    let (site, check) = load_check(&state, &user, &site, &id).await?;
    let base = base_of(&site);
    let card = status_card(&base, &check);
    if q.part.as_deref() == Some("status") && hx.partial() {
        return Ok(match card {
            Some(card) => html(&card)?.into_response(),
            // It ended: the page reloads to show the results.
            None => (
                StatusCode::OK,
                [(
                    HeaderName::from_static("hx-refresh"),
                    HeaderValue::from_static("true"),
                )],
            )
                .into_response(),
        });
    }
    let verdict = q.verdict.as_deref().and_then(Verdict::from_slug);
    let has_results =
        matches!(check.status, ListStatus::Done | ListStatus::Cancelled) && check.summary.is_some();
    let rows = if has_results {
        list_checks::rows(&state.pool, check.id, verdict).await?
    } else {
        Vec::new()
    };
    let summary = check.summary.clone().filter(|_| has_results);
    let filters = summary
        .as_ref()
        .map(|s| filters(&base, check.id, s, verdict))
        .unwrap_or_default();
    let shell = Shell::load(&state, &user, Some(&site), Screen::ListChecks).await?;
    let n = check.url_count;
    Ok(html(&ListResultsPage {
        shell,
        base,
        domain: site.domain.clone(),
        id: check.id,
        started: fmt::datetime(check.created_at),
        urls: format!(
            "{} address{}",
            fmt::thousands(n),
            if n == 1 { "" } else { "es" }
        ),
        status: card,
        failure: (check.status == ListStatus::Failed)
            .then(|| check.failure_reason.clone().unwrap_or_default()),
        notice: (check.status == ListStatus::Cancelled).then(|| {
            if has_results {
                "You cancelled this list check. The addresses it had not reached are marked Not \
                 checked."
                    .to_owned()
            } else {
                check.failure_reason.clone().unwrap_or_default()
            }
        }),
        summary: summary.as_ref().map(ListSummary::line),
        filters,
        filtered: verdict.map(|v| v.filter_label().to_owned()),
        rows: rows.into_iter().filter_map(result_row).collect(),
    })?
    .into_response())
}

fn filters(base: &str, id: Uuid, s: &ListSummary, on: Option<Verdict>) -> Vec<FilterChip> {
    let href = format!("{base}/list-checks/{id}");
    let mut chips = vec![FilterChip {
        label: "All".to_owned(),
        count: fmt::thousands(s.total),
        href: href.clone(),
        active: on.is_none(),
        tone: "all",
    }];
    for v in Verdict::ALL {
        let n = s.count(v);
        if n == 0 {
            continue;
        }
        chips.push(FilterChip {
            label: v.filter_label().to_owned(),
            count: fmt::thousands(n),
            href: format!("{href}?verdict={}", v.slug()),
            active: on == Some(v),
            tone: v.tone(),
        });
    }
    chips
}

fn result_row(r: list_checks::ListRow) -> Option<ResultRow> {
    let res = r.result?;
    let mut hops: Vec<(String, String)> = res
        .hops
        .iter()
        .map(|h| (h.status.to_string(), h.url.clone()))
        .collect();
    if !hops.is_empty()
        && let (Some(url), Some(status)) = (&res.final_url, res.final_status)
    {
        hops.push((status.to_string(), url.clone()));
    }
    let status_tone = match res.final_status {
        Some(200..=299) => "ok",
        Some(300..=399) => "warn",
        Some(_) => "err",
        None => "none",
    };
    let (indexable, indexable_ok) = match res.indexability {
        Some(Indexability::Indexable) => ("Yes".to_owned(), true),
        Some(i) => {
            let why = indexability_words(i).trim_start_matches("Not indexable: ");
            let mut chars = why.chars();
            let why = chars
                .next()
                .map(|c| c.to_uppercase().chain(chars).collect())
                .unwrap_or_default();
            (why, false)
        }
        None => (String::new(), false),
    };
    let issues = res.issues.as_ref();
    Some(ResultRow {
        n: r.n,
        verdict: res.verdict_label(),
        tone: res.verdict.tone(),
        status: res.final_status.map(|s| s.to_string()).unwrap_or_default(),
        status_tone,
        final_url: res.final_url.clone().filter(|u| *u != res.url),
        answered: res.final_status.is_some(),
        indexable,
        indexable_ok,
        issues: issues.map(|i| i.len().to_string()).unwrap_or_default(),
        issues_title: issues.map(|i| i.join(", ")).unwrap_or_default(),
        note: res.note.clone(),
        hops,
        url: res.url,
    })
}

/// Cancel, from the progress card: a waiting check ends at once (and, if it never ran, gives the
/// allowance back); a running one stops at the next address and keeps what it checked.
async fn cancel(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((site, id)): Path<(String, String)>,
) -> Result<Response, AppError> {
    let (site, check) = load_check(&state, &user, &site, &id).await?;
    match list_checks::cancel(&state.pool, site.id, check.id).await? {
        list_checks::CancelOutcome::NotFound => return Err(AppError::NotFound),
        list_checks::CancelOutcome::Cancelled
        | list_checks::CancelOutcome::Stopping
        | list_checks::CancelOutcome::NotActive => {}
    }
    Ok(Redirect::to(&format!("{}/list-checks/{}", base_of(&site), check.id)).into_response())
}

/// The results as CSV, every row whatever the filter, text cells made safe for spreadsheets.
async fn export(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((site, id)): Path<(String, String)>,
) -> Result<Response, AppError> {
    let (site, check) = load_check(&state, &user, &site, &id).await?;
    if !matches!(check.status, ListStatus::Done | ListStatus::Cancelled) || check.summary.is_none()
    {
        return Err(AppError::BadRequest(
            "This list check has no results yet.".to_owned(),
        ));
    }
    let rows = list_checks::rows(&state.pool, check.id, None).await?;
    // The exports' CSV: text cells a spreadsheet would run as a formula get a leading `'`.
    let columns: Vec<String> = CSV_COLUMNS.iter().map(|c| (*c).to_owned()).collect();
    let table: Vec<Row> = rows
        .into_iter()
        .filter_map(|r| r.result)
        .map(|res| csv_row(&res))
        .collect();
    let body = csv_chunk(Some(&columns), &table).map_err(AppError::internal)?;
    let disposition = format!(
        "attachment; filename=\"{}\"",
        file_name(&site.domain, "list-check", check.created_at.date(), "csv")
    );
    Ok((
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/csv; charset=utf-8"),
            ),
            (
                header::CONTENT_DISPOSITION,
                HeaderValue::from_str(&disposition).map_err(AppError::internal)?,
            ),
            (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
        ],
        body,
    )
        .into_response())
}

/// One result as a row of [`CSV_COLUMNS`]: numbers as numbers, the rest as text.
fn csv_row(res: &ListResult) -> Row {
    let cells = res.csv_cells();
    let int = |n: Option<i64>| n.map_or(Cell::Empty, Cell::Int);
    vec![
        Cell::text(cells[0].clone()),
        Cell::text(cells[1].clone()),
        int(res.final_status.map(i64::from)),
        Cell::text(cells[3].clone()),
        Cell::int(i64::try_from(res.hops.len()).unwrap_or(i64::MAX)),
        Cell::text(cells[5].clone()),
        Cell::text(cells[6].clone()),
        int(res
            .issues
            .as_ref()
            .map(|i| i64::try_from(i.len()).unwrap_or(i64::MAX))),
        Cell::text(cells[8].clone()),
        Cell::text(cells[9].clone()),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hints_say_what_to_do() {
        assert_eq!(
            hint(Rejection::Duplicate, Some(3), "e.com", 500, false),
            "Same address as line 3"
        );
        assert_eq!(
            hint(Rejection::NotThisSite, None, "e.com", 500, true),
            "Only addresses on e.com and its subdomains can be checked here"
        );
        assert_eq!(
            hint(Rejection::OverTheLimit, None, "e.com", 2000, false),
            "One check takes up to 2,000 addresses on your plan"
        );
    }

    #[test]
    fn the_short_summary_adds_up() {
        let s = ListSummary {
            total: 10,
            verdicts: vec![
                ("ok".to_owned(), 5),
                ("redirect_chain".to_owned(), 2),
                ("broken".to_owned(), 2),
                ("unreachable".to_owned(), 1),
            ],
            not_indexable: 0,
        };
        assert_eq!(short_summary(&s), "7 live · 2 broken · 2 chains · 1 other");
    }
}
