//! The site's crawl settings in real worker crawls: every crawl of an owned site obeys them (the
//! excluded pages are never requested and the summary counts them), and a no-signup audit
//! ignores them.

#[allow(dead_code)]
mod support;

use codoseo::worker::{DEFAULT_MEMORY_BUDGET, worker_loop_once};
use codoseo_core::crawl::AddressPolicy;
use codoseo_core::crawl_settings::{CrawlSettings, QueryParams};
use codoseo_core::pattern::PathPattern;
use codoseo_store::crawl_queue::{CrawlQueue, CrawlTrigger};
use codoseo_store::jobs::JobQueue;
use codoseo_testkit::{SiteBuilder, TestSite};
use support::TestDb;

async fn shop() -> TestSite {
    SiteBuilder::new()
        .html(
            "/",
            "Home",
            &[
                "/shoes",
                "/cart/1",
                "/cart/2",
                "/search",
                "/shoes?utm_source=mail",
            ],
        )
        .html("/shoes", "Shoes", &["/cart/3"])
        .html("/cart/1", "Cart", &[])
        .html("/cart/2", "Cart", &[])
        .html("/cart/3", "Cart", &[])
        .html("/search", "Search", &[])
        .start()
        .await
}

fn settings() -> CrawlSettings {
    CrawlSettings {
        exclude: vec![PathPattern("/cart/*".into()), PathPattern("/search".into())],
        query_params: QueryParams::Strip(vec!["utm_*".into()]),
        requests_per_sec: Some(2),
        ..CrawlSettings::default()
    }
}

async fn run(db: &TestDb, site: uuid::Uuid, trigger: CrawlTrigger) -> serde_json::Value {
    let crawl_queue = CrawlQueue::new(db.pool.clone());
    let job_queue = JobQueue::new(db.pool.clone());
    let id = crawl_queue
        .enqueue(site, "example.test", trigger, 2, None, None)
        .await
        .expect("enqueue crawl");
    assert!(
        worker_loop_once(
            &db.pool,
            &crawl_queue,
            &job_queue,
            "test-worker",
            DEFAULT_MEMORY_BUDGET,
            AddressPolicy::AllowPrivate,
        )
        .await
        .expect("worker_loop_once")
    );
    let (status, summary): (String, serde_json::Value) =
        sqlx::query_as("SELECT status::text, summary FROM crawls WHERE id = $1")
            .bind(id)
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(status, "done");
    summary
}

#[tokio::test]
async fn every_crawl_of_an_owned_site_obeys_its_settings() {
    let db = TestDb::new().await;
    let server = shop().await;
    let account: uuid::Uuid = sqlx::query_scalar(
        "INSERT INTO accounts (email, email_canonical, plan) VALUES ('ana@example.com', \
         'ana@example.com', 'pro'::plan) RETURNING id",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    let site: uuid::Uuid = sqlx::query_scalar(
        "INSERT INTO sites (account_id, domain, start_url) VALUES ($1, 'example.test', $2) \
         RETURNING id",
    )
    .bind(account)
    .bind(server.url("/").as_str())
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert!(
        codoseo_store::sites::set_crawl_settings(&db.pool, account, site, &settings())
            .await
            .unwrap()
    );

    for trigger in [CrawlTrigger::Manual, CrawlTrigger::Schedule] {
        let summary = run(&db, site, trigger).await;
        assert_eq!(
            summary["report_summary"]["skipped_by_settings"], 4,
            "{trigger:?}: /cart/1, /cart/2, /cart/3 and /search"
        );
        assert_eq!(summary["report_summary"]["pages"], 2, "/ and /shoes");
    }
    for path in ["/cart/1", "/cart/2", "/cart/3", "/search"] {
        assert_eq!(server.path_hits(path), 0, "{path} was requested");
    }
    // The campaign tag was dropped: the tagged address is the same page as /shoes.
    assert_eq!(server.path_hits("/shoes?utm_source=mail"), 0);
}

#[tokio::test]
async fn a_no_signup_audit_ignores_crawl_settings() {
    let db = TestDb::new().await;
    let server = shop().await;
    let site = db
        .seed_site_with_settings(
            "example.test",
            server.url("/").as_str(),
            serde_json::to_value(settings()).unwrap(),
        )
        .await;
    let summary = run(&db, site, CrawlTrigger::Quick).await;
    assert!(
        summary["report_summary"]
            .get("skipped_by_settings")
            .is_none()
    );
    assert_eq!(server.path_hits("/cart/1"), 1);
    assert_eq!(server.path_hits("/search"), 1);
}
