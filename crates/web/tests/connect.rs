//! `/connect` (the hosted connector's public documentation) and `/support`: served on the
//! cloud only, indexable, in the sitemap and linked from the public footers.

mod support;

use axum::http::StatusCode;
use support::{TestApp, cloud_config};

async fn cloud() -> TestApp {
    TestApp::with_config(cloud_config()).await
}

#[tokio::test]
async fn the_connect_page_documents_the_free_connector() {
    let res = cloud().await.get("/connect", None).await;
    assert_eq!(res.status, StatusCode::OK);
    for needle in [
        r#"<link rel="canonical" href="https://codoseo.com/connect">"#,
        r#"<meta name="robots" content="index, follow"#,
        "<pre>https://codoseo.com/mcp</pre>",
        "claude mcp add --transport http codoseo https://codoseo.com/mcp",
        // Every tool the no-key tier serves is described.
        "<code>quick_audit</code>",
        "<code>get_audit</code>",
        "<code>get_issue_urls</code>",
        "<code>start_monitoring</code>",
        // What a reviewer and a user look for.
        "It needs no account and no API key.",
        "Up to 100 pages an audit.",
        "We never see your conversation",
        r#"href="/privacy""#,
        r#"href="/terms""#,
        r#"href="/support""#,
        "mailto:contact@codoseo.com",
    ] {
        assert!(res.body.contains(needle), "{needle}: {}", res.body);
    }
}

#[tokio::test]
async fn the_support_page_says_how_to_reach_us() {
    let res = cloud().await.get("/support", None).await;
    assert_eq!(res.status, StatusCode::OK);
    for needle in [
        r#"<h1 class="q-title">Support</h1>"#,
        r#"<link rel="canonical" href="https://codoseo.com/support">"#,
        r#"<meta name="robots" content="index, follow">"#,
        "mailto:contact@codoseo.com",
        "https://github.com/SafrowLabs/CodoSEO/issues",
        "Never send us a password or an API key.",
        r#"href="/connect""#,
        r#"href="/refunds""#,
    ] {
        assert!(res.body.contains(needle), "{needle}: {}", res.body);
    }
}

#[tokio::test]
async fn both_pages_are_in_the_sitemap_and_the_footers() {
    let app = cloud().await;
    let sitemap = app.get("/sitemap.xml", None).await.body;
    let landing = app.get("/", None).await.body;
    let legal = app.get("/privacy", None).await.body;
    for path in ["/connect", "/support"] {
        let loc = format!("<loc>https://codoseo.com{path}</loc>");
        assert!(sitemap.contains(&loc), "{loc}: {sitemap}");
        let link = format!(r#"href="{path}""#);
        assert!(landing.contains(&link), "the landing page links {path}");
        assert!(legal.contains(&link), "the small footer links {path}");
    }
}

#[tokio::test]
async fn a_self_hosted_install_serves_neither() {
    let app = TestApp::new().await;
    for path in ["/connect", "/support"] {
        assert_eq!(
            app.get(path, None).await.status,
            StatusCode::NOT_FOUND,
            "{path}"
        );
    }
}

#[tokio::test]
async fn the_privacy_policy_covers_audits_through_the_connector() {
    let res = cloud().await.get("/privacy", None).await;
    assert!(
        res.body.contains("never your conversation with it"),
        "{}",
        res.body
    );
}
