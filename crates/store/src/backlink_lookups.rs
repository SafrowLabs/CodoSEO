//! The public backlink checker's runs (`backlink_lookups`; migration 0046): a visitor names a
//! site and a few pages, a worker opens each page once, and the result page shows what it read.
//! Nothing is watched afterwards, and a run is deleted after [`KEEP_DAYS`] days.

use std::collections::BTreeMap;

use codoseo_core::backlink::BacklinkCheck;
use sqlx::types::Json;
use sqlx::{FromRow, PgPool};
use time::OffsetDateTime;
use uuid::Uuid;

/// The most pages one run reads.
pub const MAX_PAGES: usize = 20;
/// Runs a visitor may start in an hour, and in a day.
pub const PER_HOUR: i64 = 5;
pub const PER_DAY: i64 = 20;
/// Runs waiting or running past which new ones are turned away.
pub const MAX_OPEN: i64 = 50;
/// Days a run is kept.
pub const KEEP_DAYS: i32 = 7;

/// What [`start`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Started {
    Queued(Uuid),
    /// The visitor's hourly or daily runs are used up.
    Limited {
        retry_after_secs: i64,
    },
    /// Too many runs are waiting.
    Busy,
}

/// Queues a run. `ip_hashes`: the visitor's hash for today (stored) and yesterday (counted too);
/// empty when the address is unknown, and then no visitor limit applies.
pub async fn start(
    pool: &PgPool,
    site: &str,
    pages: &[String],
    ip_hashes: &[Vec<u8>],
) -> Result<Started, sqlx::Error> {
    let mut tx = pool.begin().await?;
    // One at a time, so submits sent together can't all pass the counts.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('codoseo.backlink_lookups'))")
        .execute(&mut *tx)
        .await?;
    if !ip_hashes.is_empty() {
        let (hour, day, hour_left, day_left): (i64, i64, Option<f64>, Option<f64>) =
            sqlx::query_as(
                "SELECT count(*) FILTER (WHERE created_at > now() - interval '1 hour'), \
                        count(*), \
                        EXTRACT(EPOCH FROM min(created_at) FILTER (WHERE created_at > now() - interval '1 hour') \
                                           + interval '1 hour' - now())::float8, \
                        EXTRACT(EPOCH FROM min(created_at) + interval '1 day' - now())::float8 \
                 FROM backlink_lookups \
                 WHERE requester_ip_hash = ANY($1) AND created_at > now() - interval '1 day'",
            )
            .bind(ip_hashes)
            .fetch_one(&mut *tx)
            .await?;
        let left = if day >= PER_DAY {
            Some(day_left)
        } else if hour >= PER_HOUR {
            Some(hour_left)
        } else {
            None
        };
        if let Some(secs) = left {
            return Ok(Started::Limited {
                retry_after_secs: secs.map_or(1, |s| s.ceil().max(1.0) as i64),
            });
        }
    }
    let open: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM backlink_lookups WHERE status IN ('queued', 'running')",
    )
    .fetch_one(&mut *tx)
    .await?;
    if open >= MAX_OPEN {
        return Ok(Started::Busy);
    }
    let id = sqlx::query_scalar(
        "INSERT INTO backlink_lookups (site, pages, requester_ip_hash) VALUES ($1, $2, $3) \
         RETURNING id",
    )
    .bind(site)
    .bind(&pages[..pages.len().min(MAX_PAGES)])
    .bind(ip_hashes.first())
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Started::Queued(id))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LookupStatus {
    Queued,
    Running,
    Done,
    Failed,
}

/// A run, as its page shows it.
#[derive(Debug, Clone)]
pub struct Lookup {
    pub id: Uuid,
    pub site: String,
    pub status: LookupStatus,
    pub created_at: OffsetDateTime,
    /// Each page in the order listed, with its check once it settled.
    pub pages: Vec<(String, Option<BacklinkCheck>)>,
}

#[derive(FromRow)]
struct Row {
    id: Uuid,
    site: String,
    status: String,
    created_at: OffsetDateTime,
    pages: Vec<String>,
    results: Json<BTreeMap<usize, BacklinkCheck>>,
}

pub async fn get(pool: &PgPool, id: Uuid) -> Result<Option<Lookup>, sqlx::Error> {
    let row: Option<Row> = sqlx::query_as(
        "SELECT id, site, status, created_at, pages, results FROM backlink_lookups WHERE id = $1",
    )
    .bind(id)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|r| {
        let mut results = r.results.0;
        Lookup {
            id: r.id,
            site: r.site,
            status: match r.status.as_str() {
                "queued" => LookupStatus::Queued,
                "running" => LookupStatus::Running,
                "done" => LookupStatus::Done,
                _ => LookupStatus::Failed,
            },
            created_at: r.created_at,
            pages: r
                .pages
                .into_iter()
                .enumerate()
                .map(|(i, p)| (p, results.remove(&i)))
                .collect(),
        }
    }))
}

/// A run as a worker claimed it.
#[derive(Debug, Clone, FromRow)]
pub struct ClaimedLookup {
    pub id: Uuid,
    pub site: String,
    pub pages: Vec<String>,
}

/// Claims the oldest waiting run.
pub async fn claim(pool: &PgPool, worker_id: &str) -> Result<Option<ClaimedLookup>, sqlx::Error> {
    sqlx::query_as(
        "UPDATE backlink_lookups SET status = 'running', worker_id = $1, started_at = now() \
         WHERE id = (SELECT id FROM backlink_lookups WHERE status = 'queued' \
                     ORDER BY created_at LIMIT 1 FOR UPDATE SKIP LOCKED) \
         RETURNING id, site, pages",
    )
    .bind(worker_id)
    .fetch_optional(pool)
    .await
}

/// Stores the check of page `i` while the run goes on.
pub async fn settle(
    pool: &PgPool,
    id: Uuid,
    worker_id: &str,
    i: usize,
    check: &BacklinkCheck,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE backlink_lookups SET results = results || jsonb_build_object($3::text, $4::jsonb) \
         WHERE id = $1 AND worker_id = $2 AND status = 'running'",
    )
    .bind(id)
    .bind(worker_id)
    .bind(i.to_string())
    .bind(Json(check))
    .execute(pool)
    .await?;
    Ok(())
}

/// Ends a run: `done`, or `failed` when it could not go on.
pub async fn finish(pool: &PgPool, id: Uuid, worker_id: &str, ok: bool) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE backlink_lookups SET status = $3, finished_at = now() \
         WHERE id = $1 AND worker_id = $2 AND status = 'running'",
    )
    .bind(id)
    .bind(worker_id)
    .bind(if ok { "done" } else { "failed" })
    .execute(pool)
    .await?;
    Ok(())
}

/// Hands a claimed run back untried (the worker is shutting down).
pub async fn release(pool: &PgPool, worker_id: &str) -> Result<u64, sqlx::Error> {
    let done = sqlx::query(
        "UPDATE backlink_lookups SET status = 'queued', worker_id = NULL, started_at = NULL, \
           results = '{}' \
         WHERE worker_id = $1 AND status = 'running'",
    )
    .bind(worker_id)
    .execute(pool)
    .await?;
    Ok(done.rows_affected())
}

/// Runs whose worker died: queued again once, failed the second time.
pub async fn requeue_stale(pool: &PgPool, after: std::time::Duration) -> Result<u64, sqlx::Error> {
    let done = sqlx::query(
        "UPDATE backlink_lookups SET \
           status = CASE WHEN attempt >= 1 THEN 'failed' ELSE 'queued' END, \
           attempt = attempt + 1, worker_id = NULL, \
           started_at = NULL, results = '{}' \
         WHERE status = 'running' AND started_at < now() - $1::interval",
    )
    .bind(format!("{} seconds", after.as_secs()))
    .execute(pool)
    .await?;
    Ok(done.rows_affected())
}

/// Deletes runs older than [`KEEP_DAYS`] days.
pub async fn delete_old(pool: &PgPool) -> Result<u64, sqlx::Error> {
    let done = sqlx::query(
        "DELETE FROM backlink_lookups WHERE created_at < now() - make_interval(days => $1)",
    )
    .bind(KEEP_DAYS)
    .execute(pool)
    .await?;
    Ok(done.rows_affected())
}
