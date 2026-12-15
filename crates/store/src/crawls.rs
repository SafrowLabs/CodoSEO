//! The read side of the `crawls` table for the web app: the latest finished crawl, the crawl
//! in flight, history, and the manual-crawl count behind the plan allowance; plus the checked
//! insert behind Run crawl.

use codoseo_core::check::CheckId;
use codoseo_core::output::{LiveProgress, LiveRow, Progress, StopReason};
use codoseo_core::plan::ManualAllowance;
use codoseo_core::report::CrawlSummary;
use codoseo_geo::score::GeoScore;
use serde::Deserialize;
use sqlx::{FromRow, PgPool};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::crawl_queue::CrawlTrigger;

#[derive(Debug, Clone, Copy, PartialEq, Eq, sqlx::Type)]
#[sqlx(type_name = "crawl_status", rename_all = "snake_case")]
pub enum CrawlStatus {
    Queued,
    Running,
    Done,
    Failed,
}

#[derive(Debug, Clone, FromRow)]
pub struct Crawl {
    pub id: Uuid,
    pub site_id: Uuid,
    /// 1 for the site's first crawl, counting every crawl ever queued for it.
    pub number: i64,
    pub status: CrawlStatus,
    pub trigger: CrawlTrigger,
    pub queued_at: OffsetDateTime,
    pub started_at: Option<OffsetDateTime>,
    pub finished_at: Option<OffsetDateTime>,
    pub health_score: Option<i16>,
    pub checks_passed: Option<i16>,
    pub checks_total: Option<i16>,
    /// The GEO score (`codoseo_geo::score`), its passing and applicable checks and the Overall
    /// score; `None` for a crawl with no AI access evaluation (a no-signup audit, an unfinished
    /// crawl) and for crawls finished before the scores were kept.
    pub geo_score: Option<i16>,
    pub geo_checks_passed: Option<i16>,
    pub geo_checks_applicable: Option<i16>,
    pub overall_score: Option<i16>,
    /// The accessibility score (`codoseo_checks::accessibility`), kept beside the others for the
    /// score trend and the sites list; `None` for crawls finished before it was kept.
    pub a11y_score: Option<i16>,
    /// The page speed score (`codoseo_core::pagespeed::summary_score`), written when the
    /// crawl's PageSpeed Insights run settles; `None` without one. Never part of the health
    /// score.
    pub speed_score: Option<i16>,
    pub progress: Option<serde_json::Value>,
    pub summary: Option<serde_json::Value>,
    pub failure_reason: Option<String>,
}

/// `crawls.summary` as `finalize` writes it.
#[derive(Debug, Clone, Deserialize)]
pub struct StoredSummary {
    pub stop_reason: StopReason,
    pub report_summary: CrawlSummary,
    /// Failing checks as `(slug, affected pages)`; slugs this version doesn't know are kept
    /// as-is so callers can skip them.
    pub counts: Vec<(String, u32)>,
    /// What the site policy leaves out of the health score (its exceptions, and the pages it
    /// keeps out of search that are kept out); empty without a policy.
    #[serde(default)]
    pub excluded: codoseo_core::report::ExcludedCounts,
    /// The GEO score with its per-check breakdown, beside the crawl's `geo_score` column.
    #[serde(default)]
    pub geo: Option<GeoScore>,
    /// The highest check ID the crawl ran; `None` for a crawl stored before it was recorded
    /// (see [`CheckId::ran_by`]).
    #[serde(default)]
    pub checks_through: Option<u8>,
}

impl StoredSummary {
    /// Whether the crawl ran `id`: a check added after it is new to it, not failing on it.
    pub fn ran(&self, id: CheckId) -> bool {
        id.ran_by(self.checks_through)
    }
}

impl Crawl {
    pub fn progress(&self) -> Option<Progress> {
        self.progress
            .as_ref()
            .and_then(|v| serde_json::from_value(v.clone()).ok())
    }

    /// The progress with the error count and the newest pages, as the worker's heartbeat
    /// stores them while the crawl runs.
    pub fn live_progress(&self) -> Option<LiveProgress> {
        self.progress
            .as_ref()
            .and_then(|v| serde_json::from_value(v.clone()).ok())
    }

    pub fn summary(&self) -> Option<StoredSummary> {
        self.summary
            .as_ref()
            .and_then(|v| serde_json::from_value(v.clone()).ok())
    }

    /// The access report a no-signup audit keeps in `summary.access`; `None` for any other
    /// crawl (theirs are in `ai_reports`) and for audits from before it was kept.
    pub fn access_report(&self) -> Option<codoseo_geo::report::AccessReport> {
        self.summary
            .as_ref()
            .and_then(|v| v.get("access"))
            .and_then(|v| serde_json::from_value(v.clone()).ok())
    }

    /// Wall-clock duration of a finished (or failed) crawl.
    pub fn duration(&self) -> Option<time::Duration> {
        Some(self.finished_at? - self.started_at?)
    }

    pub fn is_active(&self) -> bool {
        matches!(self.status, CrawlStatus::Queued | CrawlStatus::Running)
    }
}

/// The accessibility score of a crawl of `pages` pages failing `counts`, as the `a11y_score`
/// column keeps it: the score the audit's card works out from the stored summary.
pub fn a11y_score(counts: &[(CheckId, u32)], pages: u32) -> i16 {
    i16::from(codoseo_checks::accessibility_score(counts, pages).score)
}

const SELECT: &str = "SELECT * FROM ( \
       SELECT id, site_id, row_number() OVER (PARTITION BY site_id ORDER BY created_at, id) AS number, \
              status, trigger, queued_at, started_at, finished_at, health_score, checks_passed, \
              checks_total, geo_score, geo_checks_passed, geo_checks_applicable, overall_score, \
              a11y_score, speed_score, progress, summary, failure_reason, created_at \
       FROM crawls WHERE site_id = $1) c";

/// A crawl's live rows after the `after`th page, in crawl order, at most `limit`.
pub async fn live_rows(
    pool: &PgPool,
    crawl_id: Uuid,
    after: u32,
    limit: i64,
) -> Result<Vec<LiveRow>, sqlx::Error> {
    let rows: Vec<sqlx::types::Json<LiveRow>> = sqlx::query_scalar(
        "SELECT row FROM crawl_live_rows WHERE crawl_id = $1 AND n > $2 ORDER BY n LIMIT $3",
    )
    .bind(crawl_id)
    .bind(i32::try_from(after).unwrap_or(i32::MAX))
    .bind(limit)
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(|r| r.0).collect())
}

/// Which of a crawl's live rows to list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveFilter {
    All,
    /// Pages failing a page check.
    Issues,
    /// Pages some answer engine can't use.
    Ai,
    /// 4xx, 5xx, or no response that robots.txt didn't cause.
    Errors,
}

/// A crawl's newest live rows matching `filter`, newest first, at most `limit`.
pub async fn newest_live_rows(
    pool: &PgPool,
    crawl_id: Uuid,
    filter: LiveFilter,
    limit: i64,
) -> Result<Vec<LiveRow>, sqlx::Error> {
    let cond = match filter {
        LiveFilter::All => "TRUE",
        // A plain number (bits 0 to 63, the only form older rows have) or, with a higher bit
        // set, an array of words that is never all zero; see `IssueBits`.
        LiveFilter::Issues => "row->'issues' <> '0'::jsonb",
        LiveFilter::Ai => "(row->>'ai_blocked')::int <> 0",
        LiveFilter::Errors => {
            "((row->>'status')::int >= 400 OR ((row->>'status')::int = 0 \
               AND row->>'indexability' <> 'blocked_by_robots'))"
        }
    };
    let rows: Vec<sqlx::types::Json<LiveRow>> = sqlx::query_scalar(&format!(
        "SELECT row FROM crawl_live_rows WHERE crawl_id = $1 AND {cond} ORDER BY n DESC LIMIT $2"
    ))
    .bind(crawl_id)
    .bind(limit)
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(|r| r.0).collect())
}

/// The most recent finished crawl.
pub async fn latest_done(pool: &PgPool, site_id: Uuid) -> Result<Option<Crawl>, sqlx::Error> {
    sqlx::query_as(&format!(
        "{SELECT} WHERE status = 'done' ORDER BY finished_at DESC, number DESC LIMIT 1"
    ))
    .bind(site_id)
    .fetch_optional(pool)
    .await
}

/// For each of the account's sites with a finished crawl: `(site, health score, finished at,
/// accessibility score)` of the latest one, chosen like [`latest_done`] (`finished_at DESC`, then `number DESC`; `number`
/// is the crawl's place by `created_at, id`, so the ties break the same way).
/// `(site, health score, finished at, accessibility score)`.
pub type LatestScores = (Uuid, Option<i16>, Option<OffsetDateTime>, Option<i16>);

pub async fn latest_done_for_account(
    pool: &PgPool,
    account_id: Uuid,
) -> Result<Vec<LatestScores>, sqlx::Error> {
    sqlx::query_as(
        "SELECT DISTINCT ON (c.site_id) c.site_id, c.health_score, c.finished_at, c.a11y_score \
         FROM crawls c JOIN sites s ON s.id = c.site_id \
         WHERE s.account_id = $1 AND c.status = 'done' \
         ORDER BY c.site_id, c.finished_at DESC, c.created_at DESC, c.id DESC",
    )
    .bind(account_id)
    .fetch_all(pool)
    .await
}

/// The site's last `limit` finished crawls, oldest first, chosen like [`latest_done`]: the
/// site audit's trend charts read their scores (SEO, GEO and Overall, the last two `None` on
/// crawls from before they were kept) and stored summary, nothing per page.
pub async fn recent_done(
    pool: &PgPool,
    site_id: Uuid,
    limit: i64,
) -> Result<Vec<Crawl>, sqlx::Error> {
    let mut rows: Vec<Crawl> = sqlx::query_as(&format!(
        "{SELECT} WHERE status = 'done' ORDER BY finished_at DESC, number DESC LIMIT $2"
    ))
    .bind(site_id)
    .bind(limit)
    .fetch_all(pool)
    .await?;
    rows.reverse();
    Ok(rows)
}

/// The finished crawl before `crawl_id` (what the changes screen compares against).
pub async fn previous_done(
    pool: &PgPool,
    site_id: Uuid,
    crawl_id: Uuid,
) -> Result<Option<Crawl>, sqlx::Error> {
    sqlx::query_as(&format!(
        "{SELECT} WHERE status = 'done' \
           AND finished_at < (SELECT finished_at FROM crawls WHERE id = $2) \
         ORDER BY finished_at DESC LIMIT 1"
    ))
    .bind(site_id)
    .bind(crawl_id)
    .fetch_optional(pool)
    .await
}

/// The queued or running crawl, if any (running wins over queued).
pub async fn active(pool: &PgPool, site_id: Uuid) -> Result<Option<Crawl>, sqlx::Error> {
    sqlx::query_as(&format!(
        "{SELECT} WHERE status IN ('queued', 'running') \
         ORDER BY (status = 'running') DESC, created_at DESC LIMIT 1"
    ))
    .bind(site_id)
    .fetch_optional(pool)
    .await
}

/// One crawl of the site by ID.
pub async fn get(
    pool: &PgPool,
    site_id: Uuid,
    crawl_id: Uuid,
) -> Result<Option<Crawl>, sqlx::Error> {
    sqlx::query_as(&format!("{SELECT} WHERE id = $2"))
        .bind(site_id)
        .bind(crawl_id)
        .fetch_optional(pool)
        .await
}

/// Newest first.
pub async fn history(pool: &PgPool, site_id: Uuid, limit: i64) -> Result<Vec<Crawl>, sqlx::Error> {
    sqlx::query_as(&format!(
        "{SELECT} ORDER BY created_at DESC, id DESC LIMIT $2"
    ))
    .bind(site_id)
    .bind(limit)
    .fetch_all(pool)
    .await
}

/// What counts against the plan's manual allowance for site `$1` since `$2`, as a subquery
/// with one column, `at`: the manual crawls queued (Run crawl, the API, deploy hooks) and the list
/// checks started ([`crate::list_checks`]), which are work the owner asked for too, except those
/// cancelled or given up before they ran. With no list
/// check ever started, the second half is empty and the count is the manual crawls alone.
pub const MANUAL_STARTS: &str = "(SELECT created_at AS at FROM crawls \
       WHERE site_id = $1 AND trigger = 'manual' AND created_at >= $2 \
     UNION ALL \
     SELECT at FROM list_check_starts \
       WHERE site_id = $1 AND at >= $2 AND refunded_at IS NULL) manual_starts";

/// Manual crawls queued and list checks started for the site since `since` (for the plan's
/// manual allowance; see [`MANUAL_STARTS`]).
pub async fn manual_count_since(
    pool: &PgPool,
    site_id: Uuid,
    since: OffsetDateTime,
) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(&format!("SELECT count(*) FROM {MANUAL_STARTS}"))
        .bind(site_id)
        .bind(since)
        .fetch_one(pool)
        .await
}

/// The oldest manual crawl or list check since `since`: the allowance frees up one window after
/// it.
pub async fn oldest_manual_since(
    pool: &PgPool,
    site_id: Uuid,
    since: OffsetDateTime,
) -> Result<Option<OffsetDateTime>, sqlx::Error> {
    sqlx::query_scalar(&format!("SELECT min(at) FROM {MANUAL_STARTS}"))
        .bind(site_id)
        .bind(since)
        .fetch_one(pool)
        .await
}

/// A plan's manual-crawl allowance for one site, as a sliding window: at most `max` manual
/// crawls in any `window` (1 a week on Free, 1 a day on Pro).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ManualWindow {
    pub max: i64,
    pub window: time::Duration,
}

impl ManualWindow {
    /// The window for a plan's allowance, or `None` when it is unlimited.
    pub fn for_allowance(allowance: ManualAllowance) -> Option<ManualWindow> {
        match allowance {
            ManualAllowance::PerWeek(n) => Some(ManualWindow {
                max: n.into(),
                window: time::Duration::weeks(1),
            }),
            ManualAllowance::PerDay(n) => Some(ManualWindow {
                max: n.into(),
                window: time::Duration::days(1),
            }),
            ManualAllowance::Unlimited => None,
        }
    }
}

/// What [`enqueue_manual_checked`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManualOutcome {
    /// The crawl was queued. `number` is its place in the site's history (`#49`).
    Queued { id: Uuid, number: i64 },
    /// The site already has a crawl queued or running (running wins), so nothing was queued.
    Busy(CrawlStatus),
    /// The allowance is used up. `frees_at` is when the oldest manual crawl in the window
    /// drops out of it.
    LimitReached { frees_at: OffsetDateTime },
}

/// Queues a manual crawl unless the site already has one queued or running, or `allowance`
/// is used up (`None` means unlimited; only `trigger = 'manual'` crawls and list checks count
/// against it, see [`MANUAL_STARTS`]).
///
/// The site row is locked (`FOR UPDATE`) around the checks and the insert, so two Run crawl
/// clicks at once queue one crawl: the second waits for the first to commit, then sees it.
pub async fn enqueue_manual_checked(
    pool: &PgPool,
    site_id: Uuid,
    domain: &str,
    priority: i16,
    allowance: Option<ManualWindow>,
) -> Result<ManualOutcome, sqlx::Error> {
    enqueue_manual(pool, site_id, domain, priority, allowance, false).await
}

/// Why a crawl stopped when its owner started it again.
pub const RESTARTED_REASON: &str = "Stopped to start a new crawl";

/// [`enqueue_manual_checked`], stopping the crawl the site has queued or running instead of
/// refusing: it ends as failed with [`RESTARTED_REASON`], and its worker drops it on its next
/// heartbeat. Nothing is stopped when the allowance is used up.
pub async fn restart_manual(
    pool: &PgPool,
    site_id: Uuid,
    domain: &str,
    priority: i16,
    allowance: Option<ManualWindow>,
) -> Result<ManualOutcome, sqlx::Error> {
    enqueue_manual(pool, site_id, domain, priority, allowance, true).await
}

async fn enqueue_manual(
    pool: &PgPool,
    site_id: Uuid,
    domain: &str,
    priority: i16,
    allowance: Option<ManualWindow>,
    restart: bool,
) -> Result<ManualOutcome, sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT id FROM sites WHERE id = $1 FOR UPDATE")
        .bind(site_id)
        .fetch_one(&mut *tx)
        .await?;

    let busy: Option<CrawlStatus> = sqlx::query_scalar(
        "SELECT status FROM crawls WHERE site_id = $1 AND status IN ('queued', 'running') \
         ORDER BY (status = 'running') DESC LIMIT 1",
    )
    .bind(site_id)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some(status) = busy
        && !restart
    {
        return Ok(ManualOutcome::Busy(status));
    }

    if let Some(allowance) = allowance {
        let now = OffsetDateTime::now_utc();
        let (used, oldest): (i64, Option<OffsetDateTime>) =
            sqlx::query_as(&format!("SELECT count(*), min(at) FROM {MANUAL_STARTS}"))
                .bind(site_id)
                .bind(now - allowance.window)
                .fetch_one(&mut *tx)
                .await?;
        if used >= allowance.max {
            let frees_at = oldest.unwrap_or(now) + allowance.window;
            return Ok(ManualOutcome::LimitReached { frees_at });
        }
    }
    if restart {
        sqlx::query(
            "UPDATE crawls SET status = 'failed', finished_at = now(), failure_reason = $2 \
             WHERE site_id = $1 AND status IN ('queued', 'running')",
        )
        .bind(site_id)
        .bind(RESTARTED_REASON)
        .execute(&mut *tx)
        .await?;
    }

    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO crawls (site_id, domain, trigger, priority) \
         VALUES ($1, $2, $3, $4) RETURNING id",
    )
    .bind(site_id)
    .bind(domain)
    .bind(CrawlTrigger::Manual)
    .bind(priority)
    .fetch_one(&mut *tx)
    .await?;
    // The same ordering `number` uses in `SELECT` above.
    let number: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM crawls WHERE site_id = $1 \
           AND (created_at, id) <= (SELECT created_at, id FROM crawls WHERE id = $2)",
    )
    .bind(site_id)
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(ManualOutcome::Queued { id, number })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manual_windows_per_plan() {
        assert_eq!(
            ManualWindow::for_allowance(ManualAllowance::PerWeek(1)),
            Some(ManualWindow {
                max: 1,
                window: time::Duration::days(7)
            })
        );
        assert_eq!(
            ManualWindow::for_allowance(ManualAllowance::PerDay(3)),
            Some(ManualWindow {
                max: 3,
                window: time::Duration::hours(24)
            })
        );
        assert_eq!(
            ManualWindow::for_allowance(ManualAllowance::Unlimited),
            None
        );
    }
}
