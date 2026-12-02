//! A site's crawl settings: saved per site, read back by the owner only, merged over the stored
//! object so keys the settings don't own stay, and the column always holds an object (0030).

mod support;

use codoseo_core::crawl_settings::{CrawlSettings, QueryParams};
use codoseo_core::pattern::PathPattern;
use codoseo_store::sites;
use support::TestDb;
use uuid::Uuid;

async fn account(db: &TestDb, email: &str) -> Uuid {
    sqlx::query_scalar("INSERT INTO accounts (email) VALUES ($1) RETURNING id")
        .bind(email)
        .fetch_one(&db.pool)
        .await
        .expect("insert account")
}

async fn site(db: &TestDb, account: Uuid, settings: serde_json::Value) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO sites (account_id, domain, start_url, crawl_settings) \
         VALUES ($1, 'shop.example', 'https://shop.example/', $2) RETURNING id",
    )
    .bind(account)
    .bind(settings)
    .fetch_one(&db.pool)
    .await
    .expect("insert site")
}

fn settings() -> CrawlSettings {
    CrawlSettings {
        exclude: vec![PathPattern("/cart/*".into())],
        include: Vec::new(),
        max_depth: Some(4),
        query_params: QueryParams::Strip(vec!["utm_*".into()]),
        subdomains: true,
        requests_per_sec: Some(2),
    }
}

#[tokio::test]
async fn settings_save_per_site_and_keep_keys_they_dont_own() {
    let db = TestDb::new().await;
    let ana = account(&db, "ana@example.com").await;
    let id = site(&db, ana, serde_json::json!({"max_pages": 40})).await;

    // Nothing saved yet: the defaults.
    assert_eq!(
        sites::crawl_settings(&db.pool, ana, id).await.unwrap(),
        Some(CrawlSettings::default())
    );
    assert!(
        sites::set_crawl_settings(&db.pool, ana, id, &settings())
            .await
            .unwrap()
    );
    assert_eq!(
        sites::crawl_settings(&db.pool, ana, id).await.unwrap(),
        Some(settings())
    );
    let stored: serde_json::Value =
        sqlx::query_scalar("SELECT crawl_settings FROM sites WHERE id = $1")
            .bind(id)
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(stored["max_pages"], 40, "the plan narrowing key stays");

    // Back to the defaults: every field is written, so nothing old lingers.
    assert!(
        sites::set_crawl_settings(&db.pool, ana, id, &CrawlSettings::default())
            .await
            .unwrap()
    );
    assert_eq!(
        sites::crawl_settings(&db.pool, ana, id).await.unwrap(),
        Some(CrawlSettings::default())
    );
}

#[tokio::test]
async fn another_account_can_neither_read_nor_write_them() {
    let db = TestDb::new().await;
    let ana = account(&db, "ana@example.com").await;
    let bo = account(&db, "bo@example.com").await;
    let id = site(&db, ana, serde_json::json!({})).await;
    assert_eq!(sites::crawl_settings(&db.pool, bo, id).await.unwrap(), None);
    assert!(
        !sites::set_crawl_settings(&db.pool, bo, id, &settings())
            .await
            .unwrap()
    );
    assert_eq!(
        sites::crawl_settings(&db.pool, ana, id).await.unwrap(),
        Some(CrawlSettings::default())
    );
}

#[tokio::test]
async fn the_column_only_holds_an_object() {
    let db = TestDb::new().await;
    let ana = account(&db, "ana@example.com").await;
    let id = site(&db, ana, serde_json::json!({})).await;
    let err = sqlx::query("UPDATE sites SET crawl_settings = '[]'::jsonb WHERE id = $1")
        .bind(id)
        .execute(&db.pool)
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("sites_crawl_settings_object"),
        "{err}"
    );
}
