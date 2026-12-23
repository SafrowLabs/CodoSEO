//! Backlink checks: what a page on another site says about its link, and everything that must
//! never read as a missing link (a refusal, robots.txt, a timeout, a JavaScript page).

use std::sync::Mutex;
use std::time::Duration;

use codoseo_core::Url;
use codoseo_core::backlink::{BacklinkCheck, FoundLink, Reading};
use codoseo_core::crawl::{AddressPolicy, Politeness};
use codoseo_crawler::backlinks::{BacklinkConfig, OUT_OF_TIME, check_backlinks};
use codoseo_testkit::{Page, SiteBuilder};

fn site() -> Url {
    Url::parse("https://www.example.com/").unwrap()
}

fn cfg() -> BacklinkConfig {
    BacklinkConfig {
        politeness: Politeness {
            requests_per_sec: 1000.0,
            ..Politeness::unproven()
        },
        ..BacklinkConfig::new(AddressPolicy::AllowPrivate, Duration::from_secs(20))
    }
}

async fn check(pages: &[Url]) -> Vec<BacklinkCheck> {
    check_backlinks(&cfg(), &site(), pages, &|_, _| {})
        .await
        .unwrap()
}

async fn check_one(page: Page) -> BacklinkCheck {
    let other = SiteBuilder::new().page("/post", page).start().await;
    check(&[other.url("/post")]).await.remove(0)
}

async fn found(html: &str) -> FoundLink {
    match check_one(Page::html(html)).await.reading {
        Reading::Found { link } => link,
        other => panic!("expected a link, got {other:?}"),
    }
}

fn why(check: &BacklinkCheck) -> &str {
    match &check.reading {
        Reading::Unknown { why } => why,
        other => panic!("expected unknown, got {other:?}"),
    }
}

#[tokio::test]
async fn a_link_is_read_with_its_text_target_and_rel() {
    let l =
        found(r#"<p>See <a href="https://example.com/pricing">Example <b>pricing</b></a>.</p>"#)
            .await;
    assert_eq!(l.anchor, "Example pricing");
    assert_eq!(l.target, "https://example.com/pricing");
    assert!(l.is_dofollow());
    assert_eq!(l.links, 1);

    for (rel, label) in [
        ("nofollow", "Nofollow"),
        ("sponsored noopener", "Sponsored"),
        ("UGC", "UGC"),
        ("noopener noreferrer", "Dofollow"),
    ] {
        let l = found(&format!(
            r#"<a rel="{rel}" href="//www.example.com/">Example</a>"#
        ))
        .await;
        assert_eq!(l.rel_label(), label, "{rel}");
    }
}

#[tokio::test]
async fn the_best_of_several_links_is_reported() {
    let l = found(concat!(
        r#"<a rel="nofollow" href="https://example.com/a">First</a>"#,
        r#"<a href="https://blog.example.com/b">Second</a>"#,
        r#"<a href="https://example.com/c">Third</a>"#,
    ))
    .await;
    assert_eq!((l.anchor.as_str(), l.links), ("Second", 3));
    assert!(l.is_dofollow());
}

#[tokio::test]
async fn the_page_itself_can_weaken_its_link() {
    let l = found(concat!(
        r#"<head><meta name="robots" content="noindex, nofollow"></head>"#,
        r#"<a href="https://example.com/">Example</a>"#,
    ))
    .await;
    assert!(l.noindex && l.page_nofollow && !l.is_dofollow());

    let c = check_one(
        Page::html(r#"<a href="https://example.com/">Example</a>"#)
            .header("x-robots-tag", "noindex"),
    )
    .await;
    assert!(matches!(c.reading, Reading::Found { link } if link.noindex && link.is_dofollow()));
}

#[tokio::test]
async fn a_page_without_the_link_is_missing_it() {
    // Another site whose name only ends like ours, and our name in plain text.
    let c = check_one(Page::html(
        r#"<a href="https://notexample.com/">x</a><a href="https://example.com.evil.test/">y</a> example.com"#,
    ))
    .await;
    assert_eq!(c.reading, Reading::Missing);
}

#[tokio::test]
async fn a_gone_page_is_gone_and_a_dead_server_too() {
    for status in [404, 410] {
        let c = check_one(Page::status(status, "gone")).await;
        assert_eq!(c.reading, Reading::PageGone { status });
    }
    // Nothing listens on the port any more.
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .unwrap()
        .port();
    let dead = Url::parse(&format!("http://127.0.0.1:{port}/post")).unwrap();
    let c = check(&[dead]).await.remove(0);
    assert_eq!(c.reading, Reading::PageGone { status: 0 });
}

#[tokio::test]
async fn trouble_reading_a_page_is_never_a_missing_link() {
    assert!(why(&check_one(Page::status(500, "oops")).await).contains("HTTP 500"));
    assert!(why(&check_one(Page::status(403, "no bots")).await).contains("refused our checker"));
    let pdf = Page::status(200, "%PDF").header("content-type", "application/pdf");
    assert!(why(&check_one(pdf).await).contains("not a web page"));
    let app = Page::html(
        r#"<body><div id="root"></div><noscript>You need to enable JavaScript to run this app.</noscript><script src="/app.js"></script></body>"#,
    );
    assert!(why(&check_one(app).await).contains("JavaScript"));
}

#[tokio::test]
async fn a_refusal_stops_the_host() {
    let other = SiteBuilder::new()
        .page("/a", Page::status(403, "no bots"))
        .html("/b", "B", &["https://example.com/"])
        .start()
        .await;
    let checks = check(&[other.url("/a"), other.url("/b")]).await;
    assert!(why(&checks[0]).contains("HTTP 403"));
    assert!(why(&checks[1]).contains("HTTP 403"));
    assert_eq!(other.path_hits("/b"), 0, "nothing more was sent");
}

#[tokio::test]
async fn robots_txt_is_kept_on_the_listed_host_and_on_a_redirect() {
    let walled = SiteBuilder::new()
        .robots(200, "User-agent: *\nDisallow: /private/")
        .html("/private/post", "P", &["https://example.com/"])
        .start()
        .await;
    let c = check(&[walled.url("/private/post")]).await.remove(0);
    assert!(why(&c).contains("robots.txt"));
    assert_eq!(walled.path_hits("/private/post"), 0);

    let hop = SiteBuilder::new()
        .page(
            "/go",
            Page::redirect(302, walled.url("/private/post").as_str()),
        )
        .start()
        .await;
    let c = check(&[hop.url("/go")]).await.remove(0);
    assert!(why(&c).contains("robots.txt"));
    assert_eq!(walled.path_hits("/private/post"), 0);

    let slow = SiteBuilder::new()
        .robots(200, "User-agent: *\nCrawl-delay: 600")
        .html("/post", "P", &["https://example.com/"])
        .start()
        .await;
    let c = check(&[slow.url("/post")]).await.remove(0);
    assert!(why(&c).contains("longer pauses"));
    assert_eq!(slow.path_hits("/post"), 0);
}

#[tokio::test]
async fn redirects_are_followed_to_the_page_and_loops_end() {
    let other = SiteBuilder::new()
        .page("/old", Page::redirect(301, "/new"))
        .page(
            "/new",
            Page::html(r#"<a href="https://example.com/">Example</a>"#),
        )
        .page("/x", Page::redirect(302, "/y"))
        .page("/y", Page::redirect(302, "/x"))
        .page("/out", Page::redirect(302, "https://example.com/"))
        .start()
        .await;
    let checks = check(&[other.url("/old"), other.url("/x"), other.url("/out")]).await;
    assert!(matches!(checks[0].reading, Reading::Found { .. }));
    assert_eq!(
        checks[0].final_url.as_deref(),
        Some(other.url("/new").as_str())
    );
    assert!(why(&checks[1]).contains("too many times"));
    // A redirect to the site is not a page with a link on it, and the site is not opened.
    assert_eq!(checks[2].reading, Reading::Missing);
}

#[tokio::test]
async fn a_passing_hiccup_is_tried_once_more() {
    let c = check_one(Page::sequence(vec![
        Page::status(503, "busy").header("retry-after", "0"),
        Page::html(r#"<a href="https://example.com/">Example</a>"#),
    ]))
    .await;
    assert!(matches!(c.reading, Reading::Found { .. }), "{c:?}");
}

#[tokio::test]
async fn results_keep_the_listed_order_and_a_slow_host_holds_up_only_itself() {
    let slow = SiteBuilder::new()
        .page("/1", Page::slow(Duration::from_secs(30)))
        .html("/2", "2", &["https://example.com/"])
        .start()
        .await;
    let quick = SiteBuilder::new()
        .html("/1", "1", &["https://example.com/"])
        .page("/2", Page::status(404, ""))
        .start()
        .await;
    let heard = Mutex::new(Vec::new());
    let cfg = BacklinkConfig {
        max_duration: Duration::from_secs(2),
        ..cfg()
    };
    let checks = check_backlinks(
        &cfg,
        &site(),
        &[
            slow.url("/1"),
            quick.url("/1"),
            slow.url("/2"),
            quick.url("/2"),
        ],
        &|i, _| heard.lock().unwrap().push(i),
    )
    .await
    .unwrap();
    assert_eq!(why(&checks[0]), OUT_OF_TIME);
    assert!(checks[0].out_of_time && checks[2].out_of_time);
    assert!(matches!(checks[1].reading, Reading::Found { .. }));
    assert_eq!(checks[3].reading, Reading::PageGone { status: 404 });
    assert_eq!(heard.lock().unwrap()[..2], [1, 3], "the quick host first");
}

#[tokio::test]
async fn a_private_address_is_not_opened_in_the_cloud() {
    let other = SiteBuilder::new()
        .html("/post", "P", &["https://example.com/"])
        .start()
        .await;
    let cfg = BacklinkConfig {
        address_policy: AddressPolicy::Public,
        ..cfg()
    };
    let c = check_backlinks(&cfg, &site(), &[other.url("/post")], &|_, _| {})
        .await
        .unwrap()
        .remove(0);
    assert!(matches!(c.reading, Reading::Unknown { .. }));
    assert_eq!(other.hits(), 0);
}

#[tokio::test]
async fn a_name_that_leads_nowhere_is_gone_in_the_cloud_too() {
    let cfg = BacklinkConfig {
        address_policy: AddressPolicy::Public,
        ..cfg()
    };
    let gone = Url::parse("https://no-such-host.invalid/post").unwrap();
    let c = check_backlinks(&cfg, &site(), &[gone], &|_, _| {})
        .await
        .unwrap()
        .remove(0);
    // A machine without a resolver can't tell, which is not a missing link either.
    assert!(
        matches!(
            &c.reading,
            Reading::PageGone { status: 0 } | Reading::Unknown { .. }
        ),
        "{c:?}"
    );
}

#[tokio::test]
async fn pages_are_asked_for_as_html() {
    let html = Page::html(r#"<a href="https://example.com/">Example</a>"#);
    let c = check_one(Page::by_accept(
        vec![("text/html", html)],
        Page::status(404, "not for you"),
    ))
    .await;
    assert!(matches!(c.reading, Reading::Found { .. }), "{c:?}");
}

#[tokio::test]
async fn an_empty_page_with_scripts_to_load_is_not_judged() {
    let shell = Page::html(r#"<body><p>Loading</p><script src="/app.js"></script></body>"#);
    assert!(why(&check_one(shell).await).contains("JavaScript"));
    // Real text beside a script (analytics, say) is a page that lost its link.
    let text = "One two three four five. ".repeat(8);
    let page = Page::html(&format!(
        r#"<p>{text}</p><script src="/stats.js"></script>"#
    ));
    assert_eq!(check_one(page).await.reading, Reading::Missing);
    // And so is an almost empty page without a script.
    let plain = Page::html("<body><p>Nothing to see</p></body>");
    assert_eq!(check_one(plain).await.reading, Reading::Missing);
}
