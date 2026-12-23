//! Backlinks in the worker: opening the pages that owners listed ([`watch_loop`]) and the pages a
//! visitor gave the public checker ([`lookup_loop`]), both with
//! [`codoseo_crawler::backlinks::check_backlinks`].
//!
//! Apart from the crawl loop: a batch takes seconds to minutes and never waits for, or holds up, a
//! crawl. The lookups have loops of their own too, since a visitor is waiting; they run in the
//! cloud only (the public checker exists nowhere else).

use std::time::Duration;

use codoseo_core::backlink::BacklinkCheck;
use codoseo_core::crawl::AddressPolicy;
use codoseo_crawler::backlinks::{BacklinkConfig, check_backlinks};
use codoseo_store::{backlink_lookups as lookups, backlinks as store};
use sqlx::PgPool;
use tokio_util::sync::CancellationToken;
use url::Url;

/// The longest one batch of watched links may take.
pub const BATCH_TIME: Duration = Duration::from_secs(300);
/// The longest a public lookup may take.
pub const LOOKUP_TIME: Duration = Duration::from_secs(75);
/// Public lookups run at once by a worker.
const LOOKUPS_AT_ONCE: usize = 2;
/// How long a loop waits when nothing is due.
const IDLE_WATCH: Duration = Duration::from_secs(10);
const IDLE_LOOKUP: Duration = Duration::from_secs(2);
/// Work claimed this long ago has lost its worker.
pub const STALE_AFTER: Duration = Duration::from_secs(900);
const SWEEP_EVERY: Duration = Duration::from_secs(60);

/// Checks one batch of due links. `Ok(false)` when none was due.
pub async fn watch_once(
    pool: &PgPool,
    worker_id: &str,
    cfg: &BacklinkConfig,
    shutdown: &CancellationToken,
) -> Result<bool, sqlx::Error> {
    let Some(batch) = store::claim(pool, worker_id).await? else {
        return Ok(false);
    };
    if batch.links.is_empty() {
        return Ok(true);
    }
    let checks = tokio::select! {
        c = check_batch(cfg, &batch) => c,
        () = shutdown.cancelled() => {
            store::release(pool, worker_id, time::Duration::ZERO).await?;
            return Ok(true);
        }
    };
    let changes = match store::finish(pool, worker_id, &batch, &checks).await {
        Ok(n) => n,
        Err(e) => {
            // Not at once again: whatever failed would fail in a loop.
            let _ = store::release(pool, worker_id, store::TRY_AGAIN).await;
            return Err(e);
        }
    };
    tracing::info!(site_id = %batch.site_id, links = batch.links.len(), changes, "backlinks checked");
    Ok(true)
}

/// One check per link of the batch, in order. A stored address that no longer parses, or a client
/// that can't be built, is a check that could not tell.
async fn check_batch(cfg: &BacklinkConfig, batch: &store::Batch) -> Vec<BacklinkCheck> {
    let urls: Vec<&str> = batch.links.iter().map(|l| l.url.as_str()).collect();
    check(cfg, &batch.start_url, &urls, &|_, _| {}).await
}

async fn check(
    cfg: &BacklinkConfig,
    site: &str,
    urls: &[&str],
    on_result: &(dyn Fn(usize, &BacklinkCheck) + Send + Sync),
) -> Vec<BacklinkCheck> {
    let mut out = vec![BacklinkCheck::unknown("The page could not be checked"); urls.len()];
    let Ok(site) = Url::parse(site) else {
        return out;
    };
    let (places, pages): (Vec<usize>, Vec<Url>) = urls
        .iter()
        .enumerate()
        .filter_map(|(i, u)| Some((i, Url::parse(u).ok()?)))
        .unzip();
    let hear = |i: usize, c: &BacklinkCheck| on_result(places[i], c);
    match check_backlinks(cfg, &site, &pages, &hear).await {
        Ok(checks) => {
            for (i, c) in places.iter().zip(checks) {
                out[*i] = c;
            }
        }
        Err(e) => tracing::error!(error = %e, "backlinks: could not start a check"),
    }
    out
}

/// Runs one public lookup. `Ok(false)` when none was waiting.
pub async fn lookup_once(
    pool: &PgPool,
    worker_id: &str,
    cfg: &BacklinkConfig,
    shutdown: &CancellationToken,
) -> Result<bool, sqlx::Error> {
    let Some(run) = lookups::claim(pool, worker_id).await? else {
        return Ok(false);
    };
    let urls: Vec<&str> = run.pages.iter().map(String::as_str).collect();
    // Each page is stored as it settles, so the visitor sees the list fill in.
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<(usize, BacklinkCheck)>();
    let hear = move |i: usize, c: &BacklinkCheck| {
        let _ = tx.send((i, c.clone()));
    };
    let work = async {
        let checks = check(cfg, &run.site, &urls, &hear).await;
        drop(hear);
        checks
    };
    let write = async {
        while let Some((i, c)) = rx.recv().await {
            if let Err(e) = lookups::settle(pool, run.id, worker_id, i, &c).await {
                tracing::warn!(error = %e, "could not store a backlink lookup's page");
            }
        }
    };
    let checks = tokio::select! {
        (checks, ()) = async { tokio::join!(work, write) } => checks,
        () = shutdown.cancelled() => {
            lookups::release(pool, worker_id).await?;
            return Ok(true);
        }
    };
    lookups::finish(pool, run.id, worker_id, true).await?;
    tracing::info!(lookup = %run.id, pages = checks.len(), "backlink lookup done");
    Ok(true)
}

/// Which work a loop does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Work {
    Watch,
    Lookup,
}

async fn work_loop(
    work: Work,
    pool: PgPool,
    worker_id: String,
    policy: AddressPolicy,
    shutdown: CancellationToken,
) {
    let (cfg, idle) = match work {
        Work::Watch => (BacklinkConfig::new(policy, BATCH_TIME), IDLE_WATCH),
        Work::Lookup => (BacklinkConfig::new(policy, LOOKUP_TIME), IDLE_LOOKUP),
    };
    let mut backoff = Duration::from_secs(1);
    while !shutdown.is_cancelled() {
        let did = match work {
            Work::Watch => watch_once(&pool, &worker_id, &cfg, &shutdown).await,
            Work::Lookup => lookup_once(&pool, &worker_id, &cfg, &shutdown).await,
        };
        let wait = match did {
            Ok(true) => {
                backoff = Duration::from_secs(1);
                continue;
            }
            Ok(false) => idle,
            Err(e) => {
                tracing::error!(error = %e, "backlinks: database error, backing off");
                backoff = (backoff * 2).min(Duration::from_secs(60));
                backoff
            }
        };
        tokio::select! {
            () = tokio::time::sleep(wait) => {}
            () = shutdown.cancelled() => return,
        }
    }
}

/// Frees work whose worker died.
async fn sweep(pool: PgPool, shutdown: CancellationToken) {
    loop {
        tokio::select! {
            () = tokio::time::sleep(SWEEP_EVERY) => {}
            () = shutdown.cancelled() => return,
        }
        if let Err(e) = store::free_stale(&pool, STALE_AFTER).await {
            tracing::error!(error = %e, "backlinks: stale sweep failed");
        }
        if let Err(e) = lookups::requeue_stale(&pool, STALE_AFTER).await {
            tracing::error!(error = %e, "backlink lookups: stale sweep failed");
        }
    }
}

/// Starts the loops. The public lookups run where addresses must be public: in the cloud.
pub fn spawn(
    pool: &PgPool,
    worker_id: &str,
    policy: AddressPolicy,
    shutdown: &CancellationToken,
) -> Vec<tokio::task::JoinHandle<()>> {
    let start = |work: Work, name: String| {
        tokio::spawn(work_loop(
            work,
            pool.clone(),
            name,
            policy,
            shutdown.clone(),
        ))
    };
    let mut tasks = vec![
        start(Work::Watch, format!("{worker_id}-links")),
        tokio::spawn(sweep(pool.clone(), shutdown.clone())),
    ];
    if policy == AddressPolicy::Public {
        for n in 1..=LOOKUPS_AT_ONCE {
            tasks.push(start(Work::Lookup, format!("{worker_id}-lookup{n}")));
        }
    }
    tasks
}
