//! Turns fetch results into page records, without any network access.

use std::collections::HashSet;

use codoseo_core::check::IssueBits;
use codoseo_core::page::{
    FetchFailure, Indexability, PageFields, PageFlags, PageRecord, indexability,
};
use codoseo_core::structured::ItemReport;
use codoseo_core::url::{normalize, url_hash};
use reqwest::header::HeaderMap;
use url::Url;

use crate::extract::{HeadExtras, Link, Resource, extract};
use crate::fetch::{FetchError, FetchResult};
use crate::scope::SiteScope;

/// A record plus what the orchestrator needs to continue the crawl from it.
pub(crate) struct Built {
    pub record: PageRecord,
    pub links: Vec<Link>,
    /// The images, scripts and stylesheets the page loads.
    pub resources: Vec<Resource>,
    /// Links and other targets on the page left out for being too long, by URL hash.
    pub too_long: Vec<u64>,
    /// False when the page's links must not be queued: the response is not a readable HTML
    /// page. A `nofollow` in the page's robots meta or header does not stop the crawl, since
    /// the links still have to be checked.
    pub follow_links: bool,
    /// The page's structured data items, for the page detail (the record keeps the summary).
    pub structured: Vec<ItemReport>,
}

/// Builds the records for one completed fetch: one, or two when the URL redirected to an
/// internal URL that `admit_target` accepts (the final page's record comes from the same
/// response, so no second fetch is needed).
pub(crate) fn from_fetch(
    url: &Url,
    depth: Option<u16>,
    in_sitemap: impl Fn(&Url) -> bool,
    res: &FetchResult,
    scope: &SiteScope,
    admit_target: impl FnOnce(&Url) -> bool,
) -> Vec<Built> {
    let Some(first_hop) = res.chain.first() else {
        return vec![page(url, depth, in_sitemap(url), res, scope)];
    };

    // In the form the crawl keeps, so a target that differs only by dropped parameters is the
    // page the crawl knows.
    let target = normalize(&res.final_url, res.final_url.as_str()).map(|t| scope.clean(t));
    let shown_target = target.clone().unwrap_or_else(|| res.final_url.clone());
    let mut record = base_record(url, depth, in_sitemap(url));
    record.status = first_hop.status;
    record.redirect_chain = res
        .chain
        .iter()
        .map(|h| (h.status, h.url.clone()))
        .collect();
    record.redirect_target = Some(shown_target.clone());
    record.response_ms = res.response_ms;
    record.indexability = indexability(url, record.status, &record.fields, false);
    record.key_hash = record.compute_key_hash();
    let mut built = vec![Built {
        record,
        links: Vec::new(),
        resources: Vec::new(),
        too_long: Vec::new(),
        follow_links: false,
        structured: Vec::new(),
    }];

    if shown_target != *url
        && target.is_some()
        && scope.is_internal(&shown_target)
        && admit_target(&shown_target)
    {
        built.push(page(
            &shown_target,
            depth,
            in_sitemap(&shown_target),
            res,
            scope,
        ));
    }
    built
}

/// The record for a final response (no redirect hops of its own).
fn page(
    url: &Url,
    depth: Option<u16>,
    in_sitemap: bool,
    res: &FetchResult,
    scope: &SiteScope,
) -> Built {
    let mut record = base_record(url, depth, in_sitemap);
    record.status = res.status;
    record.response_ms = res.response_ms;
    record.size_bytes = res.size_bytes;
    record.content_type = res.content_type.clone();

    let mut head = HeadExtras::default();
    let (mut links, resources, too_long, structured) = match &res.body {
        Some(body) => {
            let extracted = extract(url, res.content_type.as_deref(), body);
            record.fields = extracted.fields;
            apply_headers(&mut record.fields.flags, &res.headers);
            head = extracted.head;
            (
                extracted.links,
                extracted.resources,
                extracted.too_long,
                extracted.structured,
            )
        }
        None => (Vec::new(), Vec::new(), Vec::new(), Vec::new()),
    };
    // Internal links in the form the crawl keeps (the settings may drop query parameters), so
    // the variants of a page are one URL in the counts, the queue and the link graph.
    if scope.drops_params() {
        for link in links.iter_mut().filter(|l| scope.is_internal(&l.url)) {
            link.url = scope.clean(link.url.clone());
        }
    }
    record.fields.x_robots_tag = res.x_robots_tag.clone();
    // After the robots header, which an `unavailable_after` date may come from.
    crate::head::apply(&mut record.fields, &head, &res.headers, url);
    record.indexability = indexability(url, record.status, &record.fields, false);

    let (mut internal, mut external, mut nofollow) =
        (HashSet::new(), HashSet::new(), HashSet::new());
    for link in &links {
        let hash = url_hash(&link.url);
        if scope.is_internal(&link.url) {
            internal.insert(hash);
            if link.nofollow {
                nofollow.insert(hash);
            }
        } else {
            external.insert(hash);
        }
    }
    record.outlinks_internal = count(&internal);
    record.outlinks_external = count(&external);
    record.outlinks_nofollow = count(&nofollow);

    let follow_links = record.is_html_ok();
    record.key_hash = record.compute_key_hash();
    Built {
        record,
        links,
        resources,
        too_long,
        follow_links,
        structured,
    }
}

pub(crate) fn from_error(
    url: &Url,
    depth: Option<u16>,
    in_sitemap: bool,
    err: &FetchError,
) -> PageRecord {
    let mut record = base_record(url, depth, in_sitemap);
    let (failure, chain) = match err {
        FetchError::Blocked(_) | FetchError::Halted(_) => (FetchFailure::Blocked, None),
        FetchError::Timeout => (FetchFailure::Timeout, None),
        FetchError::Connect(_) => (FetchFailure::Connect, None),
        FetchError::TooManyRedirects { chain } => (FetchFailure::TooManyRedirects, Some(chain)),
        FetchError::RedirectLoop { chain } => (FetchFailure::RedirectLoop, Some(chain)),
        FetchError::InvalidRedirect { .. } => (FetchFailure::InvalidRedirect, None),
        FetchError::RedirectTooLong { chain } => (FetchFailure::InvalidRedirect, Some(chain)),
        FetchError::Http(_) | FetchError::Client(_) => (FetchFailure::Other, None),
    };
    if let Some(chain) = chain {
        record.status = chain.first().map_or(0, |h| h.status);
        record.redirect_chain = chain.iter().map(|h| (h.status, h.url.clone())).collect();
    }
    record.error = Some(failure);
    record.indexability = indexability(url, record.status, &record.fields, false);
    record.key_hash = record.compute_key_hash();
    record
}

pub(crate) fn robots_blocked(url: &Url, depth: Option<u16>, in_sitemap: bool) -> PageRecord {
    let mut record = base_record(url, depth, in_sitemap);
    record.indexability = indexability(url, 0, &record.fields, true);
    record.key_hash = record.compute_key_hash();
    record
}

fn base_record(url: &Url, depth: Option<u16>, in_sitemap: bool) -> PageRecord {
    PageRecord {
        url: url.clone(),
        url_hash: url_hash(url),
        status: 0,
        redirect_chain: Vec::new(),
        response_ms: 0,
        size_bytes: 0,
        content_type: None,
        depth,
        in_sitemap,
        indexability: Indexability::ServerError,
        fields: PageFields::default(),
        inlinks: 0,
        outlinks_internal: 0,
        outlinks_external: 0,
        issues: IssueBits::default(),
        key_hash: 0,
        redirect_target: None,
        outlinks_nofollow: 0,
        error: None,
    }
}

/// Adds what the response headers say to the flags the markup set: the security headers that
/// are missing, and clears `NO_CSP` and `NO_REFERRER_POLICY` when a header sets the policy the
/// page's meta tags did not. Only the presence and the value that matters are read; no header
/// is kept.
pub(crate) fn apply_headers(flags: &mut PageFlags, headers: &HeaderMap) {
    let values = |name: &str| -> Vec<String> {
        headers
            .get_all(name)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .map(|v| v.trim().to_ascii_lowercase())
            .filter(|v| !v.is_empty())
            .collect()
    };
    let hsts = values("strict-transport-security").iter().any(|v| {
        v.split(';').any(|d| {
            d.trim()
                .strip_prefix("max-age")
                .and_then(|rest| rest.trim_start().strip_prefix('='))
                .and_then(|n| n.trim().trim_matches('"').parse::<u64>().ok())
                .is_some_and(|n| n > 0)
        })
    });
    let csp = values("content-security-policy");
    let frame_ancestors = csp.iter().any(|v| {
        v.split(';')
            .any(|d| d.split_ascii_whitespace().next() == Some("frame-ancestors"))
    });
    let nosniff = values("x-content-type-options")
        .iter()
        .any(|v| v.split(',').any(|t| t.trim() == "nosniff"));
    let frame_options = !values("x-frame-options").is_empty();

    flags.set(PageFlags::NO_HSTS, !hsts);
    flags.set(PageFlags::NO_NOSNIFF, !nosniff);
    flags.set(
        PageFlags::NO_FRAME_PROTECTION,
        !frame_options && !frame_ancestors,
    );
    if !csp.is_empty() {
        flags.remove(PageFlags::NO_CSP);
    }
    if !values("referrer-policy").is_empty() {
        flags.remove(PageFlags::NO_REFERRER_POLICY);
    }
}

fn count(set: &HashSet<u64>) -> u32 {
    u32::try_from(set.len()).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use bytes::Bytes;
    use reqwest::header::HeaderMap;

    use super::*;
    use crate::fetch::Hop;

    fn u(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    fn scope() -> SiteScope {
        SiteScope::new(&u("https://e.com/"))
    }

    fn hop(status: u16, url: &str) -> Hop {
        Hop {
            status,
            url: u(url),
        }
    }

    fn fetch_result(status: u16, content_type: &str, body: &[u8]) -> FetchResult {
        FetchResult {
            final_url: u("https://e.com/"),
            status,
            chain: Vec::new(),
            headers: HeaderMap::new(),
            content_type: Some(content_type.to_owned()),
            x_robots_tag: None,
            response_ms: 42,
            size_bytes: body.len() as u64,
            body: Some(Bytes::copy_from_slice(body)),
            truncated: false,
        }
    }

    fn redirected(hops: Vec<(u16, &str)>, final_url: &str, status: u16) -> FetchResult {
        let mut r = fetch_result(
            status,
            "text/html",
            b"<title>New</title><a href=\"/z\">z</a>",
        );
        r.final_url = u(final_url);
        r.chain = hops.into_iter().map(|(s, url)| hop(s, url)).collect();
        r
    }

    #[test]
    fn counts_unique_outlinks_and_marks_the_page_indexable() {
        let res = fetch_result(
            200,
            "text/html",
            br#"<title>T</title><a href="/x">x</a><a href="/x">again</a><a rel="nofollow" href="/n">n</a><a href="https://other.org/">o</a>"#,
        );
        let b = &from_fetch(
            &u("https://e.com/"),
            Some(0),
            |_| false,
            &res,
            &scope(),
            |_| true,
        )[0];
        assert_eq!(
            (
                b.record.outlinks_internal,
                b.record.outlinks_external,
                b.record.outlinks_nofollow
            ),
            (2, 1, 1)
        );
        assert_eq!(b.record.indexability, Indexability::Indexable);
        assert!(b.follow_links);
        assert_eq!(b.links.len(), 4);
        assert_eq!(b.record.fields.title.as_deref(), Some("T"));
        assert_eq!(b.record.key_hash, b.record.compute_key_hash());
        assert_eq!((b.record.response_ms, b.record.status), (42, 200));
        assert_eq!(
            b.record.url_hash,
            codoseo_core::url::url_hash(&b.record.url)
        );
    }

    #[test]
    fn self_links_count_as_internal() {
        let res = fetch_result(
            200,
            "text/html",
            br#"<a href="/">home</a><a href="/a">a</a>"#,
        );
        let b = &from_fetch(
            &u("https://e.com/"),
            Some(0),
            |_| false,
            &res,
            &scope(),
            |_| true,
        )[0];
        assert_eq!(b.record.outlinks_internal, 2);
    }

    #[test]
    fn nofollow_is_counted_only_for_internal_links() {
        let res = fetch_result(
            200,
            "text/html",
            br#"<a rel="nofollow" href="https://other.org/">o</a><a rel="nofollow" href="/n">n</a>"#,
        );
        let b = &from_fetch(
            &u("https://e.com/"),
            Some(0),
            |_| false,
            &res,
            &scope(),
            |_| true,
        )[0];
        assert_eq!(
            (
                b.record.outlinks_internal,
                b.record.outlinks_external,
                b.record.outlinks_nofollow
            ),
            (1, 1, 1)
        );
    }

    #[test]
    fn meta_nofollow_keeps_links_and_still_checks_them() {
        let nf = fetch_result(
            200,
            "text/html",
            br#"<meta name="robots" content="nofollow"><a href="/x">x</a>"#,
        );
        let b = &from_fetch(
            &u("https://e.com/"),
            Some(0),
            |_| false,
            &nf,
            &scope(),
            |_| true,
        )[0];
        assert!(b.follow_links);
        assert_eq!(b.links.len(), 1);
        assert_eq!(b.record.outlinks_internal, 1);
    }

    #[test]
    fn x_robots_tag_header_is_copied_and_applies() {
        let mut res = fetch_result(200, "text/html", br#"<a href="/x">x</a>"#);
        res.x_robots_tag = Some("noindex, nofollow".to_owned());
        let b = &from_fetch(
            &u("https://e.com/"),
            Some(0),
            |_| false,
            &res,
            &scope(),
            |_| true,
        )[0];
        assert_eq!(
            b.record.fields.x_robots_tag.as_deref(),
            Some("noindex, nofollow")
        );
        assert_eq!(b.record.indexability, Indexability::Noindex);
        assert!(b.follow_links);
    }

    #[test]
    fn error_pages_and_non_html_are_not_followed() {
        let not_found = fetch_result(404, "text/html", br#"<a href="/x">x</a>"#);
        let b = &from_fetch(
            &u("https://e.com/m"),
            Some(1),
            |_| false,
            &not_found,
            &scope(),
            |_| true,
        )[0];
        assert!(!b.follow_links);
        assert_eq!(b.record.indexability, Indexability::ClientError);

        let mut pdf = fetch_result(200, "application/pdf", b"");
        pdf.body = None;
        pdf.size_bytes = 1234;
        let b = &from_fetch(
            &u("https://e.com/a.pdf"),
            Some(1),
            |_| false,
            &pdf,
            &scope(),
            |_| true,
        )[0];
        assert!(!b.follow_links);
        assert!(b.links.is_empty());
        assert_eq!(b.record.size_bytes, 1234);
        assert_eq!(b.record.content_type.as_deref(), Some("application/pdf"));
    }

    #[test]
    fn sitemap_membership_is_looked_up_per_url() {
        let res = fetch_result(200, "text/html", b"");
        let b = &from_fetch(
            &u("https://e.com/"),
            None,
            |x| x.path() == "/",
            &res,
            &scope(),
            |_| true,
        )[0];
        assert!(b.record.in_sitemap);
        assert_eq!(b.record.depth, None);
    }

    #[test]
    fn redirect_makes_two_records_at_the_same_depth() {
        let r = redirected(vec![(301, "https://e.com/old")], "https://e.com/new", 200);
        let v = from_fetch(
            &u("https://e.com/old"),
            Some(2),
            |_| false,
            &r,
            &scope(),
            |_| true,
        );
        assert_eq!(v.len(), 2);
        let first = &v[0];
        assert_eq!(
            (first.record.status, first.record.indexability),
            (301, Indexability::Redirected)
        );
        assert_eq!(first.record.redirect_target, Some(u("https://e.com/new")));
        assert_eq!(
            first.record.redirect_chain,
            vec![(301, u("https://e.com/old"))]
        );
        assert_eq!((first.record.size_bytes, first.record.response_ms), (0, 42));
        assert!(first.links.is_empty());
        assert!(!first.follow_links);
        assert_eq!(first.record.fields, PageFields::default());
        assert_eq!(first.record.key_hash, first.record.compute_key_hash());

        let second = &v[1];
        assert_eq!(
            (second.record.url.clone(), second.record.depth),
            (u("https://e.com/new"), Some(2))
        );
        assert_eq!(second.record.status, 200);
        assert!(second.record.redirect_chain.is_empty());
        assert_eq!(second.record.redirect_target, None);
        assert_eq!(second.record.fields.title.as_deref(), Some("New"));
        assert_eq!(second.links.len(), 1);
        assert!(second.follow_links);
        assert_eq!(second.record.key_hash, second.record.compute_key_hash());
    }

    #[test]
    fn multi_hop_chain_keeps_every_hop_and_first_status() {
        let r = redirected(
            vec![(302, "https://e.com/a"), (301, "https://e.com/b")],
            "https://e.com/c",
            200,
        );
        let v = from_fetch(
            &u("https://e.com/a"),
            Some(1),
            |_| false,
            &r,
            &scope(),
            |_| true,
        );
        assert_eq!(v[0].record.status, 302);
        assert_eq!(
            v[0].record.redirect_chain,
            vec![(302, u("https://e.com/a")), (301, u("https://e.com/b"))]
        );
        assert_eq!(v[0].record.redirect_target, Some(u("https://e.com/c")));
    }

    #[test]
    fn redirect_target_not_admitted_gives_one_record() {
        let r = redirected(vec![(301, "https://e.com/old")], "https://e.com/new", 200);
        let v = from_fetch(
            &u("https://e.com/old"),
            Some(2),
            |_| false,
            &r,
            &scope(),
            |_| false,
        );
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].record.redirect_target, Some(u("https://e.com/new")));
    }

    #[test]
    fn external_redirect_target_is_never_offered_to_admit() {
        let r = redirected(vec![(301, "https://e.com/out")], "https://other.org/x", 200);
        let v = from_fetch(
            &u("https://e.com/out"),
            Some(1),
            |_| false,
            &r,
            &scope(),
            |_| panic!("external targets must not be admitted"),
        );
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].record.redirect_target, Some(u("https://other.org/x")));
    }

    #[test]
    fn no_redirect_never_calls_admit() {
        let res = fetch_result(200, "text/html", b"");
        let v = from_fetch(
            &u("https://e.com/"),
            Some(0),
            |_| false,
            &res,
            &scope(),
            |_| panic!("no redirect, nothing to admit"),
        );
        assert_eq!(v.len(), 1);
    }

    #[test]
    fn errors_map_one_to_one() {
        let url = u("https://e.com/t");
        let cases: Vec<(FetchError, FetchFailure)> = vec![
            (FetchError::Timeout, FetchFailure::Timeout),
            (FetchError::Connect("x".into()), FetchFailure::Connect),
            (FetchError::Blocked("x".into()), FetchFailure::Blocked),
            (
                FetchError::InvalidRedirect {
                    location: "x".into(),
                },
                FetchFailure::InvalidRedirect,
            ),
            (FetchError::Http("x".into()), FetchFailure::Other),
            (FetchError::Client("x".into()), FetchFailure::Other),
        ];
        for (err, want) in cases {
            let r = from_error(&url, Some(1), true, &err);
            assert_eq!((r.error, r.status), (Some(want), 0), "{err}");
            assert!(r.in_sitemap);
            assert_eq!(r.indexability, Indexability::ServerError);
            assert!(r.redirect_chain.is_empty());
            assert_eq!(r.key_hash, r.compute_key_hash());
        }
    }

    #[test]
    fn redirect_errors_keep_the_chain_and_first_status() {
        let looped = from_error(
            &u("https://e.com/l"),
            Some(1),
            false,
            &FetchError::RedirectLoop {
                chain: vec![hop(301, "https://e.com/l")],
            },
        );
        assert_eq!(
            (looped.status, looped.error),
            (301, Some(FetchFailure::RedirectLoop))
        );
        assert_eq!(looped.redirect_chain, vec![(301, u("https://e.com/l"))]);

        let many = from_error(
            &u("https://e.com/1"),
            Some(1),
            false,
            &FetchError::TooManyRedirects {
                chain: vec![hop(302, "https://e.com/1"), hop(301, "https://e.com/2")],
            },
        );
        assert_eq!(
            (many.status, many.error),
            (302, Some(FetchFailure::TooManyRedirects))
        );
        assert_eq!(many.redirect_chain.len(), 2);
    }

    fn headers(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (name, value) in pairs {
            h.append(*name, value.parse().unwrap());
        }
        h
    }

    fn flags_with(pairs: &[(&'static str, &'static str)], body: &[u8]) -> PageFlags {
        let mut res = fetch_result(200, "text/html", body);
        res.headers = headers(pairs);
        from_fetch(
            &u("https://e.com/"),
            Some(0),
            |_| false,
            &res,
            &scope(),
            |_| true,
        )[0]
        .record
        .fields
        .flags
    }

    const SECURITY: [PageFlags; 5] = [
        PageFlags::NO_HSTS,
        PageFlags::NO_CSP,
        PageFlags::NO_NOSNIFF,
        PageFlags::NO_FRAME_PROTECTION,
        PageFlags::NO_REFERRER_POLICY,
    ];

    #[test]
    fn missing_security_headers_are_flagged() {
        let f = flags_with(&[], b"<title>T</title>");
        for flag in SECURITY {
            assert!(f.contains(flag), "{flag:?}");
        }
    }

    #[test]
    fn a_link_header_canonical_counts_when_the_html_has_none() {
        let mut res = fetch_result(200, "text/html", b"<title>T</title>");
        res.headers = headers(&[("link", "<https://e.com/other>; rel=\"canonical\"")]);
        let built = from_fetch(
            &u("https://e.com/"),
            Some(0),
            |_| false,
            &res,
            &scope(),
            |_| true,
        );
        let r = &built[0].record;
        assert_eq!(r.fields.canonical, Some(u("https://e.com/other")));
        assert_eq!(r.indexability, Indexability::Canonicalised);

        let mut res = fetch_result(
            200,
            "text/html",
            b"<link rel=canonical href=\"https://e.com/\"><title>T</title>",
        );
        res.headers = headers(&[("link", "<https://e.com/other>; rel=canonical")]);
        let built = from_fetch(
            &u("https://e.com/"),
            Some(0),
            |_| false,
            &res,
            &scope(),
            |_| true,
        );
        let r = &built[0].record;
        assert_eq!(r.fields.canonical, Some(u("https://e.com/")));
        assert_eq!(r.indexability, Indexability::Indexable);
        assert!(
            r.fields
                .flags
                .contains(PageFlags::CANONICAL_HEADER_MISMATCH)
        );
    }

    #[test]
    fn present_security_headers_clear_the_flags() {
        let f = flags_with(
            &[
                (
                    "strict-transport-security",
                    "max-age=31536000; includeSubDomains",
                ),
                ("content-security-policy", "default-src 'self'"),
                ("x-content-type-options", "NoSniff"),
                ("x-frame-options", "SAMEORIGIN"),
                ("referrer-policy", "strict-origin-when-cross-origin"),
            ],
            b"<title>T</title>",
        );
        for flag in SECURITY {
            assert!(!f.contains(flag), "{flag:?}");
        }
    }

    #[test]
    fn header_values_that_do_not_protect_still_count_as_missing() {
        let f = flags_with(
            &[
                // max-age=0 tells browsers to forget HSTS.
                ("strict-transport-security", "max-age=0"),
                ("x-content-type-options", "sniff"),
                ("x-frame-options", ""),
            ],
            b"<title>T</title>",
        );
        assert!(f.contains(PageFlags::NO_HSTS));
        assert!(f.contains(PageFlags::NO_NOSNIFF));
        assert!(f.contains(PageFlags::NO_FRAME_PROTECTION));
    }

    #[test]
    fn csp_frame_ancestors_stands_in_for_x_frame_options() {
        let f = flags_with(
            &[("content-security-policy", "frame-ancestors 'self'")],
            b"<title>T</title>",
        );
        assert!(!f.contains(PageFlags::NO_FRAME_PROTECTION));
        assert!(!f.contains(PageFlags::NO_CSP));
        // A CSP without it does not.
        let f = flags_with(
            &[("content-security-policy", "default-src 'self'; img-src *")],
            b"<title>T</title>",
        );
        assert!(f.contains(PageFlags::NO_FRAME_PROTECTION));
        // A report-only policy enforces nothing.
        let f = flags_with(
            &[(
                "content-security-policy-report-only",
                "frame-ancestors 'self'",
            )],
            b"<title>T</title>",
        );
        assert!(f.contains(PageFlags::NO_FRAME_PROTECTION) && f.contains(PageFlags::NO_CSP));
    }

    #[test]
    fn meta_policies_stand_in_for_the_headers() {
        let f = flags_with(
            &[],
            br#"<meta http-equiv="content-security-policy" content="default-src 'self'">
                <meta name="referrer" content="no-referrer"><title>T</title>"#,
        );
        assert!(!f.contains(PageFlags::NO_CSP) && !f.contains(PageFlags::NO_REFERRER_POLICY));
        // A CSP meta can't set frame-ancestors; browsers ignore it there.
        assert!(f.contains(PageFlags::NO_FRAME_PROTECTION));
    }

    #[test]
    fn a_page_without_a_body_gets_no_flags() {
        let mut pdf = fetch_result(200, "application/pdf", b"");
        pdf.body = None;
        let b = &from_fetch(
            &u("https://e.com/a.pdf"),
            Some(1),
            |_| false,
            &pdf,
            &scope(),
            |_| true,
        )[0];
        assert!(b.record.fields.flags.is_empty());
    }

    #[test]
    fn robots_blocked_record() {
        let r = robots_blocked(&u("https://e.com/p"), Some(1), true);
        assert_eq!(r.indexability, Indexability::BlockedByRobots);
        assert_eq!(
            (r.status, r.error, r.depth, r.in_sitemap),
            (0, None, Some(1), true)
        );
        assert_eq!(r.key_hash, r.compute_key_hash());
    }
}
