//! The rendered sample on the audit page and in the URL explorer: nothing at all when the
//! install has no browser; the upgrade prompt on Free; the next crawl's promise, the progress,
//! and the finished sample (finding counts, the comparison, failed pages) on paid plans; the
//! Rendered tab on sampled pages only.

#[allow(dead_code)]
mod support;

use codoseo_core::plan::Plan;
use codoseo_crawler::extract::extract;
use codoseo_render::{Pair, RenderStats, compare};
use codoseo_store::render::{self as store, PageOutcome, Tier};
use support::{TestApp, cloud_config, cloud_config_with, page};
use url::Url;
use uuid::Uuid;

const DOMAIN: &str = "shop.test";

async fn app_on() -> TestApp {
    TestApp::with_config(cloud_config_with(&[(
        "CODOSEO_RENDER_CDP_URL",
        "ws://render-gw:9223",
    )]))
    .await
}

/// A finished crawl of two pages for an account on `plan`; returns the site, crawl and cookie.
async fn crawled(app: &TestApp, plan: Plan) -> (Uuid, Uuid, String) {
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
            vec![page(DOMAIN, "/"), page(DOMAIN, "/shop")],
            Vec::new(),
        )
        .await;
    (site.id, crawl, cookie)
}

fn url(path: &str) -> Url {
    Url::parse(&format!("https://{DOMAIN}{path}")).unwrap()
}

/// A finished render of `path`: an app shell as served, a full page once rendered.
fn rendered_result(path: &str) -> PageOutcome {
    let u = url(path);
    let raw = extract(
        &u,
        Some("text/html"),
        br#"<html><head><title>Shop</title></head><body><div id="root"></div><script src="/a.js"></script><script src="/b.js"></script><script src="/c.js"></script></body></html>"#,
    );
    let words = "word ".repeat(150);
    let html = format!(
        "<html><head><title>Shop | Blue widgets</title></head><body><div id=\"root\"><h1>Blue widgets</h1><p>{words}</p><a href=\"/a\">a</a><a href=\"/b\">b</a></div></body></html>"
    );
    let rendered = extract(&u, Some("text/html"), html.as_bytes());
    let r = compare(&Pair {
        url: &u,
        raw: &raw,
        raw_bytes: 200,
        rendered: &rendered,
        stats: RenderStats::default(),
    });
    PageOutcome::Done {
        findings: r.findings.clone(),
        result: r.to_json(),
    }
}

async fn sample(app: &TestApp, crawl: Uuid) -> Uuid {
    store::enqueue(app.pool(), crawl, Tier::Priority, &[url("/"), url("/shop")])
        .await
        .unwrap()
        .unwrap()
}

/// Renders the sample's pages: the first as `rendered_result`, the second failed.
async fn render_all(app: &TestApp) {
    let p = store::claim(app.pool(), "w", 1).await.unwrap().unwrap();
    store::finish(app.pool(), p.sample_id, p.n, "w", &rendered_result("/"))
        .await
        .unwrap();
    let p = store::claim(app.pool(), "w", 1).await.unwrap().unwrap();
    let failed = PageOutcome::Failed {
        error: "The page took longer than 30 seconds to render".into(),
    };
    store::finish(app.pool(), p.sample_id, p.n, "w", &failed)
        .await
        .unwrap();
}

fn card(body: &str) -> &str {
    let start = body.find("id=\"render-card\"").expect("the card");
    let end = body[start..].find("</section>").unwrap() + start;
    &body[start..end]
}

#[tokio::test]
async fn without_a_browser_there_is_no_card_at_all() {
    let app = TestApp::with_config(cloud_config()).await;
    let (site, crawl, cookie) = crawled(&app, Plan::Pro).await;
    sample(&app, crawl).await;
    let res = app.get(&format!("/s/{site}/audit"), Some(&cookie)).await;
    assert_eq!(res.status, 200);
    assert!(!res.body.contains("JavaScript rendering"));
    assert!(!res.body.contains("render-card"));
    // Nor a Rendered tab, nor the card's endpoint content.
    let hash = format!("{:016x}", codoseo_core::url::url_hash(&url("/")));
    let res = app
        .get_hx(
            &format!("/s/{site}/explorer/detail?sel={hash}&tab=rendered"),
            Some(&cookie),
        )
        .await;
    assert!(!res.body.contains(">Rendered<"), "{}", res.body);
    let res = app
        .get(&format!("/s/{site}/audit/render"), Some(&cookie))
        .await;
    assert_eq!(res.status, 204);
}

#[tokio::test]
async fn free_sees_the_upgrade_prompt_without_prices() {
    let app = app_on().await;
    let (site, _, cookie) = crawled(&app, Plan::Free).await;
    let res = app.get(&format!("/s/{site}/audit"), Some(&cookie)).await;
    let c = card(&res.body);
    assert!(c.contains("JavaScript rendering"));
    assert!(c.contains(">sample<"));
    assert!(c.contains("Lite renders 10 key pages per crawl, Pro 20."));
    assert!(c.contains("href=\"/billing\""));
    assert!(!c.contains('$'), "no prices");
    assert!(!c.contains('\u{2014}'), "no em dash");
}

#[tokio::test]
async fn a_paid_plan_without_a_sample_yet_is_told_the_next_crawl_renders_one() {
    let app = app_on().await;
    let (site, _, cookie) = crawled(&app, Plan::Lite).await;
    let res = app.get(&format!("/s/{site}/audit"), Some(&cookie)).await;
    let c = card(&res.body);
    assert!(c.contains("The next crawl renders a sample of 10 key pages"));
    assert!(c.contains("Not a rendered crawl."));
}

#[tokio::test]
async fn a_rendering_sample_shows_its_progress_and_polls() {
    let app = app_on().await;
    let (site, crawl, cookie) = crawled(&app, Plan::Pro).await;
    sample(&app, crawl).await;
    let res = app.get(&format!("/s/{site}/audit"), Some(&cookie)).await;
    let c = card(&res.body);
    assert!(c.contains("Waiting for its turn to render 2 pages"), "{c}");
    assert!(c.contains(&format!("hx-get=\"/s/{site}/audit/render\"")));
    assert!(
        c.contains("A sample of 2 key pages rendered in headless Chrome. Not a rendered crawl.")
    );
    // One page in: the progress counts it.
    let p = store::claim(app.pool(), "w", 1).await.unwrap().unwrap();
    store::finish(app.pool(), p.sample_id, p.n, "w", &rendered_result("/"))
        .await
        .unwrap();
    let res = app
        .get(&format!("/s/{site}/audit/render"), Some(&cookie))
        .await;
    assert_eq!(res.status, 200);
    assert!(res.body.contains("Rendering 1 of 2 pages"), "{}", res.body);
}

#[tokio::test]
async fn a_finished_sample_shows_its_findings_the_comparison_and_failed_pages() {
    let app = app_on().await;
    let (site, crawl, cookie) = crawled(&app, Plan::Pro).await;
    sample(&app, crawl).await;
    render_all(&app).await;
    let res = app.get(&format!("/s/{site}/audit"), Some(&cookie)).await;
    let c = card(&res.body);
    assert!(!c.contains("hx-get"), "a finished sample does not poll");
    assert!(c.contains("1 rendered, 1 failed"));
    assert!(c.contains("Page is an empty app shell until JavaScript runs"));
    assert!(c.contains("Title changes once JavaScript runs"));
    assert!(c.contains("JS shell"));
    assert!(c.contains("Shop | Blue widgets"));
    assert!(c.contains("As served"));
    assert!(c.contains("The page took longer than 30 seconds to render"));
    assert!(c.contains("/shop"));
    assert!(!c.contains('\u{2014}'), "no em dash");

    // The explorer's Rendered tab, on the sampled page.
    let hash = format!("{:016x}", codoseo_core::url::url_hash(&url("/")));
    let res = app
        .get_hx(
            &format!("/s/{site}/explorer/detail?sel={hash}&tab=rendered"),
            Some(&cookie),
        )
        .await;
    assert_eq!(res.status, 200);
    assert!(res.body.contains(">Rendered<"));
    assert!(res.body.contains("Shop | Blue widgets"));
    assert!(res.body.contains("Not a rendered crawl."));
}

#[tokio::test]
async fn pages_outside_the_sample_have_no_rendered_tab() {
    let app = app_on().await;
    let (site, crawl, cookie) = crawled(&app, Plan::Pro).await;
    store::enqueue(app.pool(), crawl, Tier::Priority, &[url("/")])
        .await
        .unwrap();
    let hash = format!("{:016x}", codoseo_core::url::url_hash(&url("/shop")));
    let res = app
        .get_hx(
            &format!("/s/{site}/explorer/detail?sel={hash}&tab=rendered"),
            Some(&cookie),
        )
        .await;
    assert_eq!(res.status, 200);
    assert!(!res.body.contains(">Rendered<"));
    // It falls back to the URL details.
    assert!(res.body.contains("URL details"));
}
