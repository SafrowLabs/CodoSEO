//! `/s/{site}/exports`: every download for the site's latest finished crawl in one place, and
//! the downloads themselves.
//!
//! - `/s/{site}/export.csv` (the pages, in [`crate::routes::export`]) and `/s/{site}/export.xlsx`
//!   (the same as a spreadsheet), with the explorer's `filter` and `q`;
//! - `/s/{site}/exports/{name}.csv` and `.xlsx`: `issue-{check}` (the pages failing one check,
//!   with the explorer's `q`), `all-issues`, `links-to-broken-pages`, `links-to-redirects`,
//!   `internal-links`, `redirect-chains` and `broken-external`;
//! - `/s/{site}/exports/sitemap.xml`, and `sitemap-{n}.xml` when it is split.
//!
//! Access is the pages export's: the site must be the user's (`load_site`, so anyone else gets
//! a 404), and there must be a finished crawl. The demo and no-signup audits have no site
//! behind them and link to none of this.
//!
//! CSV streams in batches. A spreadsheet is built only up to [`table::XLSX_MAX_ROWS`] rows;
//! above that the link answers with a page offering the CSV instead. A file the crawl has no
//! data for (it was stored before CodoSEO kept that data) answers with a page saying so.

pub mod columns;
pub mod sitemap;
pub mod table;

use std::collections::HashMap;
use std::io;
use std::sync::Arc;

use askama::Template;
use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderValue, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use codoseo_checks::{Scope, Thresholds, def, title_for};
use codoseo_core::check::CheckId;
use codoseo_store::crawls::Crawl;
use codoseo_store::explorer::PageFilter;
use codoseo_store::exports::{self as store, BrokenCursor, LinkProblem};
use codoseo_store::graph::StoredGraph;
use codoseo_store::sites::Site;
use futures_util::{Stream, stream};
use serde::Deserialize;
use sqlx::PgPool;
use time::{Date, OffsetDateTime};
use uuid::Uuid;

use self::columns::{Col, Shape};
use self::table::{Cell, Row, Sheet, XLSX_MAX_ROWS};
use crate::auth::{CurrentUser, load_site};
use crate::error::AppError;
use crate::fmt;
use crate::layout::{Screen, Shell};
use crate::render::html;
use crate::routes::audit_fix::{seo_hint, severity_label, severity_slug};
use crate::state::AppState;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/s/{site}/exports", get(page))
        .route("/s/{site}/export.xlsx", get(pages_xlsx))
        .route("/s/{site}/exports/{file}", get(file))
}

/// Rows per database read and per CSV chunk.
const BATCH: i64 = 1000;
/// Failing pages read at once for a check whose rows are its links: each brings its links.
const LINK_PAGE_BATCH: i64 = 200;
/// URLs per sitemap chunk.
const SITEMAP_BATCH: i64 = 5000;
/// The migration that started keeping what pages link to or load on other sites that is gone.
const BROKEN_TARGETS_MIGRATION: i64 = 28;

/// The column name every links download uses for the link text: the crawl keeps the first link
/// from one page to another, so this is that link's text, not every link's.
pub const LINK_TEXT: &str = "Link text (first link per page pair)";

/// What a download lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Every page, as the pages CSV.
    Pages,
    /// The pages failing one check.
    Issue(CheckId),
    /// One row per page per failing check, worst first.
    AllIssues,
    /// Every link between two pages (one per pair), from the stored link graph.
    Inlinks,
    /// Every link to a page that is gone.
    LinksBroken,
    /// Every link to a page that redirects.
    LinksRedirect,
    /// Every redirecting page, hop by hop.
    Chains,
    /// Broken links to other sites, images, scripts and stylesheets, with the pages using them.
    BrokenExternal,
}

impl Kind {
    /// The name in the download's URL and file name (the pages export uses its filter's key).
    pub fn slug(self) -> String {
        match self {
            Kind::Pages => "pages".to_owned(),
            Kind::Issue(id) => format!("issue-{}", id.slug()),
            Kind::AllIssues => "all-issues".to_owned(),
            Kind::Inlinks => "internal-links".to_owned(),
            Kind::LinksBroken => "links-to-broken-pages".to_owned(),
            Kind::LinksRedirect => "links-to-redirects".to_owned(),
            Kind::Chains => "redirect-chains".to_owned(),
            Kind::BrokenExternal => "broken-external".to_owned(),
        }
    }

    pub fn parse(s: &str) -> Option<Kind> {
        if let Some(check) = s.strip_prefix("issue-") {
            return CheckId::from_slug(check)
                .filter(|id| def(*id).scope != Scope::SiteWide)
                .map(Kind::Issue);
        }
        [
            Kind::AllIssues,
            Kind::Inlinks,
            Kind::LinksBroken,
            Kind::LinksRedirect,
            Kind::Chains,
            Kind::BrokenExternal,
        ]
        .into_iter()
        .find(|k| k.slug() == s)
    }
}

/// The two spreadsheet formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Csv,
    Xlsx,
}

impl Format {
    fn ext(self) -> &'static str {
        match self {
            Format::Csv => "csv",
            Format::Xlsx => "xlsx",
        }
    }
}

/// The href of a download: `{base}/exports/issue-title_missing.csv?q=blog`.
pub fn href(base: &str, kind: Kind, format: Format, filter: PageFilter, q: &str) -> String {
    let mut url = match kind {
        Kind::Pages => format!("{base}/export.{}", format.ext()),
        _ => format!("{base}/exports/{}.{}", kind.slug(), format.ext()),
    };
    let mut params = Vec::new();
    if kind == Kind::Pages && filter != PageFilter::All {
        params.push(format!("filter={}", urlencode(&filter.key())));
    }
    if matches!(kind, Kind::Pages | Kind::Issue(_)) && !q.trim().is_empty() {
        params.push(format!("q={}", urlencode(q.trim())));
    }
    if !params.is_empty() {
        url.push('?');
        url.push_str(&params.join("&"));
    }
    url
}

/// The downloads of what the explorer shows, `(CSV, Excel)`: a check's own download for a check
/// filter, else the pages export with the filter. Both keep the search.
pub fn explorer_downloads(base: &str, filter: PageFilter, q: &str) -> (String, String) {
    let kind = match filter {
        PageFilter::Check(id) if def(id).scope != Scope::SiteWide => Kind::Issue(id),
        _ => Kind::Pages,
    };
    (
        href(base, kind, Format::Csv, filter, q),
        href(base, kind, Format::Xlsx, filter, q),
    )
}

fn urlencode(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

#[derive(Deserialize, Default)]
struct ExportQuery {
    filter: Option<String>,
    q: Option<String>,
}

impl ExportQuery {
    fn q(&self) -> Option<String> {
        self.q
            .as_deref()
            .map(str::trim)
            .filter(|q| !q.is_empty())
            .map(str::to_owned)
    }
}

/// The site, if it is the user's, and its latest finished crawl.
async fn site_and_crawl(
    state: &AppState,
    user: &CurrentUser,
    site: &str,
) -> Result<(Site, Crawl), AppError> {
    let site = load_site(state, user, crate::routes::audit::site_id(site)?).await?;
    let crawl = codoseo_store::crawls::latest_done(&state.pool, site.id)
        .await?
        .ok_or_else(|| {
            AppError::BadRequest("There's no finished crawl to export yet.".to_owned())
        })?;
    Ok((site, crawl))
}

/// `GET /s/{site}/export.xlsx`: the pages CSV as a spreadsheet.
async fn pages_xlsx(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(site): Path<String>,
    Query(query): Query<ExportQuery>,
) -> Result<Response, AppError> {
    let (site, crawl) = site_and_crawl(&state, &user, &site).await?;
    let filter = PageFilter::parse(query.filter.as_deref().unwrap_or_default());
    let q = query.q();
    let req = Request {
        state: &state,
        user: &user,
        site: &site,
        crawl: &crawl,
        kind: Kind::Pages,
        filter,
        q,
    };
    xlsx(req).await
}

/// `GET /s/{site}/exports/{file}`.
async fn file(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((site, file)): Path<(String, String)>,
    Query(query): Query<ExportQuery>,
) -> Result<Response, AppError> {
    let (site, crawl) = site_and_crawl(&state, &user, &site).await?;
    if file == "sitemap.xml" {
        return sitemap_file(&state, &site, &crawl, None).await;
    }
    if let Some(n) = file
        .strip_prefix("sitemap-")
        .and_then(|f| f.strip_suffix(".xml"))
    {
        let n: usize = n.parse().map_err(|_| AppError::NotFound)?;
        return sitemap_file(&state, &site, &crawl, Some(n)).await;
    }
    let (name, ext) = file.rsplit_once('.').ok_or(AppError::NotFound)?;
    let format = match ext {
        "csv" => Format::Csv,
        "xlsx" => Format::Xlsx,
        _ => return Err(AppError::NotFound),
    };
    let kind = Kind::parse(name).ok_or(AppError::NotFound)?;
    let req = Request {
        state: &state,
        user: &user,
        site: &site,
        crawl: &crawl,
        kind,
        filter: PageFilter::All,
        q: matches!(kind, Kind::Issue(_)).then(|| query.q()).flatten(),
    };
    if let Some(why) = unavailable(&state.pool, &crawl, kind).await? {
        return notice(
            &req,
            "This file isn't available for this crawl",
            why,
            Vec::new(),
        )
        .await;
    }
    match format {
        Format::Csv => csv(req).await,
        Format::Xlsx => xlsx(req).await,
    }
}

/// One download being answered.
struct Request<'a> {
    state: &'a AppState,
    user: &'a CurrentUser,
    site: &'a Site,
    crawl: &'a Crawl,
    kind: Kind,
    filter: PageFilter,
    q: Option<String>,
}

impl Request<'_> {
    fn file_name(&self, format: Format) -> String {
        let day = self
            .crawl
            .finished_at
            .unwrap_or_else(OffsetDateTime::now_utc)
            .date();
        let slug = match self.kind {
            Kind::Pages => self.filter.key(),
            k => k.slug(),
        };
        file_name(&self.site.domain, &slug, day, format.ext())
    }
}

/// `example.com-issue-title_missing-2026-10-04.xlsx`: the domain and the download's name
/// made file-safe, and the day the crawl finished.
pub fn file_name(domain: &str, slug: &str, day: Date, ext: &str) -> String {
    let safe = |s: &str| -> String {
        s.chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                    c
                } else {
                    '-'
                }
            })
            .collect()
    };
    format!(
        "{}-{}-{:04}-{:02}-{:02}.{ext}",
        safe(domain),
        safe(slug),
        day.year(),
        u8::from(day.month()),
        day.day()
    )
}

/// Why the crawl has no data for `kind`, in words for the site owner; `None` when it has.
async fn unavailable(pool: &PgPool, crawl: &Crawl, kind: Kind) -> Result<Option<String>, AppError> {
    match kind {
        Kind::Inlinks => {
            if store::graph_edges(pool, crawl.id).await?.is_none() {
                return Ok(Some(format!(
                    "Crawl #{} was stored before CodoSEO kept every link between your pages, so \
                     this file can't be made from it. Run a new crawl and it will be here.",
                    crawl.number
                )));
            }
        }
        Kind::BrokenExternal
        | Kind::Issue(
            CheckId::LinksToBrokenExternal | CheckId::BrokenImages | CheckId::BrokenResources,
        ) => {
            if before_broken_targets(pool, crawl).await? {
                return Ok(Some(format!(
                    "Crawl #{} ran before CodoSEO checked links to other sites, images, scripts \
                     and stylesheets, so it has nothing to list. Run a new crawl and it will be \
                     here.",
                    crawl.number
                )));
            }
        }
        _ => {}
    }
    Ok(None)
}

/// Whether the crawl finished before broken links to other sites were kept.
async fn before_broken_targets(pool: &PgPool, crawl: &Crawl) -> Result<bool, AppError> {
    let since = store::migration_installed_at(pool, BROKEN_TARGETS_MIGRATION).await?;
    Ok(match (since, crawl.finished_at) {
        (Some(since), Some(done)) => done < since,
        _ => false,
    })
}

// ── What a download lists ───────────────────────────────────────────────

/// The rows of a download, read in batches.
struct Feed {
    pool: PgPool,
    crawl_id: Uuid,
    src: Source,
    done: bool,
}

/// Where a download is in its rows.
enum Source {
    Pages {
        filter: PageFilter,
        q: Option<String>,
        after: i64,
    },
    IssuePages {
        check: CheckId,
        cols: &'static [Col],
        q: Option<String>,
        after: i64,
    },
    IssueLinks {
        check: CheckId,
        problem: LinkProblem,
        q: Option<String>,
        after: i64,
    },
    IssueExternal {
        check: CheckId,
        kinds: &'static [&'static str],
        q: Option<String>,
        after: i64,
    },
    AllIssues {
        /// The failing checks with each one's title and fix, worst first.
        checks: Vec<(CheckId, String, &'static str)>,
        at: usize,
        after: i64,
    },
    ProblemLinks {
        problem: LinkProblem,
        after: (i64, i64),
    },
    Chains {
        after: i64,
    },
    Broken {
        after: Option<BrokenCursor>,
    },
    Inlinks {
        graph: Arc<StoredGraph>,
        names: Arc<HashMap<u64, (String, u16)>>,
        /// The target page being listed, and how many of its links are sent.
        page: u32,
        skip: usize,
    },
}

/// Redirect hops a chain row has columns for; longer chains put the rest in one cell.
const CHAIN_HOP_COLUMNS: usize = 5;

impl Feed {
    /// The header row.
    fn header(&self) -> Vec<String> {
        let own = |cols: &[&str]| cols.iter().map(|c| (*c).to_owned()).collect();
        match &self.src {
            Source::Pages { .. } => own(&crate::routes::export::COLUMNS),
            Source::IssuePages { cols, .. } => columns::headers(cols),
            Source::IssueLinks { problem, .. } => {
                let mut h = vec!["Address", "Status", "Title", "Links to", "Target status"];
                if *problem == LinkProblem::Redirect {
                    h.push("Target redirects to");
                }
                h.extend([LINK_TEXT, "Nofollow"]);
                own(&h)
            }
            Source::IssueExternal { .. } => own(&[
                "Address",
                "Status",
                "Title",
                "Broken address",
                "Type",
                "Its status",
            ]),
            Source::AllIssues { .. } => own(&[
                "Address",
                "Status",
                "Severity",
                "Issue",
                "Check ID",
                "How to fix",
            ]),
            Source::ProblemLinks {
                problem: LinkProblem::Broken,
                ..
            } => own(&[
                "Broken page",
                "Status",
                "Linked from",
                LINK_TEXT,
                "Nofollow",
            ]),
            Source::ProblemLinks {
                problem: LinkProblem::Redirect,
                ..
            } => own(&[
                "Redirecting page",
                "Status",
                "Redirects to",
                "Linked from",
                LINK_TEXT,
                "Nofollow",
            ]),
            Source::Chains { .. } => {
                let mut h = vec!["Start URL".to_owned(), "Hops".to_owned()];
                for n in 1..=CHAIN_HOP_COLUMNS {
                    h.push(format!("Hop {n} status"));
                    h.push(format!("Hop {n} URL"));
                }
                h.extend(
                    [
                        "More hops",
                        "Final URL",
                        "Final status",
                        "Never lands (loop or too many redirects)",
                        "Temporary redirect on the way",
                        "Linked from (pages)",
                        "Linked from (first 5)",
                    ]
                    .map(str::to_owned),
                );
                h
            }
            Source::Broken { .. } => own(&["Broken address", "Type", "Status", "Used on page"]),
            Source::Inlinks { .. } => own(&[
                "Source URL",
                "Target URL",
                LINK_TEXT,
                "Nofollow",
                "Target status",
            ]),
        }
    }

    /// The next batch of rows; `None` once every row is out.
    async fn next(&mut self) -> Result<Option<Vec<Row>>, sqlx::Error> {
        while !self.done {
            let (rows, last) = self.read().await?;
            self.done = last;
            if !rows.is_empty() {
                return Ok(Some(rows));
            }
        }
        Ok(None)
    }

    /// One read: the rows, and whether it was the last.
    async fn read(&mut self) -> Result<(Vec<Row>, bool), sqlx::Error> {
        let (pool, crawl) = (&self.pool, self.crawl_id);
        match &mut self.src {
            Source::Pages { filter, q, after } => {
                let rows =
                    codoseo_store::export::batch(pool, crawl, *filter, q.as_deref(), *after, BATCH)
                        .await?;
                if let Some(last) = rows.last() {
                    *after = last.id;
                }
                let last = (rows.len() as i64) < BATCH;
                Ok((rows.iter().map(page_row).collect(), last))
            }
            Source::IssuePages {
                check,
                cols,
                q,
                after,
            } => {
                let pages = store::issue_pages(
                    pool,
                    crawl,
                    PageFilter::Check(*check),
                    q.as_deref(),
                    *after,
                    BATCH,
                )
                .await?;
                if let Some(last) = pages.last() {
                    *after = last.id;
                }
                let last = (pages.len() as i64) < BATCH;
                Ok((pages.iter().map(|p| columns::row(cols, p)).collect(), last))
            }
            Source::IssueLinks {
                check,
                problem,
                q,
                after,
            } => {
                let pages = store::issue_pages(
                    pool,
                    crawl,
                    PageFilter::Check(*check),
                    q.as_deref(),
                    *after,
                    LINK_PAGE_BATCH,
                )
                .await?;
                if let Some(last) = pages.last() {
                    *after = last.id;
                }
                let last = (pages.len() as i64) < LINK_PAGE_BATCH;
                let urls: Vec<String> = pages.iter().map(|p| p.url.clone()).collect();
                let links = store::problem_links_from(pool, crawl, *problem, &urls).await?;
                let mut by_page: HashMap<&str, Vec<&store::ProblemLink>> = HashMap::new();
                for l in &links {
                    by_page.entry(l.from_url.as_str()).or_default().push(l);
                }
                let redirect = *problem == LinkProblem::Redirect;
                let mut rows = Vec::new();
                for p in &pages {
                    let head = [
                        Cell::text(&p.url),
                        Cell::int(p.status),
                        Cell::opt(p.title.as_deref()),
                    ];
                    match by_page.get(p.url.as_str()) {
                        Some(links) => {
                            for l in links {
                                let mut r = head.to_vec();
                                r.push(Cell::text(&l.target_url));
                                r.push(Cell::int(l.target_status));
                                if redirect {
                                    r.push(Cell::opt(l.target_redirect.as_deref()));
                                }
                                r.push(Cell::opt(l.anchor_text.as_deref()));
                                r.push(Cell::yes_no(l.nofollow));
                                rows.push(r);
                            }
                        }
                        // The page fails the check but no link of it was kept: the row says
                        // so with empty link cells rather than leaving the page out.
                        None => {
                            let mut r = head.to_vec();
                            r.resize(if redirect { 8 } else { 7 }, Cell::Empty);
                            rows.push(r);
                        }
                    }
                }
                Ok((rows, last))
            }
            Source::IssueExternal {
                check,
                kinds,
                q,
                after,
            } => {
                let pages = store::issue_pages(
                    pool,
                    crawl,
                    PageFilter::Check(*check),
                    q.as_deref(),
                    *after,
                    LINK_PAGE_BATCH,
                )
                .await?;
                if let Some(last) = pages.last() {
                    *after = last.id;
                }
                let last = (pages.len() as i64) < LINK_PAGE_BATCH;
                let hashes: Vec<u64> = pages.iter().map(|p| p.url_hash).collect();
                let uses = store::broken_uses_on(pool, crawl, kinds, &hashes).await?;
                let mut by_page: HashMap<u64, Vec<&store::BrokenUse>> = HashMap::new();
                for u in &uses {
                    by_page.entry(u.from_url_hash).or_default().push(u);
                }
                let mut rows = Vec::new();
                for p in &pages {
                    let head = [
                        Cell::text(&p.url),
                        Cell::int(p.status),
                        Cell::opt(p.title.as_deref()),
                    ];
                    match by_page.get(&p.url_hash) {
                        Some(uses) => {
                            for u in uses {
                                let mut r = head.to_vec();
                                r.extend([
                                    Cell::text(&u.target_url),
                                    Cell::text(kind_label(&u.kind)),
                                    status_cell(u.status),
                                ]);
                                rows.push(r);
                            }
                        }
                        None => {
                            let mut r = head.to_vec();
                            r.resize(6, Cell::Empty);
                            rows.push(r);
                        }
                    }
                }
                Ok((rows, last))
            }
            Source::AllIssues { checks, at, after } => {
                let Some((check, title, fix)) = checks.get(*at) else {
                    return Ok((Vec::new(), true));
                };
                let pages = store::check_pages(pool, crawl, *check, *after, BATCH).await?;
                let severity = severity_label(def(*check).severity);
                let rows = pages
                    .iter()
                    .map(|(_, url, status)| {
                        vec![
                            Cell::text(url),
                            Cell::int(*status),
                            Cell::text(severity),
                            Cell::text(title.as_str()),
                            Cell::text(check.slug()),
                            Cell::text(*fix),
                        ]
                    })
                    .collect();
                if (pages.len() as i64) < BATCH {
                    *at += 1;
                    *after = 0;
                } else if let Some((id, _, _)) = pages.last() {
                    *after = *id;
                }
                Ok((rows, *at >= checks.len()))
            }
            Source::ProblemLinks { problem, after } => {
                let links = store::problem_links(pool, crawl, *problem, *after, BATCH).await?;
                if let Some(l) = links.last() {
                    *after = (l.target_id, l.id);
                }
                let last = (links.len() as i64) < BATCH;
                let redirect = *problem == LinkProblem::Redirect;
                let rows = links
                    .iter()
                    .map(|l| {
                        let mut r = vec![Cell::text(&l.target_url), status_cell(l.target_status)];
                        if redirect {
                            r.push(Cell::text(
                                l.target_redirect
                                    .as_deref()
                                    .unwrap_or("(never lands: a loop or too many redirects)"),
                            ));
                        }
                        r.extend([
                            Cell::text(&l.from_url),
                            Cell::opt(l.anchor_text.as_deref()),
                            Cell::yes_no(l.nofollow),
                        ]);
                        r
                    })
                    .collect();
                Ok((rows, last))
            }
            Source::Chains { after } => {
                let chains = store::redirect_chains(pool, crawl, *after, BATCH).await?;
                if let Some(c) = chains.last() {
                    *after = c.id;
                }
                let last = (chains.len() as i64) < BATCH;
                Ok((chains.iter().map(chain_row).collect(), last))
            }
            Source::Broken { after } => {
                let uses = store::broken_uses(pool, crawl, after.as_ref(), BATCH).await?;
                if let Some(u) = uses.last() {
                    *after = Some((
                        u.target_url.clone(),
                        u.kind.clone(),
                        codoseo_store::hash::to_db(u.from_url_hash),
                    ));
                }
                let last = (uses.len() as i64) < BATCH;
                let rows = uses
                    .iter()
                    .map(|u| {
                        vec![
                            Cell::text(&u.target_url),
                            Cell::text(kind_label(&u.kind)),
                            status_cell(u.status),
                            Cell::opt(u.from_url.as_deref()),
                        ]
                    })
                    .collect();
                Ok((rows, last))
            }
            Source::Inlinks {
                graph,
                names,
                page,
                skip,
            } => {
                let mut rows = Vec::new();
                let total = graph.pages.len() as u32;
                let name = |i: u32| -> (&str, Option<u16>) {
                    graph
                        .pages
                        .get(i as usize)
                        .and_then(|p| names.get(&p.url_hash))
                        .map_or(("", None), |(u, s)| (u.as_str(), Some(*s)))
                };
                while *page < total && (rows.len() as i64) < BATCH {
                    let (target, status) = name(*page);
                    let room = BATCH as usize - rows.len();
                    let mut taken = 0;
                    for e in graph.inlinks(*page).skip(*skip).take(room) {
                        rows.push(vec![
                            Cell::text(name(e.from).0),
                            Cell::text(target),
                            Cell::text(graph.anchor(e)),
                            Cell::yes_no(e.nofollow),
                            Cell::opt_int(status),
                        ]);
                        taken += 1;
                    }
                    if *skip + taken < graph.inlinks(*page).count() {
                        *skip += taken;
                    } else {
                        *page += 1;
                        *skip = 0;
                    }
                }
                Ok((rows, *page >= total))
            }
        }
    }
}

/// A row of the pages download, as the pages CSV has it (text cells raw, numbers as numbers).
fn page_row(r: &codoseo_store::export::ExportRow) -> Row {
    let len = |s: &Option<String>| {
        Cell::int(i64::try_from(s.as_deref().map_or(0, |s| s.chars().count())).unwrap_or(0))
    };
    let issues: Vec<&str> = CheckId::ALL
        .iter()
        .filter(|c| r.issues.contains(**c))
        .map(|c| c.slug())
        .collect();
    vec![
        Cell::text(&r.url),
        Cell::int(r.status),
        Cell::text(columns::indexability_label(r.indexability)),
        Cell::opt(r.content_type.as_deref()),
        Cell::opt(r.title.as_deref()),
        len(&r.title),
        Cell::opt(r.meta_description.as_deref()),
        len(&r.meta_description),
        Cell::opt(r.h1.as_deref()),
        Cell::opt(r.canonical.as_deref()),
        Cell::opt(r.meta_robots.as_deref()),
        Cell::opt(r.x_robots_tag.as_deref()),
        Cell::opt_int(r.word_count),
        Cell::opt_int(r.depth),
        Cell::int(r.inlinks),
        Cell::int(r.outlinks_internal),
        Cell::int(r.outlinks_external),
        Cell::opt_int(r.response_ms),
        Cell::opt_int(r.size_bytes.and_then(|n| i64::try_from(n).ok())),
        Cell::yes_no(r.in_sitemap),
        Cell::opt(r.redirect_target.as_deref()),
        Cell::text(issues.join("; ")),
    ]
}

fn chain_row(c: &store::ChainRow) -> Row {
    let mut r = vec![
        Cell::text(&c.url),
        Cell::int(i64::try_from(c.hops.len()).unwrap_or(0)),
    ];
    for n in 0..CHAIN_HOP_COLUMNS {
        match c.hops.get(n) {
            Some((status, url)) => r.extend([Cell::int(*status), Cell::text(url)]),
            None => r.extend([Cell::Empty, Cell::Empty]),
        }
    }
    let more: Vec<String> = c
        .hops
        .iter()
        .skip(CHAIN_HOP_COLUMNS)
        .map(|(s, u)| format!("{s} {u}"))
        .collect();
    r.push(if more.is_empty() {
        Cell::Empty
    } else {
        Cell::text(more.join(" > "))
    });
    r.push(Cell::opt(c.target.as_deref()));
    r.push(match (&c.target, c.target_status) {
        (Some(_), Some(s)) => status_cell(s),
        (Some(_), None) => Cell::text("not crawled"),
        (None, _) => Cell::Empty,
    });
    r.push(Cell::yes_no(c.target.is_none()));
    r.push(Cell::yes_no(
        c.hops.iter().any(|(s, _)| matches!(s, 302 | 303 | 307)),
    ));
    r.push(Cell::int(c.inlinks));
    r.push(Cell::text(c.linked_from.join(" ")));
    r
}

/// A status code, or `no answer` for 0 (no such host, refused, timed out).
fn status_cell(status: u16) -> Cell {
    if status == 0 {
        Cell::text("no answer")
    } else {
        Cell::int(status)
    }
}

fn kind_label(kind: &str) -> &'static str {
    match kind {
        "link" => "Link",
        "image" => "Image",
        "script" => "Script",
        "stylesheet" => "Stylesheet",
        _ => "Other",
    }
}

/// The failing checks with a page bit, worst first, then in check order, each with its title
/// under the site's thresholds and its one-line fix.
fn work_list(
    counts: &[(CheckId, i64)],
    thresholds: &Thresholds,
) -> Vec<(CheckId, String, &'static str)> {
    let mut checks: Vec<CheckId> = counts
        .iter()
        .map(|(id, _)| *id)
        .filter(|id| def(*id).scope != Scope::SiteWide)
        .collect();
    checks.sort_by_key(|id| (def(*id).severity, *id as u8));
    checks
        .into_iter()
        .map(|id| (id, title_for(id, thresholds).into_owned(), seo_hint(id).1))
        .collect()
}

/// The download's rows, ready to read.
async fn feed(req: &Request<'_>) -> Result<Feed, AppError> {
    let pool = &req.state.pool;
    let crawl = req.crawl.id;
    let q = req.q.clone();
    let src = match req.kind {
        Kind::Pages => Source::Pages {
            filter: req.filter,
            q,
            after: 0,
        },
        Kind::Issue(check) => match columns::shape(check) {
            Shape::Pages(cols) => Source::IssuePages {
                check,
                cols,
                q,
                after: 0,
            },
            Shape::Links(problem) => Source::IssueLinks {
                check,
                problem,
                q,
                after: 0,
            },
            Shape::External(kinds) => Source::IssueExternal {
                check,
                kinds,
                q,
                after: 0,
            },
        },
        Kind::AllIssues => {
            let counts = store::check_counts(pool, crawl, PageFilter::All, None).await?;
            let thresholds = codoseo_store::policy::get(pool, req.site.id)
                .await?
                .thresholds();
            Source::AllIssues {
                checks: work_list(&counts, &thresholds),
                at: 0,
                after: 0,
            }
        }
        Kind::LinksBroken => Source::ProblemLinks {
            problem: LinkProblem::Broken,
            after: (0, 0),
        },
        Kind::LinksRedirect => Source::ProblemLinks {
            problem: LinkProblem::Redirect,
            after: (0, 0),
        },
        Kind::Chains => Source::Chains { after: 0 },
        Kind::BrokenExternal => Source::Broken { after: None },
        Kind::Inlinks => {
            // The graph and the page names are read once, here, and shared by every batch.
            let graph = codoseo_store::graph::load(pool, crawl)
                .await?
                .ok_or(AppError::NotFound)?;
            let names = store::page_names(pool, crawl).await?;
            Source::Inlinks {
                graph: Arc::new(graph),
                names: Arc::new(names),
                page: 0,
                skip: 0,
            }
        }
    };
    Ok(Feed {
        pool: pool.clone(),
        crawl_id: crawl,
        src,
        done: false,
    })
}

/// How many rows the download has.
async fn row_count(
    pool: &PgPool,
    crawl: Uuid,
    kind: Kind,
    filter: PageFilter,
    q: Option<&str>,
) -> Result<i64, AppError> {
    Ok(match kind {
        Kind::Pages => store::count_pages(pool, crawl, filter, q).await?,
        Kind::Issue(check) => match columns::shape(check) {
            Shape::Pages(_) => store::count_pages(pool, crawl, PageFilter::Check(check), q).await?,
            Shape::Links(problem) => {
                store::count_problem_links_from(pool, crawl, problem, PageFilter::Check(check), q)
                    .await?
            }
            Shape::External(kinds) => {
                store::count_broken_uses_on(pool, crawl, kinds, PageFilter::Check(check), q).await?
            }
        },
        Kind::AllIssues => store::check_counts(pool, crawl, PageFilter::All, None)
            .await?
            .iter()
            .filter(|(id, _)| def(*id).scope != Scope::SiteWide)
            .map(|(_, n)| n)
            .sum(),
        Kind::Inlinks => store::graph_edges(pool, crawl).await?.unwrap_or(0),
        Kind::LinksBroken => store::count_problem_links(pool, crawl, LinkProblem::Broken).await?,
        Kind::LinksRedirect => {
            store::count_problem_links(pool, crawl, LinkProblem::Redirect).await?
        }
        Kind::Chains => store::count_redirect_chains(pool, crawl).await?,
        Kind::BrokenExternal => store::count_broken_uses(pool, crawl).await?,
    })
}

// ── The two formats ─────────────────────────────────────────────────────

async fn csv(req: Request<'_>) -> Result<Response, AppError> {
    let feed = feed(&req).await?;
    let header = feed.header();
    let body = Body::from_stream(csv_chunks(feed, header));
    attachment("text/csv; charset=utf-8", &req.file_name(Format::Csv), body)
}

/// The CSV body, one chunk per batch, the header row with the first. A database error partway
/// is logged and ends the body with an error, so the client sees an interrupted download rather
/// than a file that looks complete.
fn csv_chunks(
    feed: Feed,
    header: Vec<String>,
) -> impl Stream<Item = Result<Bytes, io::Error>> + Send + 'static {
    stream::unfold(
        (feed, Some(header), false),
        |(mut feed, header, over)| async move {
            if over {
                return None;
            }
            match feed.next().await {
                Ok(Some(rows)) => {
                    let chunk = table::csv_chunk(header.as_deref(), &rows).map(Bytes::from);
                    let over = chunk.is_err();
                    Some((chunk, (feed, None, over)))
                }
                // No rows at all: the file is the header row alone.
                Ok(None) => header.map(|h| {
                    (
                        table::csv_chunk(Some(&h), &[]).map(Bytes::from),
                        (feed, None, true),
                    )
                }),
                Err(e) => {
                    tracing::error!(error = %e, crawl_id = %feed.crawl_id, "export failed partway");
                    Some((Err(io::Error::other(e)), (feed, None, true)))
                }
            }
        },
    )
}

async fn xlsx(req: Request<'_>) -> Result<Response, AppError> {
    let rows = row_count(
        &req.state.pool,
        req.crawl.id,
        req.kind,
        req.filter,
        req.q.as_deref(),
    )
    .await?;
    if rows > XLSX_MAX_ROWS {
        let csv_href = href(
            &format!("/s/{}", req.site.id),
            req.kind,
            Format::Csv,
            req.filter,
            req.q.as_deref().unwrap_or_default(),
        );
        return notice(
            &req,
            "Too big for a spreadsheet file",
            format!(
                "This file has {} rows. Spreadsheet files are made up to {} rows, so it is \
                 offered as CSV instead, which Excel, Numbers and Google Sheets open too.",
                fmt::thousands(rows),
                fmt::thousands(XLSX_MAX_ROWS)
            ),
            vec![("Download CSV".to_owned(), csv_href)],
        )
        .await;
    }
    let mut feed = feed(&req).await?;
    let header = feed.header();
    let mut sheet = Sheet::start(&header).await.map_err(AppError::internal)?;
    while let Some(batch) = feed.next().await? {
        // The count was read a moment ago; a file never grows past the cap whatever happened
        // since.
        let room = usize::try_from(XLSX_MAX_ROWS - sheet.rows()).unwrap_or(0);
        sheet
            .write(&batch[..batch.len().min(room)])
            .map_err(AppError::internal)?;
        if batch.len() >= room {
            break;
        }
    }
    let bytes = sheet.finish().await.map_err(AppError::internal)?;
    attachment(
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        &req.file_name(Format::Xlsx),
        Body::from(bytes),
    )
}

fn attachment(content_type: &'static str, file: &str, body: Body) -> Result<Response, AppError> {
    let disposition = format!("attachment; filename=\"{file}\"");
    Ok((
        [
            (header::CONTENT_TYPE, HeaderValue::from_static(content_type)),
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

// ── The sitemap ─────────────────────────────────────────────────────────

/// The scheme and host the sitemap lists pages of, ending in `/`: where the site's start URL
/// lands in the crawl (after its redirects), else the start URL's own.
async fn sitemap_origin(pool: &PgPool, site: &Site, crawl: &Crawl) -> Result<String, AppError> {
    let start = url::Url::parse(&site.start_url).map_err(AppError::internal)?;
    let landing = store::page_landing(pool, crawl.id, codoseo_core::url::url_hash(&start))
        .await?
        .and_then(|(url, target)| url::Url::parse(target.as_deref().unwrap_or(&url)).ok())
        .unwrap_or(start);
    Ok(format!("{}/", landing.origin().ascii_serialization()))
}

/// The files the sitemap splits into.
async fn sitemap_parts(
    pool: &PgPool,
    crawl: &Crawl,
    origin: &str,
) -> Result<Vec<sitemap::Part>, AppError> {
    let mut planner = sitemap::Planner::new(sitemap::Limits::SITEMAPS_ORG);
    store::for_each_sitemap_page(pool, crawl.id, origin, |id, url| planner.add(id, url)).await?;
    Ok(planner.finish())
}

/// `sitemap.xml` (`n` is `None`): the whole sitemap, or its index when it is split;
/// `sitemap-{n}.xml`: one file of a split sitemap.
async fn sitemap_file(
    state: &AppState,
    site: &Site,
    crawl: &Crawl,
    n: Option<usize>,
) -> Result<Response, AppError> {
    let pool = &state.pool;
    let origin = sitemap_origin(pool, site, crawl).await?;
    let parts = sitemap_parts(pool, crawl, &origin).await?;
    const XML: &str = "application/xml; charset=utf-8";
    let (part, name) = match n {
        None if parts.len() > 1 => {
            return attachment(
                XML,
                "sitemap.xml",
                Body::from(sitemap::index(&origin, parts.len())),
            );
        }
        None => (
            parts.first().copied().unwrap_or(sitemap::Part {
                after: 0,
                last: 0,
                urls: 0,
            }),
            "sitemap.xml".to_owned(),
        ),
        Some(n) if parts.len() > 1 && (1..=parts.len()).contains(&n) => {
            (parts[n - 1], sitemap::part_name(n))
        }
        Some(_) => return Err(AppError::NotFound),
    };
    let chunks = sitemap_chunks(pool.clone(), crawl.id, origin, part);
    attachment(XML, &name, Body::from_stream(chunks))
}

/// One sitemap file as it streams: the opening, the URLs in batches, the closing.
fn sitemap_chunks(
    pool: PgPool,
    crawl_id: Uuid,
    origin: String,
    part: sitemap::Part,
) -> impl Stream<Item = Result<Bytes, io::Error>> + Send + 'static {
    // `after` is the last page sent; `None` once the closing tag is out.
    let start = (pool, origin, Some(part.after), true);
    stream::unfold(start, move |(pool, origin, after, open)| async move {
        let after = after?;
        let mut out = String::new();
        if open {
            out.push_str(sitemap::URLSET_OPEN);
        }
        if part.urls == 0 {
            out.push_str(sitemap::URLSET_CLOSE);
            return Some((Ok(Bytes::from(out)), (pool, origin, None, false)));
        }
        match store::sitemap_pages(&pool, crawl_id, &origin, after, part.last, SITEMAP_BATCH).await
        {
            Ok(rows) => {
                for (_, url) in &rows {
                    out.push_str(&sitemap::entry(url));
                }
                let next = match rows.last() {
                    Some((id, _)) if (rows.len() as i64) == SITEMAP_BATCH && *id < part.last => {
                        Some(*id)
                    }
                    _ => {
                        out.push_str(sitemap::URLSET_CLOSE);
                        None
                    }
                };
                Some((Ok(Bytes::from(out)), (pool, origin, next, false)))
            }
            Err(e) => {
                tracing::error!(error = %e, %crawl_id, "sitemap failed partway");
                Some((Err(io::Error::other(e)), (pool, origin, None, false)))
            }
        }
    })
}

// ── Pages ───────────────────────────────────────────────────────────────

/// What a page about a download says instead of the file.
#[derive(Template)]
#[template(path = "exports/notice.html")]
pub struct NoticePage {
    pub shell: Shell,
    pub base: String,
    pub title: String,
    pub message: String,
    pub links: Vec<(String, String)>,
}

async fn notice(
    req: &Request<'_>,
    title: &str,
    message: String,
    links: Vec<(String, String)>,
) -> Result<Response, AppError> {
    let shell = Shell::load(req.state, req.user, Some(req.site), Screen::Exports).await?;
    Ok(html(&NoticePage {
        shell,
        base: format!("/s/{}", req.site.id),
        title: title.to_owned(),
        message,
        links,
    })?
    .into_response())
}

#[derive(Template)]
#[template(path = "exports/index.html")]
pub struct ExportsPage {
    pub shell: Shell,
    pub base: String,
    pub view: Option<ExportsView>,
}

pub struct ExportsView {
    /// `Crawl #12, finished 2 Dec 2026`
    pub crawl: String,
    /// `50,000`
    pub cap: String,
    pub all_issues: Item,
    pub issues: Vec<IssueItem>,
    pub pages: Item,
    pub links: Vec<Item>,
    pub external: Item,
    pub sitemap: SitemapView,
}

/// One download on the page.
pub struct Item {
    pub key: String,
    pub title: &'static str,
    /// What the file is for, in one line.
    pub what: &'static str,
    /// What the data does and doesn't hold.
    pub note: Option<&'static str>,
    /// `1,234 rows`
    pub rows: String,
    pub csv: String,
    /// `None` when it has more rows than a spreadsheet file is made with.
    pub xlsx: Option<String>,
    /// Why the crawl has nothing for it; the links are left out then.
    pub unavailable: Option<String>,
}

pub struct IssueItem {
    pub slug: &'static str,
    pub title: String,
    pub severity: &'static str,
    pub severity_label: &'static str,
    /// `12 pages`
    pub pages: String,
    pub csv: String,
    pub xlsx: Option<String>,
    pub unavailable: bool,
}

pub struct SitemapView {
    pub href: String,
    /// `https://example.com/`
    pub origin: String,
    pub included: String,
    /// The files of a split sitemap, `(name, href)`; empty when it is one file.
    pub parts: Vec<(String, String)>,
    /// `(what, how many)` of the pages left out, only those with any.
    pub left_out: Vec<(&'static str, String)>,
}

/// `GET /s/{site}/exports`.
async fn page(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(site): Path<String>,
) -> Result<Response, AppError> {
    let site = load_site(&state, &user, crate::routes::audit::site_id(&site)?).await?;
    let shell = Shell::load(&state, &user, Some(&site), Screen::Exports).await?;
    let base = format!("/s/{}", site.id);
    let pool = &state.pool;
    let view = match codoseo_store::crawls::latest_done(pool, site.id).await? {
        Some(crawl) => Some(view(&state, &site, &crawl, &base).await?),
        None => None,
    };
    Ok(html(&ExportsPage { shell, base, view })?.into_response())
}

async fn view(
    state: &AppState,
    site: &Site,
    crawl: &Crawl,
    base: &str,
) -> Result<ExportsView, AppError> {
    let pool = &state.pool;
    let rows_label = |n: i64| {
        format!(
            "{} {}",
            fmt::thousands(n),
            if n == 1 { "row" } else { "rows" }
        )
    };
    let item = |kind: Kind,
                title: &'static str,
                what: &'static str,
                note: Option<&'static str>,
                rows: i64,
                unavailable: Option<String>| Item {
        key: kind.slug(),
        title,
        what,
        note,
        rows: rows_label(rows),
        csv: href(base, kind, Format::Csv, PageFilter::All, ""),
        xlsx: (rows <= XLSX_MAX_ROWS).then(|| href(base, kind, Format::Xlsx, PageFilter::All, "")),
        unavailable,
    };
    let count = |kind: Kind| row_count(pool, crawl.id, kind, PageFilter::All, None);

    let counts = store::check_counts(pool, crawl.id, PageFilter::All, None).await?;
    let thresholds = codoseo_store::policy::get(pool, site.id)
        .await?
        .thresholds();
    let external_gap = unavailable(pool, crawl, Kind::BrokenExternal).await?;
    let mut issues: Vec<IssueItem> = Vec::new();
    for (id, _, _) in work_list(&counts, &thresholds) {
        let kind = Kind::Issue(id);
        let rows = count(kind).await?;
        let n = counts.iter().find(|(c, _)| *c == id).map_or(0, |(_, n)| *n);
        let d = def(id);
        issues.push(IssueItem {
            slug: id.slug(),
            title: title_for(id, &thresholds).into_owned(),
            severity: severity_slug(d.severity),
            severity_label: severity_label(d.severity),
            pages: fmt::pages(u32::try_from(n).unwrap_or(u32::MAX)),
            csv: href(base, kind, Format::Csv, PageFilter::All, ""),
            xlsx: (rows <= XLSX_MAX_ROWS)
                .then(|| href(base, kind, Format::Xlsx, PageFilter::All, "")),
            unavailable: external_gap.is_some()
                && matches!(
                    id,
                    CheckId::LinksToBrokenExternal
                        | CheckId::BrokenImages
                        | CheckId::BrokenResources
                ),
        });
    }
    let all_rows = count(Kind::AllIssues).await?;
    let pages_rows = count(Kind::Pages).await?;
    let inlinks_gap = unavailable(pool, crawl, Kind::Inlinks).await?;

    let links = vec![
        item(
            Kind::LinksBroken,
            "Links to broken pages",
            "Every link on your site that points at a page that is gone, with the page it is on. \
             Fix or remove these links, or bring the page back.",
            Some(
                "One row per linking page: when a page links to the same broken page twice, it is listed once with the first link's text.",
            ),
            count(Kind::LinksBroken).await?,
            None,
        ),
        item(
            Kind::LinksRedirect,
            "Links to redirects",
            "Links that go through a redirect before reaching the page. Point each one straight \
             at the final address.",
            Some("One row per linking page, with the first link's text."),
            count(Kind::LinksRedirect).await?,
            None,
        ),
        item(
            Kind::Chains,
            "Redirect chains",
            "Each redirect from the first address to where it lands, hop by hop, with the pages \
             that link to it.",
            None,
            count(Kind::Chains).await?,
            None,
        ),
        item(
            Kind::Inlinks,
            "All internal links",
            "Every link between your pages: the page it is on, where it goes, its text, whether \
             it is nofollow and how the target answered.",
            Some(
                "We keep one link for each pair of pages, the first one found, so a page that links to another twice shows once, with the first link's text.",
            ),
            if inlinks_gap.is_some() {
                0
            } else {
                count(Kind::Inlinks).await?
            },
            inlinks_gap,
        ),
    ];
    let external = item(
        Kind::BrokenExternal,
        "Broken links to other sites, images, scripts and stylesheets",
        "Addresses your pages link to or load that are gone, with each page that uses them.",
        Some(
            "Only addresses that answered 404 or 410, or whose site could not be reached, are listed. Each crawl checks a limited number of addresses on other sites.",
        ),
        if external_gap.is_some() {
            0
        } else {
            count(Kind::BrokenExternal).await?
        },
        external_gap,
    );

    let origin = sitemap_origin(pool, site, crawl).await?;
    let parts = sitemap_parts(pool, crawl, &origin).await?;
    let sc = store::sitemap_counts(pool, crawl.id, &origin).await?;
    let left_out: Vec<(&'static str, String)> = [
        ("Noindex pages", sc.noindex),
        (
            "Pages whose canonical points to another address",
            sc.canonicalised,
        ),
        ("Redirects", sc.redirects),
        ("Errors and pages that did not answer", sc.errors),
        ("Pages blocked by robots.txt", sc.blocked),
        ("Files that are not web pages (PDFs, images)", sc.not_html),
        (
            "Indexable pages answering a 2xx other than 200",
            sc.other_2xx,
        ),
        ("Pages on other hosts the crawl followed", sc.other_host),
    ]
    .into_iter()
    .filter(|(_, n)| *n > 0)
    .map(|(what, n)| (what, fmt::thousands(n)))
    .collect();

    Ok(ExportsView {
        crawl: format!(
            "Crawl #{}, finished {}",
            crawl.number,
            crawl.finished_at.map(fmt::date).unwrap_or_default()
        ),
        cap: fmt::thousands(XLSX_MAX_ROWS),
        all_issues: item(
            Kind::AllIssues,
            "All issues",
            "One row per page per problem, worst first, with how to fix each. A work list to hand \
             to a developer.",
            None,
            all_rows,
            None,
        ),
        issues,
        pages: Item {
            key: "pages".to_owned(),
            title: "All pages",
            what: "Every address the crawl found, with its status, title, description, headings, \
                   canonical, depth, links and issues.",
            note: None,
            rows: rows_label(pages_rows),
            csv: href(base, Kind::Pages, Format::Csv, PageFilter::All, ""),
            xlsx: (pages_rows <= XLSX_MAX_ROWS)
                .then(|| href(base, Kind::Pages, Format::Xlsx, PageFilter::All, "")),
            unavailable: None,
        },
        links,
        external,
        sitemap: SitemapView {
            href: format!("{base}/exports/sitemap.xml"),
            origin: origin.clone(),
            included: fmt::thousands(sc.included),
            parts: if parts.len() > 1 {
                (1..=parts.len())
                    .map(|n| {
                        let name = sitemap::part_name(n);
                        let href = format!("{base}/exports/{name}");
                        (name, href)
                    })
                    .collect()
            } else {
                Vec::new()
            },
            left_out,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::date;

    #[test]
    fn kinds_round_trip() {
        let mut all = vec![
            Kind::AllIssues,
            Kind::Inlinks,
            Kind::LinksBroken,
            Kind::LinksRedirect,
            Kind::Chains,
            Kind::BrokenExternal,
        ];
        all.extend(
            CheckId::ALL
                .iter()
                .filter(|id| def(**id).scope != Scope::SiteWide)
                .map(|id| Kind::Issue(*id)),
        );
        for k in all {
            assert_eq!(Kind::parse(&k.slug()), Some(k), "{}", k.slug());
        }
        assert_eq!(Kind::parse("issue-nope"), None);
        assert_eq!(Kind::parse("issue-sitemap_missing"), None, "site-wide");
        assert_eq!(
            Kind::parse("pages"),
            None,
            "the pages export has its own route"
        );
    }

    #[test]
    fn file_names_are_safe_and_dated() {
        let day = date!(2026 - 10 - 04);
        assert_eq!(
            file_name("example.com", "issue-title_missing", day, "xlsx"),
            "example.com-issue-title_missing-2026-10-04.xlsx"
        );
        assert_eq!(
            file_name("we\"ird/host", "check:x", day, "csv"),
            "we-ird-host-check-x-2026-10-04.csv"
        );
    }

    #[test]
    fn hrefs_carry_only_what_the_download_takes() {
        let base = "/s/1";
        assert_eq!(
            href(
                base,
                Kind::Pages,
                Format::Xlsx,
                PageFilter::Status4xx,
                "a b"
            ),
            "/s/1/export.xlsx?filter=s4&q=a+b"
        );
        assert_eq!(
            href(
                base,
                Kind::Issue(CheckId::TitleMissing),
                Format::Csv,
                PageFilter::Check(CheckId::TitleMissing),
                "blog"
            ),
            "/s/1/exports/issue-title_missing.csv?q=blog"
        );
        assert_eq!(
            href(base, Kind::LinksBroken, Format::Csv, PageFilter::All, "x"),
            "/s/1/exports/links-to-broken-pages.csv"
        );
    }

    #[test]
    fn the_work_list_is_worst_first_without_site_wide_checks() {
        let counts = [
            (CheckId::TitleMissing, 3),
            (CheckId::Http4xx, 1),
            (CheckId::SitemapMissing, 1),
            (CheckId::Orphan, 2),
        ];
        let list = work_list(&counts, &Thresholds::DEFAULT);
        let ids: Vec<CheckId> = list.iter().map(|(id, _, _)| *id).collect();
        assert_eq!(ids[0], CheckId::Http4xx);
        assert!(!ids.contains(&CheckId::SitemapMissing));
        for (_, title, fix) in &list {
            assert!(!title.contains('\u{2014}') && !fix.contains('\u{2014}'));
            assert!(!fix.contains('\n'), "one line");
        }
    }
}
