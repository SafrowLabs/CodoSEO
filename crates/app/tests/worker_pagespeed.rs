//! Page speed in the worker, against a stand-in for the PageSpeed Insights API that answers with
//! recorded-shape JSON (no test calls Google): off without a key; queued after a monitored
//! crawl by plan (Free the home page on mobile, Lite 5 pages, Pro 10 on mobile and desktop);
//! never for a no-signup audit; a test reused within 24 hours; the install's and the account's
//! daily budgets; 429 retried; the key never in an error; the summary score kept apart from
//! the health score; and alerts only when two tests in a row agree.

#[allow(dead_code)]
mod support;

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::get;
use codoseo::worker::pagespeed::{ACCOUNT_FULL, INSTALL_FULL, PsiSettings, psi_once};
use codoseo::worker::{DEFAULT_MEMORY_BUDGET, WorkerSettings, worker_loop_once_with};
use codoseo_core::crawl::AddressPolicy;
use codoseo_store::crawl_queue::{CrawlQueue, CrawlTrigger};
use codoseo_store::jobs::JobQueue;
use codoseo_store::pagespeed as store;
use codoseo_testkit::{SiteBuilder, TestServer, psi};
use support::TestDb;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

/// The query strings of the calls made, in order.
type Calls = Arc<Mutex<Vec<Vec<(String, String)>>>>;

/// The stand-in API: answers from a queue of (status, body), then with the default; counts
/// calls and keeps the query strings.
#[derive(Clone)]
struct FakePsi {
    answers: Arc<Mutex<VecDeque<(u16, String)>>>,
    default: Arc<Mutex<String>>,
    calls: Calls,
}

impl FakePsi {
    fn new() -> FakePsi {
        FakePsi {
            answers: Arc::new(Mutex::new(VecDeque::new())),
            default: Arc::new(Mutex::new(psi::MOBILE.to_owned())),
            calls: Arc::new(Mutex::new(Vec::new())),
        }
    }
    fn calls(&self) -> usize {
        self.calls.lock().unwrap().len()
    }
    fn push(&self, status: u16, body: &str) {
        self.answers
            .lock()
            .unwrap()
            .push_back((status, body.to_owned()));
    }
    fn set_default(&self, body: &str) {
        *self.default.lock().unwrap() = body.to_owned();
    }
}

async fn answer(
    State(fake): State<FakePsi>,
    Query(q): Query<Vec<(String, String)>>,
) -> impl IntoResponse {
    fake.calls.lock().unwrap().push(q);
    let (status, body) = fake
        .answers
        .lock()
        .unwrap()
        .pop_front()
        .unwrap_or_else(|| (200, fake.default.lock().unwrap().clone()));
    (StatusCode::from_u16(status).unwrap(), body)
}

async fn fake_psi() -> (FakePsi, PsiSettings) {
    let fake = FakePsi::new();
    let server = TestServer::start(
        Router::new()
            .route("/runPagespeed", get(answer))
            .with_state(fake.clone()),
    )
    .await;
    let mut settings = PsiSettings::with_key("test-key-123");
    settings.endpoint = server.url("/runPagespeed");
    settings.retry_pause = Duration::from_millis(10);
    settings.timeout = Duration::from_secs(5);
    (fake, settings)
}

/// A site of 12 pages in three sections, owned by an account on `plan` (or by nobody).
async fn new_site(db: &TestDb, plan: Option<&str>) -> (Uuid, Option<Uuid>) {
    let mut links: Vec<String> = Vec::new();
    let mut b = SiteBuilder::new();
    for i in 0..4 {
        for sec in ["blog", "docs", "shop"] {
            links.push(format!("/{sec}/{i}"));
        }
    }
    let refs: Vec<&str> = links.iter().map(String::as_str).collect();
    b = b.html("/", "Home", &refs);
    for l in &links {
        b = b.html(l, l, &["/"]);
    }
    let server = b.start().await;
    let start = server.url("/");
    std::mem::forget(server);
    let account: Option<Uuid> = match plan {
        Some(plan) => Some(
            sqlx::query_scalar(
                "INSERT INTO accounts (email, plan) VALUES ($1, $2::plan) RETURNING id",
            )
            .bind(format!("{}@example.com", Uuid::new_v4().simple()))
            .bind(plan)
            .fetch_one(&db.pool)
            .await
            .unwrap(),
        ),
        None => None,
    };
    let site_id: Uuid = sqlx::query_scalar(
        "INSERT INTO sites (account_id, domain, start_url) VALUES ($1, $2, $3) RETURNING id",
    )
    .bind(account)
    .bind("example.test")
    .bind(start.as_str())
    .fetch_one(&db.pool)
    .await
    .unwrap();
    (site_id, account)
}

/// Crawls `site` once with `psi` and returns the crawl.
async fn crawl(db: &TestDb, site: Uuid, psi: Option<&PsiSettings>, trigger: CrawlTrigger) -> Uuid {
    let crawl_queue = CrawlQueue::new(db.pool.clone());
    let job_queue = JobQueue::new(db.pool.clone());
    let id = crawl_queue
        .enqueue(site, "example.test", trigger, 2, None, None)
        .await
        .unwrap();
    let settings = WorkerSettings {
        psi: psi.cloned().map(Arc::new),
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
    let status: String = sqlx::query_scalar("SELECT status::text FROM crawls WHERE id = $1")
        .bind(id)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(status, "done");
    id
}

/// Runs the page speed loop until nothing is queued.
async fn drain(db: &TestDb, settings: &PsiSettings) {
    let client = codoseo::worker::pagespeed::client(settings);
    let stop = CancellationToken::new();
    for _ in 0..100 {
        if !psi_once(&db.pool, &client, "w", settings, &stop)
            .await
            .unwrap()
        {
            return;
        }
    }
    panic!("the queue never emptied");
}

async fn tests_of(db: &TestDb, crawl: Uuid) -> Vec<store::StoredTest> {
    let run = store::run_for_crawl(&db.pool, crawl)
        .await
        .unwrap()
        .expect("a run");
    store::tests(&db.pool, run.id).await.unwrap()
}

async fn run_count(db: &TestDb) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM psi_runs")
        .fetch_one(&db.pool)
        .await
        .unwrap()
}

/// Makes every stored test look `hours` older, as if Google ran it then.
async fn age_tests(db: &TestDb, hours: i32) {
    sqlx::query(
        "UPDATE psi_results SET fetched_at = fetched_at - make_interval(hours => $1) \
         WHERE fetched_at IS NOT NULL",
    )
    .bind(hours)
    .execute(&db.pool)
    .await
    .unwrap();
}

#[tokio::test]
async fn without_a_key_nothing_is_queued() {
    let db = TestDb::new().await;
    let (site, _) = new_site(&db, Some("pro")).await;
    crawl(&db, site, None, CrawlTrigger::Manual).await;
    assert_eq!(run_count(&db).await, 0);
}

#[tokio::test]
async fn no_signup_audits_are_never_tested() {
    let db = TestDb::new().await;
    let (_, settings) = fake_psi().await;
    // The unsigned free audit: a site no account owns, crawled as a quick audit.
    let (anon, _) = new_site(&db, None).await;
    crawl(&db, anon, Some(&settings), CrawlTrigger::Quick).await;
    // Even an owned site's quick crawl.
    let (owned, _) = new_site(&db, Some("pro")).await;
    crawl(&db, owned, Some(&settings), CrawlTrigger::Quick).await;
    assert_eq!(run_count(&db).await, 0);
}

#[tokio::test]
async fn plans_get_their_pages_and_devices() {
    let db = TestDb::new().await;
    let (_, settings) = fake_psi().await;
    for (plan, pages, desktop) in [("free", 1, false), ("lite", 5, false), ("pro", 10, true)] {
        let (site, _) = new_site(&db, Some(plan)).await;
        let c = crawl(&db, site, Some(&settings), CrawlTrigger::Manual).await;
        let tests = tests_of(&db, c).await;
        let mobile: Vec<&store::StoredTest> = tests
            .iter()
            .filter(|t| t.strategy == codoseo_core::pagespeed::Strategy::Mobile)
            .collect();
        assert_eq!(mobile.len(), pages, "{plan}");
        assert_eq!(
            tests.len(),
            if desktop { pages * 2 } else { pages },
            "{plan}"
        );
        // The home page first.
        assert!(mobile[0].url.ends_with('/') && mobile[0].n == 1, "{plan}");
        assert_eq!(url::Url::parse(&mobile[0].url).unwrap().path(), "/");
    }
}

#[tokio::test]
async fn a_run_is_tested_scored_and_kept_apart_from_the_health_score() {
    let db = TestDb::new().await;
    let (fake, settings) = fake_psi().await;
    let (site, _) = new_site(&db, Some("lite")).await;
    let c = crawl(&db, site, Some(&settings), CrawlTrigger::Manual).await;
    let health_before: Option<i16> =
        sqlx::query_scalar("SELECT health_score FROM crawls WHERE id = $1")
            .bind(c)
            .fetch_one(&db.pool)
            .await
            .unwrap();
    drain(&db, &settings).await;
    assert_eq!(fake.calls(), 5);
    // Every call asks for the four categories on mobile, with the key.
    let q = fake.calls.lock().unwrap()[0].clone();
    let cats: Vec<&str> = q
        .iter()
        .filter(|(k, _)| k == "category")
        .map(|(_, v)| v.as_str())
        .collect();
    assert_eq!(
        cats,
        ["performance", "accessibility", "best-practices", "seo"]
    );
    assert!(q.contains(&("strategy".to_owned(), "mobile".to_owned())));
    assert!(q.contains(&("key".to_owned(), "test-key-123".to_owned())));

    let tests = tests_of(&db, c).await;
    assert!(tests.iter().all(|t| t.status == "done" && !t.reused));
    let r = tests[0].result.as_ref().unwrap();
    assert_eq!(r.scores.performance, Some(72));
    assert_eq!(r.opportunities.len(), 4);
    assert!(r.field_url.is_some() && r.field_origin.is_some());
    let run = store::run_for_crawl(&db.pool, c).await.unwrap().unwrap();
    assert_eq!(run.status, "done");
    assert_eq!(run.score, Some(72));
    let (speed, health_after): (Option<i16>, Option<i16>) =
        sqlx::query_as("SELECT speed_score, health_score FROM crawls WHERE id = $1")
            .bind(c)
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(speed, Some(72));
    assert_eq!(health_after, health_before);
    // A first run has nothing to compare with: no alert.
    let changes: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM changes WHERE crawl_id = $1 AND kind::text LIKE 'speed_%'",
    )
    .bind(c)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(changes, 0);
}

#[tokio::test]
async fn a_test_under_24_hours_old_is_reused() {
    let db = TestDb::new().await;
    let (fake, settings) = fake_psi().await;
    let (site, _) = new_site(&db, Some("free")).await;
    crawl(&db, site, Some(&settings), CrawlTrigger::Manual).await;
    drain(&db, &settings).await;
    assert_eq!(fake.calls(), 1);
    // A manual crawl soon after spends nothing.
    let second = crawl(&db, site, Some(&settings), CrawlTrigger::Manual).await;
    drain(&db, &settings).await;
    assert_eq!(fake.calls(), 1);
    let tests = tests_of(&db, second).await;
    assert!(tests[0].reused);
    assert_eq!(tests[0].status, "done");
    // A day later it is tested again.
    age_tests(&db, 25).await;
    let third = crawl(&db, site, Some(&settings), CrawlTrigger::Manual).await;
    drain(&db, &settings).await;
    assert_eq!(fake.calls(), 2);
    assert!(!tests_of(&db, third).await[0].reused);
}

#[tokio::test]
async fn the_daily_budgets_stop_calls_plainly() {
    let db = TestDb::new().await;
    let (fake, mut settings) = fake_psi().await;
    settings.account_daily = 2;
    let (site, account) = new_site(&db, Some("lite")).await;
    let c = crawl(&db, site, Some(&settings), CrawlTrigger::Manual).await;
    drain(&db, &settings).await;
    assert_eq!(fake.calls(), 2);
    let tests = tests_of(&db, c).await;
    assert_eq!(tests.iter().filter(|t| t.status == "done").count(), 2);
    let failed: Vec<&store::StoredTest> = tests.iter().filter(|t| t.status == "failed").collect();
    assert_eq!(failed.len(), 3);
    assert_eq!(failed[0].error.as_deref(), Some(ACCOUNT_FULL));
    // The run still closes, scored on what was tested.
    let run = store::run_for_crawl(&db.pool, c).await.unwrap().unwrap();
    assert_eq!(run.status, "done");
    assert_eq!(run.score, Some(72));
    assert_eq!(
        store::usage_today(&db.pool, account.unwrap())
            .await
            .unwrap(),
        (2, 2)
    );

    // The install's budget covers every account.
    let (other, _) = new_site(&db, Some("lite")).await;
    settings.account_daily = 100;
    settings.install_daily = 3;
    let c = crawl(&db, other, Some(&settings), CrawlTrigger::Manual).await;
    drain(&db, &settings).await;
    assert_eq!(fake.calls(), 3);
    let tests = tests_of(&db, c).await;
    assert_eq!(tests.iter().filter(|t| t.status == "done").count(), 1);
    assert!(
        tests
            .iter()
            .filter(|t| t.status == "failed")
            .all(|t| t.error.as_deref() == Some(INSTALL_FULL))
    );
}

#[tokio::test]
async fn a_429_is_retried_and_each_try_counted() {
    let db = TestDb::new().await;
    let (fake, settings) = fake_psi().await;
    fake.push(429, psi::QUOTA_ERROR);
    fake.push(503, "");
    let (site, account) = new_site(&db, Some("free")).await;
    let c = crawl(&db, site, Some(&settings), CrawlTrigger::Manual).await;
    drain(&db, &settings).await;
    assert_eq!(fake.calls(), 3);
    assert_eq!(tests_of(&db, c).await[0].status, "done");
    assert_eq!(
        store::usage_today(&db.pool, account.unwrap())
            .await
            .unwrap()
            .1,
        3
    );
}

#[tokio::test]
async fn failures_are_plain_and_never_carry_the_key() {
    let db = TestDb::new().await;
    let (fake, settings) = fake_psi().await;
    fake.push(
        400,
        r#"{"error":{"code":400,"message":"Lighthouse returned error: FAILED_DOCUMENT_REQUEST. key=test-key-123"}}"#,
    );
    let (site, _) = new_site(&db, Some("free")).await;
    let c = crawl(&db, site, Some(&settings), CrawlTrigger::Manual).await;
    drain(&db, &settings).await;
    let t = &tests_of(&db, c).await[0];
    assert_eq!(t.status, "failed");
    let e = t.error.as_deref().unwrap();
    assert!(
        e.starts_with("PageSpeed Insights could not test the page: Lighthouse returned error"),
        "{e}"
    );
    assert!(!e.contains("test-key-123"), "{e}");

    // A 200 whose Lighthouse run failed.
    fake.set_default(psi::RUNTIME_ERROR);
    age_tests(&db, 25).await;
    let c = crawl(&db, site, Some(&settings), CrawlTrigger::Manual).await;
    drain(&db, &settings).await;
    let t = &tests_of(&db, c).await[0];
    assert!(
        t.error
            .as_deref()
            .unwrap()
            .starts_with("Lighthouse could not test the page")
    );
}

async fn speed_changes(db: &TestDb, crawl: Uuid) -> Vec<(String, String, String)> {
    sqlx::query_as(
        "SELECT kind::text, before_value, after_value FROM changes \
         WHERE crawl_id = $1 AND kind::text LIKE 'speed_%' ORDER BY id",
    )
    .bind(crawl)
    .fetch_all(&db.pool)
    .await
    .unwrap()
}

async fn alert_jobs(db: &TestDb, crawl: Uuid) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM jobs WHERE kind = 'send_alert' AND payload->>'crawl_id' = $1",
    )
    .bind(crawl.to_string())
    .fetch_one(&db.pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn an_alert_needs_two_tests_in_a_row_that_agree() {
    let db = TestDb::new().await;
    let (fake, settings) = fake_psi().await;
    let (site, _) = new_site(&db, Some("free")).await;

    // Passing: lab LCP 2 s, Performance 90.
    fake.set_default(&psi::lab_only(0.9, 2000.0));
    crawl(&db, site, Some(&settings), CrawlTrigger::Manual).await;
    drain(&db, &settings).await;

    // One bad test: lab noise until another agrees.
    age_tests(&db, 25).await;
    fake.set_default(&psi::lab_only(0.6, 5000.0));
    let second = crawl(&db, site, Some(&settings), CrawlTrigger::Manual).await;
    drain(&db, &settings).await;
    assert!(speed_changes(&db, second).await.is_empty());

    // A reused result is the same test, not a second opinion.
    let reused = crawl(&db, site, Some(&settings), CrawlTrigger::Manual).await;
    drain(&db, &settings).await;
    assert!(tests_of(&db, reused).await[0].reused);
    assert!(speed_changes(&db, reused).await.is_empty());

    // The next test agrees: one alert per problem, with an alert job.
    age_tests(&db, 25).await;
    fake.set_default(&psi::lab_only(0.62, 5100.0));
    let third = crawl(&db, site, Some(&settings), CrawlTrigger::Manual).await;
    let jobs_before = alert_jobs(&db, third).await;
    drain(&db, &settings).await;
    let changes = speed_changes(&db, third).await;
    assert_eq!(
        changes,
        [
            (
                "speed_vital_failed".to_owned(),
                "LCP 2.0 s".to_owned(),
                "LCP 5.1 s (mobile, lab test)".to_owned()
            ),
            (
                "speed_performance_dropped".to_owned(),
                "90".to_owned(),
                "62 (mobile)".to_owned()
            ),
        ]
    );
    assert_eq!(alert_jobs(&db, third).await, jobs_before + 1);

    // Still failing: told once.
    age_tests(&db, 25).await;
    let fourth = crawl(&db, site, Some(&settings), CrawlTrigger::Manual).await;
    drain(&db, &settings).await;
    assert!(speed_changes(&db, fourth).await.is_empty());
}

#[tokio::test]
async fn a_newer_crawl_supersedes_an_unfinished_run() {
    let db = TestDb::new().await;
    let (_, settings) = fake_psi().await;
    let (site, _) = new_site(&db, Some("lite")).await;
    let first = crawl(&db, site, Some(&settings), CrawlTrigger::Manual).await;
    let second = crawl(&db, site, Some(&settings), CrawlTrigger::Manual).await;
    let old = store::run_for_crawl(&db.pool, first)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(old.status, "superseded");
    assert!(
        tests_of(&db, first)
            .await
            .iter()
            .all(|t| t.status == "failed" && t.error.as_deref() == Some(store::SUPERSEDED))
    );
    drain(&db, &settings).await;
    let new = store::run_for_crawl(&db.pool, second)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(new.status, "done");
}
