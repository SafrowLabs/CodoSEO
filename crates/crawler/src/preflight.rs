//! The first step of a crawl: settle the real start address, read robots.txt and the
//! sitemaps, and decide the stop reasons that don't need a crawl.
//!
//! Order: robots.txt of the requested origin, then the start page (one retry after a
//! 429 or 503), then robots.txt again when the start page moved to another origin.
//! Every request goes through the limiter.

use std::time::Duration;

use codoseo_core::crawl::{CrawlConfig, RobotsFile, SitemapSummary};
use codoseo_core::output::{
    LiveFiles, LivePhase, ROBOTS_FAILED_REASON, SiteSignals, StopReason, WellKnownFile,
};
use codoseo_core::sitemap::SitemapFile;
use codoseo_core::url::normalize;
use tokio::time::Instant;
use url::Url;

use crate::crawl::CrawlError;
use crate::fetch::{FetchError, FetchResult, Fetcher, HaltKind};
use crate::guard::check_url;
use crate::politeness::{Limiter, retry_after_of};
use crate::robots::{RobotsRules, fetch_robots};
use crate::sitemap::discover_within;

pub const BLOCKED_MSG: &str = "site blocked our crawler";
pub const LOGIN_MSG: &str = "site requires a login";
/// A 401 to a request that carried the site's basic auth: the owner's username or password is
/// wrong, which they can fix, unlike a login wall.
pub const AUTH_REJECTED_MSG: &str = "the site rejected the username or password (HTTP 401)";

/// Response headers worth keeping from the start page: AI-use declarations.
const SIGNAL_HEADERS: [&str; 4] = [
    "content-signal",
    "content-usage",
    "tdm-reservation",
    "tdm-policy",
];
/// Longest header value kept.
const MAX_SIGNAL_VALUE: usize = 1024;
/// Body cap for `/.well-known/tdmrep.json`.
const TDMREP_MAX_BYTES: usize = 64 * 1024;

/// How long sitemap discovery may take, whatever the crawl's own deadline.
const SITEMAP_BUDGET: Duration = Duration::from_secs(60);

/// What the crawl learned before fetching its first page.
#[doc(hidden)]
pub struct Preflight {
    /// Scheme, host and port of the settled start address, with path `/`.
    pub origin: Url,
    /// The requested start address and what fetching it gave; `None` when robots.txt
    /// stopped the crawl first.
    pub start: Option<(Url, Result<FetchResult, FetchError>)>,
    pub rules: RobotsRules,
    /// `None` when robots.txt could not be reached.
    pub robots: Option<RobotsFile>,
    pub sitemap_urls: Vec<Url>,
    /// Sitemap entries left out for being longer than the crawl's URL limit.
    pub sitemap_too_long: u32,
    /// robots.txt `Sitemap:` lines past the most followed.
    pub sitemap_seeds_dropped: u32,
    pub sitemap: SitemapSummary,
    /// Every sitemap file discovery tried, with the URLs each listed.
    pub sitemap_files: Vec<SitemapFile>,
    /// What the site declares about AI use outside robots.txt: the start page's headers.
    /// `tdmrep` is left to the crawl, which fetches it once the crawl delay applies.
    pub signals: SiteSignals,
    /// Set when the crawl should not go on.
    pub stop: Option<StopReason>,
    /// What robots.txt and the sitemaps gave, for the live views.
    pub files: LiveFiles,
}

/// Told each stage preflight starts, with what the files read so far gave.
pub(crate) type OnPhase<'a> = &'a (dyn Fn(LivePhase, LiveFiles) + Send + Sync);

pub(crate) async fn preflight(
    cfg: &CrawlConfig,
    fetcher: &Fetcher,
    limiter: &Limiter,
    deadline: Instant,
    on_phase: OnPhase<'_>,
) -> Result<Preflight, CrawlError> {
    let requested = normalize(&cfg.start_url, cfg.start_url.as_str())
        .ok_or_else(|| CrawlError::InvalidStart(cfg.start_url.to_string()))?;
    check_url(&requested, cfg.address_policy)
        .map_err(|e| CrawlError::AddressBlocked(e.to_string()))?;

    let mut files = LiveFiles::default();
    on_phase(LivePhase::Robots, files);
    // Only on the hosts the owner's access settings cover: a start page that moves to another
    // host is crawled there under that host's robots.txt, as without the settings.
    let scope = codoseo_core::access::AccessScope::new(&cfg.start_url, cfg.settings.subdomains);
    let ignore_on = |url: &Url| cfg.access.ignore_robots && scope.applies(url);
    let (rules, robots) = robots_for(fetcher, limiter, &requested).await?;
    // The owner asked to crawl past robots.txt: the file is still read and kept for the report.
    let rules = rules.ignoring(ignore_on(&requested));
    files.robots = Some(robots.as_ref().map_or(0, |f| f.status));
    let stop = robots_stop(&rules, robots.as_ref()).or_else(|| {
        let path = path_and_query(&requested);
        (!rules.allowed(&path)).then_some(StopReason::RobotsBlocked)
    });
    if stop.is_some() {
        return Ok(Preflight {
            origin: origin_of(&requested),
            start: None,
            rules,
            robots,
            sitemap_urls: Vec::new(),
            sitemap_too_long: 0,
            sitemap_seeds_dropped: 0,
            sitemap: SitemapSummary::default(),
            sitemap_files: Vec::new(),
            signals: SiteSignals::default(),
            stop,
            files,
        });
    }

    let result = fetch_start(fetcher, limiter, &requested).await;
    if let Err(FetchError::Blocked(msg)) = &result {
        return Err(CrawlError::AddressBlocked(msg.clone()));
    }
    let final_url = match &result {
        Ok(res) => res.final_url.clone(),
        Err(_) => requested.clone(),
    };
    let origin = origin_of(&final_url);

    let (rules, robots) = if final_url.origin() == requested.origin() {
        (rules, robots)
    } else {
        let (rules, file) = robots_for(fetcher, limiter, &final_url).await?;
        files.robots = Some(file.as_ref().map_or(0, |f| f.status));
        (rules.ignoring(ignore_on(&final_url)), file)
    };

    let signals = SiteSignals {
        home_headers: result
            .as_ref()
            .map(|res| signal_headers(&res.headers))
            .unwrap_or_default(),
        tdmrep: None,
        llms_txt: None,
        llms_txt_skipped: None,
        markdown: None,
        icon: None,
        home_variants: Vec::new(),
    };
    let stop = match &result {
        // robots.txt answered 401 or 403, so the start page was never requested.
        Err(FetchError::Halted(halt)) => Some(StopReason::Blocked(match halt.kind {
            HaltKind::Unauthorized if fetcher.sends_basic_auth_to(&halt.url) => {
                AUTH_REJECTED_MSG.to_owned()
            }
            HaltKind::Unauthorized => LOGIN_MSG.to_owned(),
            _ => halt.describe(),
        })),
        Err(e) => Some(StopReason::Unreachable(
            crate::fetch::clip(&e.to_string(), crate::crawl::MAX_ERROR_TEXT).to_owned(),
        )),
        Ok(res) => robots_stop(&rules, robots.as_ref()).or(match res.status {
            401 if fetcher.sends_basic_auth_to(&res.final_url) => {
                Some(StopReason::Blocked(AUTH_REJECTED_MSG.to_owned()))
            }
            401 => Some(StopReason::Blocked(LOGIN_MSG.to_owned())),
            403 => Some(StopReason::Blocked(format!(
                "HTTP 403 at {}",
                res.final_url
            ))),
            429 | 503 => Some(StopReason::Blocked(BLOCKED_MSG.to_owned())),
            // A challenge page served with a 2xx: the fetcher stopped sending to the site.
            _ if fetcher.halt_for(&res.final_url).is_some() => fetcher
                .halt_for(&res.final_url)
                .map(|h| StopReason::Blocked(h.describe())),
            _ => None,
        }),
    };
    let mut pre = Preflight {
        origin,
        start: Some((requested, result)),
        rules,
        robots,
        sitemap_urls: Vec::new(),
        sitemap_too_long: 0,
        sitemap_seeds_dropped: 0,
        sitemap: SitemapSummary::default(),
        sitemap_files: Vec::new(),
        signals,
        stop,
        files,
    };
    if pre.stop.is_none() {
        on_phase(LivePhase::Sitemap, pre.files);
        let (seeds, seeds_dropped) = sitemap_seeds(&pre.origin, &pre.rules);
        pre.sitemap_seeds_dropped = seeds_dropped;
        let deadline = deadline.min(Instant::now() + SITEMAP_BUDGET);
        // At most a quarter of the crawl's byte allowance goes to the sitemaps' URLs.
        let found = discover_within(
            fetcher,
            Some(limiter),
            &seeds,
            cfg.limits.max_sitemap_urls,
            cfg.limits.byte_allowance() / 4,
            deadline,
        )
        .await;
        pre.sitemap_urls = found.urls;
        pre.sitemap_too_long = found.too_long;
        pre.sitemap = found.summary;
        pre.sitemap_files = found.files;
        pre.files.sitemap_urls = Some(pre.sitemap.url_count);
    }
    Ok(pre)
}

/// Fetches robots.txt for the site `url` belongs to. A connection-level failure gives
/// no file and allow-all rules; a refused address is an error.
async fn robots_for(
    fetcher: &Fetcher,
    limiter: &Limiter,
    url: &Url,
) -> Result<(RobotsRules, Option<RobotsFile>), CrawlError> {
    let fetched = {
        let _permit = limiter.acquire().await;
        fetch_robots(fetcher, url).await
    };
    match fetched {
        Ok((rules, file)) => Ok((rules, Some(file))),
        Err(FetchError::Blocked(msg)) => Err(CrawlError::AddressBlocked(msg)),
        Err(_) => Ok((RobotsRules::from_status(404), None)),
    }
}

/// The stop reasons robots.txt decides on its own, in order: 429, 5xx, a full block. Both
/// failures name the status, so a failed crawl's reason tells a robots.txt failure apart.
fn robots_stop(rules: &RobotsRules, file: Option<&RobotsFile>) -> Option<StopReason> {
    match file.map(|f| f.status) {
        Some(429) => {
            return Some(StopReason::Blocked(format!("{ROBOTS_FAILED_REASON} 429")));
        }
        Some(status) if status >= 500 => {
            return Some(StopReason::Unreachable(format!(
                "{ROBOTS_FAILED_REASON} {status}"
            )));
        }
        _ => {}
    }
    rules
        .blocks_everything()
        .then_some(StopReason::RobotsBlocked)
}

/// Fetches the start page, retrying once after a 429 or 503.
async fn fetch_start(
    fetcher: &Fetcher,
    limiter: &Limiter,
    url: &Url,
) -> Result<FetchResult, FetchError> {
    let first = {
        let _permit = limiter.acquire().await;
        fetcher.fetch(url).await
    };
    let Ok(res) = &first else { return first };
    if !matches!(res.status, 429 | 503) {
        return first;
    }
    limiter.on_response(res.status, retry_after_of(&res.headers));
    let _permit = limiter.acquire().await;
    fetcher.fetch(url).await
}

/// The AI-use headers of a response, names lower-cased, values capped.
fn signal_headers(headers: &reqwest::header::HeaderMap) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for name in SIGNAL_HEADERS {
        for value in headers.get_all(name) {
            let mut value = String::from_utf8_lossy(value.as_bytes()).into_owned();
            if value.len() > MAX_SIGNAL_VALUE {
                let mut end = MAX_SIGNAL_VALUE;
                while !value.is_char_boundary(end) {
                    end -= 1;
                }
                value.truncate(end);
            }
            out.push((name.to_owned(), value));
        }
    }
    out
}

/// Fetches `/.well-known/tdmrep.json` once, when robots.txt lets us. It is not a page:
/// it goes into the signals, never the page list. Any failure gives `None`.
pub(crate) async fn fetch_tdmrep(
    fetcher: &Fetcher,
    limiter: &Limiter,
    origin: &Url,
    rules: &RobotsRules,
) -> Option<WellKnownFile> {
    const PATH: &str = "/.well-known/tdmrep.json";
    if !rules.allowed(PATH) {
        return None;
    }
    let url = origin.join(PATH).ok()?;
    let res = {
        let _permit = limiter.acquire().await;
        fetcher.fetch_raw(&url, TDMREP_MAX_BYTES).await.ok()?
    };
    let ok = (200..300).contains(&res.status);
    let body = match res.body {
        Some(body) if ok => String::from_utf8_lossy(&body).into_owned(),
        _ => String::new(),
    };
    Some(WellKnownFile {
        status: res.status,
        body,
    })
}

/// The `Sitemap:` lines of robots.txt plus `/sitemap.xml`.
/// The `Sitemap:` lines of robots.txt plus `/sitemap.xml`, at most
/// [`codoseo_core::output::MAX_SITEMAP_SEEDS`] lines; also how many lines were left out.
fn sitemap_seeds(origin: &Url, rules: &RobotsRules) -> (Vec<Url>, u32) {
    let mut seeds: Vec<Url> = rules
        .sitemaps()
        .iter()
        .filter_map(|s| normalize(origin, s))
        .filter(|u| !codoseo_core::url::too_long(u))
        .collect();
    let dropped = seeds
        .len()
        .saturating_sub(codoseo_core::output::MAX_SITEMAP_SEEDS);
    seeds.truncate(codoseo_core::output::MAX_SITEMAP_SEEDS);
    if let Some(default) = normalize(origin, "/sitemap.xml") {
        seeds.push(default);
    }
    (seeds, u32::try_from(dropped).unwrap_or(u32::MAX))
}

/// Scheme, host and port of `url`, with path `/`.
pub(crate) fn origin_of(url: &Url) -> Url {
    let mut origin = url.clone();
    origin.set_path("/");
    origin.set_query(None);
    origin.set_fragment(None);
    let _ = origin.set_username("");
    let _ = origin.set_password(None);
    normalize(&origin, origin.as_str()).unwrap_or(origin)
}

fn path_and_query(url: &Url) -> String {
    match url.query() {
        Some(q) => format!("{}?{q}", url.path()),
        None => url.path().to_owned(),
    }
}
