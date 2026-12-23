//! Anonymous usage data on both sides: `POST /telemetry` and the admin card on the hosted
//! service, and the owner's switch on a self-hosted install's Account page.

mod support;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use codoseo_web::Config;
use serde_json::{Value, json};
use support::{TestApp, TestResponse, cloud_config, cloud_config_with};
use uuid::Uuid;

fn ping() -> Value {
    json!({
        "schema": 1,
        "install_id": Uuid::new_v4(),
        "version": "0.1.0",
        "os": "linux",
        "arch": "x86_64",
        "sites": "2-5",
        "users": "1",
        "crawls_30d": "21-100",
    })
}

/// As an install sends it: from no page of ours, so never with this app's `Origin`.
async fn send(app: &TestApp, body: String) -> TestResponse {
    app.send(
        Request::post("/telemetry")
            .header("content-type", "application/json")
            .header("origin", "https://elsewhere.example")
            .header("cf-connecting-ip", "203.0.113.9")
            .body(Body::from(body))
            .unwrap(),
    )
    .await
}

async fn stored(app: &TestApp) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM telemetry_installs")
        .fetch_one(app.pool())
        .await
        .unwrap()
}

#[tokio::test]
async fn the_hosted_service_keeps_a_ping_and_nothing_about_its_sender() {
    let app = TestApp::with_config(cloud_config()).await;
    let p = ping();
    for _ in 0..2 {
        let res = send(&app, p.to_string()).await;
        assert_eq!(res.status, StatusCode::NO_CONTENT, "{}", res.body);
        assert!(res.header("set-cookie").is_none());
    }
    let rows: Vec<Value> = sqlx::query_scalar("SELECT to_jsonb(t) FROM telemetry_installs t")
        .fetch_all(app.pool())
        .await
        .unwrap();
    assert_eq!(rows.len(), 1, "a repeat is the same install");
    assert_eq!(rows[0]["install_id"], p["install_id"]);
    assert_eq!(rows[0]["crawls_30d"], "21-100");
    assert!(!rows[0].to_string().contains("203.0.113.9"));
}

#[tokio::test]
async fn anything_that_is_not_a_ping_is_refused_and_not_stored() {
    let app = TestApp::with_config(cloud_config()).await;
    let with = |field: &str, value: Value| {
        let mut p = ping();
        p[field] = value;
        p.to_string()
    };
    for bad in [
        String::new(),
        "{}".to_owned(),
        with("host", json!("seo.example.com")),
        with("sites", json!(37)),
        with("sites", json!("37")),
        with("schema", json!(2)),
        with("install_id", json!("me@example.com")),
        with("version", json!("<script>")),
    ] {
        let res = send(&app, bad.clone()).await;
        assert_eq!(res.status, StatusCode::BAD_REQUEST, "{bad}");
    }
    let res = send(&app, with("version", json!("1".repeat(5000)))).await;
    assert_eq!(res.status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(stored(&app).await, 0);
}

#[tokio::test]
async fn a_self_hosted_install_receives_none() {
    let app = TestApp::new().await;
    assert_eq!(
        send(&app, ping().to_string()).await.status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(stored(&app).await, 0);

    let (_, owner) = app.login("owner@example.com").await;
    let admin = app.get("/admin", Some(&owner)).await;
    assert_eq!(admin.status, StatusCode::OK);
    assert!(!admin.body.contains(r#"id="installs""#));
}

#[tokio::test]
async fn the_admin_page_counts_the_installs() {
    let app =
        TestApp::with_config(cloud_config_with(&[("ADMIN_EMAILS", "boss@example.com")])).await;
    let (_, boss) = app.login("boss@example.com").await;
    let body = app.get("/admin", Some(&boss)).await.body;
    assert!(body.contains(r#"data-installs="active in 7 days">0<"#));
    assert!(!body.contains("data-installs-split"));

    for _ in 0..3 {
        send(&app, ping().to_string()).await;
    }
    let body = app.get("/admin", Some(&boss)).await.body;
    for needle in [
        r#"data-installs="active in 7 days">3<"#,
        r#"data-installs="new in 30 days">3<"#,
        r#"data-installs-split="0.1.0">3<"#,
        r#"data-installs-split="linux x86_64">3<"#,
        r#"data-installs-split="2-5">3<"#,
    ] {
        assert!(body.contains(needle), "{needle}: {body}");
    }
}

const SWITCH: &str = r#"aria-label="Share anonymous usage data""#;

#[tokio::test]
async fn the_owner_sees_what_is_sent_and_can_turn_it_off() {
    let app = TestApp::new().await;
    let (_, owner) = app.login("owner@example.com").await;
    let (_, member) = app.login("member@example.com").await;

    let body = app.get("/account", Some(&owner)).await.body;
    assert!(body.contains(&format!(r#"aria-checked="true" {SWITCH}"#)));
    assert!(body.contains("See exactly what is sent"));
    // Two accounts, and an ID the scheduler has yet to make.
    for needle in [
        "&#34;users&#34;: &#34;2-5&#34;",
        "random, not made yet",
        env!("CARGO_PKG_VERSION"),
    ] {
        assert!(body.contains(needle), "{needle}: {body}");
    }

    // Only the owner has the switch, on the page and behind it.
    assert!(
        !app.get("/account", Some(&member))
            .await
            .body
            .contains(SWITCH)
    );
    let res = app
        .post("/account/telemetry", "on=false", Some(&member))
        .await;
    assert_eq!(res.status, StatusCode::FORBIDDEN);
    let enabled = || codoseo_store::telemetry::enabled(app.pool());
    assert!(enabled().await.unwrap());

    let res = app
        .post("/account/telemetry", "on=false", Some(&owner))
        .await;
    assert_eq!(res.location(), Some("/account"));
    assert!(!enabled().await.unwrap());
    let body = app.get("/account", Some(&owner)).await.body;
    assert!(body.contains(&format!(r#"aria-checked="false" {SWITCH}"#)));
    assert!(body.contains("Off. Nothing is sent."));

    app.post("/account/telemetry", "on=true", Some(&owner))
        .await;
    assert!(enabled().await.unwrap());
}

#[tokio::test]
async fn a_variable_that_turns_it_off_is_named_and_the_switch_goes() {
    let config =
        Config::from_lookup(|k| (k == "DO_NOT_TRACK").then(|| "1".to_owned())).expect("config");
    let app = TestApp::with_config(config).await;
    let (_, owner) = app.login("owner@example.com").await;
    let body = app.get("/account", Some(&owner)).await.body;
    assert!(body.contains("<code>DO_NOT_TRACK</code> is set for this install"));
    assert!(!body.contains(SWITCH));
}

#[tokio::test]
async fn the_hosted_service_has_no_switch() {
    let app = TestApp::with_config(cloud_config()).await;
    let (_, cookie) = app.login("ana@example.com").await;
    assert!(
        !app.get("/account", Some(&cookie))
            .await
            .body
            .contains(SWITCH)
    );
    let res = app
        .post("/account/telemetry", "on=false", Some(&cookie))
        .await;
    assert_eq!(res.status, StatusCode::FORBIDDEN);
}
