//! The renderer against a fake browser: what it asks of the browser, what it does with each
//! paused request and challenge, and how it ends when the page misbehaves. Each page's browser
//! context is disposed of whatever happens.

use std::time::{Duration, Instant};

use codoseo_core::access::{Access, AccessScope, BasicAuth, Credentials, Secret};
use codoseo_crawler::robots::RobotsRules;
use codoseo_render::cdp::Cdp;
use codoseo_render::renderer::{RenderError, RenderOptions, SiteRequests, render};
use codoseo_testkit::cdp::{FakeChild, FakeChrome, FakePage, FakeRequest};
use serde_json::Value;
use url::Url;

const PAGE: &str = "https://shop.test/p";

async fn run(
    page: FakePage,
    tune: impl FnOnce(&mut RenderOptions),
) -> (
    FakeChrome,
    Result<codoseo_render::renderer::Rendered, RenderError>,
) {
    let chrome = FakeChrome::start(page).await;
    let base = Url::parse(&format!("ws://{}", chrome.addr)).unwrap();
    let cdp = Cdp::connect(&base, "unused", Duration::from_secs(5))
        .await
        .unwrap();
    let mut opts = RenderOptions::new(
        Url::parse(PAGE).unwrap(),
        "http://render-gw:3128".to_owned(),
        "v1.page.9.9.9.0".to_owned(),
        "f".repeat(64),
    );
    opts.settle = Duration::from_secs(3);
    opts.deadline = Duration::from_secs(10);
    tune(&mut opts);
    let r = render(&cdp, &opts).await;
    (chrome, r)
}

fn html_page() -> FakePage {
    FakePage {
        html: "<html><head><title>Rendered</title></head><body><h1>Hi</h1></body></html>".into(),
        ..FakePage::default()
    }
}

fn disposed(chrome: &FakeChrome) -> bool {
    chrome
        .calls_to("Target.disposeBrowserContext")
        .iter()
        .any(|p| p["browserContextId"] == "CONTEXT")
}

fn decision(chrome: &FakeChrome, request: &str) -> (String, Value) {
    chrome
        .calls()
        .into_iter()
        .find(|c| {
            (c.method.starts_with("Fetch.continue") || c.method == "Fetch.failRequest")
                && c.params["requestId"] == request
        })
        .map(|c| (c.method, c.params))
        .unwrap_or_else(|| panic!("no decision for {request}"))
}

#[tokio::test]
async fn a_page_renders_in_a_context_of_its_own_behind_the_proxy() {
    let (chrome, r) = run(html_page(), |_| {}).await;
    let r = r.unwrap();
    assert!(r.html.contains("<title>Rendered</title>"));
    assert_eq!(r.final_url, PAGE);
    assert!(!r.truncated);
    let ctx = &chrome.calls_to("Target.createBrowserContext")[0];
    assert_eq!(ctx["proxyServer"], "http://render-gw:3128");
    assert_eq!(ctx["proxyBypassList"], "<-loopback>");
    assert_eq!(ctx["disposeOnDetach"], true);
    let dl = &chrome.calls_to("Browser.setDownloadBehavior")[0];
    assert_eq!(dl["behavior"], "deny");
    assert_eq!(dl["browserContextId"], "CONTEXT");
    let target = &chrome.calls_to("Target.createTarget")[0];
    assert_eq!(target["browserContextId"], "CONTEXT");
    // Nothing browser-wide: no auto-attach or discovery that would reach other connections'
    // targets. The page auto-attaches its own children, paused.
    assert!(!chrome.calls().iter().any(|c| c.session.is_none()
        && (c.method == "Target.setAutoAttach" || c.method == "Target.setDiscoverTargets")));
    assert!(
        chrome
            .calls()
            .iter()
            .any(|c| c.method == "Target.setAutoAttach"
                && c.session.as_deref() == Some("SESSION")
                && c.params["waitForDebuggerOnStart"] == true)
    );
    // The snapshot is taken in an isolated world.
    let eval = &chrome.calls_to("Runtime.evaluate")[0];
    assert_eq!(eval["contextId"], 9);
    assert_eq!(eval["returnByValue"], true);
    assert!(disposed(&chrome));
    // The page's document went through as it was.
    assert_eq!(decision(&chrome, "doc").0, "Fetch.continueRequest");
    assert_eq!(r.stats.requests, 1);
}

#[tokio::test]
async fn each_request_gets_the_decision_its_kind_and_host_call_for() {
    let mut page = html_page();
    page.redirects = vec!["https://www.shop.test/p".into()];
    page.requests = vec![
        FakeRequest::new("https://shop.test/hero.jpg", "Image"),
        FakeRequest::new("https://shop.test/private/app.js", "Script"),
        FakeRequest {
            url: "https://shop.test/api/items".into(),
            resource_type: "XHR".into(),
            headers: vec![("Accept".into(), "application/json".into())],
        },
        FakeRequest::new("https://cdn.other.test/lib.js", "Script"),
        FakeRequest::new("https://shop.test/font.woff2", "Font"),
    ];
    let (chrome, r) = run(page, |o| {
        let access = Access {
            credentials: Credentials {
                basic_auth: Some(BasicAuth {
                    username: "staff".into(),
                    password: Secret::new("hunter2"),
                }),
                headers: Vec::new(),
            },
            ignore_robots: false,
            user_agent: None,
        };
        let robots = RobotsRules::parse(b"User-agent: *\nDisallow: /private/\n", "CodoSEObot");
        o.site = SiteRequests::new(&access, AccessScope::new(&o.url, false), Some(robots));
    })
    .await;
    let r = r.unwrap();
    assert_eq!(decision(&chrome, "r0").0, "Fetch.failRequest");
    assert_eq!(decision(&chrome, "r1").0, "Fetch.failRequest");
    let (m, api) = decision(&chrome, "r2");
    assert_eq!(m, "Fetch.continueRequest");
    let headers = api["headers"].as_array().unwrap();
    assert!(headers.iter().any(|h| h["name"] == "Accept"));
    assert!(headers.iter().any(
        |h| h["name"] == "Authorization" && h["value"].as_str().unwrap().starts_with("Basic ")
    ));
    // Another site's script gets nothing added.
    let (m, cdn) = decision(&chrome, "r3");
    assert_eq!(m, "Fetch.continueRequest");
    assert!(cdn.get("headers").is_none());
    assert_eq!(decision(&chrome, "r4").0, "Fetch.failRequest");
    // The document and its redirect hop were both decided on (the hop to the www twin carries
    // the site's credentials, as the crawl's would).
    let docs: Vec<Value> = chrome
        .calls()
        .into_iter()
        .filter(|c| c.method == "Fetch.continueRequest" && c.params["requestId"] == "doc")
        .map(|c| c.params)
        .collect();
    assert_eq!(docs.len(), 2);
    assert_eq!(r.stats.requests, 7);
    assert_eq!(r.stats.blocked, 3);
    assert_eq!(r.stats.robots_blocked, 1);
}

#[tokio::test]
async fn proxy_challenges_get_the_credential_and_server_challenges_are_cancelled() {
    let mut page = html_page();
    page.challenges = vec!["Proxy".into(), "Server".into()];
    let (chrome, r) = run(page, |_| {}).await;
    r.unwrap();
    let (_, proxy) = decision(&chrome, "a0");
    assert_eq!(
        proxy["authChallengeResponse"]["response"],
        "ProvideCredentials"
    );
    assert_eq!(
        proxy["authChallengeResponse"]["username"],
        "v1.page.9.9.9.0"
    );
    let (_, server) = decision(&chrome, "a1");
    assert_eq!(server["authChallengeResponse"]["response"], "CancelAuth");
    assert!(server["authChallengeResponse"].get("password").is_none());
}

#[tokio::test]
async fn a_paused_target_nobody_takes_is_let_run() {
    let mut page = html_page();
    page.popup = true;
    let (chrome, r) = run(page, |_| {}).await;
    r.unwrap();
    assert_eq!(
        calls_on(&chrome, "Runtime.runIfWaitingForDebugger", "POPUP-SESSION"),
        1
    );
    assert!(
        chrome
            .calls_to("Target.detachFromTarget")
            .iter()
            .any(|p| p["sessionId"] == "POPUP-SESSION")
    );
}

#[tokio::test]
async fn the_request_cap_fails_the_rest() {
    let mut page = html_page();
    page.requests = (0..5)
        .map(|i| FakeRequest::new(&format!("https://shop.test/{i}.js"), "Script"))
        .collect();
    let (chrome, r) = run(page, |o| o.max_requests = 3).await;
    let r = r.unwrap();
    assert_eq!(decision(&chrome, "r1").0, "Fetch.continueRequest");
    assert_eq!(decision(&chrome, "r2").0, "Fetch.failRequest");
    assert_eq!(decision(&chrome, "r4").0, "Fetch.failRequest");
    assert_eq!(r.stats.blocked, 3);
}

async fn fails(
    page: FakePage,
    tune: impl FnOnce(&mut RenderOptions),
) -> (FakeChrome, RenderError, Duration) {
    let started = Instant::now();
    let (chrome, r) = run(page, tune).await;
    let e = r.expect_err("the page should fail");
    (chrome, e, started.elapsed())
}

#[tokio::test]
async fn a_crash_ends_the_page_and_its_context_goes() {
    let mut page = html_page();
    page.crash = true;
    let (chrome, e, _) = fails(page, |_| {}).await;
    assert!(matches!(e, RenderError::Crashed), "{e}");
    assert!(disposed(&chrome));
    assert!(chrome.calls_to("Runtime.evaluate").is_empty());
}

#[tokio::test]
async fn a_navigation_error_ends_the_page() {
    let mut page = html_page();
    page.nav_error = Some("net::ERR_NAME_NOT_RESOLVED".into());
    let (chrome, e, _) = fails(page, |_| {}).await;
    assert!(matches!(e, RenderError::Navigation(ref m) if m.contains("ERR_NAME_NOT_RESOLVED")));
    assert!(disposed(&chrome));
    assert!(e.message().chars().count() <= 200);
}

#[tokio::test]
async fn a_page_that_never_loads_is_snapshotted_when_settling_runs_out() {
    let mut page = html_page();
    page.hang_load = true;
    let started = Instant::now();
    let (chrome, r) = run(page, |o| o.settle = Duration::from_millis(500)).await;
    assert!(r.unwrap().html.contains("Rendered"));
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(disposed(&chrome));
}

#[tokio::test]
async fn scripts_that_never_yield_end_at_the_snapshot_timeout() {
    let mut page = html_page();
    page.hang_evaluate = true;
    let (chrome, e, took) = fails(page, |_| {}).await;
    assert!(matches!(e, RenderError::Snapshot(_)), "{e}");
    assert!(took < Duration::from_secs(9));
    assert!(disposed(&chrome));
}

#[tokio::test]
async fn the_deadline_bounds_the_whole_page() {
    let mut page = html_page();
    page.hang_evaluate = true;
    let (chrome, e, took) = fails(page, |o| o.deadline = Duration::from_secs(1)).await;
    assert!(matches!(e, RenderError::Timeout), "{e}");
    assert!(took < Duration::from_secs(4));
    assert!(disposed(&chrome));
}

#[tokio::test]
async fn a_flood_of_events_fails_the_page_instead_of_queueing_it() {
    let mut page = html_page();
    page.requests = vec![FakeRequest::new("https://shop.test/app.js", "Script")];
    page.flood = 5_000;
    let (chrome, e, _) = fails(page, |_| {}).await;
    assert!(matches!(e, RenderError::Flooded), "{e}");
    assert!(disposed(&chrome));
}

#[tokio::test]
async fn an_oversized_message_closes_the_connection() {
    let mut page = html_page();
    page.oversized = 17 * 1024 * 1024;
    let (_chrome, e, _) = fails(page, |_| {}).await;
    assert!(matches!(e, RenderError::Cdp(_)), "{e}");
}

#[tokio::test]
async fn a_browser_that_goes_away_fails_the_page() {
    let mut page = html_page();
    page.drop_on_navigate = true;
    let (_chrome, e, took) = fails(page, |_| {}).await;
    assert!(matches!(e, RenderError::Cdp(_)), "{e}");
    assert!(took < Duration::from_secs(9));
}

fn calls_on(chrome: &FakeChrome, method: &str, session: &str) -> usize {
    chrome
        .calls()
        .iter()
        .filter(|c| c.method == method && c.session.as_deref() == Some(session))
        .count()
}

fn with_site(o: &mut RenderOptions) {
    let access = Access {
        credentials: Credentials {
            basic_auth: Some(BasicAuth {
                username: "staff".into(),
                password: Secret::new("hunter2"),
            }),
            headers: Vec::new(),
        },
        ignore_robots: false,
        user_agent: None,
    };
    let robots = RobotsRules::parse(b"User-agent: *\nDisallow: /private/\n", "CodoSEObot");
    o.site = SiteRequests::new(&access, AccessScope::new(&o.url, false), Some(robots));
}

#[tokio::test]
async fn a_third_party_iframe_gets_the_rules_but_never_the_sites_headers() {
    let mut page = html_page();
    page.child = Some(FakeChild {
        kind: "iframe".into(),
        url: "https://ads.other.test/frame".into(),
        requests: vec![
            FakeRequest::new("https://shop.test/api", "XHR"),
            FakeRequest::new("https://shop.test/private/x.js", "Script"),
            FakeRequest::new("https://ads.other.test/pixel.gif", "Image"),
        ],
    });
    let (chrome, r) = run(page, with_site).await;
    let r = r.unwrap();
    // Interception was on, and its own children auto-attached, before it ran.
    assert_eq!(calls_on(&chrome, "Fetch.enable", "CHILD"), 1);
    assert_eq!(calls_on(&chrome, "Target.setAutoAttach", "CHILD"), 1);
    assert_eq!(
        calls_on(&chrome, "Runtime.runIfWaitingForDebugger", "CHILD"),
        1
    );
    let (m, api) = decision(&chrome, "c0");
    assert_eq!(m, "Fetch.continueRequest");
    assert!(
        api.get("headers").is_none(),
        "no site headers for a third-party frame"
    );
    assert_eq!(decision(&chrome, "c1").0, "Fetch.failRequest");
    assert_eq!(decision(&chrome, "c2").0, "Fetch.failRequest");
    assert_eq!(r.stats.robots_blocked, 1);
    // Every decision about the child went to the child's session.
    assert!(chrome.calls().iter().all(|c| {
        !(c.method.starts_with("Fetch.")
            && c.params["requestId"]
                .as_str()
                .is_some_and(|i| i.starts_with('c')))
            || c.session.as_deref() == Some("CHILD")
    }));
}

#[tokio::test]
async fn a_same_site_worker_carries_the_sites_headers_where_its_scope_covers() {
    let mut page = html_page();
    page.child = Some(FakeChild {
        kind: "worker".into(),
        url: "https://shop.test/worker.js".into(),
        requests: vec![
            FakeRequest::new("https://shop.test/api", "Fetch"),
            FakeRequest::new("https://cdn.other.test/lib.js", "Script"),
        ],
    });
    let (chrome, r) = run(page, with_site).await;
    r.unwrap();
    let (_, api) = decision(&chrome, "c0");
    assert!(
        api["headers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|h| h["name"] == "Authorization")
    );
    let (_, cdn) = decision(&chrome, "c1");
    assert!(cdn.get("headers").is_none());
}

#[tokio::test]
async fn requests_with_huge_urls_are_failed_without_being_read() {
    // Larger than an event is ever parsed: failed by its request ID alone.
    let mut page = html_page();
    page.big_url = Some(200_000);
    let (chrome, r) = run(page, |_| {}).await;
    let r = r.unwrap();
    assert_eq!(decision(&chrome, "big").0, "Fetch.failRequest");
    assert_eq!(r.stats.blocked, 1);
    // Small enough to read, too long to be a URL the crawl keeps.
    let mut page = html_page();
    page.big_url = Some(5_000);
    let (chrome, r) = run(page, |_| {}).await;
    r.unwrap();
    assert_eq!(decision(&chrome, "big").0, "Fetch.failRequest");
}

#[tokio::test]
async fn a_later_navigation_robots_txt_disallows_keeps_the_page_as_it_was() {
    let mut page = html_page();
    page.later_navigation = Some("https://shop.test/private/next".into());
    let (chrome, r) = run(page, with_site).await;
    let r = r.unwrap();
    assert!(r.html.contains("Rendered"));
    let (m, nav) = decision(&chrome, "nav2");
    assert_eq!(m, "Fetch.failRequest");
    // Aborted, so the page stays as it was (a blocked navigation shows an error page), and
    // read right after.
    assert_eq!(nav["errorReason"], "Aborted");
    let calls = chrome.calls();
    let fail = calls
        .iter()
        .position(|c| c.method == "Fetch.failRequest" && c.params["requestId"] == "nav2")
        .unwrap();
    assert!(
        calls[fail..].iter().any(|c| c.method == "Runtime.evaluate"),
        "read after the navigation was stopped"
    );
    // One allowed by robots.txt goes on.
    let mut page = html_page();
    page.later_navigation = Some("https://shop.test/next".into());
    let (chrome, r) = run(page, with_site).await;
    r.unwrap();
    assert_eq!(decision(&chrome, "nav2").0, "Fetch.continueRequest");
}

#[tokio::test]
async fn a_flood_of_large_events_fails_the_page_on_bytes_before_count() {
    let mut page = html_page();
    page.requests = vec![FakeRequest::new("https://shop.test/app.js", "Script")];
    // 700 events of about 60 KB: under the count cap, over the 32 MiB byte cap.
    page.flood = 700;
    page.flood_bytes = 60_000;
    let (chrome, e, _) = fails(page, |_| {}).await;
    assert!(matches!(e, RenderError::Flooded), "{e}");
    assert!(disposed(&chrome));
}

#[tokio::test]
async fn only_web_pages_are_rendered() {
    let chrome = FakeChrome::start(html_page()).await;
    let base = Url::parse(&format!("ws://{}", chrome.addr)).unwrap();
    let cdp = Cdp::connect(&base, "unused", Duration::from_secs(5))
        .await
        .unwrap();
    for url in [
        "file:///etc/passwd",
        "chrome://settings",
        "javascript:alert(1)",
        "data:text/html,hi",
    ] {
        let opts = RenderOptions::new(
            Url::parse(url).unwrap(),
            "http://p:1".into(),
            "u".into(),
            "p".into(),
        );
        assert!(
            matches!(render(&cdp, &opts).await, Err(RenderError::Navigation(_))),
            "{url}"
        );
    }
    assert!(chrome.calls_to("Target.createBrowserContext").is_empty());
}

#[tokio::test]
async fn one_render_at_a_time_per_connection_and_a_dropped_render_still_cleans_up() {
    let mut page = html_page();
    page.hang_evaluate = true;
    let chrome = FakeChrome::start(page).await;
    let base = Url::parse(&format!("ws://{}", chrome.addr)).unwrap();
    let cdp = Cdp::connect(&base, "unused", Duration::from_secs(5))
        .await
        .unwrap();
    let opts = RenderOptions::new(
        Url::parse(PAGE).unwrap(),
        "http://p:1".into(),
        "u".into(),
        "p".into(),
    );
    let first = render(&cdp, &opts);
    let second = async {
        tokio::time::sleep(Duration::from_millis(200)).await;
        render(&cdp, &opts).await
    };
    // The first is dropped after a second (as a caller's own timeout would).
    let (first, second) = tokio::join!(tokio::time::timeout(Duration::from_secs(1), first), second);
    assert!(first.is_err(), "the first render was given up on");
    assert!(matches!(
        second,
        Err(RenderError::Setup(codoseo_render::cdp::CdpError::Busy))
    ));
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        disposed(&chrome),
        "the dropped render's context was disposed"
    );
    // And the connection is free again.
    assert!(cdp.exclusive().is_some());
}

#[tokio::test]
async fn a_request_with_a_large_body_is_read_without_it() {
    let mut page = html_page();
    page.post_body = Some(300_000);
    let (chrome, r) = run(page, |_| {}).await;
    let r = r.unwrap();
    assert_eq!(decision(&chrome, "post").0, "Fetch.continueRequest");
    assert_eq!(r.stats.blocked, 0);
}

#[tokio::test]
async fn a_child_attaching_as_the_render_ends_stays_paused() {
    let mut page = html_page();
    page.late_child = true;
    let (chrome, r) = run(page, |_| {}).await;
    r.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        calls_on(&chrome, "Runtime.runIfWaitingForDebugger", "LATE-SESSION"),
        0
    );
    assert!(disposed(&chrome));
}

/// Chromium refuses the answer to a request the page gave up on meanwhile (an aborted fetch, a
/// removed iframe) with "Invalid InterceptionId.": the page still renders.
#[tokio::test]
async fn requests_the_page_gave_up_on_are_no_error() {
    let mut page = html_page();
    page.requests = vec![
        FakeRequest::new("https://shop.test/app.js", "Script"),
        FakeRequest::new("https://ads.test/x.js", "Script"),
        // Blocked (images are skipped), but gone before the block: not counted.
        FakeRequest::new("https://shop.test/hero.jpg", "Image"),
    ];
    page.challenges = vec!["Proxy".into()];
    page.refuse_requests = Some("Invalid InterceptionId.".into());
    let (chrome, r) = run(page, |_| {}).await;
    let r = r.expect("rendered");
    assert!(r.html.contains("<h1>Hi</h1>"));
    assert_eq!(decision(&chrome, "r0").0, "Fetch.continueRequest");
    assert_eq!(decision(&chrome, "r2").0, "Fetch.failRequest");
    assert_eq!(r.stats.blocked, 0, "{:?}", r.stats);
    assert!(disposed(&chrome));
}

/// Any other refusal of an answer is still an error: only the two "already gone" ones are let
/// pass.
#[tokio::test]
async fn other_refusals_of_an_answer_are_errors() {
    let mut page = html_page();
    page.requests = vec![FakeRequest::new("https://shop.test/app.js", "Script")];
    page.refuse_requests = Some("Some other refusal.".into());
    let (_chrome, r) = run(page, |_| {}).await;
    assert!(
        matches!(
            r,
            Err(RenderError::Cdp(
                codoseo_render::cdp::CdpError::Protocol { .. }
            ))
        ),
        "{r:?}"
    );
}

/// A browser that can't set the render up is told from a page that failed.
#[tokio::test]
async fn a_browser_that_cant_set_up_the_render_is_a_setup_error() {
    for method in [
        "Target.createBrowserContext",
        "Target.createTarget",
        "Fetch.enable",
    ] {
        let page = FakePage {
            refuse: Some(method.into()),
            ..html_page()
        };
        let (_chrome, r) = run(page, |_| {}).await;
        assert!(matches!(r, Err(RenderError::Setup(_))), "{method}: {r:?}");
    }
}

/// The connection closing once the page is asked for is no setup error: the page may have
/// crashed the browser.
#[tokio::test]
async fn a_browser_lost_after_the_navigation_is_no_setup_error() {
    let page = FakePage {
        close_after_navigation: true,
        ..html_page()
    };
    let (_chrome, r) = run(page, |_| {}).await;
    assert!(
        matches!(
            r,
            Err(RenderError::Cdp(codoseo_render::cdp::CdpError::Closed))
        ),
        "{r:?}"
    );
}
