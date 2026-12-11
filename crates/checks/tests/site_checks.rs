mod common;

use codoseo_checks::{MAX_INLINK_SAMPLES, check_page, run_checks};
use codoseo_core::check::{CheckId, IssueBits};
use codoseo_core::output::{Edge, StopReason};
use codoseo_core::page::{FetchFailure, Indexability, PageRecord};
use common::{home, out, pg, u};

fn broken(path: &str) -> codoseo_core::page::PageRecord {
    let mut p = pg(path);
    p.status = 404;
    p.indexability = Indexability::ClientError;
    p
}

#[test]
fn inlinks_count_unique_sources_without_self_links() {
    let mut o = out(
        vec![home(), pg("/a"), pg("/b")],
        &[(0, 1), (0, 1), (2, 1), (1, 1)],
    );
    run_checks(&mut o);
    assert_eq!(o.pages[1].inlinks, 2);
}

#[test]
fn duplicate_titles_flag_every_page_in_the_group() {
    let a = pg("/a");
    let mut b = pg("/b");
    let mut noindex_copy = pg("/c");
    let shared = a.fields.title.clone();
    b.fields.title = shared.clone();
    noindex_copy.fields.title = shared;
    noindex_copy.indexability = Indexability::Noindex;
    let mut o = out(vec![home(), a, b, noindex_copy], &[(0, 1), (0, 2), (0, 3)]);
    run_checks(&mut o);
    assert!(o.pages[1].issues.contains(CheckId::TitleDuplicate));
    assert!(o.pages[2].issues.contains(CheckId::TitleDuplicate));
    assert!(!o.pages[3].issues.contains(CheckId::TitleDuplicate));
    assert!(!o.pages[0].issues.contains(CheckId::TitleDuplicate));
}

#[test]
fn duplicate_title_ignores_case_and_surrounding_space() {
    let a = pg("/a");
    let mut b = pg("/b");
    b.fields.title = a
        .fields
        .title
        .as_ref()
        .map(|t| format!("  {}  ", t.to_uppercase()));
    let mut o = out(vec![home(), a, b], &[(0, 1), (0, 2)]);
    run_checks(&mut o);
    assert!(o.pages[1].issues.contains(CheckId::TitleDuplicate));
    assert!(o.pages[2].issues.contains(CheckId::TitleDuplicate));
}

#[test]
fn duplicate_description_h1_and_content() {
    let a = pg("/a");
    let mut b = pg("/b");
    b.fields.meta_description = a.fields.meta_description.clone();
    b.fields.h1 = vec![format!("  {}", a.fields.h1[0].to_uppercase())];
    b.fields.content_hash = a.fields.content_hash;
    let mut o = out(vec![home(), a, b], &[(0, 1), (0, 2)]);
    run_checks(&mut o);
    for i in [1, 2] {
        let bits = o.pages[i].issues;
        assert!(bits.contains(CheckId::DescriptionDuplicate));
        assert!(bits.contains(CheckId::H1Duplicate));
        assert!(bits.contains(CheckId::ContentDuplicate));
        assert!(!bits.contains(CheckId::TitleDuplicate));
    }
}

#[test]
fn link_to_404_flags_the_linking_page() {
    let mut o = out(vec![home(), broken("/gone")], &[(0, 1)]);
    run_checks(&mut o);
    assert!(o.pages[0].issues.contains(CheckId::LinksToBroken));
    assert!(o.pages[1].issues.contains(CheckId::Http4xx));
    assert!(!o.pages[1].issues.contains(CheckId::LinksToBroken));
}

#[test]
fn link_to_failed_fetch_or_5xx_is_broken_and_to_redirect_is_not() {
    let mut failed = pg("/failed");
    failed.status = 0;
    failed.error = Some(FetchFailure::Timeout);
    let mut server = pg("/server");
    server.status = 503;
    let mut moved = pg("/moved");
    moved.status = 301;
    moved.indexability = Indexability::Redirected;
    let mut o = out(
        vec![home(), failed, server, moved, pg("/x"), pg("/y"), pg("/z")],
        &[(0, 1), (4, 2), (5, 3), (6, 6)],
    );
    run_checks(&mut o);
    assert!(o.pages[0].issues.contains(CheckId::LinksToBroken));
    assert!(o.pages[4].issues.contains(CheckId::LinksToBroken));
    assert!(!o.pages[5].issues.contains(CheckId::LinksToBroken));
    assert!(o.pages[5].issues.contains(CheckId::LinksToRedirect));
    assert!(!o.pages[0].issues.contains(CheckId::LinksToRedirect));
    assert!(!o.pages[6].issues.contains(CheckId::LinksToBroken));
}

#[test]
fn orphan_is_a_sitemap_page_with_no_inlinks() {
    let mut orphan = pg("/orphan");
    orphan.depth = None;
    let mut o = out(vec![home(), pg("/a"), orphan], &[(0, 1)]);
    run_checks(&mut o);
    assert!(o.pages[2].issues.contains(CheckId::Orphan));
    assert!(
        !o.pages[0].issues.contains(CheckId::Orphan),
        "the origin page is never an orphan"
    );
    assert!(!o.pages[1].issues.contains(CheckId::Orphan));
}

#[test]
fn redirect_target_reached_by_a_link_is_not_an_orphan() {
    // Home links `/p0`, which 301s to the sitemap-listed `/p0/`. Nothing links `/p0/`
    // directly, but the crawl reached it (it has a depth), so it is not an orphan.
    let mut hop = pg("/p0");
    hop.status = 301;
    hop.indexability = Indexability::Redirected;
    hop.in_sitemap = false;
    hop.redirect_target = Some(u("https://e.com/p0/"));
    let target = pg("/p0/");
    let mut only_in_sitemap = pg("/lost");
    only_in_sitemap.depth = None;
    let mut o = out(vec![home(), hop, target, only_in_sitemap], &[(0, 1)]);
    run_checks(&mut o);
    assert_eq!(o.pages[2].inlinks, 0);
    assert!(
        !o.pages[2].issues.contains(CheckId::Orphan),
        "a redirect target the crawl reached is not an orphan"
    );
    assert!(o.pages[3].issues.contains(CheckId::Orphan));
}

#[test]
fn page_outside_the_sitemap_is_not_an_orphan() {
    let mut p = pg("/a");
    p.in_sitemap = false;
    let mut o = out(vec![home(), p], &[]);
    run_checks(&mut o);
    assert!(!o.pages[1].issues.contains(CheckId::Orphan));
}

#[test]
fn sitemap_page_that_redirects() {
    let mut p = pg("/a");
    p.status = 301;
    p.indexability = Indexability::Redirected;
    let mut o = out(vec![home(), p], &[(0, 1)]);
    run_checks(&mut o);
    assert!(o.pages[1].issues.contains(CheckId::SitemapNon200));
}

#[test]
fn sitemap_page_that_is_noindex_or_canonicalised() {
    let mut noindex = pg("/n");
    noindex.indexability = Indexability::Noindex;
    let mut canon = pg("/c");
    canon.indexability = Indexability::Canonicalised;
    let mut o = out(vec![home(), noindex, canon], &[(0, 1), (0, 2)]);
    run_checks(&mut o);
    assert!(o.pages[1].issues.contains(CheckId::SitemapNoindex));
    assert!(!o.pages[1].issues.contains(CheckId::SitemapCanonicalised));
    assert!(o.pages[2].issues.contains(CheckId::SitemapCanonicalised));
    assert!(!o.pages[2].issues.contains(CheckId::SitemapNoindex));
}

#[test]
fn indexable_page_missing_from_a_non_empty_sitemap() {
    let mut p = pg("/a");
    p.in_sitemap = false;
    let mut o = out(vec![home(), p], &[(0, 1)]);
    run_checks(&mut o);
    assert!(o.pages[1].issues.contains(CheckId::NotInSitemap));
    assert!(!o.pages[0].issues.contains(CheckId::NotInSitemap));

    o.sitemap.url_count = 0;
    run_checks(&mut o);
    assert!(!o.pages[1].issues.contains(CheckId::NotInSitemap));
}

#[test]
fn canonical_to_404() {
    let mut p = pg("/a");
    p.fields.canonical = Some(u("https://e.com/gone"));
    p.indexability = Indexability::Canonicalised;
    let mut o = out(vec![home(), p, broken("/gone")], &[(0, 1), (0, 2)]);
    run_checks(&mut o);
    assert!(o.pages[1].issues.contains(CheckId::CanonicalToNon200));
    assert!(!o.pages[2].issues.contains(CheckId::CanonicalToNon200));
}

#[test]
fn canonical_to_a_good_or_uncrawled_page_is_fine() {
    let mut p = pg("/a");
    p.fields.canonical = Some(u("https://e.com/b"));
    p.indexability = Indexability::Canonicalised;
    let mut q = pg("/q");
    q.fields.canonical = Some(u("https://e.com/never-crawled"));
    q.indexability = Indexability::Canonicalised;
    let mut o = out(vec![home(), p, pg("/b"), q], &[(0, 1), (0, 2), (0, 3)]);
    run_checks(&mut o);
    assert!(!o.pages[1].issues.contains(CheckId::CanonicalToNon200));
    assert!(!o.pages[3].issues.contains(CheckId::CanonicalToNon200));
}

#[test]
fn site_wide_checks() {
    let mut o = out(vec![home()], &[]);
    o.stop = StopReason::RobotsBlocked;
    o.sitemap.url_count = 0;
    let r = run_checks(&mut o);
    assert!(r.counts.contains(&(CheckId::RobotsBlocksSite, 1)));
    assert!(r.counts.contains(&(CheckId::SitemapMissing, 1)));
    assert!(
        !o.pages[0].issues.intersects(IssueBits::from_checks(&[
            CheckId::RobotsBlocksSite,
            CheckId::SitemapMissing
        ])),
        "site-wide checks set no page bit"
    );
}

#[test]
fn samples_cap_at_20_but_keep_every_broken_link() {
    // page 0 = home, 1 = /popular (200), 2 = /gone (404), then 30 linkers to each
    let mut pages = vec![home(), pg("/popular"), broken("/gone")];
    let mut edges = vec![];
    for i in 0..60u32 {
        pages.push(pg(&format!("/l{i}")));
        let from = 3 + i;
        edges.push((from, if i < 30 { 1 } else { 2 }));
    }
    let mut o = out(pages, &edges);
    let r = run_checks(&mut o);
    assert_eq!(MAX_INLINK_SAMPLES, 20);
    assert_eq!(
        r.inlink_samples.iter().filter(|s| s.target == 1).count(),
        20
    );
    assert_eq!(
        r.inlink_samples.iter().filter(|s| s.target == 2).count(),
        30
    );
}

#[test]
fn samples_copy_anchor_and_flags_and_skip_self_links() {
    let mut o = out(vec![home(), pg("/a")], &[]);
    o.links.anchors = vec!["first".into(), "second".into()];
    o.links.edges = vec![
        Edge {
            from: 0,
            to: 1,
            anchor: 1,
            nofollow: true,
        },
        Edge {
            from: 1,
            to: 1,
            anchor: 0,
            nofollow: false,
        },
    ];
    let r = run_checks(&mut o);
    assert_eq!(r.inlink_samples.len(), 1);
    let s = &r.inlink_samples[0];
    assert_eq!(
        (s.source, s.target, s.anchor.as_str(), s.nofollow),
        (0, 1, "second", true)
    );
}

#[test]
fn nav_links_on_every_page_count_once_per_source() {
    // 5 nav pages (1..=5), 200 content pages (6..=205), two edges from each to each nav page
    let mut pages = vec![home()];
    pages.extend((0..5).map(|i| pg(&format!("/nav{i}"))));
    pages.extend((0..200).map(|i| pg(&format!("/c{i}"))));
    let mut edges = vec![];
    for n in 1..=5u32 {
        edges.push((n, n));
    }
    for c in 6..206u32 {
        for n in 1..=5u32 {
            edges.push((c, n));
            edges.push((c, n));
        }
    }
    let mut o = out(pages, &edges);
    let r = run_checks(&mut o);
    for n in 1..=5usize {
        assert_eq!(o.pages[n].inlinks, 200);
    }
    // samples stay bounded however many edges the navigation adds
    assert_eq!(r.inlink_samples.len(), 5 * MAX_INLINK_SAMPLES);
}

#[test]
fn run_checks_is_idempotent() {
    let mut a = pg("/a");
    a.status = 404;
    let mut o = out(vec![home(), a, pg("/b")], &[(0, 1), (2, 1)]);
    let first = run_checks(&mut o);
    let pages = o.pages.clone();
    let second = run_checks(&mut o);
    assert_eq!(first, second);
    assert_eq!(pages, o.pages);
}

#[test]
fn summary_counts_statuses_depth_and_response_time() {
    let mut failed = pg("/failed");
    failed.status = 0;
    failed.error = Some(FetchFailure::Timeout);
    failed.response_ms = 0;
    failed.indexability = Indexability::ServerError;
    let mut blocked = pg("/blocked");
    blocked.status = 0;
    blocked.indexability = Indexability::BlockedByRobots;
    let mut moved = pg("/moved");
    moved.status = 301;
    moved.indexability = Indexability::Redirected;
    moved.response_ms = 200;
    let mut server = pg("/server");
    server.status = 500;
    server.response_ms = 300;
    server.indexability = Indexability::ServerError;
    let mut deep = pg("/deep");
    deep.depth = Some(12);
    let mut nodepth = pg("/nodepth");
    nodepth.depth = None;
    let pages = vec![
        home(),
        broken("/gone"),
        failed,
        blocked,
        moved,
        server,
        deep,
        nodepth,
    ];
    let mut o = out(pages, &[]);
    let s = run_checks(&mut o).summary;
    assert_eq!(s.pages, 8);
    assert_eq!(s.indexable, 3);
    assert_eq!(
        (
            s.status.ok,
            s.status.redirect,
            s.status.client_error,
            s.status.server_error,
            s.status.failed,
            s.status.blocked
        ),
        (3, 1, 1, 1, 1, 1)
    );
    // depths: home 0, six pages at the default depth 1, one at 12 (10+), one without
    let mut expected = vec![0u32; 11];
    expected[0] = 1;
    expected[1] = 5;
    expected[10] = 1;
    assert_eq!(s.depth, expected);
    assert_eq!(s.no_depth, 1);
    // responses: 120 (home) + 120 (gone) + 200 + 300 + 120 (deep) + 120 (nodepth) over 6
    assert_eq!(s.avg_response_ms, (120 + 120 + 200 + 300 + 120 + 120) / 6);
}

#[test]
fn empty_crawl_summary_is_empty() {
    let mut o = out(vec![], &[]);
    let r = run_checks(&mut o);
    assert!(r.summary.depth.is_empty());
    assert_eq!((r.summary.pages, r.summary.avg_response_ms), (0, 0));
}

#[test]
fn counts_are_in_check_id_order_and_checks_passed_follows() {
    let mut a = pg("/a");
    a.status = 404;
    a.indexability = Indexability::ClientError;
    let mut o = out(vec![home(), a], &[(0, 1)]);
    let r = run_checks(&mut o);
    let ids: Vec<u8> = r.counts.iter().map(|(c, _)| c.bit()).collect();
    assert!(ids.windows(2).all(|w| w[0] < w[1]));
    assert!(r.counts.iter().all(|(_, n)| *n > 0));
    assert_eq!(r.checks_total, 115);
    assert_eq!(usize::from(r.checks_passed), 115 - r.counts.len());
}

#[test]
fn check_page_runs_page_checks_only() {
    let mut p = pg("/a");
    p.status = 404;
    p.issues = IssueBits::from_checks(&[CheckId::SlowResponse]);
    // A bit past the first word, from a newer version, is replaced too.
    p.issues.insert_bit(200);
    check_page(&mut p);
    assert!(!p.issues.contains_bit(200));
    assert!(p.issues.contains(CheckId::Http4xx));
    assert!(!p.issues.contains(CheckId::SlowResponse));
}

#[test]
fn dead_outbound_targets_flag_every_page_that_uses_them() {
    use codoseo_core::output::{BrokenTarget, OutboundKind, OutboundReport};

    let mut o = out(vec![home(), pg("/a"), pg("/b")], &[(0, 1), (0, 2)]);
    let target = |path: &str, kind, from: &[u32]| BrokenTarget {
        url: u(&format!("https://other.org{path}")),
        kind,
        status: 404,
        from: from.to_vec(),
    };
    o.outbound = OutboundReport {
        checked: 9,
        unchecked: 0,
        broken: vec![
            target("/dead", OutboundKind::Link, &[0, 1]),
            target("/gone.png", OutboundKind::Image, &[1]),
            target("/gone.js", OutboundKind::Script, &[2]),
            target("/gone.css", OutboundKind::Stylesheet, &[2, 99]),
        ],
    };
    let r = run_checks(&mut o);
    let count = |id: CheckId| {
        r.counts
            .iter()
            .find(|(c, _)| *c == id)
            .map_or(0, |(_, n)| *n)
    };
    assert_eq!(count(CheckId::LinksToBrokenExternal), 2);
    assert_eq!(count(CheckId::BrokenImages), 1);
    // A script and a stylesheet on the same page are one affected page.
    assert_eq!(count(CheckId::BrokenResources), 1);
    assert!(o.pages[0].issues.contains(CheckId::LinksToBrokenExternal));
    assert!(!o.pages[0].issues.contains(CheckId::BrokenImages));
    assert!(o.pages[1].issues.contains(CheckId::BrokenImages));
    assert!(o.pages[2].issues.contains(CheckId::BrokenResources));
}

#[test]
fn a_home_page_address_that_does_not_lead_to_the_site_fails_site_wide() {
    use codoseo_core::output::HomeVariant;

    let variant = |url: &str, status: u16, final_url: &str, ok: bool| HomeVariant {
        url: u(url),
        status,
        final_url: u(final_url),
        ok,
    };
    let mut o = out(vec![home(), pg("/a")], &[(0, 1)]);
    o.signals.home_variants = vec![
        variant("http://e.com/", 200, "https://e.com/", true),
        variant("https://www.e.com/", 200, "https://e.com/", true),
    ];
    let r = run_checks(&mut o);
    assert!(
        !r.counts
            .iter()
            .any(|(c, _)| *c == CheckId::HomeVariantBroken)
    );
    assert!(r.summary.broken_home_variants.is_empty());

    o.signals.home_variants.push(variant(
        "http://www.e.com/",
        404,
        "http://www.e.com/",
        false,
    ));
    let r = run_checks(&mut o);
    // Site-wide: counted once, and no page carries the bit.
    assert!(r.counts.contains(&(CheckId::HomeVariantBroken, 1)));
    assert!(
        o.pages
            .iter()
            .all(|p| !p.issues.contains(CheckId::HomeVariantBroken))
    );
    assert_eq!(r.summary.broken_home_variants.len(), 1);
    assert_eq!(r.summary.broken_home_variants[0].status, 404);
}

#[test]
fn hreflang_alternates_must_load_be_indexable_and_link_back() {
    let alt = |p: &mut codoseo_core::page::PageRecord, pairs: &[(&str, &str)]| {
        p.fields.hreflang = pairs
            .iter()
            .map(|(lang, path)| ((*lang).to_owned(), u(&format!("https://e.com{path}"))))
            .collect();
    };
    // /en and /de name each other; /fr is named by /en but does not link back; /es is gone;
    // /it is noindex. An alternate on another site was never fetched and says nothing.
    let mut en = pg("/en");
    alt(
        &mut en,
        &[
            ("en", "/en"),
            ("de", "/de"),
            ("fr", "/fr"),
            ("es", "/es"),
            ("it", "/it"),
        ],
    );
    en.fields
        .hreflang
        .push(("ja".to_owned(), u("https://e.jp/")));
    let mut de = pg("/de");
    alt(&mut de, &[("de", "/de"), ("en", "/en")]);
    let mut fr = pg("/fr");
    alt(&mut fr, &[("fr", "/fr")]);
    let mut es = pg("/es");
    es.status = 404;
    es.indexability = Indexability::ClientError;
    let mut it = pg("/it");
    it.indexability = Indexability::Noindex;
    let mut bad = pg("/bad");
    alt(&mut bad, &[("en_US", "/bad"), ("en-UK", "/bad")]);

    let mut o = out(
        vec![home(), en, de, fr, es, it, bad],
        &[(0, 1), (0, 2), (0, 3), (0, 4), (0, 5), (0, 6)],
    );
    run_checks(&mut o);
    let has = |i: usize, id: CheckId| o.pages[i].issues.contains(id);
    assert!(
        has(1, CheckId::HreflangToBroken),
        "/es is 404 and /it is noindex"
    );
    assert!(has(1, CheckId::HreflangNoReturn), "/fr does not name /en");
    assert!(!has(2, CheckId::HreflangToBroken));
    assert!(
        !has(2, CheckId::HreflangNoReturn),
        "/de and /en name each other"
    );
    assert!(!has(3, CheckId::HreflangNoReturn), "/fr names only itself");
    assert!(has(6, CheckId::HreflangInvalidCode));
    assert!(!has(1, CheckId::HreflangInvalidCode));
}

#[test]
fn robots_ignored_for_crawling_still_reports_what_it_would_block() {
    use codoseo_core::output::RobotsIgnored;
    use codoseo_core::url::url_hash;
    let hashed = |mut p: codoseo_core::page::PageRecord| {
        p.url_hash = url_hash(&p.url);
        p
    };
    let pages = vec![hashed(home()), hashed(pg("/private")), hashed(pg("/open"))];
    let blocked = pages[1].url_hash;

    // The pages were fetched (robots.txt ignored on the owner's request), and robots.txt
    // disallows /private and the home page.
    let mut o = out(pages.clone(), &[(0, 1), (0, 2)]);
    o.robots_ignored = Some(RobotsIgnored {
        blocks_site: true,
        pages: vec![blocked],
    });
    let r = run_checks(&mut o);
    assert!(o.pages[1].issues.contains(CheckId::BlockedByRobots));
    assert!(!o.pages[2].issues.contains(CheckId::BlockedByRobots));
    assert!(r.counts.contains(&(CheckId::BlockedByRobots, 1)));
    assert!(r.counts.contains(&(CheckId::RobotsBlocksSite, 1)));
    assert_eq!(r.summary.robots_ignored, Some(1));
    // Not indexable once live: robots.txt keeps search engines off it.
    assert_eq!(r.summary.indexable, 2);
    // Its content was still checked like any fetched page's.
    assert_eq!(o.pages[1].status, 200);

    // A normal crawl says nothing of the sort.
    let mut normal = out(pages, &[(0, 1), (0, 2)]);
    let r = run_checks(&mut normal);
    assert!(
        !r.counts
            .iter()
            .any(|(id, _)| matches!(id, CheckId::BlockedByRobots | CheckId::RobotsBlocksSite))
    );
    assert_eq!(r.summary.robots_ignored, None);
    assert_eq!(r.summary.indexable, 3);
}

#[test]
fn pages_with_the_same_h2_outline_are_duplicates_and_a_shared_section_is_not() {
    let outline = |p: &mut PageRecord, h2: &[&str]| {
        p.fields.h2 = h2.iter().map(|h| (*h).to_owned()).collect();
    };
    let (mut a, mut b, mut c, mut d) = (pg("/a"), pg("/b"), pg("/c"), pg("/d"));
    // /a and /b say the same thing, case and spacing aside.
    outline(&mut a, &["Sizes", "Delivery"]);
    outline(&mut b, &["sizes", " Delivery "]);
    // /c and /d open with the same template section, then go their own way.
    outline(&mut c, &["The short version", "Trail shoes"]);
    outline(&mut d, &["The short version", "Road shoes"]);
    let mut o = out(vec![home(), a, b, c, d], &[(0, 1), (0, 2), (0, 3), (0, 4)]);
    run_checks(&mut o);
    let has = |i: usize| o.pages[i].issues.contains(CheckId::H2Duplicate);
    assert!(has(1) && has(2));
    assert!(
        !has(3) && !has(4),
        "a shared first H2 is a template, not a duplicate"
    );
    assert!(!has(0));
}

#[test]
fn pages_without_h2_or_kept_out_of_search_are_not_h2_duplicates() {
    let (mut a, mut b, mut c, mut d) = (pg("/a"), pg("/b"), pg("/c"), pg("/d"));
    a.fields.h2.clear();
    b.fields.h2.clear();
    c.fields.h2 = vec!["Same".into()];
    d.fields.h2 = vec!["Same".into()];
    d.indexability = Indexability::Noindex;
    let mut o = out(vec![home(), a, b, c, d], &[(0, 1), (0, 2), (0, 3), (0, 4)]);
    run_checks(&mut o);
    for i in 0..5 {
        assert!(
            !o.pages[i].issues.contains(CheckId::H2Duplicate),
            "page {i}"
        );
    }
    assert!(o.pages[1].issues.contains(CheckId::H2Missing));
}

#[test]
fn the_summary_counts_urls_too_long_and_leaves_the_score_alone() {
    let mut normal = out(vec![home(), pg("/a")], &[(0, 1)]);
    let mut long = out(vec![home(), pg("/a")], &[(0, 1)]);
    long.urls_too_long = 3;
    let a = run_checks(&mut normal);
    let b = run_checks(&mut long);
    assert_eq!(a.summary.urls_too_long, 0);
    assert_eq!(b.summary.urls_too_long, 3);
    assert_eq!(a.health_score, b.health_score);
    assert_eq!(a.counts, b.counts);
}

#[test]
fn links_to_problem_pages_are_listed_up_to_the_cap_and_the_rest_counted() {
    // Two pages linking to a broken page through more edges than the cap lists.
    let extra = codoseo_core::output::MAX_PROBLEM_INLINKS;
    let edges: Vec<(u32, u32)> = (0..extra + 30).map(|i| ((i % 2) as u32, 2)).collect();
    let mut o = out(vec![home(), pg("/a"), broken("/gone")], &edges);
    let report = run_checks(&mut o);
    let to_gone = report
        .inlink_samples
        .iter()
        .filter(|s| s.target == 2)
        .count();
    assert_eq!(to_gone, MAX_INLINK_SAMPLES + extra);
    assert_eq!(o.dropped.inlinks, 30 - MAX_INLINK_SAMPLES as u32);
    assert_eq!(report.summary.dropped.inlinks, o.dropped.inlinks);
}

#[test]
fn canonical_chains_follow_one_step() {
    // /a names /b as canonical, and /b names /c: a chain. /d names /c, which names itself.
    let mut a = pg("/a");
    a.fields.canonical = Some(u("https://e.com/b"));
    a.indexability = Indexability::Canonicalised;
    let mut b = pg("/b");
    b.fields.canonical = Some(u("https://e.com/c"));
    b.indexability = Indexability::Canonicalised;
    let c = pg("/c");
    let mut d = pg("/d");
    d.fields.canonical = Some(u("https://e.com/c"));
    d.indexability = Indexability::Canonicalised;
    // A canonical to a page the crawl never fetched says nothing.
    let mut e = pg("/e");
    e.fields.canonical = Some(u("https://e.com/elsewhere"));
    e.indexability = Indexability::Canonicalised;
    let mut o = out(
        vec![home(), a, b, c, d, e],
        &[(0, 1), (0, 2), (0, 3), (0, 4), (0, 5)],
    );
    run_checks(&mut o);
    let has = |i: usize| o.pages[i].issues.contains(CheckId::CanonicalChain);
    assert!(has(1));
    assert!(!has(2) && !has(3) && !has(4) && !has(5) && !has(0));
}

#[test]
fn hreflang_codes_must_match_what_each_page_calls_itself() {
    let alt = |p: &mut PageRecord, pairs: &[(&str, &str)]| {
        p.fields.hreflang = pairs
            .iter()
            .map(|(lang, path)| ((*lang).to_owned(), u(&format!("https://e.com{path}"))))
            .collect();
    };
    // /en calls /de "fr", but /de calls itself "de". /de calls /en "EN-gb", which /en uses.
    let mut en = pg("/en");
    alt(
        &mut en,
        &[("en-GB", "/en"), ("fr", "/de"), ("x-default", "/en")],
    );
    let mut de = pg("/de");
    alt(
        &mut de,
        &[("de", "/de"), ("EN-gb", "/en"), ("x-default", "/en")],
    );
    let mut o = out(vec![home(), en, de], &[(0, 1), (0, 2)]);
    run_checks(&mut o);
    let has = |i: usize| {
        o.pages[i]
            .issues
            .contains(CheckId::HreflangReturnCodeMismatch)
    };
    assert!(has(1), "/en calls /de fr");
    assert!(!has(2), "/de names /en with the code /en uses");
}

#[test]
fn pagination_targets_and_canonicals() {
    use codoseo_core::page::Pagination;
    let pages = |next: Option<&str>, prev: Option<&str>| {
        Some(Box::new(Pagination {
            next: next.map(|p| u(&format!("https://e.com{p}"))),
            prev: prev.map(|p| u(&format!("https://e.com{p}"))),
        }))
    };
    // /blog is page 1, /blog/2 page 2 canonicalised to /blog, /blog/3 page 3 with its own
    // canonical, whose next (/blog/4) is gone and whose prev (/blog/2) is fine.
    let mut first = pg("/blog");
    first.fields.pagination = pages(Some("/blog/2"), None);
    let mut second = pg("/blog/2");
    second.fields.pagination = pages(Some("/blog/3"), Some("/blog"));
    second.fields.canonical = Some(u("https://e.com/blog"));
    second.indexability = Indexability::Canonicalised;
    let mut third = pg("/blog/3");
    third.fields.pagination = pages(Some("/blog/4"), Some("/blog/2"));
    let fourth = broken("/blog/4");
    // A page 2 canonicalised to a view-all page is fine.
    let mut view_all_page = pg("/list/2");
    view_all_page.fields.pagination = pages(None, Some("/list"));
    view_all_page.fields.canonical = Some(u("https://e.com/list/all"));
    view_all_page.indexability = Indexability::Canonicalised;
    let mut first_list = pg("/list");
    first_list.fields.pagination = pages(Some("/list/2"), None);
    let all = pg("/list/all");
    let mut noindex_next = pg("/n");
    noindex_next.fields.pagination = pages(Some("/n/2"), None);
    let mut n2 = pg("/n/2");
    n2.fields.meta_robots = Some("noindex".into());
    n2.indexability = Indexability::Noindex;

    let mut o = out(
        vec![
            home(),
            first,
            second,
            third,
            fourth,
            view_all_page,
            first_list,
            all,
            noindex_next,
            n2,
        ],
        &[
            (0, 1),
            (1, 2),
            (2, 3),
            (3, 4),
            (0, 5),
            (0, 6),
            (0, 7),
            (0, 8),
            (8, 9),
        ],
    );
    run_checks(&mut o);
    let has = |i: usize, id: CheckId| o.pages[i].issues.contains(id);
    assert!(has(2, CheckId::PaginationCanonicalToFirst));
    assert!(!has(3, CheckId::PaginationCanonicalToFirst));
    assert!(!has(5, CheckId::PaginationCanonicalToFirst));
    assert!(has(3, CheckId::PaginationToBroken), "/blog/4 is 404");
    assert!(has(8, CheckId::PaginationToBroken), "/n/2 is noindex");
    for i in [1, 2, 5, 6] {
        assert!(!has(i, CheckId::PaginationToBroken), "{i}");
    }
}
