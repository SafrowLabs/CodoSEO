//! The crawl orchestrator: preflight, then a bounded, polite crawl one depth level at a
//! time, ending in a [`CrawlOutput`].
//!
//! Every request goes through one [`Limiter`]. A level starts only when every fetch of
//! the previous one has finished, so depth is exact even with parallel connections.
//! Pages found only in sitemaps come after link exploration, with no depth.
//!
//! The site's crawl settings ([`CrawlConfig::settings`]) narrow what is fetched: URLs their
//! include and exclude lists keep out and links past their click depth are never queued, so they
//! cost no request and no place under the page cap; they are counted in
//! [`CrawlOutput::skipped_by_settings`]. The start address is always fetched. With subdomains in
//! scope, each other host's robots.txt is read before its first page.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use codoseo_core::access::AccessScope;
use codoseo_core::crawl::{CrawlConfig, Politeness, RobotsFile, SitemapSummary};
use codoseo_core::crawl_settings::CrawlSettings;
use codoseo_core::output::{
    CrawlOutput, Dropped, Edge, LinkGraph, LiveFiles, LivePhase, MAX_EDGES_PER_PAGE, OutboundKind,
    OutboundReport, PastCap, Progress, RobotsIgnored, SiteSignals, StopReason, StructuredItems,
};
use codoseo_core::page::{Indexability, PageRecord};
use codoseo_core::sitemap::SitemapFile;
use codoseo_core::url::{MAX_URL_LEN, normalize, too_long, url_hash};
use futures_util::StreamExt;
use futures_util::stream::FuturesUnordered;
use tokio::sync::Semaphore;
use tokio::time::{Instant, sleep_until, timeout_at};
use url::Url;

use crate::fetch::{FetchAccess, FetchError, FetchResult, Fetcher, FetcherConfig, HaltKind};
use crate::frontier::{Frontier, Queued};
use crate::icon::fetch_icon;
use crate::llms::{LinkCheck, check_links, fetch_llms_txt};
use crate::markdown::fetch_markdown;
use crate::outbound::{self, Targets};
use crate::politeness::{Limiter, retry_after_of, unsupported_delay};
use crate::preflight::{
    AUTH_REJECTED_MSG, BLOCKED_MSG, LOGIN_MSG, Preflight, fetch_tdmrep, origin_of, preflight,
};
use crate::record::{self, Built};
use crate::robots::{RobotsRules, fetch_robots};
use crate::scope::SiteScope;

/// What one entry of a hash set or map of the crawl costs beyond its own data, near enough.
const HASH_ENTRY: usize = 16;

/// The longest error text kept as a stop reason, in bytes.
pub(crate) const MAX_ERROR_TEXT: usize = 1000;
/// URLs kept out by the crawl settings are remembered up to this many, so a faceted shop's
/// endless filter links can't grow the set without bound; past it, each new one is counted once
/// per sighting (the count is then at least the true number).
const MAX_SKIPPED_TRACKED: usize = 200_000;

/// Why a crawl could not run at all. A crawl that ran and stopped early is a
/// `StopReason`, not an error.
#[derive(Debug, thiserror::Error)]
pub enum CrawlError {
    #[error("invalid start address: {0}")]
    InvalidStart(String),
    #[error("address not allowed: {0}")]
    AddressBlocked(String),
    #[error("could not set up the crawler: {0}")]
    Client(String),
}

/// A running crawl as a watcher sees it: the counters, the stage, what the site files gave,
/// and the pages recorded so far, in order.
pub struct Live<'a> {
    pub progress: Progress,
    pub phase: LivePhase,
    pub files: LiveFiles,
    pub pages: &'a [PageRecord],
    /// robots.txt as served, once it has been read; `None` before, and when it gave no
    /// response.
    pub robots: Option<&'a RobotsFile>,
}

/// Crawls `cfg.start_url` with its own in-flight cap of `politeness.max_in_flight`.
/// `on_progress` is called after each recorded page.
pub async fn crawl(
    cfg: CrawlConfig,
    on_progress: impl Fn(Progress) + Send + Sync,
) -> Result<CrawlOutput, CrawlError> {
    crawl_watched(cfg, |live: &Live<'_>| {
        if live.phase == LivePhase::Pages {
            on_progress(live.progress);
        }
    })
    .await
}

/// [`crawl`], with the stage, the site files and the pages recorded so far passed to `on_live`
/// too, so a caller can show the crawl as it runs.
pub async fn crawl_watched(
    cfg: CrawlConfig,
    on_live: impl Fn(&Live<'_>) + Send + Sync,
) -> Result<CrawlOutput, CrawlError> {
    let global = Arc::new(Semaphore::new(cfg.politeness.max_in_flight.max(1) as usize));
    crawl_shared(cfg, global, on_live).await
}

/// Crawls `cfg.start_url`, taking a slot of `global` for every request, so several
/// crawls can share one in-flight cap. `on_live` is called as each stage starts and after each
/// recorded page.
pub async fn crawl_shared(
    cfg: CrawlConfig,
    global: Arc<Semaphore>,
    on_live: impl Fn(&Live<'_>) + Send + Sync,
) -> Result<CrawlOutput, CrawlError> {
    let started = Instant::now();
    let start = valid_start(&cfg)?;
    let fetcher = fetcher_for(&cfg)?;
    let deadline = started + cfg.limits.max_duration;
    let limiter = Limiter::new(&cfg.politeness, None, global);
    // A stage with no page recorded yet.
    let on_phase = |phase: LivePhase, files: LiveFiles| {
        on_live(&Live {
            progress: Progress {
                pages_done: 0,
                queued: 0,
                failures: 0,
                depth: 0,
                elapsed_ms: elapsed_ms(started),
            },
            phase,
            files,
            pages: &[],
            robots: None,
        });
    };

    let Ok(pre) = timeout_at(
        deadline,
        preflight(&cfg, &fetcher, &limiter, deadline, &on_phase),
    )
    .await
    else {
        return Ok(CrawlOutput {
            origin: origin_of(&start),
            pages: Vec::new(),
            links: LinkGraph::default(),
            robots: None,
            sitemap: SitemapSummary::default(),
            sitemap_files: Vec::new(),
            stop: StopReason::TimeLimit,
            duration_ms: elapsed_ms(started),
            signals: SiteSignals::default(),
            outbound: OutboundReport::default(),
            skipped_by_settings: 0,
            robots_ignored: None,
            structured: Default::default(),
            urls_too_long: 0,
            past_cap: Default::default(),
            dropped: Default::default(),
            retained_bytes: 0,
        });
    };
    let Preflight {
        origin,
        start,
        rules,
        robots,
        sitemap_urls,
        sitemap_too_long,
        sitemap_seeds_dropped,
        sitemap,
        sitemap_files,
        mut signals,
        stop,
        mut files,
    } = pre?;
    limiter.set_crawl_delay(rules.crawl_delay());
    // A site asking for a longer delay than we keep to gets no more requests.
    let stop = stop.or_else(|| {
        unsupported_delay(&cfg.politeness, rules.crawl_delay()).map(StopReason::Blocked)
    });
    // After the crawl delay, so even this one extra request keeps to it.
    if stop.is_none() && cfg.site_signals {
        on_phase(LivePhase::LlmsTxt, files);
        signals.tdmrep = timeout_at(deadline, fetch_tdmrep(&fetcher, &limiter, &origin, &rules))
            .await
            .ok()
            .flatten();
        match fetch_llms_txt(&fetcher, &limiter, &origin, &rules, deadline).await {
            Ok(f) => {
                files.llms_txt = Some(f.status);
                signals.llms_txt = Some(f);
            }
            Err(skip) => signals.llms_txt_skipped = Some(skip),
        }
        // The page the start address settled on, and only when it answered: a site that failed
        // it gets no more requests.
        let home = start
            .as_ref()
            .and_then(|(_, r)| r.as_ref().ok())
            .map(|r| r.final_url.clone());
        if let Some(home) = home {
            signals.markdown = fetch_markdown(&fetcher, &limiter, &home, &rules, deadline).await;
        }
        if let Some(home) = start.as_ref().and_then(|(_, r)| r.as_ref().ok()) {
            signals.icon = fetch_icon(&fetcher, &limiter, home, &rules, deadline).await;
            // Only for a home page that answered: a site that is down has one problem, not four.
            if home.status < 400 {
                signals.home_variants = crate::variants::probe(&fetcher, &origin, deadline).await;
            }
        }
    }

    let mut run = Run::new(&cfg, &origin, rules, &sitemap_urls, started);
    run.stop = stop;
    // A refusal during preflight's extra requests (llms.txt, the icon) ends the crawl too.
    run.check_halt(&fetcher);
    run.too_long_untracked = sitemap_too_long;
    run.dropped.sitemap_seeds = sitemap_seeds_dropped;
    // The sitemaps' URLs are held for the whole crawl: they count against its allowance.
    run.grow(
        sitemap_urls
            .iter()
            .map(|u| u.as_str().len() + size_of::<Url>() + HASH_ENTRY)
            .sum::<usize>()
            + sitemap_files
                .iter()
                .flat_map(|f| &f.urls)
                .map(|u| u.capacity() + size_of::<String>())
                .sum::<usize>(),
    );
    // Before the start page's links are queued, so they can't take the reserved places.
    let scope = &run.scope;
    let extras: Vec<Url> = cfg
        .extra_seeds
        .iter()
        .filter_map(|u| normalize(u, u.as_str()))
        .filter(|u| scope.is_internal(u))
        .map(|u| scope.clean(u))
        .collect();
    let (extras, kept_out): (Vec<Url>, Vec<Url>) =
        extras.into_iter().partition(|u| run.settings.allows(u));
    for u in &kept_out {
        run.skip(u);
    }
    run.frontier.reserve(extras);
    let on_progress = |progress: Progress, pages: &[PageRecord]| {
        on_live(&Live {
            progress,
            phase: LivePhase::Pages,
            files,
            pages,
            robots: robots.as_ref(),
        });
    };
    if let Some((url, result)) = start {
        run.record_start(url, result);
        run.check_halt(&fetcher);
        on_progress(run.progress(0), &run.pages);
    }
    if run.stop.is_none() {
        run.crawl(&fetcher, &limiter, sitemap_urls, deadline, &on_progress)
            .await;
    }
    let targets = std::mem::take(&mut run.outbound);
    // What the checks after the crawl may request on the site: what robots.txt allows (each
    // host's own, with subdomains in scope) and the crawl settings don't exclude.
    let may_request = |u: &Url| run.may_fetch(u) && !run.settings.excludes(u);
    if let Some(llms) = signals.llms_txt.as_mut() {
        let check = LinkCheck {
            fetcher: &fetcher,
            limiter: &limiter,
            allowed: &may_request,
            origin: &origin,
            max_requests: cfg.limits.llms_link_checks,
            timeout: run.fetch_timeout,
            deadline,
            // A site that blocked or failed the crawl gets no more requests.
            may_request: run.ran_fully(),
        };
        check_links(llms, &run.pages, check).await;
    }
    // A site that blocked or failed the crawl gets no more requests, and what its few pages
    // point at says little.
    let outbound = if run.ran_fully() {
        let check = outbound::Check {
            fetcher: &fetcher,
            limiter: &limiter,
            allowed: &may_request,
            scope: &run.scope,
            max_checks: cfg.limits.outbound_checks,
            deadline,
            politeness: &cfg.politeness,
        };
        outbound::check(targets, check).await
    } else {
        OutboundReport::default()
    };
    Ok(run.finish(origin, robots, sitemap, sitemap_files, signals, outbound))
}

/// Fetches `cfg.start_url` once, without reading robots.txt, and returns the record of
/// the page it settles on, with every redirect hop in `redirect_chain`.
pub async fn inspect_page(cfg: &CrawlConfig) -> Result<PageRecord, CrawlError> {
    let url = valid_start(cfg)?;
    let fetcher = fetcher_for(cfg)?;
    match fetcher.fetch(&url).await {
        Err(FetchError::Blocked(msg)) => Err(CrawlError::AddressBlocked(msg)),
        res => Ok(inspected(&url, res)),
    }
}

/// The record of one page fetched on its own (see [`inspect_page`]): an error record when no
/// response arrived, else the page it settled on with every redirect hop in `redirect_chain`.
pub(crate) fn inspected(url: &Url, res: Result<FetchResult, FetchError>) -> PageRecord {
    let mut res = match res {
        Ok(res) => res,
        Err(e) => return record::from_error(url, Some(0), false, &e),
    };
    let chain = std::mem::take(&mut res.chain);
    let final_url =
        normalize(&res.final_url, res.final_url.as_str()).unwrap_or_else(|| res.final_url.clone());
    let scope = SiteScope::new(&final_url);
    // Without hops of its own, the response gives exactly one record.
    let built = record::from_fetch(&final_url, Some(0), |_| false, &res, &scope, |_| false);
    let mut rec = built
        .into_iter()
        .next()
        .expect("a final response always gives a record")
        .record;
    if !chain.is_empty() {
        rec.redirect_chain = chain.into_iter().map(|h| (h.status, h.url)).collect();
        rec.redirect_target = Some(final_url);
        rec.key_hash = rec.compute_key_hash();
    }
    rec
}

/// Runs only the preflight step with a fetcher and limiter built from `cfg`.
#[doc(hidden)]
pub async fn preflight_for_tests(cfg: CrawlConfig) -> Result<Preflight, CrawlError> {
    let fetcher = fetcher_for(&cfg)?;
    let limiter = Limiter::new(&cfg.politeness, None, Arc::new(Semaphore::new(64)));
    let deadline = Instant::now() + cfg.limits.max_duration.max(Duration::from_secs(1));
    preflight(&cfg, &fetcher, &limiter, deadline, &|_, _| {}).await
}

fn valid_start(cfg: &CrawlConfig) -> Result<Url, CrawlError> {
    normalize(&cfg.start_url, cfg.start_url.as_str())
        .ok_or_else(|| CrawlError::InvalidStart(cfg.start_url.to_string()))
}

/// The crawl's fetcher: a redirect to an address over [`MAX_URL_LEN`] ends the chain.
pub(crate) fn fetcher_for(cfg: &CrawlConfig) -> Result<Fetcher, CrawlError> {
    fetcher_with(cfg, Some(MAX_URL_LEN))
}

/// [`fetcher_for`], refusing redirects to addresses longer than `max_url_len`.
pub(crate) fn fetcher_with(
    cfg: &CrawlConfig,
    max_url_len: Option<usize>,
) -> Result<Fetcher, CrawlError> {
    let mut fetcher_cfg = FetcherConfig::new(cfg.address_policy);
    fetcher_cfg.max_url_len = max_url_len;
    fetcher_cfg.user_agent = cfg.user_agent.clone();
    fetcher_cfg.request_timeout = cfg.limits.request_timeout;
    fetcher_cfg.connect_timeout = fetcher_cfg.connect_timeout.min(cfg.limits.request_timeout);
    fetcher_cfg.max_redirects = cfg.limits.max_redirects;
    fetcher_cfg.max_body_bytes = cfg.limits.max_page_bytes;
    fetcher_cfg.access = access_for(cfg)?;
    Fetcher::new(fetcher_cfg).map_err(|e| CrawlError::Client(e.to_string()))
}

/// The site's access settings ready to send, scoped to the start host (with its subdomains when
/// the crawl settings take them in); `None` when they send nothing.
pub fn access_for(cfg: &CrawlConfig) -> Result<Option<Arc<FetchAccess>>, CrawlError> {
    let scope = AccessScope::new(&cfg.start_url, cfg.settings.subdomains);
    FetchAccess::new(&cfg.access, scope)
        .map(|a| a.map(Arc::new))
        .map_err(CrawlError::Client)
}

fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// One page fetch: wait for the limiter, then fetch within `limit` and the deadline.
async fn fetch_one(
    fetcher: &Fetcher,
    limiter: &Limiter,
    q: Queued,
    deadline: Instant,
    limit: Duration,
) -> (Queued, Result<FetchResult, FetchError>) {
    let _permit = limiter.acquire().await;
    let until = deadline.min(Instant::now() + limit);
    let res = timeout_at(until, fetcher.fetch(&q.url))
        .await
        .unwrap_or(Err(FetchError::Timeout));
    (q, res)
}

/// A link between two pages, kept by target hash until every page has its index.
struct PendingEdge {
    from: u32,
    to: u64,
    anchor: u32,
    nofollow: bool,
}

/// The state of one crawl after preflight.
struct Run {
    scope: SiteScope,
    rules: RobotsRules,
    /// robots.txt of the other hosts in scope (subdomains), by [`host_of`], read before their
    /// first page.
    host_rules: HashMap<String, RobotsRules>,
    settings: CrawlSettings,
    /// URLs the settings kept out, by hash (see [`MAX_SKIPPED_TRACKED`]).
    skipped: HashSet<u64>,
    skipped_untracked: u32,
    /// URLs found but left out for being over [`MAX_URL_LEN`] (links, resources, canonical and
    /// hreflang targets, sitemap entries), by hash, tracked as `skipped` is.
    too_long: HashSet<u64>,
    too_long_untracked: u32,
    /// Bytes the crawl keeps, counted as it grows ([`Run::grow`]): pages, link graph, link
    /// targets, queued and sitemap URLs, the sets of URLs left out. Past `budget` the crawl
    /// stops with [`StopReason::SizeLimit`].
    held: u64,
    budget: u64,
    /// Links between pages kept at most, and how many were not.
    max_edges: u64,
    dropped: Dropped,
    frontier: Frontier,
    in_sitemap: HashSet<u64>,
    pages: Vec<PageRecord>,
    edges: Vec<PendingEdge>,
    anchors: HashMap<String, u32>,
    /// Links to other sites and the resources pages load, for the checks after the crawl.
    outbound: Targets,
    /// The pages' structured data items, capped per crawl.
    structured: StructuredItems,
    /// URLs already retried once after a 429 or 503.
    retried: HashSet<u64>,
    connections: usize,
    fetch_timeout: Duration,
    max_failures: u32,
    /// `Politeness::max_blocked_responses`: this many 401/403/429 responses in a row stop the
    /// crawl as `Blocked`.
    max_blocked: u32,
    consecutive_failures: u32,
    failures: u32,
    last_error: String,
    blocked_streak: u32,
    /// The status that last extended the blocked streak.
    blocked_status: u16,
    /// The deepest link level recorded so far, for progress.
    depth: u16,
    started: Instant,
    stop: Option<StopReason>,
    /// The owner asked to ignore robots.txt for crawling: on the hosts `access_scope` covers only.
    ignore_robots: bool,
    /// The hosts the site's access settings cover (built from the configured start address).
    access_scope: AccessScope,
    /// Basic auth is sent to the site, so a run of 401s means it was refused.
    basic_auth: bool,
    /// The site's pacing settings: a subdomain's `Crawl-delay` is held to them too.
    politeness: Politeness,
}

impl Run {
    fn new(
        cfg: &CrawlConfig,
        origin: &Url,
        rules: RobotsRules,
        sitemap_urls: &[Url],
        started: Instant,
    ) -> Run {
        let scope = SiteScope::new(origin)
            .with_subdomains(cfg.settings.subdomains)
            .with_params(cfg.settings.query_params.clone());
        // In the form the crawl keeps, so a stripped sitemap URL still reads as listed.
        let in_sitemap = if scope.drops_params() {
            sitemap_urls
                .iter()
                .map(|u| url_hash(&scope.clean(u.clone())))
                .collect()
        } else {
            sitemap_urls.iter().map(url_hash).collect()
        };
        Run {
            scope,
            rules,
            host_rules: HashMap::new(),
            settings: cfg.settings.clone(),
            skipped: HashSet::new(),
            skipped_untracked: 0,
            too_long: HashSet::new(),
            too_long_untracked: 0,
            held: 0,
            budget: cfg.limits.byte_allowance(),
            max_edges: u64::from(cfg.limits.max_pages.max(1)) * MAX_EDGES_PER_PAGE,
            dropped: Dropped::default(),
            frontier: Frontier::new(cfg.limits.max_pages),
            in_sitemap,
            pages: Vec::new(),
            edges: Vec::new(),
            anchors: HashMap::new(),
            outbound: Targets::default(),
            structured: StructuredItems::default(),
            retried: HashSet::new(),
            connections: cfg.politeness.per_site_connections.max(1) as usize,
            fetch_timeout: cfg.limits.request_timeout.saturating_mul(2),
            max_failures: cfg.politeness.max_consecutive_failures.max(1),
            max_blocked: cfg.politeness.max_blocked_responses.max(1),
            consecutive_failures: 0,
            failures: 0,
            last_error: String::new(),
            blocked_streak: 0,
            blocked_status: 0,
            depth: 0,
            started,
            stop: None,
            ignore_robots: cfg.access.ignore_robots,
            access_scope: AccessScope::new(&cfg.start_url, cfg.settings.subdomains),
            basic_auth: cfg.access.has_basic_auth(),
            politeness: cfg.politeness.clone(),
        }
    }

    /// Records the start page from preflight's fetch (already retried there). The
    /// requested URL is seeded so it counts toward the page limit.
    fn record_start(&mut self, url: Url, result: Result<FetchResult, FetchError>) {
        self.frontier.seed(url.clone());
        self.frontier.pop();
        self.record_result(
            Queued {
                url,
                depth: Some(0),
            },
            result,
        );
        self.check_stops();
    }

    async fn crawl(
        &mut self,
        fetcher: &Fetcher,
        limiter: &Limiter,
        sitemap_urls: Vec<Url>,
        deadline: Instant,
        on_progress: &(impl Fn(Progress, &[PageRecord]) + Send + Sync),
    ) {
        let mut in_flight = FuturesUnordered::new();
        // Sitemap-only URLs join once link exploration is over, so linked pages keep
        // their depth and the page limit goes to them first.
        let mut sitemap_urls = Some(sitemap_urls);
        while self.stop.is_none() {
            while in_flight.len() < self.connections {
                let Some(q) = self.frontier.pop() else { break };
                if self.scope.is_other_host(&q.url) {
                    self.read_host_robots(fetcher, limiter, &q.url, deadline)
                        .await;
                }
                if self.may_fetch(&q.url) {
                    in_flight.push(fetch_one(fetcher, limiter, q, deadline, self.fetch_timeout));
                } else {
                    let in_sitemap = self.is_in_sitemap(&q.url);
                    self.pages
                        .push(record::robots_blocked(&q.url, q.depth, in_sitemap));
                    on_progress(self.progress(in_flight.len()), &self.pages);
                }
            }
            if in_flight.is_empty() {
                // The level barrier: nothing of the current level is left or in flight.
                if self.frontier.advance() {
                    continue;
                }
                if let Some(urls) = sitemap_urls.take() {
                    self.frontier.queue_reserved();
                    let (long, urls): (Vec<Url>, Vec<Url>) = urls.into_iter().partition(too_long);
                    for u in &long {
                        self.note_too_long(url_hash(u));
                    }
                    let scope = &self.scope;
                    let (urls, kept_out): (Vec<Url>, Vec<Url>) = urls
                        .into_iter()
                        .filter(|u| scope.is_internal(u))
                        .map(|u| scope.clean(u))
                        .partition(|u| self.settings.allows(u));
                    for u in &kept_out {
                        self.skip(u);
                    }
                    self.frontier.add_sitemap_urls(urls);
                    if self.frontier.advance() {
                        continue;
                    }
                }
                break;
            }
            // The deadline goes first: a fetch cut short by it ends on the same tick and
            // must not be recorded as a timeout.
            tokio::select! {
                biased;
                () = sleep_until(deadline) => self.stop = Some(StopReason::TimeLimit),
                Some((q, res)) = in_flight.next() => {
                    if Instant::now() >= deadline {
                        // Too late to count, and no new work may start.
                        self.stop = Some(StopReason::TimeLimit);
                    } else if self.on_result(fetcher, limiter, q, res) {
                        on_progress(self.progress(in_flight.len()), &self.pages);
                    }
                }
            }
        }
    }

    /// Handles one finished fetch. False when nothing was recorded (a first 429 or 503,
    /// queued again for one retry, or a request never sent because the site had refused us).
    fn on_result(
        &mut self,
        fetcher: &Fetcher,
        limiter: &Limiter,
        q: Queued,
        res: Result<FetchResult, FetchError>,
    ) -> bool {
        if let Err(FetchError::Halted(_)) = &res {
            self.check_halt(fetcher);
            return false;
        }
        if let Ok(r) = &res {
            // Counted before the retry, so a site that keeps answering 429 stops us after
            // `max_blocked` responses. A 401 or 403 stops the crawl at once (below).
            if r.status == 429 {
                self.blocked_streak += 1;
                self.blocked_status = r.status;
            } else {
                self.blocked_streak = 0;
            }
            limiter.on_response(r.status, retry_after_of(&r.headers));
            if matches!(r.status, 429 | 503)
                && fetcher.halt_for(&r.final_url).is_none()
                && self.retried.insert(url_hash(&q.url))
            {
                self.frontier.requeue_front(q);
                self.check_stops();
                return false;
            }
        }
        self.record_result(q, res);
        self.check_halt(fetcher);
        self.check_stops();
        true
    }

    /// Stops the crawl when any host it fetches from refused a request: a 401 or 403, a bot
    /// challenge, or a `Retry-After` longer than we wait. Nothing is retried, under this or any
    /// other user agent.
    fn check_halt(&mut self, fetcher: &Fetcher) {
        if self.stop.is_some() {
            return;
        }
        // Only the site's own hosts: a redirect to another site that refuses us ends nothing.
        let Some(halt) = fetcher
            .halts()
            .into_iter()
            .find(|h| self.scope.is_internal(&h.url))
        else {
            return;
        };
        let msg = match halt.kind {
            HaltKind::Unauthorized if self.basic_auth => AUTH_REJECTED_MSG.to_owned(),
            HaltKind::Unauthorized => LOGIN_MSG.to_owned(),
            _ => halt.describe(),
        };
        self.stop = Some(StopReason::Blocked(msg));
    }

    /// Builds the records of one result and updates the failure counter.
    fn record_result(&mut self, q: Queued, res: Result<FetchResult, FetchError>) {
        match res {
            Ok(r) => {
                if r.status >= 500 {
                    self.fail(format!("server returned HTTP {}", r.status));
                } else {
                    self.consecutive_failures = 0;
                }
                let in_sitemap = &self.in_sitemap;
                let (rules, host_rules, settings) = (&self.rules, &self.host_rules, &self.settings);
                let scope = &self.scope;
                let frontier = &mut self.frontier;
                // An internal redirect target costs no fetch, so it is admitted past the
                // page limit; one robots.txt disallows, or the crawl settings keep out, is not
                // recorded as a fetched page.
                let built = record::from_fetch(
                    &q.url,
                    q.depth,
                    |u| in_sitemap.contains(&url_hash(u)),
                    &r,
                    scope,
                    |u| {
                        allowed_by(rules, host_rules, scope, u)
                            && settings.allows(u)
                            && frontier.admit_redirect_target(u)
                    },
                );
                for b in built {
                    self.add(b);
                }
            }
            Err(e) => {
                // Redirect and other errors are recorded but say nothing about reachability.
                if matches!(e, FetchError::Timeout | FetchError::Connect(_)) {
                    self.fail(e.to_string());
                }
                let in_sitemap = self.is_in_sitemap(&q.url);
                self.pages
                    .push(record::from_error(&q.url, q.depth, in_sitemap, &e));
            }
        }
    }

    /// Adds a record, queues its internal links and keeps its edges to pages the frontier
    /// knows. Pages with no depth (sitemap-only) are not followed.
    ///
    /// `nofollow` links are queued like the others: the audit has to know whether the page
    /// behind one answers, and a broken target is broken whatever the `rel` says. The edge
    /// keeps the flag.
    ///
    /// A page that links the same URL several times gets one edge: it keeps the first
    /// anchor text, and is `nofollow` only when every one of those links is.
    fn add(&mut self, b: Built) {
        for h in &b.too_long {
            self.note_too_long(*h);
        }
        let from = u32::try_from(self.pages.len()).unwrap_or(u32::MAX);
        let depth = b.record.depth;
        if let Some(d) = depth {
            self.depth = self.depth.max(d);
        }
        if b.follow_links
            && let Some(d) = depth
        {
            let follow = self.settings.follows_from(d);
            for link in &b.links {
                if !self.scope.is_internal(&link.url) {
                    continue;
                }
                if follow && self.settings.allows(&link.url) {
                    if self.frontier.push_link(link.url.clone(), d) {
                        self.grow(link.url.as_str().len() + size_of::<Queued>());
                    }
                } else {
                    self.skip(&link.url);
                }
            }
        }
        for link in &b.links {
            if !self.scope.is_internal(&link.url) {
                let n = self.outbound.note(&link.url, OutboundKind::Link, from);
                self.grow(n);
            }
        }
        for r in &b.resources {
            let n = self.outbound.note(&r.url, r.kind, from);
            self.grow(n);
        }
        if !b.structured.is_empty() {
            let n = self.structured.add(from, b.structured);
            self.grow(n);
        }
        let mut by_target: HashMap<u64, usize> = HashMap::new();
        for link in b.links {
            if !self.scope.is_internal(&link.url) || !self.frontier.is_seen(&link.url) {
                continue;
            }
            let to = url_hash(&link.url);
            if let Some(&i) = by_target.get(&to) {
                self.edges[i].nofollow &= link.nofollow;
                continue;
            }
            if self.edges.len() as u64 >= self.max_edges {
                self.dropped.edges = self.dropped.edges.saturating_add(1);
                continue;
            }
            by_target.insert(to, self.edges.len());
            let anchor = self.intern(link.anchor);
            self.edges.push(PendingEdge {
                from,
                to,
                anchor,
                nofollow: link.nofollow,
            });
            self.grow(size_of::<PendingEdge>());
        }
        self.grow(b.record.retained_bytes());
        self.pages.push(b.record);
    }

    /// Counts `n` more bytes kept, and stops the crawl at its byte allowance.
    fn grow(&mut self, n: usize) {
        self.held = self.held.saturating_add(n as u64);
        if self.held > self.budget && self.stop.is_none() {
            self.stop = Some(StopReason::SizeLimit);
        }
    }

    /// Notes a URL left out for its length, once.
    fn note_too_long(&mut self, hash: u64) {
        if self.too_long.len() < MAX_SKIPPED_TRACKED {
            if self.too_long.insert(hash) {
                self.grow(HASH_ENTRY);
            }
        } else if !self.too_long.contains(&hash) {
            self.too_long_untracked = self.too_long_untracked.saturating_add(1);
        }
    }

    /// Notes a URL the settings kept out. One the crawl already has is not skipped.
    fn skip(&mut self, url: &Url) {
        if self.frontier.is_seen(url) {
            return;
        }
        let hash = url_hash(url);
        if self.skipped.len() < MAX_SKIPPED_TRACKED {
            if self.skipped.insert(hash) {
                self.grow(HASH_ENTRY);
            }
        } else if !self.skipped.contains(&hash) {
            self.skipped_untracked = self.skipped_untracked.saturating_add(1);
        }
    }

    /// Whether robots.txt lets the crawl fetch `url`: the robots.txt of its own host for a
    /// subdomain whose file was read, else the site's.
    fn may_fetch(&self, url: &Url) -> bool {
        allowed_by(&self.rules, &self.host_rules, &self.scope, url)
    }

    /// Reads the robots.txt of a subdomain the crawl is about to fetch from, once per host. A
    /// file that can't be fetched allows everything, as for the site's own; a crawl delay it
    /// sets slows the whole crawl.
    async fn read_host_robots(
        &mut self,
        fetcher: &Fetcher,
        limiter: &Limiter,
        url: &Url,
        deadline: Instant,
    ) {
        let key = host_of(url);
        if self.host_rules.contains_key(&key) {
            return;
        }
        let fetched = timeout_at(deadline, async {
            let _permit = limiter.acquire().await;
            fetch_robots(fetcher, url).await
        })
        .await;
        let rules = match fetched {
            Ok(Ok((rules, _))) => rules,
            _ => RobotsRules::from_status(404),
        }
        .ignoring(self.ignore_robots && self.access_scope.applies(url));
        if let Some(msg) = unsupported_delay(&self.politeness, rules.crawl_delay()) {
            self.stop.get_or_insert(StopReason::Blocked(msg));
        } else {
            limiter.set_crawl_delay(rules.crawl_delay());
        }
        self.host_rules.insert(key, rules);
    }

    fn intern(&mut self, text: String) -> u32 {
        let next = u32::try_from(self.anchors.len()).unwrap_or(u32::MAX);
        let len = text.capacity();
        let id = *self.anchors.entry(text).or_insert(next);
        if id == next {
            self.grow(len + size_of::<String>() + HASH_ENTRY);
        }
        id
    }

    fn fail(&mut self, error: String) {
        self.consecutive_failures += 1;
        self.failures += 1;
        // It can end up as the crawl's stop reason, stored with the crawl: kept short.
        self.last_error = crate::fetch::clip(&error, MAX_ERROR_TEXT).to_owned();
    }

    fn check_stops(&mut self) {
        if self.stop.is_some() {
            return;
        }
        if self.consecutive_failures >= self.max_failures {
            self.stop = Some(StopReason::Unreachable(self.last_error.clone()));
        } else if self.blocked_streak >= self.max_blocked {
            let msg = if self.blocked_status == 401 && self.basic_auth {
                AUTH_REJECTED_MSG
            } else if self.blocked_status == 401 {
                LOGIN_MSG
            } else {
                BLOCKED_MSG
            };
            self.stop = Some(StopReason::Blocked(msg.to_owned()));
        }
    }

    /// The crawl went as far as its limits let it: no stop, or the size limit (which, like the
    /// page limit, ends a crawl that went well). The checks after the crawl run then.
    fn ran_fully(&self) -> bool {
        matches!(self.stop, None | Some(StopReason::SizeLimit))
    }

    fn is_in_sitemap(&self, url: &Url) -> bool {
        self.in_sitemap.contains(&url_hash(url))
    }

    fn progress(&self, in_flight: usize) -> Progress {
        Progress {
            pages_done: u32::try_from(self.pages.len()).unwrap_or(u32::MAX),
            queued: u32::try_from(self.frontier.queued() + in_flight).unwrap_or(u32::MAX),
            failures: self.failures,
            depth: self.depth,
            elapsed_ms: elapsed_ms(self.started),
        }
    }

    /// Settles the stop reason and turns pending edges into page indices, dropping
    /// targets that were never recorded and self-links.
    fn finish(
        self,
        origin: Url,
        robots: Option<RobotsFile>,
        sitemap: SitemapSummary,
        sitemap_files: Vec<SitemapFile>,
        signals: SiteSignals,
        outbound: OutboundReport,
    ) -> CrawlOutput {
        let stop = match self.stop {
            Some(stop) => stop,
            None if self.frontier.capped() => StopReason::PageLimit,
            None => StopReason::Completed,
        };
        let index: HashMap<u64, u32> = self
            .pages
            .iter()
            .enumerate()
            .map(|(i, p)| (p.url_hash, u32::try_from(i).unwrap_or(u32::MAX)))
            .collect();
        let edges = self
            .edges
            .into_iter()
            .filter_map(|e| {
                let to = *index.get(&e.to)?;
                (to != e.from).then_some(Edge {
                    from: e.from,
                    to,
                    anchor: e.anchor,
                    nofollow: e.nofollow,
                })
            })
            .collect();
        let mut anchors = vec![String::new(); self.anchors.len()];
        for (text, id) in self.anchors {
            anchors[id as usize] = text;
        }
        // A URL kept out by one rule may still have been fetched another way (listed in the
        // sitemap, or reached by a shorter path): only those never fetched count.
        let skipped = self
            .skipped
            .iter()
            .filter(|&&h| !index.contains_key(&h))
            .count();
        let skipped_by_settings = u32::try_from(skipped)
            .unwrap_or(u32::MAX)
            .saturating_add(self.skipped_untracked);
        let robots_ignored =
            robots_ignored(&self.rules, &self.host_rules, &self.scope, &self.pages);
        let past_cap = {
            let (urls, linked, in_sitemap) = self.frontier.past_cap();
            PastCap {
                urls,
                in_sitemap: in_sitemap
                    .iter()
                    .take(PastCap::SAMPLES)
                    .map(Url::to_string)
                    .collect(),
                // A linked URL a sitemap also lists is not one only links lead to.
                linked: linked
                    .iter()
                    .filter(|u| !self.in_sitemap.contains(&url_hash(u)))
                    .take(PastCap::SAMPLES)
                    .map(Url::to_string)
                    .collect(),
            }
        };
        let urls_too_long = u32::try_from(self.too_long.len())
            .unwrap_or(u32::MAX)
            .saturating_add(self.too_long_untracked);
        CrawlOutput {
            origin,
            pages: self.pages,
            links: LinkGraph { edges, anchors },
            robots,
            sitemap,
            sitemap_files,
            stop,
            duration_ms: elapsed_ms(self.started),
            signals,
            outbound,
            skipped_by_settings,
            robots_ignored,
            structured: self.structured,
            urls_too_long,
            past_cap,
            dropped: self.dropped,
            retained_bytes: self.held,
        }
    }
}

/// [`Run::may_fetch`], on borrowed parts.
fn allowed_by(
    rules: &RobotsRules,
    host_rules: &HashMap<String, RobotsRules>,
    scope: &SiteScope,
    url: &Url,
) -> bool {
    if scope.is_other_host(url)
        && let Some(r) = host_rules.get(&host_of(url))
    {
        return r.allowed(url.as_str());
    }
    rules.allowed(url.as_str())
}

/// What robots.txt would have blocked, when the crawl ignored the site's robots.txt or a
/// subdomain's (not when the start page moved to a host the settings don't cover): the pages
/// fetched past a file that disallows them (an obeyed host's blocked pages are already recorded
/// as blocked), and whether the site's own file blocks its home page.
fn robots_ignored(
    rules: &RobotsRules,
    host_rules: &HashMap<String, RobotsRules>,
    scope: &SiteScope,
    pages: &[PageRecord],
) -> Option<RobotsIgnored> {
    let any = rules.is_ignored() || host_rules.values().any(RobotsRules::is_ignored);
    any.then(|| RobotsIgnored {
        blocks_site: rules.is_ignored() && !rules.file_allows("/"),
        pages: pages
            .iter()
            .filter(|p| {
                p.indexability != Indexability::BlockedByRobots
                    && !file_allows(rules, host_rules, scope, &p.url)
            })
            .map(|p| p.url_hash)
            .collect(),
    })
}

/// What robots.txt itself allows for `url`, whether or not the crawl ignores it: the file of
/// the URL's own host for a subdomain whose file was read, else the site's.
fn file_allows(
    rules: &RobotsRules,
    host_rules: &HashMap<String, RobotsRules>,
    scope: &SiteScope,
    url: &Url,
) -> bool {
    if scope.is_other_host(url)
        && let Some(r) = host_rules.get(&host_of(url))
    {
        return r.file_allows(url.as_str());
    }
    rules.file_allows(url.as_str())
}

/// The key of a host's robots.txt: the host without a leading `www.`, and the port.
pub(crate) fn host_of(url: &Url) -> String {
    let host = url.host_str().unwrap_or("").to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host);
    format!("{host}:{}", url.port_or_known_default().unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(url: &str) -> PageRecord {
        let url = Url::parse(url).unwrap();
        let mut p = record::robots_blocked(&url, Some(1), false);
        p.status = 200;
        p.indexability = Indexability::Indexable;
        p
    }

    #[test]
    fn pages_fetched_past_a_subdomains_robots_txt_are_still_reported() {
        let scope =
            SiteScope::new(&Url::parse("https://example.com/").unwrap()).with_subdomains(true);
        // The site's own robots.txt allows everything and was not ignored; a subdomain's, which
        // disallows /private, was.
        let main = RobotsRules::parse(b"User-agent: *\nAllow: /\n", "CodoSEObot");
        let mut host_rules = HashMap::new();
        host_rules.insert(
            "blog.example.com:443".to_owned(),
            RobotsRules::parse(b"User-agent: *\nDisallow: /private\n", "CodoSEObot").ignoring(true),
        );
        let pages = [
            page("https://example.com/"),
            page("https://blog.example.com/private/1"),
            page("https://blog.example.com/open"),
        ];
        let got = robots_ignored(&main, &host_rules, &scope, &pages).expect("reported");
        assert!(!got.blocks_site);
        assert_eq!(got.pages, [pages[1].url_hash]);
        // Nothing ignored anywhere: nothing to report.
        let obeyed: HashMap<String, RobotsRules> = HashMap::new();
        assert_eq!(robots_ignored(&main, &obeyed, &scope, &pages), None);
    }
}
