//! `/s/{site}/crawls`: the crawl history and Run crawl, which enforces the plan's per-site
//! manual allowance and the one-crawl-at-a-time rule; and `/s/{site}/status`, the sidebar
//! crawler card's poll, which announces a crawl that just finished.

use askama::Template;
use axum::Router;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use codoseo_core::output::StopReason;
use codoseo_core::plan::{Plan, PlanLimits};
use codoseo_store::crawl_queue::CrawlTrigger;
use codoseo_store::crawls::{Crawl, CrawlStatus, ManualOutcome, ManualWindow};
use codoseo_store::sites::Site;
use serde::Deserialize;
use serde_json::json;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::auth::{CurrentUser, load_site};
use crate::crawl_policy::{allowance_phrase, limit_message, manual_priority, plan_name, until};
use crate::error::AppError;
use crate::fmt;
use crate::layout::{CrawlerView, Screen, Shell, crawler_for};
use crate::live::LiveCrawl;
use crate::render::{Hx, ascii_json, html};
use crate::state::AppState;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/s/{site}/crawls", get(history).post(run))
        .route("/s/{site}/crawls/restart", post(restart))
        .route("/s/{site}/crawls/live", get(live))
        .route("/s/{site}/status", get(status))
}

/// How many crawls the history shows.
const HISTORY_LIMIT: i64 = 100;

/// Grid columns shared by the history header and rows.
const COLS: &str = "52px minmax(190px, 2fr) minmax(96px, 1fr) 76px 84px 84px 92px 16px";

/// One row of the history.
pub struct CrawlRow {
    /// `a` for a finished crawl (it links to the audit), `div` otherwise.
    pub tag: &'static str,
    pub href: Option<String>,
    /// `#48`
    pub number: String,
    /// `queued`, `running`, `done` or `failed`: the dot and badge tone.
    pub state: &'static str,
    pub badge_class: &'static str,
    pub label: &'static str,
    /// Next to the badge: pages so far, the failure reason, why a crawl stopped early.
    pub detail: Option<String>,
    /// The full text behind `detail`, as a native tooltip.
    pub detail_title: Option<String>,
    pub detail_class: &'static str,
    pub trigger: &'static str,
    /// `86` and its tone (`c-ok`, `c-warn`, `c-err`).
    pub health: Option<(String, &'static str)>,
    pub pages: String,
    pub duration: String,
    /// `2h ago`
    pub when: String,
    /// `Finished Oct 3, 14:05 UTC`
    pub when_full: String,
}

#[derive(Template)]
#[template(path = "crawls/index.html")]
pub struct CrawlsPage {
    pub shell: Shell,
    pub base: String,
    pub total: String,
    pub allowance: Option<String>,
    pub live: CrawlLive,
    pub list: CrawlList,
}

/// The card over the history while a crawl is queued or running: its counters and newest pages,
/// polled every 2 s. Otherwise an empty slot that fills when a crawl is queued.
#[derive(Template)]
#[template(path = "crawls/live.html")]
pub struct CrawlLive {
    pub base: String,
    /// `Crawl #49 running`, or `Crawl #49 queued`; `None` when no crawl is active.
    pub line: Option<String>,
    /// `running` or `queued`, for the dot.
    pub state: &'static str,
    pub panel: Option<LiveCrawl>,
}

impl CrawlLive {
    fn new(
        base: &str,
        active: Option<&Crawl>,
        seen: Option<u32>,
        now: OffsetDateTime,
    ) -> CrawlLive {
        let Some(c) = active else {
            return CrawlLive {
                base: base.to_owned(),
                line: None,
                state: "idle",
                panel: None,
            };
        };
        let running = c.status == CrawlStatus::Running;
        CrawlLive {
            base: base.to_owned(),
            line: Some(if running {
                format!("Crawl #{} running", c.number)
            } else {
                format!("Crawl #{} queued · waiting for a crawler", c.number)
            }),
            state: if running { "running" } else { "queued" },
            panel: LiveCrawl::for_crawl(c, seen, now),
        }
    }
}

/// The history card. It refreshes itself when a crawl is queued or finishes, and polls every
/// 3 s while a crawl is queued or running.
#[derive(Template)]
#[template(path = "crawls/list.html")]
pub struct CrawlList {
    pub base: String,
    pub domain: String,
    pub cols: &'static str,
    pub rows: Vec<CrawlRow>,
    pub live: bool,
    /// Set on a fragment response: the page-head chip and allowance line, swapped out of band.
    pub oob: Option<(String, Option<String>)>,
}

#[derive(Template)]
#[template(path = "partials/crawler_partial.html")]
pub struct CrawlerPartial {
    pub crawler: CrawlerView,
}

/// `/s/{site}/…` with something that isn't a site ID looks like any other missing page.
fn parse_site_id(raw: &str) -> Result<Uuid, AppError> {
    raw.parse().map_err(|_| AppError::NotFound)
}

async fn history(
    State(state): State<AppState>,
    user: CurrentUser,
    hx: Hx,
    Path(site): Path<String>,
) -> Result<Response, AppError> {
    let site = load_site(&state, &user, parse_site_id(&site)?).await?;
    let crawls = codoseo_store::crawls::history(&state.pool, site.id, HISTORY_LIMIT).await?;
    let now = OffsetDateTime::now_utc();
    let base = format!("/s/{}", site.id);
    // `number` counts every crawl ever queued, so the newest one's is the total.
    let total = match crawls.first().map_or(0, |c| c.number) {
        1 => "1 crawl".to_owned(),
        n => format!("{} crawls", fmt::thousands(n)),
    };
    let allowance = allowance_note(&state, &site, user.account.plan, now).await?;
    // The history is newest first, and only one crawl is ever active, so it is the first.
    let active = crawls.first().filter(|c| c.is_active());
    let live = CrawlLive::new(&base, active, None, now);
    let mut list = CrawlList {
        base: base.clone(),
        domain: site.domain.clone(),
        cols: COLS,
        live: crawls.iter().any(Crawl::is_active),
        rows: crawls.iter().map(|c| row(&base, c, now)).collect(),
        oob: None,
    };
    if hx.partial() {
        list.oob = Some((total, allowance));
        return Ok(html(&list)?.into_response());
    }
    let shell = Shell::load(&state, &user, Some(&site), Screen::Crawls).await?;
    Ok(html(&CrawlsPage {
        shell,
        base,
        total,
        allowance,
        live,
        list,
    })?
    .into_response())
}

/// Run crawl. The header button posts here with htmx (`hx-swap="none"`): success is a `204`
/// whose `HX-Trigger` shows a toast and tells the page a crawl was queued.
async fn run(
    State(state): State<AppState>,
    user: CurrentUser,
    hx: Hx,
    Path(site): Path<String>,
) -> Result<Response, AppError> {
    queue_manual(state, user, hx, site, false).await
}

/// Restart crawl, from the live audit: stops the crawl that is queued or running and queues a
/// new one, which counts against the manual allowance like Run crawl.
async fn restart(
    State(state): State<AppState>,
    user: CurrentUser,
    hx: Hx,
    Path(site): Path<String>,
) -> Result<Response, AppError> {
    queue_manual(state, user, hx, site, true).await
}

async fn queue_manual(
    state: AppState,
    user: CurrentUser,
    hx: Hx,
    site: String,
    restart: bool,
) -> Result<Response, AppError> {
    let site = load_site(&state, &user, parse_site_id(&site)?).await?;
    let plan = user.account.plan;
    let allowance = PlanLimits::for_plan(plan).manual_crawls;
    let (pool, window) = (&state.pool, ManualWindow::for_allowance(allowance));
    let priority = manual_priority(plan);
    let outcome = if restart {
        codoseo_store::crawls::restart_manual(pool, site.id, &site.domain, priority, window).await?
    } else {
        codoseo_store::crawls::enqueue_manual_checked(pool, site.id, &site.domain, priority, window)
            .await?
    };
    let number = match outcome {
        ManualOutcome::Queued { number, .. } => number,
        ManualOutcome::Busy(status) => {
            let what = if status == CrawlStatus::Running {
                "running"
            } else {
                "queued"
            };
            return Err(AppError::Conflict(format!(
                "A crawl is already {what} for this site."
            )));
        }
        ManualOutcome::LimitReached { frees_at } => {
            return Err(AppError::Limit(limit_message(
                plan,
                allowance,
                frees_at - OffsetDateTime::now_utc(),
            )));
        }
    };
    if !hx.partial() {
        return Ok(Redirect::to(&format!("/s/{}/crawls", site.id)).into_response());
    }
    let message = if restart {
        format!("Crawl restarted as #{number}")
    } else {
        format!("Crawl #{number} queued")
    };
    let trigger = json!({
        "toast": { "kind": "ok", "message": message },
        "crawlQueued": true,
    });
    Ok((StatusCode::NO_CONTENT, [hx_trigger(&trigger)]).into_response())
}

#[derive(Deserialize)]
struct LiveQuery {
    /// The newest page the card shows.
    seen: Option<u32>,
}

/// The live card on its own, polled every 2 s while a crawl is active.
async fn live(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(site): Path<String>,
    Query(q): Query<LiveQuery>,
) -> Result<Response, AppError> {
    let site = load_site(&state, &user, parse_site_id(&site)?).await?;
    let active = codoseo_store::crawls::active(&state.pool, site.id).await?;
    let base = format!("/s/{}", site.id);
    let card = CrawlLive::new(&base, active.as_ref(), q.seen, OffsetDateTime::now_utc());
    Ok(html(&card)?.into_response())
}

#[derive(Deserialize)]
struct StatusQuery {
    /// The card's state when it last rendered.
    was: Option<String>,
}

/// The sidebar crawler card, polled every 2 s while a crawl is queued or running. When the
/// card was active and the crawl is now over, the response also carries `crawlFinished` (the
/// page reloads in place) and a toast saying how it went.
async fn status(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(site): Path<String>,
    Query(q): Query<StatusQuery>,
) -> Result<Response, AppError> {
    let site = load_site(&state, &user, parse_site_id(&site)?).await?;
    let crawler = crawler_for(&state, &site, user.account.plan).await?;
    let was_active = matches!(q.was.as_deref(), Some("queued" | "running"));
    let now_active = matches!(crawler.state, "queued" | "running");
    let mut res = html(&CrawlerPartial { crawler })?.into_response();
    if was_active && !now_active {
        let latest = codoseo_store::crawls::history(&state.pool, site.id, 1).await?;
        if let Some(c) = latest.first() {
            let trigger = json!({
                "crawlFinished": true,
                "toast": finished_toast(c),
            });
            let (name, value) = hx_trigger(&trigger);
            res.headers_mut().insert(name, value);
        }
    }
    Ok(res)
}

/// An `HX-Trigger` header carrying several events at once (`render::toast` carries only one).
fn hx_trigger(events: &serde_json::Value) -> (HeaderName, HeaderValue) {
    (
        HeaderName::from_static("hx-trigger"),
        HeaderValue::from_str(&ascii_json(events))
            .unwrap_or_else(|_| HeaderValue::from_static("{}")),
    )
}

/// The toast for a crawl that just ended: `Crawl #49 finished · health 86/100`, or
/// `Crawl #49 failed: <reason>`.
fn finished_toast(c: &Crawl) -> serde_json::Value {
    if c.status == CrawlStatus::Failed {
        let reason = c.failure_reason.as_deref().unwrap_or("unknown error");
        return json!({ "kind": "error", "message": format!("Crawl #{} failed: {reason}", c.number) });
    }
    let message = match c.health_score {
        Some(h) => format!("Crawl #{} finished · health {h}/100", c.number),
        None => format!("Crawl #{} finished", c.number),
    };
    json!({ "kind": "ok", "message": message })
}

/// The line under the page title on plans with a manual allowance: `Free plan: 1 manual crawl
/// a week · next one available in 3 days`.
async fn allowance_note(
    state: &AppState,
    site: &Site,
    plan: Plan,
    now: OffsetDateTime,
) -> Result<Option<String>, AppError> {
    let allowance = PlanLimits::for_plan(plan).manual_crawls;
    let (Some(window), Some(phrase)) = (
        ManualWindow::for_allowance(allowance),
        allowance_phrase(allowance),
    ) else {
        return Ok(None);
    };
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
    // List checks use the same allowance: say so when one did, so the count adds up.
    let lists = codoseo_store::list_checks::starts_since(&state.pool, site.id, since).await?;
    let lists = match lists {
        0 => String::new(),
        1 => " · 1 was a list check".to_owned(),
        n => format!(" · {n} were list checks"),
    };
    Ok(Some(format!(
        "{} plan: {phrase} · {when}{lists}",
        plan_name(plan)
    )))
}

fn trigger_label(t: CrawlTrigger) -> &'static str {
    match t {
        CrawlTrigger::First => "First crawl",
        CrawlTrigger::Manual => "Manual",
        CrawlTrigger::Schedule => "Scheduled",
        CrawlTrigger::Quick => "Quick audit",
    }
}

fn health_tone(score: i16) -> &'static str {
    match score {
        s if s >= 90 => "c-ok",
        s if s >= 70 => "c-warn",
        _ => "c-err",
    }
}

/// Why a finished crawl stopped short of the whole site, if it did.
fn stop_note(stop: &StopReason) -> Option<String> {
    match stop {
        StopReason::Completed => None,
        StopReason::PageLimit => Some("page limit reached".to_owned()),
        StopReason::TimeLimit => Some("time limit reached".to_owned()),
        StopReason::SizeLimit => Some(
            "stopped early: this site sent far more data per page than a normal site; the pages \
             crawled so far are kept"
                .to_owned(),
        ),
        StopReason::RobotsBlocked => Some("blocked by robots.txt".to_owned()),
        // The owner can fix this one: say where.
        StopReason::Blocked(r) if r == codoseo_crawler::preflight::AUTH_REJECTED_MSG => {
            Some("the site rejected the username or password in Crawl settings, Access".to_owned())
        }
        StopReason::Unreachable(r) | StopReason::Blocked(r) => Some(r.clone()),
    }
}

fn row(base: &str, c: &Crawl, now: OffsetDateTime) -> CrawlRow {
    let progress = c.progress();
    let summary = c.summary();
    let dash = || "—".to_owned();
    let pages_done = progress.as_ref().map(|p| p.pages_done);

    let (state, badge_class, label, detail, detail_class) = match c.status {
        CrawlStatus::Queued => {
            // A first attempt that failed is requeued 15 minutes out with its reason kept.
            let retry = c.failure_reason.is_some() && c.queued_at > now;
            let detail = retry.then(|| format!("retry {}", until(c.queued_at - now)));
            ("queued", "t-warn", "Queued", detail, "faint")
        }
        CrawlStatus::Running => {
            let done = pages_done.unwrap_or(0);
            let s = if done == 1 { "" } else { "s" };
            let detail = Some(format!("{} page{s} so far", fmt::thousands(done)));
            ("running", "t-muted", "Crawling", detail, "faint")
        }
        CrawlStatus::Done => {
            let detail = summary.as_ref().and_then(|s| stop_note(&s.stop_reason));
            ("done", "t-ok", "Done", detail, "faint")
        }
        CrawlStatus::Failed => {
            let detail = Some(
                c.failure_reason
                    .clone()
                    .unwrap_or_else(|| "unknown error".to_owned()),
            );
            ("failed", "t-err", "Failed", detail, "c-err")
        }
    };
    let detail_title = match c.status {
        CrawlStatus::Queued if detail.is_some() => c
            .failure_reason
            .as_ref()
            .map(|r| format!("The last attempt failed: {r}")),
        _ => detail.clone(),
    };

    let pages = match (c.status, &summary, pages_done) {
        (CrawlStatus::Done, Some(s), _) => fmt::thousands(s.report_summary.pages),
        (CrawlStatus::Running | CrawlStatus::Failed, _, Some(n)) => fmt::thousands(n),
        _ => dash(),
    };
    let duration = match c.status {
        CrawlStatus::Running => progress
            .as_ref()
            .map(|p| fmt::millis(p.elapsed_ms))
            .or_else(|| c.started_at.map(|s| fmt::duration(now - s)))
            .unwrap_or_else(dash),
        _ => c.duration().map(fmt::duration).unwrap_or_else(dash),
    };
    let (verb, at) = match (c.finished_at, c.started_at) {
        (Some(f), _) => ("Finished", f),
        (None, Some(s)) => ("Started", s),
        (None, None) => ("Queued", c.queued_at),
    };
    let href = (c.status == CrawlStatus::Done).then(|| format!("{base}/audit"));

    CrawlRow {
        tag: if href.is_some() { "a" } else { "div" },
        href,
        number: format!("#{}", c.number),
        state,
        badge_class,
        label,
        detail,
        detail_title,
        detail_class,
        trigger: trigger_label(c.trigger),
        health: c
            .health_score
            .filter(|_| c.status == CrawlStatus::Done)
            .map(|h| (h.to_string(), health_tone(h))),
        pages,
        duration,
        when: fmt::ago(at),
        when_full: format!("{verb} {}", fmt::datetime(at)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trigger_header_is_ascii_json() {
        let events = json!({ "toast": { "message": "Crawl #2 finished · health 86/100 🦉" } });
        let (_, value) = hx_trigger(&events);
        let text = value.to_str().expect("visible ASCII only");
        assert!(text.is_ascii() && text.contains("u00b7"), "{text}");
        let back: serde_json::Value = serde_json::from_str(text).unwrap();
        assert_eq!(back, events);
    }

    #[test]
    fn health_tones() {
        assert_eq!(health_tone(90), "c-ok");
        assert_eq!(health_tone(89), "c-warn");
        assert_eq!(health_tone(70), "c-warn");
        assert_eq!(health_tone(69), "c-err");
    }
}
