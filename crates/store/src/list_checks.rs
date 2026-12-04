//! List checks ("list mode"): the owner lists URLs and the worker fetches exactly those
//! ([`codoseo_core::list_check`]).
//!
//! A list check is not a crawl and is stored apart from crawls, in `list_checks` and
//! `list_check_urls`: no query over `crawls`, `pages` or `changes` (the latest crawl, change
//! detection, scores and trends, alerts, digests, exports, the API and MCP) can see one. The two
//! touch in three places only:
//!
//! - the worker's claims: a list check and a crawl of the same domain never run at once (both
//!   claims take the same advisory lock and look at both tables);
//! - the plan's manual allowance: a list check counts as a manual crawl of its site
//!   ([`crate::crawls::MANUAL_STARTS`]);
//! - the site: deleting it deletes its list checks.
//!
//! Each site keeps its last [`KEEP_PER_SITE`] list checks; older ones are deleted when a new one
//! starts. Every start is also written to `list_check_starts` for the account's caps
//! ([`StartCaps`]) and the allowance, so pruning never resets a count.

use codoseo_core::list_check::{ListResult, ListSummary, Verdict};
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, PgPool};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::crawls::{MANUAL_STARTS, ManualWindow};

/// List checks each site keeps, newest first; a new one deletes the oldest past this.
pub const KEEP_PER_SITE: i64 = 10;
/// The cloud's caps on list checks an account starts, over all its sites.
pub const STARTS_PER_HOUR: i64 = 6;
pub const STARTS_PER_DAY: i64 = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListStatus {
    Queued,
    Running,
    Done,
    Failed,
    /// The owner cancelled it; one that had started keeps the results it had.
    Cancelled,
}

impl ListStatus {
    fn from_db(s: &str) -> ListStatus {
        match s {
            "running" => ListStatus::Running,
            "done" => ListStatus::Done,
            "failed" => ListStatus::Failed,
            "cancelled" => ListStatus::Cancelled,
            _ => ListStatus::Queued,
        }
    }
}

/// How far a running list check has got.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListProgress {
    pub done: u32,
    pub total: u32,
}

/// One list check, as the screens show it.
#[derive(Debug, Clone)]
pub struct ListCheck {
    pub id: Uuid,
    pub site_id: Uuid,
    pub status: ListStatus,
    pub url_count: i32,
    pub created_at: OffsetDateTime,
    pub started_at: Option<OffsetDateTime>,
    pub finished_at: Option<OffsetDateTime>,
    pub progress: Option<ListProgress>,
    pub summary: Option<ListSummary>,
    pub failure_reason: Option<String>,
    /// The owner cancelled it while it ran: it stops at the next URL.
    pub cancel_requested: bool,
}

impl ListCheck {
    pub fn is_active(&self) -> bool {
        matches!(self.status, ListStatus::Queued | ListStatus::Running)
    }
}

#[derive(FromRow)]
struct Row {
    id: Uuid,
    site_id: Uuid,
    status: String,
    url_count: i32,
    created_at: OffsetDateTime,
    started_at: Option<OffsetDateTime>,
    finished_at: Option<OffsetDateTime>,
    progress: Option<serde_json::Value>,
    summary: Option<serde_json::Value>,
    failure_reason: Option<String>,
    cancel_requested: bool,
}

impl From<Row> for ListCheck {
    fn from(r: Row) -> ListCheck {
        ListCheck {
            id: r.id,
            site_id: r.site_id,
            status: ListStatus::from_db(&r.status),
            url_count: r.url_count,
            created_at: r.created_at,
            started_at: r.started_at,
            finished_at: r.finished_at,
            progress: r.progress.and_then(|v| serde_json::from_value(v).ok()),
            summary: r.summary.and_then(|v| serde_json::from_value(v).ok()),
            failure_reason: r.failure_reason,
            cancel_requested: r.cancel_requested,
        }
    }
}

const COLUMNS: &str = "id, site_id, status, url_count, created_at, started_at, finished_at, \
     progress, summary, failure_reason, cancel_requested_at IS NOT NULL AS cancel_requested";

/// The caps on list checks an account starts; `None` is no cap (self-hosted).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StartCaps {
    pub per_hour: Option<i64>,
    pub per_day: Option<i64>,
}

impl StartCaps {
    /// The cloud's caps.
    pub const CLOUD: StartCaps = StartCaps {
        per_hour: Some(STARTS_PER_HOUR),
        per_day: Some(STARTS_PER_DAY),
    };
    pub const NONE: StartCaps = StartCaps {
        per_hour: None,
        per_day: None,
    };
}

/// Which account cap was reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CapWindow {
    Hour,
    Day,
}

/// What [`start`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartOutcome {
    Queued(Uuid),
    /// The site already has a list check queued or running.
    Busy,
    /// The account started its most list checks for the hour or the day; one frees at
    /// `frees_at`.
    AccountCap {
        window: CapWindow,
        frees_at: OffsetDateTime,
    },
    /// The plan's manual allowance for the site is used up until `frees_at`.
    LimitReached {
        frees_at: OffsetDateTime,
    },
    /// No such site for this account.
    NotFound,
}

/// Queues a list check of `urls` (already parsed, normalised and checked against the site) for
/// one of the account's sites, unless the site has one queued or running, the account reached a
/// cap, or the plan's manual allowance is used up (`allowance`, `None` for unlimited; a list
/// check counts as a manual crawl). The account and site rows are locked around the checks and
/// the inserts, so two starts at once can't both pass; the order (account, then site) is the one
/// every other path that locks both takes. Older list checks of the site past
/// [`KEEP_PER_SITE`] are deleted in the same transaction.
pub async fn start(
    pool: &PgPool,
    account_id: Uuid,
    site_id: Uuid,
    urls: &[String],
    caps: StartCaps,
    allowance: Option<ManualWindow>,
) -> Result<StartOutcome, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let account: Option<Uuid> =
        sqlx::query_scalar("SELECT id FROM accounts WHERE id = $1 FOR UPDATE")
            .bind(account_id)
            .fetch_optional(&mut *tx)
            .await?;
    if account.is_none() {
        return Ok(StartOutcome::NotFound);
    }
    let domain: Option<String> =
        sqlx::query_scalar("SELECT domain FROM sites WHERE id = $1 AND account_id = $2 FOR UPDATE")
            .bind(site_id)
            .bind(account_id)
            .fetch_optional(&mut *tx)
            .await?;
    let Some(domain) = domain else {
        return Ok(StartOutcome::NotFound);
    };
    if let Some(refusal) = refusal(&mut tx, account_id, site_id, caps, allowance).await? {
        return Ok(refusal);
    }

    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO list_checks (site_id, domain, url_count) VALUES ($1, $2, $3) RETURNING id",
    )
    .bind(site_id)
    .bind(&domain)
    .bind(i32::try_from(urls.len()).unwrap_or(i32::MAX))
    .fetch_one(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO list_check_urls (check_id, n, url) \
         SELECT $1, u.n, u.url FROM unnest($2::text[]) WITH ORDINALITY AS u(url, n)",
    )
    .bind(id)
    .bind(urls)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO list_check_starts (account_id, site_id, check_id) VALUES ($1, $2, $3)",
    )
    .bind(account_id)
    .bind(site_id)
    .bind(id)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "DELETE FROM list_check_starts WHERE account_id = $1 AND at < now() - interval '8 days'",
    )
    .bind(account_id)
    .execute(&mut *tx)
    .await?;
    prune(&mut tx, site_id).await?;
    tx.commit().await?;
    Ok(StartOutcome::Queued(id))
}

/// Why a start would be refused now (the site busy, an account cap, the allowance), or `None`.
async fn refusal(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    account_id: Uuid,
    site_id: Uuid,
    caps: StartCaps,
    allowance: Option<ManualWindow>,
) -> Result<Option<StartOutcome>, sqlx::Error> {
    let busy: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM list_checks \
         WHERE site_id = $1 AND status IN ('queued', 'running'))",
    )
    .bind(site_id)
    .fetch_one(&mut **tx)
    .await?;
    if busy {
        return Ok(Some(StartOutcome::Busy));
    }
    for (window, cap, hours) in [
        (CapWindow::Hour, caps.per_hour, 1),
        (CapWindow::Day, caps.per_day, 24),
    ] {
        let Some(cap) = cap else { continue };
        let used: Vec<OffsetDateTime> = sqlx::query_scalar(
            "SELECT at FROM list_check_starts \
             WHERE account_id = $1 AND at > now() - make_interval(hours => $2) ORDER BY at",
        )
        .bind(account_id)
        .bind(hours)
        .fetch_all(&mut **tx)
        .await?;
        let cap = usize::try_from(cap).unwrap_or(0);
        if used.len() >= cap {
            // A slot frees when enough of the oldest leave the window to drop below the cap.
            let oldest = used
                .get(used.len() - cap)
                .copied()
                .unwrap_or_else(OffsetDateTime::now_utc);
            return Ok(Some(StartOutcome::AccountCap {
                window,
                frees_at: oldest + time::Duration::hours(i64::from(hours)),
            }));
        }
    }
    if let Some(allowance) = allowance {
        let now = OffsetDateTime::now_utc();
        let (used, oldest): (i64, Option<OffsetDateTime>) =
            sqlx::query_as(&format!("SELECT count(*), min(at) FROM {MANUAL_STARTS}"))
                .bind(site_id)
                .bind(now - allowance.window)
                .fetch_one(&mut **tx)
                .await?;
        if used >= allowance.max {
            return Ok(Some(StartOutcome::LimitReached {
                frees_at: oldest.unwrap_or(now) + allowance.window,
            }));
        }
    }
    Ok(None)
}

/// What [`start`] would answer right now, without locking or writing anything: `None` when a
/// start may go ahead. The web app asks before it reads a list, so a refused start never
/// costs reading one; [`start`] checks again under its locks.
pub async fn precheck(
    pool: &PgPool,
    account_id: Uuid,
    site_id: Uuid,
    caps: StartCaps,
    allowance: Option<ManualWindow>,
) -> Result<Option<StartOutcome>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let owned: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM sites WHERE id = $1 AND account_id = $2)")
            .bind(site_id)
            .bind(account_id)
            .fetch_one(&mut *tx)
            .await?;
    if !owned {
        return Ok(Some(StartOutcome::NotFound));
    }
    let found = refusal(&mut tx, account_id, site_id, caps, allowance).await?;
    tx.rollback().await?;
    Ok(found)
}

/// Deletes the site's finished list checks past the newest [`KEEP_PER_SITE`] (their URLs go
/// with them).
async fn prune(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    site_id: Uuid,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "DELETE FROM list_checks WHERE site_id = $1 AND status IN ('done', 'failed', 'cancelled') \
           AND id NOT IN (SELECT id FROM list_checks WHERE site_id = $1 \
                          ORDER BY created_at DESC, id DESC LIMIT $2)",
    )
    .bind(site_id)
    .bind(KEEP_PER_SITE)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// List checks started for the site since `since`: they count against the plan's manual
/// allowance, so the Crawls page says how many did.
pub async fn starts_since(
    pool: &PgPool,
    site_id: Uuid,
    since: OffsetDateTime,
) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT count(*) FROM list_check_starts \
         WHERE site_id = $1 AND at >= $2 AND refunded_at IS NULL",
    )
    .bind(site_id)
    .bind(since)
    .fetch_one(pool)
    .await
}

/// The site's list checks, newest first.
pub async fn history(
    pool: &PgPool,
    site_id: Uuid,
    limit: i64,
) -> Result<Vec<ListCheck>, sqlx::Error> {
    let rows: Vec<Row> = sqlx::query_as(&format!(
        "SELECT {COLUMNS} FROM list_checks WHERE site_id = $1 \
         ORDER BY created_at DESC, id DESC LIMIT $2"
    ))
    .bind(site_id)
    .bind(limit)
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(ListCheck::from).collect())
}

/// One list check of the site. The caller has checked the site belongs to the user.
pub async fn get(pool: &PgPool, site_id: Uuid, id: Uuid) -> Result<Option<ListCheck>, sqlx::Error> {
    let row: Option<Row> = sqlx::query_as(&format!(
        "SELECT {COLUMNS} FROM list_checks WHERE site_id = $1 AND id = $2"
    ))
    .bind(site_id)
    .bind(id)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(ListCheck::from))
}

/// One listed URL and, once checked, what was found.
#[derive(Debug, Clone)]
pub struct ListRow {
    /// Its place in the list, from 1.
    pub n: i32,
    pub url: String,
    pub result: Option<ListResult>,
}

/// The URLs of a list check in the order listed, only those with `verdict` when given.
pub async fn rows(
    pool: &PgPool,
    check_id: Uuid,
    verdict: Option<Verdict>,
) -> Result<Vec<ListRow>, sqlx::Error> {
    let rows: Vec<(i32, String, Option<serde_json::Value>)> = sqlx::query_as(
        "SELECT n, url, result FROM list_check_urls \
         WHERE check_id = $1 AND ($2::text IS NULL OR verdict = $2) ORDER BY n",
    )
    .bind(check_id)
    .bind(verdict.map(Verdict::slug))
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(n, url, result)| ListRow {
            n,
            url,
            result: result.and_then(|v| serde_json::from_value(v).ok()),
        })
        .collect())
}

/// A list check claimed by a worker, with what it needs to run it.
#[derive(Debug, Clone)]
pub struct ClaimedList {
    pub id: Uuid,
    pub site_id: Uuid,
    pub domain: String,
    pub start_url: String,
    pub crawl_settings: serde_json::Value,
    /// The URLs in the order listed.
    pub urls: Vec<String>,
}

/// Claims the oldest queued list check whose domain has no crawl and no other list check
/// running. Takes the same advisory lock as the crawl queue's claim, which in turn skips a domain
/// with a list check running, so the two never start on one domain at once.
pub async fn claim(pool: &PgPool, worker_id: &str) -> Result<Option<ClaimedList>, sqlx::Error> {
    // Most polls find nothing: no lock for those.
    let any: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM list_checks WHERE status = 'queued')")
            .fetch_one(pool)
            .await?;
    if !any {
        return Ok(None);
    }
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('codoseo.crawl_queue.claim'))")
        .execute(&mut *tx)
        .await?;
    let claimed: Option<(Uuid, Uuid, String, String, serde_json::Value)> = sqlx::query_as(
        "UPDATE list_checks l \
         SET status = 'running', started_at = now(), heartbeat_at = now(), worker_id = $1 \
         FROM sites s \
         WHERE l.site_id = s.id AND l.id = ( \
           SELECT id FROM list_checks q \
           WHERE q.status = 'queued' \
             AND NOT EXISTS (SELECT 1 FROM crawls c \
                             WHERE c.domain = q.domain AND c.status = 'running') \
             AND NOT EXISTS (SELECT 1 FROM list_checks r \
                             WHERE r.domain = q.domain AND r.status = 'running') \
           ORDER BY q.created_at \
           FOR UPDATE SKIP LOCKED LIMIT 1) \
         RETURNING l.id, l.site_id, l.domain, s.start_url, s.crawl_settings",
    )
    .bind(worker_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((id, site_id, domain, start_url, crawl_settings)) = claimed else {
        tx.commit().await?;
        return Ok(None);
    };
    let urls: Vec<String> =
        sqlx::query_scalar("SELECT url FROM list_check_urls WHERE check_id = $1 ORDER BY n")
            .bind(id)
            .fetch_all(&mut *tx)
            .await?;
    tx.commit().await?;
    Ok(Some(ClaimedList {
        id,
        site_id,
        domain,
        start_url,
        crawl_settings,
        urls,
    }))
}

/// What a heartbeat found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Beat {
    Running,
    /// The owner asked to cancel it: stop at the next URL and keep what was checked.
    CancelRequested,
    /// No longer running under this worker (failed, requeued, or deleted with its site).
    Gone,
}

/// Records progress on a running list check, and says whether to go on.
pub async fn heartbeat(
    pool: &PgPool,
    id: Uuid,
    worker_id: &str,
    progress: Option<ListProgress>,
) -> Result<Beat, sqlx::Error> {
    let progress = progress.map(|p| serde_json::to_value(p).expect("progress serializes"));
    let cancel: Option<bool> = sqlx::query_scalar(
        "UPDATE list_checks SET heartbeat_at = now(), progress = COALESCE($3, progress) \
         WHERE id = $1 AND status = 'running' AND worker_id = $2 \
         RETURNING cancel_requested_at IS NOT NULL",
    )
    .bind(id)
    .bind(worker_id)
    .bind(progress)
    .fetch_optional(pool)
    .await?;
    Ok(match cancel {
        None => Beat::Gone,
        Some(true) => Beat::CancelRequested,
        Some(false) => Beat::Running,
    })
}

/// Results written per statement: each is at most a few KB (addresses are capped at 2,048
/// characters, a chain at 11 hops), so a batch stays a few MB at worst.
const WRITE_BATCH: usize = 250;

/// Ends a running list check with its results, one per listed URL in order, as done or, when
/// `cancelled`, as cancelled. False (and nothing written) when it is no longer running under
/// `worker_id`.
pub async fn finish(
    pool: &PgPool,
    id: Uuid,
    worker_id: &str,
    results: &[ListResult],
    cancelled: bool,
) -> Result<bool, sqlx::Error> {
    let summary = ListSummary::of(results);
    let total = u32::try_from(results.len()).unwrap_or(u32::MAX);
    let mut tx = pool.begin().await?;
    let done = sqlx::query(
        "UPDATE list_checks SET status = $5, finished_at = now(), heartbeat_at = now(), \
           summary = $3, progress = $4 \
         WHERE id = $1 AND status = 'running' AND worker_id = $2",
    )
    .bind(id)
    .bind(worker_id)
    .bind(serde_json::to_value(&summary).expect("summary serializes"))
    .bind(serde_json::to_value(ListProgress { done: total, total }).expect("progress serializes"))
    .bind(if cancelled { "cancelled" } else { "done" })
    .execute(&mut *tx)
    .await?;
    if done.rows_affected() == 0 {
        return Ok(false);
    }
    for (b, batch) in results.chunks(WRITE_BATCH).enumerate() {
        let first = b * WRITE_BATCH + 1;
        let ns: Vec<i32> = (first..first + batch.len())
            .map(|n| i32::try_from(n).unwrap_or(i32::MAX))
            .collect();
        let verdicts: Vec<&str> = batch.iter().map(|r| r.verdict.slug()).collect();
        let values: Vec<serde_json::Value> = batch
            .iter()
            .map(|r| serde_json::to_value(r).expect("results serialize"))
            .collect();
        sqlx::query(
            "UPDATE list_check_urls u SET verdict = r.verdict, result = r.result \
             FROM unnest($2::int[], $3::text[], $4::jsonb[]) AS r(n, verdict, result) \
             WHERE u.check_id = $1 AND u.n = r.n",
        )
        .bind(id)
        .bind(&ns)
        .bind(&verdicts)
        .bind(&values)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(true)
}

/// What [`cancel`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CancelOutcome {
    /// It had not started: cancelled, and its start no longer counts against the allowance or
    /// the account's caps.
    Cancelled,
    /// It is running: its worker stops at the next URL and keeps what it checked.
    Stopping,
    /// It had already ended.
    NotActive,
    NotFound,
}

/// The reason on a list check cancelled before it started.
pub const CANCELLED_REASON: &str =
    "Cancelled before it started. It did not count against your manual crawls.";

/// Cancels a list check of the site (the caller has checked the site belongs to the user).
pub async fn cancel(pool: &PgPool, site_id: Uuid, id: Uuid) -> Result<CancelOutcome, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let row: Option<(String, bool)> = sqlx::query_as(
        "SELECT status, started_at IS NOT NULL FROM list_checks \
         WHERE id = $1 AND site_id = $2 FOR UPDATE",
    )
    .bind(id)
    .bind(site_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((status, started)) = row else {
        return Ok(CancelOutcome::NotFound);
    };
    let outcome = match status.as_str() {
        // Never started (not even before a dead worker): its start is given back.
        "queued" if !started => {
            end_unstarted(&mut tx, id, "cancelled", CANCELLED_REASON).await?;
            CancelOutcome::Cancelled
        }
        // Started once, then queued again after a dead worker: it used the allowance.
        "queued" => {
            sqlx::query(
                "UPDATE list_checks SET status = 'cancelled', finished_at = now(), \
                   failure_reason = 'Cancelled before it finished.' WHERE id = $1",
            )
            .bind(id)
            .execute(&mut *tx)
            .await?;
            CancelOutcome::Cancelled
        }
        "running" => {
            sqlx::query(
                "UPDATE list_checks SET cancel_requested_at = COALESCE(cancel_requested_at, now()) \
                 WHERE id = $1",
            )
            .bind(id)
            .execute(&mut *tx)
            .await?;
            CancelOutcome::Stopping
        }
        _ => CancelOutcome::NotActive,
    };
    tx.commit().await?;
    Ok(outcome)
}

/// Ends a check that never ran with `status` and `reason`, and refunds its start: it no longer
/// uses the plan's allowance (it still counts toward the account's caps).
async fn end_unstarted(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    id: Uuid,
    status: &str,
    reason: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE list_checks SET status = $2, finished_at = now(), failure_reason = $3 \
         WHERE id = $1",
    )
    .bind(id)
    .bind(status)
    .bind(reason)
    .execute(&mut **tx)
    .await?;
    // Refunded, not deleted: it stops counting against the plan's manual allowance but still
    // counts toward the account's hourly and daily caps, so starting and cancelling in a loop
    // stays capped.
    sqlx::query(
        "UPDATE list_check_starts SET refunded_at = now() \
         WHERE check_id = $1 AND refunded_at IS NULL",
    )
    .bind(id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// How long a list check may wait in the queue before it is given up.
pub const QUEUE_LIMIT_HOURS: i64 = 6;
/// The reason on a list check that waited too long.
pub const EXPIRED_REASON: &str = "Not started within 6 hours because the checker was busy. It did \
     not count against your manual crawls; please run it again.";

/// The reason on a list check that had started, was queued again after its worker stopped, and
/// then waited too long.
pub const EXPIRED_STARTED_REASON: &str = "The checker stopped partway and could not pick this \
     list check up again within 6 hours. Please run it again.";

/// Fails list checks queued for more than [`QUEUE_LIMIT_HOURS`]: one that never started gets
/// its start back ([`EXPIRED_REASON`]); one that had started and was queued again after a dead
/// worker keeps it used ([`EXPIRED_STARTED_REASON`]). Returns how many.
pub async fn expire_queued(pool: &PgPool) -> Result<u64, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let rows: Vec<(Uuid, bool)> = sqlx::query_as(
        "SELECT id, started_at IS NOT NULL FROM list_checks WHERE status = 'queued' \
           AND created_at < now() - make_interval(hours => $1) FOR UPDATE SKIP LOCKED",
    )
    .bind(i32::try_from(QUEUE_LIMIT_HOURS).unwrap_or(6))
    .fetch_all(&mut *tx)
    .await?;
    for (id, started) in &rows {
        if *started {
            sqlx::query(
                "UPDATE list_checks SET status = 'failed', finished_at = now(), \
                   failure_reason = $2 WHERE id = $1",
            )
            .bind(id)
            .bind(EXPIRED_STARTED_REASON)
            .execute(&mut *tx)
            .await?;
        } else {
            end_unstarted(&mut tx, *id, "failed", EXPIRED_REASON).await?;
        }
    }
    tx.commit().await?;
    Ok(rows.len() as u64)
}

/// Ends a running list check as failed, with a reason for the owner.
pub async fn fail(
    pool: &PgPool,
    id: Uuid,
    worker_id: &str,
    reason: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE list_checks SET status = 'failed', finished_at = now(), failure_reason = $3 \
         WHERE id = $1 AND status = 'running' AND worker_id = $2",
    )
    .bind(id)
    .bind(worker_id)
    .bind(reason)
    .execute(pool)
    .await?;
    Ok(())
}

/// The reason on a list check its owner cancelled while its worker died: nothing was saved.
pub const STALE_CANCELLED_REASON: &str =
    "Cancelled. The checker stopped before it could save what it had checked.";

/// The reason on a list check whose worker died twice.
pub const STALE_REASON: &str = "The checker stopped before it finished. Please run it again.";

/// Hands a running list check back to the queue from a worker that is shutting down cleanly
/// and could not finish it in time: queued again with its attempt as it was, so a deploy never
/// counts towards failing it (only a dead worker does, [`requeue_stale`]). One its owner asked
/// to cancel ends cancelled instead, as the stale sweep would end it. Guarded by `worker_id`: a
/// check that meanwhile finished or went to another worker is left alone. True when it moved.
pub async fn release(pool: &PgPool, id: Uuid, worker_id: &str) -> Result<bool, sqlx::Error> {
    let done = sqlx::query(
        "UPDATE list_checks SET \
           status = CASE WHEN cancel_requested_at IS NULL THEN 'queued' ELSE 'cancelled' END, \
           finished_at = CASE WHEN cancel_requested_at IS NULL THEN finished_at ELSE now() END, \
           failure_reason = CASE WHEN cancel_requested_at IS NULL THEN failure_reason ELSE $3 END, \
           progress = CASE WHEN cancel_requested_at IS NULL THEN NULL ELSE progress END, \
           worker_id = NULL, heartbeat_at = NULL \
         WHERE id = $1 AND status = 'running' AND worker_id = $2",
    )
    .bind(id)
    .bind(worker_id)
    .bind(STALE_CANCELLED_REASON)
    .execute(pool)
    .await?;
    Ok(done.rows_affected() > 0)
}

/// Running list checks whose heartbeat is older than `older_than` (their worker died): ended as
/// cancelled when their owner had asked to cancel, else queued again the first time and failed
/// the second. Returns how many moved.
pub async fn requeue_stale(
    pool: &PgPool,
    older_than: std::time::Duration,
) -> Result<u64, sqlx::Error> {
    let age = time::Duration::try_from(older_than).unwrap_or(time::Duration::ZERO);
    let threshold = OffsetDateTime::now_utc() - age;
    // Its owner cancelled it: it ends cancelled rather than queued again. A worker writes its
    // results only at the end, so a dead one leaves none to keep.
    let cancelled = sqlx::query(
        "UPDATE list_checks SET status = 'cancelled', finished_at = now(), failure_reason = $2 \
         WHERE status = 'running' AND heartbeat_at < $1 AND cancel_requested_at IS NOT NULL",
    )
    .bind(threshold)
    .bind(STALE_CANCELLED_REASON)
    .execute(pool)
    .await?;
    let failed = sqlx::query(
        "UPDATE list_checks SET status = 'failed', finished_at = now(), failure_reason = $2 \
         WHERE status = 'running' AND heartbeat_at < $1 AND attempt > 0",
    )
    .bind(threshold)
    .bind(STALE_REASON)
    .execute(pool)
    .await?;
    let requeued = sqlx::query(
        "UPDATE list_checks SET status = 'queued', attempt = 1, worker_id = NULL, \
           heartbeat_at = NULL, progress = NULL \
         WHERE status = 'running' AND heartbeat_at < $1 AND attempt = 0",
    )
    .bind(threshold)
    .execute(pool)
    .await?;
    Ok(cancelled.rows_affected() + failed.rows_affected() + requeued.rows_affected())
}
