//! Sites owned by an account. Every lookup takes the account ID, so one account can never read
//! another's site: a miss is simply `None`, which the web side turns into a 404.

use codoseo_core::crawl_settings::CrawlSettings;
use sqlx::{FromRow, PgPool};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::crawl_queue::CrawlTrigger;
use crate::hash;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Site {
    pub id: Uuid,
    pub account_id: Option<Uuid>,
    pub domain: String,
    pub start_url: String,
    pub schedule: Option<String>,
    pub monitoring_active: bool,
    /// Starred key pages, as URL hashes.
    pub key_pages: Vec<u64>,
    /// Synthetic AI agent fetch probes run after monitored crawls (the owner can switch them off).
    pub ai_probes: bool,
    pub created_at: OffsetDateTime,
}

#[derive(FromRow)]
pub(crate) struct SiteRow {
    pub(crate) id: Uuid,
    pub(crate) account_id: Option<Uuid>,
    pub(crate) domain: String,
    pub(crate) start_url: String,
    pub(crate) schedule: Option<String>,
    pub(crate) monitoring_active: bool,
    pub(crate) key_pages: Vec<i64>,
    pub(crate) ai_probes: bool,
    pub(crate) created_at: OffsetDateTime,
}

impl From<SiteRow> for Site {
    fn from(r: SiteRow) -> Site {
        Site {
            id: r.id,
            account_id: r.account_id,
            domain: r.domain,
            start_url: r.start_url,
            schedule: r.schedule,
            monitoring_active: r.monitoring_active,
            key_pages: r.key_pages.into_iter().map(hash::from_db).collect(),
            ai_probes: r.ai_probes,
            created_at: r.created_at,
        }
    }
}

pub(crate) const COLUMNS: &str = "id, account_id, domain, start_url, schedule, \
     monitoring_active, key_pages, ai_probes, created_at";

/// The starred key pages of a site (URL hashes), for the diff. Empty when the site is gone.
pub async fn starred_key_pages<'e, E: sqlx::PgExecutor<'e>>(
    pool: E,
    site_id: Uuid,
) -> Result<std::collections::HashSet<u64>, sqlx::Error> {
    let hashes: Option<Vec<i64>> = sqlx::query_scalar("SELECT key_pages FROM sites WHERE id = $1")
        .bind(site_id)
        .fetch_optional(pool)
        .await?;
    Ok(hashes
        .unwrap_or_default()
        .into_iter()
        .map(hash::from_db)
        .collect())
}

/// The starred pages' URLs, as the site's stored crawls know them (newest first; a starred page
/// no stored crawl has is left out), so a crawl can fetch them even when no link leads there.
pub async fn starred_urls<'e, E: sqlx::PgExecutor<'e>>(
    pool: E,
    site_id: Uuid,
) -> Result<Vec<url::Url>, sqlx::Error> {
    // A crawl queued for pruning is past the latest two: its rows are on their way out.
    let urls: Vec<String> = sqlx::query_scalar(&format!(
        "SELECT DISTINCT ON (p.url_hash) p.url FROM pages p \
         JOIN sites s ON s.id = p.site_id \
         JOIN crawls c ON c.id = p.crawl_id \
         WHERE p.site_id = $1 AND p.url_hash = ANY(s.key_pages) AND NOT {} \
         ORDER BY p.url_hash, c.created_at DESC",
        crate::prune::QUEUED_FOR_PRUNING,
    ))
    .bind(site_id)
    .fetch_all(pool)
    .await?;
    Ok(urls
        .into_iter()
        .filter_map(|u| url::Url::parse(&u).ok())
        .collect())
}

/// The account's sites, oldest first (the first one is the default after login).
pub async fn list_for_account(pool: &PgPool, account_id: Uuid) -> Result<Vec<Site>, sqlx::Error> {
    let rows: Vec<SiteRow> = sqlx::query_as(&format!(
        "SELECT {COLUMNS} FROM sites WHERE account_id = $1 ORDER BY created_at, id"
    ))
    .bind(account_id)
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(Site::from).collect())
}

/// One of the account's sites, or `None` when it doesn't exist or belongs to someone else.
pub async fn get_for_account(
    pool: &PgPool,
    account_id: Uuid,
    site_id: Uuid,
) -> Result<Option<Site>, sqlx::Error> {
    let row: Option<SiteRow> = sqlx::query_as(&format!(
        "SELECT {COLUMNS} FROM sites WHERE id = $1 AND account_id = $2"
    ))
    .bind(site_id)
    .bind(account_id)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(Site::from))
}

/// When the scheduler crawls the site next. `None` when it has no slot yet, no schedule or
/// monitoring is off.
pub async fn next_crawl_at(
    pool: &PgPool,
    site_id: Uuid,
) -> Result<Option<OffsetDateTime>, sqlx::Error> {
    let next: Option<Option<OffsetDateTime>> = sqlx::query_scalar(
        "SELECT CASE WHEN monitoring_active AND schedule IS NOT NULL THEN next_crawl_at END \
         FROM sites WHERE id = $1",
    )
    .bind(site_id)
    .fetch_optional(pool)
    .await?;
    Ok(next.flatten())
}

pub async fn count_for_account(pool: &PgPool, account_id: Uuid) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar("SELECT count(*) FROM sites WHERE account_id = $1")
        .bind(account_id)
        .fetch_one(pool)
        .await
}

/// Adds a site. `schedule` is `weekly`, `daily` or `None`.
pub async fn create(
    pool: &PgPool,
    account_id: Uuid,
    domain: &str,
    start_url: &str,
    schedule: Option<&str>,
) -> Result<Site, sqlx::Error> {
    let row: SiteRow = sqlx::query_as(&format!(
        "INSERT INTO sites (account_id, domain, start_url, schedule) VALUES ($1, $2, $3, $4) \
         RETURNING {COLUMNS}"
    ))
    .bind(account_id)
    .bind(domain)
    .bind(start_url)
    .bind(schedule)
    .fetch_one(pool)
    .await?;
    Ok(row.into())
}

/// What [`create_checked`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CreateOutcome {
    /// The site was added and its first crawl queued.
    Created(Site),
    /// The account already has `max_sites` sites.
    LimitReached,
    /// The account already has a site on this domain.
    Duplicate,
}

/// Adds a site and queues its `first` crawl at `first_priority`, in one transaction, unless
/// the account already has `max_sites` sites (`None` means no limit) or a site on `domain`.
///
/// The account row is locked (`FOR UPDATE`) around the checks and the inserts, so two submits
/// at once can't go past the limit or add the same domain twice.
///
/// `first_source` marks where the first crawl came from (`crawls.source`: `"agent"` for a site
/// added by `start_monitoring`, `"audit"` for one added from a website audit, `None` for a site
/// added by hand; see `quick::Source` for the other values); the funnel reads it when that crawl
/// finishes.
#[allow(clippy::too_many_arguments)] // one transaction's worth of inputs, all plain values
pub async fn create_checked(
    pool: &PgPool,
    account_id: Uuid,
    domain: &str,
    start_url: &str,
    schedule: Option<&str>,
    max_sites: Option<i64>,
    first_priority: i16,
    first_source: Option<&str>,
) -> Result<CreateOutcome, sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT id FROM accounts WHERE id = $1 FOR UPDATE")
        .bind(account_id)
        .fetch_one(&mut *tx)
        .await?;

    let (count, duplicate): (i64, Option<bool>) =
        sqlx::query_as("SELECT count(*), bool_or(domain = $2) FROM sites WHERE account_id = $1")
            .bind(account_id)
            .bind(domain)
            .fetch_one(&mut *tx)
            .await?;
    if max_sites.is_some_and(|max| count >= max) {
        return Ok(CreateOutcome::LimitReached);
    }
    if duplicate == Some(true) {
        return Ok(CreateOutcome::Duplicate);
    }

    let row: SiteRow = sqlx::query_as(&format!(
        "INSERT INTO sites (account_id, domain, start_url, schedule) VALUES ($1, $2, $3, $4) \
         RETURNING {COLUMNS}"
    ))
    .bind(account_id)
    .bind(domain)
    .bind(start_url)
    .bind(schedule)
    .fetch_one(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO crawls (site_id, domain, trigger, priority, source) VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(row.id)
    .bind(&row.domain)
    .bind(CrawlTrigger::First)
    .bind(first_priority)
    .bind(first_source)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(CreateOutcome::Created(row.into()))
}

/// Stars or unstars a key page. Returns whether the page is starred afterwards.
pub async fn toggle_key_page(
    pool: &PgPool,
    account_id: Uuid,
    site_id: Uuid,
    url_hash: u64,
) -> Result<Option<bool>, sqlx::Error> {
    let starred: Option<bool> = sqlx::query_scalar(
        "UPDATE sites SET key_pages = CASE \
             WHEN $3 = ANY(key_pages) THEN array_remove(key_pages, $3) \
             ELSE array_append(key_pages, $3) END \
         WHERE id = $1 AND account_id = $2 \
         RETURNING $3 = ANY(key_pages)",
    )
    .bind(site_id)
    .bind(account_id)
    .bind(hash::to_db(url_hash))
    .fetch_optional(pool)
    .await?;
    Ok(starred)
}

/// A site's icon: its media type and bytes, when its newest crawl found one.
pub async fn icon(pool: &PgPool, site_id: Uuid) -> Result<Option<(String, Vec<u8>)>, sqlx::Error> {
    sqlx::query_as("SELECT content_type, bytes FROM site_icons WHERE site_id = $1")
        .bind(site_id)
        .fetch_optional(pool)
        .await
}

/// Whether the site has an icon to show, and when it changed (for the URL that caches it).
pub async fn icon_version(pool: &PgPool, site_id: Uuid) -> Result<Option<i64>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXTRACT(EPOCH FROM updated_at)::bigint FROM site_icons WHERE site_id = $1",
    )
    .bind(site_id)
    .fetch_optional(pool)
    .await
}

/// When each of the account's sites last changed its icon, for the sites that have one.
pub async fn icon_versions_for_account(
    pool: &PgPool,
    account_id: Uuid,
) -> Result<Vec<(Uuid, i64)>, sqlx::Error> {
    sqlx::query_as(
        "SELECT i.site_id, EXTRACT(EPOCH FROM i.updated_at)::bigint \
         FROM site_icons i JOIN sites s ON s.id = i.site_id WHERE s.account_id = $1",
    )
    .bind(account_id)
    .fetch_all(pool)
    .await
}

/// Deletes one of the account's sites with everything kept for it (crawls, pages, changes,
/// alert rules, policy, icon: all cascade). A crawl still running stops at its next heartbeat,
/// which finds its row gone. False when the site doesn't exist or belongs to someone else.
pub async fn delete(pool: &PgPool, account_id: Uuid, site_id: Uuid) -> Result<bool, sqlx::Error> {
    let done = sqlx::query("DELETE FROM sites WHERE id = $1 AND account_id = $2")
        .bind(site_id)
        .bind(account_id)
        .execute(pool)
        .await?;
    Ok(done.rows_affected() == 1)
}

/// One of the account's sites' crawl settings, or `None` when the site doesn't exist or belongs
/// to someone else. A stored value that doesn't read gives the defaults, as the worker does.
pub async fn crawl_settings(
    pool: &PgPool,
    account_id: Uuid,
    site_id: Uuid,
) -> Result<Option<CrawlSettings>, sqlx::Error> {
    let stored: Option<serde_json::Value> =
        sqlx::query_scalar("SELECT crawl_settings FROM sites WHERE id = $1 AND account_id = $2")
            .bind(site_id)
            .bind(account_id)
            .fetch_optional(pool)
            .await?;
    Ok(stored.map(|v| serde_json::from_value(v).unwrap_or_default()))
}

/// Saves one of the account's sites' crawl settings; the next crawl uses them. Every field of
/// `settings` is written over the stored object, so keys it doesn't own (`max_pages`) stay. The
/// caller validates first ([`CrawlSettings::validate`]). False when the site doesn't exist or
/// belongs to someone else.
pub async fn set_crawl_settings(
    pool: &PgPool,
    account_id: Uuid,
    site_id: Uuid,
    settings: &CrawlSettings,
) -> Result<bool, sqlx::Error> {
    let value = serde_json::to_value(settings).expect("crawl settings always serialize");
    let done = sqlx::query(
        "UPDATE sites SET crawl_settings = crawl_settings || $3 WHERE id = $1 AND account_id = $2",
    )
    .bind(site_id)
    .bind(account_id)
    .bind(value)
    .execute(pool)
    .await?;
    Ok(done.rows_affected() == 1)
}
