//! `/interest`: "Need bigger or JavaScript crawls? Tell us". Signed in it stores the account and
//! its plan; signed out it asks for an email behind the same gate as the other public email
//! forms (Turnstile, throwaway domains, suppressions, a per-client cap) and never sends one.
//! One row per address, updated on a second request, and gone with the account.

mod support;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::extract::{Form, State};
use axum::http::StatusCode;
use axum::routing::post;
use axum::{Json, Router};
use codoseo_core::output::StopReason;
use codoseo_core::plan::Plan;
use codoseo_store::suppressions::{self, Scope};
use codoseo_testkit::TestServer;
use support::{TestApp, cloud_config, cloud_config_with};
use uuid::Uuid;

const IP_HEADER: &str = "CF-Connecting-IP";

fn encode(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

#[derive(Debug, sqlx::FromRow)]
struct Row {
    account_id: Option<Uuid>,
    email: String,
    wants_bigger: bool,
    wants_js: bool,
    size_bucket: Option<String>,
    note: Option<String>,
    source: String,
    plan: Option<String>,
    has_ip: bool,
}

async fn rows(app: &TestApp) -> Vec<Row> {
    sqlx::query_as(
        "SELECT account_id, email, wants_bigger, wants_js, size_bucket, note, source, \
                plan::text AS plan, requester_ip_hash IS NOT NULL AS has_ip \
         FROM crawl_interest ORDER BY created_at, id",
    )
    .fetch_all(app.pool())
    .await
    .unwrap()
}

const THANKS: &str = "Thanks. We will email you when this is available.";

#[tokio::test]
async fn a_signed_in_request_stores_the_account_and_its_plan() {
    let app = TestApp::with_config(cloud_config()).await;
    let (account, cookie) = app
        .login_with_plan("ana@example.com", Some(Plan::Pro))
        .await;

    // The form is worded for the plan, and asks for no email.
    let page = app.get("/interest?from=billing", Some(&cookie)).await;
    assert_eq!(page.status, StatusCode::OK, "{}", page.body);
    for needle in [
        "Need bigger or JavaScript crawls?",
        "Your Pro plan crawls up to 10,000 pages each time",
        "Bigger crawls",
        "(more than 10,000 pages)",
        "Pages that need JavaScript",
        r#"name="from" value="billing""#,
        "We will reply to ana@example.com",
    ] {
        assert!(page.body.contains(needle), "missing {needle:?}");
    }
    assert!(!page.body.contains(r#"name="email""#));
    assert!(!page.body.contains("cf-turnstile"));

    let res = app
        .post_hx(
            "/interest",
            "bigger=1&js=1&size=50k_250k&note=An+online+shop&from=billing",
            Some(&cookie),
        )
        .await;
    assert_eq!(res.status, StatusCode::OK, "{}", res.body);
    assert!(res.body.contains(THANKS), "{}", res.body);
    assert!(
        !res.body.contains("<html"),
        "htmx gets the card alone: {}",
        res.body
    );

    let stored = rows(&app).await;
    assert_eq!(stored.len(), 1);
    let r = &stored[0];
    assert_eq!(r.account_id, Some(account.id));
    assert_eq!(r.email, "ana@example.com");
    assert!(r.wants_bigger && r.wants_js);
    assert_eq!(r.size_bucket.as_deref(), Some("50k_250k"));
    assert_eq!(r.note.as_deref(), Some("An online shop"));
    assert_eq!(r.source, "billing");
    assert_eq!(r.plan.as_deref(), Some("pro"));
    assert!(!r.has_ip, "a signed-in request keeps no client hash");
    assert!(app.mail.lock().unwrap().is_empty(), "nothing is emailed");
}

#[tokio::test]
async fn asking_again_updates_the_row_instead_of_adding_one() {
    let app = TestApp::with_config(cloud_config()).await;
    let (_, cookie) = app
        .login_with_plan("ana@example.com", Some(Plan::Lite))
        .await;
    let lite = app.get("/interest", Some(&cookie)).await.body;
    assert!(
        lite.contains("Your Lite plan crawls up to 5,000 pages each time, and Pro up to 10,000"),
        "{lite}"
    );
    app.post("/interest", "bigger=1&from=audit", Some(&cookie))
        .await;
    let res = app
        .post("/interest", "js=1&size=&from=account", Some(&cookie))
        .await;
    assert!(res.body.contains(THANKS), "{}", res.body);
    // A full page (no htmx) inside the app.
    assert!(res.body.contains("<html"), "{}", res.body);
    let stored = rows(&app).await;
    assert_eq!(stored.len(), 1, "{stored:?}");
    assert!(!stored[0].wants_bigger && stored[0].wants_js);
    assert_eq!(stored[0].size_bucket, None);
    assert_eq!(stored[0].source, "account");
    assert_eq!(stored[0].plan.as_deref(), Some("lite"));

    // Signed out, the same address in another spelling updates its row too.
    let anon = TestApp::with_config(cloud_config()).await;
    for (i, email) in ["Bo@Example.com", "bo+crawls@example.com"]
        .iter()
        .enumerate()
    {
        let res = anon
            .post_with_headers(
                "/interest",
                &format!("bigger=1&note=try+{i}&email={}&from=pricing", encode(email)),
                None,
                &[(IP_HEADER, "203.0.113.9")],
            )
            .await;
        assert!(res.body.contains(THANKS), "{}", res.body);
    }
    let stored = rows(&anon).await;
    assert_eq!(stored.len(), 1, "{stored:?}");
    assert_eq!(stored[0].note.as_deref(), Some("try 1"));
    assert_eq!(stored[0].email, "bo+crawls@example.com");
}

#[tokio::test]
async fn a_signed_out_request_cannot_overwrite_an_account_row() {
    let app = TestApp::with_config(cloud_config()).await;
    let (account, cookie) = app.login("ana@example.com").await;
    app.post("/interest", "js=1&note=mine", Some(&cookie)).await;
    let res = app
        .post(
            "/interest",
            "bigger=1&note=someone+else&email=ana%40example.com",
            None,
        )
        .await;
    // Thanked all the same: the form doesn't tell who has an account.
    assert!(res.body.contains(THANKS), "{}", res.body);
    let stored = rows(&app).await;
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].account_id, Some(account.id));
    assert_eq!(stored[0].note.as_deref(), Some("mine"));
}

#[tokio::test]
async fn the_form_checks_what_it_is_given() {
    let app = TestApp::with_config(cloud_config()).await;
    let (_, cookie) = app.login("ana@example.com").await;

    let none = app
        .post_hx("/interest", "note=hello&size=10k_50k", Some(&cookie))
        .await;
    assert!(none.body.contains("Tick at least one"), "{}", none.body);
    // What was typed is kept.
    assert!(none.body.contains(">hello</textarea>"), "{}", none.body);
    assert!(
        none.body.contains(r#"<option value="10k_50k" selected>"#),
        "{}",
        none.body
    );

    let long = "x".repeat(501);
    let res = app
        .post_hx("/interest", &format!("bigger=1&note={long}"), Some(&cookie))
        .await;
    assert!(
        res.body
            .contains("Keep the note to 500 characters or fewer"),
        "{}",
        res.body
    );
    // 500 characters, some of them more than one byte, is fine.
    let fits = encode(&"é".repeat(500));
    let res = app
        .post_hx("/interest", &format!("bigger=1&note={fits}"), Some(&cookie))
        .await;
    assert!(res.body.contains(THANKS), "{}", res.body);

    let res = app
        .post_hx("/interest", "bigger=1&size=huge", Some(&cookie))
        .await;
    assert_eq!(res.status, StatusCode::BAD_REQUEST);

    // Signed out: an address is required, and must look like one and not be a throwaway.
    for (email, message) in [
        ("", "look like an email address"),
        ("not-an-email", "look like an email address"),
        ("a@mailinator.com", "permanent email address"),
    ] {
        let res = app
            .post_hx(
                "/interest",
                &format!("bigger=1&email={}", encode(email)),
                None,
            )
            .await;
        assert!(res.body.contains(message), "{email}: {}", res.body);
    }
    assert_eq!(rows(&app).await.len(), 1, "only the valid request was kept");
}

/// A stand-in for Cloudflare's siteverify endpoint: `good-<action>` passes as a token solved for
/// that action on codoseo.com, anything else fails.
async fn fake_turnstile() -> (TestServer, Arc<Mutex<Vec<HashMap<String, String>>>>) {
    type Seen = Arc<Mutex<Vec<HashMap<String, String>>>>;
    async fn verify(
        State(seen): State<Seen>,
        Form(form): Form<HashMap<String, String>>,
    ) -> Json<serde_json::Value> {
        let token = form.get("response").cloned().unwrap_or_default();
        seen.lock().unwrap().push(form);
        let Some(rest) = token.strip_prefix("good-") else {
            return Json(serde_json::json!({ "success": false }));
        };
        let (action, host) = rest.split_once('@').unwrap_or((rest, "codoseo.com"));
        Json(serde_json::json!({ "success": true, "action": action, "hostname": host }))
    }
    let seen: Seen = Arc::default();
    let router = Router::new()
        .route("/verify", post(verify))
        .with_state(seen.clone());
    (TestServer::start(router).await, seen)
}

#[tokio::test]
async fn a_signed_out_request_passes_the_same_gate_as_the_other_email_forms() {
    let (server, seen) = fake_turnstile().await;
    let app = TestApp::with_config(cloud_config_with(&[
        ("TURNSTILE_SITE_KEY", "site-key-123"),
        ("TURNSTILE_SECRET", "shh-secret"),
        ("TURNSTILE_VERIFY_URL", &format!("{}/verify", server.base())),
    ]))
    .await;

    // The page asks for an email and carries Turnstile with its own action.
    let page = app.get("/interest?from=pricing", None).await;
    assert_eq!(page.status, StatusCode::OK);
    for needle in [
        "challenges.cloudflare.com/turnstile/v0/api.js",
        r#"data-sitekey="site-key-123" data-action="interest""#,
        r#"name="email""#,
        r#"name="from" value="pricing""#,
        "Our biggest plan crawls up to 10,000 pages each time",
    ] {
        assert!(page.body.contains(needle), "missing {needle:?}");
    }

    let form = "bigger=1&email=bo%40example.com&from=pricing";
    let missing = app.post_hx("/interest", form, None).await;
    assert_eq!(missing.status, StatusCode::FORBIDDEN);
    assert!(missing.body.contains("human"), "{}", missing.body);
    // A token solved for another form, or on a copy of the page elsewhere, is refused.
    for token in ["good-login", "good-unlock", "good-interest@phish.example"] {
        let res = app
            .post_hx(
                "/interest",
                &format!("{form}&cf-turnstile-response={token}"),
                None,
            )
            .await;
        assert_eq!(res.status, StatusCode::FORBIDDEN, "{token}");
    }
    assert!(rows(&app).await.is_empty());

    // Invalid input never reaches Cloudflare.
    let asked = seen.lock().unwrap().len();
    app.post_hx(
        "/interest",
        "email=bo%40example.com&cf-turnstile-response=good-interest",
        None,
    )
    .await;
    assert_eq!(seen.lock().unwrap().len(), asked);

    let good = app
        .post_with_headers(
            "/interest",
            &format!("{form}&cf-turnstile-response=good-interest"),
            None,
            &[(IP_HEADER, "203.0.113.9")],
        )
        .await;
    assert_eq!(good.status, StatusCode::OK, "{}", good.body);
    assert!(good.body.contains(THANKS), "{}", good.body);
    let stored = rows(&app).await;
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].account_id, None);
    assert_eq!(stored[0].plan, None);
    assert_eq!(stored[0].source, "pricing");
    assert!(
        stored[0].has_ip,
        "the daily-salted client hash, for the cap"
    );
    assert!(app.mail.lock().unwrap().is_empty(), "nothing is emailed");

    // Signed in, Cloudflare isn't asked.
    let (_, cookie) = app.login("ana@example.com").await;
    let asked = seen.lock().unwrap().len();
    let res = app.post_hx("/interest", "js=1", Some(&cookie)).await;
    assert!(res.body.contains(THANKS), "{}", res.body);
    assert_eq!(seen.lock().unwrap().len(), asked);
}

#[tokio::test]
async fn turnstile_fails_closed_when_the_verifier_is_down() {
    let app = TestApp::with_config(cloud_config_with(&[
        ("TURNSTILE_SITE_KEY", "site-key-123"),
        ("TURNSTILE_SECRET", "shh-secret"),
        ("TURNSTILE_VERIFY_URL", "http://127.0.0.1:9/verify"),
    ]))
    .await;
    let res = app
        .post_hx(
            "/interest",
            "bigger=1&email=bo%40example.com&cf-turnstile-response=good-interest",
            None,
        )
        .await;
    assert_eq!(res.status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(rows(&app).await.is_empty());
}

#[tokio::test]
async fn suppressed_addresses_and_busy_clients_are_refused() {
    let app = TestApp::with_config(cloud_config()).await;
    suppressions::add(app.pool(), "gone@example.com", Scope::All, "opt_out")
        .await
        .unwrap();
    let res = app
        .post("/interest", "bigger=1&email=Gone%2Bx%40Example.com", None)
        .await;
    assert!(
        res.body.contains("asked us not to email it"),
        "{}",
        res.body
    );
    assert!(rows(&app).await.is_empty());

    let ask = |email: String, ip: &'static str| {
        let app = &app;
        async move {
            app.post_with_headers(
                "/interest",
                &format!("bigger=1&email={}", encode(&email)),
                None,
                &[(IP_HEADER, ip)],
            )
            .await
        }
    };
    // Five addresses from one client in an hour.
    for i in 0..5 {
        let res = ask(format!("person{i}@example.com"), "203.0.113.9").await;
        assert!(res.body.contains(THANKS), "{i}: {}", res.body);
    }
    let res = ask("person5@example.com".to_owned(), "203.0.113.9").await;
    assert_eq!(res.status, StatusCode::TOO_MANY_REQUESTS, "{}", res.body);
    assert!(res.body.contains("from your connection"), "{}", res.body);
    // Changing one of its own requests still works; another client is fine.
    let res = ask("person0@example.com".to_owned(), "203.0.113.9").await;
    assert!(res.body.contains(THANKS), "{}", res.body);
    let res = ask("person5@example.com".to_owned(), "203.0.113.10").await;
    assert!(res.body.contains(THANKS), "{}", res.body);
    assert_eq!(rows(&app).await.len(), 6);
    assert!(app.mail.lock().unwrap().is_empty());
}

#[tokio::test]
async fn the_link_is_on_the_pricing_section_billing_account_and_a_capped_audit() {
    let app = TestApp::with_config(cloud_config()).await;
    let landing = app.get("/", None).await.body;
    assert!(
        landing.contains(r#"Need bigger or JavaScript crawls? <a href="/interest?from=pricing""#),
        "{landing}"
    );
    // The landing page itself still loads nothing from Cloudflare.
    assert!(!landing.contains("cf-turnstile"));

    for plan in [Plan::Free, Plan::Lite, Plan::Pro] {
        let email = format!("{plan:?}@example.com").to_lowercase();
        let (account, cookie) = app.login_with_plan(&email, Some(plan)).await;
        for (path, from) in [("/billing", "billing"), ("/account", "account")] {
            let body = app.get(path, Some(&cookie)).await.body;
            assert!(
                body.contains(&format!(
                    r#"Need bigger or JavaScript crawls? <a href="/interest?from={from}">Tell us</a>"#
                )),
                "{plan:?} {path}: {body}"
            );
        }
        // An audit that stopped at the page limit links it from the chip; a complete one doesn't.
        let site = app
            .site(&account, &format!("{}.example.com", plan_slug(plan)))
            .await;
        app.finished_crawl(&site, vec![support::page(&site.domain, "/")], vec![])
            .await;
        let audit = app
            .get(&format!("/s/{}/audit", site.id), Some(&cookie))
            .await
            .body;
        assert!(!audit.contains("/interest?from=audit"), "{audit}");
        let crawl: Uuid = sqlx::query_scalar(
            "INSERT INTO crawls (site_id, domain, trigger, priority, status, worker_id, \
                                 started_at, heartbeat_at) \
             VALUES ($1, $2, 'manual', 2, 'running', 'test-worker', now(), now()) RETURNING id",
        )
        .bind(site.id)
        .bind(&site.domain)
        .fetch_one(app.pool())
        .await
        .unwrap();
        app.finalize_crawl(
            crawl,
            vec![support::page(&site.domain, "/")],
            vec![],
            StopReason::PageLimit,
        )
        .await;
        let audit = app
            .get(&format!("/s/{}/audit", site.id), Some(&cookie))
            .await
            .body;
        assert!(audit.contains("page limit reached"), "{audit}");
        assert!(
            audit.contains(r#"<a class="au-itr" href="/interest?from=audit">"#),
            "{audit}"
        );
    }
}

fn plan_slug(plan: Plan) -> &'static str {
    match plan {
        Plan::Free => "free",
        Plan::Lite => "lite",
        Plan::Pro => "pro",
        Plan::SelfHosted => "self",
    }
}

#[tokio::test]
async fn self_hosted_has_no_form_and_no_links() {
    let app = TestApp::new().await;
    let (_, cookie) = app.login("ana@example.com").await;
    assert_eq!(
        app.get("/interest", Some(&cookie)).await.status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        app.post("/interest", "bigger=1", Some(&cookie))
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    let account = app.get("/account", Some(&cookie)).await.body;
    assert!(!account.contains("/interest"), "{account}");
}

#[tokio::test]
async fn deleting_an_account_deletes_its_request() {
    let app = TestApp::with_config(cloud_config()).await;
    let (account, cookie) = app.login("ana@example.com").await;
    app.post("/interest", "bigger=1", Some(&cookie)).await;
    app.post("/interest", "js=1&email=bo%40example.com", None)
        .await;
    assert_eq!(rows(&app).await.len(), 2);
    sqlx::query("DELETE FROM accounts WHERE id = $1")
        .bind(account.id)
        .execute(app.pool())
        .await
        .unwrap();
    let left = rows(&app).await;
    assert_eq!(left.len(), 1, "{left:?}");
    assert_eq!(left[0].email, "bo@example.com");
}

#[tokio::test]
async fn admins_see_the_totals_and_the_requests() {
    let app =
        TestApp::with_config(cloud_config_with(&[("ADMIN_EMAILS", "boss@example.com")])).await;
    let (_, pro) = app
        .login_with_plan("pro@example.com", Some(Plan::Pro))
        .await;
    app.post(
        "/interest",
        "bigger=1&js=1&size=250k_plus&note=A+big+%3Cb%3Eshop%3C%2Fb%3E",
        Some(&pro),
    )
    .await;
    app.post(
        "/interest",
        "js=1&email=bo%40example.com&from=pricing",
        None,
    )
    .await;

    let (_, boss) = app.login("boss@example.com").await;
    let res = app.get("/admin", Some(&boss)).await;
    assert_eq!(res.status, StatusCode::OK);
    let b = &res.body;
    for (label, value) in [
        ("people asked", "2"),
        ("bigger crawls", "1"),
        ("JavaScript pages", "2"),
        ("both", "1"),
        ("signed in", "1"),
        ("said more than 250,000", "1"),
        ("didn't say a size", "1"),
        ("on Pro", "1"),
    ] {
        let label = label.replace('\'', "&#39;");
        assert!(
            b.contains(&format!(r#"data-interest="{label}">{value}</b>"#)),
            "missing {label} = {value}: {b}"
        );
    }
    assert!(b.contains("pro@example.com"));
    assert!(b.contains("bo@example.com"));
    assert!(b.contains("from pricing"));
    // Notes are escaped.
    assert!(b.contains("A big &#60;b&#62;shop&#60;/b&#62;"), "{b}");

    // Everyone else gets a 404, as before.
    let res = app.get("/admin", Some(&pro)).await;
    assert_eq!(res.status, StatusCode::NOT_FOUND);
}
