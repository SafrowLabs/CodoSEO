//! A site's access settings in real worker crawls: self-hosted, the saved password, headers and
//! robots.txt choice apply; without the key, or on a no-signup audit, they never do. In the cloud,
//! an unverified site's settings are ignored without a request to the site, and a verified site
//! whose check can't be completed keeps them only while its proof is recent. Also measures what
//! switching "ignore robots.txt" on does to change detection and alerts.

#[allow(dead_code)]
mod support;

use codoseo::worker::access::for_crawl;
use codoseo::worker::{DEFAULT_MEMORY_BUDGET, WorkerSettings, worker_loop_once_with};
use codoseo_core::access::{Access, BasicAuth, Credentials, Secret, UserAgentChoice};
use codoseo_core::crawl::AddressPolicy;
use codoseo_notify::AccessKey;
use codoseo_store::crawl_queue::{CrawlQueue, CrawlTrigger};
use codoseo_store::jobs::JobQueue;
use codoseo_testkit::{SiteBuilder, TestSite};
use support::TestDb;

const USER: &str = "preview";
const PASS: &str = "launch-2026";

fn key() -> AccessKey {
    AccessKey::derive("worker-test-secret")
}

fn settings() -> WorkerSettings {
    WorkerSettings {
        access_key: Some(key()),
        ..WorkerSettings::default()
    }
}

fn creds() -> Credentials {
    Credentials {
        basic_auth: Some(BasicAuth {
            username: USER.into(),
            password: Secret::new(PASS),
        }),
        headers: Vec::new(),
    }
}

/// A staging site: behind a password, and its robots.txt blocks every robot.
async fn staging() -> TestSite {
    SiteBuilder::new()
        .basic_auth(USER, PASS)
        .robots(200, "User-agent: *\nDisallow: /\n")
        .html("/", "Home", &["/a"])
        .html("/a", "A", &[])
        .start()
        .await
}

async fn owned_site(db: &TestDb, start: &str) -> (uuid::Uuid, uuid::Uuid) {
    let account: uuid::Uuid = sqlx::query_scalar(
        "INSERT INTO accounts (email, email_canonical, plan) VALUES ('ana@example.com', \
         'ana@example.com', 'pro'::plan) RETURNING id",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    let site: uuid::Uuid = sqlx::query_scalar(
        "INSERT INTO sites (account_id, domain, start_url) VALUES ($1, 'staging.test', $2) \
         RETURNING id",
    )
    .bind(account)
    .bind(start)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    (account, site)
}

async fn save(db: &TestDb, account: uuid::Uuid, site: uuid::Uuid, ignore_robots: bool) {
    assert!(
        codoseo_store::site_access::save(
            &db.pool,
            &key(),
            account,
            site,
            ignore_robots,
            UserAgentChoice::Codoseobot,
            &creds(),
        )
        .await
        .unwrap()
    );
}

/// The reason a finished crawl stopped early.
fn stop(summary: &Option<serde_json::Value>) -> String {
    summary.as_ref().expect("a summary")["stop_reason"]["reason"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

/// Runs one crawl of `site`; returns its status, failure reason and summary.
async fn crawl_once(
    db: &TestDb,
    site: uuid::Uuid,
    trigger: CrawlTrigger,
    settings: &WorkerSettings,
) -> (
    uuid::Uuid,
    String,
    Option<String>,
    Option<serde_json::Value>,
) {
    let crawl_queue = CrawlQueue::new(db.pool.clone());
    let job_queue = JobQueue::new(db.pool.clone());
    let id = crawl_queue
        .enqueue(site, "staging.test", trigger, 2, None, None)
        .await
        .expect("enqueue crawl");
    assert!(
        worker_loop_once_with(
            &db.pool,
            &crawl_queue,
            &job_queue,
            "test-worker",
            DEFAULT_MEMORY_BUDGET,
            AddressPolicy::AllowPrivate,
            settings,
        )
        .await
        .expect("worker_loop_once")
    );
    let (status, reason, summary): (String, Option<String>, Option<serde_json::Value>) =
        sqlx::query_as("SELECT status::text, failure_reason, summary FROM crawls WHERE id = $1")
            .bind(id)
            .fetch_one(&db.pool)
            .await
            .unwrap();
    (id, status, reason, summary)
}

#[tokio::test]
async fn self_hosted_crawls_use_the_saved_password_and_robots_choice() {
    let db = TestDb::new().await;
    let server = staging().await;
    let (account, site) = owned_site(&db, server.url("/").as_str()).await;
    save(&db, account, site, true).await;

    let (_, status, reason, summary) =
        crawl_once(&db, site, CrawlTrigger::Manual, &settings()).await;
    assert_eq!(status, "done", "{reason:?}");
    let summary = summary.unwrap();
    assert_eq!(summary["report_summary"]["pages"], 2);
    // robots.txt was ignored for crawling, and the report still counts what it blocks.
    assert_eq!(summary["report_summary"]["robots_ignored"], 2);
    assert!(server.path_hits("/a") >= 1);
    // The settings never reach the stored summary.
    let text = summary.to_string();
    assert!(!text.contains(PASS) && !text.contains(USER), "{text}");
}

#[tokio::test]
async fn without_the_key_or_on_a_no_signup_audit_the_settings_never_apply() {
    let db = TestDb::new().await;
    let server = staging().await;
    let (account, site) = owned_site(&db, server.url("/").as_str()).await;
    save(&db, account, site, true).await;

    // A worker that can't open the credentials meets the login wall (the 401 page is recorded,
    // so the crawl ends with its stop reason rather than failing).
    let (_, _, _, summary) =
        crawl_once(&db, site, CrawlTrigger::Manual, &WorkerSettings::default()).await;
    assert_eq!(stop(&summary), "site requires a login");

    let (_, _, _, summary) = crawl_once(&db, site, CrawlTrigger::Quick, &settings()).await;
    assert_eq!(stop(&summary), "site requires a login");
    assert_eq!(server.path_hits("/a"), 0);
}

#[tokio::test]
async fn a_wrong_password_fails_the_crawl_with_a_plain_message() {
    let db = TestDb::new().await;
    let server = staging().await;
    let (account, site) = owned_site(&db, server.url("/").as_str()).await;
    let wrong = Credentials {
        basic_auth: Some(BasicAuth {
            username: USER.into(),
            password: Secret::new("not-it"),
        }),
        headers: Vec::new(),
    };
    codoseo_store::site_access::save(
        &db.pool,
        &key(),
        account,
        site,
        false,
        UserAgentChoice::Codoseobot,
        &wrong,
    )
    .await
    .unwrap();
    let (_, _, _, summary) = crawl_once(&db, site, CrawlTrigger::Manual, &settings()).await;
    let reason = stop(&summary);
    assert_eq!(
        reason,
        codoseo_crawler::preflight::AUTH_REJECTED_MSG,
        "stopped at once, with the message the screens turn into plain words"
    );
    assert_eq!(server.path_hits("/a"), 0);
    assert!(!summary.unwrap().to_string().contains("not-it"));
}

#[tokio::test]
async fn the_cloud_ignores_an_unverified_site_without_asking_it_anything() {
    let db = TestDb::new().await;
    let server = staging().await;
    let (account, site) = owned_site(&db, server.url("/").as_str()).await;
    save(&db, account, site, true).await;
    let start = server.url("/");

    let access = for_crawl(&db.pool, Some(&key()), site, &start, AddressPolicy::Public).await;
    assert_eq!(access, Access::default());
    assert_eq!(server.hits(), 0);

    // Self-hosted, the same saved settings apply.
    let access = for_crawl(
        &db.pool,
        Some(&key()),
        site,
        &start,
        AddressPolicy::AllowPrivate,
    )
    .await;
    assert!(access.ignore_robots);
    assert_eq!(access.credentials, creds());
}

#[tokio::test]
async fn a_verified_site_whose_check_cannot_finish_keeps_them_only_while_the_proof_is_recent() {
    let db = TestDb::new().await;
    let server = staging().await;
    let (account, site) = owned_site(&db, server.url("/").as_str()).await;
    save(&db, account, site, false).await;
    let start = server.url("/");
    // Verified a day ago. The cloud check can't reach a local address, so it can't finish.
    sqlx::query(
        "UPDATE sites SET verify_token = 'tok', verified_at = now() - interval '1 day', \
           verify_method = 'file', verify_seen_at = now() - interval '1 day' WHERE id = $1",
    )
    .bind(site)
    .execute(&db.pool)
    .await
    .unwrap();
    let access = for_crawl(&db.pool, Some(&key()), site, &start, AddressPolicy::Public).await;
    assert_eq!(access.credentials, creds());
    let (verified, error): (bool, Option<String>) =
        sqlx::query_as("SELECT verified_at IS NOT NULL, verify_error FROM sites WHERE id = $1")
            .bind(site)
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert!(verified, "an unfinished check never unverifies");
    assert!(error.is_some());

    // Seen too long ago: the crawl goes without them, still verified.
    sqlx::query("UPDATE sites SET verify_seen_at = now() - interval '30 days' WHERE id = $1")
        .bind(site)
        .execute(&db.pool)
        .await
        .unwrap();
    let access = for_crawl(&db.pool, Some(&key()), site, &start, AddressPolicy::Public).await;
    assert_eq!(access, Access::default());
    assert_eq!(server.hits(), 0, "the guard refused every check");
}

/// Switching "ignore robots.txt" on between two crawls: the changes the second crawl records
/// and the alert jobs it queues.
#[tokio::test]
async fn switching_robots_off_measures_the_changes_and_alerts_it_causes() {
    let db = TestDb::new().await;
    let server = SiteBuilder::new()
        .robots(200, "User-agent: *\nDisallow: /private/\n")
        .html(
            "/",
            "Home",
            &["/a", "/private/1", "/private/2", "/private/3"],
        )
        .html("/a", "A", &[])
        .html("/private/1", "P1", &[])
        .html("/private/2", "P2", &[])
        // A staging page that also says noindex (common before launch).
        .page(
            "/private/3",
            codoseo_testkit::Page::html(&codoseo_testkit::html_page("P3", &[]))
                .header("x-robots-tag", "noindex"),
        )
        .start()
        .await;
    let (account, site) = owned_site(&db, server.url("/").as_str()).await;
    let (first, status, _, _) = crawl_once(&db, site, CrawlTrigger::Manual, &settings()).await;
    assert_eq!(status, "done");
    assert_eq!(server.path_hits("/private/1"), 0);

    codoseo_store::site_access::save(
        &db.pool,
        &key(),
        account,
        site,
        true,
        UserAgentChoice::Codoseobot,
        &Credentials::default(),
    )
    .await
    .unwrap();
    let (second, status, _, _) = crawl_once(&db, site, CrawlTrigger::Manual, &settings()).await;
    assert_eq!(status, "done");
    assert!(server.path_hits("/private/1") >= 1);

    let changes: Vec<(String, String)> = sqlx::query_as(
        "SELECT kind::text, severity::text FROM changes WHERE crawl_id = $1 ORDER BY kind::text",
    )
    .bind(second)
    .fetch_all(&db.pool)
    .await
    .unwrap();
    let jobs: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM jobs WHERE kind = 'send_alert' AND payload->>'crawl_id' = $1",
    )
    .bind(second.to_string())
    .fetch_one(&db.pool)
    .await
    .unwrap();
    let first_changes: i64 = sqlx::query_scalar("SELECT count(*) FROM changes WHERE crawl_id = $1")
        .bind(first)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    eprintln!(
        "first crawl: {first_changes} changes; second crawl: {} changes {changes:?}; send_alert jobs: {jobs}",
        changes.len()
    );
    // What the owner caused by switching robots.txt off: the pages it disallows answer now
    // (status 0 to 200, a description and an H1 where there were none): digest kinds. The one
    // instant kind by default is became_noindex, for a key page that says noindex; every
    // instant change of a crawl goes out as one grouped message per channel.
    let instant: Vec<&str> = codoseo_store::alert_rules::DEFAULT_INSTANT
        .iter()
        .map(|k| k.slug())
        .collect();
    let routed: Vec<&str> = changes
        .iter()
        .map(|(k, _)| k.as_str())
        .filter(|k| instant.contains(k))
        .collect();
    assert_eq!(routed, ["became_noindex"], "{changes:?}");
    assert_eq!(jobs, 1, "one planning job for the crawl");
}

/// The check before a crawl, run against local sites (proof required as in the cloud): a site
/// whose proof is gone drops back to unverified and crawls without its settings; one whose proof
/// is there keeps them, with its headers sent since it proved itself before.
#[tokio::test]
async fn the_check_before_a_crawl_drops_a_site_whose_proof_is_gone() {
    use codoseo::worker::access::for_crawl_with;
    use codoseo_core::access::CustomHeader;
    let db = TestDb::new().await;
    let with_header = Credentials {
        headers: vec![CustomHeader {
            name: "X-Bypass".into(),
            value: Secret::new("hdr-value"),
        }],
        ..creds()
    };
    let proof = SiteBuilder::new()
        .basic_auth(USER, PASS)
        .page(
            "/.well-known/codoseo-verify.txt",
            codoseo_testkit::Page::status(200, "codoseo-verify=tok-present")
                .header("content-type", "text/plain"),
        )
        .start()
        .await;
    let gone = SiteBuilder::new().basic_auth(USER, PASS).start().await;
    let account: uuid::Uuid = sqlx::query_scalar(
        "INSERT INTO accounts (email, email_canonical, plan) VALUES ('ana@example.com', \
         'ana@example.com', 'pro'::plan) RETURNING id",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    for (server, token) in [(&proof, "tok-present"), (&gone, "tok-gone")] {
        let site: uuid::Uuid = sqlx::query_scalar(
            "INSERT INTO sites (account_id, domain, start_url, verify_token, verified_at, \
               verify_method, verify_seen_at) \
             VALUES ($1, 'x.test', $2, $3, now() - interval '1 day', 'file', now()) RETURNING id",
        )
        .bind(account)
        .bind(server.url("/").as_str())
        .bind(token)
        .fetch_one(&db.pool)
        .await
        .unwrap();
        codoseo_store::site_access::save(
            &db.pool,
            &key(),
            account,
            site,
            true,
            UserAgentChoice::Codoseobot,
            &with_header,
        )
        .await
        .unwrap();
        let access = for_crawl_with(
            &db.pool,
            Some(&key()),
            site,
            &server.url("/"),
            AddressPolicy::AllowPrivate,
            true,
        )
        .await;
        let verified: bool =
            sqlx::query_scalar("SELECT verified_at IS NOT NULL FROM sites WHERE id = $1")
                .bind(site)
                .fetch_one(&db.pool)
                .await
                .unwrap();
        if token == "tok-present" {
            assert!(access.ignore_robots && verified);
            assert!(
                server
                    .logged()
                    .iter()
                    .any(|r| r.header("x-bypass") == Some("hdr-value"))
            );
        } else {
            assert_eq!(access, Access::default(), "crawls without them");
            assert!(!verified, "dropped back to unverified");
        }
    }
}
