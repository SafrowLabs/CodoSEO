//! The rendered JavaScript sample in the worker: queuing a finished crawl's key pages
//! ([`enqueue_sample`]) and rendering them one at a time ([`render_loop`]), through the render
//! gateway (`codoseo_render::gateway`).
//!
//! All of it is off unless `CODOSEO_RENDER_CDP_URL` is set ([`RenderSettings::from_env`]): with
//! it unset nothing is queued, no loop runs and no sweep touches the sample's tables.
//!
//! The loop, per page:
//!
//! 1. claims one page (one page renders at a time across every worker: the browser is shared);
//! 2. connects to the browser through the relay (one DevTools connection, for this page only)
//!    and checks it answers (`Browser.getVersion` within [`PROBE_TIMEOUT`]). A browser that
//!    doesn't is no fault of the page: the page goes back to the queue unchanged and the loop
//!    backs off ([`BACKOFF_START`] doubling to [`BACKOFF_MAX`]);
//! 3. re-checks robots.txt (the crawl's copy), fetches the page as served with the crawler's
//!    own guarded fetcher (the site's access settings, scope and address policy), renders it,
//!    reads both with the crawler's extractor and compares them;
//! 4. stores the bounded result, or the page as failed with a plain reason. A failed page is
//!    never queued again by the loop (only the store's dead-worker sweep, once). A render the
//!    browser could not set up (its context, page or session), or whose proxy failed, is the
//!    renderer's fault: the page goes back to the queue, counted on the page, and fails after
//!    `store::MAX_UNAVAILABLE` such tries.
//!
//! Each sample has a circuit breaker: after [`BREAKER_LOCKUPS`] pages that timed out, crashed
//! the renderer or lost the browser once the page was asked for, the rest of the sample is
//! skipped and its summary says why. A render
//! whose browser context could not be disposed leaves the browser marked unhealthy: the next
//! page waits for it to answer again.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use codoseo_core::access::{Access, AccessScope};
use codoseo_core::crawl::AddressPolicy;
use codoseo_core::output::CrawlOutput;
use codoseo_core::page::Indexability;
use codoseo_crawler::extract::extract;
use codoseo_crawler::fetch::{FetchAccess, FetchError, Fetcher, FetcherConfig};
use codoseo_crawler::robots::{ROBOTS_AGENT, RobotsRules};
use codoseo_notify::AccessKey;
use codoseo_render::cdp::Cdp;
use codoseo_render::renderer::{RenderError, RenderOptions, SiteRequests, render};
use codoseo_render::token::{Claims, ExtraPort, Keys};
use codoseo_render::{Pair, compare};
use codoseo_store::render::{self as store, ClaimedPage, PageOutcome, Tier};
use serde_json::json;
use sqlx::PgPool;
use tokio_util::sync::CancellationToken;
use url::Url;
use uuid::Uuid;

/// Memory set aside for one render slot in the worker's budget: the page as served (at most
/// 5 MiB), the rendered snapshot (at most 2 million characters), both extractions and the CDP
/// messages in flight.
pub const RENDER_RESERVE: u64 = 64 * 1024 * 1024;
/// How long the browser has to answer the liveness probe.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(3);
/// Pages of one sample that may time out or crash the renderer before the rest is skipped.
pub const BREAKER_LOCKUPS: i16 = 3;
/// The most one page may take, from its fetch as served to its comparison. Past it the page
/// fails and counts toward the breaker.
pub const PAGE_DEADLINE: Duration = Duration::from_secs(90);
/// How long the worker waits for a fresh browser (the watchdog gives one 60 s to answer).
pub const RECYCLE_TIMEOUT: Duration = Duration::from_secs(70);
/// Per request of the raw fetch, and the redirects it follows.
const RAW_TIMEOUT: Duration = Duration::from_secs(15);
const RAW_REDIRECTS: u8 = 3;
/// How long the loop waits when nothing is queued.
const IDLE_POLL: Duration = Duration::from_secs(3);
/// The first wait after the browser did not answer, doubled each time up to [`BACKOFF_MAX`].
pub const BACKOFF_START: Duration = Duration::from_secs(30);
pub const BACKOFF_MAX: Duration = Duration::from_secs(300);
/// How often a rendering page proves its worker is alive.
const HEARTBEAT: Duration = Duration::from_secs(2);
/// Bytes one page's connections may move through the proxy.
const PAGE_BYTES: u64 = 15 * 1024 * 1024;
/// Connections one page may open through the proxy.
const PAGE_CONNECTIONS: u32 = 150;
/// The raw fetch's body cap, as the crawler's.
const RAW_BYTES: usize = 5 * 1024 * 1024;

/// How the worker reaches the browser.
#[derive(Clone)]
pub struct RenderSettings {
    /// The relay, as `ws://host:port`.
    pub cdp: Url,
    /// The relay token.
    pub relay_token: String,
    /// Signs each page's proxy credential.
    pub keys: Keys,
    /// The gateway's proxy as the browser reaches it (`http://render-gw:3128`).
    pub proxy: String,
    /// The most one page may take in all ([`PAGE_DEADLINE`]; tests shorten it).
    pub page_deadline: Duration,
}

impl std::fmt::Debug for RenderSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RenderSettings")
            .field("cdp", &self.cdp.as_str())
            .field("proxy", &self.proxy)
            .finish()
    }
}

impl RenderSettings {
    /// The settings from these variable values: `None` (the feature off) when
    /// `CODOSEO_RENDER_CDP_URL` is unset or empty, an error when it is set without the rest.
    pub fn from_vars(
        get: impl Fn(&str) -> Option<String>,
    ) -> Result<Option<RenderSettings>, String> {
        let var = |n: &str| {
            get(n)
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty())
        };
        let Some(cdp) = var("CODOSEO_RENDER_CDP_URL") else {
            return Ok(None);
        };
        let cdp = Url::parse(&cdp)
            .ok()
            .filter(|u| u.scheme() == "ws" && u.host_str().is_some())
            .ok_or("CODOSEO_RENDER_CDP_URL must be ws://host:port")?;
        let keys = Keys::from_secret(
            &var("CODOSEO_RENDER_TOKEN").ok_or("CODOSEO_RENDER_TOKEN is not set")?,
        )?;
        let proxy = var("CODOSEO_RENDER_PROXY").ok_or("CODOSEO_RENDER_PROXY is not set")?;
        if !proxy.starts_with("http://") {
            return Err("CODOSEO_RENDER_PROXY must be http://host:port".to_owned());
        }
        Ok(Some(RenderSettings {
            cdp,
            relay_token: keys.relay_token(),
            keys,
            proxy,
            page_deadline: PAGE_DEADLINE,
        }))
    }

    /// [`RenderSettings::from_vars`] on the environment. A setting that does not read is
    /// logged and leaves the feature off: the worker runs as without it.
    pub fn from_env() -> Option<RenderSettings> {
        match RenderSettings::from_vars(|n| std::env::var(n).ok()) {
            Ok(s) => s,
            Err(e) => {
                tracing::error!(error = %e, "the rendered sample is off: its settings don't read");
                None
            }
        }
    }
}

/// Whether the variable that turns the feature on is set (for the web role, which needs no
/// more than that to show the feature).
pub fn enabled_by_env() -> bool {
    std::env::var("CODOSEO_RENDER_CDP_URL").is_ok_and(|v| !v.trim().is_empty())
}

/// The pages to render for a finished crawl: its important pages (the home page, the most
/// linked, the starred ones), keeping only successful HTML pages that are not noindex and that
/// robots.txt allows, at most `max`.
pub fn sample_urls(
    out: &CrawlOutput,
    starred: &std::collections::HashSet<u64>,
    max: usize,
) -> Vec<Url> {
    let robots = out
        .robots
        .as_ref()
        .map(|r| RobotsRules::from_response(r.status, r.body.as_bytes(), ROBOTS_AGENT));
    let by_url: HashMap<&str, &codoseo_core::page::PageRecord> =
        out.pages.iter().map(|p| (p.url.as_str(), p)).collect();
    codoseo_geo::report::important_urls(&out.pages, &out.origin, starred)
        .into_iter()
        .filter(|i| i.html_ok)
        .filter_map(|i| by_url.get(i.url.as_str()).copied())
        .filter(|p| {
            matches!(
                p.indexability,
                Indexability::Indexable | Indexability::Canonicalised
            )
        })
        .filter(|p| robots.as_ref().is_none_or(|r| r.allowed(p.url.as_str())))
        // Too long to keep: the next key page takes its place.
        .filter(|p| p.url.as_str().len() <= codoseo_core::url::MAX_URL_LEN)
        .map(|p| p.url.clone())
        .take(max)
        .collect()
}

/// Queues the sample of a finished crawl, if its plan has one. Best effort: a failure is logged
/// and the crawl is unaffected.
pub async fn enqueue_sample(
    pool: &PgPool,
    crawl_id: Uuid,
    plan: Option<codoseo_core::plan::Plan>,
    render_pages: u8,
    out: &CrawlOutput,
    starred: &std::collections::HashSet<u64>,
) {
    let Some(tier) = plan.and_then(Tier::for_plan) else {
        return;
    };
    if render_pages == 0 {
        return;
    }
    let urls = sample_urls(out, starred, usize::from(render_pages));
    // A short limit: this runs in the crawl's slot, after its finalize.
    // With no page to take, an empty sample that says so.
    let queued = tokio::time::timeout(
        Duration::from_secs(10),
        store::enqueue(pool, crawl_id, tier, &urls),
    )
    .await;
    match queued {
        Ok(Ok(Some(id))) if urls.is_empty() => {
            tracing::info!(sample = %id, "rendered sample: no page to render");
        }
        Ok(Ok(Some(id))) => {
            tracing::info!(sample = %id, pages = urls.len(), "rendered sample queued");
        }
        Ok(Ok(None)) => {}
        Ok(Err(e)) => tracing::warn!(error = %e, "could not queue the rendered sample"),
        Err(_) => tracing::warn!("queuing the rendered sample took too long; skipped"),
    }
}

/// Connects to the browser and checks it answers.
async fn connect(settings: &RenderSettings) -> Result<Cdp, String> {
    let cdp = Cdp::connect(&settings.cdp, &settings.relay_token, Duration::from_secs(5))
        .await
        .map_err(|e| e.to_string())?;
    cdp.call_within(None, "Browser.getVersion", json!({}), PROBE_TIMEOUT)
        .await
        .map_err(|e| e.to_string())?;
    Ok(cdp)
}

/// How a page ended, and whether it locked the renderer up (for the breaker).
struct PageEnd {
    outcome: PageOutcome,
    lockup: bool,
    /// The renderer itself was unavailable (the browser or its proxy): no fault of the page,
    /// which goes back to the queue.
    unavailable: bool,
    /// The gateway confirmed its own resolver failing (its known-good names too) while this
    /// page's names were looked up: no fault of the page, which goes back (its give-back cap
    /// still bounds it) without counting toward its sample's breaker, and the queue pauses
    /// briefly instead of backing off more and more. A page's own unresolvable names are a page
    /// failure, told apart by the gateway.
    explained: bool,
}

fn failed(reason: impl Into<String>) -> PageEnd {
    PageEnd {
        outcome: PageOutcome::Failed {
            error: reason.into(),
        },
        lockup: false,
        unavailable: false,
        explained: false,
    }
}

fn lockup(reason: impl Into<String>) -> PageEnd {
    PageEnd {
        lockup: true,
        ..failed(reason)
    }
}

fn unavailable(detail: impl std::fmt::Display) -> PageEnd {
    tracing::warn!(%detail, "render: the renderer was unavailable");
    PageEnd {
        unavailable: true,
        ..failed("The renderer was unavailable")
    }
}

/// The site's access settings, kept per sample for a minute so each page does not prove the
/// site's owner again (a change of verification is seen within a minute).
struct AccessCache {
    entries: HashMap<Uuid, (Instant, Access)>,
}

impl AccessCache {
    const TTL: Duration = Duration::from_secs(60);

    async fn get(
        &mut self,
        pool: &PgPool,
        key: Option<&AccessKey>,
        page: &ClaimedPage,
        start: &Url,
        policy: AddressPolicy,
    ) -> Access {
        if let Some((at, a)) = self.entries.get(&page.sample_id)
            && at.elapsed() < Self::TTL
        {
            return a.clone();
        }
        let access = crate::worker::access::for_crawl(pool, key, page.site_id, start, policy).await;
        if self.entries.len() >= 64 {
            self.entries.retain(|_, (at, _)| at.elapsed() < Self::TTL);
            if self.entries.len() >= 64 {
                self.entries.clear();
            }
        }
        self.entries
            .insert(page.sample_id, (Instant::now(), access.clone()));
        access
    }
}

/// A rendering page whose worker stopped heartbeating this long ago is queued again (once).
pub const STALE_AFTER: Duration = Duration::from_secs(60);
/// How often [`render_sweep`] runs.
const SWEEP_EVERY: Duration = Duration::from_secs(30);

/// Queues again the pages of workers that died, and ends samples not finished in time.
/// Started only when the feature is on.
pub async fn render_sweep(pool: PgPool, shutdown: CancellationToken) {
    loop {
        tokio::select! {
            () = tokio::time::sleep(SWEEP_EVERY) => {}
            () = shutdown.cancelled() => return,
        }
        match store::requeue_stale(&pool, STALE_AFTER).await {
            Ok(0) => {}
            Ok(n) => tracing::warn!(count = n, "render: requeued or failed stale page(s)"),
            Err(e) => tracing::error!(error = %e, "render: stale sweep failed"),
        }
        match store::expire_queued(&pool).await {
            Ok(0) => {}
            Ok(n) => tracing::warn!(count = n, "render: expired sample(s)"),
            Err(e) => tracing::error!(error = %e, "render: expiry sweep failed"),
        }
    }
}

/// Starts the render loop and its sweep when the feature is on; nothing otherwise.
pub fn spawn(
    pool: &PgPool,
    worker_id: &str,
    settings: &crate::worker::WorkerSettings,
    policy: AddressPolicy,
    shutdown: &CancellationToken,
) -> Vec<tokio::task::JoinHandle<()>> {
    let Some(render) = settings.render.clone() else {
        return Vec::new();
    };
    tracing::info!(
        relay = %format!("{}:{}", render.cdp.host_str().unwrap_or(""), render.cdp.port_or_known_default().unwrap_or(0)),
        "rendered sample on"
    );
    vec![
        tokio::spawn(render_loop(
            pool.clone(),
            format!("{worker_id}-render"),
            render,
            settings.access_key.clone(),
            policy,
            shutdown.clone(),
        )),
        tokio::spawn(render_sweep(pool.clone(), shutdown.clone())),
    ]
}

/// What one turn of the render loop did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// Nothing was queued.
    Idle,
    /// A page was rendered or failed, and stored.
    Rendered,
    /// The browser did not answer: the page went back to the queue.
    Unavailable,
    /// The page was no longer this worker's, or the worker is shutting down.
    Dropped,
    /// The gateway's resolver is in trouble (confirmed by its own probes): the page went back
    /// and the queue pauses for [`RESOLVER_PAUSE`], without the growing backoff.
    Paused,
}

/// How long the loop pauses when the gateway reports its resolver in trouble.
pub const RESOLVER_PAUSE: Duration = Duration::from_secs(15);

/// What the loop keeps from one page to the next: only a cache. Anything that must hold across
/// workers and restarts (the breaker, a page's unavailable count) is kept in the database.
pub struct RenderState {
    access: AccessCache,
}

impl Default for RenderState {
    fn default() -> RenderState {
        RenderState {
            access: AccessCache {
                entries: HashMap::new(),
            },
        }
    }
}

/// One turn of the render loop: claims one page and renders it (see the module doc).
pub async fn render_once(
    state: &mut RenderState,
    pool: &PgPool,
    worker_id: &str,
    settings: &RenderSettings,
    access_key: Option<&AccessKey>,
    policy: AddressPolicy,
    shutdown: &CancellationToken,
) -> Result<Step, sqlx::Error> {
    let Some(page) = store::claim(pool, worker_id, 1).await? else {
        return Ok(Step::Idle);
    };
    // A plan that no longer includes the sample (a downgrade since it was queued): this page and
    // the rest are skipped. A plan this build doesn't know is no reason to stop.
    let plan = match store::sample_plan(pool, page.sample_id).await {
        Ok(p) => p,
        Err(e) => {
            // Back to the queue as it was: a passing database error is no fault of the page.
            let _ = store::unclaim(pool, page.sample_id, page.n, worker_id).await;
            return Err(e);
        }
    };
    let stop = match plan {
        store::SamplePlan::Plan(p) => codoseo_core::plan::PlanLimits::for_plan(p).render_pages == 0,
        store::SamplePlan::Unknown => {
            tracing::warn!(sample = %page.sample_id, "render: unknown plan; rendering on");
            false
        }
        store::SamplePlan::Gone => true,
    };
    if stop {
        store::stop_at(pool, page.sample_id, page.n, worker_id, store::PLAN_REASON).await?;
        return Ok(Step::Rendered);
    }
    // A fresh browser (a new process, an empty profile) before every page: the browser is shared
    // by every worker, so no worker knows what the last page in it was, and nothing one page
    // (or account) left in it may meet the next. No fresh browser, no render.
    {
        let asked = Instant::now();
        let recycled = tokio::select! {
            r = codoseo_render::cdp::recycle(&settings.cdp, &settings.relay_token, RECYCLE_TIMEOUT) => r,
            () = heartbeat(pool, &page, worker_id) => return Ok(Step::Dropped),
            () = shutdown.cancelled() => {
                let _ = store::unclaim(pool, page.sample_id, page.n, worker_id).await;
                return Ok(Step::Dropped);
            }
        };
        match recycled {
            Ok(()) => {
                tracing::info!(
                    ms = asked.elapsed().as_millis() as u64,
                    "render: fresh browser"
                );
            }
            Err(e) => {
                // No fresh browser: the page goes back unchanged and uncounted while the loop
                // backs off, as when the browser doesn't answer.
                tracing::warn!(error = %e, "render: the browser could not be recycled");
                store::unclaim(pool, page.sample_id, page.n, worker_id).await?;
                return Ok(Step::Unavailable);
            }
        }
    }
    let cdp = match connect(settings).await {
        Ok(c) => c,
        Err(e) => {
            // The browser is down or busy: no fault of the page, which goes back unchanged and
            // uncounted while the loop backs off.
            tracing::warn!(error = %e, "render: the browser did not answer");
            store::unclaim(pool, page.sample_id, page.n, worker_id).await?;
            return Ok(Step::Unavailable);
        }
    };
    let started = Instant::now();
    // The page in its own bounded, panic-proof turn: a page that takes too long, or makes the
    // extractor or the comparison panic, ends as a failed page and the loop goes on.
    let work = async {
        let run = std::panic::AssertUnwindSafe(render_one(
            pool, settings, &cdp, &page, state, access_key, policy,
        ));
        match tokio::time::timeout(
            settings.page_deadline,
            futures_util::FutureExt::catch_unwind(run),
        )
        .await
        {
            Ok(Ok(end)) => end,
            Ok(Err(_)) => {
                tracing::error!(sample = %page.sample_id, n = page.n, "render: the page made the renderer panic");
                failed("The page could not be read")
            }
            Err(_) => lockup("The page took too long to fetch and render"),
        }
    };
    let end = tokio::select! {
        end = work => end,
        // The page is no longer ours (queued again after a stale heartbeat).
        () = heartbeat(pool, &page, worker_id) => return Ok(Step::Dropped),
        () = shutdown.cancelled() => {
            // Back to the queue as it was, for the next worker.
            let _ = store::unclaim(pool, page.sample_id, page.n, worker_id).await;
            return Ok(Step::Dropped);
        }
    };
    if end.unavailable {
        let given = store::give_back(pool, page.sample_id, page.n, worker_id).await?;
        if end.explained {
            return Ok(match given {
                store::GiveBack::Queued => Step::Paused,
                store::GiveBack::Failed | store::GiveBack::Gone => Step::Rendered,
            });
        }
        return Ok(match given {
            // Back in the queue: the loop backs off before the browser is tried again.
            store::GiveBack::Queued => Step::Unavailable,
            // Failed for good, or no longer ours: no reason to wait longer next time.
            store::GiveBack::Failed | store::GiveBack::Gone => Step::Rendered,
        });
    }
    tracing::info!(
        sample = %page.sample_id,
        n = page.n,
        ms = started.elapsed().as_millis() as u64,
        failed = matches!(end.outcome, PageOutcome::Failed { .. }),
        "render: page done"
    );
    store::finish(pool, page.sample_id, page.n, worker_id, &end.outcome).await?;
    if end.lockup {
        // Counted with the sample, so every worker (and a restarted one) counts the same.
        if store::add_lockup(pool, page.sample_id).await? >= BREAKER_LOCKUPS {
            tracing::warn!(sample = %page.sample_id, "render: stopping the sample after repeated lockups");
            store::stop(pool, page.sample_id, store::STOPPED_REASON).await?;
        }
    }
    if cdp.is_closed() {
        // The context could not be disposed, or the connection broke: the next page waits
        // for the browser to answer again (its probe), after a short pause.
        tracing::warn!("render: the browser is unhealthy after this page");
        return Ok(Step::Unavailable);
    }
    Ok(Step::Rendered)
}

/// Keeps the claimed page's heartbeat going; returns once the page is no longer this worker's
/// (queued again after a stale heartbeat, or finished).
async fn heartbeat(pool: &PgPool, page: &ClaimedPage, worker_id: &str) {
    loop {
        tokio::time::sleep(HEARTBEAT).await;
        if let Ok(false) = store::heartbeat(pool, page.sample_id, page.n, worker_id).await {
            return;
        }
    }
}

/// Renders queued pages until `shutdown`: the sibling of the crawl loop, started only when the
/// feature is on.
pub async fn render_loop(
    pool: PgPool,
    worker_id: String,
    settings: Arc<RenderSettings>,
    access_key: Option<AccessKey>,
    policy: AddressPolicy,
    shutdown: CancellationToken,
) {
    let mut state = RenderState::default();
    let mut backoff = BACKOFF_START;
    loop {
        if shutdown.is_cancelled() {
            return;
        }
        let pause = match render_once(
            &mut state,
            &pool,
            &worker_id,
            &settings,
            access_key.as_ref(),
            policy,
            &shutdown,
        )
        .await
        {
            Ok(Step::Rendered) => {
                backoff = BACKOFF_START;
                continue;
            }
            Ok(Step::Dropped) => continue,
            Ok(Step::Idle) => IDLE_POLL,
            Ok(Step::Paused) => {
                tracing::warn!(pause = ?RESOLVER_PAUSE, "render: the gateway's resolver is in trouble; pausing");
                RESOLVER_PAUSE
            }
            Ok(Step::Unavailable) => {
                let pause = backoff;
                backoff = (backoff * 2).min(BACKOFF_MAX);
                tracing::warn!(?pause, "render: backing off");
                pause
            }
            Err(e) => {
                tracing::warn!(error = %e, "render: the queue could not be read");
                IDLE_POLL * 5
            }
        };
        tokio::select! {
            () = tokio::time::sleep(pause) => {}
            () = shutdown.cancelled() => return,
        }
    }
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Renders one claimed page and compares it with its HTML as served.
async fn render_one(
    pool: &PgPool,
    settings: &RenderSettings,
    cdp: &Cdp,
    page: &ClaimedPage,
    state: &mut RenderState,
    access_key: Option<&AccessKey>,
    policy: AddressPolicy,
) -> PageEnd {
    let Ok(url) = Url::parse(&page.url) else {
        return failed("The address could not be read");
    };
    let site: Option<(String, serde_json::Value)> =
        match sqlx::query_as("SELECT start_url, crawl_settings FROM sites WHERE id = $1")
            .bind(page.site_id)
            .fetch_optional(pool)
            .await
        {
            Ok(s) => s,
            Err(_) => return failed("The site could not be read"),
        };
    let Some((start, crawl_settings)) = site else {
        return failed("The site no longer exists");
    };
    let Ok(start) = Url::parse(&start) else {
        return failed("The site's address could not be read");
    };
    let site_access = state
        .access
        .get(pool, access_key, page, &start, policy)
        .await;
    let scope = AccessScope::new(
        &start,
        crate::worker::run::site_settings(&crawl_settings).subdomains,
    );
    // robots.txt as the crawl read it, checked again now.
    let robots_body = match store::crawl_robots(pool, page.site_id, page.crawl_id).await {
        Ok(store::CrawlRobots::Read(status, body)) => Some((status, body)),
        // The crawl read no robots.txt: nothing is disallowed.
        Ok(store::CrawlRobots::None) => None,
        Err(e) => {
            tracing::warn!(error = %e, "render: robots.txt could not be read");
            return failed("robots.txt could not be checked");
        }
    };
    let robots = |ignore: bool| {
        robots_body.as_ref().map(|(status, body)| {
            RobotsRules::from_response(*status, body.as_bytes(), ROBOTS_AGENT).ignoring(ignore)
        })
    };
    if robots(false).is_some_and(|r| !r.allowed(url.as_str())) {
        return failed("robots.txt now disallows this page");
    }

    // The page as served, through the crawler's own guarded fetcher.
    let fetch_access = match FetchAccess::new(&site_access, scope.clone()) {
        Ok(a) => a.map(Arc::new),
        Err(_) => None,
    };
    let fetcher = Fetcher::new(FetcherConfig {
        // The raw fetch is the crawler's own request, signed as CodoSEObot from the hosted
        // service; only the headless browser has a name of its own.
        user_agent: codoseo_crawler::fetch::process_user_agent().to_owned(),
        max_body_bytes: RAW_BYTES,
        access: fetch_access,
        request_timeout: RAW_TIMEOUT,
        max_redirects: RAW_REDIRECTS,
        ..FetcherConfig::new(policy)
    });
    let Ok(fetcher) = fetcher else {
        return failed("The page could not be fetched");
    };
    let raw = match fetcher.fetch(&url).await {
        Ok(r) => r,
        Err(e) => {
            tracing::info!(error = %e, "render: the raw fetch failed");
            return match e {
                FetchError::Timeout => lockup("The page did not answer in time"),
                FetchError::Blocked(_) => {
                    failed("The page leads to an address the renderer doesn't reach")
                }
                FetchError::TooManyRedirects { .. }
                | FetchError::RedirectLoop { .. }
                | FetchError::InvalidRedirect { .. }
                | FetchError::RedirectTooLong { .. } => {
                    failed("The page redirects too many times or in a loop")
                }
                _ => failed("The page could not be reached"),
            };
        }
    };
    let Some(raw_body) = raw.body.filter(|_| (200..300).contains(&raw.status)) else {
        return failed(format!(
            "The page answered {} when fetched directly, not an HTML page",
            raw.status
        ));
    };
    let raw_ex = extract(&raw.final_url, raw.content_type.as_deref(), &raw_body);
    let raw_bytes = raw_body.len() as u64;
    drop(raw_body);

    // The proxy credential for this page alone.
    let claims = Claims {
        page: format!("{}-{}-{}", page.sample_id.simple(), page.n, page.attempt),
        expires: now_secs() + PAGE_DEADLINE.as_secs() + 10,
        max_bytes: PAGE_BYTES,
        max_conns: PAGE_CONNECTIONS,
        port: start
            .port()
            .and_then(|p| ExtraPort::new(p, start.host_str().unwrap_or(""))),
    };
    let (user, pass) = settings.keys.sign(&claims);
    let mut opts = RenderOptions::new(url.clone(), settings.proxy.clone(), user, pass);
    opts.site = SiteRequests::new(&site_access, scope, robots(false));
    let rendered = match render(cdp, &opts).await {
        Ok(r) => r,
        Err(e) => {
            tracing::info!(error = %e, "render: the render failed");
            if at_the_proxy(&e) {
                // The browser can't say why (every refused CONNECT reads the same): the gateway
                // can.
                let key = codoseo_render::report::key(&claims.page, claims.expires);
                return proxy_outcome(
                    codoseo_render::cdp::page_report(
                        &settings.cdp,
                        &settings.relay_token,
                        &key,
                        PROBE_TIMEOUT,
                    )
                    .await,
                    &e,
                );
            }
            if infrastructure(&e) {
                return unavailable(e);
            }
            let locked = locked_up(&e);
            let reason = plain_reason(&e);
            return if locked {
                lockup(reason)
            } else {
                failed(reason)
            };
        }
    };
    let final_url = Url::parse(&rendered.final_url).unwrap_or_else(|_| url.clone());
    let rendered_ex = extract(&final_url, Some("text/html"), rendered.html.as_bytes());
    drop(rendered.html);
    let result = compare(&Pair {
        url: &url,
        raw: &raw_ex,
        raw_bytes,
        rendered: &rendered_ex,
        stats: rendered.stats,
    });
    PageEnd {
        outcome: PageOutcome::Done {
            findings: result.findings.clone(),
            result: result.to_json(),
        },
        lockup: false,
        unavailable: false,
        explained: false,
    }
}

/// Whether a render failed because the renderer itself was unavailable, not because of the
/// page: only a render the browser could not set up before the page was asked for. Once the
/// page is asked for, the connection closing or the browser failing may be the page's doing (it
/// can crash the browser on purpose), so that counts against the page and its sample instead
/// ([`locked_up`]); a navigation that failed at the proxy is told apart by the gateway
/// ([`proxy_outcome`]).
fn infrastructure(e: &RenderError) -> bool {
    matches!(e, RenderError::Setup(_))
}

/// Whether the page's navigation failed at the gateway's proxy. Chromium reports every non-2xx
/// answer to a `CONNECT` as `ERR_TUNNEL_CONNECTION_FAILED`: the gateway refusing a private
/// address (a hostile page can redirect its navigation to one), the page's server being dead,
/// and the gateway failing all look the same from here.
fn at_the_proxy(e: &RenderError) -> bool {
    matches!(e, RenderError::Navigation(text)
        if text.contains("ERR_PROXY")
            || text.contains("ERR_TUNNEL_CONNECTION_FAILED")
            || text.contains("ERR_NO_SUPPORTED_PROXIES")
            || text.contains("ERR_MANDATORY_PROXY_CONFIGURATION_FAILED"))
}

/// How a navigation that failed at the proxy ends, from what the gateway saw of the page: its
/// server dead or silent is a lockup (it held the slot), a refusal of the gateway's rules is
/// the page's failure (a name that does not exist included), and anything else (nothing seen,
/// the gateway out of slots, its resolver failing, or the gateway not answering) is the
/// renderer being unavailable.
fn proxy_outcome(
    report: Result<codoseo_render::report::PageReport, codoseo_render::cdp::CdpError>,
    e: &RenderError,
) -> PageEnd {
    match report {
        Err(why) => unavailable(format!("{e}; the gateway could not say why: {why}")),
        Ok(r) if r.timed_out > 0 => lockup("The page's server did not answer in time"),
        Ok(r) if r.unreachable > 0 => lockup("The page's server could not be reached"),
        Ok(r) if r.refused > 0 => failed("The page leads to an address the renderer doesn't reach"),
        Ok(r) if r.lookup_failed > 0 => PageEnd {
            explained: true,
            ..unavailable(format!("{e}; the gateway's resolver failed"))
        },
        Ok(_) => unavailable(e),
    }
}

/// Whether a failed render locked the renderer up (for the breaker): it ran out of time, sent
/// too much, crashed its page, kept the browser too busy to answer, or lost the browser once the
/// page was asked for.
fn locked_up(e: &RenderError) -> bool {
    use codoseo_render::cdp::CdpError;
    matches!(
        e,
        RenderError::Timeout
            | RenderError::Crashed
            | RenderError::Flooded
            | RenderError::Cdp(CdpError::Timeout(_) | CdpError::Closed)
    )
}

/// A render error as the audit shows it: one of a few plain reasons (the detail goes to the
/// logs).
fn plain_reason(e: &RenderError) -> String {
    match e {
        RenderError::Timeout => "The page took longer than 30 seconds to render",
        RenderError::Crashed => "The page crashed the renderer",
        RenderError::Flooded => "The page sent the renderer more than it reads",
        RenderError::Cdp(codoseo_render::cdp::CdpError::Timeout(_)) => {
            "The page kept the renderer too busy to answer"
        }
        RenderError::Navigation(_) => "The page did not load in the browser",
        RenderError::Snapshot(_) => "The rendered page could not be read",
        RenderError::Cdp(codoseo_render::cdp::CdpError::Closed) => {
            "The browser closed while rendering the page"
        }
        RenderError::Cdp(_) => "The page could not be rendered",
        RenderError::Setup(_) => "The renderer was unavailable",
    }
    .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        move |k| map.get(k).cloned()
    }

    #[test]
    fn the_feature_is_off_without_its_url() {
        assert!(RenderSettings::from_vars(vars(&[])).unwrap().is_none());
        assert!(
            RenderSettings::from_vars(vars(&[("CODOSEO_RENDER_CDP_URL", "  ")]))
                .unwrap()
                .is_none()
        );
        let token = "t".repeat(40);
        // Set, but not all of it: an error (the worker then runs with the feature off).
        assert!(
            RenderSettings::from_vars(vars(&[("CODOSEO_RENDER_CDP_URL", "ws://gw:9223")])).is_err()
        );
        assert!(
            RenderSettings::from_vars(vars(&[
                ("CODOSEO_RENDER_CDP_URL", "http://gw:9223"),
                ("CODOSEO_RENDER_TOKEN", &token),
                ("CODOSEO_RENDER_PROXY", "http://gw:3128"),
            ]))
            .is_err()
        );
        let s = RenderSettings::from_vars(vars(&[
            ("CODOSEO_RENDER_CDP_URL", "ws://gw:9223"),
            ("CODOSEO_RENDER_TOKEN", &token),
            ("CODOSEO_RENDER_PROXY", "http://gw:3128"),
        ]))
        .unwrap()
        .unwrap();
        assert_eq!(s.proxy, "http://gw:3128");
        assert_eq!(s.relay_token, s.keys.relay_token());
        // Debug shows no secret.
        assert!(!format!("{s:?}").contains(&s.relay_token));
    }

    #[test]
    fn infrastructure_failures_are_told_from_the_pages_own() {
        use codoseo_render::cdp::CdpError;
        for e in [
            RenderError::Setup(CdpError::Closed),
            RenderError::Setup(CdpError::Busy),
            RenderError::Setup(CdpError::Protocol {
                method: "Target.createBrowserContext".into(),
                message: "x".into(),
            }),
        ] {
            assert!(infrastructure(&e), "{e}");
            assert!(!locked_up(&e), "{e}");
        }
        // Once the page is asked for, the browser going away may be the page's doing: a lockup.
        for e in [
            RenderError::Timeout,
            RenderError::Crashed,
            RenderError::Flooded,
            RenderError::Cdp(CdpError::Closed),
            RenderError::Cdp(CdpError::Timeout("Page.navigate".into())),
        ] {
            assert!(!infrastructure(&e), "{e}");
            assert!(locked_up(&e), "{e}");
        }
        // The page's own failures: neither.
        for e in [
            RenderError::Cdp(CdpError::Protocol {
                method: "Runtime.evaluate".into(),
                message: "x".into(),
            }),
            RenderError::Navigation("net::ERR_NAME_NOT_RESOLVED".into()),
            RenderError::Snapshot("the page's scripts never yielded".into()),
        ] {
            assert!(!infrastructure(&e), "{e}");
            assert!(!locked_up(&e), "{e}");
        }
    }

    #[test]
    fn a_navigation_failed_at_the_proxy_is_explained_by_the_gateway() {
        use codoseo_render::cdp::CdpError;
        use codoseo_render::report::PageReport;
        let e = RenderError::Navigation("net::ERR_TUNNEL_CONNECTION_FAILED".into());
        assert!(at_the_proxy(&e));
        assert!(at_the_proxy(&RenderError::Navigation(
            "net::ERR_PROXY_CONNECTION_FAILED".into()
        )));
        assert!(!at_the_proxy(&RenderError::Navigation(
            "net::ERR_NAME_NOT_RESOLVED".into()
        )));
        let end = |r: PageReport| proxy_outcome(Ok(r), &e);
        let refused = end(PageReport {
            refused: 1,
            ..PageReport::default()
        });
        assert!(!refused.unavailable && !refused.lockup);
        for r in [
            PageReport {
                timed_out: 1,
                ..PageReport::default()
            },
            PageReport {
                unreachable: 2,
                refused: 1,
                ..PageReport::default()
            },
        ] {
            let x = end(r);
            assert!(x.lockup && !x.unavailable, "{r:?}");
        }
        for r in [
            PageReport::default(),
            PageReport {
                busy: 1,
                ..PageReport::default()
            },
        ] {
            assert!(end(r).unavailable, "{r:?}");
            assert!(!end(r).explained, "{r:?}");
        }
        assert!(proxy_outcome(Err(CdpError::Connect("refused".into())), &e).unavailable);
        // The gateway's resolver failing (its known-good names too): given back, explained, so a
        // short pause instead of the growing backoff, and not counted toward the breaker.
        let x = end(PageReport {
            lookup_failed: 2,
            ..PageReport::default()
        });
        assert!(x.unavailable && x.explained);
    }

    #[test]
    fn render_errors_read_plainly() {
        assert_eq!(
            plain_reason(&RenderError::Timeout),
            "The page took longer than 30 seconds to render"
        );
        for e in [
            RenderError::Crashed,
            RenderError::Flooded,
            RenderError::Navigation("net::ERR_NAME_NOT_RESOLVED".into()),
        ] {
            let r = plain_reason(&e);
            assert!(r.chars().count() <= 200 && !r.contains('\u{2014}'), "{r}");
            // No raw browser error reaches the customer.
            assert!(!r.contains("ERR_"), "{r}");
        }
    }
}
