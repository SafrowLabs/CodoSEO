//! Read queries behind the site's downloads besides the pages CSV ([`crate::export`]): the
//! pages failing one check, the links to broken and redirecting pages, the redirect chains, the
//! broken links to other sites and the pages for a generated sitemap.
//!
//! Every list is read in keyset-paged batches (`id > after ORDER BY id`, or a composite key),
//! so a download streams with flat memory however large the crawl. Each list has a count
//! query beside it, which the downloads page shows and the spreadsheet download checks against
//! its row cap before building anything.
//!
//! Every batch runs in [`crate::pool::begin_long`], since the web role's short statement
//! timeout would otherwise cut a slow batch short.

use std::collections::HashMap;

use codoseo_core::check::{CheckId, IssueBits};
use codoseo_core::page::Indexability;
use codoseo_core::structured::{Problem, StructuredSummary};
use futures_util::TryStreamExt;
use sqlx::{FromRow, PgPool, Row};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::explorer::PageFilter;
use crate::hash;
use crate::search::contains_pattern;

/// The search predicate over `pages p`, with the pattern bound as `$n` (NULL matches all), as
/// the pages export reads it: the URL or the title contains it, case-insensitively.
fn search(n: u8) -> String {
    format!("(${n}::text IS NULL OR p.url ILIKE ${n} OR p.title ILIKE ${n})")
}

fn pattern(q: Option<&str>) -> Option<String> {
    q.map(str::trim)
        .filter(|q| !q.is_empty())
        .map(contains_pattern)
}

fn unsigned(n: i32) -> u32 {
    u32::try_from(n).unwrap_or(0)
}

fn indexability(label: &str) -> Indexability {
    serde_json::from_value(serde_json::Value::String(label.to_owned()))
        .unwrap_or(Indexability::ServerError)
}

// ── Pages failing a check ───────────────────────────────────────────────

/// One page of a crawl with everything an issue export may show about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssuePage {
    /// The keyset cursor.
    pub id: i64,
    pub url: String,
    pub url_hash: u64,
    pub status: u16,
    pub indexability: Indexability,
    pub content_type: Option<String>,
    pub title: Option<String>,
    pub meta_description: Option<String>,
    pub h1: Vec<String>,
    pub h2: Vec<String>,
    pub canonical: Option<String>,
    pub meta_robots: Option<String>,
    pub x_robots_tag: Option<String>,
    pub word_count: Option<u32>,
    pub depth: Option<u32>,
    pub inlinks: u32,
    pub outlinks_internal: u32,
    pub response_ms: Option<u32>,
    pub size_bytes: Option<u64>,
    pub in_sitemap: bool,
    pub redirect_target: Option<String>,
    /// Every redirect hop: the status and the URL that returned it.
    pub redirect_chain: Vec<(u16, String)>,
    pub images_missing_alt: Option<u32>,
    pub mixed_content: Option<u32>,
    pub jsonld_status: Option<String>,
    /// The hreflang links the page declares.
    pub hreflang: u32,
    pub issues: IssueBits,
    /// The page's structured data summary (zero on crawls from before it was read).
    pub structured: StructuredSummary,
    /// The page's stored structured data items as `(types, problems)`, read only for the
    /// structured data checks' downloads; empty otherwise.
    pub structured_items: Vec<(String, Vec<Problem>)>,
    /// What the accessibility checks found on the page; empty on crawls from before them.
    pub a11y: codoseo_core::page::A11yCounts,
}

#[derive(FromRow)]
struct IssuePageDb {
    id: i64,
    url: String,
    url_hash: i64,
    status: i16,
    indexability: String,
    content_type: Option<String>,
    title: Option<String>,
    meta_description: Option<String>,
    h1: serde_json::Value,
    h2: serde_json::Value,
    canonical: Option<String>,
    meta_robots: Option<String>,
    x_robots_tag: Option<String>,
    word_count: Option<i32>,
    depth: Option<i32>,
    inlinks: i32,
    outlinks_internal: i32,
    response_ms: Option<i32>,
    size_bytes: Option<i64>,
    in_sitemap: bool,
    redirect_target: Option<String>,
    redirect_chain: serde_json::Value,
    images_missing_alt: Option<i32>,
    mixed_content: Option<i32>,
    jsonld_status: Option<String>,
    hreflang: i32,
    #[sqlx(flatten)]
    issues: crate::issues::IssueWords,
    structured: i32,
    rich_found: i32,
    rich_eligible: i32,
    structured_items: Option<serde_json::Value>,
    a11y: Option<serde_json::Value>,
}

/// `[{"t": types, "p": problems}, ...]` as the export query aggregates `structured_items`.
fn structured_items_of(v: Option<serde_json::Value>) -> Vec<(String, Vec<Problem>)> {
    let Some(serde_json::Value::Array(items)) = v else {
        return Vec::new();
    };
    items
        .into_iter()
        .map(|item| {
            let types = item
                .get("t")
                .and_then(|t| t.as_str())
                .unwrap_or("")
                .to_owned();
            let problems = match item.get("p") {
                Some(serde_json::Value::Array(list)) => list
                    .iter()
                    .filter_map(|p| serde_json::from_value(p.clone()).ok())
                    .collect(),
                _ => Vec::new(),
            };
            (types, problems)
        })
        .collect()
}

impl From<IssuePageDb> for IssuePage {
    fn from(r: IssuePageDb) -> IssuePage {
        IssuePage {
            id: r.id,
            url: r.url,
            url_hash: hash::from_db(r.url_hash),
            status: u16::try_from(r.status).unwrap_or(0),
            indexability: indexability(&r.indexability),
            content_type: r.content_type,
            title: r.title,
            meta_description: r.meta_description,
            h1: serde_json::from_value(r.h1).unwrap_or_default(),
            h2: serde_json::from_value(r.h2).unwrap_or_default(),
            canonical: r.canonical,
            meta_robots: r.meta_robots,
            x_robots_tag: r.x_robots_tag,
            word_count: r.word_count.map(unsigned),
            depth: r.depth.map(unsigned),
            inlinks: unsigned(r.inlinks),
            outlinks_internal: unsigned(r.outlinks_internal),
            response_ms: r.response_ms.map(unsigned),
            size_bytes: r.size_bytes.and_then(|n| u64::try_from(n).ok()),
            in_sitemap: r.in_sitemap,
            redirect_target: r.redirect_target,
            redirect_chain: serde_json::from_value(r.redirect_chain).unwrap_or_default(),
            images_missing_alt: r.images_missing_alt.map(unsigned),
            mixed_content: r.mixed_content.map(unsigned),
            jsonld_status: r.jsonld_status,
            hreflang: unsigned(r.hreflang),
            issues: r.issues.into(),
            structured: StructuredSummary::from_packed(r.structured, r.rich_found, r.rich_eligible),
            structured_items: structured_items_of(r.structured_items),
            a11y: r
                .a11y
                .and_then(|v| serde_json::from_value(v).ok())
                .unwrap_or_default(),
        }
    }
}

/// Whether a filter is one of the structured data checks, whose downloads list the problems
/// found in each page's items.
fn wants_structured_items(filter: PageFilter) -> bool {
    matches!(
        filter,
        PageFilter::Check(
            CheckId::SchemaTypeUnknown
                | CheckId::SchemaPropertyUnknown
                | CheckId::RichResultMissingRequired
                | CheckId::RichResultMissingRecommended
                | CheckId::StructuredDataUnreadable
        ) | PageFilter::Rich(_)
    )
}

/// Up to `limit` pages of the crawl with `id > after`, in `id` order, matching `filter` and,
/// when given, `q` (anywhere in the URL or title, case-insensitively, wildcards literal).
pub async fn issue_pages(
    pool: &PgPool,
    crawl_id: Uuid,
    filter: PageFilter,
    q: Option<&str>,
    after: i64,
    limit: i64,
) -> Result<Vec<IssuePage>, sqlx::Error> {
    let sql = format!(
        "SELECT p.id, p.url, p.url_hash, p.status, p.indexability::text AS indexability, \
                p.content_type, p.title, p.meta_description, p.h1, p.h2, p.canonical, \
                p.meta_robots, p.x_robots_tag, p.word_count, p.depth, p.inlinks, \
                p.outlinks_internal, p.response_ms, p.size_bytes, p.in_sitemap, \
                p.redirect_target, p.redirect_chain, p.images_missing_alt, p.mixed_content, \
                p.jsonld_status, \
                CASE jsonb_typeof(p.hreflang) WHEN 'array' THEN jsonb_array_length(p.hreflang) \
                     ELSE 0 END AS hreflang, {}, p.structured, p.rich_found, p.rich_eligible, \
                {} AS structured_items, p.a11y \
         FROM pages p \
         WHERE p.crawl_id = $1 AND p.id > $2 AND ({}) AND {} \
         ORDER BY p.id LIMIT $4",
        crate::issues::columns("p."),
        if wants_structured_items(filter) {
            "(SELECT jsonb_agg(jsonb_build_object('t', s.types, 'p', s.problems) \
              ORDER BY s.position) FROM structured_items s \
              WHERE s.crawl_id = p.crawl_id AND s.from_url_hash = p.url_hash)"
        } else {
            "NULL::jsonb"
        },
        filter.predicate(),
        search(3),
    );
    let mut tx = crate::pool::begin_long(pool).await?;
    let rows: Vec<IssuePageDb> = sqlx::query_as(&sql)
        .bind(crawl_id)
        .bind(after)
        .bind(pattern(q))
        .bind(limit)
        .fetch_all(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(rows.into_iter().map(IssuePage::from).collect())
}

/// A page failing a check: its `pages.id` (the keyset cursor), URL and status.
pub type CheckPage = (i64, String, u16);

/// Up to `limit` of the crawl's pages failing `check` with `id > after`, in `id` order.
pub async fn check_pages(
    pool: &PgPool,
    crawl_id: Uuid,
    check: CheckId,
    after: i64,
    limit: i64,
) -> Result<Vec<CheckPage>, sqlx::Error> {
    let sql = format!(
        "SELECT p.id, p.url, p.status FROM pages p \
         WHERE p.crawl_id = $1 AND p.id > $2 AND {} ORDER BY p.id LIMIT $3",
        crate::issues::has_check("p.", check),
    );
    let mut tx = crate::pool::begin_long(pool).await?;
    let rows: Vec<(i64, String, i16)> = sqlx::query_as(&sql)
        .bind(crawl_id)
        .bind(after)
        .bind(limit)
        .fetch_all(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(rows
        .into_iter()
        .map(|(id, url, s)| (id, url, u16::try_from(s).unwrap_or(0)))
        .collect())
}

/// How many of the crawl's pages match `filter` and `q`.
pub async fn count_pages(
    pool: &PgPool,
    crawl_id: Uuid,
    filter: PageFilter,
    q: Option<&str>,
) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(&format!(
        "SELECT count(*) FROM pages p WHERE p.crawl_id = $1 AND ({}) AND {}",
        filter.predicate(),
        search(2),
    ))
    .bind(crawl_id)
    .bind(pattern(q))
    .fetch_one(pool)
    .await
}

/// How many of the crawl's pages (matching `filter` and `q`) fail each check, for every check
/// at least one page fails, in check ID order. Read in one pass over the crawl's pages.
pub async fn check_counts(
    pool: &PgPool,
    crawl_id: Uuid,
    filter: PageFilter,
    q: Option<&str>,
) -> Result<Vec<(CheckId, i64)>, sqlx::Error> {
    let cols = CheckId::ALL
        .iter()
        .map(|c| {
            format!(
                "count(*) FILTER (WHERE {})",
                crate::issues::has_check("p.", *c)
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    let row = sqlx::query(&format!(
        "SELECT {cols} FROM pages p WHERE p.crawl_id = $1 AND ({}) AND {}",
        filter.predicate(),
        search(2),
    ))
    .bind(crawl_id)
    .bind(pattern(q))
    .fetch_one(pool)
    .await?;
    let mut out = Vec::new();
    for (i, id) in CheckId::ALL.iter().enumerate() {
        let n: i64 = row.try_get(i)?;
        if n > 0 {
            out.push((*id, n));
        }
    }
    Ok(out)
}

// ── Links to broken and redirecting pages ───────────────────────────────

/// Which links a links export lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LinkProblem {
    /// Links to pages answering 4xx, 5xx or nothing at all, as `links_to_broken` counts them.
    Broken,
    /// Links to pages that redirect, as `links_to_redirect` counts them.
    Redirect,
}

impl LinkProblem {
    /// The target pages, over `pages t`. Constants only.
    fn predicate(self) -> &'static str {
        match self {
            LinkProblem::Broken => "t.indexability IN ('client_error', 'server_error')",
            LinkProblem::Redirect => "t.indexability = 'redirected'",
        }
    }
}

/// A stored link to a broken or redirecting page. The crawl keeps one link per pair of pages
/// (the first it found), so `anchor_text` is that first link's text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProblemLink {
    /// `inlinks.id`, the second half of the keyset cursor.
    pub id: i64,
    /// `pages.id` of the target, the first half of the cursor.
    pub target_id: i64,
    pub from_url: String,
    pub anchor_text: Option<String>,
    pub nofollow: bool,
    pub target_url: String,
    pub target_status: u16,
    /// Where a redirecting target lands; `None` for a loop or a broken target.
    pub target_redirect: Option<String>,
}

#[derive(FromRow)]
struct ProblemLinkDb {
    id: i64,
    target_id: i64,
    from_url: String,
    anchor_text: Option<String>,
    nofollow: bool,
    target_url: String,
    target_status: i16,
    target_redirect: Option<String>,
}

impl From<ProblemLinkDb> for ProblemLink {
    fn from(r: ProblemLinkDb) -> ProblemLink {
        ProblemLink {
            id: r.id,
            target_id: r.target_id,
            from_url: r.from_url,
            anchor_text: r.anchor_text,
            nofollow: r.nofollow,
            target_url: r.target_url,
            target_status: u16::try_from(r.target_status).unwrap_or(0),
            target_redirect: r.target_redirect,
        }
    }
}

const PROBLEM_LINK_COLUMNS: &str = "i.id, t.id AS target_id, i.from_url, i.anchor_text, \
     i.nofollow, t.url AS target_url, t.status AS target_status, \
     t.redirect_target AS target_redirect";

/// Up to `limit` links to the crawl's broken or redirecting pages, grouped by target page (in
/// `pages.id` order) and in the order the crawl found them, after the cursor `after`
/// (`(target_id, id)` of the last row sent; `(0, 0)` to start).
pub async fn problem_links(
    pool: &PgPool,
    crawl_id: Uuid,
    problem: LinkProblem,
    after: (i64, i64),
    limit: i64,
) -> Result<Vec<ProblemLink>, sqlx::Error> {
    let sql = format!(
        "SELECT {PROBLEM_LINK_COLUMNS} \
         FROM pages t \
         JOIN inlinks i ON i.crawl_id = t.crawl_id AND i.target_url_hash = t.url_hash \
         WHERE t.crawl_id = $1 AND {} AND (t.id, i.id) > ($2, $3) \
         ORDER BY t.id, i.id LIMIT $4",
        problem.predicate(),
    );
    let mut tx = crate::pool::begin_long(pool).await?;
    let rows: Vec<ProblemLinkDb> = sqlx::query_as(&sql)
        .bind(crawl_id)
        .bind(after.0)
        .bind(after.1)
        .bind(limit)
        .fetch_all(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(rows.into_iter().map(ProblemLink::from).collect())
}

/// How many stored links point at the crawl's broken or redirecting pages.
pub async fn count_problem_links(
    pool: &PgPool,
    crawl_id: Uuid,
    problem: LinkProblem,
) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(&format!(
        "SELECT count(*) FROM pages t \
         JOIN inlinks i ON i.crawl_id = t.crawl_id AND i.target_url_hash = t.url_hash \
         WHERE t.crawl_id = $1 AND {}",
        problem.predicate(),
    ))
    .bind(crawl_id)
    .fetch_one(pool)
    .await
}

/// The links from the pages `from_urls` to the crawl's broken or redirecting pages, in the
/// order the crawl found them.
pub async fn problem_links_from(
    pool: &PgPool,
    crawl_id: Uuid,
    problem: LinkProblem,
    from_urls: &[String],
) -> Result<Vec<ProblemLink>, sqlx::Error> {
    if from_urls.is_empty() {
        return Ok(Vec::new());
    }
    let sql = format!(
        "SELECT {PROBLEM_LINK_COLUMNS} \
         FROM pages t \
         JOIN inlinks i ON i.crawl_id = t.crawl_id AND i.target_url_hash = t.url_hash \
         WHERE t.crawl_id = $1 AND {} AND i.from_url = ANY($2) \
         ORDER BY i.id",
        problem.predicate(),
    );
    let mut tx = crate::pool::begin_long(pool).await?;
    let rows: Vec<ProblemLinkDb> = sqlx::query_as(&sql)
        .bind(crawl_id)
        .bind(from_urls)
        .fetch_all(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(rows.into_iter().map(ProblemLink::from).collect())
}

/// How many links from the pages matching `filter` and `q` point at the crawl's broken or
/// redirecting pages.
pub async fn count_problem_links_from(
    pool: &PgPool,
    crawl_id: Uuid,
    problem: LinkProblem,
    filter: PageFilter,
    q: Option<&str>,
) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(&format!(
        "SELECT count(*) FROM pages t \
         JOIN inlinks i ON i.crawl_id = t.crawl_id AND i.target_url_hash = t.url_hash \
         JOIN pages p ON p.crawl_id = t.crawl_id AND p.url = i.from_url \
         WHERE t.crawl_id = $1 AND {} AND ({}) AND {}",
        problem.predicate(),
        filter.predicate(),
        search(2),
    ))
    .bind(crawl_id)
    .bind(pattern(q))
    .fetch_one(pool)
    .await
}

// ── Redirect chains ─────────────────────────────────────────────────────

/// Linking pages a redirect chain row names.
pub const CHAIN_SOURCES: i64 = 5;

/// A redirecting page with each hop, where it lands and what links to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChainRow {
    pub id: i64,
    pub url: String,
    /// Every hop in order: the status returned and the URL that returned it.
    pub hops: Vec<(u16, String)>,
    /// Where it lands; `None` when it never does (a loop, too many hops).
    pub target: Option<String>,
    /// How the page it lands on answered; `None` when the crawl has no record of it.
    pub target_status: Option<u16>,
    /// Distinct pages linking to the first URL.
    pub inlinks: u32,
    /// The first [`CHAIN_SOURCES`] of them, in the order the crawl found them.
    pub linked_from: Vec<String>,
}

#[derive(FromRow)]
struct ChainRowDb {
    id: i64,
    url: String,
    redirect_chain: serde_json::Value,
    redirect_target: Option<String>,
    target_status: Option<i16>,
    inlinks: i32,
    linked_from: Option<Vec<String>>,
}

/// Up to `limit` of the crawl's redirecting pages with `id > after`, in `id` order.
pub async fn redirect_chains(
    pool: &PgPool,
    crawl_id: Uuid,
    after: i64,
    limit: i64,
) -> Result<Vec<ChainRow>, sqlx::Error> {
    let mut tx = crate::pool::begin_long(pool).await?;
    let rows: Vec<ChainRowDb> = sqlx::query_as(
        "SELECT p.id, p.url, p.redirect_chain, p.redirect_target, \
                (SELECT t.status FROM pages t \
                 WHERE t.crawl_id = p.crawl_id AND t.url = p.redirect_target \
                 ORDER BY t.id LIMIT 1) AS target_status, \
                p.inlinks, \
                ARRAY(SELECT i.from_url FROM inlinks i \
                      WHERE i.crawl_id = p.crawl_id AND i.target_url_hash = p.url_hash \
                      ORDER BY i.id LIMIT $4) AS linked_from \
         FROM pages p \
         WHERE p.crawl_id = $1 AND jsonb_array_length(p.redirect_chain) > 0 AND p.id > $2 \
         ORDER BY p.id LIMIT $3",
    )
    .bind(crawl_id)
    .bind(after)
    .bind(limit)
    .bind(CHAIN_SOURCES)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(rows
        .into_iter()
        .map(|r| ChainRow {
            id: r.id,
            url: r.url,
            hops: serde_json::from_value(r.redirect_chain).unwrap_or_default(),
            target: r.redirect_target,
            target_status: r.target_status.and_then(|s| u16::try_from(s).ok()),
            inlinks: unsigned(r.inlinks),
            linked_from: r.linked_from.unwrap_or_default(),
        })
        .collect())
}

pub async fn count_redirect_chains(pool: &PgPool, crawl_id: Uuid) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT count(*) FROM pages p \
         WHERE p.crawl_id = $1 AND jsonb_array_length(p.redirect_chain) > 0",
    )
    .bind(crawl_id)
    .fetch_one(pool)
    .await
}

// ── Broken links to other sites, images, scripts and stylesheets ────────

/// One use of something the checks after the crawl found gone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrokenUse {
    /// `link`, `image`, `script` or `stylesheet`.
    pub kind: String,
    /// What it answered; 0 when the host does not exist or refused the connection.
    pub status: u16,
    pub target_url: String,
    pub from_url_hash: u64,
    /// The page that uses it; `None` if the crawl has no such page any more.
    pub from_url: Option<String>,
}

#[derive(FromRow)]
struct BrokenUseDb {
    kind: String,
    status: i16,
    target_url: String,
    from_url_hash: i64,
    from_url: Option<String>,
}

impl From<BrokenUseDb> for BrokenUse {
    fn from(r: BrokenUseDb) -> BrokenUse {
        BrokenUse {
            kind: r.kind,
            status: u16::try_from(r.status).unwrap_or(0),
            target_url: r.target_url,
            from_url_hash: hash::from_db(r.from_url_hash),
            from_url: r.from_url,
        }
    }
}

/// The keyset cursor of [`broken_uses`]: the last row's target, kind and page.
pub type BrokenCursor = (String, String, i64);

/// Up to `limit` uses of broken links to other sites, images, scripts and stylesheets, by
/// target URL, then kind, then page, after `after`.
pub async fn broken_uses(
    pool: &PgPool,
    crawl_id: Uuid,
    after: Option<&BrokenCursor>,
    limit: i64,
) -> Result<Vec<BrokenUse>, sqlx::Error> {
    let mut tx = crate::pool::begin_long(pool).await?;
    let rows: Vec<BrokenUseDb> = sqlx::query_as(
        "SELECT b.kind, b.status, b.target_url, b.from_url_hash, \
                (SELECT p.url FROM pages p \
                 WHERE p.crawl_id = b.crawl_id AND p.url_hash = b.from_url_hash \
                 ORDER BY p.id LIMIT 1) AS from_url \
         FROM broken_targets b \
         WHERE b.crawl_id = $1 \
           AND ($2::text IS NULL OR (b.target_url, b.kind, b.from_url_hash) > ($2, $3, $4)) \
         ORDER BY b.target_url, b.kind, b.from_url_hash LIMIT $5",
    )
    .bind(crawl_id)
    .bind(after.map(|a| a.0.as_str()))
    .bind(after.map(|a| a.1.as_str()))
    .bind(after.map(|a| a.2))
    .bind(limit)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(rows.into_iter().map(BrokenUse::from).collect())
}

pub async fn count_broken_uses(pool: &PgPool, crawl_id: Uuid) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar("SELECT count(*) FROM broken_targets WHERE crawl_id = $1")
        .bind(crawl_id)
        .fetch_one(pool)
        .await
}

/// The broken things of the kinds `kinds` the pages with these URL hashes use, by target URL.
pub async fn broken_uses_on(
    pool: &PgPool,
    crawl_id: Uuid,
    kinds: &[&str],
    from_hashes: &[u64],
) -> Result<Vec<BrokenUse>, sqlx::Error> {
    if from_hashes.is_empty() {
        return Ok(Vec::new());
    }
    let hashes: Vec<i64> = from_hashes.iter().map(|h| hash::to_db(*h)).collect();
    let kinds: Vec<String> = kinds.iter().map(|k| (*k).to_owned()).collect();
    let rows: Vec<BrokenUseDb> = sqlx::query_as(
        "SELECT kind, status, target_url, from_url_hash, NULL::text AS from_url \
         FROM broken_targets \
         WHERE crawl_id = $1 AND from_url_hash = ANY($2) AND kind = ANY($3) \
         ORDER BY target_url, kind",
    )
    .bind(crawl_id)
    .bind(&hashes)
    .bind(&kinds)
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(BrokenUse::from).collect())
}

/// How many uses of broken things of the kinds `kinds` the pages matching `filter` and `q`
/// have.
pub async fn count_broken_uses_on(
    pool: &PgPool,
    crawl_id: Uuid,
    kinds: &[&str],
    filter: PageFilter,
    q: Option<&str>,
) -> Result<i64, sqlx::Error> {
    let kinds: Vec<String> = kinds.iter().map(|k| (*k).to_owned()).collect();
    sqlx::query_scalar(&format!(
        "SELECT count(*) FROM broken_targets b \
         JOIN pages p ON p.crawl_id = b.crawl_id AND p.url_hash = b.from_url_hash \
         WHERE b.crawl_id = $1 AND b.kind = ANY($3) AND ({}) AND {}",
        filter.predicate(),
        search(2),
    ))
    .bind(crawl_id)
    .bind(pattern(q))
    .bind(&kinds)
    .fetch_one(pool)
    .await
}

// ── The link graph's pages ──────────────────────────────────────────────

/// How many links the crawl's stored link graph holds (one per pair of pages); `None` when
/// the crawl has no stored graph.
pub async fn graph_edges(pool: &PgPool, crawl_id: Uuid) -> Result<Option<i64>, sqlx::Error> {
    let edges: Option<i32> =
        sqlx::query_scalar("SELECT edges FROM crawl_graphs WHERE crawl_id = $1")
            .bind(crawl_id)
            .fetch_optional(pool)
            .await?;
    Ok(edges.map(i64::from))
}

/// Each of the crawl's pages by URL hash: its URL and status. Read once for a links export,
/// so the stored graph's page indexes can be named.
pub async fn page_names(
    pool: &PgPool,
    crawl_id: Uuid,
) -> Result<HashMap<u64, (String, u16)>, sqlx::Error> {
    let mut tx = crate::pool::begin_long(pool).await?;
    let mut out = HashMap::new();
    {
        let mut rows = sqlx::query_as::<_, (i64, String, i16)>(
            "SELECT url_hash, url, status FROM pages WHERE crawl_id = $1 ORDER BY id",
        )
        .bind(crawl_id)
        .fetch(&mut *tx);
        while let Some((h, url, status)) = rows.try_next().await? {
            out.entry(hash::from_db(h))
                .or_insert((url, u16::try_from(status).unwrap_or(0)));
        }
    }
    tx.commit().await?;
    Ok(out)
}

// ── A sitemap of the crawl's pages ──────────────────────────────────────

/// The pages a generated sitemap lists, over `pages p`: answered 200 with HTML and are
/// indexable (not noindex, not canonicalised elsewhere, not blocked by robots.txt), on the
/// host the URL bound as `$2` (a `LIKE` prefix) names.
const SITEMAP_PAGE: &str = "p.status = 200 AND p.indexability = 'indexable' \
     AND coalesce(p.content_type, '') ILIKE 'text/html%' AND p.url LIKE $2 ESCAPE '\\'";

/// What a generated sitemap leaves in and out, over the crawl's pages.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, FromRow)]
pub struct SitemapCounts {
    pub included: i64,
    pub noindex: i64,
    pub canonicalised: i64,
    pub redirects: i64,
    /// 4xx, 5xx and no answer.
    pub errors: i64,
    pub blocked: i64,
    /// Answer 200 and are indexable but are not HTML (PDFs, images).
    pub not_html: i64,
    /// Indexable 200 HTML pages on another host (a subdomain the crawl followed).
    pub other_host: i64,
    /// Indexable pages answering 2xx other than 200.
    pub other_2xx: i64,
}

/// `prefix` is the start of every URL a sitemap may list: the scheme and host, ending in `/`.
pub async fn sitemap_counts(
    pool: &PgPool,
    crawl_id: Uuid,
    prefix: &str,
) -> Result<SitemapCounts, sqlx::Error> {
    sqlx::query_as(&format!(
        "SELECT count(*) FILTER (WHERE {SITEMAP_PAGE}) AS included, \
                count(*) FILTER (WHERE p.indexability = 'noindex') AS noindex, \
                count(*) FILTER (WHERE p.indexability = 'canonicalised') AS canonicalised, \
                count(*) FILTER (WHERE p.indexability = 'redirected') AS redirects, \
                count(*) FILTER (WHERE p.indexability IN ('client_error', 'server_error')) \
                    AS errors, \
                count(*) FILTER (WHERE p.indexability = 'blocked_by_robots') AS blocked, \
                count(*) FILTER (WHERE p.indexability = 'indexable' AND p.status = 200 \
                    AND NOT coalesce(p.content_type, '') ILIKE 'text/html%') AS not_html, \
                count(*) FILTER (WHERE p.indexability = 'indexable' AND p.status = 200 \
                    AND coalesce(p.content_type, '') ILIKE 'text/html%' \
                    AND NOT p.url LIKE $2 ESCAPE '\\') AS other_host, \
                count(*) FILTER (WHERE p.indexability = 'indexable' AND p.status <> 200) \
                    AS other_2xx \
         FROM pages p WHERE p.crawl_id = $1"
    ))
    .bind(crawl_id)
    .bind(crate::search::prefix_pattern(prefix))
    .fetch_one(pool)
    .await
}

/// Calls `each` with the `pages.id` and URL of every page a sitemap of the crawl lists, in
/// `id` order, reading them as a stream (one row in memory at a time).
pub async fn for_each_sitemap_page(
    pool: &PgPool,
    crawl_id: Uuid,
    prefix: &str,
    mut each: impl FnMut(i64, &str),
) -> Result<(), sqlx::Error> {
    let sql = format!(
        "SELECT p.id, p.url FROM pages p WHERE p.crawl_id = $1 AND {SITEMAP_PAGE} ORDER BY p.id"
    );
    let mut tx = crate::pool::begin_long(pool).await?;
    {
        let mut rows = sqlx::query_as::<_, (i64, String)>(&sql)
            .bind(crawl_id)
            .bind(crate::search::prefix_pattern(prefix))
            .fetch(&mut *tx);
        while let Some((id, url)) = rows.try_next().await? {
            each(id, &url);
        }
    }
    tx.commit().await?;
    Ok(())
}

/// Up to `limit` of the URLs a sitemap of the crawl lists with `after < id <= last`, in `id`
/// order, with their `pages.id`.
pub async fn sitemap_pages(
    pool: &PgPool,
    crawl_id: Uuid,
    prefix: &str,
    after: i64,
    last: i64,
    limit: i64,
) -> Result<Vec<(i64, String)>, sqlx::Error> {
    let mut tx = crate::pool::begin_long(pool).await?;
    let rows = sqlx::query_as(&format!(
        "SELECT p.id, p.url FROM pages p \
         WHERE p.crawl_id = $1 AND {SITEMAP_PAGE} AND p.id > $3 AND p.id <= $4 \
         ORDER BY p.id LIMIT $5"
    ))
    .bind(crawl_id)
    .bind(crate::search::prefix_pattern(prefix))
    .bind(after)
    .bind(last)
    .bind(limit)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(rows)
}

/// The URL and redirect target of the crawl's page with this URL hash, if it has one.
pub async fn page_landing(
    pool: &PgPool,
    crawl_id: Uuid,
    url_hash: u64,
) -> Result<Option<(String, Option<String>)>, sqlx::Error> {
    sqlx::query_as(
        "SELECT url, redirect_target FROM pages \
         WHERE crawl_id = $1 AND url_hash = $2 ORDER BY id LIMIT 1",
    )
    .bind(crawl_id)
    .bind(hash::to_db(url_hash))
    .fetch_optional(pool)
    .await
}

// ── What older crawls kept ──────────────────────────────────────────────

/// When the migration numbered `version` ran on this database; `None` if it has not. A crawl
/// finished before a migration that added some data has none of that data.
pub async fn migration_installed_at(
    pool: &PgPool,
    version: i64,
) -> Result<Option<OffsetDateTime>, sqlx::Error> {
    sqlx::query_scalar("SELECT installed_on FROM _sqlx_migrations WHERE version = $1")
        .bind(version)
        .fetch_optional(pool)
        .await
}
