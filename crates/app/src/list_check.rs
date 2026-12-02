//! Turns a list check's fetches into results ([`codoseo_core::list_check::ListResult`]): the
//! verdict, the hops, where each URL ended and, for a final page that answered 2xx with HTML,
//! the page checks that fail on it. Shared by the worker and `codoseo check-list`.

use codoseo_checks::{Thresholds, check_page_with};
use codoseo_core::check::CheckId;
use codoseo_core::list_check::{Hop, ListResult, classify};
use codoseo_crawler::list::{ListFetch, ListRun};

/// One result per fetch, in the order listed, the page checks judged under `thresholds`.
pub fn results(run: &ListRun, thresholds: &Thresholds) -> Vec<ListResult> {
    run.fetches.iter().map(|f| result(f, thresholds)).collect()
}

fn result(f: &ListFetch, thresholds: &Thresholds) -> ListResult {
    let hops: Vec<Hop> = f
        .hops
        .iter()
        .map(|h| Hop {
            status: h.status,
            url: h.url.to_string(),
        })
        .collect();
    let verdict = classify(hops.len(), f.ending);
    let issues = f.page.as_ref().filter(|p| p.is_html_ok()).map(|p| {
        let mut page = p.clone();
        check_page_with(&mut page, thresholds);
        CheckId::ALL
            .iter()
            .filter(|c| page.issues.contains(**c))
            .map(|c| c.slug().to_owned())
            .collect()
    });
    ListResult {
        url: f.url.to_string(),
        verdict,
        hops,
        final_url: f.page.as_ref().map(|p| p.url.to_string()),
        final_status: f.page.as_ref().map(|p| p.status),
        indexability: f.page.as_ref().map(|p| p.indexability),
        issues,
        note: f.note.clone(),
    }
}
