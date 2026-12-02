//! The crawl's URL length limit (`codoseo_core::url::MAX_URL_LEN`, 2,048 bytes) against hostile
//! and broken sites: a redirect chain that grows its address on every hop ends, recorded, at the
//! limit; a link trap that keeps lengthening its links stops queueing them; an over-long sitemap
//! entry is left out; every one of them is counted and never requested. Normal addresses, up to
//! the limit itself, are crawled exactly as before. Also measures the most a page record can
//! hold under the caps, against the worker's per-page memory estimate.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::http::{StatusCode, Uri, header};
use axum::response::IntoResponse;
use codoseo_core::crawl::{AddressPolicy, CrawlConfig, CrawlLimits, Politeness, USER_AGENT};
use codoseo_core::page::FetchFailure;
use codoseo_core::url::MAX_URL_LEN;
use codoseo_crawler::crawl::crawl;
use codoseo_crawler::{CrawlOutput, StopReason};
use codoseo_testkit::{SiteBuilder, TestServer, html_page};
use url::Url;

fn cfg(start: Url) -> CrawlConfig {
    CrawlConfig {
        start_url: start,
        limits: CrawlLimits {
            request_timeout: Duration::from_secs(5),
            max_duration: Duration::from_secs(60),
            max_pages: 200,
            ..CrawlLimits::default()
        },
        politeness: Politeness {
            requests_per_sec: 1000.0,
            ..Politeness::default()
        },
        address_policy: AddressPolicy::AllowPrivate,
        user_agent: USER_AGENT.to_owned(),
        site_signals: false,
        extra_seeds: Vec::new(),
        settings: Default::default(),
        access: Default::default(),
    }
}

/// A server whose pages are made by `page` from the request path; it logs every path.
async fn server(
    page: fn(&str) -> axum::response::Response,
) -> (TestServer, Arc<Mutex<Vec<String>>>) {
    let log = Arc::new(Mutex::new(Vec::new()));
    let seen = log.clone();
    let router = axum::Router::new().fallback(axum::routing::any(move |uri: Uri| {
        let seen = seen.clone();
        async move {
            let path = uri.path().to_owned();
            seen.lock().unwrap().push(path.clone());
            page(&path)
        }
    }));
    (TestServer::start(router).await, log)
}

fn html(body: String) -> axum::response::Response {
    ([(header::CONTENT_TYPE, "text/html; charset=utf-8")], body).into_response()
}

/// Every page's address, and every redirect hop's, is within the limit.
fn assert_all_within(out: &CrawlOutput) {
    for p in &out.pages {
        assert!(
            p.url.as_str().len() <= MAX_URL_LEN,
            "{}",
            p.url.as_str().len()
        );
        for (_, hop) in &p.redirect_chain {
            assert!(hop.as_str().len() <= MAX_URL_LEN);
        }
        if let Some(t) = &p.redirect_target {
            assert!(t.as_str().len() <= MAX_URL_LEN);
        }
    }
}

#[tokio::test]
async fn an_ever_growing_redirect_chain_ends_at_the_limit_and_says_so() {
    // `/r...` redirects to its own address plus 500 more letters, for ever.
    let (srv, log) = server(|path| match path {
        "/" => html(html_page("Home", &["/r"])),
        p if p.starts_with("/r") => (
            StatusCode::FOUND,
            [(header::LOCATION, format!("{p}{}", "b".repeat(500)))],
        )
            .into_response(),
        _ => StatusCode::NOT_FOUND.into_response(),
    })
    .await;
    let out = crawl(cfg(srv.url("/")), |_| {}).await.unwrap();
    assert_eq!(out.stop, StopReason::Completed);
    let r = out
        .pages
        .iter()
        .find(|p| p.url.path() == "/r")
        .expect("the redirecting link is recorded");
    assert_eq!(r.error, Some(FetchFailure::InvalidRedirect));
    assert_eq!(r.status, 302);
    // /r, then +500 bytes a hop until the next would be over the limit.
    assert!(r.redirect_chain.len() >= 3, "{}", r.redirect_chain.len());
    assert_all_within(&out);
    assert!(
        log.lock().unwrap().iter().all(|p| p.len() <= MAX_URL_LEN),
        "an over-long address was requested"
    );
}

#[tokio::test]
async fn a_link_trap_that_keeps_lengthening_its_links_stops_at_the_limit() {
    // Every `/t...` page links to its own address plus 300 more letters.
    let (srv, log) = server(|path| match path {
        "/" => html(html_page("Home", &["/t"])),
        p if p.starts_with("/t") => {
            let next = format!("{p}{}", "x".repeat(300));
            html(html_page("Trap", &[next.as_str()]))
        }
        _ => StatusCode::NOT_FOUND.into_response(),
    })
    .await;
    let out = crawl(cfg(srv.url("/")), |_| {}).await.unwrap();
    assert_eq!(out.stop, StopReason::Completed, "it ends on its own");
    // The trap's pages up to the limit, then nothing more is queued.
    let trap = out
        .pages
        .iter()
        .filter(|p| p.url.path().starts_with("/t"))
        .count();
    assert!((5..=8).contains(&trap), "{trap} trap pages");
    assert_eq!(
        out.urls_too_long, 1,
        "the one link past the limit is counted"
    );
    assert_all_within(&out);
    assert!(log.lock().unwrap().iter().all(|p| p.len() <= MAX_URL_LEN));
}

#[tokio::test]
async fn an_over_long_sitemap_entry_is_left_out_and_counted() {
    let long = format!("/{}", "s".repeat(MAX_URL_LEN + 100));
    let site = SiteBuilder::new()
        .html("/", "Home", &[])
        .html("/listed", "Listed", &[])
        .sitemap(&["/listed", long.as_str()])
        .start()
        .await;
    let out = crawl(cfg(site.url("/")), |_| {}).await.unwrap();
    assert!(out.pages.iter().any(|p| p.url.path() == "/listed"));
    assert_eq!(out.urls_too_long, 1);
    assert!(site.requests().iter().all(|r| r.path.len() <= MAX_URL_LEN));
    assert_all_within(&out);
}

#[tokio::test]
async fn over_long_targets_on_a_page_are_left_out_and_counted_once() {
    let long = format!("/{}", "k".repeat(MAX_URL_LEN));
    let page = format!(
        "<!doctype html><html lang=\"en\"><head><title>Home</title>\
         <link rel=\"canonical\" href=\"{long}\">\
         <link rel=\"alternate\" hreflang=\"de\" href=\"{long}\">\
         <link rel=\"stylesheet\" href=\"{long}.css\"></head><body>\
         <a href=\"{long}\">a</a><a href=\"{long}\">again</a><img src=\"{long}.png\" alt=\"\">\
         <a href=\"/ok\">ok</a></body></html>"
    );
    let site = SiteBuilder::new()
        .page("/", codoseo_testkit::Page::html(&page))
        .html("/ok", "Ok", &[])
        .start()
        .await;
    let out = crawl(cfg(site.url("/")), |_| {}).await.unwrap();
    let home = &out.pages[0];
    assert_eq!(
        home.fields.canonical, None,
        "read as no canonical, like one that doesn't parse"
    );
    assert!(home.fields.hreflang.is_empty());
    assert_eq!(out.pages.len(), 2);
    // The page address, the stylesheet and the image: three distinct addresses.
    assert_eq!(out.urls_too_long, 3);
    assert!(site.requests().iter().all(|r| r.path.len() <= MAX_URL_LEN));
}

#[tokio::test]
async fn addresses_up_to_the_limit_are_crawled_exactly_as_before() {
    // A link whose address is exactly at the limit, and one a byte under it. Test servers
    // listen on 127.0.0.1 and a five-digit port, so the origin's length is known up front.
    let probe = SiteBuilder::new().start().await;
    let origin_len = probe.url("/").as_str().len() - 1;
    let at = |len: usize, c: char| format!("/{}", c.to_string().repeat(len));
    let exact = at(MAX_URL_LEN - origin_len - 1, 'e');
    let under = at(MAX_URL_LEN - origin_len - 2, 'u');
    let site = SiteBuilder::new()
        .html("/", "Home", &[exact.as_str(), under.as_str()])
        .html(&exact, "Exact", &[])
        .html(&under, "Under", &[])
        .start()
        .await;
    assert_eq!(site.url("/").as_str().len() - 1, origin_len);
    let out = crawl(cfg(site.url("/")), |_| {}).await.unwrap();
    assert_eq!(out.pages.len(), 3);
    assert!(out.pages.iter().all(|p| p.status == 200));
    assert!(
        out.pages
            .iter()
            .any(|p| p.url.as_str().len() == MAX_URL_LEN)
    );
    assert_eq!(out.urls_too_long, 0);
    // Nothing new in the output of a normal crawl.
    let json = serde_json::to_string(&out).unwrap();
    assert!(!json.contains("urls_too_long"));
}

/// What a page record holds on the heap, near enough: its strings and URLs.
fn approx_bytes(p: &codoseo_core::page::PageRecord) -> usize {
    let s = |o: &Option<String>| o.as_ref().map_or(0, String::len);
    let f = &p.fields;
    p.url.as_str().len()
        + p.redirect_chain
            .iter()
            .map(|(_, u)| u.as_str().len())
            .sum::<usize>()
        + p.redirect_target.as_ref().map_or(0, |u| u.as_str().len())
        + s(&p.content_type)
        + s(&f.title)
        + s(&f.meta_description)
        + s(&f.meta_robots)
        + s(&f.x_robots_tag)
        + f.canonical.as_ref().map_or(0, |u| u.as_str().len())
        + f.hreflang
            .iter()
            .map(|(l, u)| l.len() + u.as_str().len())
            .sum::<usize>()
        + f.h1.iter().map(String::len).sum::<usize>()
        + f.h2.iter().map(String::len).sum::<usize>()
        + s(&f.og.title)
        + s(&f.og.description)
        + s(&f.og.image)
        + f.ai
            .bot_meta
            .iter()
            .map(|(a, b)| a.len() + b.len())
            .sum::<usize>()
}

/// The most a page record can keep under the caps, measured on a hostile page: every field at
/// its longest, plus the longest address and redirect chain. The worker's memory budget reserves
/// 1.5 KB a page (`crates/app/src/worker/budget.rs`): normal pages use well under that, but this
/// worst case is far above it. The test keeps the worst case bounded and prints it.
#[tokio::test]
async fn the_most_a_page_can_hold_is_bounded() {
    let big = "W".repeat(200_000);
    let long_url = format!("/{}", "h".repeat(MAX_URL_LEN - 40));
    let mut html = format!(
        "<!doctype html><html lang=\"en\"><head><title>{big}</title>\
         <meta name=\"description\" content=\"{big}\">\
         <meta property=\"og:title\" content=\"{big}\">\
         <meta property=\"og:description\" content=\"{big}\">\
         <meta property=\"og:image\" content=\"{big}\">\
         <link rel=\"canonical\" href=\"{long_url}\">"
    );
    for i in 0..1000 {
        html.push_str(&format!(
            "<meta name=\"robots\" content=\"{}{i}\">",
            "r".repeat(2000)
        ));
        html.push_str(&format!(
            "<meta name=\"googlebot\" content=\"{}{i}\">",
            "g".repeat(2000)
        ));
        html.push_str(&format!(
            "<link rel=\"alternate\" hreflang=\"{}\" href=\"{long_url}{i}\">",
            "l".repeat(100)
        ));
    }
    html.push_str("</head><body>");
    for _ in 0..200 {
        html.push_str(&format!(
            "<h1>{}</h1><h2>{}</h2>",
            "1".repeat(2000),
            "2".repeat(2000)
        ));
    }
    html.push_str("</body></html>");
    let page_url = Url::parse(&format!("http://example.com{long_url}")).unwrap();
    let extracted =
        codoseo_crawler::extract::extract(&page_url, Some("text/html"), html.as_bytes());
    let mut record = codoseo_core::page::PageRecord {
        url: page_url.clone(),
        url_hash: 0,
        status: 200,
        redirect_chain: (0..11).map(|_| (301, page_url.clone())).collect(),
        response_ms: 0,
        size_bytes: 0,
        content_type: Some("t".repeat(codoseo_crawler::fetch::MAX_HEADER_TEXT)),
        depth: Some(1),
        in_sitemap: false,
        indexability: codoseo_core::page::Indexability::Indexable,
        fields: extracted.fields,
        inlinks: 0,
        outlinks_internal: 0,
        outlinks_external: 0,
        issues: Default::default(),
        key_hash: 0,
        redirect_target: Some(page_url.clone()),
        outlinks_nofollow: 0,
        error: None,
    };
    record.fields.x_robots_tag = Some("x".repeat(codoseo_crawler::fetch::MAX_HEADER_TEXT));
    let bytes = approx_bytes(&record);
    println!(
        "worst case per page: {bytes} bytes of text ({} B as the crawl counts it)",
        record.retained_bytes()
    );
    // The alternates stop at their byte cap, well before their count cap.
    let alternates: usize = record
        .fields
        .hreflang
        .iter()
        .map(|(_, u)| u.as_str().len())
        .sum();
    assert!(alternates <= codoseo_crawler::extract::MAX_HREFLANG_BYTES);
    assert!(record.fields.hreflang.len() < codoseo_crawler::extract::MAX_HREFLANG);
    assert!(bytes < 160 * 1024, "{bytes} bytes");
    assert!(record.retained_bytes() >= bytes);
}
