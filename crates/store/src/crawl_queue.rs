//! The crawl queue: `crawls` is both the work queue and the crawl history. Workers claim by
//! effective priority (one level per hour waited) with `SKIP LOCKED`; a partial unique index
//! on `crawls(domain) WHERE status = 'running'` keeps one active crawl per domain.

use codoseo_core::check::IssueBits;
use codoseo_core::crawl::{RobotsFile, SitemapSummary};
use codoseo_core::output::{LiveProbe, LiveRow, SiteFault, StopReason, robots_failure};
use codoseo_core::page::{
    A11yCounts, AiMeta, Indexability, JsonLdStatus, OgTags, PageFields, PageFlags, PageRecord,
};
use codoseo_core::snapshot::Snapshot;
use codoseo_core::structured::StructuredSummary;
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, PgPool, Row};
use time::OffsetDateTime;
use url::Url;
use uuid::Uuid;

/// Why a crawl was queued. Mirrors the `crawl_trigger` Postgres enum.
#[derive(Debug, Clone, Copy, PartialEq, Eq, sqlx::Type)]
#[sqlx(type_name = "crawl_trigger", rename_all = "snake_case")]
pub enum CrawlTrigger {
    Schedule,
    Manual,
    First,
    Quick,
}

/// A crawl row claimed by a worker, with the site fields the worker needs to build a
/// `CrawlConfig` and run the crawl.
#[derive(Debug, FromRow)]
pub struct ClaimedCrawl {
    pub id: Uuid,
    pub site_id: Uuid,
    pub domain: String,
    pub trigger: CrawlTrigger,
    pub priority: i16,
    pub source: Option<String>,
    pub attempt: i16,
    pub start_url: String,
    pub crawl_settings: serde_json::Value,
    /// Seconds the crawl sat in the queue (`started_at - queued_at`), for the wait metric.
    pub queue_wait_secs: f64,
}

impl ClaimedCrawl {
    /// Whether a failure now fails the crawl for good: [`CrawlQueue::finish_failed`] retries a
    /// first failure once, except for a no-signup audit, which is never retried.
    pub fn is_final_attempt(&self) -> bool {
        self.attempt > 0 || self.trigger == CrawlTrigger::Quick
    }
}

/// No-signup audits running at once, across all workers.
pub const MAX_CONCURRENT_QUICK: i64 = 8;

/// The stale sweep ([`CrawlQueue::requeue_stale`]) queues a crawl again after its worker died
/// under it, and fails it the third time in a row that a run died at the same point as the run
/// before it (see [`CrawlQueue::requeue_stale`]). A clean shutdown is not counted.
pub const MAX_STALE_STALLS: i16 = 3;

/// A run that died with at most this many pages died at the start: a stall whatever came before.
pub const STALL_START_PAGES: i32 = 20;

/// A run that died within this many pages (or a tenth of the previous run's pages, if more) of
/// where the previous killed run died, died at the same point.
pub const STALL_NEAR_PAGES: i32 = 50;

/// Whatever the progress, the stale sweep fails a crawl it has found without a worker this many
/// times: a crawl restarts from its first page each time, so this bounds what a crawl can cost.
pub const MAX_STALE_RUNS: i16 = 10;

/// Why a crawl failed after its worker died [`MAX_STALE_STALLS`] times at the same point.
pub const STALE_REASON: &str = "the crawler stopped unexpectedly 3 times at the same point in this crawl, so it was not tried again";

/// Why a crawl failed after its worker was lost [`MAX_STALE_RUNS`] times.
pub const STALE_RUNS_REASON: &str =
    "the crawler was interrupted 10 times while running this crawl, so it was not tried again";

#[derive(Clone)]
pub struct CrawlQueue {
    pool: PgPool,
}

impl CrawlQueue {
    pub fn new(pool: PgPool) -> CrawlQueue {
        CrawlQueue { pool }
    }

    /// The pool the queue writes through.
    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// Queues a new crawl for `site_id`. `domain` is denormalised from `sites.domain` onto the
    /// row so the one-running-per-domain index doesn't need a join.
    pub async fn enqueue(
        &self,
        site_id: Uuid,
        domain: &str,
        trigger: CrawlTrigger,
        priority: i16,
        source: Option<&str>,
        requester_ip_hash: Option<&[u8]>,
    ) -> Result<Uuid, sqlx::Error> {
        sqlx::query_scalar(
            "INSERT INTO crawls (site_id, domain, trigger, priority, source, requester_ip_hash) \
             VALUES ($1, $2, $3, $4, $5, $6) RETURNING id",
        )
        .bind(site_id)
        .bind(domain)
        .bind(trigger)
        .bind(priority)
        .bind(source)
        .bind(requester_ip_hash)
        .fetch_one(&self.pool)
        .await
    }

    /// Claims the next eligible queued crawl, aging its effective priority by one level per
    /// hour waited. A `NOT EXISTS` guard against another `running` row on the same domain keeps
    /// this from even attempting a row the partial unique index would reject; `FOR UPDATE SKIP
    /// LOCKED` is what makes concurrent claimers safe.
    ///
    /// A domain with a list check running (`crate::list_checks`) is skipped the same way, so a
    /// crawl and a list check of one site never run at once; the list check claim takes the
    /// same lock.
    ///
    /// At most [`MAX_CONCURRENT_QUICK`] no-signup audits run at once (spec section 8): while
    /// that many are running, queued quick crawls are skipped and the next crawl of any other
    /// kind is claimed instead. The count and the claim happen under one advisory lock, so two
    /// workers can't both see 7 running and start two more.
    pub async fn claim(&self, worker_id: &str) -> Result<Option<ClaimedCrawl>, sqlx::Error> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtext('codoseo.crawl_queue.claim'))")
            .execute(&mut *tx)
            .await?;
        let claimed = sqlx::query_as(
            "UPDATE crawls c \
             SET status = 'running', started_at = now(), heartbeat_at = now(), worker_id = $1 \
             FROM sites s \
             WHERE c.site_id = s.id \
               AND c.id = ( \
                 SELECT id FROM crawls \
                 WHERE status = 'queued' \
                   AND queued_at <= now() \
                   AND NOT EXISTS ( \
                     SELECT 1 FROM crawls c2 \
                     WHERE c2.domain = crawls.domain AND c2.status = 'running' \
                   ) \
                   AND NOT EXISTS ( \
                     SELECT 1 FROM list_checks l \
                     WHERE l.domain = crawls.domain AND l.status = 'running' \
                   ) \
                   AND (trigger <> 'quick' OR ( \
                     SELECT count(*) FROM crawls r WHERE r.trigger = 'quick' AND r.status = 'running' \
                   ) < $2) \
                 ORDER BY (priority - EXTRACT(EPOCH FROM (now() - queued_at)) / 3600.0), queued_at \
                 FOR UPDATE SKIP LOCKED \
                 LIMIT 1 \
               ) \
             RETURNING c.id, c.site_id, c.domain, c.trigger, c.priority, c.source, c.attempt, \
                       s.start_url, s.crawl_settings, \
                       EXTRACT(EPOCH FROM (now() - c.queued_at))::float8 AS queue_wait_secs",
        )
        .bind(worker_id)
        .bind(MAX_CONCURRENT_QUICK)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(claimed)
    }

    /// Records progress on a still-`running` crawl. A crawl that has already been requeued by
    /// `requeue_stale` (e.g. after a dead worker) silently ignores a late heartbeat from the
    /// old worker, since the `WHERE status = 'running'` guard then matches nothing.
    ///
    /// Takes a plain `Progress` or a `LiveProgress` with the newest pages; both are stored
    /// as the same flat JSON. False when the crawl is no longer running (requeued, or stopped
    /// by its owner), so the worker can drop it.
    ///
    /// Only `worker_id`, the worker running the crawl, can write: a worker that lost the crawl
    /// (handed back, or requeued and claimed by another) writes nothing.
    pub async fn heartbeat(
        &self,
        id: Uuid,
        worker_id: &str,
        progress: &impl Serialize,
    ) -> Result<bool, sqlx::Error> {
        let progress = serde_json::to_value(progress).expect("progress always serializes");
        let done = sqlx::query(
            "UPDATE crawls SET heartbeat_at = now(), progress = $2 \
             WHERE id = $1 AND status = 'running' AND worker_id = $3",
        )
        .bind(id)
        .bind(progress)
        .bind(worker_id)
        .execute(&self.pool)
        .await?;
        Ok(done.rows_affected() > 0)
    }

    /// Adds pages to a still-`running` crawl's live rows, from `worker_id`, the worker running
    /// it (any other writes nothing). A row already there (a late write overlapping a newer
    /// one) is kept.
    pub async fn add_live_rows(
        &self,
        id: Uuid,
        worker_id: &str,
        rows: &[LiveRow],
    ) -> Result<(), sqlx::Error> {
        if rows.is_empty() {
            return Ok(());
        }
        let rows = serde_json::to_value(rows).expect("live rows always serialize");
        sqlx::query(
            "INSERT INTO crawl_live_rows (crawl_id, n, row) \
             SELECT $1, (r->>'n')::int, r FROM jsonb_array_elements($2) r \
             WHERE EXISTS (SELECT 1 FROM crawls WHERE id = $1 AND status = 'running' \
                           AND worker_id = $3) \
             ON CONFLICT (crawl_id, n) DO NOTHING",
        )
        .bind(id)
        .bind(rows)
        .bind(worker_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Sets the AI bot fetches on a still-`running` crawl's live row for `url`, from
    /// `worker_id`, the worker running it (any other writes nothing).
    pub async fn set_live_probes(
        &self,
        id: Uuid,
        worker_id: &str,
        url: &str,
        probes: &[LiveProbe],
    ) -> Result<(), sqlx::Error> {
        let probes = serde_json::to_value(probes).expect("live probes always serialize");
        sqlx::query(
            "UPDATE crawl_live_rows l SET row = jsonb_set(l.row, '{probes}', $3) \
             FROM crawls c WHERE c.id = l.crawl_id AND c.status = 'running' AND c.worker_id = $4 \
               AND l.crawl_id = $1 AND l.row->>'url' = $2",
        )
        .bind(id)
        .bind(url)
        .bind(probes)
        .bind(worker_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Drops a crawl's live rows, so a crawl claimed again after a dead worker starts over.
    pub async fn clear_live_rows(&self, id: Uuid) -> Result<(), sqlx::Error> {
        sqlx::query("DELETE FROM crawl_live_rows WHERE crawl_id = $1")
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// A liveness heartbeat: like [`CrawlQueue::heartbeat`] but it keeps the stored progress, so
    /// a crawl stuck on one slow page, or past its pages in the probes, doesn't read as zero.
    /// False, like [`CrawlQueue::heartbeat`], when the crawl is no longer running under
    /// `worker_id`.
    pub async fn touch(&self, id: Uuid, worker_id: &str) -> Result<bool, sqlx::Error> {
        let done = sqlx::query(
            "UPDATE crawls SET heartbeat_at = now() \
             WHERE id = $1 AND status = 'running' AND worker_id = $2",
        )
        .bind(id)
        .bind(worker_id)
        .execute(&self.pool)
        .await?;
        Ok(done.rows_affected() > 0)
    }

    /// Moves `running` crawls whose heartbeat is older than `older_than` back to `queued` (the
    /// dead-worker path), and returns how many rows moved. A stale quick (no-signup) audit is
    /// failed instead: like `finish_failed`, it is never retried, so a crawl that hangs every
    /// time can't hold a quick slot, and a visitor's spinner, forever.
    ///
    /// A worker that shuts down cleanly hands its crawl back with [`CrawlQueue::release`], so
    /// this path is left with workers that were killed hard (out of memory, a host restart) or
    /// hung. To tell a crawl that kills its worker at the same point every time from one that
    /// was merely cut off somewhere, each requeue compares how far the run got with how far the
    /// previous killed run got (`stale_last_pages`). "How far" is `progress.pages_done`, the
    /// pages the run's own crawler had recorded at its last heartbeat (written every 2 seconds);
    /// the progress is cleared whenever the crawl goes back to the queue, so a run that never
    /// reported reads as 0. A run is a stall when it died at the start (at most
    /// [`STALL_START_PAGES`] pages) or within [`STALL_NEAR_PAGES`] pages or a tenth of the
    /// previous run's count of where the previous one died, whichever is more. Any other run
    /// resets `stale_stalls` to 0. Either way the run's count becomes `stale_last_pages`. The
    /// [`MAX_STALE_STALLS`]th stall in a row fails the crawl with [`STALE_REASON`], and the
    /// [`MAX_STALE_RUNS`]th requeue of any kind with [`STALE_RUNS_REASON`], which bounds what a
    /// crawl can cost whatever its counts. A clean hand-back ([`CrawlQueue::release`]) changes
    /// none of this: it says nothing about where a crawl dies.
    ///
    /// Either failure is an internal one, like running out of memory budget: no "couldn't reach
    /// your site" alert, and a manual crawl stays counted, as for any failed crawl.
    pub async fn requeue_stale(&self, older_than: std::time::Duration) -> Result<u64, sqlx::Error> {
        let age = time::Duration::try_from(older_than).unwrap_or(time::Duration::ZERO);
        let threshold = OffsetDateTime::now_utc() - age;
        let failed = sqlx::query(
            "UPDATE crawls SET status = 'failed', finished_at = now(), \
               failure_reason = 'the crawler stopped before the audit finished' \
             WHERE status = 'running' AND heartbeat_at < $1 AND trigger = 'quick'",
        )
        .bind(threshold)
        .execute(&self.pool)
        .await?;
        let moved: Vec<(Uuid, String, i32, i32)> = sqlx::query_as(
            "WITH s AS ( \
               SELECT id, COALESCE((progress->>'pages_done')::int, 0) AS pages, \
                      COALESCE((progress->>'pages_done')::int, 0) <= $6 \
                        OR abs(COALESCE((progress->>'pages_done')::int, 0) - stale_last_pages) \
                           <= GREATEST($7, stale_last_pages / 10) AS stalled, \
                      stale_stalls + 1 >= $2 AS stalls_out, stale_requeues + 1 >= $3 AS runs_out \
               FROM crawls WHERE status = 'running' AND heartbeat_at < $1 \
               FOR UPDATE SKIP LOCKED), \
             d AS (SELECT s.*, (s.stalled AND s.stalls_out) OR s.runs_out AS fail FROM s) \
             UPDATE crawls c SET \
               stale_requeues = c.stale_requeues + 1, \
               stale_stalls = CASE WHEN d.stalled THEN c.stale_stalls + 1 ELSE 0 END, \
               stale_last_pages = d.pages, \
               status = CASE WHEN d.fail THEN 'failed' ELSE 'queued' END::crawl_status, \
               finished_at = CASE WHEN d.fail THEN now() ELSE c.finished_at END, \
               failure_reason = CASE WHEN d.stalled AND d.stalls_out THEN $4 \
                                     WHEN d.runs_out THEN $5 ELSE c.failure_reason END, \
               worker_id = CASE WHEN d.fail THEN c.worker_id END, \
               heartbeat_at = CASE WHEN d.fail THEN c.heartbeat_at END, \
               progress = CASE WHEN d.fail THEN c.progress END \
             FROM d WHERE c.id = d.id \
             RETURNING c.id, c.status::text, d.pages, c.stale_stalls::int",
        )
        .bind(threshold)
        .bind(MAX_STALE_STALLS)
        .bind(MAX_STALE_RUNS)
        .bind(STALE_REASON)
        .bind(STALE_RUNS_REASON)
        .bind(STALL_START_PAGES)
        .bind(STALL_NEAR_PAGES)
        .fetch_all(&self.pool)
        .await?;
        for (id, status, pages, stalls) in &moved {
            if status == "failed" {
                tracing::warn!(crawl_id = %id, pages, "crawl failed: its worker kept being lost");
            } else {
                tracing::warn!(crawl_id = %id, pages, stalls, "crawl queued again after its worker was lost");
            }
        }
        Ok(failed.rows_affected() + moved.len() as u64)
    }

    /// Hands a crawl back to the queue from a worker that is shutting down cleanly (a deploy, a
    /// restart) and could not finish it in time: the same state the stale sweep would leave it
    /// in, at once instead of a minute later, and without counting against
    /// [`MAX_STALE_STALLS`] or [`MAX_STALE_RUNS`], so a crawl that sits through a run of deploys is never
    /// failed for it.
    /// Its `queued_at` is kept, so the aged priority puts it first. A no-signup audit is left as
    /// it is: the stale sweep fails it as before. Guarded by `status = 'running' AND worker_id =
    /// $2` like [`CrawlQueue::finish_failed`]: a crawl that meanwhile finished, failed or went to
    /// another worker is left alone. True when the crawl was handed back.
    pub async fn release(&self, id: Uuid, worker_id: &str) -> Result<bool, sqlx::Error> {
        let done = sqlx::query(
            "UPDATE crawls SET status = 'queued', worker_id = NULL, heartbeat_at = NULL, \
               progress = NULL \
             WHERE id = $1 AND status = 'running' AND worker_id = $2 AND trigger <> 'quick'",
        )
        .bind(id)
        .bind(worker_id)
        .execute(&self.pool)
        .await?;
        Ok(done.rows_affected() > 0)
    }

    /// First failure (`attempt = 0`): requeue once, gated 15 minutes out via `queued_at` (which
    /// `claim`'s `queued_at <= now()` filter already honours). Second failure: fail for good, and
    /// queue a "couldn't reach your site" alert (`send_alert {crawl_id, unreachable: true}`) when
    /// the site was at fault (`reason` is one of the crawler's unreachable / blocked stop
    /// messages); an internal failure of ours (database, memory budget, ...) says nothing to the
    /// user. Nor does a failing robots.txt (5xx, 429) once the owner has been told about it by
    /// the site's open, announced `robots_unavailable` incident: that alert is the more precise
    /// one. [`ClaimedCrawl::is_final_attempt`] says which attempt this is.
    /// A quick (no-signup) audit is never retried and never alerts: the visitor is watching it,
    /// and a retry 15 minutes later would leave them on a spinner. One transaction, so the
    /// alert exists exactly when the crawl ended `failed`, and there's no read-then-write race
    /// against a concurrent call.
    ///
    /// The retry is a fresh start: the stale sweep's counts for the crawl
    /// ([`CrawlQueue::requeue_stale`]) start over with it.
    ///
    /// Guarded by `status = 'running' AND worker_id = $3`: a worker that was requeued (by
    /// `requeue_stale`) and reclaimed by someone else before this call lands is a no-op here,
    /// the same way a late `heartbeat()` is — the row no longer belongs to the caller.
    pub async fn finish_failed(
        &self,
        id: Uuid,
        reason: &str,
        worker_id: &str,
    ) -> Result<(), sqlx::Error> {
        let mut tx = self.pool.begin().await?;
        let outcome: Option<(String, String)> = sqlx::query_as(
            "UPDATE crawls SET \
               status = CASE WHEN attempt = 0 AND trigger <> 'quick' THEN 'queued'::crawl_status ELSE 'failed'::crawl_status END, \
               attempt = CASE WHEN attempt = 0 AND trigger <> 'quick' THEN 1 ELSE attempt END, \
               queued_at = CASE WHEN attempt = 0 AND trigger <> 'quick' THEN now() + interval '15 minutes' ELSE queued_at END, \
               worker_id = CASE WHEN attempt = 0 AND trigger <> 'quick' THEN NULL ELSE worker_id END, \
               heartbeat_at = CASE WHEN attempt = 0 AND trigger <> 'quick' THEN NULL ELSE heartbeat_at END, \
               stale_requeues = CASE WHEN attempt = 0 AND trigger <> 'quick' THEN 0 ELSE stale_requeues END, \
               stale_stalls = CASE WHEN attempt = 0 AND trigger <> 'quick' THEN 0 ELSE stale_stalls END, \
               stale_last_pages = CASE WHEN attempt = 0 AND trigger <> 'quick' THEN 0 ELSE stale_last_pages END, \
               failure_reason = $2 \
             WHERE id = $1 AND status = 'running' AND worker_id = $3 \
             RETURNING status::text, trigger::text",
        )
        .bind(id)
        .bind(reason)
        .bind(worker_id)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some((status, trigger)) = outcome
            && status == "failed"
            && trigger != "quick"
            && SiteFault::from_failure_reason(reason).is_some()
        {
            // A quiet incident (the site's first AI access report) was never announced, so the
            // owner still gets this one.
            let robots_told = robots_failure(reason)
                && sqlx::query_scalar::<_, bool>(
                    "SELECT EXISTS (SELECT 1 FROM ai_incidents i JOIN crawls c ON c.site_id = i.site_id \
                     WHERE c.id = $1 AND i.kind = 'robots_unavailable' \
                       AND i.resolved_at IS NULL AND NOT i.quiet)",
                )
                .bind(id)
                .fetch_one(&mut *tx)
                .await?;
            if !robots_told {
                sqlx::query(
                    "INSERT INTO jobs (kind, payload) \
                     VALUES ('send_alert', jsonb_build_object('crawl_id', $1::uuid, 'unreachable', true))",
                )
                .bind(id)
                .execute(&mut *tx)
                .await?;
            }
        }
        tx.commit().await?;
        Ok(())
    }

    /// Rebuilds a `Snapshot` from the most recent `done` crawl of `site_id`, for the diff step
    /// of the next crawl. Best-effort: a few `PageRecord`/`SitemapSummary` fields aren't stored
    /// (see the field-level comments below) and come back as sensible defaults rather than the
    /// exact values from the original crawl.
    pub async fn previous_snapshot(&self, site_id: Uuid) -> Result<Option<Snapshot>, sqlx::Error> {
        let row = sqlx::query(
            "SELECT id, finished_at, summary FROM crawls \
             WHERE site_id = $1 AND status = 'done' AND trigger <> 'quick' \
             ORDER BY finished_at DESC, id DESC LIMIT 1",
        )
        .bind(site_id)
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else { return Ok(None) };
        let crawl_id: Uuid = row.get("id");
        let summary: Option<serde_json::Value> = row.get("summary");

        #[derive(Deserialize)]
        struct SummaryStop {
            stop_reason: StopReason,
        }
        let stop = summary
            .as_ref()
            .and_then(|v| serde_json::from_value::<SummaryStop>(v.clone()).ok())
            .map(|s| s.stop_reason)
            .unwrap_or(StopReason::Completed);

        let page_rows = sqlx::query(&format!(
            "SELECT id, crawl_id, site_id, url, url_hash, status, redirect_chain, response_ms, \
                    size_bytes, content_type, depth, in_sitemap, indexability::text AS indexability, \
                    title, meta_description, meta_robots, x_robots_tag, canonical, hreflang, h1, h2, \
                    word_count, content_hash, images_missing_alt, og, jsonld_status, mixed_content, \
                    inlinks, outlinks_internal, outlinks_external, {}, key_hash, redirect_target, ai_meta, \
                    page_flags, structured, rich_found, rich_eligible, content_simhash, a11y \
             FROM pages WHERE crawl_id = $1",
            crate::issues::columns(""),
        ))
        .bind(crawl_id)
        .fetch_all(&self.pool)
        .await?;
        let pages = page_rows.into_iter().map(page_record_from_row).collect();

        // origin: approximated from `sites.start_url` — the exact settled address from the
        // original crawl's preflight isn't persisted as its own column.
        let start_url: String = sqlx::query_scalar("SELECT start_url FROM sites WHERE id = $1")
            .bind(site_id)
            .fetch_one(&self.pool)
            .await?;
        let origin = Url::parse(&start_url).unwrap_or_else(|_| {
            Url::parse("https://invalid.example/").expect("fallback URL always parses")
        });

        let site_file = sqlx::query("SELECT * FROM site_files WHERE crawl_id = $1 LIMIT 1")
            .bind(crawl_id)
            .fetch_optional(&self.pool)
            .await?;
        let robots = site_file.as_ref().and_then(robots_file_from_row);
        let sitemap = site_file
            .as_ref()
            .map(sitemap_summary_from_row)
            .unwrap_or_default();

        Ok(Some(Snapshot {
            origin,
            stop,
            pages,
            robots,
            sitemap,
        }))
    }
}

fn page_record_from_row(row: sqlx::postgres::PgRow) -> PageRecord {
    let url_str: String = row.get("url");
    let url = Url::parse(&url_str).unwrap_or_else(|_| {
        Url::parse("https://invalid.example/").expect("fallback URL always parses")
    });
    let canonical: Option<String> = row.get("canonical");
    let canonical = canonical.and_then(|c| Url::parse(&c).ok());

    let redirect_chain: serde_json::Value = row.get("redirect_chain");
    let redirect_chain: Vec<(u16, Url)> =
        serde_json::from_value(redirect_chain).unwrap_or_default();
    // Rows written before migration 0003 have no stored target; the last hop is the closest
    // approximation available for them.
    let stored_target: Option<String> = row.get("redirect_target");
    let redirect_target = stored_target
        .and_then(|t| Url::parse(&t).ok())
        .or_else(|| redirect_chain.last().map(|(_, url)| url.clone()));

    let hreflang: serde_json::Value = row.get("hreflang");
    let hreflang: Vec<(String, Url)> = serde_json::from_value(hreflang).unwrap_or_default();
    let h1: serde_json::Value = row.get("h1");
    let h1: Vec<String> = serde_json::from_value(h1).unwrap_or_default();
    let h2: serde_json::Value = row.get("h2");
    let h2: Vec<String> = serde_json::from_value(h2).unwrap_or_default();
    let og: Option<serde_json::Value> = row.get("og");
    let og: OgTags = og
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default();
    let ai_meta: Option<serde_json::Value> = row.get("ai_meta");
    let ai: AiMeta = ai_meta
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default();
    let a11y: Option<serde_json::Value> = row.get("a11y");
    // Nothing found on rows stored before the column, and on pages with no problem.
    let a11y: A11yCounts = a11y
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default();
    let jsonld_status: Option<String> = row.get("jsonld_status");
    let jsonld: JsonLdStatus = jsonld_status
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();

    let status: i16 = row.get("status");
    let issues: IssueBits = crate::issues::IssueWords::from_row(&row)
        .expect("the query selects every issue column")
        .into();
    let key_hash: Option<i64> = row.get("key_hash");
    let url_hash: i64 = row.get("url_hash");
    let content_hash: Option<i64> = row.get("content_hash");
    let content_simhash: Option<i64> = row.get("content_simhash");
    let indexability: String = row.get("indexability");
    let indexability = indexability_from_text(&indexability);

    PageRecord {
        url,
        url_hash: crate::hash::from_db(url_hash),
        status: status as u16,
        redirect_chain,
        response_ms: row.get::<Option<i32>, _>("response_ms").unwrap_or(0) as u32,
        size_bytes: row.get::<Option<i64>, _>("size_bytes").unwrap_or(0) as u64,
        content_type: row.get("content_type"),
        depth: row.get::<Option<i32>, _>("depth").map(|d| d as u16),
        in_sitemap: row.get("in_sitemap"),
        indexability,
        fields: PageFields {
            title: row.get("title"),
            title_count: 0,
            meta_description: row.get("meta_description"),
            meta_robots: row.get("meta_robots"),
            x_robots_tag: row.get("x_robots_tag"),
            canonical,
            hreflang,
            h1,
            h2,
            word_count: row.get::<Option<i32>, _>("word_count").unwrap_or(0) as u32,
            content_hash: content_hash.map(crate::hash::from_db).unwrap_or(0),
            content_simhash: content_simhash.map(crate::hash::from_db),
            images_missing_alt: row.get::<Option<i32>, _>("images_missing_alt").unwrap_or(0) as u32,
            og,
            jsonld,
            mixed_content: row.get::<Option<i32>, _>("mixed_content").unwrap_or(0) as u32,
            ai,
            // Raw-HTML signals are never stored.
            raw: Default::default(),
            // 0, nothing found, on rows stored before the column.
            flags: PageFlags::from_bits(row.get::<i32, _>("page_flags") as u32),
            // 0, nothing found, on rows stored before the columns.
            structured: StructuredSummary::from_packed(
                row.get("structured"),
                row.get("rich_found"),
                row.get("rich_eligible"),
            ),
            // Pagination links are only read during the crawl; never stored.
            pagination: None,
            a11y,
        },
        inlinks: row.get::<i32, _>("inlinks") as u32,
        outlinks_internal: row.get::<i32, _>("outlinks_internal") as u32,
        outlinks_external: row.get::<i32, _>("outlinks_external") as u32,
        issues,
        key_hash: key_hash.map(crate::hash::from_db).unwrap_or(0),
        redirect_target,
        outlinks_nofollow: 0,
        error: None,
    }
}

/// `pages.indexability` is a closed Postgres enum written by `codoseo-checks`, so every value
/// the database can hold is listed here; the fallback only matters if a future migration adds
/// a variant this build doesn't know about yet.
pub(crate) fn indexability_from_text(text: &str) -> Indexability {
    match text {
        "indexable" => Indexability::Indexable,
        "noindex" => Indexability::Noindex,
        "canonicalised" => Indexability::Canonicalised,
        "redirected" => Indexability::Redirected,
        "client_error" => Indexability::ClientError,
        "blocked_by_robots" => Indexability::BlockedByRobots,
        _ => Indexability::ServerError,
    }
}

fn robots_file_from_row(row: &sqlx::postgres::PgRow) -> Option<RobotsFile> {
    let status: Option<i16> = row.get("robots_status");
    let body: Option<String> = row.get("robots_body");
    let hash: Option<i64> = row.get("robots_hash");
    match (status, body, hash) {
        (Some(status), Some(body), Some(hash)) => Some(RobotsFile {
            status: status as u16,
            body,
            hash: crate::hash::from_db(hash),
        }),
        _ => None,
    }
}

fn sitemap_summary_from_row(row: &sqlx::postgres::PgRow) -> SitemapSummary {
    let url_count: Option<i32> = row.get("sitemap_url_count");
    let hash: Option<i64> = row.get("sitemap_hash");
    SitemapSummary {
        files: Vec::new(),
        url_count: url_count.unwrap_or(0) as u32,
        hash: hash.map(crate::hash::from_db).unwrap_or(0),
        truncated: false,
        failed_files: 0,
        complete: true,
    }
}
