//! The rendered JavaScript sample on the audit page (the "JavaScript rendering" card, and its
//! polling partial while the sample renders) and in the URL explorer (the "Rendered" tab).
//!
//! Nothing here runs unless the install has a browser (`Config::render`): with it off the card
//! is not built, the explorer offers no tab, and none of the sample's tables is read.

use askama::Template;
use axum::Router;
use axum::extract::{Path, Query, State};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use codoseo_core::check::CheckId;
use codoseo_core::plan::{Plan, PlanLimits};
use codoseo_render::{RenderResult, Side};
use codoseo_store::render::{self as store, PageStatus, Sample, SamplePage, SampleStatus};
use uuid::Uuid;

use crate::auth::{CurrentUser, load_site};
use crate::error::AppError;
use crate::fmt;
use crate::render::html;
use crate::routes::audit::site_id;
use crate::routes::explorer::hex;
use crate::state::AppState;

pub fn routes() -> Router<AppState> {
    Router::new().route("/s/{site}/audit/render", get(partial))
}

/// The card as the audit page shows it.
pub struct RenderCard {
    pub base: String,
    /// `upsell` (Free), `next` (no sample for this crawl yet), `running`, `done`.
    pub kind: &'static str,
    /// The fixed line: what the sample is, and is not.
    pub line: String,
    /// `Rendering 3 of 10 pages`, while it renders.
    pub progress: String,
    /// Done: `9 rendered · 1 failed`.
    pub aside: String,
    /// A note under the card: why the sample stopped, was replaced, or expired.
    pub note: Option<String>,
    pub findings: Vec<FindingRow>,
    pub pages: Vec<PageRow>,
    /// At least one page rendered and none fired a finding.
    pub nothing_changed: bool,
    /// The next poll's number: the card stops polling after [`MAX_POLLS`].
    pub poll: u32,
}

/// Polls of a rendering card (every 5 seconds: half an hour), after which it waits for a reload.
pub const MAX_POLLS: u32 = 360;

impl RenderCard {
    /// The card polls for its next state while the sample renders, for a while.
    pub fn polls(&self) -> bool {
        self.kind == "running" && self.poll <= MAX_POLLS
    }
}

/// One render check and the pages that fired it.
pub struct FindingRow {
    pub title: &'static str,
    pub count: String,
}

/// One sampled page.
pub struct PageRow {
    pub label: String,
    pub url: String,
    /// The URL explorer's Rendered tab for the page.
    pub href: String,
    /// Waiting or rendering.
    pub pending: bool,
    /// Why it was not rendered.
    pub error: Option<String>,
    pub shell: bool,
    pub findings: Vec<&'static str>,
    pub cells: Vec<CompareCell>,
    /// `4 internal links only after rendering: /a, /b`.
    pub js_only: Option<String>,
}

/// One field, as served and once rendered.
pub struct CompareCell {
    pub label: &'static str,
    pub raw: String,
    pub rendered: String,
    pub changed: bool,
}

fn text(v: &Option<String>) -> String {
    v.clone().unwrap_or_else(|| "none".to_owned())
}

fn cell(label: &'static str, raw: String, rendered: String) -> CompareCell {
    CompareCell {
        changed: raw != rendered,
        label,
        raw,
        rendered,
    }
}

/// The fields compared, as served against rendered.
pub fn compare_cells(r: &RenderResult) -> Vec<CompareCell> {
    let (a, b): (&Side, &Side) = (&r.raw, &r.rendered);
    vec![
        cell("Title", text(&a.title), text(&b.title)),
        cell("H1", text(&a.h1), text(&b.h1)),
        cell("Canonical", text(&a.canonical), text(&b.canonical)),
        cell("Meta robots", text(&a.robots), text(&b.robots)),
        cell("Words", fmt::thousands(a.words), fmt::thousands(b.words)),
        cell(
            "Internal links",
            fmt::thousands(a.links_internal),
            fmt::thousands(b.links_internal),
        ),
    ]
}

fn check_title(id: CheckId) -> &'static str {
    codoseo_checks::def(id).title
}

fn page_row(base: &str, p: &SamplePage) -> PageRow {
    let url = p.url.clone();
    let label = url::Url::parse(&url)
        .map(|u| {
            let mut s = u.path().to_owned();
            if let Some(q) = u.query() {
                s.push('?');
                s.push_str(q);
            }
            s
        })
        .unwrap_or_else(|_| url.clone());
    let label: String = label.chars().take(90).collect();
    let result: Option<RenderResult> = p
        .result
        .as_ref()
        .and_then(|v| serde_json::from_value(v.clone()).ok());
    let js_only = result.as_ref().filter(|r| r.js_only_links > 0).map(|r| {
        let shown: Vec<String> = r
            .js_only_samples
            .iter()
            .take(3)
            .map(|s| {
                url::Url::parse(s)
                    .map(|u| u.path().to_owned())
                    .unwrap_or_else(|_| s.clone())
            })
            .collect();
        format!(
            "{} internal link{} only after rendering: {}",
            fmt::thousands(r.js_only_links),
            if r.js_only_links == 1 { "" } else { "s" },
            shown.join(", ")
        )
    });
    PageRow {
        href: format!(
            "{base}/explorer?sel={}&tab=rendered",
            hex(p.url_hash as u64)
        ),
        label,
        url,
        pending: matches!(p.status, PageStatus::Queued | PageStatus::Running),
        error: match p.status {
            PageStatus::Failed => Some(
                p.error
                    .clone()
                    .unwrap_or_else(|| "The page could not be rendered".to_owned()),
            ),
            PageStatus::Skipped => Some("Not rendered: the sample ended first".to_owned()),
            _ => None,
        },
        shell: result.as_ref().is_some_and(|r| r.raw_verdict.is_shell()),
        findings: p.findings.iter().map(|c| check_title(*c)).collect(),
        cells: result.as_ref().map(compare_cells).unwrap_or_default(),
        js_only,
    }
}

/// The fixed line: what the sample is, and is not.
fn sample_line(n: i64) -> String {
    format!(
        "A sample of {n} key page{} rendered in headless Chrome. Not a rendered crawl.",
        if n == 1 { "" } else { "s" }
    )
}

/// The card for the crawl `crawl_id` of a site on `plan`; `None` when the install has no
/// browser (nothing is read then).
pub async fn card(
    state: &AppState,
    site: Uuid,
    crawl_id: Uuid,
    plan: Plan,
) -> Result<Option<RenderCard>, AppError> {
    if !state.config.render {
        return Ok(None);
    }
    let base = format!("/s/{site}");
    let planned = i64::from(PlanLimits::for_plan(plan).render_pages);
    let empty = |kind: &'static str, line: String| RenderCard {
        base: base.clone(),
        kind,
        line,
        progress: String::new(),
        aside: String::new(),
        note: None,
        findings: Vec::new(),
        pages: Vec::new(),
        nothing_changed: false,
        poll: 1,
    };
    if planned == 0 {
        return Ok(Some(empty(
            "upsell",
            "See what your key pages look like once JavaScript runs: title, H1, canonical, \
             robots, words and links, raw HTML next to rendered. Lite renders 10 key pages per \
             crawl, Pro 20."
                .to_owned(),
        )));
    }
    let Some(sample) = store::for_crawl(&state.pool, crawl_id).await? else {
        return Ok(Some(empty(
            "next",
            format!(
                "The next crawl renders a sample of {planned} key pages in headless Chrome, to \
                 compare with their HTML as served. Not a rendered crawl."
            ),
        )));
    };
    let pages = store::pages(&state.pool, sample.id).await?;
    Ok(Some(done_card(base, &sample, &pages)))
}

/// [`card`], for its `poll`th poll.
async fn card_for_poll(
    state: &AppState,
    site: Uuid,
    crawl_id: Uuid,
    plan: Plan,
    poll: u32,
) -> Result<Option<RenderCard>, AppError> {
    Ok(card(state, site, crawl_id, plan).await?.map(|mut c| {
        c.poll = poll;
        c
    }))
}

fn done_card(base: String, sample: &Sample, pages: &[SamplePage]) -> RenderCard {
    let rows: Vec<PageRow> = pages.iter().map(|p| page_row(&base, p)).collect();
    let rendered = pages
        .iter()
        .filter(|p| p.status == PageStatus::Done)
        .count();
    let failed = pages
        .iter()
        .filter(|p| p.status == PageStatus::Failed)
        .count();
    let running = matches!(sample.status, SampleStatus::Queued | SampleStatus::Running);
    let findings: Vec<FindingRow> = match &sample.summary {
        Some(s) => s
            .counts()
            .into_iter()
            .map(|(id, n)| FindingRow {
                title: check_title(id),
                count: format!("{} page{}", n, if n == 1 { "" } else { "s" }),
            })
            .collect(),
        None => {
            // Still rendering: the pages done so far.
            let mut counts: Vec<(CheckId, u32)> = Vec::new();
            for p in pages {
                for id in &p.findings {
                    match counts.iter_mut().find(|(c, _)| c == id) {
                        Some(e) => e.1 += 1,
                        None => counts.push((*id, 1)),
                    }
                }
            }
            counts.sort_by_key(|(c, _)| *c);
            counts
                .into_iter()
                .map(|(id, n)| FindingRow {
                    title: check_title(id),
                    count: format!("{} page{}", n, if n == 1 { "" } else { "s" }),
                })
                .collect()
        }
    };
    let note = match sample.status {
        SampleStatus::Superseded => Some(
            "A newer crawl's sample replaced this one before it finished; the pages rendered \
             before that are kept."
                .to_owned(),
        ),
        _ => sample.failure_reason.clone(),
    };
    RenderCard {
        base,
        kind: if running { "running" } else { "done" },
        line: if sample.pages_total == 0 {
            "The sample renders key pages in headless Chrome. Not a rendered crawl.".to_owned()
        } else {
            sample_line(i64::from(sample.pages_total))
        },
        progress: if running {
            if sample.pages_done == 0 && sample.status == SampleStatus::Queued {
                format!(
                    "Waiting for its turn to render {} pages",
                    sample.pages_total
                )
            } else {
                format!(
                    "Rendering {} of {} pages",
                    sample.pages_done, sample.pages_total
                )
            }
        } else {
            String::new()
        },
        aside: if sample.pages_total == 0 {
            "no pages to render".to_owned()
        } else if failed > 0 {
            format!("{rendered} rendered, {failed} failed")
        } else {
            format!("{rendered} rendered")
        },
        nothing_changed: !running && rendered > 0 && findings.is_empty(),
        note,
        findings,
        pages: rows,
        poll: 1,
    }
}

#[derive(Template)]
#[template(path = "audit/render_card.html")]
struct CardPartial {
    r: RenderCard,
}

/// The card alone, for its own polling while the sample renders.
async fn partial(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(site): Path<String>,
    Query(q): Query<PollQuery>,
) -> Result<Response, AppError> {
    // 286 tells htmx to stop polling: nothing (more) to show here.
    let stop = || {
        axum::http::StatusCode::from_u16(286)
            .unwrap_or(axum::http::StatusCode::NO_CONTENT)
            .into_response()
    };
    let site = load_site(&state, &user, site_id(&site)?).await?;
    let Some(crawl) = codoseo_store::crawls::latest_done(&state.pool, site.id).await? else {
        return Ok(stop());
    };
    let poll = q.n.unwrap_or(1).min(MAX_POLLS + 1);
    match card_for_poll(&state, site.id, crawl.id, user.account.plan, poll).await? {
        Some(r) => Ok(html(&CardPartial { r })?.into_response()),
        None => Ok(stop()),
    }
}

#[derive(serde::Deserialize)]
struct PollQuery {
    n: Option<u32>,
}

/// The explorer's Rendered tab for one sampled page.
pub struct RenderedTab {
    pub row: PageRow,
    pub line: String,
}

/// The sampled page of `crawl_id` at `url_hash`, if the install has a browser, the plan
/// includes the sample and the page was sampled.
pub async fn sampled_page(
    state: &AppState,
    plan: Plan,
    crawl_id: Uuid,
    url_hash: u64,
) -> Result<Option<(Sample, SamplePage)>, AppError> {
    // Off, or a plan without the sample (after a downgrade): as on the card, nothing shows.
    if !state.config.render || PlanLimits::for_plan(plan).render_pages == 0 {
        return Ok(None);
    }
    let Some(sample) = store::for_crawl(&state.pool, crawl_id).await? else {
        return Ok(None);
    };
    let page = store::pages(&state.pool, sample.id)
        .await?
        .into_iter()
        .find(|p| p.url_hash as u64 == url_hash);
    Ok(page.map(|p| (sample, p)))
}

/// The Rendered tab for a sampled page.
pub fn rendered_tab(base: &str, sample: &Sample, page: &SamplePage) -> RenderedTab {
    RenderedTab {
        row: page_row(base, page),
        line: sample_line(i64::from(sample.pages_total)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_copy_has_no_em_dash() {
        for s in [
            sample_line(1),
            sample_line(20),
            "Not rendered: the sample ended first".to_owned(),
        ] {
            assert!(!s.contains('\u{2014}'), "{s}");
        }
        assert_eq!(
            sample_line(10),
            "A sample of 10 key pages rendered in headless Chrome. Not a rendered crawl."
        );
    }
}
