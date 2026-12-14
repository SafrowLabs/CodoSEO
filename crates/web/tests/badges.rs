//! The landing page's "Listed on" directory badges, read from `LANDING_BADGES` at startup.

mod support;

use axum::http::StatusCode;
use support::{TestApp, cloud_config, cloud_config_with};

const APPROVED: &str = r#"<a href="https://approved.tools/codoseo.com/?ref=badge" target="_blank"><img src="https://approved.tools/badge/codoseo.com.svg" alt="Approved on approved.tools" width="200" height="54"></a>"#;
const SECOND: &str = r#"<a href="https://dir.example/codoseo"><img src="https://dir.example/badge.png" alt="On dir" width="150" height="50" onerror="alert(1)"></a>"#;

#[tokio::test]
async fn no_badges_means_no_row() {
    let app = TestApp::with_config(cloud_config()).await;
    let body = app.get("/", None).await.body;
    assert!(!body.contains("data-badge-rail"), "{body}");
}

#[tokio::test]
async fn the_landing_shows_the_badges_in_order_without_their_markup() {
    let badges = format!("{APPROVED}\n{SECOND}");
    let app = TestApp::with_config(cloud_config_with(&[("LANDING_BADGES", &badges)])).await;
    let res = app.get("/", None).await;
    assert_eq!(res.status, StatusCode::OK);
    let body = res.body;
    assert!(body.contains("data-badge-rail"), "{body}");
    let first = body
        .find(r#"alt="Approved on approved.tools""#)
        .expect("first badge");
    let second = body.find(r#"alt="On dir""#).expect("second badge");
    assert!(first < second, "in the order given");
    // Drawn at the row's height, keeping each badge's ratio.
    assert!(body.contains(r#"width="148" height="40""#), "{body}");
    assert!(body.contains(r#"width="120" height="40""#), "{body}");
    // Only the checked fields reach the page.
    assert!(!body.contains("onerror"), "{body}");
    assert!(body.contains("approved.tools") && body.contains("ref=badge"));
}

#[test]
fn a_bad_badge_stops_startup_with_the_reason() {
    let err = codoseo_web::Config::from_lookup(|k| match k {
        "CODOSEO_MODE" => Some("cloud".into()),
        "BASE_URL" => Some("https://codoseo.com".into()),
        "SECRET_KEY" => Some("test-secret".into()),
        "SMTP_URL" => Some("smtp://127.0.0.1:2525".into()),
        "LANDING_BADGES" => Some(format!(
            r#"{APPROVED}<a href="http://x.io/"><img src="https://x.io/b.svg" alt="x" width="1" height="1"></a>"#
        )),
        _ => None,
    })
    .unwrap_err()
    .to_string();
    assert!(err.contains("LANDING_BADGES"), "{err}");
    assert!(err.contains("badge 2"), "{err}");
}
