//! The result of running the checks over a crawl.

use serde::{Deserialize, Deserializer, Serialize};

use crate::check::CheckId;

/// An internal link to a page that has a problem, kept as a sample for the report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InlinkSample {
    /// Index of the page being linked to.
    pub target: u32,
    /// Index of the page holding the link.
    pub source: u32,
    pub anchor: String,
    pub nofollow: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusCounts {
    pub ok: u32,
    pub redirect: u32,
    pub client_error: u32,
    pub server_error: u32,
    /// No response: timeouts, connection errors, redirect loops.
    pub failed: u32,
    pub blocked: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrawlSummary {
    pub pages: u32,
    pub indexable: u32,
    pub status: StatusCounts,
    /// Pages per click depth; index = clicks, the last bucket is 10 and deeper.
    pub depth: Vec<u32>,
    /// Pages with no depth (found only in sitemaps).
    pub no_depth: u32,
    pub avg_response_ms: u32,
    /// The other addresses of the home page that answered but do not lead to the site (see
    /// `home_variant_broken`). Empty when they all do, and in older reports.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub broken_home_variants: Vec<crate::output::HomeVariant>,
    /// URLs the site's crawl settings kept out of the crawl (never fetched). 0, and not written,
    /// without settings and in older reports.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub skipped_by_settings: u32,
    /// URLs found but left out for being longer than [`crate::url::MAX_URL_LEN`]. 0, and not
    /// written, on nearly every crawl and in older reports.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub urls_too_long: u32,
    /// What the page cap kept out (see [`crate::output::PastCap`]); empty, and not written, on a
    /// crawl under its cap and in older reports.
    #[serde(default, skip_serializing_if = "crate::output::PastCap::is_empty")]
    pub past_cap: crate::output::PastCap,
    /// What the crawl's caps on counts left out; empty, and not written, on nearly every crawl.
    #[serde(default, skip_serializing_if = "crate::output::Dropped::is_empty")]
    pub dropped: crate::output::Dropped,
    /// Set when the crawl ignored robots.txt because the owner asked it to: how many of the
    /// crawled pages robots.txt disallows (they are reported as `blocked_by_robots`). `None`, and
    /// not written, on every other crawl and in older reports.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub robots_ignored: Option<u32>,
    /// The structured data the crawled pages have: the rich result features found and the pages
    /// eligible for each. Empty, and not written, when no page has any, and in older reports.
    #[serde(
        default,
        skip_serializing_if = "crate::structured::SiteStructured::is_empty"
    )]
    pub structured: crate::structured::SiteStructured,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrawlReport {
    pub health_score: u8,
    pub checks_passed: u16,
    pub checks_total: u16,
    /// Failing checks only, in `CheckId` order, with the number of affected pages
    /// (1 for site-wide checks). When read back, entries for checks this version doesn't
    /// know (added by a later one) are skipped, so newer audits still load.
    #[serde(deserialize_with = "known_counts")]
    pub counts: Vec<(CheckId, u32)>,
    pub inlink_samples: Vec<InlinkSample>,
    pub summary: CrawlSummary,
    /// What the site policy leaves out of the health score: its exceptions and the pages it keeps
    /// out of search that are kept out. `counts` still holds every failing page; the score is
    /// drawn from `counts` less these. Empty (and not written) without a policy.
    #[serde(default, skip_serializing_if = "ExcludedCounts::is_empty")]
    pub excluded: ExcludedCounts,
}

/// The part of a report's counts the site policy leaves out of the health score.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExcludedCounts {
    /// Pages left out of the score entirely (also from its page count): pages the policy keeps
    /// out of search that carry `noindex`, as it asks.
    #[serde(default)]
    pub pages: u32,
    /// Per check, in `CheckId` order, the failing pages left out of its count: by an exception,
    /// or on one of the `pages` above.
    #[serde(default, deserialize_with = "known_counts")]
    pub counts: Vec<(CheckId, u32)>,
}

impl ExcludedCounts {
    pub fn is_empty(&self) -> bool {
        self.pages == 0 && self.counts.is_empty()
    }

    /// How many failing pages of `id` are left out.
    pub fn of(&self, id: CheckId) -> u32 {
        self.counts
            .iter()
            .find(|(c, _)| *c == id)
            .map_or(0, |&(_, n)| n)
    }
}

impl CrawlReport {
    /// The counts the health score is drawn from: [`CrawlReport::counts`] less what the policy
    /// leaves out, checks left with no page dropped.
    pub fn scored_counts(&self) -> Vec<(CheckId, u32)> {
        self.counts
            .iter()
            .filter_map(|&(id, n)| {
                let left = n.saturating_sub(self.excluded.of(id));
                (left > 0).then_some((id, left))
            })
            .collect()
    }

    /// The page count the health score is drawn over.
    pub fn scored_pages(&self) -> u32 {
        self.summary.pages.saturating_sub(self.excluded.pages)
    }
}

/// Reads `counts`, dropping entries whose check slug is unknown.
fn known_counts<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<(CheckId, u32)>, D::Error> {
    let raw = Vec::<(String, u32)>::deserialize(d)?;
    Ok(raw
        .into_iter()
        .filter_map(|(slug, n)| Some((CheckId::from_slug(&slug)?, n)))
        .collect())
}
