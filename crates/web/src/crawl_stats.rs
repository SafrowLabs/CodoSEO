//! The crawl totals behind the landing page's "pages audited" counter, kept in memory and
//! refreshed by a background task ([`spawn_refresh`]) every [`REFRESH`], so a landing request
//! never waits on the database. Only a request that arrives before the first refresh has
//! finished reads the table itself, once.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use codoseo_store::stats::{self, CrawlTotals};
use sqlx::PgPool;
use tokio_util::sync::CancellationToken;

/// How often the background task reads the totals again.
pub const REFRESH: Duration = Duration::from_secs(60 * 60);

/// How soon it tries again after a failed read.
pub const RETRY: Duration = Duration::from_secs(60);

/// The longest a read may take before it counts as failed; the last totals stay in place.
pub const READ_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Default)]
pub struct StatsCache {
    last: Mutex<Option<CrawlTotals>>,
}

impl StatsCache {
    /// The totals from memory. Before the first refresh has stored any, this request reads them
    /// itself; `None` while the database can't be read (a counter is never worth an error page).
    pub async fn totals(&self, pool: &PgPool) -> Option<CrawlTotals> {
        match self.cached() {
            Some(totals) => Some(totals),
            None => self.refresh(pool).await,
        }
    }

    /// Reads the totals into memory. A failed or slow read keeps the last totals in place and
    /// returns `None`.
    pub async fn refresh(&self, pool: &PgPool) -> Option<CrawlTotals> {
        match tokio::time::timeout(READ_TIMEOUT, stats::totals(pool)).await {
            Ok(Ok(totals)) => {
                *self.lock() = Some(totals);
                Some(totals)
            }
            Ok(Err(e)) => {
                tracing::warn!(error = %e, "could not read the crawl totals");
                None
            }
            Err(_) => {
                tracing::warn!("reading the crawl totals timed out");
                None
            }
        }
    }

    /// The last totals read, however old, without touching the database.
    pub fn cached(&self) -> Option<CrawlTotals> {
        *self.lock()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<CrawlTotals>> {
        self.last.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Refreshes `cache` now, then every [`REFRESH`] ([`RETRY`] after a failed read), until
/// `shutdown` is cancelled.
pub fn spawn_refresh(
    cache: Arc<StatsCache>,
    pool: PgPool,
    shutdown: CancellationToken,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            let wait = match cache.refresh(&pool).await {
                Some(_) => REFRESH,
                None => RETRY,
            };
            tokio::select! {
                () = shutdown.cancelled() => break,
                () = tokio::time::sleep(wait) => {}
            }
        }
    })
}
