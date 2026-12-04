//! A list check run by the worker, between two normal crawls of the same site, against a local
//! fake site. The list check fetches exactly its URLs (and their redirect targets) as CodoSEObot
//! and no bot, and leaves every table a crawl writes or a scheduler, alert, digest or score reads
//! exactly as it was. The same two crawls with and without a list check between them give the
//! same changes, scores, trend points, alerts, digest and surviving page rows, and the screens
//! keep showing the normal crawl.

#[allow(dead_code)]
mod support;

use std::sync::{Arc, Mutex};

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, Uri, header};
use axum::response::IntoResponse;
use codoseo::worker::{
    DEFAULT_MEMORY_BUDGET, ProbeSettings, WorkerSettings, list_check_loop_once,
    worker_loop_once_with,
};
use codoseo_core::crawl::AddressPolicy;
use codoseo_core::list_check::Verdict;
use codoseo_store::crawl_queue::{CrawlQueue, CrawlTrigger};
use codoseo_store::jobs::JobQueue;
use codoseo_store::list_checks::{self, ListStatus, StartCaps, StartOutcome};
use support::TestDb;
use tower::ServiceExt;
use uuid::Uuid;

/// What the fake site does, and every request it got: (path, user agent).
#[derive(Default)]
struct Site {
    /// `/b` answers 404 once this is set (the second crawl sees it gone).
    b_gone: bool,
    log: Vec<(String, String)>,
}

async fn fake_site() -> (codoseo_testkit::TestServer, Arc<Mutex<Site>>) {
    let state = Arc::new(Mutex::new(Site::default()));
    let shared = state.clone();
    let router = axum::Router::new().fallback(axum::routing::any(
        move |uri: Uri, headers: axum::http::HeaderMap| {
            let shared = shared.clone();
            async move {
                let ua = headers
                    .get(header::USER_AGENT)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or_default()
                    .to_owned();
                let b_gone = {
                    let mut s = shared.lock().unwrap();
                    s.log.push((uri.path().to_owned(), ua));
                    s.b_gone
                };
                let page = |title: &str, links: &str| {
                    (
                        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
                        format!(
                            "<!doctype html><html lang=\"en\"><head><title>{title} page</title>\
                             <meta name=\"description\" content=\"The {title} page of the shop.\">\
                             </head><body><h1>{title}</h1>{links}</body></html>"
                        ),
                    )
                        .into_response()
                };
                match uri.path() {
                    "/robots.txt" => (
                        [(header::CONTENT_TYPE, "text/plain")],
                        "User-agent: *\nAllow: /\n",
                    )
                        .into_response(),
                    "/" => page("Home", "<a href=\"/a\">A</a> <a href=\"/b\">B</a>"),
                    "/a" => page("A", "<a href=\"/hidden\">Hidden</a>"),
                    "/b" if !b_gone => page("B", ""),
                    "/hidden" => page("Hidden", ""),
                    // Only the list knows these.
                    "/old" => {
                        (StatusCode::MOVED_PERMANENTLY, [(header::LOCATION, "/a")]).into_response()
                    }
                    "/old-chain" => (StatusCode::MOVED_PERMANENTLY, [(header::LOCATION, "/old")])
                        .into_response(),
                    _ => StatusCode::NOT_FOUND.into_response(),
                }
            }
        },
    ));
    (codoseo_testkit::TestServer::start(router).await, state)
}

fn settings() -> WorkerSettings {
    WorkerSettings {
        probes: ProbeSettings {
            min_gap: std::time::Duration::from_millis(5),
            request_timeout: std::time::Duration::from_secs(5),
            ..ProbeSettings::default()
        },
        ..WorkerSettings::default()
    }
}

async fn owned_site(db: &TestDb, start_url: &str) -> (Uuid, Uuid) {
    let account: Uuid = sqlx::query_scalar(
        "INSERT INTO accounts (email, email_canonical, plan) \
         VALUES ('owner@example.com', 'owner@example.com', 'lite') RETURNING id",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    let site: Uuid = sqlx::query_scalar(
        "INSERT INTO sites (account_id, domain, start_url, schedule, next_crawl_at) \
         VALUES ($1, 'shop.test', $2, 'weekly', now() + interval '7 days') RETURNING id",
    )
    .bind(account)
    .bind(start_url)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    (account, site)
}

async fn crawl(db: &TestDb, site: Uuid, trigger: CrawlTrigger) -> Uuid {
    let queue = CrawlQueue::new(db.pool.clone());
    let id = queue
        .enqueue(site, "shop.test", trigger, 2, None, None)
        .await
        .unwrap();
    assert!(
        worker_loop_once_with(
            &db.pool,
            &queue,
            &JobQueue::new(db.pool.clone()),
            "test-worker",
            DEFAULT_MEMORY_BUDGET,
            AddressPolicy::AllowPrivate,
            &settings(),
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

/// Every row a crawl writes, and every row a scheduler, alert, digest, score, trend, export or
/// AI access reader looks at, as JSON (pages by count and highest id: they are many).
async fn everything(db: &TestDb) -> serde_json::Value {
    let mut out = serde_json::Map::new();
    for table in [
        "accounts",
        "sites",
        "crawls",
        "changes",
        "jobs",
        "ai_reports",
        "ai_incidents",
        "ai_rechecks",
        "site_files",
        "crawl_stats",
        "crawled_websites",
        "crawl_graphs",
        "broken_targets",
        "site_icons",
        "site_access",
        "events",
        "policy_history",
        "crawl_live_rows",
        "api_usage",
    ] {
        let rows: serde_json::Value = sqlx::query_scalar(&format!(
            "SELECT coalesce(jsonb_agg(to_jsonb(t) ORDER BY to_jsonb(t)::text), '[]'::jsonb) \
             FROM {table} t"
        ))
        .fetch_one(&db.pool)
        .await
        .unwrap_or_else(|e| panic!("{table}: {e}"));
        out.insert(table.to_owned(), rows);
    }
    let pages: (i64, Option<i64>) = sqlx::query_as("SELECT count(*), max(id) FROM pages")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    out.insert("pages".to_owned(), serde_json::json!([pages.0, pages.1]));
    serde_json::Value::Object(out)
}

/// A page of the web app as the site's owner sees it.
async fn screen(db: &TestDb, account: Uuid, path: &str) -> String {
    let (mailer, _) = codoseo_web::auth::mailer::Mailer::capture();
    let state =
        codoseo_web::AppState::new(db.pool.clone(), codoseo_web::Config::for_tests(), mailer);
    let token = codoseo_web::auth::session::random_token();
    codoseo_store::auth::create_session(
        &db.pool,
        account,
        &codoseo_web::auth::session::hash(&token),
        time::Duration::days(1),
    )
    .await
    .unwrap();
    let req = Request::builder()
        .uri(path)
        .header(header::COOKIE, format!("codoseo_session={token}"))
        .body(Body::empty())
        .unwrap();
    let res = codoseo_web::app(state).oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK, "{path}");
    let bytes = to_bytes(res.into_body(), usize::MAX).await.unwrap();
    String::from_utf8_lossy(&bytes).into_owned()
}

/// What the two normal crawls left, with crawl ids replaced by their place (c1, c2).
#[derive(Debug, PartialEq)]
struct Outcome {
    /// The second crawl's changes: (kind, path, severity).
    changes: Vec<(String, Option<String>, String)>,
    /// Health, GEO and Overall scores and checks of each crawl, oldest first.
    scores: Vec<serde_json::Value>,
    /// Page rows each crawl still has (both survive keep-latest-2).
    pages: Vec<i64>,
    /// Every job queued, by kind and the crawl it is about.
    jobs: Vec<(String, Option<String>)>,
    /// The score trend's points, oldest first.
    trend: Vec<String>,
    /// The weekly digest's latest and baseline crawls, and its change counts.
    digest: (String, Option<String>, String),
    /// Open AI access incidents, by kind.
    incidents: Vec<String>,
    /// What the second crawl was compared with.
    compared_with: String,
}

async fn scenario(with_list_check: bool) -> Outcome {
    let db = TestDb::new().await;
    let (server, knobs) = fake_site().await;
    let (account, site) = owned_site(&db, server.url("/").as_str()).await;
    let c1 = crawl(&db, site, CrawlTrigger::First).await;
    let name = |id: Uuid| {
        if id == c1 {
            "c1".to_owned()
        } else {
            id.to_string()
        }
    };

    if with_list_check {
        let before = everything(&db).await;
        let requests_before = knobs.lock().unwrap().log.len();
        let urls: Vec<String> = ["/old", "/old-chain", "/gone", "/a"]
            .iter()
            .map(|p| server.url(p).to_string())
            .collect();
        let id = match list_checks::start(&db.pool, account, site, &urls, StartCaps::CLOUD, None)
            .await
            .unwrap()
        {
            StartOutcome::Queued(id) => id,
            other => panic!("not queued: {other:?}"),
        };
        assert!(
            list_check_loop_once(
                &db.pool,
                "test-worker",
                AddressPolicy::AllowPrivate,
                &settings()
            )
            .await
            .unwrap()
        );
        let check = list_checks::get(&db.pool, site, id).await.unwrap().unwrap();
        assert_eq!(check.status, ListStatus::Done, "{:?}", check.failure_reason);
        let rows = list_checks::rows(&db.pool, id, None).await.unwrap();
        let verdicts: Vec<Verdict> = rows
            .iter()
            .map(|r| r.result.as_ref().unwrap().verdict)
            .collect();
        assert_eq!(
            verdicts,
            [
                Verdict::RedirectsToLive,
                Verdict::RedirectChain,
                Verdict::Broken,
                Verdict::Ok
            ]
        );

        // Only the listed URLs, their redirect targets and robots.txt, as CodoSEObot: no link
        // followed (/hidden, /b, /), no AI bot probe, no site file.
        let log = knobs.lock().unwrap().log[requests_before..].to_vec();
        let mut paths: Vec<&str> = log.iter().map(|(p, _)| p.as_str()).collect();
        paths.sort_unstable();
        assert_eq!(
            paths,
            [
                "/a",
                "/a",
                "/a",
                "/gone",
                "/old",
                "/old",
                "/old-chain",
                "/robots.txt"
            ]
        );
        assert!(
            log.iter().all(|(_, ua)| ua.contains("CodoSEObot")),
            "{log:?}"
        );

        // Not a row of anything a crawl writes or a scheduler, alert, digest or score reads.
        assert_eq!(everything(&db).await, before);

        // The screens still show the normal crawl.
        let latest = codoseo_store::crawls::latest_done(&db.pool, site)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(latest.id, c1);
        let audit = screen(&db, account, &format!("/s/{site}/audit")).await;
        assert!(audit.contains("crawl #1 "), "the header names crawl #1");
        assert!(!audit.contains("/old-chain"));
        let explorer = screen(&db, account, &format!("/s/{site}/explorer")).await;
        assert!(
            !explorer.contains("/old-chain"),
            "no list check URL in the explorer"
        );
        let crawls = screen(&db, account, &format!("/s/{site}/crawls")).await;
        assert!(!crawls.contains("/old-chain"));
        let week =
            codoseo_store::digest::site_week(&db.pool, site, time::OffsetDateTime::now_utc())
                .await
                .unwrap()
                .unwrap();
        assert_eq!(week.latest.crawl_id, c1);
    }

    // The second crawl finds /b gone.
    knobs.lock().unwrap().b_gone = true;
    let previous = CrawlQueue::new(db.pool.clone())
        .previous_snapshot(site)
        .await
        .unwrap()
        .unwrap();
    let compared_with = format!("{} pages", previous.pages.len());
    let c2 = crawl(&db, site, CrawlTrigger::Schedule).await;
    let name = |id: Uuid| {
        if id == c2 { "c2".to_owned() } else { name(id) }
    };

    // By path: each scenario's site has its own port.
    let changes = sqlx::query_as(
        "SELECT kind::text, regexp_replace(url, '^https?://[^/]+', ''), severity::text \
         FROM changes WHERE crawl_id = $1 ORDER BY kind::text, url",
    )
    .bind(c2)
    .fetch_all(&db.pool)
    .await
    .unwrap();
    let scores: Vec<serde_json::Value> = sqlx::query_scalar(
        "SELECT jsonb_build_object('health', health_score, 'passed', checks_passed, \
           'total', checks_total, 'geo', geo_score, 'overall', overall_score) \
         FROM crawls WHERE site_id = $1 ORDER BY finished_at",
    )
    .bind(site)
    .fetch_all(&db.pool)
    .await
    .unwrap();
    let mut pages = Vec::new();
    for c in [c1, c2] {
        pages.push(
            sqlx::query_scalar("SELECT count(*) FROM pages WHERE crawl_id = $1")
                .bind(c)
                .fetch_one(&db.pool)
                .await
                .unwrap(),
        );
    }
    let jobs: Vec<(String, Option<String>)> =
        sqlx::query_as("SELECT kind::text, payload->>'crawl_id' FROM jobs ORDER BY id")
            .fetch_all(&db.pool)
            .await
            .unwrap();
    let jobs = jobs
        .into_iter()
        .map(|(k, c)| (k, c.map(|c| name(c.parse().unwrap()))))
        .collect();
    let trend = codoseo_store::crawls::recent_done(&db.pool, site, 30)
        .await
        .unwrap()
        .into_iter()
        .map(|c| format!("{} {:?}", name(c.id), c.health_score))
        .collect();
    let week = codoseo_store::digest::site_week(&db.pool, site, time::OffsetDateTime::now_utc())
        .await
        .unwrap()
        .unwrap();
    let digest = (
        name(week.latest.crawl_id),
        week.baseline.as_ref().map(|b| name(b.crawl_id)),
        format!("{:?}", week.changes),
    );
    let incidents = codoseo_store::geo::open_incidents(&db.pool, site)
        .await
        .unwrap()
        .into_iter()
        .map(|i| format!("{:?}", i.kind))
        .collect();
    Outcome {
        changes,
        scores,
        pages,
        jobs,
        trend,
        digest,
        incidents,
        compared_with,
    }
}

#[tokio::test]
async fn a_list_check_between_two_crawls_changes_nothing_about_them() {
    let without = scenario(false).await;
    let with = scenario(true).await;
    assert_eq!(with, without);

    // And what that is: the second crawl compared with the first, /b reported gone, both
    // crawls' pages kept, two trend points.
    assert_eq!(with.compared_with, "4 pages");
    assert!(
        with.changes
            .iter()
            .any(|(_, path, _)| path.as_deref() == Some("/b")),
        "{:?}",
        with.changes
    );
    assert!(with.pages.iter().all(|n| *n > 0), "{:?}", with.pages);
    assert_eq!(with.trend.len(), 2);
    assert_eq!(with.digest.0, "c2");
}

#[tokio::test]
async fn the_worker_loop_runs_a_list_check_that_ignores_path_settings_but_keeps_to_the_hosts() {
    let db = TestDb::new().await;
    let (server, knobs) = fake_site().await;
    let (account, site) = owned_site(&db, server.url("/").as_str()).await;
    let urls = vec![
        server.url("/a").to_string(),
        server.url("/hidden").to_string(),
        // On a host the site no longer covers when the check runs (as after its subdomain
        // setting was switched off): not fetched.
        "http://elsewhere.invalid/x".to_owned(),
    ];
    let id = match list_checks::start(&db.pool, account, site, &urls, StartCaps::NONE, None)
        .await
        .unwrap()
    {
        StartOutcome::Queued(id) => id,
        other => panic!("not queued: {other:?}"),
    };
    // The site skips /hidden and keeps to /a only: the explicit list wins, both are fetched.
    sqlx::query(
        "UPDATE sites SET crawl_settings = \
         '{\"exclude\": [\"/hidden\"], \"include\": [\"/a\"]}' WHERE id = $1",
    )
    .bind(site)
    .execute(&db.pool)
    .await
    .unwrap();

    let shutdown = tokio_util::sync::CancellationToken::new();
    let worker = tokio::spawn({
        let pool = db.pool.clone();
        let shutdown = shutdown.clone();
        async move {
            codoseo::worker::worker_loop(
                &pool,
                &CrawlQueue::new(pool.clone()),
                &JobQueue::new(pool.clone()),
                "loop-worker",
                DEFAULT_MEMORY_BUDGET,
                AddressPolicy::AllowPrivate,
                settings(),
                shutdown,
            )
            .await;
        }
    });
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        let check = list_checks::get(&db.pool, site, id).await.unwrap().unwrap();
        if !check.is_active() {
            assert_eq!(check.status, ListStatus::Done, "{:?}", check.failure_reason);
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the loop never ran it"
        );
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    shutdown.cancel();
    worker.await.unwrap();

    let rows = list_checks::rows(&db.pool, id, None).await.unwrap();
    let results: Vec<_> = rows.into_iter().map(|r| r.result.unwrap()).collect();
    assert_eq!(results[0].verdict, Verdict::Ok);
    assert_eq!(results[1].verdict, Verdict::Ok);
    assert_eq!(results[2].verdict, Verdict::NotChecked);
    assert!(
        results[2]
            .note
            .as_deref()
            .unwrap()
            .contains("subdomain setting")
    );
    let log = knobs.lock().unwrap().log.clone();
    assert!(log.iter().any(|(p, _)| p == "/hidden"), "{log:?}");
    assert!(log.iter().all(|(p, _)| p != "/x"), "{log:?}");
    // A list check writes no crawl.
    let crawls: i64 = sqlx::query_scalar("SELECT count(*) FROM crawls")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(crawls, 0);
}

/// The `sites` row as JSON, by column.
async fn site_row(db: &TestDb, site: Uuid) -> serde_json::Map<String, serde_json::Value> {
    let row: serde_json::Value =
        sqlx::query_scalar("SELECT to_jsonb(s) FROM sites s WHERE id = $1")
            .bind(site)
            .fetch_one(&db.pool)
            .await
            .unwrap();
    row.as_object().unwrap().clone()
}

fn changed(
    before: &serde_json::Map<String, serde_json::Value>,
    after: &serde_json::Map<String, serde_json::Value>,
) -> Vec<String> {
    let mut cols: Vec<String> = before
        .iter()
        .filter(|(k, v)| after.get(*k) != Some(v))
        .map(|(k, _)| k.clone())
        .collect();
    cols.sort();
    cols
}

/// With access settings saved, a list check in the cloud re-checks the site's ownership as a
/// crawl does, which writes the check's outcome to the site's `verify_*` columns and nothing
/// else of the site; an unverified site is not asked anything and its row stays as it was.
#[tokio::test]
async fn a_list_check_rechecks_ownership_like_a_crawl_and_touches_only_the_verify_columns() {
    use codoseo_core::access::{BasicAuth, Credentials, Secret, UserAgentChoice};
    let key = codoseo_notify::AccessKey::derive("list-check-test-secret");
    let with_key = WorkerSettings {
        access_key: Some(key.clone()),
        ..settings()
    };
    let db = TestDb::new().await;
    let (server, _) = fake_site().await;
    let (account, site) = owned_site(&db, server.url("/").as_str()).await;
    assert!(
        codoseo_store::site_access::save(
            &db.pool,
            &key,
            account,
            site,
            true,
            UserAgentChoice::Googlebot,
            &Credentials {
                basic_auth: Some(BasicAuth {
                    username: "preview".into(),
                    password: Secret::new("pw"),
                }),
                headers: Vec::new(),
            },
        )
        .await
        .unwrap()
    );
    let run = |db: &TestDb| {
        let pool = db.pool.clone();
        let url = server.url("/a").to_string();
        let with_key = with_key.clone();
        async move {
            match list_checks::start(&pool, account, site, &[url], StartCaps::NONE, None)
                .await
                .unwrap()
            {
                StartOutcome::Queued(_) => {}
                other => panic!("{other:?}"),
            }
            assert!(
                list_check_loop_once(&pool, "w", AddressPolicy::Public, &with_key)
                    .await
                    .unwrap()
            );
        }
    };

    // Unverified: the settings are not used and the site is not asked; its row is untouched.
    let before = site_row(&db, site).await;
    run(&db).await;
    assert_eq!(
        changed(&before, &site_row(&db, site).await),
        Vec::<String>::new()
    );

    // Verified a day ago: checked again before use. The cloud check can't reach the local test
    // site, so it is inconclusive: the outcome is noted, verification stays.
    sqlx::query(
        "UPDATE sites SET verify_token = 'tok', verified_at = now() - interval '1 day', \
           verify_method = 'file', verify_seen_at = now() - interval '1 day' WHERE id = $1",
    )
    .bind(site)
    .execute(&db.pool)
    .await
    .unwrap();
    let before = site_row(&db, site).await;
    run(&db).await;
    let after = site_row(&db, site).await;
    assert_eq!(
        changed(&before, &after),
        ["verify_checked_at", "verify_error"],
        "only the check's outcome is written"
    );
    assert_eq!(after["verified_at"], before["verified_at"]);
}

/// A site that answers each listed URL with a redirect to its own, very long address.
async fn hostile_site(n: usize) -> codoseo_testkit::TestSite {
    let mut b = codoseo_testkit::SiteBuilder::new();
    for i in 0..n {
        let target = format!("/{}{i}", "x".repeat(50_000));
        b = b.page(
            &format!("/r{i}"),
            codoseo_testkit::Page::redirect(301, &target),
        );
    }
    b.start().await
}

#[tokio::test]
async fn very_long_redirect_addresses_are_not_followed_and_storage_stays_small() {
    let db = TestDb::new().await;
    let site_server = hostile_site(40).await;
    let (account, site) = owned_site(&db, site_server.url("/").as_str()).await;
    let urls: Vec<String> = (0..40)
        .map(|i| site_server.url(&format!("/r{i}")).to_string())
        .collect();
    let id = match list_checks::start(&db.pool, account, site, &urls, StartCaps::NONE, None)
        .await
        .unwrap()
    {
        StartOutcome::Queued(id) => id,
        other => panic!("{other:?}"),
    };
    assert!(
        list_check_loop_once(&db.pool, "w", AddressPolicy::AllowPrivate, &settings())
            .await
            .unwrap()
    );
    let check = list_checks::get(&db.pool, site, id).await.unwrap().unwrap();
    assert_eq!(check.status, ListStatus::Done, "{:?}", check.failure_reason);
    let rows = list_checks::rows(&db.pool, id, None).await.unwrap();
    assert!(
        rows.iter()
            .all(|r| r.result.as_ref().unwrap().verdict == Verdict::RedirectTooLong)
    );
    // 40 results, each a listed address and one short hop: a few hundred bytes each.
    let stored: i64 = sqlx::query_scalar(
        "SELECT sum(octet_length(result::text)) FROM list_check_urls WHERE check_id = $1",
    )
    .bind(id)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert!(stored < 40 * 1024, "{stored} bytes stored");
    // The long targets were never requested.
    assert!(site_server.requests().iter().all(|r| r.path.len() < 100));
}

#[tokio::test]
async fn a_cancelled_running_check_keeps_what_it_checked() {
    let db = TestDb::new().await;
    let slow = codoseo_testkit::Page::html(&codoseo_testkit::html_page("Slow", &[]))
        .delayed(std::time::Duration::from_millis(400));
    let server = codoseo_testkit::SiteBuilder::new()
        .every_path(slow)
        .start()
        .await;
    let (account, site) = owned_site(&db, server.url("/").as_str()).await;
    // One request at a time.
    sqlx::query("UPDATE sites SET crawl_settings = '{\"requests_per_sec\": 1}' WHERE id = $1")
        .bind(site)
        .execute(&db.pool)
        .await
        .unwrap();
    let urls: Vec<String> = (0..20)
        .map(|i| server.url(&format!("/p{i}")).to_string())
        .collect();
    let id = match list_checks::start(&db.pool, account, site, &urls, StartCaps::NONE, None)
        .await
        .unwrap()
    {
        StartOutcome::Queued(id) => id,
        other => panic!("{other:?}"),
    };
    let worker = tokio::spawn({
        let pool = db.pool.clone();
        async move {
            list_check_loop_once(&pool, "w", AddressPolicy::AllowPrivate, &settings())
                .await
                .unwrap()
        }
    });
    // Once it has checked a couple, the owner cancels.
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        let c = list_checks::get(&db.pool, site, id).await.unwrap().unwrap();
        if c.progress.is_some_and(|p| p.done >= 2) {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "no progress");
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(
        list_checks::cancel(&db.pool, site, id).await.unwrap(),
        list_checks::CancelOutcome::Stopping
    );
    assert!(worker.await.unwrap());
    let check = list_checks::get(&db.pool, site, id).await.unwrap().unwrap();
    assert_eq!(check.status, ListStatus::Cancelled);
    let rows = list_checks::rows(&db.pool, id, None).await.unwrap();
    let results: Vec<_> = rows.into_iter().map(|r| r.result.unwrap()).collect();
    let checked = results.iter().filter(|r| r.verdict == Verdict::Ok).count();
    let skipped = results
        .iter()
        .filter(|r| r.verdict == Verdict::NotChecked)
        .count();
    assert!(checked >= 2, "{checked} checked");
    assert!(skipped >= 5, "{skipped} skipped");
    assert_eq!(checked + skipped, 20);
    assert!(
        server.hits() < 20,
        "it stopped early: {} requests",
        server.hits()
    );
}

#[tokio::test]
async fn clean_shutdowns_hand_a_list_check_back_and_never_fail_it() {
    let db = TestDb::new().await;
    let site = codoseo_testkit::SiteBuilder::new()
        .html("/", "Home", &[])
        .every_path(
            codoseo_testkit::Page::html("<title>A page</title>")
                .delayed(std::time::Duration::from_millis(400)),
        )
        .start()
        .await;
    let (account, site_id) = owned_site(&db, site.url("/").as_str()).await;
    let urls: Vec<String> = (0..20)
        .map(|i| site.url(&format!("/p/{i}")).to_string())
        .collect();
    let id = match list_checks::start(&db.pool, account, site_id, &urls, StartCaps::NONE, None)
        .await
        .unwrap()
    {
        StartOutcome::Queued(id) => id,
        other => panic!("not queued: {other:?}"),
    };
    let state = |pool: sqlx::PgPool| async move {
        sqlx::query_as::<_, (String, i16, Option<String>)>(
            "SELECT status, attempt, worker_id FROM list_checks WHERE id = $1",
        )
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap()
    };
    // Three deploys in a row, each cutting the check off partway.
    for deploy in 0..3 {
        let shutdown = tokio_util::sync::CancellationToken::new();
        let worker = {
            let pool = db.pool.clone();
            let shutdown = shutdown.clone();
            tokio::spawn(async move {
                codoseo::worker::worker_loop(
                    &pool,
                    &CrawlQueue::new(pool.clone()),
                    &JobQueue::new(pool.clone()),
                    &format!("w{deploy}"),
                    DEFAULT_MEMORY_BUDGET,
                    AddressPolicy::AllowPrivate,
                    WorkerSettings {
                        // The smallest budget: 2 s to finish, then handed back.
                        stop_budget: std::time::Duration::from_secs(8),
                        ..settings()
                    },
                    shutdown,
                )
                .await
            })
        };
        let started = std::time::Instant::now();
        while state(db.pool.clone()).await.0 != "running" {
            assert!(started.elapsed() < std::time::Duration::from_secs(10));
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        shutdown.cancel();
        tokio::time::timeout(std::time::Duration::from_secs(10), worker)
            .await
            .expect("the worker stops within its budget")
            .unwrap();
        assert_eq!(
            state(db.pool.clone()).await,
            ("queued".to_owned(), 0, None),
            "deploy {deploy}: handed back, its attempt unchanged"
        );
    }
    // The next worker runs it to the end.
    assert!(
        list_check_loop_once(&db.pool, "last", AddressPolicy::AllowPrivate, &settings())
            .await
            .unwrap()
    );
    assert_eq!(state(db.pool.clone()).await.0, "done");
}
