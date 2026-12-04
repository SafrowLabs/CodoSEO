//! The rendered JavaScript sample's queue (`render_samples`, `render_pages`, `render_accounts`):
//! after a monitored crawl, a few key pages wait to be rendered in headless Chrome.
//!
//! The queue hands out one page at a time ([`claim`]):
//!
//! - at most `concurrency` pages render at once, across every worker (the browser is shared);
//! - one page per domain at a time, and one per account (so the fairness below holds with more
//!   than one page rendering at once: an account is only marked served when its page ends);
//! - Pro and self-hosted samples ([`Tier::Priority`]) before Lite ones, except that a Lite sample
//!   that has waited [`LITE_AGING_MINUTES`] counts as Priority, so it is never starved;
//! - among those, the account served longest ago goes first (`render_accounts`, marked when one
//!   of its pages ends, so a page given back unrendered doesn't count), so accounts take turns
//!   page by page and one account's many sites can't hold up another's;
//! - then the oldest sample, and its pages in order.
//!
//! A newer crawl's sample supersedes the site's older one ([`enqueue`]); a sample not finished
//! [`QUEUE_LIMIT_HOURS`] after it was queued expires ([`expire_queued`]); a page whose worker
//! died is queued once more, then failed ([`requeue_stale`]). Pages are kept for a site's
//! latest two crawls, like the other per-page tables (`crate::prune`, queued by finalize).
//!
//! Nothing here touches `pages`, `changes` or a crawl's scores: the findings stay with the sample.

use codoseo_core::check::CheckId;
use codoseo_core::plan::Plan;
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, PgPool, Postgres, Transaction};
use time::OffsetDateTime;
use url::Url;
use uuid::Uuid;

/// Most pages one sample holds (the database refuses more).
pub const MAX_SAMPLE_PAGES: usize = 50;
/// Minutes after which a queued Lite sample is served like a Pro one.
pub const LITE_AGING_MINUTES: i64 = 10;
/// Hours a sample may take, from being queued to its last page, before it expires.
pub const QUEUE_LIMIT_HOURS: i64 = 6;
/// Longest stored error, in characters (the database refuses more).
pub const MAX_ERROR_CHARS: usize = 200;
/// A page left `running` by a dead worker for the second time fails with this.
pub const STALE_REASON: &str = "The renderer stopped twice on this page";
/// A sample stopped by the worker's circuit breaker.
pub const STOPPED_REASON: &str =
    "Stopped early: several pages timed out or crashed the renderer, so the rest were skipped";
/// A sample stopped because the account's plan no longer includes it.
pub const PLAN_REASON: &str = "Stopped: the plan no longer includes the rendered sample";
/// A crawl with no page the sample could take.
pub const NO_PAGES_REASON: &str = "No page of this crawl could be sampled: the sample takes the key pages that are indexable HTML pages robots.txt allows, and there were none";
/// A sample whose every page failed.
pub const ALL_FAILED_REASON: &str = "No page could be rendered";
/// A sample that did not finish in time.
/// A page the renderer was unavailable for [`MAX_UNAVAILABLE`] times.
pub const UNAVAILABLE_REASON: &str = "The renderer was unavailable each time this page was tried";
/// Times a page may find the renderer unavailable mid-render (counted on the page, so across
/// workers and restarts) before it fails with [`UNAVAILABLE_REASON`].
pub const MAX_UNAVAILABLE: i16 = 3;
pub const EXPIRED_REASON: &str = "Not finished within 6 hours because the renderer was busy. The next crawl renders a new sample.";

/// Which side of the queue a sample waits on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tier {
    /// Pro and self-hosted.
    Priority,
    /// Lite: served after Priority, until it has waited [`LITE_AGING_MINUTES`].
    Standard,
}

impl Tier {
    /// The tier of a plan that has rendered samples; `None` for Free.
    pub fn for_plan(plan: Plan) -> Option<Tier> {
        match plan {
            Plan::Pro | Plan::SelfHosted => Some(Tier::Priority),
            Plan::Lite => Some(Tier::Standard),
            Plan::Free => None,
        }
    }

    fn value(self) -> i16 {
        match self {
            Tier::Priority => 0,
            Tier::Standard => 1,
        }
    }
}

/// A sample's state, as `render_samples.status` has it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SampleStatus {
    Queued,
    Running,
    Done,
    Failed,
    Superseded,
    Expired,
}

impl SampleStatus {
    fn parse(s: &str) -> SampleStatus {
        match s {
            "running" => SampleStatus::Running,
            "done" => SampleStatus::Done,
            "failed" => SampleStatus::Failed,
            "superseded" => SampleStatus::Superseded,
            "expired" => SampleStatus::Expired,
            _ => SampleStatus::Queued,
        }
    }
}

/// A page's state, as `render_pages.status` has it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageStatus {
    Queued,
    Running,
    Done,
    Failed,
    /// Its sample was superseded or expired before it was rendered.
    Skipped,
}

impl PageStatus {
    fn parse(s: &str) -> PageStatus {
        match s {
            "running" => PageStatus::Running,
            "done" => PageStatus::Done,
            "failed" => PageStatus::Failed,
            "skipped" => PageStatus::Skipped,
            _ => PageStatus::Queued,
        }
    }
}

/// What a settled sample found: pages rendered and failed, and how many pages fired each render
/// check, in [`CheckId::RENDER`] order.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SampleSummary {
    pub done: u32,
    pub failed: u32,
    pub findings: Vec<u32>,
}

impl SampleSummary {
    /// The checks at least one page fired, with their page counts.
    pub fn counts(&self) -> Vec<(CheckId, u32)> {
        CheckId::RENDER
            .into_iter()
            .zip(self.findings.iter().copied())
            .filter(|(_, n)| *n > 0)
            .collect()
    }
}

/// A sample as stored.
#[derive(Debug, Clone)]
pub struct Sample {
    pub id: Uuid,
    pub crawl_id: Uuid,
    pub site_id: Uuid,
    pub status: SampleStatus,
    pub pages_total: i16,
    pub pages_done: i16,
    pub created_at: OffsetDateTime,
    pub finished_at: Option<OffsetDateTime>,
    pub summary: Option<SampleSummary>,
    pub failure_reason: Option<String>,
}

/// A sampled page as stored.
#[derive(Debug, Clone)]
pub struct SamplePage {
    pub n: i16,
    pub url: String,
    pub url_hash: i64,
    pub status: PageStatus,
    pub attempt: i16,
    /// The render checks it fired, in check ID order.
    pub findings: Vec<CheckId>,
    /// A `codoseo_render::RenderResult` once rendered.
    pub result: Option<serde_json::Value>,
    pub error: Option<String>,
}

/// A page handed to a worker.
#[derive(Debug, Clone, FromRow)]
pub struct ClaimedPage {
    pub sample_id: Uuid,
    pub n: i16,
    pub url: String,
    pub url_hash: i64,
    pub domain: String,
    pub attempt: i16,
    pub crawl_id: Uuid,
    pub site_id: Uuid,
    pub account_id: Uuid,
}

/// How a page ended.
#[derive(Debug, Clone)]
pub enum PageOutcome {
    /// Rendered: the checks it fired and its `codoseo_render::RenderResult` as JSON.
    Done {
        findings: Vec<CheckId>,
        result: serde_json::Value,
    },
    /// Could not be rendered; the reason is cut to [`MAX_ERROR_CHARS`].
    Failed { error: String },
}

/// The render checks as `render_pages.findings` bits: bit 0 is [`CheckId::RENDER`]'s first.
/// Other checks are ignored. The same mapping as `codoseo_render::findings_mask`.
pub fn findings_mask(findings: &[CheckId]) -> i32 {
    let base = CheckId::RENDER[0].bit();
    findings
        .iter()
        .filter(|c| c.is_render())
        .fold(0, |m, c| m | (1 << (c.bit() - base)))
}

/// The checks a [`findings_mask`] holds, in check ID order.
pub fn findings_from_mask(mask: i32) -> Vec<CheckId> {
    let base = CheckId::RENDER[0].bit();
    CheckId::RENDER
        .into_iter()
        .filter(|c| mask & (1 << (c.bit() - base)) != 0)
        .collect()
}

/// Queues the sample of a finished crawl: `pages` in the order they should render, at most
/// [`MAX_SAMPLE_PAGES`] (the rest are dropped). Supersedes the site's earlier sample if it is
/// still queued or running: its pages not yet claimed are skipped, a page rendering now finishes
/// and is kept. With no page left to queue (none given, or every one too long to keep), the
/// crawl gets a settled empty sample instead ([`enqueue_empty`] with [`NO_PAGES_REASON`]).
/// `None` when the crawl's site has no account (a no-signup audit) or the crawl already has its
/// sample.
pub async fn enqueue(
    pool: &PgPool,
    crawl_id: Uuid,
    tier: Tier,
    pages: &[Url],
) -> Result<Option<Uuid>, sqlx::Error> {
    let pages: Vec<&Url> = pages
        .iter()
        .filter(|u| u.as_str().len() <= codoseo_core::url::MAX_URL_LEN)
        .take(MAX_SAMPLE_PAGES)
        .collect();
    if pages.is_empty() {
        // Every page was too long to keep: the crawl still gets its (empty) sample.
        return enqueue_empty(pool, crawl_id, tier, NO_PAGES_REASON).await;
    }
    let mut tx = pool.begin().await?;
    let owner: Option<(Uuid, Option<Uuid>, String)> = sqlx::query_as(
        "SELECT c.site_id, s.account_id, c.domain FROM crawls c JOIN sites s ON s.id = c.site_id \
         WHERE c.id = $1",
    )
    .bind(crawl_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((site_id, Some(account_id), domain)) = owner else {
        return Ok(None);
    };
    let id: Option<Uuid> = sqlx::query_scalar(
        "INSERT INTO render_samples (crawl_id, site_id, account_id, domain, tier, pages_total) \
         VALUES ($1, $2, $3, $4, $5, $6) ON CONFLICT (crawl_id) DO NOTHING RETURNING id",
    )
    .bind(crawl_id)
    .bind(site_id)
    .bind(account_id)
    .bind(&domain)
    .bind(tier.value())
    .bind(pages.len() as i16)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(id) = id else {
        return Ok(None);
    };
    let superseded: Vec<Uuid> = sqlx::query_scalar(
        "UPDATE render_samples SET status = 'superseded', finished_at = now() \
         WHERE site_id = $1 AND id <> $2 AND status IN ('queued', 'running') RETURNING id",
    )
    .bind(site_id)
    .bind(id)
    .fetch_all(&mut *tx)
    .await?;
    skip_queued(&mut tx, &superseded).await?;
    let urls: Vec<String> = pages.iter().map(|u| u.as_str().to_owned()).collect();
    let hashes: Vec<i64> = pages
        .iter()
        .map(|u| codoseo_core::url::url_hash(u) as i64)
        .collect();
    sqlx::query(
        "INSERT INTO render_pages (sample_id, n, url, url_hash, domain) \
         SELECT $1, t.n::smallint, t.url, t.url_hash, $4 \
         FROM unnest($2::text[], $3::bigint[]) WITH ORDINALITY AS t(url, url_hash, n)",
    )
    .bind(id)
    .bind(&urls)
    .bind(&hashes)
    .bind(&domain)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Some(id))
}

/// Marks the queued pages of `samples` skipped.
async fn skip_queued(
    tx: &mut Transaction<'_, Postgres>,
    samples: &[Uuid],
) -> Result<(), sqlx::Error> {
    if samples.is_empty() {
        return Ok(());
    }
    sqlx::query(
        "UPDATE render_pages SET status = 'skipped', finished_at = now() \
         WHERE sample_id = ANY($1) AND status = 'queued'",
    )
    .bind(samples)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Claims the next page to render (see the module doc for the order), or `None` when
/// `concurrency` pages already render or none waits.
pub async fn claim(
    pool: &PgPool,
    worker_id: &str,
    concurrency: u32,
) -> Result<Option<ClaimedPage>, sqlx::Error> {
    // Most polls find nothing: no lock for those.
    let any: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM render_pages WHERE status = 'queued')")
            .fetch_one(pool)
            .await?;
    if !any || concurrency == 0 {
        return Ok(None);
    }
    let mut tx = pool.begin().await?;
    // The count and the claim under one lock, so two workers can't both see room for one more.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('codoseo.render.claim'))")
        .execute(&mut *tx)
        .await?;
    let running: i64 =
        sqlx::query_scalar("SELECT count(*) FROM render_pages WHERE status = 'running'")
            .fetch_one(&mut *tx)
            .await?;
    if running >= i64::from(concurrency) {
        tx.commit().await?;
        return Ok(None);
    }
    let next: Option<(Uuid, i16)> = sqlx::query_as(
        "SELECT p.sample_id, p.n FROM render_pages p \
         JOIN render_samples s ON s.id = p.sample_id \
         LEFT JOIN render_accounts a ON a.account_id = s.account_id \
         WHERE p.status = 'queued' AND s.status IN ('queued', 'running') \
           AND NOT EXISTS (SELECT 1 FROM render_pages r \
                           WHERE r.domain = p.domain AND r.status = 'running') \
           AND NOT EXISTS (SELECT 1 FROM render_pages r \
                           JOIN render_samples rs ON rs.id = r.sample_id \
                           WHERE rs.account_id = s.account_id AND r.status = 'running') \
         ORDER BY CASE WHEN s.tier = 0 \
                         OR s.created_at <= now() - make_interval(mins => $1::int) \
                       THEN 0 ELSE 1 END, \
                  a.last_served_at ASC NULLS FIRST, s.created_at, s.id, p.n \
         LIMIT 1 \
         FOR UPDATE OF p SKIP LOCKED",
    )
    .bind(LITE_AGING_MINUTES as i32)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((sample_id, n)) = next else {
        tx.commit().await?;
        return Ok(None);
    };
    let claimed: ClaimedPage = sqlx::query_as(
        "UPDATE render_pages p \
         SET status = 'running', worker_id = $3, started_at = now(), heartbeat_at = now() \
         FROM render_samples s \
         WHERE p.sample_id = $1 AND p.n = $2 AND s.id = p.sample_id \
         RETURNING p.sample_id, p.n, p.url, p.url_hash, p.domain, p.attempt, \
                   s.crawl_id, s.site_id, s.account_id",
    )
    .bind(sample_id)
    .bind(n)
    .bind(worker_id)
    .fetch_one(&mut *tx)
    .await?;
    sqlx::query(
        "UPDATE render_samples SET status = 'running', started_at = coalesce(started_at, now()) \
         WHERE id = $1 AND status = 'queued'",
    )
    .bind(sample_id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Some(claimed))
}

/// Records that `worker_id` is still rendering the page. False when the page is no longer its
/// own (it was queued again after a stale heartbeat, or finished): the worker drops it.
pub async fn heartbeat(
    pool: &PgPool,
    sample_id: Uuid,
    n: i16,
    worker_id: &str,
) -> Result<bool, sqlx::Error> {
    let r = sqlx::query(
        "UPDATE render_pages SET heartbeat_at = now() \
         WHERE sample_id = $1 AND n = $2 AND status = 'running' AND worker_id = $3",
    )
    .bind(sample_id)
    .bind(n)
    .bind(worker_id)
    .execute(pool)
    .await?;
    Ok(r.rows_affected() == 1)
}

/// Stores how a page ended and settles its sample when it was the last. False when the page is
/// no longer `worker_id`'s (nothing is written).
pub async fn finish(
    pool: &PgPool,
    sample_id: Uuid,
    n: i16,
    worker_id: &str,
    outcome: &PageOutcome,
) -> Result<bool, sqlx::Error> {
    let (status, findings, result, error) = match outcome {
        PageOutcome::Done { findings, result } => {
            ("done", findings_mask(findings), Some(result), None)
        }
        PageOutcome::Failed { error } => (
            "failed",
            0,
            None,
            Some(error.chars().take(MAX_ERROR_CHARS).collect::<String>()),
        ),
    };
    let mut tx = pool.begin().await?;
    let r = sqlx::query(
        "UPDATE render_pages SET status = $4, findings = $5, result = $6, error = $7, \
           finished_at = now(), heartbeat_at = NULL \
         WHERE sample_id = $1 AND n = $2 AND status = 'running' AND worker_id = $3",
    )
    .bind(sample_id)
    .bind(n)
    .bind(worker_id)
    .bind(status)
    .bind(findings)
    .bind(result)
    .bind(error)
    .execute(&mut *tx)
    .await?;
    if r.rows_affected() == 0 {
        return Ok(false);
    }
    // The account was served: it waits behind the others for its next page.
    sqlx::query(
        "INSERT INTO render_accounts (account_id, last_served_at) \
         SELECT account_id, clock_timestamp() FROM render_samples WHERE id = $1 \
         ON CONFLICT (account_id) DO UPDATE SET last_served_at = EXCLUDED.last_served_at",
    )
    .bind(sample_id)
    .execute(&mut *tx)
    .await?;
    settle(&mut tx, Some(sample_id)).await?;
    tx.commit().await?;
    Ok(true)
}

/// Counts the settled pages of `sample` (or, without one, of every queued or running sample)
/// and ends a queued or running sample with none left to render: `done`, or `failed` when no
/// page rendered. A superseded or expired sample keeps its status, and gets its summary once
/// its last running page ends.
async fn settle(
    tx: &mut Transaction<'_, Postgres>,
    sample: Option<Uuid>,
) -> Result<(), sqlx::Error> {
    let base = CheckId::RENDER[0].bit();
    let bits = CheckId::RENDER
        .iter()
        .map(|c| {
            format!(
                "count(*) FILTER (WHERE status = 'done' AND findings & {} <> 0)",
                1 << (c.bit() - base)
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    let sql = format!(
        "WITH x AS ( \
           SELECT sample_id, \
             count(*) FILTER (WHERE status = 'done') AS done, \
             count(*) FILTER (WHERE status = 'failed') AS failed, \
             count(*) FILTER (WHERE status IN ('queued', 'running')) AS open, \
             jsonb_build_array({bits}) AS findings \
           FROM render_pages \
           WHERE sample_id IN (SELECT id FROM render_samples \
                               WHERE CASE WHEN $1::uuid IS NULL \
                                          THEN status IN ('queued', 'running') \
                                          ELSE id = $1 END) \
           GROUP BY sample_id), \
         y AS ( \
           SELECT x.*, (s.status IN ('queued', 'running') AND x.open = 0) AS closing \
           FROM x JOIN render_samples s ON s.id = x.sample_id) \
         UPDATE render_samples s SET \
           pages_done = (y.done + y.failed)::smallint, \
           status = CASE WHEN NOT y.closing THEN s.status \
                         WHEN y.done > 0 THEN 'done' ELSE 'failed' END, \
           finished_at = CASE WHEN y.closing THEN now() ELSE s.finished_at END, \
           failure_reason = CASE WHEN y.closing AND y.done = 0 AND s.failure_reason IS NULL \
                                 THEN $2 \
                                 ELSE s.failure_reason END, \
           summary = CASE WHEN y.open = 0 THEN jsonb_build_object( \
             'done', y.done, 'failed', y.failed, 'findings', y.findings) ELSE s.summary END \
         FROM y WHERE s.id = y.sample_id"
    );
    sqlx::query(&sql)
        .bind(sample)
        .bind(ALL_FAILED_REASON)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Gives a claimed page back to the queue as it was (its attempt unchanged): the renderer was
/// not available, which is no fault of the page. False when the page is no longer `worker_id`'s.
pub async fn unclaim(
    pool: &PgPool,
    sample_id: Uuid,
    n: i16,
    worker_id: &str,
) -> Result<bool, sqlx::Error> {
    let r = sqlx::query(
        "UPDATE render_pages SET status = 'queued', worker_id = NULL, started_at = NULL, \
           heartbeat_at = NULL \
         WHERE sample_id = $1 AND n = $2 AND status = 'running' AND worker_id = $3",
    )
    .bind(sample_id)
    .bind(n)
    .bind(worker_id)
    .execute(pool)
    .await?;
    Ok(r.rows_affected() == 1)
}

/// What [`give_back`] did with a page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GiveBack {
    /// Back in the queue, its count one higher.
    Queued,
    /// The count reached [`MAX_UNAVAILABLE`]: failed with [`UNAVAILABLE_REASON`].
    Failed,
    /// No longer `worker_id`'s: nothing was written.
    Gone,
}

/// The renderer became unavailable while rendering a claimed page (the browser could not set
/// the render up, or its proxy failed): the page goes back to the queue and its count on the
/// page goes up, until [`MAX_UNAVAILABLE`], when it fails instead. A browser that doesn't
/// answer before a render starts is no reason to count: [`unclaim`] it.
pub async fn give_back(
    pool: &PgPool,
    sample_id: Uuid,
    n: i16,
    worker_id: &str,
) -> Result<GiveBack, sqlx::Error> {
    let count: Option<i16> = sqlx::query_scalar(
        "UPDATE render_pages SET unavailable = unavailable + 1 \
         WHERE sample_id = $1 AND n = $2 AND status = 'running' AND worker_id = $3 \
         RETURNING unavailable",
    )
    .bind(sample_id)
    .bind(n)
    .bind(worker_id)
    .fetch_optional(pool)
    .await?;
    let Some(count) = count else {
        return Ok(GiveBack::Gone);
    };
    let kept = if count >= MAX_UNAVAILABLE {
        let out = PageOutcome::Failed {
            error: UNAVAILABLE_REASON.to_owned(),
        };
        finish(pool, sample_id, n, worker_id, &out).await?
    } else {
        unclaim(pool, sample_id, n, worker_id).await?
    };
    Ok(match (kept, count >= MAX_UNAVAILABLE) {
        (false, _) => GiveBack::Gone,
        (true, true) => GiveBack::Failed,
        (true, false) => GiveBack::Queued,
    })
}

/// Stops a sample early: its pages not yet claimed are skipped, `reason` says why (for example
/// [`STOPPED_REASON`] from the worker's circuit breaker, or [`PLAN_REASON`]), and it settles
/// with what it has.
pub async fn stop(pool: &PgPool, sample_id: Uuid, reason: &str) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query(
        "UPDATE render_samples SET failure_reason = $2 \
         WHERE id = $1 AND status IN ('queued', 'running')",
    )
    .bind(sample_id)
    .bind(reason)
    .execute(&mut *tx)
    .await?;
    skip_queued(&mut tx, &[sample_id]).await?;
    settle(&mut tx, Some(sample_id)).await?;
    tx.commit().await
}

/// Stops a sample at the claimed page `n` of `worker_id`, in one transaction: that page and the
/// pages not yet claimed are skipped, `reason` says why, and the sample settles.
pub async fn stop_at(
    pool: &PgPool,
    sample_id: Uuid,
    n: i16,
    worker_id: &str,
    reason: &str,
) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query(
        "UPDATE render_pages SET status = 'skipped', finished_at = now(), heartbeat_at = NULL \
         WHERE sample_id = $1 AND n = $2 AND status = 'running' AND worker_id = $3",
    )
    .bind(sample_id)
    .bind(n)
    .bind(worker_id)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "UPDATE render_samples SET failure_reason = $2 \
         WHERE id = $1 AND status IN ('queued', 'running')",
    )
    .bind(sample_id)
    .bind(reason)
    .execute(&mut *tx)
    .await?;
    skip_queued(&mut tx, &[sample_id]).await?;
    settle(&mut tx, Some(sample_id)).await?;
    tx.commit().await
}

/// Counts one more page of the sample that timed out or crashed the renderer, and returns the
/// sample's count.
pub async fn add_lockup(pool: &PgPool, sample_id: Uuid) -> Result<i16, sqlx::Error> {
    sqlx::query_scalar(
        "UPDATE render_samples SET lockups = lockups + 1 WHERE id = $1 RETURNING lockups",
    )
    .bind(sample_id)
    .fetch_one(pool)
    .await
}

/// Records that a finished crawl had no page the sample could take: a settled sample with no
/// page and `reason`, superseding the site's earlier one as [`enqueue`] does. `None` when the
/// crawl's site has no account or the crawl already has its sample.
pub async fn enqueue_empty(
    pool: &PgPool,
    crawl_id: Uuid,
    tier: Tier,
    reason: &str,
) -> Result<Option<Uuid>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let owner: Option<(Uuid, Option<Uuid>, String)> = sqlx::query_as(
        "SELECT c.site_id, s.account_id, c.domain FROM crawls c JOIN sites s ON s.id = c.site_id \
         WHERE c.id = $1",
    )
    .bind(crawl_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((site_id, Some(account_id), domain)) = owner else {
        return Ok(None);
    };
    let id: Option<Uuid> = sqlx::query_scalar(
        "INSERT INTO render_samples (crawl_id, site_id, account_id, domain, tier, pages_total, \
           status, finished_at, failure_reason, summary) \
         VALUES ($1, $2, $3, $4, $5, 0, 'done', now(), $6, $7) \
         ON CONFLICT (crawl_id) DO NOTHING RETURNING id",
    )
    .bind(crawl_id)
    .bind(site_id)
    .bind(account_id)
    .bind(&domain)
    .bind(tier.value())
    .bind(reason)
    // The summary a settled sample gets, every count zero.
    .bind(serde_json::json!({
        "done": 0,
        "failed": 0,
        "findings": vec![0; CheckId::RENDER.len()],
    }))
    .fetch_optional(&mut *tx)
    .await?;
    let Some(id) = id else {
        return Ok(None);
    };
    let superseded: Vec<Uuid> = sqlx::query_scalar(
        "UPDATE render_samples SET status = 'superseded', finished_at = now() \
         WHERE site_id = $1 AND id <> $2 AND status IN ('queued', 'running') RETURNING id",
    )
    .bind(site_id)
    .bind(id)
    .fetch_all(&mut *tx)
    .await?;
    skip_queued(&mut tx, &superseded).await?;
    tx.commit().await?;
    Ok(Some(id))
}

/// The plan of the account a sample belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SamplePlan {
    Plan(Plan),
    /// A plan this build doesn't know (a newer one): not read as Free.
    Unknown,
    /// The sample or its account is gone.
    Gone,
}

/// The plan of the account `sample_id` belongs to.
pub async fn sample_plan(pool: &PgPool, sample_id: Uuid) -> Result<SamplePlan, sqlx::Error> {
    let plan: Option<String> = sqlx::query_scalar(
        "SELECT a.plan::text FROM render_samples r JOIN accounts a ON a.id = r.account_id \
         WHERE r.id = $1",
    )
    .bind(sample_id)
    .fetch_optional(pool)
    .await?;
    Ok(match plan {
        None => SamplePlan::Gone,
        Some(p) => serde_json::from_value(serde_json::Value::String(p))
            .map_or(SamplePlan::Unknown, SamplePlan::Plan),
    })
}

/// What the crawl read of robots.txt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CrawlRobots {
    /// Its status and body.
    Read(u16, String),
    /// The crawl kept no robots.txt (none was read): every page is allowed.
    None,
}

/// The robots.txt the crawl `crawl_id` of `site_id` read. A database error is an error: the
/// caller must not read it as "allowed".
pub async fn crawl_robots(
    pool: &PgPool,
    site_id: Uuid,
    crawl_id: Uuid,
) -> Result<CrawlRobots, sqlx::Error> {
    let row: Option<(Option<i16>, Option<String>)> = sqlx::query_as(
        "SELECT robots_status, robots_body FROM site_files WHERE site_id = $1 AND crawl_id = $2",
    )
    .bind(site_id)
    .bind(crawl_id)
    .fetch_optional(pool)
    .await?;
    Ok(
        match row.and_then(|(status, body)| Some((u16::try_from(status?).ok()?, body))) {
            Some((status, body)) => CrawlRobots::Read(status, body.unwrap_or_default()),
            None => CrawlRobots::None,
        },
    )
}

/// Moves pages whose worker stopped heartbeating more than `older_than` ago back to `queued`,
/// once; a page it happens to a second time fails with [`STALE_REASON`] (a page that crashes
/// the browser every time can't hold the queue). Returns how many pages moved.
pub async fn requeue_stale(
    pool: &PgPool,
    older_than: std::time::Duration,
) -> Result<u64, sqlx::Error> {
    let age = time::Duration::try_from(older_than).unwrap_or(time::Duration::ZERO);
    let threshold = OffsetDateTime::now_utc() - age;
    let mut tx = pool.begin().await?;
    let failed = sqlx::query(
        "UPDATE render_pages SET status = 'failed', finished_at = now(), error = $2, \
           heartbeat_at = NULL \
         WHERE status = 'running' AND heartbeat_at < $1 AND attempt > 0",
    )
    .bind(threshold)
    .bind(STALE_REASON)
    .execute(&mut *tx)
    .await?;
    let requeued = sqlx::query(
        "UPDATE render_pages SET status = 'queued', attempt = attempt + 1, worker_id = NULL, \
           started_at = NULL, heartbeat_at = NULL \
         WHERE status = 'running' AND heartbeat_at < $1 AND attempt = 0",
    )
    .bind(threshold)
    .execute(&mut *tx)
    .await?;
    if failed.rows_affected() > 0 {
        settle(&mut tx, None).await?;
    }
    tx.commit().await?;
    Ok(failed.rows_affected() + requeued.rows_affected())
}

/// Ends the samples queued more than [`QUEUE_LIMIT_HOURS`] ago that are not finished:
/// `expired`, their pages not yet claimed skipped, the ones already rendered kept. Returns how
/// many samples expired.
pub async fn expire_queued(pool: &PgPool) -> Result<u64, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let expired: Vec<Uuid> = sqlx::query_scalar(
        "UPDATE render_samples SET status = 'expired', finished_at = now(), failure_reason = $2 \
         WHERE status IN ('queued', 'running') \
           AND created_at < now() - make_interval(hours => $1::int) \
         RETURNING id",
    )
    .bind(QUEUE_LIMIT_HOURS as i32)
    .bind(EXPIRED_REASON)
    .fetch_all(&mut *tx)
    .await?;
    skip_queued(&mut tx, &expired).await?;
    tx.commit().await?;
    Ok(expired.len() as u64)
}

/// Drops the pages of samples whose crawl is past the site's latest two `done` crawls at once,
/// in one statement; the samples themselves (and their summaries) stay with the crawl history.
/// The worker does this in batches with the other per-page tables (`crate::prune`).
pub(crate) async fn prune_in(
    tx: &mut Transaction<'_, Postgres>,
    site_id: Uuid,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "DELETE FROM render_pages WHERE sample_id IN ( \
           SELECT r.id FROM render_samples r WHERE r.site_id = $1 AND r.crawl_id IN ( \
             SELECT id FROM crawls WHERE site_id = $1 AND status = 'done' \
             ORDER BY finished_at DESC, id DESC OFFSET 2))",
    )
    .bind(site_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// [`prune_in`] in a transaction of its own.
pub async fn prune(pool: &PgPool, site_id: Uuid) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin().await?;
    prune_in(&mut tx, site_id).await?;
    tx.commit().await
}

type SampleRow = (
    Uuid,
    Uuid,
    Uuid,
    String,
    i16,
    i16,
    OffsetDateTime,
    Option<OffsetDateTime>,
    Option<serde_json::Value>,
    Option<String>,
);

fn sample_from_row(r: SampleRow) -> Sample {
    let (
        id,
        crawl_id,
        site_id,
        status,
        pages_total,
        pages_done,
        created_at,
        finished_at,
        summary,
        failure_reason,
    ) = r;
    Sample {
        id,
        crawl_id,
        site_id,
        status: SampleStatus::parse(&status),
        pages_total,
        pages_done,
        created_at,
        finished_at,
        summary: summary.and_then(|s| serde_json::from_value(s).ok()),
        failure_reason,
    }
}

const SAMPLE_COLUMNS: &str = "id, crawl_id, site_id, status, pages_total, pages_done, created_at, \
                              finished_at, summary, failure_reason";

/// The sample of a crawl, if it has one.
pub async fn for_crawl(pool: &PgPool, crawl_id: Uuid) -> Result<Option<Sample>, sqlx::Error> {
    let row: Option<SampleRow> = sqlx::query_as(&format!(
        "SELECT {SAMPLE_COLUMNS} FROM render_samples WHERE crawl_id = $1"
    ))
    .bind(crawl_id)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(sample_from_row))
}

/// A sample by ID.
pub async fn get(pool: &PgPool, id: Uuid) -> Result<Option<Sample>, sqlx::Error> {
    let row: Option<SampleRow> = sqlx::query_as(&format!(
        "SELECT {SAMPLE_COLUMNS} FROM render_samples WHERE id = $1"
    ))
    .bind(id)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(sample_from_row))
}

/// A sample's pages, in order.
pub async fn pages(pool: &PgPool, sample_id: Uuid) -> Result<Vec<SamplePage>, sqlx::Error> {
    type Row = (
        i16,
        String,
        i64,
        String,
        i16,
        i32,
        Option<serde_json::Value>,
        Option<String>,
    );
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT n, url, url_hash, status, attempt, findings, result, error FROM render_pages \
         WHERE sample_id = $1 ORDER BY n",
    )
    .bind(sample_id)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(
            |(n, url, url_hash, status, attempt, findings, result, error)| SamplePage {
                n,
                url,
                url_hash,
                status: PageStatus::parse(&status),
                attempt,
                findings: findings_from_mask(findings),
                result,
                error,
            },
        )
        .collect())
}
