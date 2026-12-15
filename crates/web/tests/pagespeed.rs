//! Page speed in the web app: nothing at all without a PageSpeed Insights key (no section, no
//! alert kinds, the API and MCP say it is off); with one, the Page speed section on the audit
//! (Lighthouse's scores, field vs lab clearly labelled, the note without field data, top fixes,
//! failed pages in plain words, the plan's upsell), its polling while tests run, the speed bar
//! in the score trend, and the REST route. The health score is never touched.

mod support;

use axum::body::Body;
use axum::http::{Method, Request, header};
use codoseo_core::pagespeed::parse;
use codoseo_core::plan::Plan;
use codoseo_store::api_keys::{self, CreateKeyOutcome};
use codoseo_store::pagespeed::{self as store, Outcome};
use codoseo_testkit::psi;
use codoseo_web::agent::keys;
use serde_json::Value;
use support::{TestApp, TestResponse, cloud_config, cloud_config_with, page};
use time::OffsetDateTime;
use url::Url;
use uuid::Uuid;

const DOMAIN: &str = "shop.test";

async fn app_on() -> TestApp {
    TestApp::with_config(cloud_config_with(&[("CODOSEO_PSI_KEY", "k")])).await
}

/// A finished crawl of three pages for an account on `plan`; returns the account, site, crawl
/// and cookie.
async fn crawled(
    app: &TestApp,
    plan: Plan,
) -> (codoseo_store::accounts::Account, Uuid, Uuid, String) {
    let (account, cookie) = app
        .login_with_plan(
            &format!("{}@example.com", Uuid::new_v4().simple()),
            Some(plan),
        )
        .await;
    let site = app.site(&account, DOMAIN).await;
    let crawl = app
        .finished_crawl(
            &site,
            vec![
                page(DOMAIN, "/"),
                page(DOMAIN, "/shop"),
                page(DOMAIN, "/broken"),
            ],
            Vec::new(),
        )
        .await;
    (account, site.id, crawl, cookie)
}

fn url(path: &str) -> Url {
    Url::parse(&format!("https://{DOMAIN}{path}")).unwrap()
}

fn done(fixture: &str) -> Outcome {
    Outcome::Done {
        result: Box::new(parse(&serde_json::from_str(fixture).unwrap()).unwrap()),
        fetched_at: OffsetDateTime::now_utc(),
        reused: false,
    }
}

/// Queues a run of `/`, `/shop` and `/broken` and tests them: the home page with field data,
/// `/shop` without any, `/broken` failed.
async fn tested_run(app: &TestApp, crawl: Uuid, desktop: bool) {
    store::enqueue(
        app.pool(),
        crawl,
        &[url("/"), url("/shop"), url("/broken")],
        desktop,
    )
    .await
    .unwrap()
    .unwrap();
    while let Some(t) = store::claim(app.pool(), "w").await.unwrap() {
        let outcome = match t.url.as_str() {
            u if u.ends_with("/shop") => done(psi::NO_FIELD),
            u if u.ends_with("/broken") => Outcome::Failed {
                error: "PageSpeed Insights could not test the page: the server answered 500"
                    .to_owned(),
            },
            _ => done(psi::MOBILE),
        };
        assert!(store::finish(app.pool(), &t, "w", &outcome).await.unwrap());
        store::settle(app.pool(), t.run_id).await.unwrap();
    }
}

fn section(body: &str) -> &str {
    let start = body.find("id=\"speed\"").expect("the section");
    let end = body[start..].find("</section>").unwrap() + start;
    &body[start..end]
}

async fn make_key(app: &TestApp, account: &codoseo_store::accounts::Account) -> String {
    let key = keys::generate();
    match api_keys::create(
        app.pool(),
        account.id,
        "test key",
        &key.hash,
        &key.prefix,
        api_keys::MAX_LIVE_KEYS,
    )
    .await
    .unwrap()
    {
        CreateKeyOutcome::Created(_) => key.plaintext,
        CreateKeyOutcome::LimitReached => panic!("at the cap"),
    }
}

async fn api_get(app: &TestApp, path: &str, key: &str) -> TestResponse {
    app.send(
        Request::builder()
            .method(Method::GET)
            .uri(path)
            .header(header::AUTHORIZATION, format!("Bearer {key}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await
}

#[tokio::test]
async fn without_a_key_nothing_of_it_shows() {
    let app = TestApp::with_config(cloud_config()).await;
    let (account, site, crawl, cookie) = crawled(&app, Plan::Pro).await;
    // Even with stored results (a key that was removed), nothing is read or shown.
    tested_run(&app, crawl, true).await;
    let res = app.get(&format!("/s/{site}/audit"), Some(&cookie)).await;
    assert_eq!(res.status, 200);
    assert!(!res.body.contains("id=\"speed\""));
    assert!(!res.body.contains("Page speed"));
    let res = app
        .get(&format!("/s/{site}/audit/speed"), Some(&cookie))
        .await;
    assert_eq!(res.status.as_u16(), 286);
    let res = app.get("/settings/alerts", Some(&cookie)).await;
    assert!(!res.body.contains("Core Web Vital failing"));
    let key = make_key(&app, &account).await;
    let res = api_get(&app, &format!("/api/v1/sites/{site}/pagespeed"), &key).await;
    assert_eq!(res.status, 404);
    assert!(res.body.contains("CODOSEO_PSI_KEY"), "{}", res.body);
}

#[tokio::test]
async fn free_before_its_first_test_is_told_what_comes() {
    let app = app_on().await;
    let (_, site, _, cookie) = crawled(&app, Plan::Free).await;
    let res = app.get(&format!("/s/{site}/audit"), Some(&cookie)).await;
    let s = section(&res.body);
    assert!(s.contains("Page speed"));
    assert!(s.contains("tests your home page on mobile after each crawl"));
    assert!(s.contains("The first test runs after the next crawl."));
    assert!(s.contains("Lite tests 5 main pages, Pro 10 on mobile and desktop."));
    assert!(s.contains("href=\"/billing\""));
    assert!(!s.contains('$'), "no prices");
    assert!(!s.contains('\u{2014}'), "no em dash");
    assert!(!s.contains("hx-get"), "nothing to poll for");
}

#[tokio::test]
async fn tests_under_way_poll_and_count() {
    let app = app_on().await;
    let (_, site, crawl, cookie) = crawled(&app, Plan::Lite).await;
    store::enqueue(app.pool(), crawl, &[url("/"), url("/shop")], false)
        .await
        .unwrap();
    let res = app.get(&format!("/s/{site}/audit"), Some(&cookie)).await;
    let s = section(&res.body);
    assert!(
        s.contains(&format!("hx-get=\"/s/{site}/audit/speed?n=2\"")),
        "{s}"
    );
    assert!(s.contains("0 of 2 done"), "{s}");
    let t = store::claim(app.pool(), "w").await.unwrap().unwrap();
    store::finish(app.pool(), &t, "w", &done(psi::MOBILE))
        .await
        .unwrap();
    let res = app
        .get(&format!("/s/{site}/audit/speed?n=2"), Some(&cookie))
        .await;
    assert_eq!(res.status, 200);
    assert!(res.body.contains("1 of 2 done"), "{}", res.body);
    assert!(res.body.contains("audit/speed?n=3"));
}

#[tokio::test]
async fn a_finished_run_shows_scores_vitals_fixes_and_failures() {
    let app = app_on().await;
    let (_, site, crawl, cookie) = crawled(&app, Plan::Pro).await;
    let health_before: Option<i16> =
        sqlx::query_scalar("SELECT health_score FROM crawls WHERE id = $1")
            .bind(crawl)
            .fetch_one(app.pool())
            .await
            .unwrap();
    tested_run(&app, crawl, true).await;
    let (speed, health): (Option<i16>, Option<i16>) =
        sqlx::query_as("SELECT speed_score, health_score FROM crawls WHERE id = $1")
            .bind(crawl)
            .fetch_one(app.pool())
            .await
            .unwrap();
    // The mean mobile Performance of the two tested pages, (72 + 38) / 2; the health score is
    // untouched.
    assert_eq!(speed, Some(55));
    assert_eq!(health, health_before);

    let res = app.get(&format!("/s/{site}/audit"), Some(&cookie)).await;
    let s = section(&res.body);
    assert!(!s.contains("hx-get"), "a finished run does not poll");
    assert!(s.contains("<b>55</b>"), "the speed score");
    // Lighthouse's four scores of the home page, labelled as a lab test.
    for label in ["Performance", "Accessibility", "Best Practices", "SEO"] {
        assert!(s.contains(label), "{label}");
    }
    assert!(s.contains("<b>72</b>") && s.contains("<b>88</b>") && s.contains("<b>96</b>"));
    assert!(s.contains("Lab test by Google"));
    // Field data, labelled as real users, for the page and the whole site.
    assert!(s.contains("Real users, last 28 days"));
    assert!(s.contains("this page") && s.contains("whole site"));
    assert!(s.contains("2.1 s"), "field LCP");
    assert!(s.contains("240 ms"), "field INP");
    assert!(s.contains("Core Web Vitals failed for real users of this page"));
    assert!(s.contains("Not in a lab test"), "no lab INP");
    // Top fixes.
    assert!(s.contains("Eliminate render-blocking resources"));
    assert!(s.contains("up to 760 ms"));
    // Every page and device, the failure in plain words.
    assert!(s.contains("/shop"));
    assert!(s.contains("Desktop"));
    assert!(s.contains("PageSpeed Insights could not test the page: the server answered 500"));
    assert!(!s.contains("See plans"), "Pro has nothing to upsell");
    assert!(!s.contains('\u{2014}'), "no em dash");
}

#[tokio::test]
async fn a_page_without_field_data_says_so() {
    let app = app_on().await;
    let (_, site, crawl, cookie) = crawled(&app, Plan::Free).await;
    store::enqueue(app.pool(), crawl, &[url("/")], false)
        .await
        .unwrap();
    let t = store::claim(app.pool(), "w").await.unwrap().unwrap();
    store::finish(app.pool(), &t, "w", &done(psi::NO_FIELD))
        .await
        .unwrap();
    store::settle(app.pool(), t.run_id).await.unwrap();
    let res = app.get(&format!("/s/{site}/audit"), Some(&cookie)).await;
    let s = section(&res.body);
    assert!(s.contains("No real-user data yet"), "{s}");
    assert!(s.contains("Chrome UX Report"));
    assert!(!s.contains("Core Web Vitals passed"));
}

#[tokio::test]
async fn the_trend_draws_a_speed_bar_and_the_grid_offers_the_alerts() {
    let app = app_on().await;
    let (account, site, first, cookie) = crawled(&app, Plan::Pro).await;
    let site_row = codoseo_store::sites::get_for_account(app.pool(), account.id, site)
        .await
        .unwrap()
        .unwrap();
    let second = app
        .finished_crawl(&site_row, vec![page(DOMAIN, "/")], Vec::new())
        .await;
    for (c, score) in [(first, 81), (second, 64)] {
        sqlx::query("UPDATE crawls SET speed_score = $2 WHERE id = $1")
            .bind(c)
            .bind(score as i16)
            .execute(app.pool())
            .await
            .unwrap();
    }
    let res = app.get(&format!("/s/{site}/audit"), Some(&cookie)).await;
    assert!(res.body.contains("tr-bar tr-speed"), "a speed bar");
    assert!(res.body.contains("Speed 64"), "the bar's title");
    let res = app.get("/settings/alerts", Some(&cookie)).await;
    assert!(res.body.contains("Core Web Vital failing"));
    assert!(res.body.contains("Performance score dropped"));
}

#[tokio::test]
async fn the_api_returns_the_newest_run() {
    let app = app_on().await;
    let (account, site, crawl, _) = crawled(&app, Plan::Pro).await;
    let key = make_key(&app, &account).await;
    let res = api_get(&app, &format!("/api/v1/sites/{site}/pagespeed"), &key).await;
    assert_eq!(res.status, 200);
    let v: Value = serde_json::from_str(&res.body).unwrap();
    assert!(v["note"].as_str().unwrap().contains("next crawl"));
    assert_eq!(v["tests"].as_array().unwrap().len(), 0);

    tested_run(&app, crawl, false).await;
    let res = api_get(&app, &format!("/api/v1/sites/{site}/pagespeed"), &key).await;
    assert_eq!(res.status, 200);
    let v: Value = serde_json::from_str(&res.body).unwrap();
    assert_eq!(v["crawl_id"], crawl.to_string());
    assert_eq!(v["status"], "done");
    assert_eq!(v["speed_score"], 55);
    let tests = v["tests"].as_array().unwrap();
    assert_eq!(tests.len(), 3);
    let home = &tests[0];
    assert_eq!(home["url"], url("/").as_str());
    assert_eq!(home["strategy"], "mobile");
    assert_eq!(home["scores"]["performance"], 72);
    assert_eq!(home["scores"]["best_practices"], 96);
    assert_eq!(home["lab"]["tbt_ms"], 269.0);
    assert_eq!(home["field_url"]["lcp"]["rating"], "good");
    assert_eq!(home["field_url"]["inp"]["rating"], "needs_improvement");
    assert_eq!(home["field_origin"]["lcp"]["rating"], "needs_improvement");
    assert_eq!(home["vitals"][0]["metric"], "lcp");
    assert_eq!(home["vitals"][0]["source"], "field");
    assert_eq!(home["opportunities"][0]["id"], "render-blocking-resources");
    assert!(tests[1].get("field_url").is_none());
    assert_eq!(tests[1]["vitals"][0]["source"], "lab");
    assert_eq!(tests[2]["status"], "failed");
    assert!(
        tests[2]["error"]
            .as_str()
            .unwrap()
            .contains("could not test")
    );
}
