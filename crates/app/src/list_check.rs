//! Turns a list check's fetches into results ([`codoseo_core::list_check::ListResult`]): the
//! verdict, the hops, where each URL ended and, for a final page that answered 2xx with HTML,
//! the page checks that fail on it. Shared by the worker and `codoseo check-list`.

use codoseo_checks::{Thresholds, check_page_with};
use codoseo_core::check::CheckId;
use codoseo_core::list_check::{Hop, ListResult, classify};
use codoseo_core::page::PageRecord;
use codoseo_crawler::list::{ListFetch, ListRun};

/// The page checks that fail on a final page under `thresholds`, by slug: the crawler calls it
/// as each page arrives, so no page is held after it was judged.
pub fn judge(thresholds: Thresholds) -> impl Fn(&PageRecord) -> Vec<String> + Send + Sync {
    move |p: &PageRecord| {
        let mut page = p.clone();
        check_page_with(&mut page, &thresholds);
        CheckId::ALL
            .iter()
            .filter(|c| page.issues.contains(**c))
            .map(|c| c.slug().to_owned())
            .collect()
    }
}

/// One result per fetch, in the order listed. Takes the run, so the fetches are dropped as the
/// results are built.
pub fn results(run: ListRun) -> Vec<ListResult> {
    run.fetches.into_iter().map(result).collect()
}

fn result(f: ListFetch) -> ListResult {
    let hops: Vec<Hop> = f
        .hops
        .into_iter()
        .map(|h| Hop {
            status: h.status,
            url: h.url.into(),
        })
        .collect();
    let verdict = classify(hops.len(), f.ending);
    let (final_url, final_status, indexability, issues) = match f.landed {
        Some(l) => (
            Some(String::from(l.url)),
            Some(l.status),
            Some(l.indexability),
            l.issues,
        ),
        None => (None, None, None, None),
    };
    ListResult {
        url: f.url.into(),
        verdict,
        hops,
        final_url,
        final_status,
        indexability,
        issues,
        note: f.note,
    }
}
