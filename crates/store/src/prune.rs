//! Deleting the per-page rows of crawls past a site's latest two `done` crawls (spec section 6),
//! after `finalize` rather than inside it.
//!
//! `finalize` queues each older crawl that still has rows ([`queue_in`], one row in
//! `crawl_detail_prunes`), in its own transaction, so the queue entry exists exactly when the newer
//! crawl is `done`. The worker's prune task then calls [`prune_once`] until there is nothing
//! left: each call deletes at most [`BATCH`] rows of one table in a short transaction of its
//! own, and the queue entry goes once every table is empty for the crawl. Stopping at any point
//! (a deploy, a crash) loses nothing: the entry stays and the next call carries on where the
//! last one stopped, and a call that finds nothing to delete changes nothing.
//!
//! What goes is what `finalize` used to delete itself: `pages`, `inlinks`, `broken_targets`,
//! `structured_items`, `site_files` and `crawl_graphs`, and the rendered sample's pages
//! (`render_pages`; the sample's summary stays with the crawl history, as before). List checks
//! are not tied to crawls and are pruned when one starts (`crate::list_checks`).
//!
//! Each batch checks again that its crawl is `done` and has two newer `done` crawls on its site,
//! so the latest two crawls, and a crawl still being finalized (not `done` until its commit), are
//! never touched, whatever the queue says.

use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

/// Most rows one [`prune_once`] call deletes.
pub const BATCH: i64 = 5_000;

/// One batch of each table, in the order they are emptied. `$1` is the crawl, `$2` the batch.
/// Tables without a key of their own go by `ctid`, read and deleted in one statement.
const DELETES: [(&str, &str); 7] = [
    (
        "pages",
        "DELETE FROM pages WHERE id IN (SELECT id FROM pages WHERE crawl_id = $1 LIMIT $2)",
    ),
    (
        "inlinks",
        "DELETE FROM inlinks WHERE id IN (SELECT id FROM inlinks WHERE crawl_id = $1 LIMIT $2)",
    ),
    (
        "broken_targets",
        "DELETE FROM broken_targets WHERE ctid = ANY(ARRAY( \
           SELECT ctid FROM broken_targets WHERE crawl_id = $1 LIMIT $2))",
    ),
    (
        "structured_items",
        "DELETE FROM structured_items WHERE ctid = ANY(ARRAY( \
           SELECT ctid FROM structured_items WHERE crawl_id = $1 LIMIT $2))",
    ),
    (
        "site_files",
        "DELETE FROM site_files WHERE id IN ( \
           SELECT f.id FROM site_files f JOIN crawls c ON c.id = f.crawl_id \
           WHERE f.crawl_id = $1 AND f.site_id = c.site_id LIMIT $2)",
    ),
    // One row (one gzipped body) per crawl.
    (
        "crawl_graphs",
        "DELETE FROM crawl_graphs WHERE crawl_id = $1 AND $2 > 0",
    ),
    (
        "render_pages",
        "DELETE FROM render_pages WHERE (sample_id, n) IN ( \
           SELECT p.sample_id, p.n FROM render_pages p \
           JOIN render_samples r ON r.id = p.sample_id \
           WHERE r.crawl_id = $1 LIMIT $2)",
    ),
];

/// What one [`prune_once`] call did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pruned {
    /// Nothing is queued.
    Idle,
    /// Another process is pruning right now; try again later.
    Busy,
    /// Deleted `rows` rows of `table` for `crawl_id`; there may be more.
    Batch {
        crawl_id: Uuid,
        table: &'static str,
        rows: u64,
    },
    /// Every row of `crawl_id` is gone, and so is its queue entry.
    Finished { crawl_id: Uuid },
    /// The queued crawl is not one to prune (it is among its site's latest two `done` crawls,
    /// or not `done`): its queue entry was dropped and nothing deleted.
    Skipped { crawl_id: Uuid },
}

impl Pruned {
    /// Whether another call may find more to do straight away.
    pub fn more(&self) -> bool {
        !matches!(self, Pruned::Idle | Pruned::Busy)
    }
}

/// Queues, in `finalize`'s transaction, every `done` crawl of the site past its latest two
/// (ordered as `finalize` always has: `finished_at DESC, id DESC`) that still has any per-page
/// row. A crawl already queued stays queued.
pub(crate) async fn queue_in(
    tx: &mut Transaction<'_, Postgres>,
    site_id: Uuid,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO crawl_detail_prunes (crawl_id, site_id) \
         SELECT c.id, $1 FROM ( \
           SELECT id FROM crawls WHERE site_id = $1 AND status = 'done' \
           ORDER BY finished_at DESC, id DESC OFFSET 2) c \
         WHERE EXISTS (SELECT 1 FROM pages WHERE crawl_id = c.id) \
            OR EXISTS (SELECT 1 FROM inlinks WHERE crawl_id = c.id) \
            OR EXISTS (SELECT 1 FROM broken_targets WHERE crawl_id = c.id) \
            OR EXISTS (SELECT 1 FROM structured_items WHERE crawl_id = c.id) \
            OR EXISTS (SELECT 1 FROM site_files WHERE site_id = $1 AND crawl_id = c.id) \
            OR EXISTS (SELECT 1 FROM crawl_graphs WHERE crawl_id = c.id) \
            OR EXISTS (SELECT 1 FROM render_pages p JOIN render_samples r ON r.id = p.sample_id \
                       WHERE r.crawl_id = c.id) \
         ON CONFLICT (crawl_id) DO NOTHING",
    )
    .bind(site_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Deletes one batch of at most `batch` rows for the oldest queued crawl, in one short
/// transaction; see the module docs. Serialised across processes by an advisory lock: a second
/// caller gets [`Pruned::Busy`] instead of waiting.
pub async fn prune_once(pool: &PgPool, batch: i64) -> Result<Pruned, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let locked: bool =
        sqlx::query_scalar("SELECT pg_try_advisory_xact_lock(hashtext('codoseo.prune'))")
            .fetch_one(&mut *tx)
            .await?;
    if !locked {
        return Ok(Pruned::Busy);
    }
    let next: Option<Uuid> = sqlx::query_scalar(
        "SELECT crawl_id FROM crawl_detail_prunes ORDER BY queued_at, crawl_id LIMIT 1",
    )
    .fetch_optional(&mut *tx)
    .await?;
    let Some(crawl_id) = next else {
        return Ok(Pruned::Idle);
    };
    // Still past its site's latest two `done` crawls (it can't come back among them: a newer
    // crawl only ever adds itself on top).
    let prunable: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM crawls c WHERE c.id = $1 AND c.status = 'done' AND ( \
           SELECT count(*) FROM crawls n WHERE n.site_id = c.site_id AND n.status = 'done' \
             AND (n.finished_at, n.id) > (c.finished_at, c.id)) >= 2)",
    )
    .bind(crawl_id)
    .fetch_one(&mut *tx)
    .await?;
    if !prunable {
        tracing::warn!(%crawl_id, "a crawl queued for pruning is among its site's latest two; left as it is");
        drop_entry(&mut tx, crawl_id).await?;
        tx.commit().await?;
        return Ok(Pruned::Skipped { crawl_id });
    }
    for (table, sql) in DELETES {
        let rows = sqlx::query(sql)
            .bind(crawl_id)
            .bind(batch)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        if rows > 0 {
            tx.commit().await?;
            return Ok(Pruned::Batch {
                crawl_id,
                table,
                rows,
            });
        }
    }
    drop_entry(&mut tx, crawl_id).await?;
    tx.commit().await?;
    Ok(Pruned::Finished { crawl_id })
}

async fn drop_entry(tx: &mut Transaction<'_, Postgres>, crawl_id: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM crawl_detail_prunes WHERE crawl_id = $1")
        .bind(crawl_id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Moves the oldest queued crawl to the back of the queue, after a batch failed, so one crawl
/// that keeps failing can't hold up every other site's prune. Returns the crawl moved, if any.
pub async fn defer_head(pool: &PgPool) -> Result<Option<Uuid>, sqlx::Error> {
    sqlx::query_scalar(
        "UPDATE crawl_detail_prunes SET queued_at = now() WHERE crawl_id = ( \
           SELECT crawl_id FROM crawl_detail_prunes ORDER BY queued_at, crawl_id LIMIT 1) \
         RETURNING crawl_id",
    )
    .fetch_optional(pool)
    .await
}

/// [`prune_once`] until nothing is queued: for tests and tools; the worker paces its calls.
pub async fn prune_all(pool: &PgPool, batch: i64) -> Result<Vec<Pruned>, sqlx::Error> {
    let mut done = Vec::new();
    loop {
        let step = prune_once(pool, batch).await?;
        if !step.more() {
            return Ok(done);
        }
        done.push(step);
    }
}

/// A clause for queries that read per-page rows across a site's crawls rather than of one crawl:
/// true for a page row (aliased `p`) whose crawl is queued for pruning, so such a query sees the
/// latest two crawls only, as it did when `finalize` deleted the rest at once.
pub(crate) const QUEUED_FOR_PRUNING: &str =
    "EXISTS (SELECT 1 FROM crawl_detail_prunes d WHERE d.crawl_id = p.crawl_id)";
