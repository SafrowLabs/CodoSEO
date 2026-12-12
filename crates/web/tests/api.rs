//! M8 T2: the REST API at `/api/v1`: Bearer-only authentication, every endpoint over fixture
//! crawls written through the real `finalize`, the account boundary, the daily quota and Run
//! crawl's rules.

mod support;

use std::collections::HashSet;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use codoseo_core::change::{Change, ChangeKind};
use codoseo_core::check::{CheckId, Severity};
use codoseo_core::output::StopReason;
use codoseo_core::page::{Indexability, PageRecord};
use codoseo_core::plan::Plan;
use codoseo_mcp::cloud::types::{
    ChangesPage, CrawlQueued, IssueUrlsPage, PageInfo, SiteHealth, SiteInfo, Usage,
};
use codoseo_store::accounts::Account;
use codoseo_store::api_keys::{self, CreateKeyOutcome};
use codoseo_store::sites::Site;
use codoseo_web::agent::keys;
use serde_json::Value;
use support::{TestApp, TestResponse, cloud_config, page, store_probes};
use url::Url;
use uuid::Uuid;

const DOMAIN: &str = "example.com";

async fn cloud() -> TestApp {
    TestApp::with_config(cloud_config()).await
}

/// A live key for the account; returns the plaintext and the key's id.
async fn make_key(app: &TestApp, account: &Account) -> (String, Uuid) {
    let key = keys::generate();
    let id = match api_keys::create(
        app.pool(),
        account.id,
        "test key",
        &key.hash,
        &key.prefix,
        api_keys::MAX_LIVE_KEYS,
    )
    .await
    .unwrap()
    {
        CreateKeyOutcome::Created(k) => k.id,
        CreateKeyOutcome::LimitReached => panic!("at the cap"),
    };
    (key.plaintext, id)
}

fn request(method: Method, path: &str, key: Option<&str>) -> Request<Body> {
    let mut b = Request::builder().method(method).uri(path);
    if let Some(key) = key {
        b = b.header(header::AUTHORIZATION, format!("Bearer {key}"));
    }
    b.body(Body::empty()).unwrap()
}

async fn get(app: &TestApp, path: &str, key: &str) -> TestResponse {
    app.send(request(Method::GET, path, Some(key))).await
}

async fn post(app: &TestApp, path: &str, key: &str) -> TestResponse {
    app.send(request(Method::POST, path, Some(key))).await
}

fn json(res: &TestResponse) -> Value {
    serde_json::from_str(&res.body).unwrap_or_else(|e| panic!("json body ({e}): {}", res.body))
}

fn parsed<T: serde::de::DeserializeOwned>(res: &TestResponse) -> T {
    assert_eq!(res.status, StatusCode::OK, "{}", res.body);
    serde_json::from_str(&res.body).unwrap_or_else(|e| panic!("wire type ({e}): {}", res.body))
}

fn error_code(res: &TestResponse) -> String {
    json(res)["error"]["code"].as_str().unwrap().to_owned()
}

/// Healthy home and about pages, a 404, and three pages with no title.
fn fixture_pages() -> Vec<PageRecord> {
    let mut gone = PageRecord {
        status: 404,
        indexability: Indexability::ClientError,
        ..page(DOMAIN, "/gone")
    };
    gone.key_hash = gone.compute_key_hash();
    let mut pages = vec![page(DOMAIN, "/"), page(DOMAIN, "/about"), gone];
    for n in 1..=3 {
        let mut untitled = page(DOMAIN, &format!("/untitled-{n}"));
        untitled.fields.title = None;
        untitled.fields.title_count = 0;
        untitled.key_hash = untitled.compute_key_hash();
        pages.push(untitled);
    }
    pages
}

fn change(kind: ChangeKind, severity: Severity, path: Option<&str>) -> Change {
    Change {
        kind,
        severity,
        url: path.map(|p| Url::parse(&format!("https://{DOMAIN}{p}")).unwrap()),
        before: "before".to_owned(),
        after: "after".to_owned(),
    }
}

fn fixture_changes() -> Vec<Change> {
    vec![
        change(ChangeKind::RobotsTxtChanged, Severity::Critical, None),
        change(ChangeKind::StatusChanged, Severity::Warning, Some("/gone")),
        change(ChangeKind::NewUrl, Severity::Notice, Some("/about")),
        change(ChangeKind::TitleChanged, Severity::Notice, Some("/")),
    ]
}

struct Fixture {
    app: TestApp,
    account: Account,
    site: Site,
    key: String,
}

/// A cloud app with an account on `plan`, a key, and a site with one finished crawl.
async fn setup(plan: Plan) -> Fixture {
    let app = cloud().await;
    let (account, _) = app.login_with_plan("owner@example.com", Some(plan)).await;
    let (key, _) = make_key(&app, &account).await;
    let site = app.site(&account, DOMAIN).await;
    app.finished_crawl(&site, fixture_pages(), fixture_changes())
        .await;
    Fixture {
        app,
        account,
        site,
        key,
    }
}

// ---- authentication ----

#[tokio::test]
async fn a_missing_malformed_or_revoked_key_is_a_401_with_www_authenticate() {
    let app = cloud().await;
    let (account, _) = app.login("owner@example.com").await;
    let (key, key_id) = make_key(&app, &account).await;
    assert!(
        api_keys::revoke(app.pool(), account.id, key_id)
            .await
            .unwrap()
    );
    let unknown = keys::generate().plaintext;

    let mut attempts = vec![
        request(Method::GET, "/api/v1/sites", None),
        request(Method::GET, "/api/v1/sites", Some("garbage")),
        request(Method::GET, "/api/v1/sites", Some("cdo_short")),
        request(Method::GET, "/api/v1/sites", Some(&key)),
        request(Method::GET, "/api/v1/sites", Some(&unknown)),
        request(Method::POST, "/api/v1/sites/x/crawls", None),
        request(Method::GET, "/api/v1/usage", None),
    ];
    // Another scheme, and a header that isn't text.
    let mut basic = request(Method::GET, "/api/v1/sites", None);
    basic
        .headers_mut()
        .insert(header::AUTHORIZATION, "Basic dXNlcjpwYXNz".parse().unwrap());
    attempts.push(basic);
    let mut odd = request(Method::GET, "/api/v1/sites", None);
    odd.headers_mut()
        .insert(header::AUTHORIZATION, "Bearer \u{e9}".parse().unwrap());
    attempts.push(odd);

    for req in attempts {
        let label = format!(
            "{} {:?}",
            req.uri(),
            req.headers().get(header::AUTHORIZATION)
        );
        let res = app.send(req).await;
        assert_eq!(res.status, StatusCode::UNAUTHORIZED, "{label}");
        assert_eq!(res.header("www-authenticate"), Some("Bearer"), "{label}");
        assert_eq!(error_code(&res), "unauthorized", "{label}");
        assert_eq!(res.header("content-type"), Some("application/json"));
        assert!(!res.body.contains("<html"), "{label}");
    }
}

#[tokio::test]
async fn a_session_cookie_alone_never_authenticates() {
    let app = cloud().await;
    let (account, cookie) = app.login("owner@example.com").await;
    let site = app.site(&account, DOMAIN).await;

    let res = app.get("/api/v1/sites", Some(&cookie)).await;
    assert_eq!(res.status, StatusCode::UNAUTHORIZED);
    assert_eq!(error_code(&res), "unauthorized");
    let res = app
        .get(&format!("/api/v1/sites/{}", site.id), Some(&cookie))
        .await;
    assert_eq!(res.status, StatusCode::UNAUTHORIZED);
    // A same-origin POST with the cookie queues nothing.
    let res = app
        .post(
            &format!("/api/v1/sites/{}/crawls", site.id),
            "",
            Some(&cookie),
        )
        .await;
    assert_eq!(res.status, StatusCode::UNAUTHORIZED);
    // Nor does a cross-site one: it is exempt from the Origin check and still has no key.
    let mut req = request(
        Method::POST,
        &format!("/api/v1/sites/{}/crawls", site.id),
        None,
    );
    req.headers_mut()
        .insert(header::COOKIE, cookie.parse().unwrap());
    req.headers_mut()
        .insert(header::ORIGIN, "https://evil.example".parse().unwrap());
    let res = app.send(req).await;
    assert_eq!(res.status, StatusCode::UNAUTHORIZED);
    let queued: i64 = sqlx::query_scalar("SELECT count(*) FROM crawls WHERE site_id = $1")
        .bind(site.id)
        .fetch_one(app.pool())
        .await
        .unwrap();
    assert_eq!(queued, 0);
}

#[tokio::test]
async fn a_post_from_a_foreign_origin_with_a_key_works() {
    let f = setup(Plan::Pro).await;
    let mut req = request(
        Method::POST,
        &format!("/api/v1/sites/{}/crawls", f.site.id),
        Some(&f.key),
    );
    req.headers_mut()
        .insert(header::ORIGIN, "https://agent.example".parse().unwrap());
    let res = f.app.send(req).await;
    assert_eq!(res.status, StatusCode::ACCEPTED, "{}", res.body);
}

#[tokio::test]
async fn only_the_api_prefix_is_exempt_from_the_origin_check() {
    let app = cloud().await;
    for path in ["/api/v1", "/api/v1x/sites", "/api/v2/sites", "/api"] {
        let mut req = request(Method::POST, path, None);
        req.headers_mut()
            .insert(header::ORIGIN, "https://evil.example".parse().unwrap());
        let res = app.send(req).await;
        assert_eq!(res.status, StatusCode::FORBIDDEN, "{path}");
    }
}

#[tokio::test]
async fn an_unknown_endpoint_is_a_json_404() {
    let f = setup(Plan::Free).await;
    let res = get(&f.app, "/api/v1/nope", &f.key).await;
    assert_eq!(res.status, StatusCode::NOT_FOUND);
    assert_eq!(error_code(&res), "not_found");
}

// ---- the endpoints ----

#[tokio::test]
async fn list_sites_lists_only_this_accounts_sites_with_their_latest_score() {
    let f = setup(Plan::Lite).await;
    let (other, _) = f.app.login("other@example.com").await;
    let theirs = f.app.site(&other, "other.example").await;
    // Another account's finished crawl, scored and failing, must not leak into this list.
    let mut bad = page("other.example", "/");
    bad.fields.title = None;
    bad.fields.title_count = 0;
    bad.key_hash = bad.compute_key_hash();
    f.app.finished_crawl(&theirs, vec![bad], vec![]).await;
    let fresh = f.app.site(&f.account, "fresh.example").await;

    let list: Vec<SiteInfo> = parsed(&get(&f.app, "/api/v1/sites", &f.key).await);
    assert_eq!(list.len(), 2);
    let main = list.iter().find(|s| s.id == f.site.id).unwrap();
    assert_eq!(main.domain, DOMAIN);
    assert_eq!(main.start_url, "https://example.com/");
    assert!(main.monitoring_active);
    assert_eq!(main.schedule.as_deref(), Some("weekly"));
    assert!(main.health_score.is_some());
    assert!(main.last_crawled_at.is_some());
    // Finalize keeps the accessibility score beside the health score.
    assert!(main.accessibility_score.is_some());
    let fresh_info = list.iter().find(|s| s.id == fresh.id).unwrap();
    assert_eq!(fresh_info.health_score, None);
    assert_eq!(fresh_info.accessibility_score, None);
    assert_eq!(fresh_info.last_crawled_at, None);
    assert!(list.iter().all(|s| s.domain != "other.example"));
}

#[tokio::test]
async fn site_health_has_the_score_failing_checks_with_three_examples_and_the_audit_link() {
    let f = setup(Plan::Lite).await;
    let health: SiteHealth =
        parsed(&get(&f.app, &format!("/api/v1/sites/{}", f.site.id), &f.key).await);
    assert_eq!(health.id, f.site.id);
    assert_eq!(health.domain, DOMAIN);
    assert_eq!(health.schedule.as_deref(), Some("weekly"));
    assert_eq!(
        health.audit_url,
        format!("https://codoseo.com/s/{}/audit", f.site.id)
    );
    assert!(health.active_crawl.is_none());
    let latest = health.latest_crawl.expect("a finished crawl");
    assert_eq!(latest.number, 1);
    assert_eq!(latest.pages_crawled, 6);
    assert_eq!(latest.stop_reason, "completed");
    assert_eq!(latest.stop_code, "completed");
    assert!(latest.health_score.is_some());
    assert!(latest.checks_total.unwrap() > 0);
    assert!(latest.checks_passed.unwrap() < latest.checks_total.unwrap());
    assert!(latest.finished_at.is_some());

    let titles = latest
        .failing_checks
        .iter()
        .find(|c| c.check == CheckId::TitleMissing)
        .expect("title_missing fails");
    assert_eq!(titles.count, 3);
    assert_eq!(titles.severity, Severity::Warning);
    assert_eq!(titles.example_urls.len(), 3);
    assert!(
        titles
            .example_urls
            .iter()
            .all(|u| u.path().starts_with("/untitled-"))
    );
    let http4xx = latest
        .failing_checks
        .iter()
        .find(|c| c.check == CheckId::Http4xx)
        .expect("http_4xx fails");
    assert_eq!(http4xx.count, 1);
    assert_eq!(http4xx.example_urls[0].path(), "/gone");
    // Most severe first.
    let severities: Vec<_> = latest.failing_checks.iter().map(|c| c.severity).collect();
    let mut sorted = severities.clone();
    sorted.sort();
    assert_eq!(severities, sorted);
    assert!(latest.failing_checks.len() <= 15);
}

#[tokio::test]
async fn the_next_crawl_shows_only_while_monitoring_is_on() {
    let f = setup(Plan::Lite).await;
    sqlx::query("UPDATE sites SET next_crawl_at = now() + interval '2 days' WHERE id = $1")
        .bind(f.site.id)
        .execute(f.app.pool())
        .await
        .unwrap();
    let path = format!("/api/v1/sites/{}", f.site.id);
    let health: SiteHealth = parsed(&get(&f.app, &path, &f.key).await);
    let next = health.next_crawl_at.expect("a slot is set");
    assert!(next > time::OffsetDateTime::now_utc() + time::Duration::days(1));

    sqlx::query("UPDATE sites SET monitoring_active = false WHERE id = $1")
        .bind(f.site.id)
        .execute(f.app.pool())
        .await
        .unwrap();
    let health: SiteHealth = parsed(&get(&f.app, &path, &f.key).await);
    assert!(!health.monitoring_active);
    assert_eq!(health.next_crawl_at, None);
}

#[tokio::test]
async fn failing_checks_list_three_examples_however_many_pages_fail() {
    let app = cloud().await;
    let (account, _) = app.login("owner@example.com").await;
    let (key, _) = make_key(&app, &account).await;
    let site = app.site(&account, DOMAIN).await;
    let mut pages = vec![page(DOMAIN, "/")];
    for n in 1..=5 {
        let mut untitled = page(DOMAIN, &format!("/untitled-{n}"));
        untitled.fields.title = None;
        untitled.fields.title_count = 0;
        untitled.key_hash = untitled.compute_key_hash();
        pages.push(untitled);
    }
    app.finished_crawl(&site, pages, vec![]).await;
    let health: SiteHealth = parsed(&get(&app, &format!("/api/v1/sites/{}", site.id), &key).await);
    let titles = health
        .latest_crawl
        .unwrap()
        .failing_checks
        .into_iter()
        .find(|c| c.check == CheckId::TitleMissing)
        .unwrap();
    assert_eq!(titles.count, 5);
    assert_eq!(titles.example_urls.len(), 3);
}

#[tokio::test]
async fn site_health_shows_the_crawl_in_flight_and_a_site_without_a_crawl() {
    let f = setup(Plan::Pro).await;
    let fresh = f.app.site(&f.account, "fresh.example").await;
    let res = get(&f.app, &format!("/api/v1/sites/{}", fresh.id), &f.key).await;
    let health: SiteHealth = parsed(&res);
    assert!(health.latest_crawl.is_none());
    assert!(health.active_crawl.is_none());

    let queued = post(
        &f.app,
        &format!("/api/v1/sites/{}/crawls", f.site.id),
        &f.key,
    )
    .await;
    assert_eq!(queued.status, StatusCode::ACCEPTED);
    let health: SiteHealth =
        parsed(&get(&f.app, &format!("/api/v1/sites/{}", f.site.id), &f.key).await);
    let active = health.active_crawl.expect("a crawl is queued");
    assert_eq!(active.status, "queued");
    assert_eq!(active.number, 2);
    assert!(
        health.latest_crawl.is_some(),
        "the finished one still shows"
    );
}

#[tokio::test]
async fn issue_urls_pages_through_the_failing_pages() {
    let f = setup(Plan::Lite).await;
    let base = format!("/api/v1/sites/{}/issues/title_missing", f.site.id);

    let all: IssueUrlsPage = parsed(&get(&f.app, &base, &f.key).await);
    assert_eq!(all.check, CheckId::TitleMissing);
    assert_eq!(all.title, "Title is missing");
    assert_eq!(all.crawl_number, Some(1));
    assert_eq!(all.total, 3);
    assert_eq!((all.limit, all.offset), (50, 0));
    assert_eq!(all.urls.len(), 3);
    assert_eq!(all.next_offset, None);
    assert!(all.urls.iter().all(|u| u.status == 200));
    assert!(all.urls.iter().all(|u| u.title.is_none()));

    let first: IssueUrlsPage = parsed(&get(&f.app, &format!("{base}?limit=2"), &f.key).await);
    assert_eq!(first.urls.len(), 2);
    assert_eq!(first.next_offset, Some(2));
    let next: IssueUrlsPage = parsed(
        &get(
            &f.app,
            &format!("{base}?limit=2&offset={}", first.next_offset.unwrap()),
            &f.key,
        )
        .await,
    );
    assert_eq!(next.urls.len(), 1);
    assert_eq!(next.next_offset, None);
    let mut seen: Vec<_> = first
        .urls
        .iter()
        .chain(&next.urls)
        .map(|u| u.url.clone())
        .collect();
    seen.dedup();
    assert_eq!(seen.len(), 3, "pages don't overlap");

    // The limit is capped, and a check nothing fails is an empty page.
    let capped: IssueUrlsPage = parsed(&get(&f.app, &format!("{base}?limit=100000"), &f.key).await);
    assert_eq!(capped.limit, 200);
    let clean: IssueUrlsPage = parsed(
        &get(
            &f.app,
            &format!("/api/v1/sites/{}/issues/not_https", f.site.id),
            &f.key,
        )
        .await,
    );
    assert_eq!((clean.total, clean.urls.len()), (0, 0));
}

#[tokio::test]
async fn an_unknown_check_or_a_bad_query_is_a_400() {
    let f = setup(Plan::Lite).await;
    let res = get(
        &f.app,
        &format!("/api/v1/sites/{}/issues/no_such_check", f.site.id),
        &f.key,
    )
    .await;
    assert_eq!(res.status, StatusCode::BAD_REQUEST);
    assert_eq!(error_code(&res), "bad_request");
    assert!(res.body.contains("no_such_check"));

    for path in [
        format!("/api/v1/sites/{}/issues/title_missing?limit=abc", f.site.id),
        format!("/api/v1/sites/{}/issues/title_missing?offset=-1", f.site.id),
        format!("/api/v1/sites/{}/changes?severity=severe", f.site.id),
        format!("/api/v1/sites/{}/page", f.site.id),
        format!("/api/v1/sites/{}/page?url=", f.site.id),
        format!("/api/v1/sites/{}/page?url=mailto:a@b.c", f.site.id),
    ] {
        let res = get(&f.app, &path, &f.key).await;
        assert_eq!(res.status, StatusCode::BAD_REQUEST, "{path}: {}", res.body);
        assert_eq!(error_code(&res), "bad_request", "{path}");
    }
}

#[tokio::test]
async fn a_site_without_a_crawl_gives_empty_pages() {
    let f = setup(Plan::Lite).await;
    let fresh = f.app.site(&f.account, "fresh.example").await;
    let issues: IssueUrlsPage = parsed(
        &get(
            &f.app,
            &format!("/api/v1/sites/{}/issues/title_missing", fresh.id),
            &f.key,
        )
        .await,
    );
    assert_eq!(issues.crawl_number, None);
    assert!(issues.urls.is_empty());
    let changes: ChangesPage = parsed(
        &get(
            &f.app,
            &format!("/api/v1/sites/{}/changes", fresh.id),
            &f.key,
        )
        .await,
    );
    assert_eq!(changes.crawl_number, None);
    assert!(changes.changes.is_empty());
    let res = get(
        &f.app,
        &format!("/api/v1/sites/{}/page?url=https://fresh.example/", fresh.id),
        &f.key,
    )
    .await;
    assert_eq!(res.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn page_finds_a_url_however_it_is_written() {
    let f = setup(Plan::Lite).await;
    let base = format!("/api/v1/sites/{}/page", f.site.id);
    let by_absolute: PageInfo = parsed(
        &get(
            &f.app,
            &format!("{base}?url=https%3A%2F%2Fexample.com%2Funtitled-2"),
            &f.key,
        )
        .await,
    );
    assert_eq!(by_absolute.url, "https://example.com/untitled-2");
    assert_eq!(by_absolute.status, 200);
    assert_eq!(by_absolute.crawl_number, 1);
    assert_eq!(by_absolute.indexability, Indexability::Indexable);
    assert_eq!(by_absolute.title, None);
    assert_eq!(by_absolute.h1, vec!["Heading for /untitled-2".to_owned()]);
    assert_eq!(by_absolute.word_count, Some(640));
    assert!(by_absolute.inlinks >= 1);
    let failing: Vec<_> = by_absolute.issues.iter().map(|i| i.check).collect();
    assert!(failing.contains(&CheckId::TitleMissing), "{failing:?}");
    assert!(by_absolute.issues.iter().all(|i| !i.title.is_empty()));

    // A path, and a fragment or a trailing-dot host, normalise to the same page.
    for written in [
        "%2Funtitled-2",
        "https%3A%2F%2Fexample.com%2Funtitled-2%23top",
    ] {
        let again: PageInfo = parsed(&get(&f.app, &format!("{base}?url={written}"), &f.key).await);
        assert_eq!(again.url, by_absolute.url, "{written}");
    }

    let gone: PageInfo = parsed(&get(&f.app, &format!("{base}?url=%2Fgone"), &f.key).await);
    assert_eq!(gone.status, 404);
    let failing: Vec<_> = gone.issues.iter().map(|i| i.check).collect();
    assert!(failing.contains(&CheckId::Http4xx));

    let missing = get(&f.app, &format!("{base}?url=%2Fnever-crawled"), &f.key).await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
    assert_eq!(error_code(&missing), "not_found");
}

#[tokio::test]
async fn changes_are_most_severe_first_and_can_be_filtered() {
    let f = setup(Plan::Lite).await;
    let base = format!("/api/v1/sites/{}/changes", f.site.id);
    let all: ChangesPage = parsed(&get(&f.app, &base, &f.key).await);
    assert_eq!(all.crawl_number, Some(1));
    assert!(all.crawl_finished_at.is_some());
    assert_eq!(all.total, 4);
    assert_eq!(all.changes.len(), 4);
    assert_eq!(all.changes[0].severity, Severity::Critical);
    assert_eq!(all.changes[0].kind, ChangeKind::RobotsTxtChanged);
    assert_eq!(all.changes[0].url, None);
    assert_eq!(all.changes[1].severity, Severity::Warning);
    assert_eq!(
        all.changes[1].url.as_deref(),
        Some("https://example.com/gone")
    );
    assert_eq!(all.changes[1].before, "before");

    let notices: ChangesPage =
        parsed(&get(&f.app, &format!("{base}?severity=notice"), &f.key).await);
    assert_eq!(notices.total, 2);
    assert!(
        notices
            .changes
            .iter()
            .all(|c| c.severity == Severity::Notice)
    );

    let one: ChangesPage = parsed(&get(&f.app, &format!("{base}?limit=1"), &f.key).await);
    assert_eq!(one.changes.len(), 1);
    assert_eq!(one.total, 4, "the total counts past the limit");
}

#[tokio::test]
async fn ai_access_is_empty_before_a_report_then_summarises_bots_engines_and_incidents() {
    let f = setup(Plan::Lite).await;
    let path = format!("/api/v1/sites/{}/ai-access", f.site.id);
    let before = get(&f.app, &path, &f.key).await;
    assert_eq!(before.status, StatusCode::OK);
    let v = json(&before);
    assert_eq!(v["checked_at"], Value::Null);
    assert_eq!(v["crawl_id"], Value::Null);
    assert!(v["note"].as_str().unwrap().contains("next crawl"));
    assert_eq!(v["bots"], serde_json::json!([]));
    assert_eq!(v["open_incidents"], serde_json::json!([]));

    let crawl = f
        .app
        .finished_crawl_with_robots(
            &f.site,
            fixture_pages(),
            (
                200,
                "User-agent: OAI-SearchBot\nDisallow: /\n\nUser-agent: *\nAllow: /\nContent-Signal: ai-train=no\n",
            ),
            Vec::new(),
        )
        .await;
    let v = json(&get(&f.app, &path, &f.key).await);
    assert_eq!(v["crawl_id"], crawl.to_string());
    assert!(v["checked_at"].is_string());
    assert_eq!(v["note"], Value::Null);
    assert_eq!(v["robots"]["status"], 200);
    assert_eq!(v["robots"]["availability"], "ok");
    let bots = v["bots"].as_array().unwrap();
    let oai = bots.iter().find(|b| b["token"] == "OAI-SearchBot").unwrap();
    assert_eq!(oai["operator"], "OpenAI");
    assert_eq!(oai["purpose"], "search");
    assert_eq!(oai["intent"], "allow");
    assert_eq!(oai["home_allowed"], false);
    assert_eq!(oai["important_blocked"], oai["important_total"]);
    assert_eq!(oai["conflicts"], true);
    let gpt = bots.iter().find(|b| b["token"] == "GPTBot").unwrap();
    assert_eq!(gpt["home_allowed"], true);
    assert_eq!(gpt["conflicts"], false);
    let engines = v["engines"].as_array().unwrap();
    assert_eq!(engines.len(), 10);
    assert!(engines.iter().all(|e| e["eligible"].is_u64()));
    assert_eq!(
        v["declared"]["content_signals"][0]["pairs"][0]["key"],
        "ai-train"
    );
    let incidents = v["open_incidents"].as_array().unwrap();
    assert!(
        incidents.iter().any(|i| i["kind"] == "bots_blocked"),
        "{incidents:?}"
    );
    for key in [
        "id",
        "kind",
        "subject",
        "severity",
        "title",
        "summary",
        "opened_at",
        "last_seen_at",
    ] {
        assert!(!incidents[0][key].is_null(), "{key}");
    }
    assert!(incidents[0].get("evidence").is_none());
}

#[tokio::test]
async fn ai_access_shows_the_synthetic_fetch_check_and_its_incidents() {
    let f = setup(Plan::Lite).await;
    let path = format!("/api/v1/sites/{}/ai-access", f.site.id);
    let before = json(&get(&f.app, &path, &f.key).await);
    assert_eq!(before["probes_enabled"], true);
    assert!(before.get("probes").is_none(), "{before}");

    f.app
        .finished_crawl_with_robots(
            &f.site,
            fixture_pages(),
            (200, "User-agent: *\nAllow: /\n"),
            Vec::new(),
        )
        .await;
    // A report written before probes existed (or without them) has none to show.
    let old = json(&get(&f.app, &path, &f.key).await);
    assert_eq!(old["probes_enabled"], true);
    assert!(old.get("probes").is_none(), "{old}");

    store_probes(&f.app, &f.site).await;
    let v = json(&get(&f.app, &path, &f.key).await);
    let probes = &v["probes"];
    assert_eq!(probes["synthetic"], true);
    assert_eq!(probes["grade"], "B");
    assert_eq!(probes["urls_probed"], 2);
    assert_eq!(probes["from"], "hello@codoseo.com");
    let bots = probes["bots"].as_array().unwrap();
    let tokens: Vec<&str> = bots.iter().map(|b| b["token"].as_str().unwrap()).collect();
    assert_eq!(tokens, ["OAI-SearchBot", "ChatGPT-User", "PerplexityBot"]);
    assert_eq!(
        bots[0],
        serde_json::json!({
            "token": "OAI-SearchBot",
            "purpose": "search",
            "intent": "allow",
            "result": "challenged",
            "cause": "challenge_cloudflare",
            "vendor": "cloudflare",
            "urls_affected": 2,
            "urls_probed": 2
        })
    );
    assert_eq!(bots[1]["result"], "same");
    assert_eq!(bots[1]["purpose"], "user_fetch");
    assert_eq!(bots[1]["urls_affected"], 0);
    assert_eq!(
        bots[1]["urls_probed"], 1,
        "robots.txt kept it from one page"
    );
    assert!(bots[1].get("vendor").is_none());
    assert_eq!(bots[2]["result"], "blocked");
    assert_eq!(bots[2]["status"], 403);
    assert_eq!(bots[2]["cause"], "blocked_403");
    assert_eq!(bots[2]["urls_affected"], 1);
    assert_eq!(bots[2]["urls_probed"], 2);
    assert_eq!(
        probes["not_probed"],
        serde_json::json!([
            {"token": "Claude-SearchBot", "reason": "no_user_agent"},
            {"token": "Googlebot", "reason": "verified_search_engine"}
        ])
    );

    let incidents = v["open_incidents"].as_array().unwrap();
    let fetch: Vec<&Value> = incidents
        .iter()
        .filter(|i| i["kind"] == "fetch_blocked")
        .collect();
    let mut subjects: Vec<&str> = fetch
        .iter()
        .map(|i| i["subject"].as_str().unwrap())
        .collect();
    subjects.sort();
    assert_eq!(
        subjects,
        ["blocked_403", "challenge_cloudflare"],
        "{incidents:?}"
    );
    assert!(
        fetch
            .iter()
            .all(|i| i["title"].as_str().unwrap().contains("synthetic")),
        "{fetch:?}"
    );

    // Switched off: the stored probes are no longer shown, and the switch says why.
    codoseo_store::geo::set_ai_probes(f.app.pool(), f.site.id, false)
        .await
        .unwrap();
    let off = json(&get(&f.app, &path, &f.key).await);
    assert_eq!(off["probes_enabled"], false);
    assert!(off.get("probes").is_none(), "{off}");
}

/// A page that is an empty app shell in its HTML as served.
fn shell(path: &str) -> PageRecord {
    let mut p = page(DOMAIN, path);
    p.fields.word_count = 0;
    p.fields.h1.clear();
    p.fields.raw.mount_empty = true;
    p.fields.raw.noscript_js = true;
    p
}

fn llms(status: u16, body: &str) -> codoseo_core::output::LlmsTxtFetch {
    codoseo_core::output::LlmsTxtFetch {
        status,
        content_type: Some("text/plain".to_owned()),
        bytes: body.len() as u64,
        body: body.to_owned(),
        ..Default::default()
    }
}

#[tokio::test]
async fn ai_access_carries_raw_html_content_and_llms_txt() {
    let f = setup(Plan::Lite).await;
    let path = format!("/api/v1/sites/{}/ai-access", f.site.id);
    let file =
        "# Example\n\n> A site about examples.\n\n## Docs\n\n- [About](/about): who we are\n";
    f.app
        .finished_crawl_with_llms(
            &f.site,
            vec![page(DOMAIN, "/"), shell("/app"), page(DOMAIN, "/about")],
            (200, "User-agent: *\nAllow: /\n"),
            llms(200, file),
            false,
        )
        .await;
    let v = json(&get(&f.app, &path, &f.key).await);

    let content = &v["content"];
    assert_eq!(content["grade"], "A-");
    assert_eq!(content["pages_checked"], 3);
    assert_eq!(content["shells"], 1);
    let pages = content["pages"].as_array().unwrap();
    // Shells come first.
    assert_eq!(pages[0]["verdict"], "shell");
    assert!(pages[0]["url"].as_str().unwrap().ends_with("/app"));
    assert_eq!(pages[0]["words"], 0);
    assert_eq!(
        pages[0]["signals"],
        serde_json::json!(["mount_empty", "noscript_js"])
    );
    assert_eq!(pages[1]["verdict"], "present");
    assert_eq!(pages[1]["words"], 640);
    assert_eq!(pages[1]["title"], true);
    assert!(pages[1].get("signals").is_none());
    assert!(content.get("more").is_none());

    let llms = &v["llms_txt"];
    assert_eq!(llms["informational"], true);
    assert_eq!(llms["state"], "available");
    assert_eq!(llms["adopted"], true);
    assert!(llms["checks"].as_array().is_some_and(|c| !c.is_empty()));
    assert_eq!(llms["link_summary"]["checked"], 0);

    // The shell page opened a content_missing incident.
    let incidents = v["open_incidents"].as_array().unwrap();
    assert!(
        incidents.iter().any(|i| i["kind"] == "content_missing"),
        "{incidents:?}"
    );
}

#[tokio::test]
async fn ai_access_llms_txt_that_is_absent_is_reported_plainly_and_old_reports_have_neither() {
    let f = setup(Plan::Lite).await;
    let path = format!("/api/v1/sites/{}/ai-access", f.site.id);
    f.app
        .finished_crawl_with_llms(
            &f.site,
            fixture_pages(),
            (200, "User-agent: *\nAllow: /\n"),
            llms(404, ""),
            false,
        )
        .await;
    let v = json(&get(&f.app, &path, &f.key).await);
    assert_eq!(v["llms_txt"]["state"], "absent");
    assert_eq!(v["llms_txt"]["adopted"], false);
    assert_eq!(v["llms_txt"]["informational"], true);
    assert!(
        v["open_incidents"]
            .as_array()
            .unwrap()
            .iter()
            .all(|i| i["kind"] != "llms_txt_unavailable")
    );

    sqlx::query("UPDATE ai_reports SET report = report - 'content' - 'llms_txt'")
        .execute(f.app.pool())
        .await
        .unwrap();
    let old = json(&get(&f.app, &path, &f.key).await);
    assert!(old.get("content").is_none(), "{old}");
    assert!(old.get("llms_txt").is_none(), "{old}");
    assert!(old["bots"].is_array());
}

#[tokio::test]
async fn ai_access_is_metered_like_the_other_calls() {
    let f = setup(Plan::Free).await;
    let path = format!("/api/v1/sites/{}/ai-access", f.site.id);
    let res = get(&f.app, &path, &f.key).await;
    assert_eq!(res.header("x-ratelimit-remaining"), Some("99"));
    let res = get(&f.app, &path, &f.key).await;
    assert_eq!(res.header("x-ratelimit-remaining"), Some("98"));
    set_calls_today(&f.app, &f.account, 100).await;
    let res = get(&f.app, &path, &f.key).await;
    assert_eq!(res.status, StatusCode::TOO_MANY_REQUESTS);
}

// ---- Review focus 1: another account's data ----

#[tokio::test]
async fn another_accounts_site_is_indistinguishable_from_an_unknown_one() {
    let f = setup(Plan::Lite).await;
    let (other, _) = f.app.login("other@example.com").await;
    let theirs = f.app.site(&other, "other.example").await;
    f.app
        .finished_crawl(&theirs, vec![page("other.example", "/")], vec![])
        .await;
    let unknown = Uuid::new_v4();

    let paths = |site: &str| {
        vec![
            (Method::GET, format!("/api/v1/sites/{site}")),
            (
                Method::GET,
                format!("/api/v1/sites/{site}/issues/title_missing"),
            ),
            (
                Method::GET,
                format!("/api/v1/sites/{site}/page?url=https%3A%2F%2Fother.example%2F"),
            ),
            (Method::GET, format!("/api/v1/sites/{site}/changes")),
            (Method::GET, format!("/api/v1/sites/{site}/ai-access")),
            (Method::POST, format!("/api/v1/sites/{site}/crawls")),
        ]
    };
    let foreign = paths(&theirs.id.to_string());
    let missing = paths(&unknown.to_string());
    let garbled = paths("not-a-uuid");
    for ((a, b), c) in foreign.into_iter().zip(missing).zip(garbled) {
        let theirs = f.app.send(request(a.0.clone(), &a.1, Some(&f.key))).await;
        let nothing = f.app.send(request(b.0.clone(), &b.1, Some(&f.key))).await;
        let nonsense = f.app.send(request(c.0.clone(), &c.1, Some(&f.key))).await;
        assert_eq!(theirs.status, StatusCode::NOT_FOUND, "{}", a.1);
        assert_eq!(theirs.status, nothing.status, "{}", a.1);
        assert_eq!(theirs.body, nothing.body, "{}", a.1);
        assert_eq!(nothing.body, nonsense.body, "{}", c.1);
        assert_eq!(error_code(&theirs), "not_found");
    }
    // Nothing was queued for the other account's site.
    let queued: i64 =
        sqlx::query_scalar("SELECT count(*) FROM crawls WHERE site_id = $1 AND status = 'queued'")
            .bind(theirs.id)
            .fetch_one(f.app.pool())
            .await
            .unwrap();
    assert_eq!(queued, 0);
}

// ---- quota ----

async fn set_calls_today(app: &TestApp, account: &Account, calls: i32) {
    sqlx::query(
        "INSERT INTO api_usage (account_id, day, calls) \
         VALUES ($1, (now() AT TIME ZONE 'utc')::date, $2) \
         ON CONFLICT (account_id, day) DO UPDATE SET calls = $2",
    )
    .bind(account.id)
    .bind(calls)
    .execute(app.pool())
    .await
    .unwrap();
}

#[tokio::test]
async fn every_keyed_response_carries_the_rate_limit_headers() {
    let f = setup(Plan::Free).await;
    let res = get(&f.app, "/api/v1/sites", &f.key).await;
    assert_eq!(res.header("x-ratelimit-limit"), Some("100"));
    assert_eq!(res.header("x-ratelimit-remaining"), Some("99"));
    // Errors are charged and carry them too.
    let res = get(&f.app, &format!("/api/v1/sites/{}", Uuid::new_v4()), &f.key).await;
    assert_eq!(res.status, StatusCode::NOT_FOUND);
    assert_eq!(res.header("x-ratelimit-limit"), Some("100"));
    assert_eq!(res.header("x-ratelimit-remaining"), Some("98"));
    assert_eq!(res.header("cache-control"), Some("no-store"));
}

#[tokio::test]
async fn the_call_after_the_limit_is_a_429_with_retry_after_and_costs_nothing() {
    let f = setup(Plan::Free).await;
    set_calls_today(&f.app, &f.account, 99).await;
    let last = get(&f.app, "/api/v1/sites", &f.key).await;
    assert_eq!(last.status, StatusCode::OK);
    assert_eq!(last.header("x-ratelimit-remaining"), Some("0"));

    for _ in 0..3 {
        let res = get(&f.app, "/api/v1/sites", &f.key).await;
        assert_eq!(res.status, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(error_code(&res), "quota_exceeded");
        assert_eq!(res.header("x-ratelimit-limit"), Some("100"));
        assert_eq!(res.header("x-ratelimit-remaining"), Some("0"));
        let retry: u64 = res.header("retry-after").unwrap().parse().unwrap();
        assert!((1..=86_400).contains(&retry), "{retry}");
        assert_eq!(res.header("www-authenticate"), None);
    }
    // A refused POST queues nothing.
    let res = post(
        &f.app,
        &format!("/api/v1/sites/{}/crawls", f.site.id),
        &f.key,
    )
    .await;
    assert_eq!(res.status, StatusCode::TOO_MANY_REQUESTS);
    let queued: i64 =
        sqlx::query_scalar("SELECT count(*) FROM crawls WHERE site_id = $1 AND status = 'queued'")
            .bind(f.site.id)
            .fetch_one(f.app.pool())
            .await
            .unwrap();
    assert_eq!(queued, 0);

    // Usage is free: it answers over quota and the refusals didn't count.
    let usage: Usage = parsed(&get(&f.app, "/api/v1/usage", &f.key).await);
    assert_eq!(usage.calls_today, 100);
    assert_eq!(usage.limit, Some(100));
    assert_eq!(usage.remaining, Some(0));
    let again: Usage = parsed(&get(&f.app, "/api/v1/usage", &f.key).await);
    assert_eq!(again.calls_today, 100);
}

#[tokio::test]
async fn usage_reports_the_count_the_limit_and_the_next_reset() {
    let f = setup(Plan::Lite).await;
    for _ in 0..3 {
        get(&f.app, "/api/v1/sites", &f.key).await;
    }
    let res = get(&f.app, "/api/v1/usage", &f.key).await;
    let usage: Usage = parsed(&res);
    assert_eq!(usage.calls_today, 3);
    assert_eq!(usage.limit, Some(1_000));
    assert_eq!(usage.remaining, Some(997));
    let now = time::OffsetDateTime::now_utc();
    assert!(usage.resets_at > now);
    assert!(usage.resets_at - now <= time::Duration::days(1));
    assert_eq!(
        (
            usage.resets_at.hour(),
            usage.resets_at.minute(),
            usage.resets_at.second()
        ),
        (0, 0, 0)
    );
    // Not counted: still 3 after the call above.
    let again: Usage = parsed(&get(&f.app, "/api/v1/usage", &f.key).await);
    assert_eq!(again.calls_today, 3);
}

#[tokio::test]
async fn concurrent_calls_with_m_left_succeed_exactly_m_times() {
    let f = setup(Plan::Free).await;
    set_calls_today(&f.app, &f.account, 95).await;
    let calls = (0..20).map(|_| get(&f.app, "/api/v1/sites", &f.key));
    let results = futures_util::future::join_all(calls).await;
    let ok = results
        .iter()
        .filter(|r| r.status == StatusCode::OK)
        .count();
    let refused = results
        .iter()
        .filter(|r| r.status == StatusCode::TOO_MANY_REQUESTS)
        .count();
    assert_eq!((ok, refused), (5, 15));
}

#[tokio::test]
async fn self_hosted_has_no_limit_but_still_counts() {
    let app = TestApp::new().await;
    let (account, _) = app.login("owner@example.com").await;
    let (key, _) = make_key(&app, &account).await;
    set_calls_today(&app, &account, 1_000_000).await;
    let res = get(&app, "/api/v1/sites", &key).await;
    assert_eq!(res.status, StatusCode::OK);
    assert_eq!(res.header("x-ratelimit-limit"), None);
    assert_eq!(res.header("x-ratelimit-remaining"), None);
    let usage: Usage = parsed(&get(&app, "/api/v1/usage", &key).await);
    assert_eq!(usage.calls_today, 1_000_001);
    assert_eq!(usage.limit, None);
    assert_eq!(usage.remaining, None);
}

// ---- Run crawl ----

#[tokio::test]
async fn run_crawl_queues_one_then_conflicts_while_it_is_queued() {
    let f = setup(Plan::Pro).await;
    let path = format!("/api/v1/sites/{}/crawls", f.site.id);
    let res = post(&f.app, &path, &f.key).await;
    assert_eq!(res.status, StatusCode::ACCEPTED, "{}", res.body);
    let queued: CrawlQueued = serde_json::from_str(&res.body).unwrap();
    assert_eq!(queued.site_id, f.site.id);
    assert_eq!(queued.number, 2);
    assert_eq!(queued.status, "queued");
    // Same lane as the button: priority 2 on a paid plan, manual trigger. (Pro, because the
    // fixture crawl is itself a manual one and Lite's daily allowance is a single crawl.)
    let (priority, trigger): (i16, String) =
        sqlx::query_as("SELECT priority, trigger::text FROM crawls WHERE id = $1")
            .bind(queued.crawl_id)
            .fetch_one(f.app.pool())
            .await
            .unwrap();
    assert_eq!((priority, trigger.as_str()), (2, "manual"));

    let res = post(&f.app, &path, &f.key).await;
    assert_eq!(res.status, StatusCode::CONFLICT);
    assert_eq!(error_code(&res), "crawl_in_progress");
    assert!(res.body.contains("already queued"));
}

#[tokio::test]
async fn a_free_accounts_second_manual_crawl_in_a_week_is_refused_as_a_plan_limit() {
    let app = cloud().await;
    let (account, _) = app
        .login_with_plan("free@example.com", Some(Plan::Free))
        .await;
    let (key, _) = make_key(&app, &account).await;
    let site = app.site(&account, DOMAIN).await;
    let path = format!("/api/v1/sites/{}/crawls", site.id);

    let res = post(&app, &path, &key).await;
    assert_eq!(res.status, StatusCode::ACCEPTED, "{}", res.body);
    let queued: CrawlQueued = serde_json::from_str(&res.body).unwrap();
    let priority: i16 = sqlx::query_scalar("SELECT priority FROM crawls WHERE id = $1")
        .bind(queued.crawl_id)
        .fetch_one(app.pool())
        .await
        .unwrap();
    assert_eq!(priority, 4, "Free's lane");

    // Once it has finished, the week's allowance is still spent.
    app.finalize_crawl(
        queued.crawl_id,
        fixture_pages(),
        vec![],
        StopReason::Completed,
    )
    .await;
    let res = post(&app, &path, &key).await;
    assert_eq!(res.status, StatusCode::FORBIDDEN, "{}", res.body);
    assert_eq!(error_code(&res), "plan_limit");
    assert!(
        res.body
            .contains("Free plan includes 1 manual crawl a week")
    );
}

#[tokio::test]
async fn self_hosted_manual_crawls_are_unlimited() {
    let app = TestApp::new().await;
    let (account, _) = app.login("owner@example.com").await;
    let (key, _) = make_key(&app, &account).await;
    let site = app.site(&account, DOMAIN).await;
    let path = format!("/api/v1/sites/{}/crawls", site.id);
    for _ in 0..3 {
        let res = post(&app, &path, &key).await;
        assert_eq!(res.status, StatusCode::ACCEPTED, "{}", res.body);
        let queued: CrawlQueued = serde_json::from_str(&res.body).unwrap();
        app.finalize_crawl(
            queued.crawl_id,
            fixture_pages(),
            vec![],
            StopReason::Completed,
        )
        .await;
    }
}

// ---- review fixes ----

#[tokio::test]
async fn a_malformed_query_is_a_400_that_costs_one_call_and_a_401_costs_none() {
    let f = setup(Plan::Free).await;
    let path = format!("/api/v1/sites/{}/issues/title_missing?limit=abc", f.site.id);
    let res = get(&f.app, &path, &f.key).await;
    assert_eq!(res.status, StatusCode::BAD_REQUEST);
    assert_eq!(error_code(&res), "bad_request");
    assert_eq!(res.header("x-ratelimit-remaining"), Some("99"));
    let usage: Usage = parsed(&get(&f.app, "/api/v1/usage", &f.key).await);
    assert_eq!(usage.calls_today, 1);

    // The same for the other endpoints that take a query.
    let res = get(
        &f.app,
        &format!("/api/v1/sites/{}/changes?offset=-1", f.site.id),
        &f.key,
    )
    .await;
    assert_eq!(res.status, StatusCode::BAD_REQUEST);
    let usage: Usage = parsed(&get(&f.app, "/api/v1/usage", &f.key).await);
    assert_eq!(usage.calls_today, 2);

    // Refused at the door: no key, a bad key, nothing counted.
    for key in [None, Some("cdo_nope")] {
        let res = f.app.send(request(Method::GET, &path, key)).await;
        assert_eq!(res.status, StatusCode::UNAUTHORIZED);
    }
    let usage: Usage = parsed(&get(&f.app, "/api/v1/usage", &f.key).await);
    assert_eq!(usage.calls_today, 2);

    // And over quota a malformed query is the 429, not a free 400.
    set_calls_today(&f.app, &f.account, 100).await;
    let res = get(&f.app, &path, &f.key).await;
    assert_eq!(res.status, StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn the_wrong_method_is_a_json_405() {
    let f = setup(Plan::Lite).await;
    for (method, path) in [
        (Method::POST, "/api/v1/sites".to_owned()),
        (Method::DELETE, format!("/api/v1/sites/{}", f.site.id)),
        (Method::GET, format!("/api/v1/sites/{}/crawls", f.site.id)),
        (Method::POST, "/api/v1/usage".to_owned()),
    ] {
        let res = f
            .app
            .send(request(method.clone(), &path, Some(&f.key)))
            .await;
        assert_eq!(
            res.status,
            StatusCode::METHOD_NOT_ALLOWED,
            "{method} {path}"
        );
        assert_eq!(error_code(&res), "bad_request");
        assert!(res.body.contains("not allowed"));
    }
}

#[tokio::test]
async fn changes_page_and_clip_long_values() {
    let app = cloud().await;
    let (account, _) = app.login("owner@example.com").await;
    let (key, _) = make_key(&app, &account).await;
    let site = app.site(&account, DOMAIN).await;
    let mut changes = fixture_changes();
    changes[0].before = "x".repeat(5_000);
    changes[0].after = "short".to_owned();
    app.finished_crawl(&site, fixture_pages(), changes).await;
    let base = format!("/api/v1/sites/{}/changes", site.id);

    let first: ChangesPage = parsed(&get(&app, &format!("{base}?limit=3"), &key).await);
    assert_eq!((first.limit, first.offset, first.total), (3, 0, 4));
    assert_eq!(first.changes.len(), 3);
    assert_eq!(first.next_offset, Some(3));
    assert_eq!(first.changes[0].before.chars().count(), 300);
    assert!(first.changes[0].before.ends_with('…'));
    assert_eq!(first.changes[0].after, "short");

    let last: ChangesPage = parsed(&get(&app, &format!("{base}?limit=3&offset=3"), &key).await);
    assert_eq!(last.changes.len(), 1);
    assert_eq!(last.next_offset, None);
    let all: HashSet<_> = first
        .changes
        .iter()
        .chain(&last.changes)
        .map(|c| (c.kind, c.url.clone()))
        .collect();
    assert_eq!(all.len(), 4, "pages don't overlap");

    let past: ChangesPage = parsed(&get(&app, &format!("{base}?offset=10"), &key).await);
    assert!(past.changes.is_empty());
    assert_eq!(past.next_offset, None);
}

#[tokio::test]
async fn a_redirecting_page_lists_its_hops_as_objects() {
    let app = cloud().await;
    let (account, _) = app.login("owner@example.com").await;
    let (key, _) = make_key(&app, &account).await;
    let site = app.site(&account, DOMAIN).await;
    let mut moved = PageRecord {
        status: 301,
        indexability: Indexability::Redirected,
        redirect_chain: vec![(301, Url::parse("https://example.com/old").unwrap())],
        redirect_target: Some(Url::parse("https://example.com/").unwrap()),
        ..page(DOMAIN, "/old")
    };
    moved.key_hash = moved.compute_key_hash();
    app.finished_crawl(&site, vec![page(DOMAIN, "/"), moved], vec![])
        .await;
    let res = get(
        &app,
        &format!("/api/v1/sites/{}/page?url=%2Fold", site.id),
        &key,
    )
    .await;
    let body = json(&res);
    assert_eq!(
        body["redirect_chain"],
        serde_json::json!([{ "status": 301, "url": "https://example.com/old" }])
    );
    let info: PageInfo = parsed(&res);
    assert_eq!(info.redirect_chain[0].status, 301);
}

#[tokio::test]
async fn ai_access_says_why_llms_txt_was_not_fetched() {
    let f = setup(Plan::Lite).await;
    let path = format!("/api/v1/sites/{}/ai-access", f.site.id);
    f.app
        .finished_crawl_with_llms(
            &f.site,
            fixture_pages(),
            (200, "User-agent: *\nAllow: /\n"),
            llms(404, ""),
            false,
        )
        .await;
    // Fetched: no marker.
    let fetched = json(&get(&f.app, &path, &f.key).await);
    assert!(fetched.get("llms_txt_skipped").is_none(), "{fetched}");

    // A crawl that meant to fetch it and did not records why.
    sqlx::query(
        "UPDATE ai_reports SET report = (report - 'llms_txt') \
         || '{\"llms_txt_skipped\": \"robots_disallowed\"}'::jsonb",
    )
    .execute(f.app.pool())
    .await
    .unwrap();
    let skipped = json(&get(&f.app, &path, &f.key).await);
    assert_eq!(skipped["llms_txt_skipped"], "robots_disallowed");
    assert!(skipped.get("llms_txt").is_none(), "{skipped}");
}

// ---- AI access incidents: state, fix and repair actions (B3.11) ----

const BLOCKED_ROBOTS: &str = "User-agent: OAI-SearchBot\nDisallow: /\n\nUser-agent: *\nAllow: /\n";

/// A site with a `bots_blocked` incident (robots.txt) and the `fetch_blocked` ones (probes).
/// Returns the ids of one of each.
async fn with_incidents(plan: Plan) -> (Fixture, i64, i64) {
    let f = setup(plan).await;
    f.app
        .finished_crawl_with_robots(&f.site, fixture_pages(), (200, BLOCKED_ROBOTS), Vec::new())
        .await;
    store_probes(&f.app, &f.site).await;
    let id = |kind: &'static str| {
        let pool = f.app.pool().clone();
        let site = f.site.id;
        async move {
            sqlx::query_scalar::<_, i64>(
                "SELECT id FROM ai_incidents WHERE site_id = $1 AND kind = $2 ORDER BY id LIMIT 1",
            )
            .bind(site)
            .bind(kind)
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    let (blocked, fetch) = (id("bots_blocked").await, id("fetch_blocked").await);
    (f, blocked, fetch)
}

async fn send_json(
    app: &TestApp,
    method: Method,
    path: &str,
    key: &str,
    body: Option<&str>,
) -> TestResponse {
    let mut b = Request::builder()
        .method(method)
        .uri(path)
        .header(header::AUTHORIZATION, format!("Bearer {key}"));
    if body.is_some() {
        b = b.header(header::CONTENT_TYPE, "application/json");
    }
    app.send(b.body(Body::from(body.unwrap_or("").to_owned())).unwrap())
        .await
}

fn incident_path(f: &Fixture, id: i64, tail: &str) -> String {
    format!(
        "/api/v1/sites/{}/ai-access/incidents/{id}/{tail}",
        f.site.id
    )
}

async fn incident_json(f: &Fixture, id: i64) -> Value {
    let v = json(
        &get(
            &f.app,
            &format!("/api/v1/sites/{}/ai-access", f.site.id),
            &f.key,
        )
        .await,
    );
    v["open_incidents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["id"] == id)
        .unwrap_or_else(|| panic!("incident {id} in {v}"))
        .clone()
}

#[tokio::test]
async fn incidents_carry_grade_sources_state_lag_and_affected_urls() {
    let (f, blocked, fetch) = with_incidents(Plan::Lite).await;
    let i = incident_json(&f, fetch).await;
    assert_eq!(i["grade"], "B");
    assert!(
        i["sources"].as_array().is_some_and(|s| !s.is_empty()),
        "{i}"
    );
    assert_eq!(i["state"], "open");
    assert_eq!(i["accepted"], false);
    assert_eq!(i["first_seen"], i["opened_at"]);
    assert!(i["lag"]["hours"].is_u64(), "{i}");
    assert!(
        i["affected_urls"].as_array().is_some_and(|u| !u.is_empty()),
        "{i}"
    );
    for absent in [
        "snoozed_until",
        "recovered_at",
        "verified_at",
        "verify_due_at",
        "last_recheck",
    ] {
        assert!(i.get(absent).is_none(), "{absent} in {i}");
    }
    assert_eq!(incident_json(&f, blocked).await["grade"], "A");
}

#[tokio::test]
async fn the_fix_is_the_remedy_and_the_three_ready_made_texts() {
    let (f, blocked, fetch) = with_incidents(Plan::Lite).await;
    let res = get(&f.app, &incident_path(&f, blocked, "fix"), &f.key).await;
    assert_eq!(res.status, StatusCode::OK, "{}", res.body);
    assert_eq!(res.header("x-ratelimit-remaining"), Some("999"));
    let v = json(&res);
    let r = &v["remedy"];
    for key in [
        "title", "why", "limits", "steps", "verify", "sources", "grade",
    ] {
        assert!(!r[key].is_null(), "{key} in {r}");
    }
    assert!(!r["steps"].as_array().unwrap().is_empty());
    assert!(
        r["snippet"]["text"]
            .as_str()
            .unwrap()
            .contains("OAI-SearchBot"),
        "{r}"
    );
    assert_eq!(v["copy_fix"], r["snippet"]["text"]);
    assert!(v["developer_task"].as_str().unwrap().starts_with("## "));
    let prompt = v["agent_prompt"].as_str().unwrap();
    assert!(prompt.contains("BEGIN UNTRUSTED SITE DATA"), "{prompt}");
    // A fix without a snippet has none, and copy_fix is the steps.
    let other = json(&get(&f.app, &incident_path(&f, fetch, "fix"), &f.key).await);
    if other["remedy"].get("snippet").is_none() {
        assert_eq!(
            other["copy_fix"].as_str().unwrap(),
            other["remedy"]["steps"]
                .as_array()
                .unwrap()
                .iter()
                .map(|s| s.as_str().unwrap())
                .collect::<Vec<_>>()
                .join("\n")
        );
    }
}

#[tokio::test]
async fn snoozing_and_accepting_move_the_incident_through_its_states() {
    let (f, blocked, fetch) = with_incidents(Plan::Lite).await;
    let snooze = incident_path(&f, fetch, "snooze");
    let res = send_json(
        &f.app,
        Method::POST,
        &snooze,
        &f.key,
        Some(r#"{"days": 7}"#),
    )
    .await;
    assert_eq!(res.status, StatusCode::OK, "{}", res.body);
    let v = json(&res);
    assert_eq!(v["state"], "snoozed");
    assert!(v["snoozed_until"].is_string());
    assert_eq!(incident_json(&f, fetch).await["state"], "snoozed");
    let res = send_json(&f.app, Method::DELETE, &snooze, &f.key, None).await;
    assert_eq!(res.status, StatusCode::OK, "{}", res.body);
    assert_eq!(json(&res)["state"], "open");

    let accept = incident_path(&f, fetch, "accept");
    let v = json(&send_json(&f.app, Method::POST, &accept, &f.key, None).await);
    assert_eq!(
        (v["state"].as_str(), v["accepted"].as_bool()),
        (Some("accepted"), Some(true))
    );
    // Accepted wins over snoozed.
    send_json(&f.app, Method::POST, &snooze, &f.key, Some(r#"{"days":1}"#)).await;
    assert_eq!(incident_json(&f, fetch).await["state"], "accepted");
    let v = json(&send_json(&f.app, Method::DELETE, &accept, &f.key, None).await);
    assert_eq!(v["state"], "snoozed");

    // Bot kinds go through the intent: the same message as the web app.
    let res = send_json(
        &f.app,
        Method::POST,
        &incident_path(&f, blocked, "accept"),
        &f.key,
        None,
    )
    .await;
    assert_eq!(res.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        json(&res)["error"]["message"],
        "This issue is a choice through your intent: use Mark intended instead."
    );
}

#[tokio::test]
async fn a_snooze_is_one_of_the_three_choices_and_every_attempt_is_metered() {
    let (f, _, fetch) = with_incidents(Plan::Lite).await;
    let path = incident_path(&f, fetch, "snooze");
    let mut left = 1000;
    for body in [
        Some(r#"{"days": 5}"#),
        Some(r#"{"days": 0}"#),
        Some(r#"{"days": "7"}"#),
        Some(r#"{"days": 90}"#),
        Some("{}"),
        Some("not json"),
        None,
    ] {
        let res = send_json(&f.app, Method::POST, &path, &f.key, body).await;
        left -= 1;
        assert_eq!(
            res.status,
            StatusCode::BAD_REQUEST,
            "{body:?}: {}",
            res.body
        );
        assert_eq!(
            res.header("x-ratelimit-remaining"),
            Some(left.to_string().as_str())
        );
        assert_eq!(error_code(&res), "bad_request");
    }
    let res = send_json(&f.app, Method::POST, &path, &f.key, Some(r#"{"days": 5}"#)).await;
    assert_eq!(
        json(&res)["error"]["message"],
        "Snooze for 1, 7 or 30 days."
    );
    for days in [1, 7, 30] {
        let body = format!(r#"{{"days": {days}}}"#);
        let res = send_json(&f.app, Method::POST, &path, &f.key, Some(&body)).await;
        assert_eq!(res.status, StatusCode::OK, "{days}: {}", res.body);
    }
}

#[tokio::test]
async fn a_recheck_is_queued_with_202_and_refused_while_one_is_queued() {
    let (f, _, fetch) = with_incidents(Plan::Lite).await;
    let path = incident_path(&f, fetch, "recheck");
    let res = post(&f.app, &path, &f.key).await;
    assert_eq!(res.status, StatusCode::ACCEPTED, "{}", res.body);
    assert_eq!(res.header("x-ratelimit-remaining"), Some("999"));
    let v = json(&res);
    assert!(v["recheck_id"].is_i64() || v["recheck_id"].is_u64(), "{v}");
    assert!(v["due_at"].is_string());
    assert_eq!(incident_json(&f, fetch).await["state"], "recheck_queued");
    let res = post(&f.app, &path, &f.key).await;
    assert_eq!(res.status, StatusCode::CONFLICT);
    assert_eq!(error_code(&res), "conflict");
    assert_eq!(
        json(&res)["error"]["message"],
        "A recheck of this issue is already queued."
    );
}

#[tokio::test]
async fn a_recheck_past_the_plans_daily_allowance_is_a_plan_limit() {
    let (f, blocked, fetch) = with_incidents(Plan::Free).await;
    for _ in 0..3 {
        sqlx::query(
            "INSERT INTO ai_rechecks (site_id, incident_id, origin, requested_by, status, outcome, due_at, created_at, finished_at) \
             VALUES ($1, $2, 'manual', $3, 'done', 'still_failing', now(), now() - interval '1 hour', now())",
        )
        .bind(f.site.id)
        .bind(blocked)
        .bind(f.account.id)
        .execute(f.app.pool())
        .await
        .unwrap();
    }
    let res = post(&f.app, &incident_path(&f, fetch, "recheck"), &f.key).await;
    assert_eq!(res.status, StatusCode::FORBIDDEN, "{}", res.body);
    assert_eq!(error_code(&res), "plan_limit");
    let m = json(&res)["error"]["message"].as_str().unwrap().to_owned();
    assert!(
        m.starts_with("3 rechecks per day on your plan — next at "),
        "{m}"
    );
    // The finished ones show as the incident's last recheck.
    let i = incident_json(&f, blocked).await;
    assert_eq!(i["last_recheck"]["outcome"], "still_failing");
    assert!(i["last_recheck"]["at"].is_string());
}

#[tokio::test]
async fn a_recovered_incident_says_it_is_being_verified_until_a_time() {
    let (f, _, fetch) = with_incidents(Plan::Lite).await;
    sqlx::query("UPDATE ai_incidents SET recovered_at = now() WHERE id = $1")
        .bind(fetch)
        .execute(f.app.pool())
        .await
        .unwrap();
    // No follow-up: waiting for the crawl.
    assert_eq!(incident_json(&f, fetch).await["state"], "waiting_for_crawl");
    sqlx::query(
        "INSERT INTO ai_rechecks (site_id, incident_id, origin, due_at) \
         VALUES ($1, $2, 'followup', now() + interval '24 hours')",
    )
    .bind(f.site.id)
    .bind(fetch)
    .execute(f.app.pool())
    .await
    .unwrap();
    let i = incident_json(&f, fetch).await;
    assert_eq!(i["state"], "verifying");
    assert!(i["verify_due_at"].is_string());
    assert!(i["recovered_at"].is_string());
    let res = post(&f.app, &incident_path(&f, fetch, "recheck"), &f.key).await;
    assert_eq!(res.status, StatusCode::CONFLICT);
    assert!(
        json(&res)["error"]["message"]
            .as_str()
            .unwrap()
            .starts_with("Already verifying — due at")
    );
}

#[tokio::test]
async fn repair_actions_on_another_accounts_incident_are_a_404() {
    let (f, _, fetch) = with_incidents(Plan::Lite).await;
    let (other, _) = f.app.login("other@example.com").await;
    let (other_key, _) = make_key(&f.app, &other).await;
    let theirs = f.app.site(&other, "other.example").await;
    f.app
        .finished_crawl(&theirs, vec![page("other.example", "/")], vec![])
        .await;
    let base = |site: Uuid, id: i64| format!("/api/v1/sites/{site}/ai-access/incidents/{id}");
    let mine = f.site.id;
    for (method, tail, body) in [
        (Method::GET, "fix", None),
        (Method::POST, "recheck", None),
        (Method::POST, "snooze", Some(r#"{"days":7}"#)),
        (Method::DELETE, "snooze", None),
        (Method::POST, "accept", None),
        (Method::DELETE, "accept", None),
    ] {
        // Their key on my site: no such site.
        let path = format!("{}/{tail}", base(mine, fetch));
        let res = send_json(&f.app, method.clone(), &path, &other_key, body).await;
        assert_eq!(res.status, StatusCode::NOT_FOUND, "{method} {path}");
        // Their key on their site with my incident's id: no such incident.
        let path = format!("{}/{tail}", base(theirs.id, fetch));
        let res = send_json(&f.app, method.clone(), &path, &other_key, body).await;
        assert_eq!(res.status, StatusCode::NOT_FOUND, "{method} {path}");
        assert_eq!(error_code(&res), "not_found");
        // A garbled id is the same.
        let path = format!("{}/{tail}", base(theirs.id, 0).replace("/0", "/abc"));
        let res = send_json(&f.app, method.clone(), &path, &other_key, body).await;
        assert_eq!(res.status, StatusCode::NOT_FOUND, "{method} {path}");
    }
    // Nothing of mine changed.
    let i = incident_json(&f, fetch).await;
    assert_eq!(i["state"], "open");
    let queued: i64 = sqlx::query_scalar("SELECT count(*) FROM ai_rechecks")
        .fetch_one(f.app.pool())
        .await
        .unwrap();
    assert_eq!(queued, 0);
}

#[tokio::test]
async fn repair_calls_count_against_the_quota_and_stop_at_the_limit() {
    let (f, _, fetch) = with_incidents(Plan::Free).await;
    let res = get(&f.app, &incident_path(&f, fetch, "fix"), &f.key).await;
    assert_eq!(res.header("x-ratelimit-remaining"), Some("99"));
    let res = send_json(
        &f.app,
        Method::POST,
        &incident_path(&f, fetch, "accept"),
        &f.key,
        None,
    )
    .await;
    assert_eq!(res.header("x-ratelimit-remaining"), Some("98"));
    set_calls_today(&f.app, &f.account, 100).await;
    let res = get(&f.app, &incident_path(&f, fetch, "fix"), &f.key).await;
    assert_eq!(res.status, StatusCode::TOO_MANY_REQUESTS);
    let res = send_json(
        &f.app,
        Method::DELETE,
        &incident_path(&f, fetch, "accept"),
        &f.key,
        None,
    )
    .await;
    assert_eq!(res.status, StatusCode::TOO_MANY_REQUESTS);
    // The refused DELETE did nothing.
    let accepted: bool =
        sqlx::query_scalar("SELECT accepted_at IS NOT NULL FROM ai_incidents WHERE id = $1")
            .bind(fetch)
            .fetch_one(f.app.pool())
            .await
            .unwrap();
    assert!(accepted);
}

// ---- AI access incident export (B3.14) ----

#[tokio::test]
async fn the_incident_export_is_json_by_default_or_csv_and_is_metered() {
    let (f, blocked, _) = with_incidents(Plan::Lite).await;
    sqlx::query("UPDATE ai_incidents SET title = '=1+1' WHERE id = $1")
        .bind(blocked)
        .execute(f.app.pool())
        .await
        .unwrap();
    let path = format!("/api/v1/sites/{}/ai-access/incidents", f.site.id);

    let res = get(&f.app, &path, &f.key).await;
    assert_eq!(res.status, StatusCode::OK, "{}", res.body);
    assert_eq!(res.header("x-ratelimit-remaining"), Some("999"));
    let rows = json(&res);
    let rows = rows.as_array().unwrap();
    assert!(rows.len() >= 2, "{rows:?}");
    assert_eq!(rows[0]["kind"], "bots_blocked");
    assert_eq!(rows[0]["state"], "open");
    assert!(rows[0]["sources"].is_array());
    // JSON keeps the title as it is.
    assert_eq!(rows[0]["title"], "=1+1");
    let explicit = get(&f.app, &format!("{path}?format=json"), &f.key).await;
    assert_eq!(explicit.body, res.body);

    let res = get(&f.app, &format!("{path}?format=csv"), &f.key).await;
    assert_eq!(res.status, StatusCode::OK, "{}", res.body);
    assert_eq!(res.header("x-ratelimit-remaining"), Some("997"));
    assert_eq!(res.header("content-type"), Some("text/csv; charset=utf-8"));
    let mut lines = res.body.lines();
    assert_eq!(
        lines.next().unwrap(),
        "kind,subject,severity,grade,title,state,first_seen,last_seen,resolved_at,resolved_by,verified_at,affected_urls,sources"
    );
    // The formula is neutralised in the file, and only there.
    assert!(lines.next().unwrap().contains(",'=1+1,"), "{}", res.body);
}

#[tokio::test]
async fn an_unknown_export_format_is_a_counted_400_and_another_accounts_site_is_a_404() {
    let (f, _, _) = with_incidents(Plan::Lite).await;
    let path = format!("/api/v1/sites/{}/ai-access/incidents", f.site.id);
    let res = get(&f.app, &format!("{path}?format=xml"), &f.key).await;
    assert_eq!(res.status, StatusCode::BAD_REQUEST);
    assert_eq!(res.header("x-ratelimit-remaining"), Some("999"));
    assert_eq!(
        json(&res)["error"]["message"],
        "format must be csv or json."
    );

    let (other, _) = f.app.login("other@example.com").await;
    let (other_key, _) = make_key(&f.app, &other).await;
    for format in ["json", "csv"] {
        let res = get(&f.app, &format!("{path}?format={format}"), &other_key).await;
        assert_eq!(res.status, StatusCode::NOT_FOUND, "{format}");
        assert_eq!(error_code(&res), "not_found");
    }
    set_calls_today(&f.app, &f.account, 2000).await;
    let res = get(&f.app, &path, &f.key).await;
    assert_eq!(res.status, StatusCode::TOO_MANY_REQUESTS);
}
