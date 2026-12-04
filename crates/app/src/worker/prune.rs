//! The prune task beside the crawl loop: deletes the per-page rows of crawls past each site's
//! latest two, which `finalize` queues ([`codoseo_store::prune`]), in small batches with a short
//! pause between them so the deletes never crowd out the crawls' own writes.

use std::time::Duration;

use codoseo_store::prune::{self, Pruned};
use sqlx::PgPool;
use tokio_util::sync::CancellationToken;

/// How often an idle prune task looks for queued crawls.
pub const PRUNE_PERIOD: Duration = Duration::from_secs(30);
/// The pause between two batches: each batch holds one of the pool's connections (5, shared
/// with the web app in `all` mode) for well under a second, and then lets go for this long.
/// A 10,000-page crawl (up to about 55 batches with its inlinks, broken targets and structured
/// items at their caps) goes in about a minute at worst, after up to [`PRUNE_PERIOD`].
const PRUNE_PAUSE: Duration = Duration::from_millis(500);

/// Runs until `shutdown` fires: every [`PRUNE_PERIOD`], deletes batches of
/// [`prune::BATCH`] rows until nothing is queued. Stopping mid-way loses nothing: each batch is
/// its own transaction and the next run carries on.
pub async fn prune_loop(pool: PgPool, shutdown: CancellationToken) {
    loop {
        drain(&pool, &shutdown).await;
        tokio::select! {
            _ = tokio::time::sleep(PRUNE_PERIOD) => {}
            _ = shutdown.cancelled() => break,
        }
    }
}

/// Prunes until nothing is queued, another process is pruning, or `shutdown` fires.
async fn drain(pool: &PgPool, shutdown: &CancellationToken) {
    while !shutdown.is_cancelled() {
        match prune::prune_once(pool, prune::BATCH).await {
            Ok(Pruned::Finished { crawl_id }) => {
                tracing::info!(%crawl_id, "pruned an older crawl's per-page rows");
            }
            Ok(step) if step.more() => {}
            Ok(_) => return,
            Err(e) => {
                // The crawl it was on goes to the back, so the others still get their turn.
                let deferred = prune::defer_head(pool).await.ok().flatten();
                tracing::warn!(error = %e, crawl_id = ?deferred, "prune: a batch failed; trying again later");
                return;
            }
        }
        tokio::select! {
            _ = tokio::time::sleep(PRUNE_PAUSE) => {}
            _ = shutdown.cancelled() => return,
        }
    }
}
