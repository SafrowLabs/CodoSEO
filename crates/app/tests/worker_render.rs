//! The rendered sample in the worker: off unless configured; queued after a monitored crawl by
//! plan; each page rendered (against a fake browser here), compared with the page as the
//! crawler fetches it, and stored; a browser that doesn't answer gives the page back uncounted;
//! a browser that can't set a render up gives it back counted on the page; a sample whose pages
//! keep crashing the renderer is stopped.

#[allow(dead_code)]
mod support;

use std::sync::Arc;

use codoseo::worker::render::{RenderSettings, RenderState, Step, render_once};
use codoseo::worker::{DEFAULT_MEMORY_BUDGET, WorkerSettings, worker_loop_once_with};
use codoseo_core::check::CheckId;
use codoseo_core::crawl::AddressPolicy;
use codoseo_store::crawl_queue::{CrawlQueue, CrawlTrigger};
use codoseo_store::jobs::JobQueue;
use codoseo_store::render::{self as store, PageStatus, SampleStatus};
use codoseo_testkit::SiteBuilder;
use codoseo_testkit::cdp::{FakeChrome, FakePage, FakeRequest};
use support::TestDb;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

fn settings_for(cdp: &str) -> RenderSettings {
    let token = "t".repeat(40);
    let vars = |k: &str| match k {
        "CODOSEO_RENDER_CDP_URL" => Some(cdp.to_owned()),
        "CODOSEO_RENDER_TOKEN" => Some(token.clone()),
        "CODOSEO_RENDER_PROXY" => Some("http://render-gw:3128".to_owned()),
        _ => None,
    };
    RenderSettings::from_vars(vars).unwrap().unwrap()
}

/// A crawled site of an account on `plan`, with five pages; returns the site and its crawl.
async fn crawled(
    db: &TestDb,
    plan: &str,
    render: Option<RenderSettings>,
    trigger: CrawlTrigger,
) -> (Uuid, Option<Uuid>) {
    let site = SiteBuilder::new()
        .html("/", "Home", &["/a", "/b", "/c", "/d"])
        .html("/a", "A", &["/"])
        .html("/b", "B", &["/"])
        .html("/c", "C", &["/"])
        .html("/d", "D", &["/"])
        .start()
        .await;
    let start = site.url("/");
    let account: Uuid =
        sqlx::query_scalar("INSERT INTO accounts (email, plan) VALUES ($1, $2::plan) RETURNING id")
            .bind(format!("{}@example.com", Uuid::new_v4().simple()))
            .bind(plan)
            .fetch_one(&db.pool)
            .await
            .unwrap();
    let site_id: Uuid = sqlx::query_scalar(
        "INSERT INTO sites (account_id, domain, start_url) VALUES ($1, $2, $3) RETURNING id",
    )
    .bind(account)
    .bind("example.test")
    .bind(start.as_str())
    .fetch_one(&db.pool)
    .await
    .unwrap();
    let crawl_queue = CrawlQueue::new(db.pool.clone());
    let job_queue = JobQueue::new(db.pool.clone());
    crawl_queue
        .enqueue(site_id, "example.test", trigger, 2, None, None)
        .await
        .unwrap();
    let settings = WorkerSettings {
        render: render.map(Arc::new),
        ..WorkerSettings::default()
    };
    assert!(
        worker_loop_once_with(
            &db.pool,
            &crawl_queue,
            &job_queue,
            "w",
            DEFAULT_MEMORY_BUDGET,
            AddressPolicy::AllowPrivate,
            &settings,
        )
        .await
        .unwrap()
    );
    // Keep the site's server up for the test's renders.
    std::mem::forget(site);
    let crawl: Option<Uuid> =
        sqlx::query_scalar("SELECT id FROM crawls WHERE site_id = $1 AND status = 'done'")
            .bind(site_id)
            .fetch_optional(&db.pool)
            .await
            .unwrap();
    (site_id, crawl)
}

async fn sample_count(db: &TestDb) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM render_samples")
        .fetch_one(&db.pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn with_the_feature_off_nothing_is_queued() {
    let db = TestDb::new().await;
    let (_, crawl) = crawled(&db, "pro", None, CrawlTrigger::Manual).await;
    assert!(crawl.is_some());
    assert_eq!(sample_count(&db).await, 0);
}

#[tokio::test]
async fn free_plans_and_no_signup_audits_get_no_sample() {
    let db = TestDb::new().await;
    let chrome = FakeChrome::start(FakePage::default()).await;
    let s = settings_for(&format!("ws://{}", chrome.addr));
    crawled(&db, "free", Some(s.clone()), CrawlTrigger::Manual).await;
    crawled(&db, "pro", Some(s), CrawlTrigger::Quick).await;
    assert_eq!(sample_count(&db).await, 0);
}

#[tokio::test]
async fn a_pro_crawl_is_sampled_and_each_page_rendered_and_compared() {
    let db = TestDb::new().await;
    let page = FakePage {
        html: "<html><head><title>Rendered by script</title></head><body><h1>Hi</h1></body></html>"
            .into(),
        ..FakePage::default()
    };
    let chrome = FakeChrome::start(page).await;
    let s = settings_for(&format!("ws://{}", chrome.addr));
    let (_, crawl) = crawled(&db, "pro", Some(s.clone()), CrawlTrigger::Manual).await;
    let sample = store::for_crawl(&db.pool, crawl.unwrap())
        .await
        .unwrap()
        .expect("a sample was queued");
    assert_eq!(sample.pages_total, 5);
    let mut state = RenderState::default();
    let stop = CancellationToken::new();
    for _ in 0..5 {
        let step = render_once(
            &mut state,
            &db.pool,
            "w",
            &s,
            None,
            AddressPolicy::AllowPrivate,
            &stop,
        )
        .await
        .unwrap();
        assert_eq!(step, Step::Rendered);
    }
    let step = render_once(
        &mut state,
        &db.pool,
        "w",
        &s,
        None,
        AddressPolicy::AllowPrivate,
        &stop,
    )
    .await
    .unwrap();
    assert_eq!(step, Step::Idle);
    let done = store::get(&db.pool, sample.id).await.unwrap().unwrap();
    assert_eq!(done.status, SampleStatus::Done);
    let pages = store::pages(&db.pool, sample.id).await.unwrap();
    assert!(
        pages.iter().all(|p| p.status == PageStatus::Done),
        "{pages:?}"
    );
    // The page as served has its own title; the "rendered" one (the fake's) another.
    assert!(pages[0].findings.contains(&CheckId::RenderTitleChanged));
    let result = pages[0].result.as_ref().unwrap();
    assert_eq!(result["rendered"]["title"], "Rendered by script");
    assert!(result["raw"]["title"].as_str().is_some());
    // Every page ran in a context of its own, through the gateway's proxy, disposed after.
    assert_eq!(chrome.calls_to("Target.createBrowserContext").len(), 5);
    assert_eq!(chrome.calls_to("Target.disposeBrowserContext").len(), 5);
    assert!(
        chrome
            .calls_to("Target.createBrowserContext")
            .iter()
            .all(|c| c["proxyServer"] == "http://render-gw:3128")
    );
    // And each was preceded by the liveness probe.
    assert_eq!(chrome.calls_to("Browser.getVersion").len(), 5);
}

#[tokio::test]
async fn a_browser_that_does_not_answer_gives_the_page_back() {
    let db = TestDb::new().await;
    let chrome = FakeChrome::start(FakePage::default()).await;
    let s = settings_for(&format!("ws://{}", chrome.addr));
    let (_, crawl) = crawled(&db, "lite", Some(s), CrawlTrigger::Manual).await;
    let sample = store::for_crawl(&db.pool, crawl.unwrap())
        .await
        .unwrap()
        .unwrap();
    // Nothing listens there. However long the outage, no page is counted or failed for it.
    let down = settings_for("ws://127.0.0.1:9");
    for _ in 0..5 {
        let step = render_once(
            &mut RenderState::default(),
            &db.pool,
            "w",
            &down,
            None,
            AddressPolicy::AllowPrivate,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(step, Step::Unavailable);
    }
    let pages = store::pages(&db.pool, sample.id).await.unwrap();
    assert!(
        pages
            .iter()
            .all(|p| p.status == PageStatus::Queued && p.attempt == 0),
        "{pages:?}"
    );
    assert!(
        unavailable_counts(&db, sample.id)
            .await
            .iter()
            .all(|c| *c == 0)
    );
}

/// Each page's count of renders the renderer was unavailable for.
async fn unavailable_counts(db: &TestDb, sample: Uuid) -> Vec<i16> {
    sqlx::query_scalar("SELECT unavailable FROM render_pages WHERE sample_id = $1 ORDER BY n")
        .bind(sample)
        .fetch_all(&db.pool)
        .await
        .unwrap()
}

async fn lockups(db: &TestDb, sample: Uuid) -> i16 {
    sqlx::query_scalar("SELECT lockups FROM render_samples WHERE id = $1")
        .bind(sample)
        .fetch_one(&db.pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_sample_whose_pages_keep_crashing_the_renderer_is_stopped() {
    let db = TestDb::new().await;
    let chrome = FakeChrome::start(FakePage {
        crash: true,
        ..FakePage::default()
    })
    .await;
    let s = settings_for(&format!("ws://{}", chrome.addr));
    let (_, crawl) = crawled(&db, "pro", Some(s.clone()), CrawlTrigger::Manual).await;
    let sample = store::for_crawl(&db.pool, crawl.unwrap())
        .await
        .unwrap()
        .unwrap();
    let mut state = RenderState::default();
    let stop = CancellationToken::new();
    let mut rendered = 0;
    loop {
        let step = render_once(
            &mut state,
            &db.pool,
            "w",
            &s,
            None,
            AddressPolicy::AllowPrivate,
            &stop,
        )
        .await
        .unwrap();
        match step {
            Step::Idle => break,
            _ => rendered += 1,
        }
        assert!(rendered <= 5);
    }
    assert_eq!(rendered, 3, "three crashes, then the rest is skipped");
    let s = store::get(&db.pool, sample.id).await.unwrap().unwrap();
    assert_eq!(s.status, SampleStatus::Failed);
    assert_eq!(s.failure_reason.as_deref(), Some(store::STOPPED_REASON));
    let pages = store::pages(&db.pool, sample.id).await.unwrap();
    let failed: Vec<_> = pages
        .iter()
        .filter(|p| p.status == PageStatus::Failed)
        .collect();
    assert_eq!(failed.len(), 3);
    assert_eq!(
        failed[0].error.as_deref(),
        Some("The page crashed the renderer")
    );
    assert_eq!(
        pages
            .iter()
            .filter(|p| p.status == PageStatus::Skipped)
            .count(),
        2
    );
}

async fn turn(
    state: &mut RenderState,
    db: &TestDb,
    s: &RenderSettings,
    stop: &CancellationToken,
) -> Step {
    render_once(
        state,
        &db.pool,
        "w",
        s,
        None,
        AddressPolicy::AllowPrivate,
        stop,
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn a_proxy_that_is_down_gives_pages_back_then_fails_them_after_a_few_tries() {
    let db = TestDb::new().await;
    let chrome = FakeChrome::start(FakePage {
        nav_error: Some("net::ERR_PROXY_CONNECTION_FAILED".into()),
        ..FakePage::default()
    })
    .await;
    let s = settings_for(&format!("ws://{}", chrome.addr));
    let (_, crawl) = crawled(&db, "pro", Some(s.clone()), CrawlTrigger::Manual).await;
    let sample = store::for_crawl(&db.pool, crawl.unwrap())
        .await
        .unwrap()
        .unwrap();
    let stop = CancellationToken::new();
    // Twice back to the queue, counted on the page: each turn as a new worker (or a restarted
    // one) would take it, with nothing kept in memory.
    for tries in 1..=2 {
        assert_eq!(
            turn(&mut RenderState::default(), &db, &s, &stop).await,
            Step::Unavailable
        );
        let pages = store::pages(&db.pool, sample.id).await.unwrap();
        assert!(
            pages
                .iter()
                .all(|p| p.status == PageStatus::Queued && p.attempt == 0),
            "{pages:?}"
        );
        assert_eq!(unavailable_counts(&db, sample.id).await[0], tries);
    }
    // The third time, the page is stored as failed rather than tried forever, and the loop
    // doesn't back off further for it.
    assert_eq!(
        turn(&mut RenderState::default(), &db, &s, &stop).await,
        Step::Rendered
    );
    let pages = store::pages(&db.pool, sample.id).await.unwrap();
    assert_eq!(pages[0].status, PageStatus::Failed);
    assert_eq!(
        pages[0].error.as_deref(),
        Some("The renderer was unavailable each time this page was tried")
    );
    assert!(pages[1..].iter().all(|p| p.status == PageStatus::Queued));
}

#[tokio::test]
async fn a_page_that_takes_too_long_in_all_fails_and_counts_toward_the_breaker() {
    let db = TestDb::new().await;
    let chrome = FakeChrome::start(FakePage {
        hang_evaluate: true,
        ..FakePage::default()
    })
    .await;
    let mut s = settings_for(&format!("ws://{}", chrome.addr));
    s.page_deadline = std::time::Duration::from_secs(2);
    let (_, crawl) = crawled(&db, "pro", Some(s.clone()), CrawlTrigger::Manual).await;
    let sample = store::for_crawl(&db.pool, crawl.unwrap())
        .await
        .unwrap()
        .unwrap();
    let started = std::time::Instant::now();
    turn(
        &mut RenderState::default(),
        &db,
        &s,
        &CancellationToken::new(),
    )
    .await;
    assert!(started.elapsed() < std::time::Duration::from_secs(6));
    let pages = store::pages(&db.pool, sample.id).await.unwrap();
    assert_eq!(pages[0].status, PageStatus::Failed);
    assert_eq!(
        pages[0].error.as_deref(),
        Some("The page took too long to fetch and render")
    );
    assert_eq!(lockups(&db, sample.id).await, 1);
}

/// Chromium refuses the answer to a request the page gave up on meanwhile: the page still
/// renders, and nothing is counted against it.
#[tokio::test]
async fn requests_the_page_gave_up_on_still_render() {
    let db = TestDb::new().await;
    let chrome = FakeChrome::start(FakePage {
        html: "<html><head><title>T</title></head><body><h1>Hi</h1></body></html>".into(),
        requests: vec![
            FakeRequest::new("http://example.test/app.js", "Script"),
            FakeRequest::new("http://elsewhere.test/x.js", "Script"),
        ],
        refuse_requests: Some("Invalid InterceptionId.".into()),
        ..FakePage::default()
    })
    .await;
    let s = settings_for(&format!("ws://{}", chrome.addr));
    let (_, crawl) = crawled(&db, "pro", Some(s.clone()), CrawlTrigger::Manual).await;
    let sample = store::for_crawl(&db.pool, crawl.unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        turn(
            &mut RenderState::default(),
            &db,
            &s,
            &CancellationToken::new()
        )
        .await,
        Step::Rendered
    );
    let pages = store::pages(&db.pool, sample.id).await.unwrap();
    assert_eq!(pages[0].status, PageStatus::Done, "{pages:?}");
    assert_eq!(unavailable_counts(&db, sample.id).await[0], 0);
    assert_eq!(lockups(&db, sample.id).await, 0);
}

/// The browser going away once the page was asked for may be the page's doing (it can crash
/// the browser): the page fails and counts toward the breaker, never given back.
#[tokio::test]
async fn losing_the_browser_after_the_navigation_is_a_lockup() {
    let db = TestDb::new().await;
    let chrome = FakeChrome::start(FakePage {
        close_after_navigation: true,
        ..FakePage::default()
    })
    .await;
    let s = settings_for(&format!("ws://{}", chrome.addr));
    let (_, crawl) = crawled(&db, "pro", Some(s.clone()), CrawlTrigger::Manual).await;
    let sample = store::for_crawl(&db.pool, crawl.unwrap())
        .await
        .unwrap()
        .unwrap();
    // The connection is gone, so the loop waits for the browser before the next page.
    assert_eq!(
        turn(
            &mut RenderState::default(),
            &db,
            &s,
            &CancellationToken::new()
        )
        .await,
        Step::Unavailable
    );
    let pages = store::pages(&db.pool, sample.id).await.unwrap();
    assert_eq!(pages[0].status, PageStatus::Failed);
    assert_eq!(
        pages[0].error.as_deref(),
        Some("The browser closed while rendering the page")
    );
    assert_eq!(unavailable_counts(&db, sample.id).await[0], 0);
    assert_eq!(lockups(&db, sample.id).await, 1);
}

/// A browser that answers its probe but can't set the render up gives the page back, counted
/// on the page.
#[tokio::test]
async fn a_browser_that_cant_set_up_the_render_gives_the_page_back_counted() {
    let db = TestDb::new().await;
    let chrome = FakeChrome::start(FakePage {
        refuse: Some("Target.createTarget".into()),
        ..FakePage::default()
    })
    .await;
    let s = settings_for(&format!("ws://{}", chrome.addr));
    let (_, crawl) = crawled(&db, "pro", Some(s.clone()), CrawlTrigger::Manual).await;
    let sample = store::for_crawl(&db.pool, crawl.unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        turn(
            &mut RenderState::default(),
            &db,
            &s,
            &CancellationToken::new()
        )
        .await,
        Step::Unavailable
    );
    let pages = store::pages(&db.pool, sample.id).await.unwrap();
    assert_eq!(pages[0].status, PageStatus::Queued);
    assert_eq!(unavailable_counts(&db, sample.id).await[0], 1);
    assert_eq!(lockups(&db, sample.id).await, 0);
}

#[tokio::test]
async fn a_downgraded_plan_stops_its_sample() {
    let db = TestDb::new().await;
    let chrome = FakeChrome::start(FakePage::default()).await;
    let s = settings_for(&format!("ws://{}", chrome.addr));
    let (site, crawl) = crawled(&db, "pro", Some(s.clone()), CrawlTrigger::Manual).await;
    sqlx::query(
        "UPDATE accounts SET plan = 'free' WHERE id = (SELECT account_id FROM sites WHERE id = $1)",
    )
    .bind(site)
    .execute(&db.pool)
    .await
    .unwrap();
    let mut state = RenderState::default();
    let stop = CancellationToken::new();
    turn(&mut state, &db, &s, &stop).await;
    assert_eq!(turn(&mut state, &db, &s, &stop).await, Step::Idle);
    let sample = store::for_crawl(&db.pool, crawl.unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(sample.failure_reason.as_deref(), Some(store::PLAN_REASON));
    let pages = store::pages(&db.pool, sample.id).await.unwrap();
    assert!(pages.iter().all(|p| p.status == PageStatus::Skipped));
    // Nothing was rendered.
    assert!(chrome.calls_to("Target.createBrowserContext").is_empty());
}

#[tokio::test]
async fn a_shutdown_mid_render_gives_the_page_back() {
    let db = TestDb::new().await;
    let chrome = FakeChrome::start(FakePage {
        hang_evaluate: true,
        ..FakePage::default()
    })
    .await;
    let s = settings_for(&format!("ws://{}", chrome.addr));
    let (_, crawl) = crawled(&db, "pro", Some(s.clone()), CrawlTrigger::Manual).await;
    let sample = store::for_crawl(&db.pool, crawl.unwrap())
        .await
        .unwrap()
        .unwrap();
    let stop = CancellationToken::new();
    let cancel = stop.clone();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        cancel.cancel();
    });
    assert_eq!(
        turn(&mut RenderState::default(), &db, &s, &stop).await,
        Step::Dropped
    );
    let pages = store::pages(&db.pool, sample.id).await.unwrap();
    assert!(
        pages
            .iter()
            .all(|p| p.status == PageStatus::Queued && p.attempt == 0),
        "{pages:?}"
    );
}

/// A navigation the gateway's proxy failed: Chromium says `ERR_TUNNEL_CONNECTION_FAILED` for
/// all of them, so the worker asks the gateway what it saw of the page.
async fn tunnel_failed(report: Option<serde_json::Value>) -> (TestDb, Uuid, Step) {
    let db = TestDb::new().await;
    let chrome = FakeChrome::start(FakePage {
        nav_error: Some("net::ERR_TUNNEL_CONNECTION_FAILED".into()),
        report,
        ..FakePage::default()
    })
    .await;
    let s = settings_for(&format!("ws://{}", chrome.addr));
    let (_, crawl) = crawled(&db, "pro", Some(s.clone()), CrawlTrigger::Manual).await;
    let sample = store::for_crawl(&db.pool, crawl.unwrap())
        .await
        .unwrap()
        .unwrap();
    let step = turn(
        &mut RenderState::default(),
        &db,
        &s,
        &CancellationToken::new(),
    )
    .await;
    // Every report question names this page's credential.
    let asked: Vec<String> = chrome
        .heads()
        .into_iter()
        .filter(|h| h.starts_with("GET /render/pages/"))
        .collect();
    assert!(
        asked
            .iter()
            .all(|h| h.contains(&format!("/render/pages/{}-1-0.", sample.id.simple()))),
        "{asked:?}"
    );
    (db, sample.id, step)
}

#[tokio::test]
async fn a_navigation_the_gateway_refused_is_the_pages_failure() {
    let (db, sample, step) = tunnel_failed(Some(
        serde_json::json!({ "refused": 1, "unreachable": 0, "timed_out": 0, "busy": 0 }),
    ))
    .await;
    assert_eq!(step, Step::Rendered);
    let pages = store::pages(&db.pool, sample).await.unwrap();
    assert_eq!(pages[0].status, PageStatus::Failed);
    assert_eq!(
        pages[0].error.as_deref(),
        Some("The page leads to an address the renderer doesn't reach")
    );
    assert_eq!(unavailable_counts(&db, sample).await[0], 0);
    assert_eq!(lockups(&db, sample).await, 0);
}

#[tokio::test]
async fn a_dead_server_behind_the_gateway_is_a_lockup() {
    let (db, sample, _) = tunnel_failed(Some(
        serde_json::json!({ "refused": 0, "unreachable": 0, "timed_out": 1, "busy": 0 }),
    ))
    .await;
    let pages = store::pages(&db.pool, sample).await.unwrap();
    assert_eq!(pages[0].status, PageStatus::Failed);
    assert_eq!(
        pages[0].error.as_deref(),
        Some("The page's server did not answer in time")
    );
    assert_eq!(lockups(&db, sample).await, 1);
}

#[tokio::test]
async fn a_tunnel_failure_the_gateway_cant_explain_gives_the_page_back() {
    // Nothing seen for the page, and a gateway that can't answer at all.
    for report in [
        Some(serde_json::json!({ "refused": 0, "unreachable": 0, "timed_out": 0, "busy": 1 })),
        None,
    ] {
        let (db, sample, step) = tunnel_failed(report).await;
        assert_eq!(step, Step::Unavailable);
        let pages = store::pages(&db.pool, sample).await.unwrap();
        assert_eq!(pages[0].status, PageStatus::Queued);
        assert_eq!(unavailable_counts(&db, sample).await[0], 1);
    }
}

fn recycles(chrome: &FakeChrome) -> usize {
    chrome
        .heads()
        .iter()
        .filter(|h| h.starts_with("POST /render/recycle "))
        .count()
}

/// The worker asks for a fresh browser before every page: the browser is shared by every
/// worker, so none of them knows what the last page in it was.
#[tokio::test]
async fn the_browser_is_recycled_before_every_page() {
    let db = TestDb::new().await;
    let chrome = FakeChrome::start(FakePage::default()).await;
    let s = settings_for(&format!("ws://{}", chrome.addr));
    let stop = CancellationToken::new();
    crawled(&db, "pro", Some(s.clone()), CrawlTrigger::Manual).await;
    crawled(&db, "pro", Some(s.clone()), CrawlTrigger::Manual).await;
    let mut state = RenderState::default();
    let mut rendered = 0;
    while turn(&mut state, &db, &s, &stop).await == Step::Rendered {
        rendered += 1;
        assert_eq!(recycles(&chrome), rendered);
    }
    assert_eq!(rendered, 10);
    // A second worker (its own state) still asks before its page.
    crawled(&db, "pro", Some(s.clone()), CrawlTrigger::Manual).await;
    assert_eq!(
        turn(&mut RenderState::default(), &db, &s, &stop).await,
        Step::Rendered
    );
    assert_eq!(recycles(&chrome), 11);
}

#[tokio::test]
async fn no_fresh_browser_gives_the_page_back_uncounted() {
    let db = TestDb::new().await;
    let chrome = FakeChrome::start(FakePage {
        refuse_recycle: true,
        ..FakePage::default()
    })
    .await;
    let s = settings_for(&format!("ws://{}", chrome.addr));
    let (_, crawl) = crawled(&db, "pro", Some(s.clone()), CrawlTrigger::Manual).await;
    let sample = store::for_crawl(&db.pool, crawl.unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        turn(
            &mut RenderState::default(),
            &db,
            &s,
            &CancellationToken::new()
        )
        .await,
        Step::Unavailable
    );
    let pages = store::pages(&db.pool, sample.id).await.unwrap();
    assert!(pages.iter().all(|p| p.status == PageStatus::Queued));
    assert_eq!(unavailable_counts(&db, sample.id).await[0], 0);
    // Nothing was rendered in the browser that could not be made fresh.
    assert!(chrome.calls_to("Target.createBrowserContext").is_empty());
}

/// The gateway's resolver failing (its known-good name too) while the page's names were looked
/// up: the page goes back, counted, but the loop does not back off for everyone, and it counts
/// toward the sample's breaker, so a hostile sample can't pause rendering again and again.
#[tokio::test]
async fn a_lookup_failure_the_gateway_reports_does_not_pause_everyone() {
    let (db, sample, step) = tunnel_failed(Some(
        serde_json::json!({ "refused": 0, "unreachable": 0, "timed_out": 0, "busy": 0, "lookup_failed": 1 }),
    ))
    .await;
    assert_eq!(step, Step::Rendered);
    let pages = store::pages(&db.pool, sample).await.unwrap();
    assert_eq!(pages[0].status, PageStatus::Queued);
    assert_eq!(unavailable_counts(&db, sample).await[0], 1);
    assert_eq!(lockups(&db, sample).await, 1);
}
