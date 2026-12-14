//! List checks in the worker: claim one ([`codoseo_store::list_checks::claim`]), fetch its URLs
//! under the site's rules ([`codoseo_crawler::list::check_list`]) and store the results.
//!
//! A list check is not a crawl, and nothing here touches what a crawl writes: no `crawls` or
//! `pages` row, no change detection, no AI access report or incident, no bot probes, no alert or
//! digest job, no scheduled-crawl bookkeeping. It obeys what a crawl of the site obeys: the
//! site's crawl settings for pace and subdomains (not its paths to skip and keep to, which an
//! explicit list overrides), its access settings (checked the same way before use), the plan's
//! time cap and the address policy.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use codoseo_core::crawl::{AddressPolicy, CrawlConfig, CrawlLimits};
use codoseo_core::list_check::ListResult;
use codoseo_crawler::list::{ListHooks, RobotsMode, check_list};
use codoseo_crawler::scope::SiteScope;
use codoseo_store::list_checks::{self, Beat, ClaimedList, ListProgress};
use sqlx::PgPool;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tracing::Instrument;
use url::Url;

use crate::worker::run::{WorkerError, WorkerSettings, limits_for, resolve_plan, site_settings};

/// How often a running list check writes its progress (and proves it is alive).
const HEARTBEAT: Duration = Duration::from_secs(2);
/// The note on a URL the site's settings no longer let the check fetch.
const OUT_OF_SCOPE: &str =
    "No longer on this site's hosts (its subdomain setting changed), so not checked";

/// Claims the next list check, if any, and runs it to the end in this task. `Ok(true)` when one
/// was claimed and handled (done or failed), `Ok(false)` when none was waiting.
pub async fn list_check_loop_once(
    pool: &PgPool,
    worker_id: &str,
    policy: AddressPolicy,
    settings: &WorkerSettings,
) -> Result<bool, WorkerError> {
    let Some((id, handle)) = claim_and_spawn(pool, worker_id, policy, settings).await? else {
        return Ok(false);
    };
    handle_outcome(pool, id, worker_id, handle.await).await;
    Ok(true)
}

/// Claims the next list check and spawns a task that runs it, so a panic stays in that task.
pub(crate) async fn claim_and_spawn(
    pool: &PgPool,
    worker_id: &str,
    policy: AddressPolicy,
    settings: &WorkerSettings,
) -> Result<Option<(uuid::Uuid, JoinHandle<Result<(), String>>)>, WorkerError> {
    let Some(claimed) = list_checks::claim(pool, worker_id).await? else {
        return Ok(None);
    };
    let id = claimed.id;
    let span = tracing::info_span!(
        "list_check",
        list_check_id = %id,
        site_id = %claimed.site_id,
        domain = %claimed.domain,
    );
    let pool = pool.clone();
    let worker_id = worker_id.to_owned();
    let settings = settings.clone();
    let handle = tokio::spawn(
        async move { run_list_check(&pool, &worker_id, policy, &settings, claimed).await }
            .instrument(span),
    );
    Ok(Some((id, handle)))
}

/// Fails a list check whose task returned an error or panicked.
pub(crate) async fn handle_outcome(
    pool: &PgPool,
    id: uuid::Uuid,
    worker_id: &str,
    result: Result<Result<(), String>, tokio::task::JoinError>,
) {
    let reason = match result {
        Ok(Ok(())) => return,
        Ok(Err(reason)) => reason,
        Err(_) => "internal error".to_owned(),
    };
    tracing::warn!(list_check_id = %id, %reason, "list check failed");
    if let Err(e) = list_checks::fail(pool, id, worker_id, &reason).await {
        tracing::error!(error = %e, "could not record the list check's failure");
    }
}

async fn run_list_check(
    pool: &PgPool,
    worker_id: &str,
    policy: AddressPolicy,
    settings: &WorkerSettings,
    claimed: ClaimedList,
) -> Result<(), String> {
    let start_url = Url::parse(&claimed.start_url).map_err(|e| format!("bad start URL: {e}"))?;
    let plan = resolve_plan(pool, claimed.site_id).await?;
    let limits = limits_for(plan, &claimed.crawl_settings);
    let crawl_settings = site_settings(&claimed.crawl_settings);
    let max_duration = limits
        .max_duration
        .unwrap_or(CrawlLimits::default().max_duration);

    // What was in scope when the list was taken may not be now (the subdomain setting changed):
    // such URLs are not fetched.
    let scope = SiteScope::new(&start_url).with_subdomains(crawl_settings.subdomains);
    let mut to_fetch: Vec<Url> = Vec::new();
    // `None` where a URL is fetched, else its result already.
    let mut slots: Vec<Option<ListResult>> = Vec::with_capacity(claimed.urls.len());
    for raw in &claimed.urls {
        match Url::parse(raw) {
            Ok(url) if scope.is_internal(&url) => {
                to_fetch.push(url);
                slots.push(None);
            }
            _ => slots.push(Some(ListResult::not_checked(raw, OUT_OF_SCOPE))),
        }
    }

    let mut cfg = CrawlConfig {
        start_url,
        limits: CrawlLimits {
            max_pages: u32::try_from(to_fetch.len()).unwrap_or(u32::MAX),
            max_duration,
            ..CrawlLimits::default()
        },
        // A site its account hasn't verified starts from the gentle pace; the settings may slow
        // the check down, never speed it up.
        politeness: crawl_settings
            .politeness(crate::worker::run::base_pace(pool, claimed.site_id, policy, false).await),
        address_policy: policy,
        user_agent: codoseo_crawler::fetch::process_user_agent().to_owned(),
        site_signals: false,
        extra_seeds: Vec::new(),
        settings: crawl_settings,
        access: Default::default(),
    };
    // The same access settings, under the same proof of ownership, as a crawl of the site.
    cfg.access = crate::worker::access::for_crawl(
        pool,
        settings.access_key.as_ref(),
        claimed.site_id,
        &cfg.start_url,
        policy,
    )
    .await;
    let judge = crate::list_check::judge(
        crate::worker::site_policy::load(pool, claimed.site_id)
            .await?
            .policy
            .thresholds(),
    );

    let total = claimed.urls.len();
    let skipped = total - to_fetch.len();
    let done = Arc::new(AtomicUsize::new(skipped));
    let stopped = CancellationToken::new();
    // Set when the owner cancels: the check stops at the next URL and keeps what it checked.
    let cancel = Arc::new(AtomicBool::new(false));
    // Progress and liveness in one: a check whose row is gone (failed, or deleted with its site)
    // is dropped; one its owner cancelled stops at the next URL.
    let heartbeat = AbortOnDrop(tokio::spawn({
        let (pool, worker_id, id) = (pool.clone(), worker_id.to_owned(), claimed.id);
        let (done, stopped, cancel) = (Arc::clone(&done), stopped.clone(), Arc::clone(&cancel));
        async move {
            loop {
                tokio::time::sleep(HEARTBEAT).await;
                let progress = ListProgress {
                    done: u32::try_from(done.load(Ordering::Relaxed)).unwrap_or(u32::MAX),
                    total: u32::try_from(total).unwrap_or(u32::MAX),
                };
                match list_checks::heartbeat(&pool, id, &worker_id, Some(progress)).await {
                    Ok(Beat::Running) => {}
                    Ok(Beat::CancelRequested) => cancel.store(true, Ordering::Relaxed),
                    Ok(Beat::Gone) => {
                        stopped.cancel();
                        return;
                    }
                    Err(e) => tracing::warn!(error = %e, "list check heartbeat failed"),
                }
            }
        }
    }));
    tracing::info!(urls = total, "list check started");
    let on_progress = {
        let done = Arc::clone(&done);
        move |n: usize, _total: usize| done.store(skipped + n, Ordering::Relaxed)
    };
    let hooks = ListHooks {
        judge: &judge,
        on_progress: &on_progress,
        cancel: Some(&cancel),
        budget: None,
    };
    let run = tokio::select! {
        r = check_list(&cfg, &to_fetch, RobotsMode::AsTheSite, hooks) => {
            r.map_err(|e| format!("could not start the check: {e}"))?
        }
        () = stopped.cancelled() => return Err("the list check was stopped while it ran".to_owned()),
    };
    drop(heartbeat);

    let (requests, cancelled) = (run.requests, run.cancelled);
    let mut fetched = crate::list_check::results(run).into_iter();
    let results: Vec<ListResult> = slots
        .into_iter()
        .map(|slot| slot.or_else(|| fetched.next()).expect("one result per URL"))
        .collect();
    let written = list_checks::finish(pool, claimed.id, worker_id, &results, cancelled)
        .await
        .map_err(|e| format!("could not store the results: {e}"))?;
    if !written {
        tracing::info!("the list check was no longer running; results dropped");
    }
    tracing::info!(urls = total, requests, cancelled, "list check finished");
    Ok(())
}

/// Aborts the task when dropped, so a heartbeat never outlives its check.
struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}
