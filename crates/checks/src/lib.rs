//! The CodoSEO check registry and the checks themselves.
//!
//! [`CHECKS`] describes all 137 checks (severity, category, scope, title): the 115 SEO checks
//! every crawl runs ([`BASE_CHECKS`]), the 5 policy checks a site policy's SEO rules turn on (set
//! by `codoseo-policy` after [`run_checks`]), the 8 render checks the rendered JavaScript sample
//! draws (`codoseo-render`), which are never set on a crawl's pages and never counted, and the 9
//! accessibility checks every crawl runs, which count in the accessibility score
//! ([`accessibility`]) and not in the health score. Per-page checks
//! live in [`page`] and are run with [`page_issues`]. [`run_checks`] runs everything over a
//! finished crawl and returns the report.

pub mod accessibility;
mod inlinks;
pub mod page;
mod registry;
mod score;
mod site;
mod summary;
mod thresholds;

use codoseo_core::check::{CheckId, IssueBits};
use codoseo_core::output::CrawlOutput;
use codoseo_core::page::PageRecord;
use codoseo_core::report::CrawlReport;

pub use accessibility::{AccessibilityScore, accessibility_score};
pub use inlinks::MAX_INLINK_SAMPLES;
pub use page::{
    THRESHOLD_CHECK_IDS, page_issues, page_issues_with, threshold_issues, threshold_mask,
};
pub use registry::{BASE_CHECKS, CHECKS, Category, CheckDef, Scope, def};
pub use score::{health_score, page_points, points_regained, seo_failing};
pub use site::NEAR_DUPLICATE_BITS;
pub use thresholds::{Thresholds, duration_words, title_for};

/// Runs the page checks only, replacing the page's issue bits. For `codoseo check` and
/// callers that have one page and no crawl.
pub fn check_page(page: &mut PageRecord) {
    check_page_with(page, &Thresholds::DEFAULT);
}

/// [`check_page`] under a site policy's thresholds.
pub fn check_page_with(page: &mut PageRecord, t: &Thresholds) {
    page.issues = page_issues_with(page, t);
}

/// Runs every check over a finished crawl. Sets `inlinks` and the issue bits on every page
/// (replacing what was there, so running it again gives the same result) and returns the
/// report.
pub fn run_checks(out: &mut CrawlOutput) -> CrawlReport {
    run_checks_with(out, &Thresholds::DEFAULT)
}

/// [`run_checks`] under a site policy's thresholds; the default ones give exactly the same
/// report.
pub fn run_checks_with(out: &mut CrawlOutput, t: &Thresholds) -> CrawlReport {
    inlinks::set_inlinks(out);
    for page in &mut out.pages {
        check_page_with(page, t);
    }
    let site_bits = site::site_issues(out);
    for (page, bits) in out.pages.iter_mut().zip(site_bits) {
        page.issues = page.issues.union(bits);
    }
    let site_wide = site::site_wide_issues(out);

    let mut affected = [0u32; IssueBits::BITS];
    for page in &out.pages {
        for bit in page.issues.bits() {
            affected[usize::from(bit)] += 1;
        }
    }
    let counts: Vec<(CheckId, u32)> = CheckId::ALL
        .into_iter()
        .filter_map(|id| {
            let n = match def(id).scope {
                Scope::SiteWide => u32::from(site_wide.contains(&id)),
                _ => affected[usize::from(id.bit())],
            };
            (n > 0).then_some((id, n))
        })
        .collect();

    let total = t.base_checks();
    let (inlink_samples, inlinks_dropped) = inlinks::sample_inlinks(out);
    out.dropped.inlinks = inlinks_dropped;
    CrawlReport {
        health_score: health_score(&counts, out.pages.len() as u32),
        checks_passed: (total - seo_failing(&counts)) as u16,
        checks_total: total as u16,
        inlink_samples,
        summary: summary::summarise(out),
        counts,
        excluded: Default::default(),
    }
}

/// A 4xx or 5xx answer, or a fetch that failed with an error (a robots.txt block is not one).
fn is_broken(page: &PageRecord) -> bool {
    (page.status == 0 && page.error.is_some()) || (400..600).contains(&page.status)
}

fn is_redirect(page: &PageRecord) -> bool {
    (300..400).contains(&page.status)
}

/// A page whose inlinks are always worth reporting: it redirects, errors or never answered.
fn is_problem_target(page: &PageRecord) -> bool {
    is_broken(page) || is_redirect(page)
}
