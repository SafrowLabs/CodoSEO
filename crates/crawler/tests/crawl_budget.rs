//! What a crawl keeps in memory per page, measured (a counting allocator gives the peak heap; the
//! retained structures are sized directly), on a site modelled on real ones and on a hostile site
//! that maxes every per-page cap. Its own binary because of the counting allocator.
//!
//! Run the measurement: `cargo test -p codoseo-crawler --test crawl_budget -- --nocapture`.

use std::time::Duration;

use axum::http::{StatusCode, Uri, header};
use axum::response::IntoResponse;
use codoseo_core::crawl::{AddressPolicy, CrawlConfig, CrawlLimits, Politeness, USER_AGENT};
use codoseo_crawler::crawl::crawl;
use codoseo_crawler::{CrawlOutput, StopReason};
use codoseo_testkit::TestServer;
use peak_alloc::PeakAlloc;

#[global_allocator]
static PEAK: PeakAlloc = PeakAlloc;

/// The allocator counts the whole process: tests that read it run one at a time.
static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn cfg(start: url::Url, max_pages: u32) -> CrawlConfig {
    CrawlConfig {
        start_url: start,
        limits: CrawlLimits {
            max_pages,
            request_timeout: Duration::from_secs(10),
            max_duration: Duration::from_secs(20 * 60),
            outbound_checks: 0,
            ..CrawlLimits::default()
        },
        politeness: Politeness {
            requests_per_sec: 100_000.0,
            per_site_connections: 8,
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

/// A large site at the realistic high end, from what real sites carry (rankorg.com has a median of
/// 14 internal and 14 external links a page, 14 H2s, a 54-character title; a big shop or
/// publisher has a mega-menu of a few hundred links and a few dozen hreflang alternates):
/// 300 internal links, 50 external, 40 hreflang alternates, 20 H2s of 60 characters, 10 images,
/// a 90-character title and a 220-character description, on every page.
fn realistic_page(n: usize, i: usize) -> String {
    let mut h = format!(
        "<!doctype html><html lang=\"en\"><head><title>{} {i}</title>\
         <meta name=\"description\" content=\"{}\">\
         <link rel=\"canonical\" href=\"/p/{i}\">",
        "Realistic product and category page title of a large shop",
        "d".repeat(220)
    );
    for l in 0..40 {
        h.push_str(&format!(
            "<link rel=\"alternate\" hreflang=\"l{l}\" href=\"https://example.com/l{l}/category/p/{i}\">"
        ));
    }
    h.push_str("</head><body><h1>Product page heading</h1>");
    for k in 0..20 {
        h.push_str(&format!(
            "<h2>Section heading number {k} of a longer page here</h2>"
        ));
    }
    for k in 0..300 {
        let to = (i * 31 + k * 7 + 1) % n;
        h.push_str(&format!("<a href=\"/p/{to}\">Category link {k}</a>"));
    }
    for k in 0..50 {
        h.push_str(&format!(
            "<a href=\"https://partner{k}.example.org/item\">Partner {k}</a>"
        ));
    }
    for k in 0..10 {
        h.push_str(&format!("<img src=\"/img/{i}-{k}.jpg\" alt=\"Image {k}\">"));
    }
    h.push_str("</body></html>");
    h
}

/// Every cap at its most, within the 5 MB a page body may be: a long title, description and og
/// tags, more robots and bot metas than are kept, 250 hreflang alternates near the URL limit,
/// 120 long headings, 5,000 links to distinct pages with long addresses and anchors, 500 long
/// resource addresses.
fn hostile_page(i: usize) -> String {
    let big = "W".repeat(2_000);
    let long = "h".repeat(1900);
    let mut h = format!(
        "<!doctype html><html lang=\"en\"><head><title>{big}</title>\
         <meta name=\"description\" content=\"{big}\">\
         <meta property=\"og:title\" content=\"{big}\">\
         <meta property=\"og:description\" content=\"{big}\">\
         <meta property=\"og:image\" content=\"{big}\">\
         <link rel=\"canonical\" href=\"/{long}c{i}\">"
    );
    for k in 0..20 {
        h.push_str(&format!(
            "<meta name=\"robots\" content=\"{}{k}\">",
            "r".repeat(1100)
        ));
        h.push_str(&format!(
            "<meta name=\"googlebot\" content=\"{}{k}\">",
            "g".repeat(1100)
        ));
    }
    for k in 0..250 {
        h.push_str(&format!(
            "<link rel=\"alternate\" hreflang=\"{}\" href=\"/{long}{i}-{k}\">",
            "l".repeat(40)
        ));
    }
    h.push_str("</head><body>");
    for _ in 0..60 {
        h.push_str(&format!(
            "<h1>{}</h1><h2>{}</h2>",
            "1".repeat(400),
            "2".repeat(400)
        ));
    }
    for k in 0..5000 {
        h.push_str(&format!(
            "<a href=\"/x/{i}{k}/{}\">{}</a>",
            "p".repeat(400),
            "a".repeat(250)
        ));
    }
    for k in 0..500 {
        h.push_str(&format!(
            "<img src=\"/i/{i}/{k}/{}\" alt=\"\">",
            "q".repeat(1000)
        ));
    }
    h.push_str("</body></html>");
    h
}

async fn site(n: usize, hostile: bool) -> TestServer {
    let router = axum::Router::new().fallback(axum::routing::any(move |uri: Uri| async move {
        let path = uri.path();
        // `/p/{i}`, or `/x/{i}/...` on the hostile site.
        let i = path
            .split('/')
            .nth(2)
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(0)
            % n.max(1);
        if path.starts_with("/img/") || path.starts_with("/i/") {
            return StatusCode::NOT_FOUND.into_response();
        }
        let body = if hostile {
            hostile_page(i)
        } else {
            realistic_page(n, i)
        };
        ([(header::CONTENT_TYPE, "text/html; charset=utf-8")], body).into_response()
    }));
    TestServer::start(router).await
}

/// Bytes kept, by structure.
struct Kept {
    pages: usize,
    page_max: usize,
    page_p99: usize,
    links: usize,
}

fn kept(out: &CrawlOutput) -> Kept {
    let mut sizes: Vec<usize> = out.pages.iter().map(|p| p.retained_bytes()).collect();
    sizes.sort_unstable();
    let links = out.links.edges.len() * std::mem::size_of::<codoseo_core::output::Edge>()
        + out
            .links
            .anchors
            .iter()
            .map(|a| a.capacity() + std::mem::size_of::<String>())
            .sum::<usize>();
    Kept {
        pages: sizes.iter().sum(),
        page_max: sizes.last().copied().unwrap_or(0),
        page_p99: sizes
            .get(sizes.len().saturating_sub(1) * 99 / 100)
            .copied()
            .unwrap_or(0),
        links,
    }
}

fn measure(n: usize, max_pages: u32, hostile: bool) -> (CrawlOutput, Kept, usize) {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let srv = rt.block_on(site(n, hostile));
    let start = srv.url(if hostile { "/x/0/start" } else { "/p/0" });
    PEAK.reset_peak_usage();
    let base = PEAK.current_usage();
    let out = rt.block_on(crawl(cfg(start, max_pages), |_| {})).unwrap();
    let peak = PEAK.peak_usage().saturating_sub(base);
    let k = kept(&out);
    let pages = out.pages.len().max(1);
    println!(
        "{}: {} pages, stop {:?}; page records {} B/page (p99 {} B, max {} B); \
         link graph {} B/page ({} edges); counted {} B/page; peak heap {} B/page ({:.1} MB), \
         {:.2}x counted",
        if hostile { "hostile" } else { "realistic" },
        out.pages.len(),
        out.stop,
        k.pages / pages,
        k.page_p99,
        k.page_max,
        k.links / pages,
        out.links.edges.len(),
        out.retained_bytes as usize / pages,
        peak / pages,
        peak as f64 / 1_048_576.0,
        peak as f64 / out.retained_bytes.max(1) as f64
    );
    (out, k, peak)
}

#[test]
#[ignore = "a measurement; run with --ignored --nocapture"]
fn measure_a_realistic_site() {
    let (out, _, _) = measure(3000, 2000, false);
    assert_eq!(out.stop, StopReason::PageLimit);
}

#[test]
#[ignore = "a measurement; run with --ignored --nocapture"]
fn measure_a_hostile_site() {
    // 2,000 pages: a 128 MB allowance, so the fixed per-connection memory (bodies being read and
    // parsed) is small beside it.
    let (out, _, _) = measure(1_000_000, 2000, true);
    assert_eq!(out.stop, StopReason::SizeLimit);
}

fn run(cfg: CrawlConfig) -> (CrawlOutput, usize) {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    PEAK.reset_peak_usage();
    let base = PEAK.current_usage();
    let out = rt.block_on(crawl(cfg, |_| {})).unwrap();
    (out, PEAK.peak_usage().saturating_sub(base))
}

#[test]
fn a_hostile_site_stops_at_the_size_limit_and_keeps_its_pages() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let srv = rt.block_on(site(1_000_000, true));
    let allowance: u64 = 24 * 1024 * 1024;
    let mut c = cfg(srv.url("/x/0/start"), 10_000);
    c.limits.max_bytes = Some(allowance);
    // The hosted crawl's own pace: two connections.
    c.politeness.per_site_connections = 2;
    let (out, peak) = run(c);
    assert_eq!(out.stop, StopReason::SizeLimit);
    assert!(
        out.stop.crawl_ran(),
        "a size-limit stop is a crawl that ran"
    );
    assert!(!out.stop.is_complete(), "and not a complete one");
    assert!(out.pages.len() > 10, "{} pages kept", out.pages.len());
    // It stops at the first page past the allowance: at most one hostile page over.
    assert!(
        out.retained_bytes <= allowance + 2 * 1024 * 1024,
        "{} bytes counted",
        out.retained_bytes
    );
    // The real heap stays within a small multiple of it (bodies being read add a fixed amount).
    assert!(
        peak < 3 * allowance as usize,
        "peak {} MB",
        peak / 1_048_576
    );
    println!(
        "hostile, {} MB allowance: {} pages, counted {} B, peak heap {} B",
        allowance / 1_048_576,
        out.pages.len(),
        out.retained_bytes,
        peak
    );
}

#[test]
#[ignore = "10,000 pages; run with --ignored"]
fn a_realistic_site_at_the_pro_cap_stays_well_under_its_allowance() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let srv = rt.block_on(site(12_000, false));
    let c = cfg(srv.url("/p/0"), 10_000);
    let allowance = c.limits.byte_allowance();
    let (out, peak) = run(c);
    assert_eq!(out.stop, StopReason::PageLimit);
    assert_eq!(out.pages.len(), 10_000);
    println!(
        "realistic at the Pro cap: counted {} MB of a {} MB allowance, peak heap {} MB",
        out.retained_bytes / 1_048_576,
        allowance / 1_048_576,
        peak / 1_048_576
    );
    assert!(
        out.retained_bytes * 3 < allowance,
        "less than a third of it"
    );
}

#[test]
fn an_ordinary_site_is_crawled_as_before() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let srv = rt.block_on(
        codoseo_testkit::SiteBuilder::new()
            .html("/", "Home", &["/a", "/b"])
            .html("/a", "A", &["/b"])
            .html("/b", "B", &[])
            .start(),
    );
    let (out, _) = run(cfg(srv.url("/"), 500));
    assert_eq!(out.stop, StopReason::Completed);
    assert_eq!(out.pages.len(), 3);
    assert!(out.dropped.is_empty());
    assert!(out.retained_bytes > 0 && out.retained_bytes < 64 * 1024);
    let json = serde_json::to_string(&out).unwrap();
    for field in ["dropped", "retained_bytes", "size_limit"] {
        assert!(
            !json.contains(field),
            "{field} in an ordinary crawl's output"
        );
    }
}

#[test]
fn robots_txt_sitemap_lines_past_the_cap_are_counted_not_followed() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let mut robots = String::from("User-agent: *\nAllow: /\n");
    for i in 0..60 {
        robots.push_str(&format!("Sitemap: /sitemap-{i}.xml\n"));
    }
    let srv = rt.block_on(
        codoseo_testkit::SiteBuilder::new()
            .robots(200, &robots)
            .html("/", "Home", &[])
            .start(),
    );
    let (out, _) = run(cfg(srv.url("/"), 50));
    assert_eq!(
        out.dropped.sitemap_seeds,
        (60 - codoseo_core::output::MAX_SITEMAP_SEEDS) as u32
    );
    assert_eq!(srv.path_hits("/sitemap-55.xml"), 0);
    assert_eq!(srv.path_hits("/sitemap-0.xml"), 1);
}

#[test]
fn link_graph_edges_past_the_cap_are_counted_not_kept() {
    // 1,200 pages that each link to all the others: 1.44 million links between crawled pages,
    // past the cap of 1,000 per page of a 1,200-page crawl.
    let n = 1200;
    let router = axum::Router::new().fallback(axum::routing::any(move |uri: Uri| async move {
        let i: usize = uri.path().trim_start_matches("/p/").parse().unwrap_or(0);
        let mut h = format!("<!doctype html><html><head><title>P {i}</title></head><body>");
        for k in 0..n {
            h.push_str(&format!("<a href=\"/p/{k}\">{k}</a>"));
        }
        h.push_str("</body></html>");
        ([(header::CONTENT_TYPE, "text/html")], h).into_response()
    }));
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let srv = rt.block_on(TestServer::start(router));
    let (out, _) = run(cfg(srv.url("/p/0"), n as u32));
    let cap = n as u64 * codoseo_core::output::MAX_EDGES_PER_PAGE;
    assert!(out.links.edges.len() as u64 <= cap);
    assert!(out.dropped.edges > 0);
    assert_eq!(out.pages.len(), n);
}
