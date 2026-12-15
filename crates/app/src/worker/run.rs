//! The worker loop: one claim-and-run cycle ([`worker_loop_once`]), and the real poll loop
//! around it ([`worker_loop`]) with Postgres-down backoff and a graceful-shutdown drain.

use std::borrow::Cow;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::time::Duration;

use codoseo_core::crawl::{AddressPolicy, CrawlConfig, CrawlLimits, Politeness};
use codoseo_core::crawl_settings::CrawlSettings;
use codoseo_core::output::{
    BLOCKED_REASON_PREFIX, LivePhase, LiveProbe, StopReason, UNREACHABLE_REASON_PREFIX,
};
use codoseo_core::plan::{Plan, PlanLimits};
use codoseo_crawler::crawl::{Live, crawl_watched};
use codoseo_crawler::preflight::AUTH_REJECTED_MSG;
use codoseo_diff::{diff, key_pages};
use codoseo_geo::report::{AccessReport, build_report, important_urls};
use codoseo_geo::robots::{RobotsAvailability, availability};
use codoseo_notify::AccessKey;
use codoseo_store::crawl_queue::{ClaimedCrawl, CrawlQueue, CrawlTrigger};
use codoseo_store::finalize::finalize_with_policy;
use codoseo_store::geo::{self, GeoInput};
use codoseo_store::jobs::JobQueue;
use codoseo_web::metrics;
use sqlx::PgPool;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tracing::Instrument;
use url::Url;

use crate::worker::budget::HostMemory;
use crate::worker::live::{LiveTracker, LiveWrite, live_probes};
use crate::worker::probes::{self, ProbeSettings};
use crate::worker::site_policy::{self, SitePolicyRun};

/// How often a crawl's progress callback is allowed to write a heartbeat.
const HEARTBEAT_THROTTLE: Duration = Duration::from_secs(2);
/// Why a crawl was dropped: it stopped running under the worker, as when its owner started
/// another. The row already says what happened, so nothing more is written.
const STOPPED: &str = "the crawl was stopped while it ran";

/// A liveness heartbeat is forced at least this often, even if progress is silent.
const LIVENESS_INTERVAL: Duration = Duration::from_secs(15);
/// How long the process has from SIGTERM until its platform kills it, unless
/// `CODOSEO_STOP_BUDGET_SECS` says otherwise: Docker's default stop timeout.
pub const DEFAULT_STOP_BUDGET: Duration = Duration::from_secs(10);
/// The range `CODOSEO_STOP_BUDGET_SECS` is clamped to: room for the abort and the hand-back
/// ([`HAND_BACK_RESERVE`]) and 2 s of work, and no more than 10 minutes.
const STOP_BUDGET_SECS: std::ops::RangeInclusive<u64> = 8..=600;
/// On shutdown, a crawl still fetching pages gets at most this long to finish before it is
/// handed back: it restarts from its first page anyway, so waiting longer buys nothing.
const CRAWLING_DRAIN: Duration = Duration::from_secs(4);
/// After the drain, how long the aborted crawl task may take to stop before the crawl is handed
/// back anyway (whatever it still does then is refused: its writes are guarded by this worker's
/// id, and finalize by the crawl still running under it).
const ABORT_WAIT: Duration = Duration::from_secs(2);
/// The most the hand-back itself may take; past it, the stale sweep queues the crawl again.
const RELEASE_WAIT: Duration = Duration::from_secs(2);
/// What the stop budget keeps back for the abort and the hand-back ([`ABORT_WAIT`] and
/// [`RELEASE_WAIT`]), and two seconds to spare: the hand-back is done by the budget less 2 s.
const HAND_BACK_RESERVE: Duration = Duration::from_secs(6);
/// How often a draining `worker_loop` looks at which stage its crawl is in.
const DRAIN_TICK: Duration = Duration::from_millis(100);
/// How long an idle `worker_loop` waits between `claim()` polls.
const POLL_INTERVAL: Duration = Duration::from_secs(1);
/// The cap on Postgres-down backoff.
const MAX_BACKOFF: Duration = Duration::from_secs(30);
/// Default memory budget (`budget::memory_budget_bytes`'s fallback) when neither a cgroup limit
/// nor the machine's memory is readable: 1 GB.
pub const DEFAULT_MEMORY_BUDGET: u64 = 1_000_000_000;
/// A `running` crawl whose heartbeat is older than this is considered dead and eligible for
/// [`requeue_stale_sweep`] — comfortably past [`LIVENESS_INTERVAL`] so a merely slow (not dead)
/// worker's own liveness heartbeat has time to land first.
pub const STALE_AFTER: Duration = Duration::from_secs(45);
/// How often [`requeue_stale_sweep`] checks for stale crawls.
pub const SWEEP_PERIOD: Duration = Duration::from_secs(30);
/// Postgres's SQLSTATE for a unique-constraint violation.
const UNIQUE_VIOLATION: &str = "23505";

/// What a worker reads from its environment once, at startup.
#[derive(Debug, Clone)]
pub struct WorkerSettings {
    /// The synthetic fetch probes after each monitored crawl.
    pub probes: ProbeSettings,
    /// How often a liveness heartbeat is forced; [`LIVENESS_INTERVAL`] outside tests.
    pub liveness_interval: Duration,
    /// Opens the credentials in sites' access settings (derived from `SECRET_KEY`). Without it
    /// no crawl uses any access setting.
    pub access_key: Option<AccessKey>,
    /// The rendered JavaScript sample: `None` (off) unless `CODOSEO_RENDER_CDP_URL` is set.
    pub render: Option<std::sync::Arc<crate::worker::render::RenderSettings>>,
    /// Page speed (Google PageSpeed Insights): `None` (off) unless `CODOSEO_PSI_KEY` is set.
    pub psi: Option<std::sync::Arc<crate::worker::pagespeed::PsiSettings>>,
    /// How long the process has from SIGTERM until it is killed (`CODOSEO_STOP_BUDGET_SECS`,
    /// [`DEFAULT_STOP_BUDGET`] unset). A shutting-down [`worker_loop`] fits in it: a crawl still
    /// fetching pages is handed back after [`CRAWLING_DRAIN`]; one past that (its probes or its
    /// finalize) may finish until the budget less [`HAND_BACK_RESERVE`]; then it is aborted and
    /// handed back.
    pub stop_budget: Duration,
}

impl Default for WorkerSettings {
    fn default() -> WorkerSettings {
        WorkerSettings {
            probes: ProbeSettings::default(),
            liveness_interval: LIVENESS_INTERVAL,
            access_key: None,
            render: None,
            psi: None,
            stop_budget: DEFAULT_STOP_BUDGET,
        }
    }
}

impl WorkerSettings {
    /// The settings from the environment (`CODOSEO_PROBE_FROM`, `CODOSEO_PROBE_URLS`,
    /// `CODOSEO_STOP_BUDGET_SECS`), with the access key derived from `secret_key` (the process's
    /// `SECRET_KEY`).
    pub fn from_env(secret_key: &str) -> WorkerSettings {
        WorkerSettings {
            probes: ProbeSettings::from_env(),
            access_key: Some(AccessKey::derive(secret_key)),
            render: crate::worker::render::RenderSettings::from_env().map(std::sync::Arc::new),
            psi: crate::worker::pagespeed::PsiSettings::from_env().map(std::sync::Arc::new),
            stop_budget: stop_budget_from(
                std::env::var("CODOSEO_STOP_BUDGET_SECS").ok().as_deref(),
            ),
            ..WorkerSettings::default()
        }
    }

    /// Turns page speed on with `key` (the `--psi-key` flag), over `CODOSEO_PSI_KEY`; the
    /// budgets and page count still come from the environment.
    pub fn with_psi_key(mut self, key: Option<&str>) -> WorkerSettings {
        if let Some(key) = key.map(str::trim).filter(|k| !k.is_empty()) {
            let psi = crate::worker::pagespeed::PsiSettings::from_vars(|n| match n {
                "CODOSEO_PSI_KEY" => Some(key.to_owned()),
                _ => std::env::var(n).ok(),
            })
            .expect("a key is set");
            self.psi = Some(std::sync::Arc::new(psi));
        }
        self
    }
}

/// `CODOSEO_STOP_BUDGET_SECS` as a budget: whole seconds, clamped to 8 to 600; unset, empty or
/// not a number, [`DEFAULT_STOP_BUDGET`] (logged when it doesn't read).
pub fn stop_budget_from(value: Option<&str>) -> Duration {
    let Some(value) = value.map(str::trim).filter(|v| !v.is_empty()) else {
        return DEFAULT_STOP_BUDGET;
    };
    match value.parse::<u64>() {
        Ok(secs) => {
            let clamped = secs.clamp(*STOP_BUDGET_SECS.start(), *STOP_BUDGET_SECS.end());
            if clamped != secs {
                tracing::warn!(
                    secs,
                    clamped,
                    "CODOSEO_STOP_BUDGET_SECS is out of range; clamped"
                );
            }
            Duration::from_secs(clamped)
        }
        Err(_) => {
            tracing::warn!(%value, "CODOSEO_STOP_BUDGET_SECS is not a whole number of seconds; using 10");
            DEFAULT_STOP_BUDGET
        }
    }
}

/// When a shutting-down worker must give up on what it is doing (`stopped_at` is SIGTERM): a
/// crawl past its pages, or a list check, may run until the budget less [`HAND_BACK_RESERVE`];
/// a crawl still fetching pages until [`CRAWLING_DRAIN`] at most.
fn drain_deadline(
    stopped_at: tokio::time::Instant,
    budget: Duration,
    past_pages: bool,
) -> tokio::time::Instant {
    let finishing = budget.saturating_sub(HAND_BACK_RESERVE);
    let limit = if past_pages {
        finishing
    } else {
        CRAWLING_DRAIN.min(finishing)
    };
    stopped_at + limit
}

#[derive(Debug, thiserror::Error)]
pub enum WorkerError {
    #[error(transparent)]
    Store(#[from] sqlx::Error),
}

/// One claim-and-run cycle: claims the next eligible crawl (if any) and runs it to completion
/// in a spawned task, isolating a panic to that crawl. Returns `Ok(true)` when a crawl was
/// claimed and handled (whether it ended `done` or `failed`), `Ok(false)` when the queue was
/// empty. Uses the default [`WorkerSettings`]. The memory budget is 70% of `default_budget`
/// and does not depend on the machine (the cgroup and its memory are not read), so tests get
/// the same answer everywhere; [`worker_loop`] reads the machine.
pub async fn worker_loop_once(
    pool: &PgPool,
    crawl_queue: &CrawlQueue,
    job_queue: &JobQueue,
    worker_id: &str,
    default_budget: u64,
    policy: AddressPolicy,
) -> Result<bool, WorkerError> {
    worker_loop_once_with(
        pool,
        crawl_queue,
        job_queue,
        worker_id,
        default_budget,
        policy,
        &WorkerSettings::default(),
    )
    .await
}

/// [`worker_loop_once`] with explicit settings.
pub async fn worker_loop_once_with(
    pool: &PgPool,
    crawl_queue: &CrawlQueue,
    job_queue: &JobQueue,
    worker_id: &str,
    default_budget: u64,
    policy: AddressPolicy,
    settings: &WorkerSettings,
) -> Result<bool, WorkerError> {
    // Fixed, whatever the machine: 70% of `default_budget`, as on a host with no limit to read.
    let budget = HostMemory::UNKNOWN.budget(default_budget);
    let Some(Spawned {
        crawl_id, handle, ..
    }) = claim_and_spawn(
        pool,
        crawl_queue,
        job_queue,
        worker_id,
        budget,
        policy,
        settings,
    )
    .await?
    else {
        return Ok(false);
    };
    handle_outcome(crawl_queue, crawl_id, worker_id, handle.await).await?;
    Ok(true)
}

/// Claims the next eligible crawl (if any) and spawns a task that runs it end to end. Returns
/// the crawl's id and the task's handle, so callers can either await it immediately
/// ([`worker_loop_once`]) or race it against a shutdown signal ([`worker_loop`]).
///
/// A claim that fails on a Postgres unique-violation (two workers racing the same domain's
/// `NOT EXISTS` guard — see `CrawlQueue::claim`'s doc comment) is reported as `Ok(None)`, the
/// same as an empty queue, rather than as an error: it is a benign scheduling race, not a
/// Postgres outage, and `worker_loop` must not back off for it.
async fn claim_and_spawn(
    pool: &PgPool,
    crawl_queue: &CrawlQueue,
    _job_queue: &JobQueue,
    worker_id: &str,
    budget: u64,
    policy: AddressPolicy,
    settings: &WorkerSettings,
) -> Result<Option<Spawned>, WorkerError> {
    let claimed = match crawl_queue.claim(worker_id).await {
        Ok(Some(claimed)) => claimed,
        Ok(None) => return Ok(None),
        Err(e) if is_benign_claim_race(&e) => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let crawl_id = claimed.id;
    metrics::queue_wait(claimed.priority, claimed.queue_wait_secs);
    // Every log line of the crawl carries these (the domain is public, never an email or key).
    let span = tracing::info_span!(
        "crawl",
        %crawl_id,
        site_id = %claimed.site_id,
        domain = %claimed.domain,
    );
    let pool_for_task = pool.clone();
    let crawl_queue_for_task = crawl_queue.clone();
    let worker_id = worker_id.to_owned();
    let settings = settings.clone();
    let past_pages = Arc::new(AtomicBool::new(false));
    let stage = Arc::clone(&past_pages);
    let handle = tokio::spawn(async move {
        run_one_crawl(
            &pool_for_task,
            &crawl_queue_for_task,
            &worker_id,
            budget,
            policy,
            &settings,
            claimed,
            &stage,
        )
        .instrument(span)
        .await
    });
    Ok(Some(Spawned {
        crawl_id,
        handle,
        past_pages,
    }))
}

/// A crawl claimed and running in its own task.
struct Spawned {
    crawl_id: uuid::Uuid,
    handle: JoinHandle<Result<(), String>>,
    /// Set once the crawl is done fetching pages (its probes and finalize are left), so a
    /// shutdown lets it finish if the stop budget allows.
    past_pages: Arc<AtomicBool>,
}

/// True for a Postgres unique-constraint violation — the shape `claim()`'s domain guard can hit
/// when two workers race the same domain's queued rows (see `CrawlQueue::claim`).
fn is_benign_claim_race(e: &sqlx::Error) -> bool {
    matches!(
        e,
        sqlx::Error::Database(db_err)
            if db_err.code() == Some(Cow::Borrowed(UNIQUE_VIOLATION))
    )
}

/// Turns a finished (or panicked) crawl task's result into a `finish_failed` call when needed.
/// A panic (`Err(JoinError)`) and a handled-but-failed crawl (`Ok(Err(reason))`) both end the
/// crawl the same way, so one bad crawl never stalls the queue.
async fn handle_outcome(
    crawl_queue: &CrawlQueue,
    crawl_id: uuid::Uuid,
    worker_id: &str,
    result: Result<Result<(), String>, tokio::task::JoinError>,
) -> Result<(), WorkerError> {
    metrics::crawl_finished(matches!(result, Ok(Ok(()))));
    match result {
        Ok(Ok(())) => Ok(()),
        Ok(Err(reason)) => {
            tracing::warn!(%crawl_id, %reason, "crawl failed");
            crawl_queue
                .finish_failed(crawl_id, &reason, worker_id)
                .await?;
            Ok(())
        }
        Err(_join_error) => {
            tracing::error!(%crawl_id, "crawl task panicked");
            crawl_queue
                .finish_failed(crawl_id, "internal error", worker_id)
                .await?;
            Ok(())
        }
    }
}

/// The pace a crawl or list check of `site_id` starts from, before the site's own settings
/// slow it: [`Politeness::unproven`] on the cloud for a no-signup audit (`quick`) or a site its
/// account hasn't verified, so a site nobody has shown they run is fetched gently; the default
/// pace for a verified site, and always self-hosted. When verification can't be read, the
/// gentle pace.
pub async fn base_pace(
    pool: &PgPool,
    site_id: uuid::Uuid,
    policy: AddressPolicy,
    quick: bool,
) -> Politeness {
    if policy != AddressPolicy::Public {
        return Politeness::default();
    }
    if quick {
        return Politeness::unproven();
    }
    match codoseo_store::site_access::is_verified(pool, site_id).await {
        Ok(true) => Politeness::default(),
        Ok(false) => Politeness::unproven(),
        Err(e) => {
            tracing::warn!(error = %e, "could not read whether the site is verified; crawling at the gentle pace");
            Politeness::unproven()
        }
    }
}

/// The address policy for a `CODOSEO_MODE` value: the cloud (`cloud`) refuses private and
/// internal addresses, everything else (self-hosted, unset) allows them.
pub fn address_policy_for_mode(mode: Option<&str>) -> AddressPolicy {
    match mode {
        Some("cloud") => AddressPolicy::Public,
        _ => AddressPolicy::AllowPrivate,
    }
}

/// The policy for this process, from the `CODOSEO_MODE` environment variable.
pub fn address_policy_from_env() -> AddressPolicy {
    address_policy_for_mode(std::env::var("CODOSEO_MODE").ok().as_deref())
}

/// Resolves the crawl limits that actually govern this run: a quick (unclaimed) audit uses
/// `PlanLimits::quick_audit()`; otherwise the site's account's plan via `PlanLimits::for_plan`.
/// `crawl_settings.max_pages`, if present, may only narrow the plan's cap, never exceed it.
pub async fn resolve_limits(
    pool: &PgPool,
    site_id: uuid::Uuid,
    crawl_settings: &serde_json::Value,
) -> Result<PlanLimits, String> {
    let plan = resolve_plan(pool, site_id).await?;
    Ok(limits_for(plan, crawl_settings))
}

/// The plan of the site's account, or `None` for an unclaimed site (a no-signup audit).
pub(crate) async fn resolve_plan(
    pool: &PgPool,
    site_id: uuid::Uuid,
) -> Result<Option<Plan>, String> {
    let plan_text: Option<String> =
        sqlx::query_scalar("SELECT a.plan::text FROM sites s LEFT JOIN accounts a ON a.id = s.account_id WHERE s.id = $1")
            .bind(site_id)
            .fetch_optional(pool)
            .await
            .map_err(|e| format!("could not resolve plan for site: {e}"))?
            .flatten();
    plan_text
        .map(|text| {
            serde_json::from_value(serde_json::Value::String(text.clone()))
                .map_err(|e| format!("unknown plan '{text}': {e}"))
        })
        .transpose()
}

/// The limits for `plan` (see [`resolve_limits`]).
pub(crate) fn limits_for(plan: Option<Plan>, crawl_settings: &serde_json::Value) -> PlanLimits {
    let limits = match plan {
        None => PlanLimits::quick_audit(),
        Some(plan) => PlanLimits::for_plan(plan),
    };

    let override_max_pages = crawl_settings
        .get("max_pages")
        .and_then(|v| v.as_u64())
        .and_then(|n| u32::try_from(n).ok());
    let max_pages = match (override_max_pages, limits.max_pages) {
        (Some(o), Some(plan_cap)) => o.min(plan_cap),
        (Some(o), None) => o,
        (None, Some(plan_cap)) => plan_cap,
        (None, None) => CrawlLimits::default().max_pages,
    };

    PlanLimits {
        max_pages: Some(max_pages),
        ..limits
    }
}

/// The crawl settings stored on a site (`sites.crawl_settings`). A value that doesn't read (it
/// was saved by hand, or by a later version with a different shape) crawls with the defaults
/// rather than fail the crawl; the web form and the API validate what they save.
pub(crate) fn site_settings(stored: &serde_json::Value) -> CrawlSettings {
    match serde_json::from_value::<CrawlSettings>(stored.clone()) {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!(error = %e, "the site's crawl settings don't read; using the defaults");
            CrawlSettings::default()
        }
    }
}

/// Runs one claimed crawl end to end: crawl → checks → diff → AI access report and synthetic
/// probes → finalize. Returns a human-sized reason on failure so the caller can fail the crawl
/// the same way whether this returned an error or panicked.
#[allow(clippy::too_many_arguments)] // one claimed crawl's handles and settings, passed once
async fn run_one_crawl(
    pool: &PgPool,
    crawl_queue: &CrawlQueue,
    worker_id: &str,
    budget: u64,
    policy: AddressPolicy,
    settings: &WorkerSettings,
    claimed: ClaimedCrawl,
    past_pages: &AtomicBool,
) -> Result<(), String> {
    // Test-only panic seam: lets integration tests prove a panicking crawl is isolated to its
    // own task without needing the real crawler to panic. Never set by production code.
    if claimed
        .crawl_settings
        .get("test_panic_before_crawl")
        .and_then(serde_json::Value::as_bool)
        == Some(true)
    {
        panic!("test_panic_before_crawl");
    }

    let start_url = Url::parse(&claimed.start_url).map_err(|e| format!("bad start URL: {e}"))?;
    let quick = claimed.trigger == CrawlTrigger::Quick;
    // The site policy, and the pages it says must always work. A no-signup audit is judged under
    // the default policy, which declares no SEO rules: nothing changes for it.
    let site_policy = if claimed.trigger == CrawlTrigger::Quick {
        SitePolicyRun::default()
    } else {
        site_policy::load(pool, claimed.site_id).await?
    };
    let plan = resolve_plan(pool, claimed.site_id).await?;
    let limits = limits_for(plan, &claimed.crawl_settings);
    let max_pages = limits.max_pages.unwrap_or(CrawlLimits::default().max_pages);
    let max_duration = limits
        .max_duration
        .unwrap_or(CrawlLimits::default().max_duration);

    metrics::worker_memory_budget(budget);
    if !crate::worker::budget::fits(max_pages, budget) {
        return Err(format!(
            "exceeds worker memory budget: {max_pages} pages needs more than the {budget}-byte budget"
        ));
    }
    // Counted as running, with its memory reserved, until this function ends (or panics).
    let _running = metrics::crawl_started(crate::worker::budget::reserved_bytes(max_pages));
    tracing::info!(max_pages, attempt = claimed.attempt, "crawl started");

    let extra_seeds = site_policy.extra_seeds(&start_url);
    // The owner's crawl settings; a no-signup audit has none.
    let crawl_settings = if claimed.trigger == CrawlTrigger::Quick {
        CrawlSettings::default()
    } else {
        site_settings(&claimed.crawl_settings)
    };
    let mut cfg = CrawlConfig {
        start_url,
        limits: CrawlLimits {
            max_pages,
            max_duration,
            llms_link_checks: limits.llms_link_checks,
            outbound_checks: limits.outbound_checks,
            // What the crawl may keep in memory: never more than a quarter of the worker's
            // budget (`budget::crawl_allowance`).
            max_bytes: Some(crate::worker::budget::crawl_allowance(max_pages, budget)),
            ..CrawlLimits::default()
        },
        // The settings may slow the crawl down, never speed it up.
        politeness: crawl_settings
            .politeness(base_pace(pool, claimed.site_id, policy, quick).await),
        // The cloud refuses private and internal addresses; self-hosted behaves like the CLI.
        address_policy: policy,
        user_agent: codoseo_crawler::fetch::process_user_agent().to_owned(),
        // Every crawl reads the site files AI products read (llms.txt, the Markdown version,
        // tdmrep): the no-signup audit has a GEO score too.
        site_signals: true,
        // Must-work and starred pages are fetched even when no link leads there.
        extra_seeds,
        settings: crawl_settings,
        access: Default::default(),
    };
    // Basic auth, custom headers, robots.txt ignored, a user agent: self-hosted always, in the
    // cloud only for a site that has proved its owner (checked again now). Never for a no-signup
    // audit.
    if claimed.trigger != CrawlTrigger::Quick {
        cfg.access = crate::worker::access::for_crawl(
            pool,
            settings.access_key.as_ref(),
            claimed.site_id,
            &cfg.start_url,
            policy,
        )
        .await;
    }
    // The probes reach a protected site with the same credentials (the bots' own user agents).
    let probe_access = codoseo_crawler::crawl::access_for(&cfg).ok().flatten();

    let crawl_id = claimed.id;
    // A crawl claimed again after a dead worker lists its pages from the start.
    crawl_queue
        .clear_live_rows(crawl_id)
        .await
        .map_err(|e| format!("could not reset the live rows: {e}"))?;
    let live = Arc::new(LiveTracker::new(site_policy.policy.thresholds()));
    // Set when a heartbeat finds the crawl no longer running: its owner stopped it to start
    // another, so the work is dropped instead of crawling the site twice.
    let stopped = CancellationToken::new();
    // One writer, so the writes land in the order they were taken.
    let (live_tx, mut live_rx) = tokio::sync::mpsc::unbounded_channel::<LiveMsg>();
    // Aborted with this crawl (a clean shutdown aborts it), so it never writes for a crawl that
    // went back to the queue; its writes are also guarded by this worker's id.
    let mut live_writer = AbortOnDrop(tokio::spawn({
        let crawl_queue = crawl_queue.clone();
        let stopped = stopped.clone();
        let worker_id = worker_id.to_owned();
        async move {
            while let Some(msg) = live_rx.recv().await {
                if let Ok(false) = write_live(&crawl_queue, crawl_id, &worker_id, msg).await {
                    stopped.cancel();
                }
            }
        }
    }));
    let last_heartbeat_ms = Arc::new(AtomicI64::new(0));
    let on_live = {
        let live = Arc::clone(&live);
        let last_heartbeat_ms = Arc::clone(&last_heartbeat_ms);
        let live_tx = live_tx.clone();
        move |view: &Live<'_>| {
            live.observe(view);
            let now = now_millis();
            let prev = last_heartbeat_ms.load(Ordering::Relaxed);
            let due = now - prev >= HEARTBEAT_THROTTLE.as_millis() as i64
                && last_heartbeat_ms
                    .compare_exchange(prev, now, Ordering::Relaxed, Ordering::Relaxed)
                    .is_ok();
            // The checked pages ride along on the same throttled write, for the live views: no
            // extra writes. A new stage goes out straight away.
            if let Some(write) = live.take(due) {
                let _ = live_tx.send(LiveMsg::Write(write));
            }
        }
    };

    // A liveness heartbeat independent of progress, so a crawl stuck between progress calls
    // (e.g. one very slow page), or the synthetic probes after it, doesn't look dead to
    // `requeue_stale`. Kept up until finalize has returned, so a long finalize isn't taken for a
    // dead worker; stopped when this function returns. A failed write (a database blip) is
    // logged and the next one tried as usual.
    let liveness_interval = settings.liveness_interval;
    let liveness = AbortOnDrop({
        let crawl_queue = crawl_queue.clone();
        let stopped = stopped.clone();
        let worker_id = worker_id.to_owned();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(liveness_interval).await;
                match crawl_queue.touch(crawl_id, &worker_id).await {
                    Ok(true) => {}
                    Ok(false) => {
                        stopped.cancel();
                        return;
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "liveness heartbeat failed; trying again");
                    }
                }
            }
        })
    });

    let crawl_result = tokio::select! {
        r = crawl_watched(cfg, on_live) => r,
        () = stopped.cancelled() => return Err(STOPPED.to_owned()),
    };
    // Its pages are in: a shutdown now lets it finish if there is time (see `drain_deadline`).
    past_pages.store(true, Ordering::Relaxed);
    // The synthetic probes: a few important pages fetched as the AI bots, after a monitored crawl
    // only (never a quick audit or a failed crawl), unless the owner switched them off.
    // The hosted service (the one that refuses private addresses) never sends another bot's
    // user agent; only a self-hosted copy runs the synthetic fetch checks.
    let probe_urls = match policy {
        AddressPolicy::Public => 0,
        AddressPolicy::AllowPrivate => settings.probes.probe_urls(plan, &limits),
    };
    let will_probe = claimed.trigger != CrawlTrigger::Quick
        && probe_urls > 0
        && crawl_result.as_ref().is_ok_and(|o| !o.pages.is_empty())
        && probes_enabled(pool, claimed.site_id).await;
    if let Ok(out) = &crawl_result {
        metrics::pages_crawled(out.pages.len() as u64);
        // The last pages, and the next step, before the slower work that follows.
        live.set_phase(if will_probe {
            LivePhase::Bots
        } else {
            LivePhase::Scoring
        });
        if let Some(write) = live.take(true) {
            let _ = live_tx.send(LiveMsg::Write(write));
        }
    }

    let mut out = crawl_result.map_err(|e| format!("could not start crawl: {e}"))?;

    // A site that never responded usefully: nothing to finalize, fail the crawl outright
    // (spec section 12: unreachable/blocked sites are failures, not partial successes).
    if out.pages.is_empty()
        && matches!(
            out.stop,
            StopReason::Unreachable(_) | StopReason::Blocked(_)
        )
    {
        // A robots.txt that fails (5xx, 429) is itself an AI-access incident: record it before
        // the crawl fails for good, so the owner hears about it even though there is nothing
        // to finalize.
        record_failed_robots(pool, &claimed, worker_id, &out).await;
        return Err(stop_reason_message(&out.stop));
    }

    // Under the site policy: its thresholds, its SEO rules' gaps as the policy checks, and its
    // exceptions left out of the score. A no-signup audit runs under the default policy.
    let report = site_policy.run_checks(&mut out);
    let previous = crawl_queue
        .previous_snapshot(claimed.site_id)
        .await
        .map_err(|e| format!("could not load previous snapshot: {e}"))?;
    // A no-signup audit has no site owner to tell: it gets a GEO score, but its AI access state
    // starts with the first full crawl. The findings are drawn in `finalize`, under the intent
    // the site has then.
    // The pages the user starred: key pages for the diff, important pages for AI access. Loaded
    // once, and only when either needs them.
    let starred = &site_policy.starred;
    // A must-work page that fails is a change on every crawl it keeps failing, so it alerts.
    let must_work = site_policy.must_work_changes(&out, &report, previous.as_ref());
    let mut changes = match previous {
        Some(prev) => {
            // The pages move into the snapshot for the diff and back after, rather than being
            // copied: with the previous crawl's pages also loaded, a copy would hold three crawls'
            // pages at once.
            let curr = codoseo_core::snapshot::Snapshot {
                origin: out.origin.clone(),
                stop: out.stop.clone(),
                pages: std::mem::take(&mut out.pages),
                robots: out.robots.clone(),
                sitemap: out.sitemap.clone(),
            };
            // Key pages: the origin, the top 20 by inlinks and the pages the user starred.
            let key = key_pages(&curr, starred);
            let changes = diff(&prev, &curr, &key);
            out.pages = curr.pages;
            changes
        }
        None => Vec::new(),
    };
    changes.extend(must_work);
    let mut geo = {
        let important = important_urls(&out.pages, &out.origin, starred);
        let report = build_report(&out, &important);
        Some(if quick {
            GeoInput::score_only(report)
        } else {
            GeoInput::new(report)
        })
    };
    // llms.txt adoption outlives a crawl that did not fetch the file: it follows the newest
    // stored report that did, not merely the latest report.
    if let Some(input) = geo.as_mut()
        && !quick
        && let Some(now) = input.report.llms_txt.as_mut()
    {
        let prev = geo::latest_llms_txt(pool, claimed.site_id)
            .await
            .map_err(|e| format!("could not load the previous llms.txt report: {e}"))?;
        now.adopted = codoseo_geo::llms::carry_adoption(prev.as_ref(), now);
    }
    if let Some(input) = geo.as_mut()
        && will_probe
    {
        // Each page's results go to its live row as soon as every bot has its verdict there.
        let tx = live_tx.clone();
        let run = probes::probe(
            &input.report,
            &out,
            probe_urls,
            &limits,
            &settings.probes,
            policy,
            probe_access,
            move |url, probed| {
                let _ = tx.send(LiveMsg::Probes(url.to_string(), live_probes(probed)));
            },
        );
        input.report.probes = tokio::select! {
            p = run => p,
            () = stopped.cancelled() => return Err(STOPPED.to_owned()),
        };
        live.set_phase(LivePhase::Scoring);
        if let Some(write) = live.take(true) {
            let _ = live_tx.send(LiveMsg::Write(write));
        }
    }
    // Every live write is out before finalize, which ends the crawl.
    drop(live_tx);
    let _ = (&mut live_writer.0).await;

    // What the policy screen and the API show for this crawl, kept in `summary.policy`.
    let policy_report = (claimed.trigger != CrawlTrigger::Quick)
        .then(|| site_policy.report(&out, &report, geo.as_ref().map(|g| &g.report)));

    finalize_with_policy(
        pool,
        claimed.id,
        claimed.site_id,
        worker_id,
        &out,
        &report,
        &changes,
        geo.as_ref(),
        policy_report.as_ref(),
    )
    .await
    .map_err(|e| format!("finalize failed: {e}"))?;
    drop(liveness);

    // The rendered JavaScript sample of the crawl's key pages, when the install has a browser
    // (and never for a no-signup audit). Best effort: it never fails the crawl. Never after the
    // site refused the crawl (a 401, 403, challenge or long Retry-After): the headless browser
    // is another user agent, and nothing is retried under another identity.
    if settings.render.is_some()
        && claimed.trigger != CrawlTrigger::Quick
        && !matches!(out.stop, StopReason::Blocked(_))
    {
        crate::worker::render::enqueue_sample(
            pool,
            claimed.id,
            plan,
            limits.render_pages,
            &out,
            &site_policy.starred,
        )
        .await;
    }

    // Page speed of the crawl's main pages, when the install has a PageSpeed Insights key (and
    // never for a no-signup audit). Best effort: queuing it never fails the crawl, and the tests
    // run later in the page speed loop. Not after the site refused the crawl: there is nothing
    // to test.
    if let Some(psi) = &settings.psi
        && claimed.trigger != CrawlTrigger::Quick
        && !matches!(out.stop, StopReason::Blocked(_))
    {
        crate::worker::pagespeed::enqueue_run(pool, psi, claimed.id, plan, &limits, &out).await;
    }

    tracing::info!(pages = out.pages.len(), "crawl finished");
    Ok(())
}

/// What the live writer writes, in the order it is sent.
enum LiveMsg {
    Write(LiveWrite),
    /// A page's AI bot fetches, by URL.
    Probes(String, Vec<LiveProbe>),
}

/// Writes one message. A write's rows go first, so a view that sees the new progress finds its
/// pages. False when the crawl is no longer running.
async fn write_live(
    crawl_queue: &CrawlQueue,
    crawl_id: uuid::Uuid,
    worker_id: &str,
    msg: LiveMsg,
) -> Result<bool, sqlx::Error> {
    match msg {
        LiveMsg::Write(write) => {
            crawl_queue
                .add_live_rows(crawl_id, worker_id, &write.rows)
                .await?;
            crawl_queue
                .heartbeat(crawl_id, worker_id, &write.progress)
                .await
        }
        LiveMsg::Probes(url, probes) => {
            crawl_queue
                .set_live_probes(crawl_id, worker_id, &url, &probes)
                .await?;
            Ok(true)
        }
    }
}

/// Whether the site's owner left the synthetic probes on. A database error skips them: they are
/// never worth failing the crawl for.
async fn probes_enabled(pool: &PgPool, site_id: uuid::Uuid) -> bool {
    match geo::get_ai_probes(pool, site_id).await {
        Ok(on) => on,
        Err(e) => {
            tracing::warn!(error = %e, "could not read the probe setting; skipping the probes");
            false
        }
    }
}

/// Aborts the task when dropped, so a heartbeat task never outlives its crawl.
struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// For a crawl that is about to fail for good with no pages: when robots.txt answered 5xx or
/// 429 (which crawlers must treat as "everything is off limits"), records the AI access report
/// and the `RobotsUnavailable` incident it shows. A first failure is retried in 15 minutes
/// (`finish_failed`) and records nothing, so a short blip is not announced and then resolved.
/// Best effort: a failure here is logged and the crawl fails exactly as it would have.
async fn record_failed_robots(
    pool: &PgPool,
    claimed: &ClaimedCrawl,
    worker_id: &str,
    out: &codoseo_core::output::CrawlOutput,
) {
    if claimed.trigger == CrawlTrigger::Quick || !claimed.is_final_attempt() {
        return;
    }
    let Some(robots) = &out.robots else { return };
    // Only what crawlers must read as "everything is off limits": 5xx and 429.
    if availability(Some(robots.status)) != RobotsAvailability::Unavailable
        || !(robots.status >= 500 || robots.status == 429)
    {
        return;
    }
    let result = async {
        // No pages came back, so the only important URL is the origin itself.
        let important = important_urls(&out.pages, &out.origin, &Default::default());
        let report: AccessReport = build_report(out, &important);
        let input = GeoInput::new(report);
        geo::record_failed_crawl(pool, claimed.site_id, claimed.id, worker_id, &input).await
    }
    .await;
    if let Err(e) = result {
        tracing::warn!(error = %e, "could not record the AI access report of a failed crawl");
    }
}

fn stop_reason_message(stop: &StopReason) -> String {
    match stop {
        // The owner can fix this one, so the message says where.
        StopReason::Blocked(reason) if reason == AUTH_REJECTED_MSG => format!(
            "{BLOCKED_REASON_PREFIX}: {reason}. Check the username and password under Crawl settings, Access"
        ),
        StopReason::Unreachable(reason) => format!("{UNREACHABLE_REASON_PREFIX}: {reason}"),
        StopReason::Blocked(reason) => format!("{BLOCKED_REASON_PREFIX}: {reason}"),
        other => format!("{other:?}"),
    }
}

fn now_millis() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// The real poll loop: calls `claim()` every [`POLL_INTERVAL`] when idle, backs off
/// exponentially (capped at [`MAX_BACKOFF`]) when Postgres is unreachable, and on cancellation
/// stops claiming new work and lets an in-flight crawl finish within the stop budget
/// ([`WorkerSettings::stop_budget`]) before handing it back to the queue.
#[allow(clippy::too_many_arguments)] // the process's handles and settings, passed once
pub async fn worker_loop(
    pool: &PgPool,
    crawl_queue: &CrawlQueue,
    job_queue: &JobQueue,
    worker_id: &str,
    default_budget: u64,
    policy: AddressPolicy,
    settings: WorkerSettings,
    shutdown: CancellationToken,
) {
    let mut backoff = Duration::from_secs(1);
    // The machine's own limit: its cgroup, else its memory, else `default_budget`.
    let budget = HostMemory::read().budget(default_budget);
    // A render slot's memory comes out of the crawl budget when the rendered sample is on.
    let budget = if settings.render.is_some() {
        budget.saturating_sub(crate::worker::render::RENDER_RESERVE)
    } else {
        budget
    };

    loop {
        if shutdown.is_cancelled() {
            break;
        }

        let claimed = claim_and_spawn(
            pool,
            crawl_queue,
            job_queue,
            worker_id,
            budget,
            policy,
            &settings,
        )
        .await;
        match claimed {
            Ok(Some(Spawned {
                crawl_id,
                mut handle,
                past_pages,
            })) => {
                backoff = Duration::from_secs(1);
                tokio::select! {
                    result = &mut handle => {
                        let _ = handle_outcome(crawl_queue, crawl_id, worker_id, result).await;
                    }
                    _ = shutdown.cancelled() => {
                        // Let the crawl finish if it can within the stop budget (see
                        // `drain_deadline`), else hand it back to the queue for the next
                        // worker. A clean shutdown is not a lost worker, so it doesn't count
                        // towards failing the crawl (only the stale sweep's requeues do).
                        let stopped_at = tokio::time::Instant::now();
                        let finished = loop {
                            let deadline = drain_deadline(
                                stopped_at,
                                settings.stop_budget,
                                past_pages.load(Ordering::Relaxed),
                            );
                            if tokio::time::Instant::now() >= deadline {
                                break None;
                            }
                            let tick = deadline.min(tokio::time::Instant::now() + DRAIN_TICK);
                            if let Ok(result) = tokio::time::timeout_at(tick, &mut handle).await {
                                break Some(result);
                            }
                        };
                        match finished {
                            Some(result) => {
                                let _ = handle_outcome(crawl_queue, crawl_id, worker_id, result).await;
                            }
                            None => {
                                tracing::warn!(
                                    %crawl_id,
                                    past_pages = past_pages.load(Ordering::Relaxed),
                                    "worker: shutting down, handing the in-flight crawl back"
                                );
                                handle.abort();
                                // Let it stop (an unfinished finalize rolls back) before the
                                // crawl goes back to the queue, but not for long.
                                match tokio::time::timeout(ABORT_WAIT, &mut handle).await {
                                    Ok(Err(e)) if e.is_cancelled() => {
                                        release_crawl(crawl_queue, crawl_id, worker_id).await;
                                    }
                                    // It ended on its own just before the abort.
                                    Ok(result) => {
                                        let _ = handle_outcome(crawl_queue, crawl_id, worker_id, result).await;
                                    }
                                    Err(_elapsed) => {
                                        tracing::warn!(%crawl_id, "worker: the crawl task did not stop in time; handing it back anyway");
                                        release_crawl(crawl_queue, crawl_id, worker_id).await;
                                    }
                                }
                            }
                        }
                        break;
                    }
                }
            }
            Ok(None) => {
                backoff = Duration::from_secs(1);
                // No crawl to run: a list check, if one waits. It never runs beside a crawl of
                // its domain (the claims see each other).
                if run_list_check_once(pool, worker_id, policy, &settings, &shutdown).await {
                    if shutdown.is_cancelled() {
                        break;
                    }
                    continue;
                }
                tokio::select! {
                    _ = tokio::time::sleep(POLL_INTERVAL) => {}
                    _ = shutdown.cancelled() => break,
                }
            }
            Err(e) => {
                tracing::error!(
                    error = %e,
                    backoff_secs = backoff.as_secs(),
                    "worker: Postgres unreachable, backing off"
                );
                tokio::select! {
                    _ = tokio::time::sleep(backoff) => {}
                    _ = shutdown.cancelled() => break,
                }
                backoff = (backoff * 2).min(MAX_BACKOFF);
            }
        }
    }
}

/// Hands a crawl this worker gave up on while shutting down back to the queue, uncounted
/// ([`CrawlQueue::release`]). If that fails, or the process is killed first, the crawl stays
/// `running` and the stale sweep queues it again (counted) once its heartbeat is old.
async fn release_crawl(crawl_queue: &CrawlQueue, crawl_id: uuid::Uuid, worker_id: &str) {
    match tokio::time::timeout(RELEASE_WAIT, crawl_queue.release(crawl_id, worker_id)).await {
        Ok(Ok(true)) => tracing::info!(%crawl_id, "worker: crawl handed back to the queue"),
        Ok(Ok(false)) => {}
        Err(_elapsed) => {
            tracing::warn!(%crawl_id, "worker: handing the crawl back took too long; the stale sweep will")
        }
        Ok(Err(e)) => {
            tracing::warn!(%crawl_id, error = %e, "worker: could not hand the crawl back; the stale sweep will")
        }
    }
}

/// Claims and runs one list check, if one waits, draining it on shutdown as a crawl is drained.
/// True when one was claimed. A claim that fails is logged and reads as none waiting: the crawl
/// claim just before it decides whether Postgres is down.
async fn run_list_check_once(
    pool: &PgPool,
    worker_id: &str,
    policy: AddressPolicy,
    settings: &WorkerSettings,
    shutdown: &CancellationToken,
) -> bool {
    let (id, mut handle) =
        match crate::worker::list::claim_and_spawn(pool, worker_id, policy, settings).await {
            Ok(Some(claimed)) => claimed,
            Ok(None) => return false,
            Err(e) => {
                if !is_benign_claim_race_worker(&e) {
                    tracing::warn!(error = %e, "worker: could not claim a list check");
                }
                return false;
            }
        };
    tokio::select! {
        result = &mut handle => {
            crate::worker::list::handle_outcome(pool, id, worker_id, result).await;
        }
        _ = shutdown.cancelled() => {
            // As long as the stop budget allows (like a crawl past its pages), then handed back
            // to the queue, its attempt unchanged, as a crawl is.
            let deadline = drain_deadline(tokio::time::Instant::now(), settings.stop_budget, true);
            match tokio::time::timeout_at(deadline, &mut handle).await {
                Ok(result) => crate::worker::list::handle_outcome(pool, id, worker_id, result).await,
                Err(_elapsed) => {
                    tracing::warn!(list_check_id = %id, "worker: shutting down, handing the list check back");
                    handle.abort();
                    let _ = tokio::time::timeout(ABORT_WAIT, &mut handle).await;
                    match tokio::time::timeout(
                        RELEASE_WAIT,
                        codoseo_store::list_checks::release(pool, id, worker_id),
                    )
                    .await
                    {
                        Ok(Ok(_)) => {}
                        // Left `running`: the stale sweep queues it again.
                        _ => tracing::warn!(list_check_id = %id, "worker: could not hand the list check back; the stale sweep will"),
                    }
                }
            }
        }
    }
    true
}

fn is_benign_claim_race_worker(e: &WorkerError) -> bool {
    match e {
        WorkerError::Store(e) => is_benign_claim_race(e),
    }
}

/// A sibling background task to [`worker_loop`]: every [`SWEEP_PERIOD`], moves `running` crawls
/// whose heartbeat is older than [`STALE_AFTER`] back to `queued`, rescuing crawls left behind
/// by a worker that died without a graceful shutdown (SIGKILL, not SIGTERM — `worker_loop`
/// itself already handles the graceful case within its stop budget). Stale list checks get the same
/// sweep ([`codoseo_store::list_checks::requeue_stale`]), and list checks queued too long are
/// given up ([`codoseo_store::list_checks::expire_queued`]). Runs until `shutdown` fires.
pub async fn requeue_stale_sweep(crawl_queue: CrawlQueue, shutdown: CancellationToken) {
    loop {
        tokio::select! {
            _ = tokio::time::sleep(SWEEP_PERIOD) => {
                match crawl_queue.requeue_stale(STALE_AFTER).await {
                    Ok(0) => {}
                    Ok(n) => tracing::warn!(count = n, "worker: requeued stale crawl(s)"),
                    Err(e) => tracing::error!(error = %e, "worker: requeue_stale sweep failed"),
                }
                match codoseo_store::list_checks::requeue_stale(crawl_queue.pool(), STALE_AFTER).await {
                    Ok(0) => {}
                    Ok(n) => tracing::warn!(count = n, "worker: requeued stale list check(s)"),
                    Err(e) => tracing::error!(error = %e, "worker: list check sweep failed"),
                }
                match codoseo_store::list_checks::expire_queued(crawl_queue.pool()).await {
                    Ok(0) => {}
                    Ok(n) => tracing::warn!(count = n, "worker: gave up list check(s) queued too long"),
                    Err(e) => tracing::error!(error = %e, "worker: list check expiry failed"),
                }
            }
            _ = shutdown.cancelled() => break,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_stop_budget_reads_whole_seconds_within_its_range() {
        assert_eq!(stop_budget_from(None), DEFAULT_STOP_BUDGET);
        assert_eq!(stop_budget_from(Some(" ")), DEFAULT_STOP_BUDGET);
        assert_eq!(stop_budget_from(Some("70")), Duration::from_secs(70));
        assert_eq!(stop_budget_from(Some("1")), Duration::from_secs(8));
        assert_eq!(stop_budget_from(Some("99999")), Duration::from_secs(600));
        assert_eq!(stop_budget_from(Some("ten")), DEFAULT_STOP_BUDGET);
        assert_eq!(stop_budget_from(Some("-5")), DEFAULT_STOP_BUDGET);
    }

    #[test]
    fn a_crawl_past_its_pages_gets_the_budget_less_the_hand_back() {
        let t0 = tokio::time::Instant::now();
        let s = |n| Duration::from_secs(n);
        // Default 10 s: 4 s either way; the hand-back (at most 4 s more) ends 2 s before the
        // budget.
        assert_eq!(drain_deadline(t0, s(10), false) - t0, s(4));
        assert_eq!(drain_deadline(t0, s(10), true) - t0, s(4));
        // 70 s (the compose files): fetching pages still 4 s; finishing 64 s.
        assert_eq!(drain_deadline(t0, s(70), false) - t0, s(4));
        assert_eq!(drain_deadline(t0, s(70), true) - t0, s(64));
        // The smallest budget.
        assert_eq!(drain_deadline(t0, s(8), false) - t0, s(2));
        assert_eq!(drain_deadline(t0, s(8), true) - t0, s(2));
        assert!(HAND_BACK_RESERVE >= ABORT_WAIT + RELEASE_WAIT + s(2));
    }
}
