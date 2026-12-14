//! The public "pages crawled" counter: every finished crawl adds to it, free audits included; the
//! cloud landing shows it from memory, refreshed in the background every hour; the website count is
//! stored but shown only on `/admin`.

mod support;

use axum::http::StatusCode;
use codoseo_core::output::StopReason;
use support::{TestApp, cloud_config, cloud_config_with, page};
use uuid::Uuid;

/// A no-signup audit of `domain`, submitted from the landing page and finished with `pages` pages.
async fn free_audit(app: &TestApp, domain: &str, pages: usize) {
    let res = app.post("/audit", &format!("url={domain}"), None).await;
    assert_eq!(res.status, StatusCode::SEE_OTHER, "{}", res.body);
    let id = res.location().unwrap().strip_prefix("/audit/").unwrap();
    let crawl = Uuid::parse_str(id).unwrap();
    let pages = (0..pages)
        .map(|i| page(domain, &format!("/p{i}")))
        .collect();
    app.finalize_crawl(crawl, pages, Vec::new(), StopReason::Completed)
        .await;
}

#[tokio::test]
async fn finished_crawls_and_free_audits_count_on_the_cloud_landing() {
    let app =
        TestApp::with_config(cloud_config_with(&[("ADMIN_EMAILS", "boss@example.com")])).await;

    // A free audit, and a monitored crawl of the same domain.
    free_audit(&app, "example.com", 3).await;
    let (account, cookie) = app.login("boss@example.com").await;
    let site = app.site(&account, "example.com").await;
    let pages = (0..1200)
        .map(|i| page("example.com", &format!("/m{i}")))
        .collect();
    app.finished_crawl(&site, pages, Vec::new()).await;
    let totals = codoseo_store::stats::totals(app.pool()).await.unwrap();
    assert_eq!(
        (totals.pages_crawled, totals.crawls, totals.websites),
        (1203, 2, 1)
    );

    // The landing shows the page total, formatted.
    let res = app.get("/", None).await;
    assert_eq!(res.status, StatusCode::OK);
    assert!(
        res.body.contains(
            r#"<b id="pages-crawled" class="mono">1,203</b><span>pages audited so far</span>"#
        ),
        "{}",
        res.body
    );

    // The website count is stored but not public: only the admin page shows it.
    let landing = app.get("/", None).await.body;
    assert!(!landing.to_lowercase().contains("websites"), "{landing}");
    let admin = app.get("/admin", Some(&cookie)).await.body;
    assert!(
        admin.contains(r#"<b class="mono" data-total="websites">1</b>"#),
        "{admin}"
    );
    assert!(admin.contains(r#"<b class="mono" data-total="pages crawled">1,203</b>"#));
}

#[tokio::test]
async fn a_free_audit_on_its_own_counts() {
    let app = TestApp::with_config(cloud_config()).await;
    free_audit(&app, "solo.example", 5).await;
    assert!(
        app.get("/", None)
            .await
            .body
            .contains(r#"class="mono">5</b>"#)
    );

    // Once read, landing traffic doesn't go back to the database; the background refresh does.
    free_audit(&app, "other.example", 2).await;
    let stored = codoseo_store::stats::totals(app.pool()).await.unwrap();
    assert_eq!(stored.pages_crawled, 7);
    let body = app.get("/", None).await.body;
    assert!(
        body.contains(r#"class="mono">5</b>"#),
        "served from the cache"
    );
}

#[tokio::test]
async fn self_hosted_has_no_public_counter() {
    let app = TestApp::new().await;
    let (account, _) = app.login("owner@example.com").await;
    let site = app.site(&account, "example.com").await;
    app.finished_crawl(&site, vec![page("example.com", "/")], Vec::new())
        .await;

    // Signed out, `/` is the sign-in page there, never the landing.
    let res = app.get("/", None).await;
    assert_eq!(res.status, StatusCode::SEE_OTHER);
    let login = app.get("/login", None).await.body;
    assert!(!login.contains("pages-crawled"), "{login}");
}

#[tokio::test]
async fn the_background_refresh_fills_the_counter_and_stops_at_shutdown() {
    let app = TestApp::with_config(cloud_config()).await;
    free_audit(&app, "bg.example", 4).await;
    let cache = app.state.crawl_stats.clone();
    assert!(cache.cached().is_none(), "nothing read yet");

    let shutdown = tokio_util::sync::CancellationToken::new();
    let task = codoseo_web::crawl_stats::spawn_refresh(
        cache.clone(),
        app.pool().clone(),
        shutdown.clone(),
    );
    let read = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if let Some(t) = cache.cached() {
                return t.pages_crawled;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the first refresh runs at once");
    assert_eq!(read, 4);
    // The landing reads that number from memory.
    assert!(
        app.get("/", None)
            .await
            .body
            .contains(r#"class="mono">4</b>"#)
    );

    shutdown.cancel();
    tokio::time::timeout(std::time::Duration::from_secs(5), task)
        .await
        .expect("the refresh stops at shutdown")
        .unwrap();
}
