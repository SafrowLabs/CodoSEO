//! The crawl summary shown at the top of a report.

use codoseo_core::output::CrawlOutput;
use codoseo_core::page::{Indexability, PageRecord};
use codoseo_core::report::{CrawlSummary, StatusCounts};
use codoseo_core::structured::SiteStructured;

/// Depth buckets: 0 to 9, then 10 and deeper.
const DEPTH_BUCKETS: usize = 11;

pub(crate) fn summarise(out: &CrawlOutput) -> CrawlSummary {
    let mut status = StatusCounts::default();
    let mut depth = [0u32; DEPTH_BUCKETS];
    let mut indexable = 0;
    let mut no_depth = 0;
    let mut responses = 0u64;
    let mut response_ms = 0u64;

    let robots_blocked: std::collections::HashSet<u64> = out
        .robots_ignored
        .iter()
        .flat_map(|r| r.pages.iter().copied())
        .collect();
    for p in &out.pages {
        // A page robots.txt disallows is not indexable, even when the crawl was told to fetch it.
        if p.indexability == Indexability::Indexable && !robots_blocked.contains(&p.url_hash) {
            indexable += 1;
        }
        count_status(&mut status, p);
        match p.depth {
            Some(d) => depth[usize::from(d).min(DEPTH_BUCKETS - 1)] += 1,
            None => no_depth += 1,
        }
        if p.status != 0 {
            responses += 1;
            response_ms += u64::from(p.response_ms);
        }
    }

    let used = depth.iter().rposition(|&n| n > 0).map_or(0, |i| i + 1);
    CrawlSummary {
        pages: out.pages.len() as u32,
        indexable,
        status,
        depth: depth[..used].to_vec(),
        no_depth,
        avg_response_ms: response_ms.checked_div(responses).unwrap_or(0) as u32,
        broken_home_variants: out
            .signals
            .home_variants
            .iter()
            .filter(|v| !v.ok)
            .cloned()
            .collect(),
        skipped_by_settings: out.skipped_by_settings,
        urls_too_long: out.urls_too_long,
        past_cap: out.past_cap.clone(),
        dropped: out.dropped,
        robots_ignored: out
            .robots_ignored
            .as_ref()
            .map(|r| u32::try_from(r.pages.len()).unwrap_or(u32::MAX)),
        structured: SiteStructured::from_summaries(
            out.pages
                .iter()
                .filter(|p| p.is_html_ok())
                .map(|p| &p.fields.structured),
        ),
    }
}

fn count_status(counts: &mut StatusCounts, p: &PageRecord) {
    if p.indexability == Indexability::BlockedByRobots {
        counts.blocked += 1;
        return;
    }
    match p.status {
        200..=299 => counts.ok += 1,
        300..=399 => counts.redirect += 1,
        400..=499 => counts.client_error += 1,
        500..=599 => counts.server_error += 1,
        0 if p.error.is_some() => counts.failed += 1,
        _ => {}
    }
}
