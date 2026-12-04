//! What the gateway's proxy saw of each page's connections, so the worker can tell a page the
//! gateway refused (or whose server is dead) from a gateway that failed.
//!
//! The browser can't: Chromium reports every non-2xx answer to a `CONNECT` as
//! `net::ERR_TUNNEL_CONNECTION_FAILED`, whether the gateway refused a private address, the
//! page spent its budget, the page's server did not answer, or the gateway itself was out of
//! slots. The proxy counts each of those per page credential; the relay hands the counts to the
//! worker ([`crate::relay`], `GET /render/pages/<key>`, behind the relay token), which asks only
//! when a navigation failed at the proxy.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// Pages whose counts are kept at once. Past it, expired pages go first, then the request is
/// not counted (the worker then reads the page as unexplained: renderer unavailable).
pub const MAX_PAGES: usize = 4096;

/// The proxy's refusals and upstream failures for one page credential.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageReport {
    /// Refused by the gateway's rules: a private, internal or own address, a port not allowed,
    /// a name that did not resolve, or the page over its connection or byte budget. The page's
    /// doing.
    pub refused: u32,
    /// Admitted, but the page's server refused the connection or failed it.
    pub unreachable: u32,
    /// Admitted, but the page's server did not accept the connection in time.
    pub timed_out: u32,
    /// The gateway itself had no slot free: not the page's doing.
    pub busy: u32,
    /// A name could not be looked up (the resolver failed or did not answer, or the gateway's
    /// lookup slots were all taken): not known to be the page's doing. A name that does not
    /// exist counts as `refused`.
    #[serde(default)]
    pub lookup_failed: u32,
}

/// One thing the proxy saw.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Seen {
    Refused,
    Unreachable,
    TimedOut,
    Busy,
    LookupFailed,
}

/// The counts of every page seen lately, keyed by the page credential's key
/// ([`key`]: the page and its expiry, so a retried page starts from nothing).
#[derive(Debug, Default)]
pub struct Reports {
    pages: Mutex<HashMap<String, (u64, PageReport)>>,
}

/// The key a page credential's counts are kept under.
pub fn key(page: &str, expires: u64) -> String {
    format!("{page}.{expires}")
}

/// Whether `key` could be a page key: letters, digits, `-` and `.`, at most 128 characters.
pub fn valid_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 128
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

impl Reports {
    pub fn new() -> Reports {
        Reports::default()
    }

    /// Counts what happened to one of the page's connections.
    pub fn record(&self, key: &str, expires: u64, seen: Seen) {
        let mut pages = self.pages.lock().unwrap_or_else(|p| p.into_inner());
        if !pages.contains_key(key) && pages.len() >= MAX_PAGES {
            // Kept a minute past expiry, for the worker's question after the render ended.
            let now = now_secs();
            pages.retain(|_, (exp, _)| exp.saturating_add(60) > now);
            if pages.len() >= MAX_PAGES {
                return;
            }
        }
        let (_, r) = pages
            .entry(key.to_owned())
            .or_insert((expires, PageReport::default()));
        let n = match seen {
            Seen::Refused => &mut r.refused,
            Seen::Unreachable => &mut r.unreachable,
            Seen::TimedOut => &mut r.timed_out,
            Seen::Busy => &mut r.busy,
            Seen::LookupFailed => &mut r.lookup_failed,
        };
        *n = n.saturating_add(1);
    }

    /// The page's counts (all zero for a page nothing happened to).
    pub fn get(&self, key: &str) -> PageReport {
        self.pages
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(key)
            .map(|(_, r)| *r)
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_are_kept_per_page_credential() {
        let r = Reports::new();
        let far = now_secs() + 600;
        r.record(&key("s-1-0", far), far, Seen::Refused);
        r.record(&key("s-1-0", far), far, Seen::Refused);
        r.record(&key("s-1-0", far), far, Seen::TimedOut);
        r.record(&key("s-2-0", far), far, Seen::Busy);
        assert_eq!(
            r.get(&key("s-1-0", far)),
            PageReport {
                refused: 2,
                timed_out: 1,
                ..PageReport::default()
            }
        );
        // The same page signed again (a retry) starts from nothing.
        assert_eq!(r.get(&key("s-1-0", far + 1)), PageReport::default());
        assert_eq!(r.get(&key("s-2-0", far)).busy, 1);
    }

    #[test]
    fn keys_are_plain() {
        assert!(valid_key("0123abcd-1-0.1700000000"));
        assert!(!valid_key(""));
        assert!(!valid_key("a/b"));
        assert!(!valid_key(&"a".repeat(129)));
    }
}
