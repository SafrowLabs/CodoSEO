//! Request pacing for one site: a minimum gap between requests, a cap on parallel
//! connections, and a back-off when the site answers 429 or 503.
//!
//! Callers take a [`Permit`] with [`Limiter::acquire`] before every request and report
//! the status with [`Limiter::on_response`] afterwards. Time comes from
//! `tokio::time`, so tests can run on a paused clock.

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime};

use codoseo_core::crawl::Politeness;
use reqwest::header::{HeaderMap, RETRY_AFTER};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::{Instant, sleep_until};

/// The longest `Retry-After` a crawl waits out. A longer one stops it: the fetcher sends that
/// host nothing more ([`crate::fetch::FetcherConfig::halt_on_refusal`]), so the site's request
/// is kept in full either way.
pub const MAX_RETRY_AFTER: Duration = Duration::from_secs(60);

/// Why a crawl can't keep to the site's `Crawl-delay`: it asks for more than
/// `Politeness::max_crawl_delay`. The crawl then stops rather than go faster than asked.
pub fn unsupported_delay(p: &Politeness, delay: Option<Duration>) -> Option<String> {
    let delay = delay?;
    (delay > p.max_crawl_delay).then(|| {
        format!(
            "robots.txt asks for a Crawl-delay of {} s, longer than the {} s CodoSEO can wait \
             between requests, so the crawl stopped",
            fmt_secs(delay),
            fmt_secs(p.max_crawl_delay)
        )
    })
}

fn fmt_secs(d: Duration) -> String {
    let s = d.as_secs_f64();
    if s.fract() == 0.0 {
        format!("{s:.0}")
    } else {
        format!("{s:.1}")
    }
}

struct State {
    interval: Duration,
    /// The back-off's ceiling: `Politeness::max_crawl_delay`, or the site's `Crawl-delay` when
    /// that is longer.
    max_interval: Duration,
    /// The earliest start time still free for the next request.
    next_slot: Instant,
    paused_until: Instant,
}

/// Paces the requests to one site and shares a global in-flight cap with other sites.
pub struct Limiter {
    state: Mutex<State>,
    /// `1 / requests_per_sec`, before any crawl delay or back-off.
    rate_gap: Duration,
    site: Arc<Semaphore>,
    global: Arc<Semaphore>,
}

/// Holds the site and global connection slots until dropped.
#[derive(Debug)]
pub struct Permit {
    _site: OwnedSemaphorePermit,
    _global: OwnedSemaphorePermit,
}

impl Limiter {
    /// The gap between requests is the slower of `1 / requests_per_sec` and the site's
    /// `Crawl-delay`, in full. A delay over `Politeness::max_crawl_delay` is the caller's to
    /// refuse ([`unsupported_delay`]); it is never shortened here.
    pub fn new(p: &Politeness, crawl_delay: Option<Duration>, global: Arc<Semaphore>) -> Limiter {
        let max_interval = p.max_crawl_delay;
        let rate_gap = if p.requests_per_sec.is_finite() && p.requests_per_sec > 0.0 {
            Duration::from_secs_f64(1.0 / f64::from(p.requests_per_sec))
        } else {
            max_interval
        };
        let interval = rate_gap.max(crawl_delay.unwrap_or(Duration::ZERO));
        let now = Instant::now();
        Limiter {
            state: Mutex::new(State {
                interval,
                max_interval: max_interval.max(interval),
                next_slot: now,
                paused_until: now,
            }),
            rate_gap,
            site: Arc::new(Semaphore::new(p.per_site_connections.max(1) as usize)),
            global,
        }
    }

    /// Waits for a site connection, then for this request's start time, then for a
    /// global slot. The start time is reserved before waiting, so concurrent callers
    /// get evenly spaced slots. A pause set while waiting (a 429 or 503 on another
    /// connection) still applies: the request then reserves a new slot after it.
    pub async fn acquire(&self) -> Permit {
        let site = self
            .site
            .clone()
            .acquire_owned()
            .await
            .expect("the site semaphore is never closed");
        loop {
            let slot = {
                let mut s = self.lock();
                let slot = Instant::now().max(s.next_slot).max(s.paused_until);
                s.next_slot = slot + s.interval;
                slot
            };
            sleep_until(slot).await;
            if self.lock().paused_until <= Instant::now() {
                break;
            }
        }
        let global = self
            .global
            .clone()
            .acquire_owned()
            .await
            .expect("the global semaphore is never closed");
        Permit {
            _site: site,
            _global: global,
        }
    }

    /// Reports a response. A 429 or 503 doubles the interval (up to the cap, or the site's own
    /// `Crawl-delay` when that is longer) and holds back the next requests for all of
    /// `retry_after`, or two new intervals when the site gave none.
    pub fn on_response(&self, status: u16, retry_after: Option<Duration>) {
        if status != 429 && status != 503 {
            return;
        }
        let mut s = self.lock();
        s.interval = s.interval.saturating_mul(2).min(s.max_interval);
        let pause = retry_after.unwrap_or_else(|| s.interval.saturating_mul(2));
        s.paused_until = s.paused_until.max(Instant::now() + pause);
    }

    /// Applies a `Crawl-delay` learned after creation (robots.txt is read through this
    /// limiter). The gap becomes the slower of `1 / requests_per_sec` and `delay`, in full;
    /// a longer gap from a 429/503 back-off is kept.
    pub fn set_crawl_delay(&self, delay: Option<Duration>) {
        let base = self.rate_gap.max(delay.unwrap_or(Duration::ZERO));
        let mut s = self.lock();
        s.interval = s.interval.max(base);
        s.max_interval = s.max_interval.max(base);
    }

    /// The current gap between requests.
    pub fn interval(&self) -> Duration {
        self.lock().interval
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        // The state is plain data, so a poisoned lock is still consistent.
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Reads a `Retry-After` header: a number of seconds or an HTTP date. A date in the
/// past gives zero. The result is not capped: a crawl waits all of it, or stops (see
/// [`MAX_RETRY_AFTER`]).
pub fn parse_retry_after(value: &str, now: SystemTime) -> Option<Duration> {
    let value = value.trim();
    if let Ok(secs) = value.parse::<u64>() {
        return Some(Duration::from_secs(secs));
    }
    let at = httpdate::parse_http_date(value).ok()?;
    Some(at.duration_since(now).unwrap_or(Duration::ZERO))
}

/// The `Retry-After` of a response, read against the current wall clock.
pub(crate) fn retry_after_of(headers: &HeaderMap) -> Option<Duration> {
    headers
        .get(RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| parse_retry_after(v, SystemTime::now()))
}
