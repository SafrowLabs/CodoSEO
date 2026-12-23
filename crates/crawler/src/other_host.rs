//! A host that is not the site being crawled: its own robots.txt, read once on first use, and its
//! own pace. Everything we request from someone else's site goes through one of these.

use std::sync::Arc;

use codoseo_core::crawl::Politeness;
use tokio::sync::{OnceCell, Semaphore};
use tokio::time::{Instant, timeout_at};
use url::Url;

use crate::fetch::{FetchError, Fetcher};
use crate::politeness::{Limiter, unsupported_delay};
use crate::robots::{RobotsRules, fetch_robots};

/// Why nothing on a host may be requested.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Closed {
    /// Its robots.txt answered this status (429 or 5xx).
    RobotsStatus(u16),
    /// Its robots.txt asks for a longer `Crawl-delay` than we keep to.
    SlowCrawlDelay,
    /// Its robots.txt could not be read: refused, a blocked address or an unreadable answer.
    RobotsUnread,
}

type Gate = Result<(RobotsRules, Limiter), Closed>;

pub(crate) struct OtherHost {
    gate: OnceCell<Gate>,
    /// Requests in flight at once to this host.
    connections: usize,
}

impl OtherHost {
    pub(crate) fn new(connections: usize) -> OtherHost {
        OtherHost {
            gate: OnceCell::new(),
            connections,
        }
    }

    /// The host's rules and pace, or why nothing on it may be requested. `url` is any address on
    /// the host.
    pub(crate) async fn gate(
        &self,
        fetcher: &Fetcher,
        url: &Url,
        politeness: &Politeness,
        until: Instant,
    ) -> Result<&(RobotsRules, Limiter), Closed> {
        self.gate
            .get_or_init(|| async {
                let fetched = timeout_at(until, fetch_robots(fetcher, url)).await;
                let rules = match fetched {
                    Ok(Ok((_, file))) if file.status == 429 || file.status >= 500 => {
                        return Err(Closed::RobotsStatus(file.status));
                    }
                    Ok(Ok((rules, _))) => rules,
                    // No answer at all allows everything, as on the crawled site.
                    Ok(Err(FetchError::Timeout | FetchError::Connect(_))) => {
                        RobotsRules::from_status(404)
                    }
                    _ => return Err(Closed::RobotsUnread),
                };
                if unsupported_delay(politeness, rules.crawl_delay()).is_some() {
                    return Err(Closed::SlowCrawlDelay);
                }
                let pace = Politeness {
                    per_site_connections: u32::try_from(self.connections).unwrap_or(1),
                    ..politeness.clone()
                };
                let limiter = Limiter::new(
                    &pace,
                    rules.crawl_delay(),
                    Arc::new(Semaphore::new(self.connections)),
                );
                Ok((rules, limiter))
            })
            .await
            .as_ref()
            .map_err(|c| *c)
    }
}
