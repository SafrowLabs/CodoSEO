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
//!    never queued again by the loop (only the store's dead-worker sweep, once).
//!
//! Each sample has a circuit breaker: after [`BREAKER_LOCKUPS`] pages that timed out or
//! crashed the renderer, the rest of the sample is skipped and its summary says why. A render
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
use codoseo_crawler::fetch::{FetchAccess, Fetcher, FetcherConfig};
use codoseo_crawler::robots::{ROBOTS_AGENT, RobotsRules};
use codoseo_notify::AccessKey;
use codoseo_render::cdp::Cdp;
use codoseo_render::renderer::{
    RenderError, RenderOptions, SiteRequests, default_user_agent, render,
};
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
pub const BREAKER_LOCKUPS: u32 = 3;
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
    match store::enqueue(pool, crawl_id, tier, &urls).await {
        Ok(Some(id)) => {
            tracing::info!(sample = %id, pages = urls.len(), "rendered sample queued");
        }
        Ok(None) => {}
        Err(e) => tracing::warn!(error = %e, "could not queue the rendered sample"),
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
}

fn failed(reason: impl Into<String>) -> PageEnd {
    PageEnd {
        outcome: PageOutcome::Failed {
            error: reason.into(),
        },
        lockup: false,
    }
}

/// The site's access settings, kept per sample for a while so each page does not prove the
/// site's owner again.
struct AccessCache {
    entries: HashMap<Uuid, (Instant, Access)>,
}

impl AccessCache {
    const TTL: Duration = Duration::from_secs(600);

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
    tracing::info!(relay = %render.cdp, "rendered sample on");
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
}

/// What the loop keeps from one page to the next.
pub struct RenderState {
    lockups: HashMap<Uuid, u32>,
    access: AccessCache,
}

impl Default for RenderState {
    fn default() -> RenderState {
        RenderState {
            lockups: HashMap::new(),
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
    let cdp = match connect(settings).await {
        Ok(c) => c,
        Err(e) => {
            // The browser is down or busy: no fault of the page.
            tracing::warn!(error = %e, "render: the browser did not answer");
            store::unclaim(pool, page.sample_id, page.n, worker_id).await?;
            return Ok(Step::Unavailable);
        }
    };
    let started = Instant::now();
    let work = render_one(
        pool,
        settings,
        &cdp,
        &page,
        &mut state.access,
        access_key,
        policy,
    );
    let beat = async {
        loop {
            tokio::time::sleep(HEARTBEAT).await;
            if let Ok(false) = store::heartbeat(pool, page.sample_id, page.n, worker_id).await {
                return;
            }
        }
    };
    let end = tokio::select! {
        end = work => end,
        // The page is no longer ours (queued again after a stale heartbeat).
        () = beat => return Ok(Step::Dropped),
        // Left running: the stale sweep queues it again.
        () = shutdown.cancelled() => return Ok(Step::Dropped),
    };
    tracing::info!(
        sample = %page.sample_id,
        n = page.n,
        ms = started.elapsed().as_millis() as u64,
        failed = matches!(end.outcome, PageOutcome::Failed { .. }),
        "render: page done"
    );
    store::finish(pool, page.sample_id, page.n, worker_id, &end.outcome).await?;
    if end.lockup {
        let n = state.lockups.entry(page.sample_id).or_insert(0);
        *n += 1;
        if *n >= BREAKER_LOCKUPS {
            tracing::warn!(sample = %page.sample_id, "render: stopping the sample after repeated lockups");
            store::stop(pool, page.sample_id).await?;
        }
        if state.lockups.len() > 256 {
            state.lockups.clear();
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
    access: &mut AccessCache,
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
    let site_access = access.get(pool, access_key, page, &start, policy).await;
    let scope = AccessScope::new(
        &start,
        crate::worker::run::site_settings(&crawl_settings).subdomains,
    );
    // robots.txt as the crawl read it, checked again now.
    let robots_body = store::crawl_robots(pool, page.crawl_id)
        .await
        .ok()
        .flatten();
    let robots = |ignore: bool| {
        robots_body.as_ref().map(|(status, body)| {
            RobotsRules::from_response(*status, body.as_bytes(), ROBOTS_AGENT).ignoring(ignore)
        })
    };
    if robots(site_access.ignore_robots).is_some_and(|r| !r.allowed(url.as_str())) {
        return failed("robots.txt now disallows this page");
    }

    // The page as served, through the crawler's own guarded fetcher.
    let fetch_access = match FetchAccess::new(&site_access, scope.clone()) {
        Ok(a) => a.map(Arc::new),
        Err(_) => None,
    };
    let fetcher = Fetcher::new(FetcherConfig {
        user_agent: default_user_agent(),
        max_body_bytes: RAW_BYTES,
        access: fetch_access,
        ..FetcherConfig::new(policy)
    });
    let Ok(fetcher) = fetcher else {
        return failed("The page could not be fetched");
    };
    let raw = match fetcher.fetch(&url).await {
        Ok(r) => r,
        Err(e) => {
            return failed(
                format!("The page could not be fetched directly: {e}")
                    .chars()
                    .take(store::MAX_ERROR_CHARS)
                    .collect::<String>(),
            );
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
        expires: now_secs() + 90,
        max_bytes: PAGE_BYTES,
        max_conns: PAGE_CONNECTIONS,
        port: start
            .port()
            .and_then(|p| ExtraPort::new(p, start.host_str().unwrap_or(""))),
    };
    let (user, pass) = settings.keys.sign(&claims);
    let mut opts = RenderOptions::new(url.clone(), settings.proxy.clone(), user, pass);
    opts.site = SiteRequests::new(&site_access, scope, robots(site_access.ignore_robots));
    let rendered = match render(cdp, &opts).await {
        Ok(r) => r,
        Err(e) => {
            let lockup = matches!(
                e,
                RenderError::Timeout | RenderError::Crashed | RenderError::Flooded
            ) || matches!(
                e,
                RenderError::Cdp(codoseo_render::cdp::CdpError::Timeout(_))
            );
            return PageEnd {
                outcome: PageOutcome::Failed {
                    error: plain_reason(&e),
                },
                lockup,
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
    }
}

/// A render error as the audit shows it.
fn plain_reason(e: &RenderError) -> String {
    match e {
        RenderError::Timeout => "The page took longer than 30 seconds to render".to_owned(),
        RenderError::Crashed => "The page crashed the renderer".to_owned(),
        RenderError::Flooded => "The page sent the renderer more than it reads".to_owned(),
        RenderError::Cdp(codoseo_render::cdp::CdpError::Timeout(_)) => {
            "The page kept the renderer too busy to answer".to_owned()
        }
        other => other.message(),
    }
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
        }
    }
}
