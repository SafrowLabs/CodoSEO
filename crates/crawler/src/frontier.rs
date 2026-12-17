//! The URL queue: depth levels, de-duplication and a hard cap on the total.

use std::collections::{HashSet, VecDeque};

use codoseo_core::output::PastCap;
use codoseo_core::url::url_hash;
use url::Url;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Queued {
    pub url: Url,
    /// Clicks from the start page; `None` for pages found only in sitemaps.
    pub depth: Option<u16>,
}

/// Holds the URLs still to fetch. Never admits more than `max_pages` URLs to fetch in
/// total (fetched plus queued), so memory stays flat on endless URL spaces. Redirect
/// targets are remembered past the cap but never queued, so records stay at most
/// `2 × max_pages`.
///
/// Levels are a barrier: `pop` only returns URLs of the current level, and the next level
/// becomes current when the caller asks with `advance`. Sitemap-only URLs come last.
#[derive(Debug)]
pub struct Frontier {
    seen: HashSet<u64>,
    current: VecDeque<Queued>,
    next: VecDeque<Queued>,
    sitemap_only: VecDeque<Queued>,
    admitted: u32,
    cap: u32,
    capped: bool,
    /// Pages that must be fetched whatever links lead to them (the site policy's must-work and
    /// starred pages), each holding a place under the cap until a link admits it or link
    /// exploration ends ([`Frontier::queue_reserved`]).
    reserved: HashSet<u64>,
    reserved_urls: Vec<Url>,
    /// URLs refused for the cap, each counted once, up to [`PastCap::MAX_COUNTED`]: how much of
    /// the site a capped crawl left out.
    past: HashSet<u64>,
    /// The first refused URLs found by links, and from the sitemaps, up to [`PAST_KEPT`] each.
    past_linked: Vec<Url>,
    past_sitemap: Vec<Url>,
}

/// Refused URLs kept as examples of each kind: more than a report shows, since the crawl drops
/// the linked ones a sitemap also lists.
const PAST_KEPT: usize = 12;

/// Where a URL offered to the frontier came from.
#[derive(Clone, Copy, PartialEq, Eq)]
enum From {
    Link,
    Sitemap,
}

impl Frontier {
    pub fn new(max_pages: u32) -> Frontier {
        Frontier {
            seen: HashSet::new(),
            current: VecDeque::new(),
            next: VecDeque::new(),
            sitemap_only: VecDeque::new(),
            admitted: 0,
            cap: max_pages,
            capped: false,
            reserved: HashSet::new(),
            reserved_urls: Vec::new(),
            past: HashSet::new(),
            past_linked: Vec::new(),
            past_sitemap: Vec::new(),
        }
    }

    /// Holds a place under the cap for each of `urls` not seen yet, while places are left. A
    /// reserved URL a link finds is queued at its depth like any other; the rest are queued by
    /// [`Frontier::queue_reserved`]. Before anything is admitted, one place is kept for the start
    /// page. Returns how many were reserved.
    pub fn reserve(&mut self, urls: impl IntoIterator<Item = Url>) -> usize {
        let cap = if self.admitted == 0 {
            self.cap.saturating_sub(1)
        } else {
            self.cap
        };
        let mut n = 0;
        for url in urls {
            let hash = url_hash(&url);
            if self.seen.contains(&hash) || self.reserved.contains(&hash) {
                continue;
            }
            if self.admitted + self.reserved.len() as u32 >= cap {
                break;
            }
            self.reserved.insert(hash);
            self.reserved_urls.push(url);
            n += 1;
        }
        n
    }

    /// Queues the reserved URLs no link found, with no depth, ahead of the sitemap-only URLs.
    /// Called once link exploration is over.
    pub fn queue_reserved(&mut self) {
        for url in std::mem::take(&mut self.reserved_urls) {
            let hash = url_hash(&url);
            if self.reserved.remove(&hash) {
                self.seen.insert(hash);
                self.admitted += 1;
                self.sitemap_only.push_back(Queued { url, depth: None });
            }
        }
    }

    /// Queues the start URL at depth 0. False when it was seen already or the cap is reached.
    pub fn seed(&mut self, url: Url) -> bool {
        if !self.try_admit(&url, From::Link) {
            return false;
        }
        self.current.push_back(Queued {
            url,
            depth: Some(0),
        });
        true
    }

    /// Queues a link found on a page at `from_depth` for the next level.
    pub fn push_link(&mut self, url: Url, from_depth: u16) -> bool {
        if !self.try_admit(&url, From::Link) {
            return false;
        }
        self.next.push_back(Queued {
            url,
            depth: Some(from_depth.saturating_add(1)),
        });
        true
    }

    /// Marks a redirect target as seen without queueing or counting it: its record is
    /// built from the response that already arrived, so it costs no fetch. The cap does
    /// not apply (it bounds fetches), but a URL already seen is refused.
    pub fn admit_redirect_target(&mut self, url: &Url) -> bool {
        self.seen.insert(url_hash(url))
    }

    /// Queues sitemap URLs that nothing linked to; they are fetched after link exploration.
    /// Past the cap they are only counted, until [`PastCap::MAX_COUNTED`] are.
    pub fn add_sitemap_urls(&mut self, urls: impl IntoIterator<Item = Url>) {
        for url in urls {
            if self.try_admit(&url, From::Sitemap) {
                self.sitemap_only.push_back(Queued { url, depth: None });
            } else if self.capped && self.past.len() as u32 >= PastCap::MAX_COUNTED {
                break;
            }
        }
    }

    /// The next URL of the current level.
    pub fn pop(&mut self) -> Option<Queued> {
        self.current.pop_front()
    }

    /// Starts the next level. When link exploration is over, starts the sitemap-only URLs
    /// (once). False when nothing is left.
    pub fn advance(&mut self) -> bool {
        if !self.next.is_empty() {
            self.current.append(&mut self.next);
        } else if !self.sitemap_only.is_empty() {
            self.current.append(&mut self.sitemap_only);
        }
        !self.current.is_empty()
    }

    /// Puts a URL back at the front of the current level (a 429/503 retry). It was counted
    /// when it was first queued and is not counted again.
    pub fn requeue_front(&mut self, q: Queued) {
        self.current.push_front(q);
    }

    pub fn is_seen(&self, url: &Url) -> bool {
        self.seen.contains(&url_hash(url))
    }

    /// True once a URL was refused because the cap was reached.
    pub fn capped(&self) -> bool {
        self.capped
    }

    /// Distinct URLs refused for the cap (up to [`PastCap::MAX_COUNTED`]), with the first few
    /// found by links and the first few from the sitemaps.
    pub fn past_cap(&self) -> (u32, &[Url], &[Url]) {
        (
            self.past.len() as u32,
            &self.past_linked,
            &self.past_sitemap,
        )
    }

    /// URLs waiting to be fetched, in every queue.
    pub fn queued(&self) -> usize {
        self.current.len() + self.next.len() + self.sitemap_only.len()
    }

    /// Remembers and counts a new URL. A URL refused for the cap is not remembered, only
    /// counted once among those past it.
    fn try_admit(&mut self, url: &Url, from: From) -> bool {
        let hash = url_hash(url);
        if self.seen.contains(&hash) {
            return false;
        }
        if self.reserved.remove(&hash) {
            self.seen.insert(hash);
            self.admitted += 1;
            return true;
        }
        if self.admitted + self.reserved.len() as u32 >= self.cap {
            self.capped = true;
            if (self.past.len() as u32) < PastCap::MAX_COUNTED && self.past.insert(hash) {
                let kept = match from {
                    From::Link => &mut self.past_linked,
                    From::Sitemap => &mut self.past_sitemap,
                };
                if kept.len() < PAST_KEPT {
                    kept.push(url.clone());
                }
            }
            return false;
        }
        self.seen.insert(hash);
        self.admitted += 1;
        true
    }
}

#[cfg(test)]
mod tests {
    use codoseo_core::url::normalize;

    use super::*;

    fn u(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn levels_dedup_sitemap_and_cap() {
        let mut f = Frontier::new(5);
        assert!(f.seed(u("https://e.com/")));
        assert_eq!(f.pop().unwrap().depth, Some(0));
        assert!(f.pop().is_none());
        assert!(f.push_link(u("https://e.com/a"), 0));
        assert!(!f.push_link(u("https://e.com/a"), 0)); // dedup
        assert!(f.pop().is_none()); // next level waits for advance()
        assert!(f.advance());
        assert_eq!(f.pop().unwrap().depth, Some(1));
        f.add_sitemap_urls([u("https://e.com/a"), u("https://e.com/s")]); // /a already seen
        assert!(f.advance());
        let s = f.pop().unwrap();
        assert_eq!((s.url.path(), s.depth), ("/s", None));
        assert!(!f.advance());
        for i in 0..10 {
            f.push_link(u(&format!("https://e.com/p{i}")), 1); // 3 admitted so far, cap 5
        }
        assert!(f.capped());
        assert_eq!(f.queued(), 2);
    }

    #[test]
    fn reserved_urls_keep_their_place_under_the_cap() {
        let mut f = Frontier::new(4);
        assert!(f.seed(u("https://e.com/")));
        assert_eq!(
            f.reserve([
                u("https://e.com/must"),
                u("https://e.com/linked"),
                u("https://e.com/must"),
            ]),
            2
        );
        // One place left for links besides the two reserved.
        assert!(f.push_link(u("https://e.com/a"), 0));
        assert!(!f.push_link(u("https://e.com/b"), 0));
        assert!(f.capped());
        // A reserved URL a link finds is queued at its depth, and counted once.
        assert!(f.push_link(u("https://e.com/linked"), 0));
        f.pop();
        assert!(f.advance());
        assert_eq!(f.pop().unwrap().url.path(), "/a");
        assert_eq!(f.pop().unwrap().depth, Some(1));
        // The rest join after link exploration, before sitemap-only URLs.
        f.queue_reserved();
        f.add_sitemap_urls([u("https://e.com/s")]);
        assert!(f.advance());
        let q = f.pop().unwrap();
        assert_eq!((q.url.path(), q.depth), ("/must", None));
        assert!(f.pop().is_none());
        assert!(!f.push_link(u("https://e.com/must"), 0));
    }

    #[test]
    fn trivial_variants_are_one_page() {
        let base = u("https://e.com/");
        let mut f = Frontier::new(10);
        for href in ["/a", "/a?", "/a#x"] {
            f.push_link(normalize(&base, href).unwrap(), 0);
        }
        assert_eq!(f.queued(), 1);
        assert!(f.push_link(normalize(&base, "/A").unwrap(), 0));
    }

    #[test]
    fn redirect_targets_are_marked_seen_past_the_cap_without_counting() {
        let mut f = Frontier::new(2);
        assert!(f.seed(u("https://e.com/")));
        assert!(f.admit_redirect_target(&u("https://e.com/new")));
        assert!(f.is_seen(&u("https://e.com/new")));
        assert!(!f.admit_redirect_target(&u("https://e.com/new"))); // dedup
        assert!(!f.push_link(u("https://e.com/new"), 0));
        assert_eq!(f.queued(), 1);
        // Not counted: one more link still fits.
        assert!(f.push_link(u("https://e.com/a"), 0));
        // The cap is full: a link is refused, flagged, and not remembered...
        assert!(!f.capped());
        assert!(!f.push_link(u("https://e.com/x"), 0));
        assert!(f.capped());
        assert!(!f.is_seen(&u("https://e.com/x")));
        // ...but a redirect target is still admitted.
        assert!(f.admit_redirect_target(&u("https://e.com/t")));
        assert_eq!(f.queued(), 2);
    }

    #[test]
    fn seen_url_does_not_trip_the_cap() {
        let mut f = Frontier::new(1);
        assert!(f.seed(u("https://e.com/")));
        assert!(!f.push_link(u("https://e.com/"), 0));
        assert!(!f.capped());
    }

    #[test]
    fn requeue_front_goes_first_and_is_not_counted_again() {
        let mut f = Frontier::new(2);
        f.seed(u("https://e.com/"));
        f.push_link(u("https://e.com/a"), 0);
        f.pop();
        f.advance();
        let a = f.pop().unwrap();
        f.requeue_front(a.clone());
        assert_eq!(f.queued(), 1);
        assert_eq!(f.pop().unwrap(), a);
        // Still room for nothing new: 2 admitted, cap 2.
        assert!(!f.push_link(u("https://e.com/b"), 1));
        assert!(f.capped());
    }

    #[test]
    fn sitemap_urls_wait_for_link_levels_and_respect_the_cap() {
        let mut f = Frontier::new(3);
        f.seed(u("https://e.com/"));
        f.add_sitemap_urls((0..10).map(|i| u(&format!("https://e.com/s{i}"))));
        assert!(f.capped());
        assert_eq!(f.queued(), 3); // seed + 2 sitemap URLs
        assert_eq!(f.pop().unwrap().depth, Some(0));
        assert!(f.pop().is_none()); // sitemap URLs are not in the current level yet
        assert!(f.advance());
        assert_eq!(f.pop().unwrap().depth, None);
        assert_eq!(f.pop().unwrap().depth, None);
        assert!(!f.advance());
    }

    #[test]
    fn link_levels_come_before_sitemap_urls() {
        let mut f = Frontier::new(10);
        f.seed(u("https://e.com/"));
        f.add_sitemap_urls([u("https://e.com/s")]);
        f.pop();
        f.push_link(u("https://e.com/a"), 0);
        assert!(f.advance());
        assert_eq!(f.pop().unwrap().url.path(), "/a");
        assert!(f.pop().is_none());
        assert!(f.advance());
        assert_eq!(f.pop().unwrap().url.path(), "/s");
    }

    #[test]
    fn urls_past_the_cap_are_counted_once_with_a_few_kept_of_each_kind() {
        let mut f = Frontier::new(2);
        assert!(f.seed(u("https://e.com/")));
        assert!(f.push_link(u("https://e.com/a"), 0));
        assert!(!f.push_link(u("https://e.com/b"), 0));
        assert!(!f.push_link(u("https://e.com/c"), 0));
        assert!(
            !f.push_link(u("https://e.com/b"), 1),
            "found twice, counted once"
        );
        // /a was fetched and /c already counted; /s1 and /s2 are new.
        f.add_sitemap_urls([
            u("https://e.com/a"),
            u("https://e.com/c"),
            u("https://e.com/s1"),
            u("https://e.com/s2"),
        ]);
        let (n, linked, sitemap) = f.past_cap();
        assert_eq!(n, 4);
        let paths = |v: &[Url]| v.iter().map(|u| u.path().to_owned()).collect::<Vec<_>>();
        assert_eq!(paths(linked), ["/b", "/c"]);
        assert_eq!(paths(sitemap), ["/s1", "/s2"]);
        assert!(f.capped());
    }

    #[test]
    fn under_the_cap_nothing_is_past_it() {
        let mut f = Frontier::new(10);
        f.seed(u("https://e.com/"));
        f.add_sitemap_urls([u("https://e.com/s")]);
        assert_eq!(f.past_cap().0, 0);
    }
}
