//! Checks whether pages on other sites link to a site: each listed page is opened once and its
//! HTML read for a link to the site ([`codoseo_core::backlink`]). No link on it is followed.
//!
//! Every host is treated as someone else's: its robots.txt is read first and kept, `Crawl-delay`
//! included, over one connection at the gentle pace ([`Politeness::unproven`]). A redirect is
//! followed one hop at a time, each hop judged by the robots.txt of the host it leads to. A 401,
//! a 403 or a bot challenge stops the host's checks at once. Whatever keeps us from reading a page
//! is reported as [`Reading::Unknown`] with the reason, never as a missing link.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use codoseo_core::backlink::{BacklinkCheck, FoundLink, MAX_TEXT, Reading};
use codoseo_core::crawl::{AddressPolicy, CrawlLimits, Politeness};
use codoseo_core::page::PageFields;
use codoseo_core::url::{MAX_URL_LEN, normalize};
use futures_util::StreamExt;
use futures_util::stream;
use reqwest::header::LOCATION;
use tokio::time::{Instant, timeout_at};
use url::Url;

use crate::extract::{Extracted, Link, extract};
use crate::fetch::{FetchError, FetchResult, Fetcher, FetcherConfig, HaltKind, is_html};
use crate::guard::{GuardError, GuardedResolver, SystemLookup};
use crate::other_host::{Closed, OtherHost};
use crate::politeness::retry_after_of;
use crate::scope::SiteScope;

/// Hosts checked at once; one page at a time on each.
const HOSTS_AT_ONCE: usize = 8;
/// The longest one request may take.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
/// Redirects followed from a listed page.
const MAX_HOPS: usize = 5;
/// The note on a page the check had no time left for.
pub const OUT_OF_TIME: &str = "The check ran out of time before this page";

/// How a run fetches.
#[derive(Debug, Clone)]
pub struct BacklinkConfig {
    pub address_policy: AddressPolicy,
    pub politeness: Politeness,
    /// The longest the whole run may take; pages not reached are [`OUT_OF_TIME`].
    pub max_duration: Duration,
}

impl BacklinkConfig {
    pub fn new(address_policy: AddressPolicy, max_duration: Duration) -> BacklinkConfig {
        BacklinkConfig {
            address_policy,
            politeness: Politeness::unproven(),
            max_duration,
        }
    }
}

/// The addresses that count as the site: its host, with and without `www.`, and the hosts below.
pub fn site_scope(site: &Url) -> SiteScope {
    SiteScope::new(site).with_subdomains(true)
}

/// Checks each of `pages` for a link to `site`. The results are in the order of `pages`;
/// `on_result` hears each one as it settles.
pub async fn check_backlinks(
    cfg: &BacklinkConfig,
    site: &Url,
    pages: &[Url],
    on_result: &(dyn Fn(usize, &BacklinkCheck) + Send + Sync),
) -> Result<Vec<BacklinkCheck>, FetchError> {
    let run = Run {
        fetcher: Fetcher::new(FetcherConfig::new(cfg.address_policy))?,
        scope: site_scope(site),
        politeness: cfg.politeness.clone(),
        hosts: Mutex::new(HashMap::new()),
        until: Instant::now() + cfg.max_duration,
    };
    // Grouped by host, so a host with a long Crawl-delay holds up its own pages only.
    let mut groups: Vec<(String, Vec<usize>)> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    for (i, page) in pages.iter().enumerate() {
        let host = authority(page);
        let at = *index.entry(host.clone()).or_insert_with(|| {
            groups.push((host, Vec::new()));
            groups.len() - 1
        });
        groups[at].1.push(i);
    }
    let run = &run;
    let checked: Vec<Vec<(usize, BacklinkCheck)>> =
        stream::iter(groups.into_iter().map(|(_, list)| async move {
            let mut out = Vec::with_capacity(list.len());
            for i in list {
                let check = run.check(&pages[i]).await;
                on_result(i, &check);
                out.push((i, check));
            }
            out
        }))
        .buffer_unordered(HOSTS_AT_ONCE)
        .collect()
        .await;
    let mut results: Vec<Option<BacklinkCheck>> = vec![None; pages.len()];
    for (i, check) in checked.into_iter().flatten() {
        results[i] = Some(check);
    }
    Ok(results
        .into_iter()
        .map(|r| r.expect("every page is in one group"))
        .collect())
}

struct Run {
    fetcher: Fetcher,
    scope: SiteScope,
    politeness: Politeness,
    /// By [`authority`].
    hosts: Mutex<HashMap<String, Arc<OtherHost>>>,
    until: Instant,
}

fn authority(url: &Url) -> String {
    crate::botauth::authority(url).unwrap_or_default()
}

fn host(url: &Url) -> &str {
    url.host_str().unwrap_or_default()
}

impl Run {
    fn host_of(&self, url: &Url) -> Arc<OtherHost> {
        let mut hosts = self
            .hosts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Arc::clone(
            hosts
                .entry(authority(url))
                .or_insert_with(|| Arc::new(OtherHost::new(1))),
        )
    }

    async fn check(&self, page: &Url) -> BacklinkCheck {
        match timeout_at(self.until, self.follow(page)).await {
            Ok(check) => check,
            Err(_) => BacklinkCheck {
                out_of_time: true,
                ..BacklinkCheck::unknown(OUT_OF_TIME)
            },
        }
    }

    /// Opens `page`, following its redirects, and reads the page it ends at.
    async fn follow(&self, page: &Url) -> BacklinkCheck {
        let mut current = page.clone();
        let mut seen: HashSet<String> = HashSet::new();
        loop {
            let answer = self.request(&current).await;
            let reading = match answer {
                Err(reading) => reading,
                Ok(res) => match redirect_target(&current, &res) {
                    None => self.read(&res),
                    Some(Err(why)) => unknown(why),
                    Some(Ok(next)) => {
                        seen.insert(current.as_str().to_owned());
                        if self.scope.is_internal(&next) {
                            // A redirect to the site is not a page with a link on it.
                            Reading::Missing
                        } else if seen.contains(next.as_str()) || seen.len() > MAX_HOPS {
                            unknown("The page redirects too many times")
                        } else {
                            current = next;
                            continue;
                        }
                    }
                },
            };
            return BacklinkCheck {
                reading,
                final_url: (current != *page).then(|| current.to_string()),
                out_of_time: false,
            };
        }
    }

    /// One request, once the host's robots.txt allows it and its pace says so. A first 429 or 503
    /// is tried once more after the pause it asks for, and so is a dropped connection.
    async fn request(&self, url: &Url) -> Result<FetchResult, Reading> {
        let other = self.host_of(url);
        let gate = other
            // Its own limit, not the run's: when the run's time is up, `check` says so.
            .gate(
                &self.fetcher,
                url,
                &self.politeness,
                Instant::now() + REQUEST_TIMEOUT,
            )
            .await;
        let (rules, pace) = match gate {
            Ok(open) => open,
            Err(Closed::RobotsUnread) if name_is_gone(url).await => {
                return Err(Reading::PageGone { status: 0 });
            }
            Err(closed) => {
                return Err(unknown(match closed {
                    Closed::RobotsStatus(s) => format!(
                        "robots.txt on {} answered HTTP {s}, so we open nothing there for now",
                        host(url)
                    ),
                    Closed::SlowCrawlDelay => format!(
                        "robots.txt on {} asks for longer pauses than we can keep",
                        host(url)
                    ),
                    Closed::RobotsUnread => match self.fetcher.halt_for(url) {
                        Some(h) => refused(url, h.status, &h.kind),
                        None => format!("robots.txt on {} could not be read", host(url)),
                    },
                }));
            }
        };
        if !rules.allowed(url.as_str()) {
            return Err(unknown(format!(
                "robots.txt on {} does not let our checker open this page",
                host(url)
            )));
        }
        let max_bytes = CrawlLimits::default().max_page_bytes;
        let mut again = true;
        loop {
            let _permit = pace.acquire().await;
            let limit = Instant::now() + REQUEST_TIMEOUT;
            let sent = timeout_at(limit, self.fetcher.fetch_page_once(url, max_bytes)).await;
            match sent {
                Ok(Ok(res)) => {
                    pace.on_response(res.status, retry_after_of(&res.headers));
                    if let Some(h) = self.fetcher.halt_for(url) {
                        return Err(unknown(refused(url, h.status, &h.kind)));
                    }
                    if again && matches!(res.status, 429 | 503) {
                        again = false;
                        continue;
                    }
                    return Ok(res);
                }
                Ok(Err(FetchError::Connect(_))) if again => again = false,
                Ok(Err(FetchError::Connect(_))) => return Err(Reading::PageGone { status: 0 }),
                Ok(Err(FetchError::Halted(h))) => {
                    return Err(unknown(refused(url, h.status, &h.kind)));
                }
                Ok(Err(FetchError::Blocked(_))) => {
                    return Err(unknown("The address is private or not allowed"));
                }
                Ok(Err(FetchError::Timeout)) | Err(_) => {
                    return Err(unknown("The page took too long to answer"));
                }
                Ok(Err(_)) => return Err(unknown("The page's answer could not be read")),
            }
        }
    }

    /// Reads a final answer for a link to the site.
    fn read(&self, res: &FetchResult) -> Reading {
        match res.status {
            200..=299 => {}
            404 | 410 => return Reading::PageGone { status: res.status },
            s => return unknown(format!("The page answered HTTP {s}")),
        }
        let Some(body) = res
            .body
            .as_ref()
            .filter(|_| is_html(res.content_type.as_deref()))
        else {
            return unknown("The address is a file, not a web page");
        };
        let Extracted {
            mut fields, links, ..
        } = extract(&res.final_url, res.content_type.as_deref(), body);
        fields.x_robots_tag = res.x_robots_tag.clone();
        let ours: Vec<&Link> = links
            .iter()
            .filter(|l| self.scope.is_internal(&l.url))
            .collect();
        let dofollow = |l: &&&Link| !(l.nofollow || l.sponsored || l.ugc);
        let Some(best) = ours.iter().find(dofollow).or(ours.first()) else {
            if res.truncated {
                return unknown("The page is too large to read to the end");
            }
            if needs_scripts(&fields, links.len()) {
                return unknown("The page builds its content with JavaScript, which we don't run");
            }
            return Reading::Missing;
        };
        Reading::Found {
            link: FoundLink {
                anchor: best.anchor.chars().take(MAX_TEXT).collect(),
                target: best.url.to_string(),
                nofollow: best.nofollow,
                sponsored: best.sponsored,
                ugc: best.ugc,
                page_nofollow: fields.is_nofollow(),
                noindex: fields.is_noindex(),
                links: u32::try_from(ours.len()).unwrap_or(u32::MAX),
            },
        }
    }
}

/// Fewer words than this on a page without a link, and a script to load: a "Loading" screen, not
/// a page whose link was removed.
const SHELL_WORDS: u32 = 20;

/// Whether the page's links only exist once its scripts run: an app shell with nothing in it, next
/// to no link beside a notice asking for JavaScript, or neither links nor text beside a script.
fn needs_scripts(fields: &PageFields, links: usize) -> bool {
    let raw = &fields.raw;
    raw.mount.is_some() && raw.mount_empty
        || raw.noscript_js && links < 5
        || raw.scripts_external > 0 && links == 0 && fields.word_count < SHELL_WORDS
}

/// Whether `url`'s host name leads nowhere any more. Asked only when a request to it failed: the
/// guarded client reports a name without an address like a private one, as an address it may not
/// use. A resolver that can't answer for now proves nothing.
async fn name_is_gone(url: &Url) -> bool {
    let Some(url::Host::Domain(name)) = url.host() else {
        return false;
    };
    match GuardedResolver::new(SystemLookup)
        .lookup_checked(name)
        .await
    {
        Err(GuardError::Lookup { reason, .. }) => !is_passing(&reason),
        _ => false,
    }
}

/// The resolver's "ask me later" (glibc's and musl's words), against its "no such name".
fn is_passing(reason: &str) -> bool {
    let reason = reason.to_ascii_lowercase();
    reason.contains("temporary failure") || reason.contains("try again")
}

fn unknown(why: impl Into<String>) -> Reading {
    Reading::Unknown { why: why.into() }
}

fn refused(url: &Url, status: u16, kind: &HaltKind) -> String {
    match kind {
        HaltKind::Challenge(_) => format!("{} asks visitors to prove they are human", host(url)),
        HaltKind::RetryLater(_) => format!("{} asked us to come back later", host(url)),
        HaltKind::Unauthorized | HaltKind::Forbidden => {
            format!("{} refused our checker (HTTP {status})", host(url))
        }
    }
}

/// Where a 3xx answer leads; `None` for any other answer, or one without a `Location`.
fn redirect_target(from: &Url, res: &FetchResult) -> Option<Result<Url, &'static str>> {
    if !(300..400).contains(&res.status) {
        return None;
    }
    let location = res.headers.get(LOCATION)?;
    let location = String::from_utf8_lossy(location.as_bytes());
    Some(
        normalize(from, &location)
            .filter(|u| u.as_str().len() <= MAX_URL_LEN)
            .ok_or("The page redirects to an address we can't open"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_name_that_does_not_exist_is_gone() {
        for gone in [
            "failed to lookup address information: Name or service not known",
            "failed to lookup address information: Name does not resolve",
        ] {
            assert!(!is_passing(gone));
        }
        for passing in [
            "failed to lookup address information: Temporary failure in name resolution",
            "failed to lookup address information: Try again",
        ] {
            assert!(is_passing(passing));
        }
    }
}
