//! The crawl settings against generated local sites: excluded URLs are never requested, an
//! include list keeps the crawl inside it, the click depth stops link-following, stripped query
//! parameters make one page, and the default settings crawl exactly as before.

use std::time::Duration;

use codoseo_core::Url;
use codoseo_core::crawl::{AddressPolicy, CrawlConfig, CrawlLimits, Politeness, USER_AGENT};
use codoseo_core::crawl_settings::{CrawlSettings, QueryParams};
use codoseo_core::pattern::PathPattern;
use codoseo_crawler::crawl::crawl;
use codoseo_crawler::{CrawlOutput, StopReason};
use codoseo_testkit::{Page, SiteBuilder, TestSite};

fn cfg(start: Url, settings: CrawlSettings) -> CrawlConfig {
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
        // Only the pages and robots.txt and the sitemap: the requests are the pages fetched.
        site_signals: false,
        extra_seeds: Vec::new(),
        settings,
        access: Default::default(),
    }
}

fn pats(list: &[&str]) -> Vec<PathPattern> {
    list.iter().map(|p| PathPattern((*p).to_owned())).collect()
}

fn excluding(list: &[&str]) -> CrawlSettings {
    CrawlSettings {
        exclude: pats(list),
        ..CrawlSettings::default()
    }
}

/// The pages the site was asked for, in order: every request but robots.txt and the sitemap.
fn page_requests(site: &TestSite) -> Vec<String> {
    site.requests()
        .into_iter()
        .map(|r| r.path)
        .filter(|p| p != "/robots.txt" && p != "/sitemap.xml")
        .collect()
}

fn paths(out: &CrawlOutput) -> Vec<String> {
    let mut v: Vec<String> = out
        .pages
        .iter()
        .map(|p| p.url[url::Position::BeforePath..].to_owned())
        .collect();
    v.sort();
    v
}

/// A shop whose home page links its products, its search, its cart and two faceted variants.
async fn shop() -> TestSite {
    SiteBuilder::new()
        .html(
            "/",
            "Home",
            &[
                "/shoes",
                "/search?q=boots",
                "/cart/1",
                "/cart/2",
                "/shoes?color=red",
                "/shoes?utm_source=mail&amp;sort=price",
            ],
        )
        .html("/shoes", "Shoes", &["/shoes/boot", "/cart/3"])
        .html("/shoes/boot", "Boot", &[])
        .html("/search", "Search", &[])
        .html("/cart/1", "Cart 1", &[])
        .html("/cart/2", "Cart 2", &[])
        .html("/cart/3", "Cart 3", &[])
        .sitemap(&["/", "/cart/4", "/sitemap-only"])
        .html("/cart/4", "Cart 4", &[])
        .html("/sitemap-only", "Listed", &[])
        .start()
        .await
}

#[tokio::test]
async fn excluded_urls_are_never_requested_and_dont_count_against_the_cap() {
    let site = shop().await;
    let mut c = cfg(site.url("/"), excluding(&["/search", "/cart/*"]));
    // Exactly the pages the rules leave: if excluded URLs took places, the cap would cut some.
    c.limits.max_pages = 6;
    c.extra_seeds = vec![site.url("/cart/9")];
    let out = crawl(c, |_| {}).await.unwrap();

    let requested = page_requests(&site);
    for r in &requested {
        assert!(
            !r.starts_with("/cart/") && !r.starts_with("/search"),
            "{r} was requested: {requested:?}"
        );
    }
    assert_eq!(
        paths(&out),
        [
            "/",
            "/shoes",
            "/shoes/boot",
            "/shoes?color=red",
            "/shoes?utm_source=mail&sort=price",
            "/sitemap-only",
        ]
    );
    assert_eq!(out.stop, StopReason::Completed, "the cap was never reached");
    // /search?q=boots, /cart/1, /cart/2, /cart/3 (linked), /cart/4 (sitemap), /cart/9 (seed).
    assert_eq!(out.skipped_by_settings, 6);
    // No edge leads to a page that was never fetched.
    let n = out.pages.len() as u32;
    assert!(out.links.edges.iter().all(|e| e.to < n));
}

#[tokio::test]
async fn an_include_list_keeps_the_crawl_inside_it() {
    let site = SiteBuilder::new()
        .html("/", "Home", &["/blog/a", "/shop", "/about"])
        .html("/blog/a", "A", &["/blog/b", "/shop/x", "/"])
        .html("/blog/b", "B", &["/blog/c"])
        .html("/blog/c", "C", &[])
        .html("/shop", "Shop", &[])
        .html("/shop/x", "X", &[])
        .html("/about", "About", &[])
        .sitemap(&["/about", "/blog/d"])
        .html("/blog/d", "D", &[])
        .start()
        .await;
    let settings = CrawlSettings {
        include: pats(&["/blog/*"]),
        ..CrawlSettings::default()
    };
    let out = crawl(cfg(site.url("/"), settings), |_| {}).await.unwrap();
    let requested = page_requests(&site);
    // The start page is always fetched, so discovery can begin; nothing else outside /blog/.
    assert_eq!(requested[0], "/");
    for r in &requested[1..] {
        assert!(r.starts_with("/blog/"), "{r} was requested: {requested:?}");
    }
    assert_eq!(
        paths(&out),
        ["/", "/blog/a", "/blog/b", "/blog/c", "/blog/d"]
    );
    // /shop, /about (linked and listed), /shop/x.
    assert_eq!(out.skipped_by_settings, 3);
}

#[tokio::test]
async fn the_click_depth_stops_link_following_at_n() {
    let site = SiteBuilder::new()
        .html("/", "Home", &["/d1"])
        .html("/d1", "D1", &["/d2"])
        .html("/d2", "D2", &["/d3", "/d1"])
        .html("/d3", "D3", &["/d4"])
        .html("/d4", "D4", &[])
        .sitemap(&["/listed"])
        .html("/listed", "Listed", &["/from-listed"])
        .html("/from-listed", "Never", &[])
        .start()
        .await;
    let settings = CrawlSettings {
        max_depth: Some(2),
        ..CrawlSettings::default()
    };
    let out = crawl(cfg(site.url("/"), settings), |_| {}).await.unwrap();
    assert_eq!(site.path_hits("/d3"), 0);
    assert_eq!(site.path_hits("/d4"), 0);
    // Pages listed only in the sitemap are still fetched; their links never are.
    assert_eq!(site.path_hits("/listed"), 1);
    assert_eq!(site.path_hits("/from-listed"), 0);
    assert_eq!(paths(&out), ["/", "/d1", "/d2", "/listed"]);
    assert!(out.pages.iter().filter_map(|p| p.depth).all(|d| d <= 2));
    // /d3 only: /d1 was already crawled.
    assert_eq!(out.skipped_by_settings, 1);
    assert_eq!(out.stop, StopReason::Completed);
}

#[tokio::test]
async fn a_url_kept_out_by_depth_but_listed_in_the_sitemap_is_fetched_and_not_counted() {
    let site = SiteBuilder::new()
        .html("/", "Home", &["/d1"])
        .html("/d1", "D1", &["/d2"])
        .html("/d2", "D2", &[])
        .sitemap(&["/d2"])
        .start()
        .await;
    let settings = CrawlSettings {
        max_depth: Some(1),
        ..CrawlSettings::default()
    };
    let out = crawl(cfg(site.url("/"), settings), |_| {}).await.unwrap();
    assert_eq!(site.path_hits("/d2"), 1);
    assert_eq!(out.skipped_by_settings, 0);
}

#[tokio::test]
async fn stripped_parameters_make_one_page() {
    let site = shop().await;
    let settings = CrawlSettings {
        exclude: pats(&["/search", "/cart/*"]),
        query_params: QueryParams::Strip(vec!["utm_*".into(), "sort".into(), "color".into()]),
        ..CrawlSettings::default()
    };
    let out = crawl(cfg(site.url("/"), settings), |_| {}).await.unwrap();
    let requested = page_requests(&site);
    assert_eq!(
        requested
            .iter()
            .filter(|r| r.starts_with("/shoes?"))
            .count(),
        0,
        "{requested:?}"
    );
    assert_eq!(site.path_hits("/shoes"), 1);
    assert_eq!(paths(&out), ["/", "/shoes", "/shoes/boot", "/sitemap-only"]);
    // The home page's three links to /shoes are one edge.
    let shoes = out
        .pages
        .iter()
        .position(|p| p.url.path() == "/shoes")
        .unwrap() as u32;
    assert_eq!(
        out.links
            .edges
            .iter()
            .filter(|e| e.from == 0 && e.to == shoes)
            .count(),
        1
    );
    assert_eq!(
        out.pages[0].outlinks_internal, 4,
        "/shoes, /search, two carts"
    );
}

#[tokio::test]
async fn strip_all_drops_every_query() {
    let site = shop().await;
    let settings = CrawlSettings {
        exclude: pats(&["/cart/*"]),
        query_params: QueryParams::StripAll,
        ..CrawlSettings::default()
    };
    let out = crawl(cfg(site.url("/"), settings), |_| {}).await.unwrap();
    assert!(out.pages.iter().all(|p| p.url.query().is_none()));
    assert_eq!(site.path_hits("/search"), 1);
    assert_eq!(site.path_hits("/search?q=boots"), 0);
}

#[tokio::test]
async fn a_redirect_into_an_excluded_path_keeps_only_the_redirect_record() {
    let site = SiteBuilder::new()
        .html("/", "Home", &["/old"])
        .page("/old", Page::redirect(301, "/cart/new"))
        .html("/cart/new", "Cart", &["/cart/deeper"])
        .start()
        .await;
    let out = crawl(cfg(site.url("/"), excluding(&["/cart/*"])), |_| {})
        .await
        .unwrap();
    assert_eq!(paths(&out), ["/", "/old"]);
    assert_eq!(site.path_hits("/cart/deeper"), 0);
}

/// Settings that match nothing change nothing: the same requests in the same order and the same
/// records as a crawl without settings.
#[tokio::test]
async fn the_default_settings_crawl_exactly_as_before() {
    let site = shop().await;
    let run = |settings: CrawlSettings| {
        let mut c = cfg(site.url("/"), settings);
        // One connection, so the request order is deterministic.
        c.politeness.per_site_connections = 1;
        let site = &site;
        async move {
            let before = page_requests(site).len();
            let mut out = crawl(c, |_| {}).await.unwrap();
            for p in &mut out.pages {
                p.response_ms = 0;
            }
            let pages = serde_json::to_string(&out.pages).unwrap();
            let links = serde_json::to_string(&out.links).unwrap();
            let requests = page_requests(site)[before..].to_vec();
            (requests, pages, links, out.skipped_by_settings, out.stop)
        }
    };
    let before = run(CrawlSettings::default()).await;
    let inert = run(CrawlSettings {
        exclude: pats(&["/nothing-matches/*"]),
        max_depth: Some(100),
        query_params: QueryParams::Strip(vec!["never_used".into()]),
        subdomains: false,
        ..CrawlSettings::default()
    })
    .await;
    assert_eq!(before, inert);
    assert_eq!(before.3, 0);
    assert_eq!(before.0.len(), 11, "{:?}", before.0);

    // And a config without settings serialises as before: no new key.
    let c = cfg(
        Url::parse("https://e.com/").unwrap(),
        CrawlSettings::default(),
    );
    let json = serde_json::to_value(&c).unwrap();
    assert!(json.get("settings").is_none());
    let back: CrawlConfig = serde_json::from_value(json).unwrap();
    assert!(back.settings.is_default());
}
