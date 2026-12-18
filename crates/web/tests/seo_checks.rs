//! `/seo`, the list of SEO checks, and the public pages nothing linked to before: each one is
//! reachable from the landing page and the small footer. The SEO checks live at `/Seo`, the
//! address an old link from outside uses, and `/seo` and `/SEO` land there.

mod support;

use axum::http::StatusCode;
use support::{TestApp, cloud_config};

#[tokio::test]
async fn the_seo_page_lists_the_checks_with_their_scores() {
    let app = TestApp::with_config(cloud_config()).await;
    let res = app.get("/Seo", None).await;
    assert_eq!(res.status, StatusCode::OK);
    assert!(res.body.contains("<h1"), "one main heading");
    assert!(
        res.body.contains("Page returns a 4xx error"),
        "{}",
        res.body
    );
    assert!(res.body.contains(r#"href="/svss#seo-http-4xx""#));
    assert!(res.body.contains(r#"content="index, follow"#));
    for old in ["/seo", "/SEO"] {
        let res = app.get(old, None).await;
        assert_eq!(res.status, StatusCode::PERMANENT_REDIRECT, "{old}");
        assert_eq!(res.header("location"), Some("/Seo"), "{old}");
    }
}

#[tokio::test]
async fn old_paths_linked_from_elsewhere_redirect() {
    let app = TestApp::with_config(cloud_config()).await;
    for (old, to) in [
        ("/what-is-seo", "/Seo"),
        ("/Order_Content", "/"),
        ("/Wordpress_webdesign", "/"),
    ] {
        let res = app.get(old, None).await;
        assert_eq!(res.status, StatusCode::PERMANENT_REDIRECT, "{old}");
        assert_eq!(res.header("location"), Some(to), "{old}");
    }
}

#[tokio::test]
async fn no_public_page_is_an_orphan() {
    let app = TestApp::with_config(cloud_config()).await;
    let landing = app.get("/", None).await.body;
    let footer = app.get("/privacy", None).await.body;
    let sitemap = app.get("/sitemap.xml", None).await.body;
    for path in ["/demo", "/ai-bots", "/svss", "/Seo"] {
        let href = format!(r#"href="{path}""#);
        assert!(landing.contains(&href), "the landing page links {path}");
        assert!(footer.contains(&href), "the small footer links {path}");
        assert!(
            sitemap.contains(&format!("<loc>https://codoseo.com{path}</loc>")),
            "{path} is in the sitemap"
        );
    }
    // The landing page links straight to where a plan is bought, not through a redirect.
    assert!(!landing.contains(r#"href="/billing""#));
}

#[tokio::test]
async fn pages_send_hsts_and_a_content_security_policy() {
    let app = TestApp::with_config(cloud_config()).await;
    let res = app.get("/Seo", None).await;
    assert_eq!(
        res.header("strict-transport-security"),
        Some("max-age=31536000")
    );
    let csp = res.header("content-security-policy").unwrap();
    assert!(csp.contains("frame-ancestors 'none'"), "{csp}");
    assert!(
        !csp.contains("script-src"),
        "scripts stay unrestricted: {csp}"
    );
}
