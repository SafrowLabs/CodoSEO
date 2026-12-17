//! End-to-end crawls against generated local sites.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use codoseo_core::Url;
use codoseo_core::crawl::{AddressPolicy, CrawlConfig, CrawlLimits, Politeness, USER_AGENT};
use codoseo_core::output::{LiveFiles, LivePhase, LiveProgress};
use codoseo_core::page::{FetchFailure, Indexability, PageRecord};
use codoseo_crawler::crawl::{CrawlError, Live, crawl, crawl_watched, inspect_page};
use codoseo_crawler::preflight::BLOCKED_MSG;
use codoseo_crawler::{CrawlOutput, StopReason};
use codoseo_testkit::{Page, SiteBuilder, TestSite, html_page};

fn cfg(start: Url) -> CrawlConfig {
    CrawlConfig {
        start_url: start,
        limits: CrawlLimits {
            request_timeout: Duration::from_secs(2),
            max_duration: Duration::from_secs(30),
            ..CrawlLimits::default()
        },
        politeness: Politeness {
            requests_per_sec: 1000.0,
            ..Politeness::default()
        },
        address_policy: AddressPolicy::AllowPrivate,
        user_agent: USER_AGENT.to_owned(),
        site_signals: true,
        extra_seeds: Vec::new(),
        settings: Default::default(),
        access: Default::default(),
    }
}

fn cfg_pages(start: Url, max_pages: u32) -> CrawlConfig {
    let mut c = cfg(start);
    c.limits.max_pages = max_pages;
    c
}

fn cfg_time(start: Url, max_duration: Duration) -> CrawlConfig {
    let mut c = cfg(start);
    c.limits.max_duration = max_duration;
    c
}

fn cfg_timeout(start: Url, request_timeout: Duration) -> CrawlConfig {
    let mut c = cfg(start);
    c.limits.request_timeout = request_timeout;
    c
}

fn refs(v: &[String]) -> Vec<&str> {
    v.iter().map(String::as_str).collect()
}

fn try_page<'a>(out: &'a CrawlOutput, path: &str) -> Option<&'a PageRecord> {
    out.pages.iter().find(|p| p.url.path() == path)
}

fn page<'a>(out: &'a CrawlOutput, path: &str) -> &'a PageRecord {
    try_page(out, path).unwrap_or_else(|| panic!("no record for {path}"))
}

fn depth_of(out: &CrawlOutput, path: &str) -> Option<u16> {
    page(out, path).depth
}

/// Every edge joins two recorded pages and none is a self-link.
fn assert_edges_are_sound(out: &CrawlOutput) {
    let n = out.pages.len() as u32;
    for e in &out.links.edges {
        assert!(e.from < n && e.to < n, "{e:?} out of range");
        assert_ne!(e.from, e.to, "self-edge {e:?}");
        assert!((e.anchor as usize) < out.links.anchors.len());
    }
}

#[tokio::test]
async fn depth_is_clicks_from_home_and_sitemap_only_pages_have_none() {
    let site = SiteBuilder::new()
        .html("/", "Home", &["/a", "/b"])
        .html("/a", "A", &["/c"])
        .html("/b", "B", &["/a"])
        .html("/c", "C", &["/d"])
        .html("/d", "D", &[])
        .html("/e", "E", &[])
        .sitemap(&["/", "/e"])
        .start()
        .await;
    let out = crawl(cfg(site.url("/")), |_| {}).await.unwrap();
    assert_eq!(out.stop, StopReason::Completed);
    assert_eq!(out.pages.len(), 6);
    assert_eq!(depth_of(&out, "/"), Some(0));
    assert_eq!(depth_of(&out, "/a"), Some(1));
    assert_eq!(depth_of(&out, "/d"), Some(3));
    assert_eq!(depth_of(&out, "/e"), None);
    assert!(page(&out, "/e").in_sitemap && page(&out, "/").in_sitemap);
    assert!(!page(&out, "/a").in_sitemap);
    assert_edges_are_sound(&out);
}

#[tokio::test]
async fn the_level_barrier_keeps_depth_exact_with_parallel_fetches() {
    // /target is two clicks away through the slow page and three through the fast ones.
    // Without the barrier, /mid is fetched before /slow answers and claims /target at 3.
    let mut slow_page = Page::html(&html_page("Slow", &["/target"]));
    slow_page.delay = Some(Duration::from_millis(400));
    let site = SiteBuilder::new()
        .html("/", "Home", &["/slow", "/fast"])
        .page("/slow", slow_page)
        .html("/fast", "Fast", &["/mid"])
        .html("/mid", "Mid", &["/target"])
        .html("/target", "Target", &[])
        .start()
        .await;
    let out = crawl(cfg(site.url("/")), |_| {}).await.unwrap();
    assert_eq!(depth_of(&out, "/target"), Some(2));
    assert_eq!(depth_of(&out, "/mid"), Some(2));
}

#[tokio::test]
async fn link_graph_uses_page_indices_and_nofollow_targets_are_fetched() {
    let site = SiteBuilder::new()
        .page(
            "/",
            Page::html(r#"<a href="/x">X</a><a rel="nofollow" href="/nf">NF</a>"#),
        )
        .html("/x", "X", &["/"])
        .html("/nf", "NF", &["/deeper"])
        .html("/deeper", "Deeper", &[])
        .start()
        .await;
    let out = crawl(cfg(site.url("/")), |_| {}).await.unwrap();
    // The page behind a nofollow link is fetched, and so are the pages it links to.
    assert_eq!(page(&out, "/nf").status, 200);
    assert_eq!(site.path_hits("/nf"), 1);
    assert_eq!(depth_of(&out, "/deeper"), Some(2));
    assert_eq!(page(&out, "/").outlinks_nofollow, 1);
    let from_home = |to: &str| {
        out.links
            .edges
            .iter()
            .find(|e| {
                out.pages[e.from as usize].url.path() == "/"
                    && out.pages[e.to as usize].url.path() == to
            })
            .unwrap()
    };
    let e = from_home("/x");
    assert_eq!(out.links.anchor(e), "X");
    assert!(!e.nofollow);
    let e = from_home("/nf");
    assert_eq!(out.links.anchor(e), "NF");
    assert!(e.nofollow, "the edge keeps the flag");
    // /x links back home.
    assert!(out.links.edges.iter().any(|e| {
        out.pages[e.from as usize].url.path() == "/x" && out.pages[e.to as usize].url.path() == "/"
    }));
    assert_edges_are_sound(&out);
}

#[tokio::test]
async fn robots_disallowed_paths_become_records_and_are_never_requested() {
    let site = SiteBuilder::new()
        .robots(200, "User-agent: *\nDisallow: /private")
        .html("/", "Home", &["/private/x", "/a"])
        .html("/a", "A", &[])
        .start()
        .await;
    let out = crawl(cfg(site.url("/")), |_| {}).await.unwrap();
    let p = page(&out, "/private/x");
    assert_eq!(
        (p.status, p.indexability),
        (0, Indexability::BlockedByRobots)
    );
    assert_eq!(p.depth, Some(1));
    assert_eq!(site.path_hits("/private/x"), 0);
    assert!(try_page(&out, "/a").is_some());
    assert_eq!(out.stop, StopReason::Completed);
}

#[tokio::test]
async fn a_watched_crawl_reports_each_stage_with_what_the_site_files_gave() {
    let site = SiteBuilder::new()
        .robots(200, "User-agent: *\nAllow: /")
        .sitemap(&["/", "/a"])
        .html("/", "Home", &["/a"])
        .html("/a", "A", &[])
        .start()
        .await;
    let seen: Mutex<Vec<(LivePhase, LiveFiles, bool)>> = Mutex::new(Vec::new());
    crawl_watched(cfg(site.url("/")), |live: &Live<'_>| {
        seen.lock()
            .unwrap()
            .push((live.phase, live.files, live.robots.is_some()));
    })
    .await
    .unwrap();
    let seen = seen.into_inner().unwrap();
    let mut phases: Vec<LivePhase> = seen.iter().map(|s| s.0).collect();
    phases.dedup();
    assert_eq!(
        phases,
        [
            LivePhase::Robots,
            LivePhase::Sitemap,
            LivePhase::LlmsTxt,
            LivePhase::Pages
        ]
    );
    // Nothing is known before robots.txt; each stage starts with what the earlier ones gave.
    assert_eq!(seen[0].1, LiveFiles::default());
    let at = |phase| seen.iter().find(|s| s.0 == phase).unwrap();
    assert_eq!(at(LivePhase::Sitemap).1.robots, Some(200));
    assert_eq!(at(LivePhase::LlmsTxt).1.sitemap_urls, Some(2));
    let last = seen.last().unwrap();
    assert_eq!(last.1.robots, Some(200));
    assert_eq!(last.1.llms_txt, Some(404));
    // The pages come with the file their AI verdicts are read from.
    assert!(last.2);
}

#[tokio::test]
async fn a_watched_crawl_shows_its_newest_pages_as_they_are_recorded() {
    let site = SiteBuilder::new()
        .robots(200, "User-agent: *\nDisallow: /private")
        .html("/", "Home", &["/a", "/missing", "/private/x"])
        .html("/a", "A", &[])
        .start()
        .await;
    let seen: Mutex<Vec<LiveProgress>> = Mutex::new(Vec::new());
    let out = crawl_watched(cfg(site.url("/")), |live: &Live<'_>| {
        assert_eq!(live.progress.pages_done as usize, live.pages.len());
        if live.phase == LivePhase::Pages {
            seen.lock()
                .unwrap()
                .push(LiveProgress::new(live.progress, live.pages));
        }
    })
    .await
    .unwrap();
    let seen = seen.into_inner().unwrap();
    // Called after every recorded page, the start page first.
    assert_eq!(seen.len(), out.pages.len());
    assert_eq!(seen[0].recent.len(), 1);
    assert_eq!(seen[0].recent[0].n, 1);
    assert_eq!(seen[0].recent[0].url, site.url("/").to_string());

    // The last call has every page, newest first, numbered in crawl order; the 404 is an
    // error, the page robots.txt keeps us out of is not.
    let last = seen.last().unwrap();
    assert_eq!(last.progress.pages_done, 4);
    let order: Vec<u32> = last.recent.iter().map(|r| r.n).collect();
    assert_eq!(order, [4, 3, 2, 1]);
    let urls: Vec<&str> = last.recent.iter().map(|r| r.url.as_str()).collect();
    let in_crawl_order: Vec<String> = out.pages.iter().rev().map(|p| p.url.to_string()).collect();
    assert_eq!(urls, refs(&in_crawl_order));
    let missing = last
        .recent
        .iter()
        .find(|r| r.url.ends_with("/missing"))
        .unwrap();
    assert_eq!(missing.status, 404);
    let private = last
        .recent
        .iter()
        .find(|r| r.url.ends_with("/private/x"))
        .unwrap();
    assert!(private.robots && private.status == 0);
    assert_eq!(last.errors, 1);
}

#[tokio::test]
async fn a_redirecting_start_url_settles_the_origin() {
    let site = SiteBuilder::new()
        .page("/start", Page::redirect(301, "/home"))
        .html("/home", "Home", &["/start", "/a"])
        .html("/a", "A", &[])
        .start()
        .await;
    let out = crawl(cfg(site.url("/start")), |_| {}).await.unwrap();
    let start = page(&out, "/start");
    assert_eq!(start.indexability, Indexability::Redirected);
    assert_eq!(start.redirect_target, Some(site.url("/home")));
    assert_eq!(depth_of(&out, "/home"), Some(0));
    assert_eq!(depth_of(&out, "/a"), Some(1));
    assert_eq!(out.origin, site.url("/"));
    // /start was not fetched a second time, and the link back to it is internal.
    assert_eq!(site.path_hits("/start"), 1);
    assert!(out.links.edges.iter().any(|e| {
        out.pages[e.from as usize].url.path() == "/home"
            && out.pages[e.to as usize].url.path() == "/start"
    }));
    assert_eq!(out.stop, StopReason::Completed);
}

/// Pages of the navigation site: every page links to the three nav pages, and each
/// content page links to the next one.
fn nav_spec() -> Vec<(String, Vec<(String, String)>)> {
    let nav = [("/n1", "N1"), ("/n2", "N2"), ("/n3", "N3")];
    let content: Vec<String> = std::iter::once("/".to_owned())
        .chain((1..17).map(|i| format!("/p{i}")))
        .collect();
    let mut pages = Vec::new();
    for (i, path) in content.iter().enumerate() {
        let mut links: Vec<(String, String)> = nav
            .iter()
            .map(|(h, a)| ((*h).to_owned(), (*a).to_owned()))
            .collect();
        if let Some(next) = content.get(i + 1) {
            links.push((next.clone(), "Next".to_owned()));
        }
        pages.push((path.clone(), links));
    }
    for (path, _) in nav {
        let links = nav
            .iter()
            .map(|(h, a)| ((*h).to_owned(), (*a).to_owned()))
            .collect();
        pages.push((path.to_owned(), links));
    }
    pages
}

async fn nav_site(spec: &[(String, Vec<(String, String)>)]) -> TestSite {
    let mut b = SiteBuilder::new();
    for (path, links) in spec {
        let anchors: String = links
            .iter()
            .map(|(h, a)| format!(r#"<a href="{h}">{a}</a>"#))
            .collect();
        b = b.page(path, Page::html(&format!("<title>{path}</title>{anchors}")));
    }
    b.start().await
}

fn distinct_anchor_texts_in(spec: &[(String, Vec<(String, String)>)]) -> usize {
    spec.iter()
        .flat_map(|(_, links)| links.iter().map(|(_, a)| a.as_str()))
        .collect::<HashSet<_>>()
        .len()
}

#[tokio::test]
async fn repeated_navigation_anchors_are_interned() {
    let spec = nav_spec();
    assert_eq!(spec.len(), 20);
    assert_eq!(distinct_anchor_texts_in(&spec), 4); // N1, N2, N3, Next
    let site = nav_site(&spec).await;
    let out = crawl(cfg(site.url("/")), |_| {}).await.unwrap();
    assert_eq!(out.pages.len(), 20);
    assert_eq!(out.links.anchors.len(), distinct_anchor_texts_in(&spec));
    // 17 content pages × 3 nav links + 16 "Next" links + 3 nav pages × 2 (self-links dropped).
    assert_eq!(out.links.edges.len(), 17 * 3 + 16 + 3 * 2);
    assert_edges_are_sound(&out);
}

#[tokio::test]
async fn an_endless_calendar_stops_at_the_page_limit() {
    let site = SiteBuilder::new()
        .html("/", "Home", &["/list?page=1"])
        .endless(20)
        .start()
        .await;
    let out = crawl(cfg_pages(site.url("/"), 100), |_| {}).await.unwrap();
    assert_eq!(out.stop, StopReason::PageLimit);
    assert_eq!(out.pages.len(), 100);
    assert!(out.pages.iter().all(|p| p.status == 200));
    assert_edges_are_sound(&out);
}

#[tokio::test]
async fn pages_past_the_page_limit_are_counted_with_a_few_kept() {
    // Home links ten pages; the cap fetches home and four of them, and keeps the other six out.
    let links: Vec<String> = (0..10).map(|i| format!("/p{i}")).collect();
    let refs: Vec<&str> = links.iter().map(String::as_str).collect();
    let mut b = SiteBuilder::new().html("/", "Home", &refs);
    for l in &links {
        b = b.html(l, "Page", &[]);
    }
    let site = b.start().await;
    let out = crawl(cfg_pages(site.url("/"), 5), |_| {}).await.unwrap();
    assert_eq!(out.stop, StopReason::PageLimit);
    assert_eq!(out.pages.len(), 5);
    assert_eq!(out.past_cap.urls, 6);
    assert_eq!(out.past_cap.linked.len(), 3, "a few kept, no more");
    assert!(out.past_cap.in_sitemap.is_empty(), "no sitemap");
    let fetched: HashSet<&str> = out.pages.iter().map(|p| p.url.as_str()).collect();
    assert!(
        out.past_cap
            .linked
            .iter()
            .all(|u| !fetched.contains(u.as_str())),
        "{:?}",
        out.past_cap.linked
    );

    let all = crawl(cfg_pages(site.url("/"), 50), |_| {}).await.unwrap();
    assert!(all.past_cap.is_empty(), "under the cap, nothing is past it");
}

#[tokio::test]
async fn redirect_stubs_do_not_spend_the_page_budget() {
    // 31 pages: home links /p0../p29 without a trailing slash, and each answers 301 to
    // its trailing-slash URL. max_pages bounds fetches, so every redirect keeps the
    // record of its target, admitted past the cap.
    let links: Vec<String> = (0..30).map(|i| format!("/p{i}")).collect();
    let mut b = SiteBuilder::new().html("/", "Home", &refs(&links));
    for i in 0..30 {
        let next = format!("/p{}", (i + 1) % 30);
        b = b
            .page(&format!("/p{i}"), Page::redirect(301, &format!("/p{i}/")))
            .html(&format!("/p{i}/"), &format!("P{i}"), &[&next]);
    }
    let site = b.start().await;
    let out = crawl(cfg_pages(site.url("/"), 20), |_| {}).await.unwrap();

    // The home page's Markdown request (Accept: text/markdown) is not a page fetch.
    let fetches = site.path_hits("/") - 1 + links.iter().map(|l| site.path_hits(l)).sum::<usize>();
    assert_eq!(fetches, 20);
    assert_eq!(out.stop, StopReason::PageLimit);
    let redirects: Vec<&PageRecord> = out.pages.iter().filter(|p| p.status == 301).collect();
    assert_eq!(redirects.len(), 19);
    for r in &redirects {
        let target = r.redirect_target.as_ref().unwrap();
        let t = try_page(&out, target.path())
            .unwrap_or_else(|| panic!("no record for redirect target {target}"));
        assert_eq!((t.status, t.depth), (200, Some(1)));
    }
    assert_eq!(out.pages.len(), 1 + 19 * 2);
    assert!(out.pages.len() <= 2 * 20);
    assert_edges_are_sound(&out);
}

#[tokio::test]
async fn a_redirect_into_a_robots_disallowed_path_keeps_only_the_redirect_record() {
    let site = SiteBuilder::new()
        .robots(200, "User-agent: *\nDisallow: /private")
        .html("/", "Home", &["/go"])
        .page("/go", Page::redirect(301, "/private/x"))
        .html("/private/x", "Private", &["/private/child", "/leak"])
        .html("/private/child", "Child", &[])
        .html("/leak", "Leak", &[])
        .start()
        .await;
    let out = crawl(cfg(site.url("/")), |_| {}).await.unwrap();
    let go = page(&out, "/go");
    assert_eq!(go.redirect_target, Some(site.url("/private/x")));
    assert!(
        try_page(&out, "/private/x").is_none(),
        "a disallowed redirect target is not recorded as a fetched page"
    );
    assert_eq!(site.path_hits("/leak"), 0, "its links are not followed");
    assert!(try_page(&out, "/leak").is_none());
    assert_eq!(out.stop, StopReason::Completed);
}

#[tokio::test]
async fn a_broken_page_behind_a_nofollow_link_is_found() {
    let site = SiteBuilder::new()
        .page(
            "/",
            Page::html(r#"<a rel="nofollow ugc noopener" href="/gone">Gone</a>"#),
        )
        .start()
        .await;
    let out = crawl(cfg(site.url("/")), |_| {}).await.unwrap();
    assert_eq!(page(&out, "/gone").status, 404);
    assert!(out.links.edges.iter().any(|e| {
        out.pages[e.from as usize].url.path() == "/"
            && out.pages[e.to as usize].url.path() == "/gone"
            && e.nofollow
    }));
}

#[tokio::test]
async fn repeated_links_from_one_page_make_one_edge() {
    let site = SiteBuilder::new()
        .page(
            "/",
            Page::html(concat!(
                r#"<a href="/x">First</a><a href="/x">Second</a><a href="/x#top">Third</a>"#,
                r#"<a rel="nofollow" href="/y">Y1</a><a href="/y">Y2</a>"#,
            )),
        )
        .page(
            "/x",
            Page::html(r#"<a rel="nofollow" href="/">H1</a><a rel="nofollow" href="/?">H2</a>"#),
        )
        .html("/y", "Y", &[])
        .start()
        .await;
    let out = crawl(cfg(site.url("/")), |_| {}).await.unwrap();
    let edges = |from: &str, to: &str| -> Vec<_> {
        out.links
            .edges
            .iter()
            .filter(|e| {
                out.pages[e.from as usize].url.path() == from
                    && out.pages[e.to as usize].url.path() == to
            })
            .collect()
    };
    let from_home = |to: &str| edges("/", to);
    let x = from_home("/x");
    assert_eq!(x.len(), 1, "one edge per (from, to)");
    assert_eq!(out.links.anchor(x[0]), "First", "the first anchor is kept");
    assert!(!x[0].nofollow);
    let y = from_home("/y");
    assert_eq!(y.len(), 1);
    assert!(
        !y[0].nofollow,
        "nofollow only when every occurrence is nofollow"
    );
    let home = edges("/x", "/");
    assert_eq!(home.len(), 1);
    assert!(home[0].nofollow, "every link to it was nofollow");
    assert_edges_are_sound(&out);
}

#[tokio::test]
async fn the_time_limit_stops_the_crawl_and_keeps_pages() {
    // 50 pages of 300 ms over 2 connections would take about 7.5 s. Fetches cut short by
    // the deadline must not be recorded as timeouts; the race with the deadline is close,
    // so the scenario runs several times.
    let links: Vec<String> = (0..50).map(|i| format!("/s/{i}")).collect();
    let site = SiteBuilder::new()
        .html("/", "Home", &refs(&links))
        .every_path(Page::slow(Duration::from_millis(300)))
        .start()
        .await;
    for run in 0..8 {
        let started = std::time::Instant::now();
        let out = crawl(cfg_time(site.url("/"), Duration::from_millis(500)), |_| {})
            .await
            .unwrap();
        assert_eq!(out.stop, StopReason::TimeLimit);
        assert!(!out.pages.is_empty());
        assert!(started.elapsed() < Duration::from_secs(2));
        let cut: Vec<&str> = out
            .pages
            .iter()
            .filter(|p| p.error == Some(FetchFailure::Timeout))
            .map(|p| p.url.path())
            .collect();
        assert!(cut.is_empty(), "run {run}: recorded as timeouts: {cut:?}");
    }
}

#[tokio::test]
async fn the_deadline_also_bounds_preflight() {
    let site = SiteBuilder::new()
        .every_path(Page::slow(Duration::from_secs(3)))
        .start()
        .await;
    let started = std::time::Instant::now();
    let out = crawl(cfg_time(site.url("/"), Duration::from_millis(300)), |_| {})
        .await
        .unwrap();
    assert_eq!(out.stop, StopReason::TimeLimit);
    assert!(out.pages.is_empty());
    assert_eq!(out.origin, site.url("/"));
    assert!(started.elapsed() < Duration::from_secs(2));
}

#[tokio::test]
async fn consecutive_timeouts_make_the_site_unreachable() {
    let links: Vec<String> = (0..30).map(|i| format!("/slow/{i}")).collect();
    let site = SiteBuilder::new()
        .html("/", "Home", &refs(&links))
        .every_path(Page::slow(Duration::from_secs(2)))
        .start()
        .await;
    let out = crawl(
        cfg_timeout(site.url("/"), Duration::from_millis(200)),
        |_| {},
    )
    .await
    .unwrap();
    assert!(
        matches!(out.stop, StopReason::Unreachable(_)),
        "{:?}",
        out.stop
    );
    assert_eq!(page(&out, "/").status, 200);
    assert_eq!(out.pages.len(), 21); // home + 20 timeouts, the rest never recorded
}

#[tokio::test]
async fn ten_blocked_responses_stop_the_crawl() {
    let links: Vec<String> = (0..30).map(|i| format!("/p/{i}")).collect();
    let site_429 = SiteBuilder::new()
        .html("/", "Home", &refs(&links))
        .every_path(Page::status(429, ""))
        .start()
        .await;
    let out = crawl(cfg(site_429.url("/")), |_| {}).await.unwrap();
    assert_eq!(out.stop, StopReason::Blocked(BLOCKED_MSG.into()));
    assert!(site_429.hits() <= 30, "{} hits", site_429.hits());
}

#[tokio::test]
async fn a_lower_blocked_limit_stops_the_crawl_sooner() {
    let links: Vec<String> = (0..30).map(|i| format!("/p/{i}")).collect();
    let site = SiteBuilder::new()
        .robots(200, "User-agent: *\nAllow: /\n")
        .html("/", "Home", &refs(&links))
        .every_path(Page::status(429, ""))
        .start()
        .await;
    let mut c = cfg(site.url("/"));
    c.politeness.max_blocked_responses = 4;
    c.politeness.per_site_connections = 1;
    let out = crawl(c, |_| {}).await.unwrap();
    assert_eq!(out.stop, StopReason::Blocked(BLOCKED_MSG.into()));
    let refused = out.pages.iter().filter(|p| p.status == 429).count();
    assert!(refused <= 5, "{refused} refused pages recorded");
}

#[tokio::test]
async fn a_single_403_stops_the_crawl_and_nothing_more_is_sent() {
    let links: Vec<String> = (0..30).map(|i| format!("/p/{i}")).collect();
    let site = SiteBuilder::new()
        .robots(200, "User-agent: *\nAllow: /\n")
        .html("/", "Home", &refs(&links))
        .every_path(Page::status(403, ""))
        .start()
        .await;
    let mut c = cfg(site.url("/"));
    c.politeness.per_site_connections = 1;
    let out = crawl(c, |_| {}).await.unwrap();
    let StopReason::Blocked(why) = &out.stop else {
        panic!("{:?}", out.stop)
    };
    assert!(why.starts_with("HTTP 403 at "), "{why}");
    // The first 403 (a file read before the pages) ends it: no page past the home page is asked
    // for, and nothing is sent after the refusal.
    let logged = site.logged();
    assert!(
        logged.iter().all(|r| !r.path.starts_with("/p/")),
        "{logged:?}"
    );
    let refused = url::Url::parse(why.trim_start_matches("HTTP 403 at ")).unwrap();
    assert_eq!(
        logged.last().map(|r| r.path.as_str()),
        Some(refused.path()),
        "{logged:?}"
    );
}

#[tokio::test]
async fn a_crawl_delay_longer_than_we_keep_to_stops_before_any_page() {
    let site = SiteBuilder::new()
        .robots(200, "User-agent: *\nCrawl-delay: 120\nAllow: /\n")
        .html("/", "Home", &["/a"])
        .html("/a", "A", &[])
        .start()
        .await;
    let out = crawl(cfg(site.url("/")), |_| {}).await.unwrap();
    let StopReason::Blocked(why) = &out.stop else {
        panic!("{:?}", out.stop)
    };
    assert!(why.contains("Crawl-delay of 120 s"), "{why}");
    assert!(
        site.logged().iter().all(|r| r.path != "/a"),
        "{:?}",
        site.requests()
    );
}

#[tokio::test]
async fn a_503_with_retry_after_is_retried_once() {
    let site = SiteBuilder::new()
        .html("/", "Home", &["/busy"])
        .page(
            "/busy",
            Page::sequence(vec![
                Page::status(503, "").header("retry-after", "1"),
                Page::html("<title>Busy</title>"),
            ]),
        )
        .start()
        .await;
    let out = crawl(cfg(site.url("/")), |_| {}).await.unwrap();
    assert_eq!(page(&out, "/busy").status, 200);
    assert_eq!(site.path_hits("/busy"), 2);
    assert_eq!(out.pages.len(), 2);
    assert_eq!(out.stop, StopReason::Completed);
}

#[tokio::test]
async fn progress_fires_once_per_page_with_increasing_counts() {
    let site = SiteBuilder::new()
        .html("/", "Home", &["/a", "/b"])
        .html("/a", "A", &["/c"])
        .html("/b", "B", &[])
        .html("/c", "C", &[])
        .start()
        .await;
    let seen = Arc::new(Mutex::new(vec![]));
    let s2 = seen.clone();
    let out = crawl(cfg(site.url("/")), move |p| {
        s2.lock().unwrap().push(p.pages_done)
    })
    .await
    .unwrap();
    let seen = seen.lock().unwrap();
    assert!(seen.windows(2).all(|w| w[1] > w[0]), "{seen:?}");
    assert_eq!(seen.last().copied(), Some(out.pages.len() as u32));
}

#[tokio::test]
async fn inspect_page_follows_the_chain() {
    let site = SiteBuilder::new()
        .page("/start", Page::redirect(301, "/home"))
        .html("/home", "Home", &["/a"])
        .start()
        .await;
    let rec = inspect_page(&cfg(site.url("/start"))).await.unwrap();
    assert_eq!(rec.redirect_chain.len(), 1);
    assert_eq!(rec.status, 200);
    assert_eq!(rec.url, site.url("/home"));
    assert_eq!(rec.redirect_target, Some(site.url("/home")));
    assert_eq!(rec.fields.title.as_deref(), Some("Home"));
    assert_eq!(rec.outlinks_internal, 1);
    assert_eq!(site.path_hits("/robots.txt"), 0);
}

#[tokio::test]
async fn invalid_start_urls_are_errors() {
    let bad = cfg(Url::parse("ftp://127.0.0.1/").unwrap());
    assert!(matches!(
        crawl(bad.clone(), |_| {}).await,
        Err(CrawlError::InvalidStart(_))
    ));
    assert!(matches!(
        inspect_page(&bad).await,
        Err(CrawlError::InvalidStart(_))
    ));
}

#[test]
fn the_crawl_future_is_send() {
    fn assert_send<T: Send>(_: T) {}
    let c = cfg(Url::parse("http://127.0.0.1:1/").unwrap());
    assert_send(crawl(c, |_| {}));
}

#[tokio::test]
async fn captures_declared_ai_signals_from_the_start_page_and_tdmrep() {
    let site = SiteBuilder::new()
        .page(
            "/",
            Page::html(&html_page("Home", &[]))
                .header("Content-Signal", "ai-train=no")
                .header("TDM-Reservation", "1")
                .header("X-Other", "ignored"),
        )
        .page(
            "/.well-known/tdmrep.json",
            Page::html(r#"[{"location":"/","tdm-reservation":1}]"#),
        )
        .start()
        .await;
    let out = crawl(cfg(site.url("/")), |_| {}).await.unwrap();

    assert_eq!(
        out.signals.home_headers,
        [
            ("content-signal".to_owned(), "ai-train=no".to_owned()),
            ("tdm-reservation".to_owned(), "1".to_owned()),
        ]
    );
    let tdm = out.signals.tdmrep.expect("tdmrep.json was fetched");
    assert_eq!(tdm.status, 200);
    assert!(tdm.body.contains("tdm-reservation"));
    assert_eq!(site.path_hits("/.well-known/tdmrep.json"), 1);
    assert_eq!(out.pages.len(), 1, "the well-known file is not a page");
}

#[tokio::test]
async fn tdmrep_is_not_fetched_when_robots_disallows_it() {
    let site = SiteBuilder::new()
        .robots(200, "User-agent: *\nDisallow: /.well-known/\n")
        .html("/", "Home", &[])
        .start()
        .await;
    let out = crawl(cfg(site.url("/")), |_| {}).await.unwrap();
    assert_eq!(out.signals.tdmrep, None);
    assert_eq!(site.path_hits("/.well-known/tdmrep.json"), 0);
}

#[tokio::test]
async fn tdmrep_is_not_fetched_when_site_signals_are_off() {
    // A no-signup audit keeps no AI access report, so it makes no request for one.
    let site = SiteBuilder::new()
        .html("/", "Home", &[])
        .page("/.well-known/tdmrep.json", Page::html("[]"))
        .start()
        .await;
    let c = CrawlConfig {
        site_signals: false,
        ..cfg(site.url("/"))
    };
    let out = crawl(c, |_| {}).await.unwrap();
    assert_eq!(out.signals.tdmrep, None);
    assert_eq!(site.path_hits("/.well-known/tdmrep.json"), 0);
    assert_eq!(out.pages.len(), 1);
}

#[tokio::test]
async fn a_missing_tdmrep_is_recorded_with_its_status() {
    let site = SiteBuilder::new().html("/", "Home", &[]).start().await;
    let out = crawl(cfg(site.url("/")), |_| {}).await.unwrap();
    let tdm = out.signals.tdmrep.expect("the request was answered");
    assert_eq!((tdm.status, tdm.body.as_str()), (404, ""));
}

#[tokio::test]
async fn extra_seeds_are_fetched_within_the_page_cap_even_unlinked() {
    let site = SiteBuilder::new()
        .html("/", "Home", &["/a", "/b", "/c", "/linked"])
        .html("/a", "A", &[])
        .html("/b", "B", &[])
        .html("/c", "C", &[])
        .html("/linked", "Linked", &[])
        .page("/must", Page::status(500, "down"))
        .start()
        .await;
    let mut c = cfg_pages(site.url("/"), 4);
    c.extra_seeds = vec![
        site.url("/must"),
        site.url("/linked"),
        // Another site's page is never fetched.
        Url::parse("https://elsewhere.example/x").unwrap(),
    ];
    let out = crawl(c, |_| {}).await.unwrap();
    let paths: Vec<&str> = out.pages.iter().map(|p| p.url.path()).collect();
    // The home page, the two reserved pages and one more link fit the cap of 4.
    assert_eq!(out.pages.len(), 4, "{paths:?}");
    assert_eq!(page(&out, "/must").status, 500);
    assert_eq!(depth_of(&out, "/must"), None, "no link leads there");
    assert_eq!(depth_of(&out, "/linked"), Some(1), "a link found it first");
    assert_eq!(out.stop, StopReason::PageLimit);
}

/// With no signing key installed (this test binary never installs one) nothing is signed: the
/// requests are exactly what they were before Web Bot Auth.
#[tokio::test]
async fn without_a_signing_key_no_request_is_signed() {
    assert!(codoseo_crawler::botauth::installed().is_none());
    assert!(
        codoseo_crawler::fetch::FetcherConfig::new(AddressPolicy::AllowPrivate)
            .bot_auth
            .is_none()
    );
    let site = SiteBuilder::new()
        .robots(200, "User-agent: *\nAllow: /\n")
        .sitemap(&["/", "/a"])
        .html("/", "Home", &["/a"])
        .html("/a", "A", &[])
        .start()
        .await;
    crawl(cfg(site.url("/")), |_| {}).await.unwrap();
    let logged = site.logged();
    assert!(logged.len() >= 4);
    for r in &logged {
        for h in ["signature", "signature-input", "signature-agent"] {
            assert!(r.header(h).is_none(), "{} carried {h}", r.path);
        }
        assert_eq!(r.header("user-agent"), Some(USER_AGENT));
    }
}

#[tokio::test]
async fn another_sites_refusal_behind_a_redirect_does_not_stop_the_crawl() {
    let other = SiteBuilder::new()
        .every_path(Page::status(403, "no"))
        .start()
        .await;
    let away = other.url("/x");
    let site = SiteBuilder::new()
        .robots(200, "User-agent: *\nAllow: /\n")
        .html("/", "Home", &["/out", "/a", "/b"])
        .page("/out", Page::redirect(301, away.as_str()))
        .html("/a", "A", &[])
        .html("/b", "B", &[])
        .start()
        .await;
    let mut c = cfg(site.url("/"));
    c.politeness.per_site_connections = 1;
    let out = crawl(c, |_| {}).await.unwrap();
    assert_eq!(out.stop, StopReason::Completed);
    assert!(site.path_hits("/a") == 1 && site.path_hits("/b") == 1);
}

#[tokio::test]
async fn an_ordinary_page_with_a_captcha_form_is_not_a_challenge() {
    let site = SiteBuilder::new()
        .robots(200, "User-agent: *\nAllow: /\n")
        .html("/", "Home", &["/contact", "/a"])
        .page(
            "/contact",
            Page::html(r#"<html><head><title>Contact</title></head><body><form><div class="g-recaptcha"></div></form></body></html>"#),
        )
        .html("/a", "A", &[])
        .start()
        .await;
    let mut c = cfg(site.url("/"));
    c.politeness.per_site_connections = 1;
    let out = crawl(c, |_| {}).await.unwrap();
    assert_eq!(out.stop, StopReason::Completed);
    assert_eq!(site.path_hits("/a"), 1);
}
