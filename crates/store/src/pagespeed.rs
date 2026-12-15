//! Page speed tests (`psi_runs`, `psi_results`, `psi_usage`; migration 0044): one run per
//! monitored crawl, one test per main page and device, tested one at a time by the worker's
//! page speed loop with Google PageSpeed Insights.
//!
//! - [`enqueue`] queues a crawl's run (a newer crawl's run supersedes an unfinished one: its
//!   untested pages fail with a plain reason).
//! - [`claim`] takes the oldest queued test; [`finish`] stores what it found or why it failed;
//!   [`unclaim`] hands it back on shutdown.
//! - [`reusable`] finds a test of the same URL and device under 24 hours old, so a manual crawl
//!   soon after another doesn't spend the quota again.
//! - [`reserve_call`] counts one API call against the install's daily budget and the account's
//!   daily share of it, refusing past either.
//! - [`settle`] closes a run once every test ended: its summary score (on the run and on the
//!   crawl, for the score trend) and its alerts ([`codoseo_core::pagespeed::speed_alerts`]),
//!   recorded as changes of the crawl with a `send_alert` job.
//!
//! Nothing here touches the SEO health score.

use codoseo_core::Url;
use codoseo_core::change::{Change, ChangeKind};
use codoseo_core::check::Severity;
use codoseo_core::pagespeed::{
    FieldData, LabData, Opportunity, PsiResult, Scores, SpeedAlert, Strategy, TestPoint,
    VitalsSource, speed_alerts, summary_score,
};
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, PgPool, Postgres, Transaction};
use time::OffsetDateTime;
use uuid::Uuid;

/// The most pages one run tests (per device).
pub const MAX_RUN_PAGES: usize = 20;
/// A test of the same URL and device younger than this is reused instead of calling the API.
pub const REUSE_WITHIN: time::Duration = time::Duration::hours(24);
/// A run not finished this long after it was queued is closed: its untested pages fail.
pub const RUN_EXPIRES_AFTER: time::Duration = time::Duration::hours(24);
/// What a superseded run's untested pages say.
pub const SUPERSEDED: &str = "Not tested: a newer crawl started its own speed test";
/// What an expired run's untested pages say.
pub const EXPIRED: &str = "Not tested within 24 hours of the crawl";

/// A test as the worker claimed it.
#[derive(Debug, Clone, FromRow)]
pub struct ClaimedTest {
    pub run_id: Uuid,
    pub n: i16,
    pub strategy: String,
    pub url: String,
    pub url_hash: i64,
    pub attempt: i16,
    pub crawl_id: Uuid,
    pub site_id: Uuid,
    pub account_id: Uuid,
}

impl ClaimedTest {
    pub fn strategy(&self) -> Strategy {
        Strategy::from_slug(&self.strategy).unwrap_or(Strategy::Mobile)
    }
}

/// How a test ended.
#[derive(Debug, Clone)]
pub enum Outcome {
    Done {
        result: Box<PsiResult>,
        /// When Google ran the test (a reused result keeps its source's time).
        fetched_at: OffsetDateTime,
        reused: bool,
    },
    Failed {
        error: String,
    },
}

/// `psi_results.field`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct StoredField {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    url: Option<FieldData>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    origin: Option<FieldData>,
}

/// One stored test.
#[derive(Debug, Clone)]
pub struct StoredTest {
    pub n: i16,
    pub strategy: Strategy,
    pub url: String,
    /// `queued`, `running`, `done` or `failed`.
    pub status: String,
    pub fetched_at: Option<OffsetDateTime>,
    pub reused: bool,
    /// What the test found, when it is done.
    pub result: Option<PsiResult>,
    pub error: Option<String>,
}

#[derive(FromRow)]
struct TestRow {
    n: i16,
    strategy: String,
    url: String,
    status: String,
    fetched_at: Option<OffsetDateTime>,
    reused: bool,
    performance: Option<i16>,
    accessibility: Option<i16>,
    best_practices: Option<i16>,
    seo: Option<i16>,
    lcp_ms: Option<i32>,
    cls: Option<f32>,
    tbt_ms: Option<i32>,
    fcp_ms: Option<i32>,
    si_ms: Option<i32>,
    field: Option<sqlx::types::Json<StoredField>>,
    opportunities: Option<sqlx::types::Json<Vec<Opportunity>>>,
    error: Option<String>,
}

const TEST_COLUMNS: &str = "n, strategy, url, status, fetched_at, reused, performance, \
     accessibility, best_practices, seo, lcp_ms, cls, tbt_ms, fcp_ms, si_ms, field, \
     opportunities, error";

impl TestRow {
    fn into_test(self) -> StoredTest {
        let score = |v: Option<i16>| v.and_then(|v| u8::try_from(v).ok());
        let ms = |v: Option<i32>| v.map(f64::from);
        let result = (self.status == "done").then(|| {
            let field = self.field.map(|f| f.0).unwrap_or_default();
            PsiResult {
                scores: Scores {
                    performance: score(self.performance),
                    accessibility: score(self.accessibility),
                    best_practices: score(self.best_practices),
                    seo: score(self.seo),
                },
                lab: LabData {
                    lcp_ms: ms(self.lcp_ms),
                    // Kept as `real`: rounded back to the 4 decimals Lighthouse gives.
                    cls: self
                        .cls
                        .map(|c| (f64::from(c) * 10_000.0).round() / 10_000.0),
                    tbt_ms: ms(self.tbt_ms),
                    fcp_ms: ms(self.fcp_ms),
                    si_ms: ms(self.si_ms),
                },
                field_url: field.url,
                field_origin: field.origin,
                opportunities: self.opportunities.map(|o| o.0).unwrap_or_default(),
            }
        });
        StoredTest {
            n: self.n,
            strategy: Strategy::from_slug(&self.strategy).unwrap_or(Strategy::Mobile),
            url: self.url,
            status: self.status,
            fetched_at: self.fetched_at,
            reused: self.reused,
            result,
            error: self.error,
        }
    }
}

/// A run, as the audit shows it.
#[derive(Debug, Clone, FromRow)]
pub struct Run {
    pub id: Uuid,
    pub crawl_id: Uuid,
    /// `queued`, `done` or `superseded`.
    pub status: String,
    pub created_at: OffsetDateTime,
    pub finished_at: Option<OffsetDateTime>,
    pub score: Option<i16>,
}

/// Queues the page speed run of a finished crawl: each of `pages` (home page first) on mobile,
/// and on desktop too when `desktop`. `None` (nothing queued) for a crawl of a site no account
/// owns (a no-signup audit), a no-signup audit's crawl, or one that already has its run. With
/// no page, the run is stored already done, so the audit can say there was nothing to test.
pub async fn enqueue(
    pool: &PgPool,
    crawl_id: Uuid,
    pages: &[Url],
    desktop: bool,
) -> Result<Option<Uuid>, sqlx::Error> {
    let pages: Vec<&Url> = pages
        .iter()
        .filter(|u| u.as_str().len() <= codoseo_core::url::MAX_URL_LEN)
        .take(MAX_RUN_PAGES)
        .collect();
    let mut tx = pool.begin().await?;
    let owner: Option<(Uuid, Option<Uuid>, String)> = sqlx::query_as(
        "SELECT c.site_id, s.account_id, c.trigger::text FROM crawls c \
         JOIN sites s ON s.id = c.site_id WHERE c.id = $1",
    )
    .bind(crawl_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((site_id, Some(account_id), trigger)) = owner else {
        return Ok(None);
    };
    if trigger == "quick" {
        return Ok(None);
    }
    let id: Option<Uuid> = sqlx::query_scalar(
        "INSERT INTO psi_runs (crawl_id, site_id, account_id, status, finished_at) \
         VALUES ($1, $2, $3, CASE WHEN $4 THEN 'done' ELSE 'queued' END, \
                 CASE WHEN $4 THEN now() END) \
         ON CONFLICT (crawl_id) DO NOTHING RETURNING id",
    )
    .bind(crawl_id)
    .bind(site_id)
    .bind(account_id)
    .bind(pages.is_empty())
    .fetch_optional(&mut *tx)
    .await?;
    let Some(id) = id else {
        return Ok(None);
    };
    let superseded: Vec<Uuid> = sqlx::query_scalar(
        "UPDATE psi_runs SET status = 'superseded', finished_at = now() \
         WHERE site_id = $1 AND id <> $2 AND status = 'queued' RETURNING id",
    )
    .bind(site_id)
    .bind(id)
    .fetch_all(&mut *tx)
    .await?;
    if !superseded.is_empty() {
        sqlx::query(
            "UPDATE psi_results SET status = 'failed', error = $2 \
             WHERE run_id = ANY($1) AND status = 'queued'",
        )
        .bind(&superseded)
        .bind(SUPERSEDED)
        .execute(&mut *tx)
        .await?;
    }
    let mut strategies = vec![Strategy::Mobile.slug()];
    if desktop {
        strategies.push(Strategy::Desktop.slug());
    }
    let urls: Vec<String> = pages.iter().map(|u| u.as_str().to_owned()).collect();
    let hashes: Vec<i64> = pages
        .iter()
        .map(|u| codoseo_core::url::url_hash(u) as i64)
        .collect();
    sqlx::query(
        "INSERT INTO psi_results (run_id, n, strategy, url, url_hash) \
         SELECT $1, t.n::smallint, s, t.url, t.url_hash \
         FROM unnest($2::text[], $3::bigint[]) WITH ORDINALITY AS t(url, url_hash, n) \
         CROSS JOIN unnest($4::text[]) AS s",
    )
    .bind(id)
    .bind(&urls)
    .bind(&hashes)
    .bind(&strategies)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Some(id))
}

/// Claims the oldest queued test (by run, then page, mobile first), or `None` when none waits.
pub async fn claim(pool: &PgPool, worker_id: &str) -> Result<Option<ClaimedTest>, sqlx::Error> {
    sqlx::query_as(
        "WITH next AS ( \
           SELECT r.run_id, r.n, r.strategy FROM psi_results r \
           JOIN psi_runs u ON u.id = r.run_id \
           WHERE r.status = 'queued' AND u.status = 'queued' \
           ORDER BY u.created_at, r.n, r.strategy DESC \
           FOR UPDATE OF r SKIP LOCKED LIMIT 1 \
         ), claimed AS ( \
           UPDATE psi_results r SET status = 'running', worker_id = $1, started_at = now() \
           FROM next WHERE r.run_id = next.run_id AND r.n = next.n \
             AND r.strategy = next.strategy \
           RETURNING r.run_id, r.n, r.strategy, r.url, r.url_hash, r.attempt \
         ) \
         SELECT c.run_id, c.n, c.strategy, c.url, c.url_hash, c.attempt, u.crawl_id, \
                u.site_id, u.account_id \
         FROM claimed c JOIN psi_runs u ON u.id = c.run_id",
    )
    .bind(worker_id)
    .fetch_optional(pool)
    .await
}

/// Stores how a test ended, if `worker_id` still holds it. Returns whether it did.
pub async fn finish(
    pool: &PgPool,
    test: &ClaimedTest,
    worker_id: &str,
    outcome: &Outcome,
) -> Result<bool, sqlx::Error> {
    let q = match outcome {
        Outcome::Done {
            result,
            fetched_at,
            reused,
        } => {
            let score = |v: Option<u8>| v.map(i16::from);
            let ms = |v: Option<f64>| v.map(|v| v.round().min(f64::from(i32::MAX)) as i32);
            let field = StoredField {
                url: result.field_url.clone(),
                origin: result.field_origin.clone(),
            };
            sqlx::query(
                "UPDATE psi_results SET status = 'done', fetched_at = $5, reused = $6, \
                   performance = $7, accessibility = $8, best_practices = $9, seo = $10, \
                   lcp_ms = $11, cls = $12, tbt_ms = $13, fcp_ms = $14, si_ms = $15, \
                   field = $16, opportunities = $17, error = NULL \
                 WHERE run_id = $1 AND n = $2 AND strategy = $3 AND status = 'running' \
                   AND worker_id = $4",
            )
            .bind(test.run_id)
            .bind(test.n)
            .bind(&test.strategy)
            .bind(worker_id)
            .bind(fetched_at)
            .bind(reused)
            .bind(score(result.scores.performance))
            .bind(score(result.scores.accessibility))
            .bind(score(result.scores.best_practices))
            .bind(score(result.scores.seo))
            .bind(ms(result.lab.lcp_ms))
            .bind(result.lab.cls.map(|c| c as f32))
            .bind(ms(result.lab.tbt_ms))
            .bind(ms(result.lab.fcp_ms))
            .bind(ms(result.lab.si_ms))
            .bind(sqlx::types::Json(field))
            .bind(sqlx::types::Json(&result.opportunities))
        }
        Outcome::Failed { error } => sqlx::query(
            "UPDATE psi_results SET status = 'failed', error = $5 \
             WHERE run_id = $1 AND n = $2 AND strategy = $3 AND status = 'running' \
               AND worker_id = $4",
        )
        .bind(test.run_id)
        .bind(test.n)
        .bind(&test.strategy)
        .bind(worker_id)
        .bind(clip(error, 300)),
    };
    Ok(q.execute(pool).await?.rows_affected() == 1)
}

/// Hands a claimed test back to the queue, untried (the worker is shutting down).
pub async fn unclaim(
    pool: &PgPool,
    test: &ClaimedTest,
    worker_id: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE psi_results SET status = 'queued', worker_id = NULL, started_at = NULL \
         WHERE run_id = $1 AND n = $2 AND strategy = $3 AND status = 'running' \
           AND worker_id = $4",
    )
    .bind(test.run_id)
    .bind(test.n)
    .bind(&test.strategy)
    .bind(worker_id)
    .execute(pool)
    .await?;
    Ok(())
}

/// The newest test of `url` on `strategy` from any run, when it is under [`REUSE_WITHIN`] old:
/// what it found and when Google ran it.
pub async fn reusable(
    pool: &PgPool,
    url: &str,
    url_hash: i64,
    strategy: &str,
) -> Result<Option<(PsiResult, OffsetDateTime)>, sqlx::Error> {
    let row: Option<TestRow> = sqlx::query_as(&format!(
        "SELECT {TEST_COLUMNS} FROM psi_results \
         WHERE url_hash = $1 AND strategy = $2 AND url = $3 AND status = 'done' \
           AND fetched_at > now() - $4::interval \
         ORDER BY fetched_at DESC LIMIT 1"
    ))
    .bind(url_hash)
    .bind(strategy)
    .bind(url)
    .bind(format!("{} seconds", REUSE_WITHIN.whole_seconds()))
    .fetch_optional(pool)
    .await?;
    Ok(row.and_then(|r| {
        let t = r.into_test();
        Some((t.result?, t.fetched_at?))
    }))
}

/// What [`reserve_call`] decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reserve {
    /// Counted: make the call.
    Granted,
    /// The install's daily budget is spent.
    InstallFull,
    /// The account's daily share is spent.
    AccountFull,
}

/// Counts one call to the API for `account_id` today (UTC), unless the install already made
/// `install_daily` calls today or the account `account_daily`. One lock serialises the check and
/// the count across every worker.
pub async fn reserve_call(
    pool: &PgPool,
    account_id: Uuid,
    install_daily: u32,
    account_daily: u32,
) -> Result<Reserve, sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('codoseo_psi_usage'))")
        .execute(&mut *tx)
        .await?;
    let (install, account): (i64, i64) = sqlx::query_as(
        "SELECT coalesce(sum(calls), 0)::bigint, \
                coalesce(sum(calls) FILTER (WHERE account_id = $1), 0)::bigint \
         FROM psi_usage WHERE day = (now() AT TIME ZONE 'utc')::date",
    )
    .bind(account_id)
    .fetch_one(&mut *tx)
    .await?;
    if install >= i64::from(install_daily) {
        return Ok(Reserve::InstallFull);
    }
    if account >= i64::from(account_daily) {
        return Ok(Reserve::AccountFull);
    }
    sqlx::query(
        "INSERT INTO psi_usage (day, account_id, calls) \
         VALUES ((now() AT TIME ZONE 'utc')::date, $1, 1) \
         ON CONFLICT (day, account_id) DO UPDATE SET calls = psi_usage.calls + 1",
    )
    .bind(account_id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Reserve::Granted)
}

/// Calls made today (UTC): by the whole install, and by `account_id`.
pub async fn usage_today(pool: &PgPool, account_id: Uuid) -> Result<(i64, i64), sqlx::Error> {
    sqlx::query_as(
        "SELECT coalesce(sum(calls), 0)::bigint, \
                coalesce(sum(calls) FILTER (WHERE account_id = $1), 0)::bigint \
         FROM psi_usage WHERE day = (now() AT TIME ZONE 'utc')::date",
    )
    .bind(account_id)
    .fetch_one(pool)
    .await
}

/// A run that [`settle`] closed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settled {
    pub crawl_id: Uuid,
    pub score: Option<u8>,
    /// Alerts recorded as changes of the crawl.
    pub changes: usize,
}

/// Closes `run_id` once none of its tests is queued or running: stores its summary score on
/// the run and on its crawl, and records the alerts its tests call for as changes of the crawl
/// (with a `send_alert` job). `None` when the run is not ready, or already closed. A run
/// superseded meanwhile is not closed (its finished tests still count as history).
pub async fn settle(pool: &PgPool, run_id: Uuid) -> Result<Option<Settled>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let run: Option<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT crawl_id, site_id FROM psi_runs WHERE id = $1 AND status = 'queued' \
           AND NOT EXISTS (SELECT 1 FROM psi_results \
                           WHERE run_id = $1 AND status IN ('queued', 'running')) \
         FOR UPDATE",
    )
    .bind(run_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((crawl_id, site_id)) = run else {
        return Ok(None);
    };
    let tests: Vec<StoredTest> = sqlx::query_as::<_, TestRow>(&format!(
        "SELECT {TEST_COLUMNS} FROM psi_results WHERE run_id = $1 ORDER BY n, strategy DESC"
    ))
    .bind(run_id)
    .fetch_all(&mut *tx)
    .await?
    .into_iter()
    .map(TestRow::into_test)
    .collect();
    let scores: Vec<(Strategy, Option<u8>)> = tests
        .iter()
        .filter_map(|t| {
            t.result
                .as_ref()
                .map(|r| (t.strategy, r.scores.performance))
        })
        .collect();
    let score = summary_score(&scores);
    sqlx::query(
        "UPDATE psi_runs SET status = 'done', finished_at = now(), score = $2 WHERE id = $1",
    )
    .bind(run_id)
    .bind(score.map(i16::from))
    .execute(&mut *tx)
    .await?;
    sqlx::query("UPDATE crawls SET speed_score = $2 WHERE id = $1")
        .bind(crawl_id)
        .bind(score.map(i16::from))
        .execute(&mut *tx)
        .await?;

    let mut changes: Vec<Change> = Vec::new();
    for t in &tests {
        // A reused result is no new test: whatever it says was said when it was made.
        let (Some(fetched_at), false) = (t.fetched_at, t.reused) else {
            continue;
        };
        let hash = Url::parse(&t.url)
            .map(|u| codoseo_core::url::url_hash(&u) as i64)
            .unwrap_or_default();
        let history = history(&mut tx, site_id, &t.url, hash, t.strategy, fetched_at).await?;
        let url = Url::parse(&t.url).ok();
        for alert in speed_alerts(&history) {
            changes.push(alert_change(&alert, t.strategy, url.clone()));
        }
    }
    crate::finalize::insert_changes(&mut tx, crawl_id, site_id, &changes).await?;
    crate::finalize::enqueue_alert_job(&mut tx, crawl_id, !changes.is_empty()).await?;
    tx.commit().await?;
    Ok(Some(Settled {
        crawl_id,
        score,
        changes: changes.len(),
    }))
}

/// The site's finished tests of `url` on `strategy` up to `until`, oldest first (the last few,
/// enough for the alert rule).
async fn history(
    tx: &mut Transaction<'_, Postgres>,
    site_id: Uuid,
    url: &str,
    url_hash: i64,
    strategy: Strategy,
    until: OffsetDateTime,
) -> Result<Vec<TestPoint>, sqlx::Error> {
    let rows: Vec<TestRow> = sqlx::query_as(&format!(
        "SELECT {} FROM psi_results r JOIN psi_runs u ON u.id = r.run_id \
         WHERE u.site_id = $1 AND r.url_hash = $2 AND r.url = $3 AND r.strategy = $4 \
           AND r.status = 'done' AND r.fetched_at <= $5 \
         ORDER BY r.fetched_at DESC LIMIT 8",
        TEST_COLUMNS
            .split(',')
            .map(|c| format!("r.{}", c.trim()))
            .collect::<Vec<_>>()
            .join(", ")
    ))
    .bind(site_id)
    .bind(url_hash)
    .bind(url)
    .bind(strategy.slug())
    .bind(until)
    .fetch_all(&mut **tx)
    .await?;
    let mut points: Vec<TestPoint> = rows
        .into_iter()
        .map(TestRow::into_test)
        .filter_map(|t| {
            let at = t.fetched_at?.unix_timestamp();
            t.result.map(|r| TestPoint::of(at, &r))
        })
        .collect();
    points.reverse();
    Ok(points)
}

/// The change row for an alert on a page tested on `strategy`.
pub fn alert_change(alert: &SpeedAlert, strategy: Strategy, url: Option<Url>) -> Change {
    match *alert {
        SpeedAlert::VitalFailed {
            metric,
            before,
            after,
            source,
        } => Change {
            kind: ChangeKind::SpeedVitalFailed,
            severity: Severity::Warning,
            url,
            before: format!("{} {}", metric.short(), metric.format(before)),
            after: format!(
                "{} {} ({}, {})",
                metric.short(),
                metric.format(after),
                strategy.slug(),
                match source {
                    VitalsSource::Field => "real users",
                    VitalsSource::Lab => "lab test",
                }
            ),
        },
        SpeedAlert::PerformanceDropped { before, after } => Change {
            kind: ChangeKind::SpeedPerformanceDropped,
            severity: Severity::Notice,
            url,
            before: before.to_string(),
            after: format!("{after} ({})", strategy.slug()),
        },
    }
}

/// Tests left `running` longer than `after` (their worker died): queued again once, failed
/// the second time. Returns the runs touched, for [`settle`].
pub async fn requeue_stale(
    pool: &PgPool,
    after: std::time::Duration,
) -> Result<Vec<Uuid>, sqlx::Error> {
    let interval = format!("{} seconds", after.as_secs());
    let mut runs: Vec<Uuid> = sqlx::query_scalar(
        "UPDATE psi_results SET status = 'failed', error = 'The test did not finish' \
         WHERE status = 'running' AND started_at < now() - $1::interval AND attempt >= 1 \
         RETURNING run_id",
    )
    .bind(&interval)
    .fetch_all(pool)
    .await?;
    let requeued: Vec<Uuid> = sqlx::query_scalar(
        "UPDATE psi_results SET status = 'queued', attempt = attempt + 1, worker_id = NULL, \
           started_at = NULL \
         WHERE status = 'running' AND started_at < now() - $1::interval AND attempt < 1 \
         RETURNING run_id",
    )
    .bind(&interval)
    .fetch_all(pool)
    .await?;
    runs.extend(requeued);
    runs.sort();
    runs.dedup();
    Ok(runs)
}

/// Runs queued more than [`RUN_EXPIRES_AFTER`] ago: their untested pages fail. Returns the
/// runs, for [`settle`]. Also forgets usage counts older than a week.
pub async fn expire(pool: &PgPool) -> Result<Vec<Uuid>, sqlx::Error> {
    let mut runs: Vec<Uuid> = sqlx::query_scalar(
        "UPDATE psi_results r SET status = 'failed', error = $2 FROM psi_runs u \
         WHERE u.id = r.run_id AND u.status = 'queued' AND r.status = 'queued' \
           AND u.created_at < now() - $1::interval \
         RETURNING r.run_id",
    )
    .bind(format!("{} seconds", RUN_EXPIRES_AFTER.whole_seconds()))
    .bind(EXPIRED)
    .fetch_all(pool)
    .await?;
    runs.sort();
    runs.dedup();
    sqlx::query("DELETE FROM psi_usage WHERE day < (now() AT TIME ZONE 'utc')::date - 7")
        .execute(pool)
        .await?;
    Ok(runs)
}

/// The run of `crawl_id`, if it has one.
pub async fn run_for_crawl(pool: &PgPool, crawl_id: Uuid) -> Result<Option<Run>, sqlx::Error> {
    sqlx::query_as(
        "SELECT id, crawl_id, status, created_at, finished_at, score FROM psi_runs \
         WHERE crawl_id = $1",
    )
    .bind(crawl_id)
    .fetch_optional(pool)
    .await
}

/// The site's newest run with at least one finished test, and the crawl it belongs to.
pub async fn latest_run(pool: &PgPool, site_id: Uuid) -> Result<Option<Run>, sqlx::Error> {
    sqlx::query_as(
        "SELECT id, crawl_id, status, created_at, finished_at, score FROM psi_runs u \
         WHERE site_id = $1 AND EXISTS (SELECT 1 FROM psi_results r \
                                        WHERE r.run_id = u.id AND r.status = 'done') \
         ORDER BY created_at DESC LIMIT 1",
    )
    .bind(site_id)
    .fetch_optional(pool)
    .await
}

/// A run's tests, home page first, mobile before desktop.
pub async fn tests(pool: &PgPool, run_id: Uuid) -> Result<Vec<StoredTest>, sqlx::Error> {
    let rows: Vec<TestRow> = sqlx::query_as(&format!(
        "SELECT {TEST_COLUMNS} FROM psi_results WHERE run_id = $1 ORDER BY n, strategy DESC"
    ))
    .bind(run_id)
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(TestRow::into_test).collect())
}

fn clip(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((i, _)) => s[..i].to_owned(),
        None => s.to_owned(),
    }
}
