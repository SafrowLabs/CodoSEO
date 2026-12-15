//! Page speed on the site audit: the "Page speed" section (Lighthouse's four scores, the Core
//! Web Vitals of real users and of the lab test, the top fixes and every tested page), and its
//! polling partial while the crawl's PageSpeed Insights run is under way.
//!
//! Nothing here runs unless the install has a PageSpeed Insights key (`Config::psi`): with it off
//! the section is not built and none of the page speed tables is read. The speed score is kept
//! apart from the SEO health score.

use std::collections::HashMap;

use askama::Template;
use axum::Router;
use axum::extract::{Path, Query, State};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use codoseo_core::pagespeed::{FieldData, Metric, PsiResult, Rating, Strategy, seconds};
use codoseo_core::plan::{Plan, PlanLimits};
use codoseo_store::pagespeed::{self as store, Run, StoredTest};
use serde::Deserialize;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::auth::{CurrentUser, load_site};
use crate::error::AppError;
use crate::fmt;
use crate::render::html;
use crate::routes::audit::site_id;
use crate::state::AppState;

pub fn routes() -> Router<AppState> {
    Router::new().route("/s/{site}/audit/speed", get(partial))
}

/// Polls of a running section (every 10 seconds: half an hour), after which it waits for a
/// reload.
pub const MAX_POLLS: u32 = 180;
/// Fixes listed at most.
const FIXES: usize = 5;

/// The section as the audit page shows it.
#[derive(Template)]
#[template(path = "audit/speed.html")]
pub struct SpeedSection {
    pub base: String,
    /// `next` (no run for this crawl yet), `running` or `done`.
    pub kind: &'static str,
    /// The line under the heading: what is tested, and how.
    pub line: String,
    /// `Testing 3 of 10 pages`, while the run is under way.
    pub progress: String,
    /// The run's speed score (mean mobile Performance).
    pub score: Option<u8>,
    /// The home page on mobile, in detail.
    pub home: Option<HomeDetail>,
    pub fixes: Vec<FixRow>,
    pub rows: Vec<PageRow>,
    /// `Tested 2 hours ago with Google PageSpeed Insights`.
    pub meta: String,
    /// What a bigger plan adds.
    pub upsell: Option<String>,
    pub poll: u32,
}

impl SpeedSection {
    pub fn polls(&self) -> bool {
        self.kind == "running" && self.poll <= MAX_POLLS
    }
}

/// One of Lighthouse's category scores.
pub struct Gauge {
    pub label: &'static str,
    /// `72`, or `-` when Lighthouse gave none.
    pub value: String,
    /// `good` (90 and up), `avg` (50 to 89), `poor` (under 50) or `none`.
    pub tone: &'static str,
    /// The arc's length, 0 to 100.
    pub pct: u8,
}

/// One value with Google's band for it.
pub struct Cell {
    /// `2.1 s`; empty when there is no value.
    pub value: String,
    /// `(class, label)`: `("good", "Good")`.
    pub rating: Option<(&'static str, &'static str)>,
}

impl Cell {
    fn none() -> Cell {
        Cell {
            value: String::new(),
            rating: None,
        }
    }
}

/// One Core Web Vital, from each source.
pub struct VitalRow {
    pub short: &'static str,
    pub name: &'static str,
    /// Real users of this page, last 28 days.
    pub field: Cell,
    /// Real users of the whole origin, last 28 days.
    pub origin: Cell,
    /// The lab test (none for INP).
    pub lab: Cell,
}

pub struct HomeDetail {
    pub url: String,
    pub label: String,
    pub gauges: Vec<Gauge>,
    pub vitals: Vec<VitalRow>,
    /// Google's Core Web Vitals assessment of real users of the page: `(passed, text)`.
    pub assessment: Option<(bool, String)>,
    /// Neither the page nor the origin has field data.
    pub no_field: bool,
    /// The page has none of its own, the origin has.
    pub origin_only: bool,
    /// The other lab metrics: `("First Contentful Paint", "1.8 s")`.
    pub lab_extra: Vec<(&'static str, String)>,
}

pub struct FixRow {
    pub title: String,
    /// `up to 760 ms`, `up to 182 KiB`.
    pub saving: String,
    /// `4 pages`
    pub pages: String,
}

pub struct PageRow {
    pub url: String,
    pub label: String,
    pub device: &'static str,
    /// Performance, Accessibility, Best Practices, SEO.
    pub scores: Vec<(String, &'static str)>,
    pub lcp: Cell,
    pub cls: Cell,
    pub tbt: Cell,
    /// Core Web Vitals verdict: `(class, text)`.
    pub vitals: Option<(&'static str, &'static str)>,
    pub error: Option<String>,
    pub pending: bool,
    pub reused: bool,
}

fn tone(score: Option<u8>) -> &'static str {
    match score {
        Some(s) if s >= 90 => "good",
        Some(s) if s >= 50 => "avg",
        Some(_) => "poor",
        None => "none",
    }
}

fn score_text(score: Option<u8>) -> String {
    score.map_or_else(|| "-".to_owned(), |s| s.to_string())
}

fn rating_tag(r: Rating) -> (&'static str, &'static str) {
    match r {
        Rating::Good => ("good", "Good"),
        Rating::NeedsImprovement => ("avg", "Needs improvement"),
        Rating::Poor => ("poor", "Poor"),
    }
}

fn field_cell(f: Option<&FieldData>, m: Metric) -> Cell {
    match f.and_then(|f| f.get(m)) {
        Some(v) => Cell {
            value: m.format(v.p75),
            rating: Some(rating_tag(v.rating)),
        },
        None => Cell::none(),
    }
}

fn lab_cell(value: Option<f64>, m: Metric) -> Cell {
    match value {
        Some(v) => Cell {
            value: m.format(v),
            rating: Some(rating_tag(m.rate(v))),
        },
        None => Cell::none(),
    }
}

/// Total Blocking Time, judged on Lighthouse's own bands (200 ms and 600 ms).
fn tbt_cell(value: Option<f64>) -> Cell {
    match value {
        Some(v) => Cell {
            value: seconds(v),
            rating: Some(rating_tag(if v <= 200.0 {
                Rating::Good
            } else if v <= 600.0 {
                Rating::NeedsImprovement
            } else {
                Rating::Poor
            })),
        },
        None => Cell::none(),
    }
}

/// A URL as a short label: its path and query (`/` for the home page).
fn label(url: &str) -> String {
    match url::Url::parse(url) {
        Ok(u) => match u.query() {
            Some(q) => format!("{}?{q}", u.path()),
            None => u.path().to_owned(),
        },
        Err(_) => url.to_owned(),
    }
}

fn gauges(r: &PsiResult) -> Vec<Gauge> {
    [
        ("Performance", r.scores.performance),
        ("Accessibility", r.scores.accessibility),
        ("Best Practices", r.scores.best_practices),
        ("SEO", r.scores.seo),
    ]
    .into_iter()
    .map(|(label, s)| Gauge {
        label,
        value: score_text(s),
        tone: tone(s),
        pct: s.unwrap_or(0),
    })
    .collect()
}

fn home_detail(t: &StoredTest, r: &PsiResult) -> HomeDetail {
    let vitals = Metric::ALL
        .iter()
        .map(|&m| VitalRow {
            short: m.short(),
            name: m.label(),
            field: field_cell(r.field_url.as_ref(), m),
            origin: field_cell(r.field_origin.as_ref(), m),
            lab: lab_cell(r.lab.get(m), m),
        })
        .collect();
    let assessment = r
        .field_url
        .as_ref()
        .or(r.field_origin.as_ref())
        .and_then(FieldData::assessment)
        .map(|pass| {
            let whose = if r.field_url.is_some() {
                "this page"
            } else {
                "the whole site"
            };
            (
                pass,
                if pass {
                    format!("Core Web Vitals passed for real users of {whose}")
                } else {
                    format!("Core Web Vitals failed for real users of {whose}")
                },
            )
        });
    let ms = |v: Option<f64>| v.map(seconds);
    HomeDetail {
        url: t.url.clone(),
        label: label(&t.url),
        gauges: gauges(r),
        vitals,
        assessment,
        no_field: r.field_url.is_none() && r.field_origin.is_none(),
        origin_only: r.field_url.is_none() && r.field_origin.is_some(),
        lab_extra: [
            ("First Contentful Paint", ms(r.lab.fcp_ms)),
            ("Speed Index", ms(r.lab.si_ms)),
            ("Total Blocking Time", ms(r.lab.tbt_ms)),
        ]
        .into_iter()
        .filter_map(|(k, v)| Some((k, v?)))
        .collect(),
    }
}

/// The fixes Lighthouse suggests most on the mobile tests: by how many pages need each, then
/// by the largest saving.
fn fixes(tests: &[StoredTest]) -> Vec<FixRow> {
    let mut by: HashMap<String, (String, u32, u64, usize)> = HashMap::new();
    for t in tests.iter().filter(|t| t.strategy == Strategy::Mobile) {
        let Some(r) = &t.result else { continue };
        for o in &r.opportunities {
            let e = by
                .entry(o.id.clone())
                .or_insert_with(|| (o.title.clone(), 0, 0, 0));
            e.1 = e.1.max(o.savings_ms.unwrap_or(0));
            e.2 = e.2.max(o.savings_bytes.unwrap_or(0));
            e.3 += 1;
        }
    }
    let mut rows: Vec<(String, (String, u32, u64, usize))> = by.into_iter().collect();
    rows.sort_by(|a, b| (b.1.3, b.1.1, b.1.2, &a.0).cmp(&(a.1.3, a.1.1, a.1.2, &b.0)));
    rows.into_iter()
        .take(FIXES)
        .map(|(_, (title, ms, bytes, pages))| FixRow {
            title,
            saving: match (ms, bytes) {
                (ms, _) if ms > 0 => format!("up to {}", seconds(f64::from(ms))),
                (_, b) if b > 0 => format!("up to {} KiB", b.div_ceil(1024)),
                _ => String::new(),
            },
            pages: if pages == 1 {
                "1 page".to_owned()
            } else {
                format!("{pages} pages")
            },
        })
        .collect()
}

fn page_row(t: &StoredTest) -> PageRow {
    let r = t.result.as_ref();
    let vitals = r.and_then(|r| {
        let verdicts: Vec<bool> = Metric::ALL
            .iter()
            .filter_map(|m| r.verdict(*m))
            .map(|v| v.pass)
            .collect();
        (!verdicts.is_empty()).then(|| {
            if verdicts.iter().all(|p| *p) {
                ("good", "Pass")
            } else {
                ("poor", "Fail")
            }
        })
    });
    PageRow {
        url: t.url.clone(),
        label: label(&t.url),
        device: t.strategy.label(),
        scores: r
            .map(|r| {
                [
                    r.scores.performance,
                    r.scores.accessibility,
                    r.scores.best_practices,
                    r.scores.seo,
                ]
                .into_iter()
                .map(|s| (score_text(s), tone(s)))
                .collect()
            })
            .unwrap_or_default(),
        lcp: r.map_or_else(Cell::none, |r| match r.verdict(Metric::Lcp) {
            Some(v) => Cell {
                value: Metric::Lcp.format(v.value),
                rating: Some(if v.pass {
                    ("good", "Good")
                } else {
                    ("poor", "Fails")
                }),
            },
            None => Cell::none(),
        }),
        cls: r.map_or_else(Cell::none, |r| match r.verdict(Metric::Cls) {
            Some(v) => Cell {
                value: Metric::Cls.format(v.value),
                rating: Some(if v.pass {
                    ("good", "Good")
                } else {
                    ("poor", "Fails")
                }),
            },
            None => Cell::none(),
        }),
        tbt: r.map_or_else(Cell::none, |r| tbt_cell(r.lab.tbt_ms)),
        vitals,
        error: (t.status == "failed").then(|| {
            t.error
                .clone()
                .unwrap_or_else(|| "The test failed".to_owned())
        }),
        pending: matches!(t.status.as_str(), "queued" | "running"),
        reused: t.reused,
    }
}

/// What a bigger plan would add, for Free and Lite.
fn upsell(plan: Plan) -> Option<String> {
    match plan {
        Plan::Free => Some(
            "Free tests your home page on mobile. Lite tests 5 main pages, Pro 10 on mobile and \
             desktop."
                .to_owned(),
        ),
        Plan::Lite => Some("Pro tests 10 main pages, on mobile and desktop.".to_owned()),
        Plan::Pro | Plan::SelfHosted => None,
    }
}

/// The intro line for `pages` pages.
fn intro(plan: Plan) -> String {
    let l = PlanLimits::for_plan(plan);
    let pages = if l.psi_pages <= 1 {
        "your home page".to_owned()
    } else {
        format!(
            "your home page and up to {} more main pages (the most linked, across your site's \
             sections)",
            l.psi_pages - 1
        )
    };
    let device = if l.psi_desktop {
        "on mobile and desktop"
    } else {
        "on mobile"
    };
    format!(
        "Google PageSpeed Insights tests {pages} {device} after each crawl. The speed score is \
         kept apart from your SEO score."
    )
}

/// The section for the crawl `crawl_id` of a site on `plan`; `None` when the install has no
/// PageSpeed Insights key (nothing is read then).
pub async fn section(
    state: &AppState,
    site: Uuid,
    crawl_id: Uuid,
    plan: Plan,
) -> Result<Option<SpeedSection>, AppError> {
    if !state.config.psi || PlanLimits::for_plan(plan).psi_pages == 0 {
        return Ok(None);
    }
    let run = store::run_for_crawl(&state.pool, crawl_id).await?;
    let tests = match &run {
        Some(r) => store::tests(&state.pool, r.id).await?,
        None => Vec::new(),
    };
    Ok(Some(build(
        format!("/s/{site}"),
        plan,
        run.as_ref(),
        &tests,
        OffsetDateTime::now_utc(),
    )))
}

/// The section from a run and its tests (`run` is `None` before the crawl has one).
pub fn build(
    base: String,
    plan: Plan,
    run: Option<&Run>,
    tests: &[StoredTest],
    now: OffsetDateTime,
) -> SpeedSection {
    let mut s = SpeedSection {
        base,
        kind: "next",
        line: intro(plan),
        progress: String::new(),
        score: None,
        home: None,
        fixes: Vec::new(),
        rows: Vec::new(),
        meta: String::new(),
        upsell: upsell(plan),
        poll: 1,
    };
    let Some(run) = run else {
        s.progress = "The first test runs after the next crawl.".to_owned();
        return s;
    };
    let pending = tests
        .iter()
        .filter(|t| matches!(t.status.as_str(), "queued" | "running"))
        .count();
    s.kind = if run.status == "queued" && pending > 0 {
        "running"
    } else {
        "done"
    };
    if s.kind == "running" {
        s.progress = format!(
            "Testing with PageSpeed Insights: {} of {} done. Each test takes Google up to a \
             minute.",
            tests.len() - pending,
            tests.len()
        );
    }
    if tests.is_empty() {
        s.progress =
            "No page of this crawl could be tested: none answered 200 with an indexable HTML page."
                .to_owned();
    }
    s.score = run.score.and_then(|v| u8::try_from(v).ok());
    s.home = tests
        .iter()
        .find(|t| t.strategy == Strategy::Mobile && t.result.is_some())
        .and_then(|t| Some(home_detail(t, t.result.as_ref()?)));
    s.fixes = fixes(tests);
    s.rows = tests.iter().map(page_row).collect();
    let reused = tests.iter().filter(|t| t.reused).count();
    let when = tests
        .iter()
        .filter_map(|t| t.fetched_at)
        .max()
        .map(|at| format!("Tested {}", fmt::ago_from(at, now)));
    s.meta = [
        when,
        (reused > 0).then(|| {
            format!(
                "{reused} result{} reused from a test under 24 hours old",
                if reused == 1 { "" } else { "s" }
            )
        }),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" · ");
    s
}

#[derive(Deserialize)]
struct PollQuery {
    n: Option<u32>,
}

/// The section on its own, polled while the run is under way.
async fn partial(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(site): Path<String>,
    Query(q): Query<PollQuery>,
) -> Result<Response, AppError> {
    let site = load_site(&state, &user, site_id(&site)?).await?;
    // 286 tells htmx to stop polling: nothing (more) to show here.
    let stop = || {
        axum::http::StatusCode::from_u16(286)
            .unwrap_or(axum::http::StatusCode::NO_CONTENT)
            .into_response()
    };
    let Some(crawl) = codoseo_store::crawls::latest_done(&state.pool, site.id).await? else {
        return Ok(stop());
    };
    let Some(mut s) = section(&state, site.id, crawl.id, user.account.plan).await? else {
        return Ok(stop());
    };
    s.poll = q.n.unwrap_or(1).min(MAX_POLLS + 1);
    Ok(html(&s)?.into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_copy_has_no_em_dash() {
        for plan in [Plan::Free, Plan::Lite, Plan::Pro, Plan::SelfHosted] {
            assert!(!intro(plan).contains('\u{2014}'));
            assert!(!upsell(plan).unwrap_or_default().contains('\u{2014}'));
        }
        assert_eq!(
            intro(Plan::Free),
            "Google PageSpeed Insights tests your home page on mobile after each crawl. The \
             speed score is kept apart from your SEO score."
        );
    }

    #[test]
    fn scores_take_lighthouse_colours() {
        assert_eq!(tone(Some(90)), "good");
        assert_eq!(tone(Some(89)), "avg");
        assert_eq!(tone(Some(49)), "poor");
        assert_eq!(tone(None), "none");
        assert_eq!(label("https://e.com/a/b?x=1"), "/a/b?x=1");
    }
}
