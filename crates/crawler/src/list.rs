//! List mode: check exactly the URLs someone listed, usually a site's old addresses after a
//! migration, and record where each one ends up.
//!
//! Two halves:
//!
//! - [`parse_list`] turns pasted text or an uploaded file into URLs: one per line (a `.csv` file's
//!   first column), relative paths resolved against the site, normalised, deduplicated, capped,
//!   and, for a site, kept to the site's own hosts. The site's paths to skip and keep to do not
//!   apply (the list is explicit and wins), and no query parameter is stripped: each address is
//!   checked exactly as listed. Every line it does not take is returned with the reason, so
//!   nothing is dropped silently.
//! - [`check_list`] fetches those URLs and nothing else: each one's redirects are followed with
//!   every hop kept, as a crawl follows them, but no link on any page is queued. It obeys the same
//!   rules as a crawl of the site: the pace and connection cap ([`crate::politeness::Limiter`]),
//!   each host's robots.txt (unless the owner's access settings ignore it), the access settings,
//!   and the address guard on every request and every hop.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use codoseo_core::access::AccessScope;
use codoseo_core::crawl::{CrawlConfig, Politeness};
use codoseo_core::list_check::Ending;
use codoseo_core::page::{Indexability, PageRecord};
use codoseo_core::url::normalize;
use futures_util::StreamExt;
use futures_util::stream::FuturesUnordered;
use tokio::sync::Semaphore;
use tokio::time::{Instant, sleep_until, timeout_at};
use url::Url;

use crate::crawl::{CrawlError, fetcher_with, host_of};
use crate::fetch::{FetchError, FetchResult, Fetcher, Hop};
use crate::politeness::{Limiter, retry_after_of, unsupported_delay};
use crate::record;
use crate::robots::{RobotsRules, fetch_robots};
use crate::scope::SiteScope;

/// The longest line taken as an address: the crawl's own limit.
pub use codoseo_core::url::MAX_URL_LEN;
/// Rejected lines kept with their text; past this many only the count goes on.
pub const MAX_REJECTED_KEPT: usize = 1000;
/// Shown text of a rejected line, in characters.
const MAX_SHOWN: usize = 200;

/// How the input is laid out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputKind {
    /// One address per line (pasted text, a `.txt` file). Anything after a tab or a space on a
    /// line is another column and is ignored.
    Lines,
    /// A CSV file: the first column of each row; quoted cells are read as CSV quotes them.
    Csv,
}

/// Why a line was not taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Rejection {
    /// Not an http or https address, nor a path starting with `/`.
    NotAWebAddress,
    /// An address on another site.
    NotThisSite,
    /// The same address as an earlier line.
    Duplicate,
    /// Past the most addresses one check takes.
    OverTheLimit,
    /// A path, with no site address to resolve it against (the CLI without `--base`).
    NoBase,
}

impl Rejection {
    pub fn slug(self) -> &'static str {
        match self {
            Rejection::NotAWebAddress => "not_a_web_address",
            Rejection::NotThisSite => "not_this_site",
            Rejection::Duplicate => "duplicate",
            Rejection::OverTheLimit => "over_the_limit",
            Rejection::NoBase => "no_base",
        }
    }

    /// The reason in a few plain words.
    pub fn reason(self) -> &'static str {
        match self {
            Rejection::NotAWebAddress => "Not a web address",
            Rejection::NotThisSite => "Not this site",
            Rejection::Duplicate => "Duplicate",
            Rejection::OverTheLimit => "Over the limit",
            Rejection::NoBase => "A path, but no site address to add it to",
        }
    }
}

/// A line that was not taken.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RejectedLine {
    /// 1-based, as an editor counts lines.
    pub line: usize,
    /// The line's address cell, cut to a readable length.
    pub text: String,
    pub why: Rejection,
    /// For a duplicate: the line it repeats.
    pub first_line: Option<usize>,
}

/// What [`parse_list`] made of the input.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedList {
    /// The addresses to check, in the order listed, each once.
    pub urls: Vec<Url>,
    /// The lines not taken, in order, at most [`MAX_REJECTED_KEPT`].
    pub rejected: Vec<RejectedLine>,
    /// Lines not taken past [`MAX_REJECTED_KEPT`], counted only.
    pub rejected_more: usize,
    /// Every line not taken, by reason.
    pub counts: Vec<(Rejection, usize)>,
}

impl ParsedList {
    /// How many lines were not taken.
    pub fn rejected_total(&self) -> usize {
        self.rejected.len() + self.rejected_more
    }

    pub fn count(&self, why: Rejection) -> usize {
        self.counts
            .iter()
            .find(|(r, _)| *r == why)
            .map_or(0, |(_, n)| *n)
    }

    fn reject(&mut self, line: usize, text: &str, why: Rejection, first_line: Option<usize>) {
        match self.counts.iter_mut().find(|(r, _)| *r == why) {
            Some((_, n)) => *n += 1,
            None => self.counts.push((why, 1)),
        }
        if self.rejected.len() >= MAX_REJECTED_KEPT {
            self.rejected_more += 1;
            return;
        }
        let mut shown: String = text.chars().take(MAX_SHOWN).collect();
        if text.chars().count() > MAX_SHOWN {
            shown.push_str("...");
        }
        self.rejected.push(RejectedLine {
            line,
            text: shown,
            why,
            first_line,
        });
    }
}

/// What [`parse_list`] accepts.
#[derive(Debug, Clone)]
pub struct ListRules {
    /// What relative paths (`/old-page`) are resolved against: the site's start address. `None`
    /// rejects them ([`Rejection::NoBase`]).
    pub base: Option<Url>,
    /// The site's hosts ([`SiteScope`], with its subdomain setting): an address elsewhere is
    /// [`Rejection::NotThisSite`]. `None` takes any host (the CLI: the operator owns the tool).
    pub scope: Option<SiteScope>,
    /// The most addresses taken; later ones are [`Rejection::OverTheLimit`].
    pub max_urls: usize,
}

/// Reads a list of addresses (see the module docs). Blank lines are skipped; a byte order mark,
/// CRLF line ends and quoted CSV cells are read as meant.
pub fn parse_list(text: &str, kind: InputKind, rules: &ListRules) -> ParsedList {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut out = ParsedList::default();
    let mut seen: HashMap<String, usize> = HashMap::new();
    // `lines` ends lines at `\n` and `\r\n`; an old Mac file ends them at `\r` alone.
    let lines = text.lines().flat_map(|l| l.split('\r'));
    for (i, raw) in lines.enumerate() {
        let line_no = i + 1;
        let cell = match kind {
            InputKind::Lines => std::borrow::Cow::Borrowed(first_token(raw)),
            InputKind::Csv => std::borrow::Cow::Owned(first_csv_cell(raw)),
        };
        let cell = cell.trim();
        if cell.is_empty() {
            continue;
        }
        let url = match address(cell, rules) {
            Ok(url) => url,
            Err(why) => {
                out.reject(line_no, cell, why, None);
                continue;
            }
        };
        if let Some(&first) = seen.get(url.as_str()) {
            out.reject(line_no, cell, Rejection::Duplicate, Some(first));
            continue;
        }
        if out.urls.len() >= rules.max_urls {
            out.reject(line_no, cell, Rejection::OverTheLimit, None);
            continue;
        }
        seen.insert(url.as_str().to_owned(), line_no);
        out.urls.push(url);
    }
    out
}

/// The text before the first tab or space: the address column of a pasted line.
fn first_token(line: &str) -> &str {
    let line = line.trim();
    line.split(|c: char| c == '\t' || c.is_whitespace())
        .next()
        .unwrap_or("")
}

/// The first cell of a CSV row, unquoted.
fn first_csv_cell(line: &str) -> String {
    let line = line.trim_start();
    let Some(rest) = line.strip_prefix('"') else {
        return line.split(',').next().unwrap_or("").to_owned();
    };
    let mut cell = String::new();
    let mut chars = rest.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '"' {
            if chars.peek() == Some(&'"') {
                cell.push('"');
                chars.next();
            } else {
                break;
            }
        } else {
            cell.push(c);
        }
    }
    cell
}

/// One cell as an address under `rules`.
fn address(cell: &str, rules: &ListRules) -> Result<Url, Rejection> {
    if cell.len() > MAX_URL_LEN || cell.chars().any(char::is_control) {
        return Err(Rejection::NotAWebAddress);
    }
    let lower = cell.to_ascii_lowercase();
    let url = if lower.starts_with("http://") || lower.starts_with("https://") {
        let parsed = Url::parse(cell).map_err(|_| Rejection::NotAWebAddress)?;
        normalize(&parsed, cell).ok_or(Rejection::NotAWebAddress)?
    } else if cell.starts_with('/') {
        // `/old-page`, or `//host/path` with the site's scheme.
        let base = rules.base.as_ref().ok_or(Rejection::NoBase)?;
        normalize(base, cell).ok_or(Rejection::NotAWebAddress)?
    } else if let Some(url) = bare_host(cell) {
        // `www.example.com/old-page`: taken as https, but only when it names a host this list
        // may hold (any host without a site), so `old-page.html` isn't read as a host.
        match &rules.scope {
            Some(scope) if !scope.is_internal(&url) => return Err(Rejection::NotAWebAddress),
            _ => url,
        }
    } else {
        return Err(Rejection::NotAWebAddress);
    };
    if !url.username().is_empty() || url.password().is_some() || url.as_str().len() > MAX_URL_LEN {
        return Err(Rejection::NotAWebAddress);
    }
    if let Some(scope) = &rules.scope
        && !scope.is_internal(&url)
    {
        return Err(Rejection::NotThisSite);
    }
    Ok(url)
}

/// `www.example.com/page` read as `https://www.example.com/page`, when the part before the first
/// `/` looks like a host name (letters, digits, `-` and dots, with a dot and a letter after the
/// last one). Anything with another scheme (`mailto:`, `ftp://`) is not.
fn bare_host(cell: &str) -> Option<Url> {
    let host = cell.split(['/', '?', '#']).next()?;
    let host_only = host.split(':').next()?;
    let tld = host_only.rsplit('.').next()?;
    let looks_like_host = host_only.contains('.')
        && host_only
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.')
        && tld.len() >= 2
        && tld.chars().all(|c| c.is_ascii_alphabetic());
    if !looks_like_host || cell.contains("://") {
        return None;
    }
    // A port is fine (`example.com:8080/a`); `mailto:x@y.com` has no dot before its colon.
    if host != host_only
        && !host[host_only.len() + 1..]
            .chars()
            .all(|c| c.is_ascii_digit())
    {
        return None;
    }
    let candidate = format!("https://{cell}");
    let parsed = Url::parse(&candidate).ok()?;
    normalize(&parsed, &candidate)
}

/// How robots.txt is read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RobotsMode {
    /// Obey each host's robots.txt, except where the site's access settings ignore it (on the
    /// hosts they cover), as a crawl of the site does.
    #[default]
    AsTheSite,
    /// Fetch everything, robots.txt notwithstanding (the CLI's `--ignore-robots`).
    IgnoreEverywhere,
}

/// Where a listed URL ended: the final response, kept small. The page itself (its body and
/// fields) is judged as it arrives and dropped, so a check holds a few short strings per URL.
#[derive(Debug, Clone)]
pub struct Landed {
    /// The URL that gave the final response.
    pub url: Url,
    pub status: u16,
    pub indexability: Indexability,
    /// The page checks that fail on it, by slug, when it answered 2xx with HTML; `None` when it
    /// was not fetched as an HTML page.
    pub issues: Option<Vec<String>>,
}

/// What happened to one listed URL.
#[derive(Debug, Clone)]
pub struct ListFetch {
    /// The URL as listed.
    pub url: Url,
    /// Every redirect on the way, in order. Each address is at most [`MAX_URL_LEN`] bytes: a
    /// redirect to a longer one ends the chain ([`Ending::RedirectTooLong`]).
    pub hops: Vec<Hop>,
    /// The final response; `None` when no response came.
    pub landed: Option<Landed>,
    pub ending: Ending,
    /// Why there is no final response, in plain words (always one of ours).
    pub note: Option<String>,
}

impl ListFetch {
    fn without_response(url: &Url, ending: Ending, note: impl Into<String>) -> ListFetch {
        ListFetch {
            url: url.clone(),
            hops: Vec::new(),
            landed: None,
            ending,
            note: Some(note.into()),
        }
    }

    /// What it holds, in bytes, near enough: its strings plus a fixed overhead per string.
    pub fn size(&self) -> usize {
        const PER: usize = 64;
        let landed = self.landed.as_ref().map_or(0, |l| {
            l.url.as_str().len()
                + PER
                + l.issues
                    .as_ref()
                    .map_or(0, |i| i.iter().map(|s| s.len() + PER).sum())
        });
        PER + self.url.as_str().len()
            + self
                .hops
                .iter()
                .map(|h| h.url.as_str().len() + PER)
                .sum::<usize>()
            + landed
            + self.note.as_ref().map_or(0, |n| n.len() + PER)
    }
}

/// What [`check_list`] gives back.
#[derive(Debug, Clone)]
pub struct ListRun {
    /// One per listed URL, in the order listed.
    pub fetches: Vec<ListFetch>,
    /// Why the check stopped before the end of the list, if it did.
    pub stopped: Option<String>,
    /// It stopped because [`ListHooks::cancel`] was set.
    pub cancelled: bool,
    pub duration_ms: u64,
    /// Requests sent, robots.txt and every redirect hop counted.
    pub requests: u32,
}

/// The most a list check's results may hold in memory ([`ListFetch::size`] summed). Normal lists
/// use a few hundred bytes a URL (2,000 URLs, well under 1 MB); only very long redirect addresses
/// get near it. Past it the check stops and the rest of the list is reported as not checked.
pub const RESULTS_BUDGET: usize = 16 * 1024 * 1024;

/// The note on URLs left unchecked when time ran out.
pub const TIME_LIMIT_NOTE: &str = "The check reached its time limit before this address";
/// The note on URLs left unchecked when the owner cancelled the check.
pub const CANCELLED_NOTE: &str = "The check was cancelled before this address";
/// The note on URLs left unchecked when the results reached [`RESULTS_BUDGET`].
pub const BUDGET_NOTE: &str = "The check reached its size limit (the site's redirects lead to very \
     long addresses), so it stopped before this address";
const BLOCKED_NOTE: &str =
    "The site refused our requests, so the check stopped before this address";
const UNREACHABLE_NOTE: &str =
    "The site stopped answering, so the check stopped before this address";

/// What the caller adds to a run.
pub struct ListHooks<'a> {
    /// The page checks for a final page that answered 2xx with HTML, by slug.
    pub judge: &'a (dyn Fn(&PageRecord) -> Vec<String> + Send + Sync),
    /// Told the number of URLs settled so far and the total.
    pub on_progress: &'a (dyn Fn(usize, usize) + Send + Sync),
    /// Set to stop at the next URL: what was checked is kept, the rest is not checked.
    pub cancel: Option<&'a AtomicBool>,
    /// The most the results may hold; `None` is [`RESULTS_BUDGET`].
    pub budget: Option<usize>,
}

/// Fetches each of `urls` once, following its redirects, under `cfg`'s pace, limits, access
/// settings and address policy (see the module docs). `cfg.start_url` is the site, for the hosts
/// the access settings cover; `cfg.limits.max_duration` is the time cap. A redirect to an address
/// longer than [`MAX_URL_LEN`] is not followed, and the results are held under
/// [`RESULTS_BUDGET`].
pub async fn check_list(
    cfg: &CrawlConfig,
    urls: &[Url],
    robots: RobotsMode,
    hooks: ListHooks<'_>,
) -> Result<ListRun, CrawlError> {
    let fetcher = fetcher_with(cfg, Some(MAX_URL_LEN))?;
    run_list(cfg, &fetcher, urls, robots, hooks).await
}

async fn run_list(
    cfg: &CrawlConfig,
    fetcher: &Fetcher,
    urls: &[Url],
    robots: RobotsMode,
    hooks: ListHooks<'_>,
) -> Result<ListRun, CrawlError> {
    let started = Instant::now();
    let global = Arc::new(Semaphore::new(cfg.politeness.max_in_flight.max(1) as usize));
    let limiter = Limiter::new(&cfg.politeness, None, global);
    let mut run = ListState {
        robots: HashMap::new(),
        mode: robots,
        ignore_robots: cfg.access.ignore_robots,
        access_scope: AccessScope::new(&cfg.start_url, cfg.settings.subdomains),
        results: vec![None; urls.len()],
        done: 0,
        held: 0,
        budget: hooks.budget.unwrap_or(RESULTS_BUDGET),
        retried: HashSet::new(),
        blocked_streak: 0,
        consecutive_failures: 0,
        max_failures: cfg.politeness.max_consecutive_failures.max(1),
        max_blocked: cfg.politeness.max_blocked_responses.max(1),
        politeness: cfg.politeness.clone(),
        stopped: None,
    };
    let cancelled = || hooks.cancel.is_some_and(|c| c.load(Ordering::Relaxed));
    let deadline = started + cfg.limits.max_duration;
    let fetch_timeout = cfg.limits.request_timeout.saturating_mul(2);
    let connections = cfg.politeness.per_site_connections.max(1) as usize;
    let mut queue: VecDeque<usize> = (0..urls.len()).collect();
    let mut in_flight = FuturesUnordered::new();
    let progress = |run: &ListState| (hooks.on_progress)(run.done, urls.len());

    while run.stopped.is_none() {
        while in_flight.len() < connections && run.stopped.is_none() {
            if cancelled() {
                run.stopped = Some(CANCELLED_NOTE);
                break;
            }
            let Some(i) = queue.pop_front() else { break };
            let url = &urls[i];
            match run.host_rules(fetcher, &limiter, url, deadline).await {
                HostRobots::Failed(note) => {
                    run.settle(i, ListFetch::without_response(url, Ending::Failed, note));
                    progress(&run);
                }
                HostRobots::Rules(rules) if !rules.allowed(url.as_str()) => {
                    run.settle(
                        i,
                        ListFetch::without_response(
                            url,
                            Ending::RobotsBlocked,
                            "robots.txt does not let our checker fetch this address",
                        ),
                    );
                    progress(&run);
                }
                HostRobots::Rules(_) => {
                    in_flight.push(fetch_one(
                        fetcher,
                        &limiter,
                        i,
                        url,
                        deadline,
                        fetch_timeout,
                    ));
                }
            }
            if Instant::now() >= deadline {
                run.stopped = Some(TIME_LIMIT_NOTE);
            }
        }
        if in_flight.is_empty() || run.stopped.is_some() {
            break;
        }
        tokio::select! {
            biased;
            () = sleep_until(deadline) => run.stopped = Some(TIME_LIMIT_NOTE),
            Some((i, res)) = in_flight.next() => {
                if Instant::now() >= deadline {
                    run.stopped = Some(TIME_LIMIT_NOTE);
                } else if let Some(fetch) = run.on_result(fetcher, &limiter, i, &urls[i], res, hooks.judge) {
                    run.settle(i, fetch);
                    progress(&run);
                } else {
                    // A first 429 or 503: once more, after the back-off.
                    queue.push_front(i);
                }
                if cancelled() {
                    run.stopped = Some(CANCELLED_NOTE);
                }
            }
        }
    }
    let note = run.stopped;
    let fetches = run
        .results
        .into_iter()
        .zip(urls)
        .map(|(r, url)| {
            r.unwrap_or_else(|| {
                ListFetch::without_response(
                    url,
                    Ending::NotChecked,
                    note.unwrap_or(TIME_LIMIT_NOTE),
                )
            })
        })
        .collect();
    Ok(ListRun {
        fetches,
        stopped: note.map(str::to_owned),
        cancelled: note == Some(CANCELLED_NOTE),
        duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        requests: fetcher.requests(),
    })
}

/// What robots.txt says for one host.
#[derive(Clone)]
enum HostRobots {
    Rules(Arc<RobotsRules>),
    /// Nothing on the host may be fetched, with why (robots.txt answered 429 or 5xx, or the host
    /// is an address that is not allowed).
    Failed(String),
}

struct ListState {
    /// By [`host_of`].
    robots: HashMap<String, HostRobots>,
    mode: RobotsMode,
    /// The owner asked to ignore robots.txt on the hosts `access_scope` covers.
    ignore_robots: bool,
    access_scope: AccessScope,
    results: Vec<Option<ListFetch>>,
    done: usize,
    /// [`ListFetch::size`] of the results so far, and the most they may hold.
    held: usize,
    budget: usize,
    /// URLs already retried once after a 429 or 503, by index.
    retried: HashSet<usize>,
    blocked_streak: u32,
    consecutive_failures: u32,
    max_failures: u32,
    /// `Politeness::max_blocked_responses`: this many 429 responses in a row stop the check.
    max_blocked: u32,
    stopped: Option<&'static str>,
    /// The check's pacing settings: a host asking for a longer `Crawl-delay` is not checked.
    politeness: Politeness,
}

impl ListState {
    /// Keeps a result, unless it would take the results past [`RESULTS_BUDGET`]: then the check
    /// stops and this URL counts as not checked.
    fn settle(&mut self, i: usize, fetch: ListFetch) {
        let size = fetch.size();
        if self.held + size > self.budget {
            self.stopped.get_or_insert(BUDGET_NOTE);
            return;
        }
        self.held += size;
        if self.results[i].is_none() {
            self.done += 1;
        }
        self.results[i] = Some(fetch);
    }

    /// robots.txt for `url`'s host, read once per host through the limiter. As in a crawl, a
    /// file that can't be fetched allows everything and a 429 or 5xx keeps us off the host; its
    /// crawl delay slows the whole check.
    async fn host_rules(
        &mut self,
        fetcher: &Fetcher,
        limiter: &Limiter,
        url: &Url,
        deadline: Instant,
    ) -> HostRobots {
        let key = host_of(url);
        if let Some(found) = self.robots.get(&key) {
            return found.clone();
        }
        let ignore = match self.mode {
            RobotsMode::IgnoreEverywhere => true,
            RobotsMode::AsTheSite => self.ignore_robots && self.access_scope.applies(url),
        };
        let fetched = timeout_at(deadline, async {
            let _permit = limiter.acquire().await;
            fetch_robots(fetcher, url).await
        })
        .await;
        let entry = match fetched {
            Ok(Ok((_, file))) if file.status == 429 || file.status >= 500 => {
                HostRobots::Failed(format!(
                    "robots.txt answered HTTP {}, so nothing on this host may be fetched for now",
                    file.status
                ))
            }
            Ok(Ok((_, file))) if matches!(file.status, 401 | 403) => HostRobots::Failed(format!(
                "robots.txt answered HTTP {}, so nothing on this host is requested",
                file.status
            )),
            Ok(Err(FetchError::Halted(h))) => HostRobots::Failed(format!(
                "Not requested: robots.txt was refused ({})",
                h.describe()
            )),
            Ok(Ok((rules, _))) => match unsupported_delay(&self.politeness, rules.crawl_delay()) {
                Some(msg) => HostRobots::Failed(msg),
                None => HostRobots::Rules(Arc::new(rules.ignoring(ignore))),
            },
            Ok(Err(FetchError::Blocked(_))) => {
                HostRobots::Failed("The address is not allowed".to_owned())
            }
            // No answer at all allows everything, as for a crawl.
            _ => HostRobots::Rules(Arc::new(RobotsRules::from_status(404).ignoring(ignore))),
        };
        if let HostRobots::Rules(rules) = &entry {
            limiter.set_crawl_delay(rules.crawl_delay());
        }
        self.robots.insert(key, entry.clone());
        entry
    }

    /// Turns one finished fetch into its result, keeping the streaks that stop the check. `None`
    /// for a first 429 or 503, which is tried once more.
    fn on_result(
        &mut self,
        fetcher: &Fetcher,
        limiter: &Limiter,
        i: usize,
        url: &Url,
        res: Result<FetchResult, FetchError>,
        judge: &(dyn Fn(&PageRecord) -> Vec<String> + Send + Sync),
    ) -> Option<ListFetch> {
        match &res {
            Ok(r) => {
                // A 401 or 403 stops requests to that host at once (the fetcher sends it nothing
                // more); a run of 429s stops the whole check.
                if r.status == 429 {
                    self.blocked_streak += 1;
                } else {
                    self.blocked_streak = 0;
                }
                if r.status >= 500 {
                    self.consecutive_failures += 1;
                } else {
                    self.consecutive_failures = 0;
                }
                limiter.on_response(r.status, retry_after_of(&r.headers));
                if matches!(r.status, 429 | 503)
                    && fetcher.halt_for(&r.final_url).is_none()
                    && self.retried.insert(i)
                {
                    self.check_stops();
                    return None;
                }
            }
            Err(FetchError::Timeout | FetchError::Connect(_)) => {
                self.consecutive_failures += 1;
            }
            Err(_) => {}
        }
        self.check_stops();
        Some(fetched(url, res, judge))
    }

    fn check_stops(&mut self) {
        if self.stopped.is_some() {
            return;
        }
        if self.blocked_streak >= self.max_blocked {
            self.stopped = Some(BLOCKED_NOTE);
        } else if self.consecutive_failures >= self.max_failures {
            self.stopped = Some(UNREACHABLE_NOTE);
        }
    }
}

/// One fetch: wait for the limiter, then fetch within `limit` and the deadline.
async fn fetch_one(
    fetcher: &Fetcher,
    limiter: &Limiter,
    i: usize,
    url: &Url,
    deadline: Instant,
    limit: Duration,
) -> (usize, Result<FetchResult, FetchError>) {
    let _permit = limiter.acquire().await;
    let until = deadline.min(Instant::now() + limit);
    let res = timeout_at(until, fetcher.fetch(url))
        .await
        .unwrap_or(Err(FetchError::Timeout));
    (i, res)
}

/// The result of one fetch of a listed URL. The final page is judged here and only what the
/// results keep is held on to.
fn fetched(
    url: &Url,
    res: Result<FetchResult, FetchError>,
    judge: &(dyn Fn(&PageRecord) -> Vec<String> + Send + Sync),
) -> ListFetch {
    let mut res = match res {
        Ok(res) => res,
        Err(e) => {
            let (ending, hops, note) = match e {
                FetchError::RedirectLoop { chain } => (
                    Ending::Loop,
                    chain,
                    "The redirects lead back to an address already visited",
                ),
                FetchError::TooManyRedirects { chain } => (
                    Ending::TooManyRedirects,
                    chain,
                    "The redirects went on past the most we follow",
                ),
                FetchError::RedirectTooLong { chain } => (
                    Ending::RedirectTooLong,
                    chain,
                    "A redirect leads to an address over 2,048 characters, which we don't follow",
                ),
                FetchError::Timeout => (Ending::Failed, Vec::new(), "No answer in time"),
                FetchError::Connect(_) => (Ending::Failed, Vec::new(), "Could not connect"),
                FetchError::Blocked(_) => (
                    Ending::Failed,
                    Vec::new(),
                    "The address, or one it redirects to, is not allowed",
                ),
                FetchError::Halted(_) => (
                    Ending::Failed,
                    Vec::new(),
                    "Not requested: the site refused an earlier request",
                ),
                FetchError::InvalidRedirect { .. } => (
                    Ending::Failed,
                    Vec::new(),
                    "A redirect points to an address that can't be followed",
                ),
                FetchError::Http(_) | FetchError::Client(_) => {
                    (Ending::Failed, Vec::new(), "The request failed")
                }
            };
            return ListFetch {
                url: url.clone(),
                hops,
                landed: None,
                ending,
                note: Some(note.to_owned()),
            };
        }
    };
    let hops = std::mem::take(&mut res.chain);
    let final_url =
        normalize(&res.final_url, res.final_url.as_str()).unwrap_or_else(|| res.final_url.clone());
    let scope = SiteScope::new(&final_url);
    // Without hops of its own, the response gives exactly one record: the page itself.
    let landed = record::from_fetch(&final_url, None, |_| false, &res, &scope, |_| false)
        .into_iter()
        .next()
        .map(|b| {
            let page = b.record;
            Landed {
                issues: page.is_html_ok().then(|| judge(&page)),
                url: page.url,
                status: page.status,
                indexability: page.indexability,
            }
        });
    ListFetch {
        url: url.clone(),
        hops,
        landed,
        ending: Ending::Answered { status: res.status },
        note: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn site_rules(max: usize) -> ListRules {
        ListRules {
            base: Some(Url::parse("https://www.example.com/").unwrap()),
            scope: Some(SiteScope::new(
                &Url::parse("https://www.example.com/").unwrap(),
            )),
            max_urls: max,
        }
    }

    fn urls(p: &ParsedList) -> Vec<&str> {
        p.urls.iter().map(Url::as_str).collect()
    }

    fn reasons(p: &ParsedList) -> Vec<(usize, Rejection)> {
        p.rejected.iter().map(|r| (r.line, r.why)).collect()
    }

    /// Under the cloud's address policy, a chain that starts on a name and redirects to a
    /// private address is refused at that hop and reported; the private address gets nothing.
    #[tokio::test]
    async fn a_redirect_to_a_private_address_is_refused_at_that_hop() {
        use codoseo_core::crawl::{AddressPolicy, CrawlLimits, Politeness, USER_AGENT};
        use std::sync::atomic::AtomicUsize;

        // `/hop` redirects to this same server by its private IP literal (the port from the
        // request's Host header); `/secret` counts its requests.
        let secret_hits = Arc::new(AtomicUsize::new(0));
        let hits = Arc::clone(&secret_hits);
        let router = axum::Router::new().fallback(axum::routing::any(
            move |uri: axum::http::Uri, headers: axum::http::HeaderMap| {
                let hits = Arc::clone(&hits);
                async move {
                    use axum::response::IntoResponse;
                    let host = headers
                        .get("host")
                        .and_then(|h| h.to_str().ok())
                        .unwrap_or_default()
                        .to_owned();
                    let port = host.rsplit(':').next().unwrap_or_default().to_owned();
                    match uri.path() {
                        "/hop" => (
                            axum::http::StatusCode::FOUND,
                            [("location", format!("http://127.0.0.1:{port}/secret"))],
                        )
                            .into_response(),
                        "/secret" => {
                            hits.fetch_add(1, Ordering::SeqCst);
                            "secret".into_response()
                        }
                        _ => axum::http::StatusCode::NOT_FOUND.into_response(),
                    }
                }
            },
        ));
        let server = codoseo_testkit::TestServer::start(router).await;
        let port = server.url("/").port().unwrap();
        let start = Url::parse(&format!("http://localhost:{port}/")).unwrap();
        let cfg = CrawlConfig {
            start_url: start.clone(),
            limits: CrawlLimits {
                request_timeout: Duration::from_secs(2),
                max_duration: Duration::from_secs(20),
                ..CrawlLimits::default()
            },
            politeness: Politeness {
                requests_per_sec: 1000.0,
                ..Politeness::default()
            },
            address_policy: AddressPolicy::Public,
            user_agent: USER_AGENT.to_owned(),
            site_signals: false,
            extra_seeds: Vec::new(),
            settings: Default::default(),
            access: Default::default(),
        };
        let mut fc = crate::fetch::FetcherConfig::new(AddressPolicy::Public);
        fc.max_url_len = Some(MAX_URL_LEN);
        let fetcher = Fetcher::without_dns_guard(fc).unwrap();
        let urls = [start.join("/hop").unwrap()];
        let hooks = ListHooks {
            judge: &|_| Vec::new(),
            on_progress: &|_, _| {},
            cancel: None,
            budget: None,
        };
        let out = run_list(&cfg, &fetcher, &urls, RobotsMode::AsTheSite, hooks)
            .await
            .unwrap();
        let f = &out.fetches[0];
        assert_eq!(f.ending, Ending::Failed);
        assert_eq!(
            f.note.as_deref(),
            Some("The address, or one it redirects to, is not allowed")
        );
        assert_eq!(out.requests, 2, "robots.txt and the first hop, by name");
        assert_eq!(
            secret_hits.load(Ordering::SeqCst),
            0,
            "the private address gets nothing"
        );
    }

    #[test]
    fn paths_and_full_addresses_are_taken_and_normalised() {
        let text = "/old-page\nhttps://example.com/a#top\nHTTP://WWW.EXAMPLE.COM/b?\n\
                    www.example.com/c\n//example.com/d\n";
        let p = parse_list(text, InputKind::Lines, &site_rules(100));
        assert_eq!(
            urls(&p),
            [
                "https://www.example.com/old-page",
                "https://example.com/a",
                "http://www.example.com/b",
                "https://www.example.com/c",
                "https://example.com/d",
            ]
        );
        assert!(p.rejected.is_empty());
    }

    #[test]
    fn every_line_not_taken_says_why() {
        let text = "/a\nhttps://other.org/x\nnot a url\nmailto:me@example.com\n/a\n\
                    ftp://example.com/f\nold-page.html\nhttps://user:pw@example.com/\n/b\n/c\n";
        let p = parse_list(text, InputKind::Lines, &site_rules(2));
        assert_eq!(
            urls(&p),
            ["https://www.example.com/a", "https://www.example.com/b"]
        );
        assert_eq!(
            reasons(&p),
            [
                (2, Rejection::NotThisSite),
                // "not a url": the first word is the address column.
                (3, Rejection::NotAWebAddress),
                (4, Rejection::NotAWebAddress),
                (5, Rejection::Duplicate),
                (6, Rejection::NotAWebAddress),
                (7, Rejection::NotAWebAddress),
                (8, Rejection::NotAWebAddress),
                (10, Rejection::OverTheLimit),
            ]
        );
        assert_eq!(p.rejected[3].first_line, Some(1));
        assert_eq!(p.count(Rejection::NotAWebAddress), 5);
        assert_eq!(p.rejected_total(), 8);
    }

    #[test]
    fn the_subdomain_setting_and_shared_hosts_decide_what_is_this_site() {
        let start = Url::parse("https://www.example.com/").unwrap();
        let mut rules = site_rules(10);
        let text = "https://blog.example.com/a\nhttps://example.com.evil.org/\n";
        let p = parse_list(text, InputKind::Lines, &rules);
        assert_eq!(p.count(Rejection::NotThisSite), 2);
        rules.scope = Some(SiteScope::new(&start).with_subdomains(true));
        let p = parse_list(text, InputKind::Lines, &rules);
        assert_eq!(urls(&p), ["https://blog.example.com/a"]);
        assert_eq!(p.count(Rejection::NotThisSite), 1);

        // A site on a shared host never takes in its neighbours, subdomains or not.
        let me = Url::parse("https://me.github.io/").unwrap();
        let rules = ListRules {
            base: Some(me.clone()),
            scope: Some(SiteScope::new(&me).with_subdomains(true)),
            max_urls: 10,
        };
        let p = parse_list(
            "https://you.github.io/\nhttps://x.me.github.io/\n/ok\n",
            InputKind::Lines,
            &rules,
        );
        assert_eq!(urls(&p), ["https://me.github.io/ok"]);
        assert_eq!(p.count(Rejection::NotThisSite), 2);
    }

    #[test]
    fn listed_urls_are_kept_exactly_as_written() {
        // The list wins over the site's paths to skip and keep to (they are not consulted at
        // all), and query parameters are never stripped: a migration check is about the exact
        // address.
        let p = parse_list(
            "/cart/1?utm_source=old&b=2\n/shop?a=1\n",
            InputKind::Lines,
            &site_rules(10),
        );
        assert_eq!(
            urls(&p),
            [
                "https://www.example.com/cart/1?utm_source=old&b=2",
                "https://www.example.com/shop?a=1"
            ]
        );
        assert!(p.rejected.is_empty());
    }

    #[test]
    fn bom_crlf_tabs_and_blank_lines_are_tolerated() {
        let text = "\u{feff}/a\r\n\r\n/b\t301\r\n  /c   extra words\r/d\n";
        let p = parse_list(text, InputKind::Lines, &site_rules(10));
        assert_eq!(
            urls(&p),
            [
                "https://www.example.com/a",
                "https://www.example.com/b",
                "https://www.example.com/c",
                "https://www.example.com/d",
            ]
        );
        assert!(p.rejected.is_empty());
    }

    #[test]
    fn csv_files_give_their_first_column() {
        let text = "\u{feff}Address,Status\r\n\"https://example.com/a,b\",301\r\n\
                    /plain,200\r\n\"/quoted \"\"x\"\"\",404\r\n,empty\r\n";
        let p = parse_list(text, InputKind::Csv, &site_rules(10));
        assert_eq!(
            urls(&p),
            [
                "https://example.com/a,b",
                "https://www.example.com/plain",
                "https://www.example.com/quoted%20%22x%22",
            ]
        );
        // The heading is shown back, not dropped silently.
        assert_eq!(reasons(&p), [(1, Rejection::NotAWebAddress)]);
        assert_eq!(p.rejected[0].text, "Address");
    }

    #[test]
    fn without_a_site_any_host_is_taken_and_paths_need_a_base() {
        let rules = ListRules {
            base: None,
            scope: None,
            max_urls: 10,
        };
        let p = parse_list(
            "https://a.example/x\nb.example.org/y\n/z\n",
            InputKind::Lines,
            &rules,
        );
        assert_eq!(urls(&p), ["https://a.example/x", "https://b.example.org/y"]);
        assert_eq!(reasons(&p), [(3, Rejection::NoBase)]);
    }

    #[test]
    fn long_and_odd_lines_are_refused_and_shown_short() {
        let long = format!("/{}", "a".repeat(MAX_URL_LEN + 10));
        let p = parse_list(&long, InputKind::Lines, &site_rules(10));
        assert_eq!(reasons(&p), [(1, Rejection::NotAWebAddress)]);
        assert!(p.rejected[0].text.chars().count() <= MAX_SHOWN + 3);
        let p = parse_list(
            "javascript:alert(1)\ndata:text/html,x\n",
            InputKind::Lines,
            &site_rules(10),
        );
        assert_eq!(p.count(Rejection::NotAWebAddress), 2);
    }

    #[test]
    fn only_so_many_rejected_lines_are_kept() {
        let text = "x\n".repeat(MAX_REJECTED_KEPT + 5);
        let p = parse_list(&text, InputKind::Lines, &site_rules(10));
        assert_eq!(p.rejected.len(), MAX_REJECTED_KEPT);
        assert_eq!(p.rejected_more, 5);
        assert_eq!(p.count(Rejection::NotAWebAddress), MAX_REJECTED_KEPT + 5);
    }
}
