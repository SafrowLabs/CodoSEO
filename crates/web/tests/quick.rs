//! T6.1: the cloud landing page and the no-signup audit flow, end to end against real Postgres
//! and a fake mailer: submit a URL, watch the report page through its states, unlock it with an
//! email, and land in an account with the site attached.

mod support;

use axum::http::StatusCode;
use codoseo_core::output::StopReason;
use codoseo_core::page::Indexability;
use codoseo_core::plan::Plan;
use sha2::{Digest, Sha256};
use support::{TestApp, TestResponse, cloud_config, cloud_config_with, page};
use uuid::Uuid;

const CLAIM_COOKIE: &str = "codoseo_audit";

async fn cloud() -> TestApp {
    TestApp::with_config(cloud_config()).await
}

async fn submit(app: &TestApp, url: &str) -> TestResponse {
    app.post("/audit", &format!("url={}", encode(url)), None)
        .await
}

fn encode(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

/// The crawl id out of the redirect to `/audit/{id}`.
fn crawl_id(res: &TestResponse) -> Uuid {
    assert_eq!(res.status, StatusCode::SEE_OTHER, "{}", res.body);
    let location = res.location().expect("redirect");
    let id = location
        .strip_prefix("/audit/")
        .unwrap_or_else(|| panic!("{location}"));
    Uuid::parse_str(id).expect("crawl id")
}

fn claim_token(res: &TestResponse) -> String {
    res.cookie(CLAIM_COOKIE)
        .expect("claim cookie")
        .split_once('=')
        .unwrap()
        .1
        .to_owned()
}

async fn count(app: &TestApp, sql: &str) -> i64 {
    sqlx::query_scalar(sql).fetch_one(app.pool()).await.unwrap()
}

/// A site with a spread of defects, so the audit has more than five failing checks.
fn messy_pages(domain: &str) -> Vec<codoseo_core::page::PageRecord> {
    let mut pages = vec![page(domain, "/")];
    for i in 0..4 {
        let mut p = page(domain, &format!("/messy-{i}"));
        p.fields.title = None;
        p.fields.title_count = 0;
        p.fields.meta_description = None;
        p.fields.h1.clear();
        p.fields.word_count = 20;
        p.fields.images_missing_alt = 3;
        pages.push(p);
    }
    let mut gone = page(domain, "/gone");
    gone.status = 404;
    gone.indexability = Indexability::ClientError;
    pages.push(gone);
    let mut broken = page(domain, "/broken");
    broken.status = 500;
    broken.indexability = Indexability::ServerError;
    pages.push(broken);
    let mut hidden = page(domain, "/hidden-secret-path");
    hidden.indexability = Indexability::Noindex;
    hidden.fields.meta_robots = Some("noindex".to_owned());
    pages.push(hidden);
    pages
}

async fn finish(app: &TestApp, crawl: Uuid, pages: Vec<codoseo_core::page::PageRecord>) {
    app.finalize_crawl(crawl, pages, Vec::new(), StopReason::Completed)
        .await;
}

#[tokio::test]
async fn the_cloud_landing_shows_the_url_box_and_self_hosted_is_unchanged() {
    let app = cloud().await;
    let res = app.get("/", None).await;
    assert_eq!(res.status, StatusCode::OK);
    assert!(res.body.contains(r#"action="/audit""#), "{}", res.body);
    assert!(res.body.contains(r#"name="url""#));
    assert!(
        res.body
            .contains(r#"rel="canonical" href="https://codoseo.com/""#)
    );
    assert!(res.body.contains("application/ld+json"));
    for needle in [
        r#"<meta name="robots" content="index, follow, max-image-preview:large">"#,
        r#"<meta property="og:image" content="https://codoseo.com/og.png">"#,
        r#"<meta property="og:image:width" content="1200">"#,
        r#"<meta property="og:image:height" content="630">"#,
        r#"<meta property="og:locale" content="en_US">"#,
        r#"<meta name="twitter:card" content="summary_large_image">"#,
        r#"<meta name="twitter:image" content="https://codoseo.com/og.png">"#,
        r#""@type":"SoftwareApplication""#,
        r#""logo":"https://codoseo.com/assets/icon-512."#,
        // The hero mascot that follows the cursor, and the page's own styles and script.
        r#"id="peek""#,
        "/assets/home.",
        // The marketing sections, with numbers taken from the code.
        r#"id="pricing""#,
        r#"id="faq""#,
        r#""@type":"FAQPage""#,
        r#"<div class="cat"><b>Response</b>"#,
        "Up to 500 pages per crawl",
        "A scheduled crawl every week",
        // The paid plans, Enterprise and self-hosting; checkout is off without Dodo keys.
        "<b>$9</b>",
        "<b>$19</b>",
        "Up to 5,000 pages per crawl",
        "Up to 10,000 pages per crawl",
        "Unlimited manual crawls, 1 running per site",
        "Checkout opens soon",
        r#"href="mailto:contact@codoseo.com""#,
        "Screaming Frog audits. CodoSEO watches.",
        r#""name":"Lite","price":"9""#,
        "Free · up to 500 pages.",
        "</b><span>SEO &amp; GEO checks</span>",
        "<b>25+</b><span>AI bots tracked</span>",
        "For developers and AI agents",
        r#"href="https://rankorg.com/?utm_source=codoseo&#38;utm_medium=landing"#,
        r#"href="https://safrow.com/""#,
    ] {
        assert!(res.body.contains(needle), "{needle}: {}", res.body);
    }
    assert!(!res.body.contains("Agency"), "the old plan name is gone");
    assert!(
        !res.body.contains(r#"data-umami-event="choose-lite""#),
        "no checkout link without billing"
    );
    assert!(
        !res.body.contains("data-website-id"),
        "no analytics without UMAMI_*"
    );
    assert!(
        !res.body.contains(r#"<meta name="robots" content="noindex"#),
        "the landing page is for search engines"
    );
    assert!(
        !res.body.contains("challenges.cloudflare.com"),
        "no Turnstile script without keys"
    );

    // Signed in: the landing still shows, with the app one link away at `/app`.
    let (_, cookie) = app.login("ana@example.com").await;
    let res = app.get("/", Some(&cookie)).await;
    assert_eq!(res.status, StatusCode::OK);
    let res = app.get("/app", Some(&cookie)).await;
    assert_eq!(res.status, StatusCode::SEE_OTHER);
    assert_eq!(res.location(), Some("/sites"));

    // Self-hosted: signed-out visitors still go to login, and the public routes don't exist.
    let selfhost = TestApp::new().await;
    let res = selfhost.get("/", None).await;
    assert_eq!(res.status, StatusCode::SEE_OTHER);
    assert!(res.location().unwrap().starts_with("/login"));
    for path in [
        "/bot",
        "/robots.txt",
        "/llms.txt",
        "/audit/00000000-0000-0000-0000-000000000000",
    ] {
        assert_eq!(
            selfhost.get(path, None).await.status,
            StatusCode::NOT_FOUND,
            "{path}"
        );
    }
    let res = selfhost.post("/audit", "url=example.com", None).await;
    assert_eq!(res.status, StatusCode::NOT_FOUND);
    assert_eq!(count(&selfhost, "SELECT count(*) FROM crawls").await, 0);
}

#[tokio::test]
async fn umami_loads_on_the_public_pages_when_configured() {
    let app = TestApp::with_config(cloud_config_with(&[
        ("UMAMI_SCRIPT_URL", "https://stats.example.com/script.js"),
        ("UMAMI_WEBSITE_ID", "site-123"),
    ]))
    .await;
    let tag = r#"<script defer src="https://stats.example.com/script.js" data-website-id="site-123" data-performance="true"></script>"#;
    for path in ["/", "/bot"] {
        let res = app.get(path, None).await;
        assert!(res.body.contains(tag), "{path}: {}", res.body);
    }
    let crawl = crawl_id(&submit(&app, "example.com").await);
    let res = app.get(&format!("/audit/{crawl}"), None).await;
    assert!(res.body.contains(tag), "report: {}", res.body);
}

#[tokio::test]
async fn submitting_a_url_starts_an_audit_and_sets_the_claim_cookie() {
    let app = cloud().await;
    let res = submit(&app, "Example.com/blog").await;
    let crawl = crawl_id(&res);
    let set_cookie = res
        .headers
        .get_all("set-cookie")
        .iter()
        .map(|v| v.to_str().unwrap().to_owned())
        .find(|v| v.starts_with(&format!("{CLAIM_COOKIE}=")))
        .expect("claim cookie");
    assert!(set_cookie.contains("HttpOnly") && set_cookie.contains("SameSite=Lax"));
    assert!(
        set_cookie.contains("Secure"),
        "https base url: {set_cookie}"
    );
    assert!(set_cookie.contains("Max-Age=604800"), "{set_cookie}");

    let (domain, start_url, account, claim, trigger, priority): (
        String,
        String,
        Option<Uuid>,
        Option<Vec<u8>>,
        String,
        i16,
    ) = sqlx::query_as(
        "SELECT s.domain, s.start_url, s.account_id, s.claim_token_hash, c.trigger::text, c.priority \
         FROM crawls c JOIN sites s ON s.id = c.site_id WHERE c.id = $1",
    )
    .bind(crawl)
    .fetch_one(app.pool())
    .await
    .unwrap();
    assert_eq!(domain, "example.com");
    assert_eq!(start_url, "https://example.com/blog");
    assert_eq!(account, None);
    assert_eq!((trigger.as_str(), priority), ("quick", 0));
    assert_eq!(
        claim.unwrap(),
        Sha256::digest(claim_token(&res).as_bytes()).to_vec(),
        "only the hash of the cookie's token is stored"
    );
    assert_eq!(
        count(
            &app,
            "SELECT count(*) FROM events WHERE kind = 'audit_started'"
        )
        .await,
        1
    );
}

#[tokio::test]
async fn bad_addresses_are_refused_with_a_message_and_start_nothing() {
    let app = cloud().await;
    for (input, message) in [
        ("", "Enter your site"),
        ("ftp://example.com", "Only http and https"),
        ("localhost", "private or internal"),
        ("http://10.0.0.1/", "private or internal"),
        ("http://169.254.169.254/", "private or internal"),
    ] {
        let res = submit(&app, input).await;
        assert_eq!(res.status, StatusCode::BAD_REQUEST, "{input:?}");
        assert!(res.body.contains(message), "{input:?}: {}", res.body);
        assert!(
            res.body.contains(r#"action="/audit""#),
            "the form is still there"
        );
    }
    assert_eq!(count(&app, "SELECT count(*) FROM crawls").await, 0);
    assert_eq!(count(&app, "SELECT count(*) FROM sites").await, 0);
}

#[tokio::test]
async fn the_same_site_in_any_spelling_shares_one_audit() {
    let app = cloud().await;
    let first = submit(&app, "example.com").await;
    let crawl = crawl_id(&first);
    assert!(first.cookie(CLAIM_COOKIE).is_some());

    for variant in [
        "https://EXAMPLE.com/",
        "http://example.com/about#team",
        " example.com ",
    ] {
        let again = submit(&app, variant).await;
        assert_eq!(crawl_id(&again), crawl, "{variant}");
        assert!(
            again.cookie(CLAIM_COOKIE).is_none(),
            "a visitor who joins an audit doesn't get its claim cookie"
        );
    }
    assert_eq!(count(&app, "SELECT count(*) FROM crawls").await, 1);

    // Once it is done, the cached report is shown to the next visitor too.
    finish(&app, crawl, vec![page("example.com", "/")]).await;
    assert_eq!(crawl_id(&submit(&app, "example.com").await), crawl);
    assert_eq!(count(&app, "SELECT count(*) FROM crawls").await, 1);
}

#[tokio::test]
async fn the_report_page_walks_through_waiting_running_and_done() {
    let app = cloud().await;
    let crawl = crawl_id(&submit(&app, "example.com").await);
    let path = format!("/audit/{crawl}");

    // Waiting for a crawler: polls itself, no score.
    let res = app.get(&path, None).await;
    assert_eq!(res.status, StatusCode::OK);
    assert!(
        res.body.contains(&format!(r#"hx-get="{path}/live""#)),
        "{}",
        res.body
    );
    assert!(res.body.contains("every 2s"));
    assert!(
        res.body.contains("q-queue") && res.body.contains("in line"),
        "{}",
        res.body
    );
    assert!(
        res.body.contains("noindex"),
        "the report is not for search engines"
    );
    assert_eq!(res.header("cache-control"), Some("no-store"));
    // Without JavaScript the page reloads itself while it waits.
    assert!(
        res.body
            .contains(r#"<noscript><meta http-equiv="refresh" content="5"></noscript>"#),
        "{}",
        res.body
    );

    // Running: the stage, the count against the free cap, and each page with its tags.
    sqlx::query(
        "UPDATE crawls SET status = 'running', started_at = now(), progress = $2 WHERE id = $1",
    )
    .bind(crawl)
    .bind(serde_json::json!({
        "pages_done": 37, "queued": 12, "failures": 0, "depth": 2, "elapsed_ms": 9000,
        "errors": 0, "phase": "pages", "files": {"robots": 200, "sitemap_urls": 452},
        "seo_estimate": 84,
    }))
    .execute(app.pool())
    .await
    .unwrap();
    for (n, path, status, indexability) in [
        (36, "/private", 0, "blocked_by_robots"),
        (37, "/pricing", 200, "indexable"),
    ] {
        sqlx::query("INSERT INTO crawl_live_rows (crawl_id, n, row) VALUES ($1, $2, $3)")
            .bind(crawl)
            .bind(n)
            .bind(serde_json::json!({
                "n": n, "url": format!("https://example.com{path}"), "status": status,
                "indexability": indexability, "ai_of": 10,
            }))
            .execute(app.pool())
            .await
            .unwrap();
    }
    let res = app.get_hx(&format!("{path}/live"), None).await;
    assert_eq!(res.status, StatusCode::OK);
    assert!(res.body.contains("every 2s"));
    for part in [
        "Checking pages",
        "37 / 100",
        ">/pricing<",
        "AI can reach</b> · 10/10",
        ">robots<",
        "blocked by robots.txt",
    ] {
        assert!(res.body.contains(part), "{part}: {}", res.body);
    }
    let page = app.get(&path, None).await.body;
    assert!(page.contains("Your sitemap lists 452"), "{page}");
    assert!(
        res.body
            .contains(r#"<div id="unlock-card" class="q-unlock" hx-preserve="true""#),
        "the sign-in form keeps itself across polls, so typing in it survives one: {}",
        res.body
    );
    // The coverage meter moves with the pages: 37 of the sitemap's 452.
    assert!(
        res.body
            .contains(r#"aria-valuetext="37 of 452 pages checked""#),
        "{}",
        res.body
    );
    assert!(
        res.body
            .contains(r#"id="q-cover-arc" class="q-cover-arc" d="M 16 104 A 84 84 0 0 1 184 104" pathLength="100" style="stroke-dasharray: 8 100""#),
        "{}",
        res.body
    );
    // Only SEO has a score while the pages come in.
    assert!(res.body.contains(r#"id="qm-seo""#), "{}", res.body);
    // No Overall score yet: the scout fills its card, reading the pages, its eyes, speech line
    // and lane kept across polls.
    assert!(
        !res.body.contains("qm-ring-lg"),
        "no empty Overall ring while the audit runs: {}",
        res.body
    );
    assert!(res.body.contains(r#"id="q-scout""#), "{}", res.body);
    for id in ["q-scout-eyes", "q-scout-say", "q-scout-lane"] {
        assert!(
            res.body
                .contains(&format!(r#"id="{id}" hx-preserve="true""#)),
            "{id} survives polls: {}",
            res.body
        );
    }
    assert!(res.body.contains("Found so far"), "{}", res.body);
    // What the free account brings sits under the terms line.
    let terms = res.body.find("q-unlock-why").expect("terms line");
    let ticks = res.body.find("q-unlock-ticks").expect("ticks");
    assert!(ticks > terms, "the ticks follow the terms line");

    // Done: the scores and the fixes; the polling stops and the card says so.
    app.finalize_crawl(
        crawl,
        messy_pages("example.com"),
        Vec::new(),
        StopReason::Completed,
    )
    .await;
    let res = app.get_hx(&format!("{path}/live"), None).await;
    assert_eq!(res.status, StatusCode::OK);
    assert!(res.body.contains("Audit finished"), "{}", res.body);
    assert!(res.body.contains("Fix these, in order"), "{}", res.body);
    assert!(
        !res.body.contains("every 2s"),
        "a finished audit stops polling"
    );
    assert!(
        res.body.contains("CodoSEObot checked") && res.body.contains(r#"id="qm-overall""#),
        "the last poll brings the finished coverage card and every score: {}",
        res.body
    );
    let res = app.get(&path, None).await;
    assert!(!res.body.contains("http-equiv=\"refresh\""), "{}", res.body);
    assert!(res.body.contains(&format!(r#"action="{path}/unlock""#)));
    assert_eq!(
        count(
            &app,
            "SELECT count(*) FROM events WHERE kind = 'audit_finished'"
        )
        .await,
        1
    );
}

#[tokio::test]
async fn the_report_lists_every_fix_as_the_signed_in_audit_does() {
    let app = cloud().await;
    let crawl = crawl_id(&submit(&app, "example.com").await);
    // Search bots kept out of the whole site: an AI finding beside the SEO ones.
    app.finalize_crawl_with_robots(
        crawl,
        messy_pages("example.com"),
        (200, "User-agent: OAI-SearchBot\nDisallow: /\n"),
    )
    .await;

    let failing: i32 = sqlx::query_scalar(
        "SELECT jsonb_array_length(summary->'counts') FROM crawls WHERE id = $1",
    )
    .bind(crawl)
    .fetch_one(app.pool())
    .await
    .unwrap();
    assert!(
        failing > 5,
        "the fixture should fail more than five checks, got {failing}"
    );
    // A no-signup audit keeps its access report with the crawl, and opens nothing.
    assert_eq!(
        count(&app, "SELECT count(*) FROM crawls WHERE summary ? 'access'").await,
        1
    );
    assert_eq!(count(&app, "SELECT count(*) FROM ai_reports").await, 0);
    assert_eq!(count(&app, "SELECT count(*) FROM ai_incidents").await, 0);

    let body = app.get(&format!("/audit/{crawl}"), None).await.body;
    // Every fix for the pages checked, none held back or blurred, grouped by severity.
    assert!(
        body.matches(r#"<div class="fx-row""#).count() > failing as usize,
        "the SEO rows and the AI ones: {body}"
    );
    assert!(body.contains(r#"data-kind="ai""#), "{body}");
    assert!(body.contains("fx-gh is-critical"), "{body}");
    assert!(!body.contains("q-locked"), "{body}");
    // The whole site was checked: the card asks to keep monitoring and lists the pages with
    // the top fixes under its meter.
    assert!(body.contains("This is your whole site"), "{body}");
    assert!(
        body.contains(r#"<span class="q-cta">Keep monitoring</span>"#),
        "{body}"
    );
    assert!(
        body.contains("Pages with errors") || body.contains("Pages to fix"),
        "{body}"
    );
    assert!(body.contains(r#"<i class="q-peek-dot is-"#), "{body}");
    // The Overall card leads with the fixes worth the most points, each linking to its row,
    // and the SEO card with its own.
    assert!(
        body.contains(r#"<ol class="qm-lines"><li><i class="sdot"#),
        "{body}"
    );
    assert!(body.contains(r##"<a href="#fx-seo-"##), "{body}");
    assert!(
        body.contains(r##"<a class="qm-more" href="#fix">See all "##),
        "{body}"
    );
    // The corner: the sections and the share menu, with this report's address in each link.
    assert!(
        body.contains(r##"<a class="q-jump" href="#q-map""##),
        "{body}"
    );
    assert!(
        body.contains(r#"<div id="q-share" popover class="pop q-share""#),
        "{body}"
    );
    let encoded = format!("audit%2F{crawl}");
    assert!(
        body.contains("https://x.com/intent/post?text=") && body.contains(&encoded),
        "{body}"
    );
    assert!(
        body.contains("https://www.linkedin.com/sharing/share-offsite/?url="),
        "{body}"
    );
    assert!(body.contains(r#"data-copy="http"#), "{body}");
    // Each fix says how, hands over a prompt, and names the pages it is on.
    assert!(body.contains("How to fix"), "{body}");
    assert!(body.contains("Copy fix prompt"), "{body}");
    assert!(body.contains("Copy all fix prompts"), "{body}");
    assert!(body.contains("OAI-SearchBot"), "{body}");
    assert!(
        body.contains(r#"title="https://example.com/messy-0""#),
        "{body}"
    );
    // Nothing that needs a site behind it.
    assert!(!body.contains("Mark intended"), "{body}");
    assert!(!body.contains("/explorer"), "{body}");
    assert!(!body.contains("crawl #"), "{body}");
    assert!(!body.contains('—'), "{body}");
}

#[tokio::test]
async fn a_finished_audit_draws_the_bubble_map_and_the_ai_reach_flow_under_the_scores() {
    let app = cloud().await;
    let crawl = crawl_id(&submit(&app, "example.com").await);
    // Nothing to draw while it waits: the map's data is only served once it is done.
    let waiting = app.get(&format!("/audit/{crawl}"), None).await.body;
    assert!(!waiting.contains("q-graph"), "{waiting}");
    let early = app.get(&format!("/audit/{crawl}/graph.json"), None).await;
    assert_eq!(early.status, StatusCode::NOT_FOUND);

    app.finalize_crawl_with_robots(
        crawl,
        messy_pages("example.com"),
        (200, "User-agent: OAI-SearchBot\nDisallow: /\n"),
    )
    .await;
    let body = app.get(&format!("/audit/{crawl}"), None).await.body;
    // The map mounts on the audit's own data, with no Explorer behind it.
    assert!(
        body.contains(&format!(r#"data-src="/audit/{crawl}/graph.json""#)),
        "{body}"
    );
    assert!(
        body.contains(&format!(r#"data-page="/audit/{crawl}/page.json""#)),
        "{body}"
    );
    assert!(body.contains(r#"data-base="""#), "{body}");
    assert!(body.contains("graph.js"), "{body}");
    // The reach flow, with the blocked search bot, and none of the signed-in links.
    assert!(
        body.contains("Which AI answers can read your site"),
        "{body}"
    );
    assert!(body.contains("can read you"), "{body}");
    assert!(body.contains("gr-bot is-err"), "{body}");
    assert!(!body.contains("/ai-access"), "{body}");
    // Both come right under the scores, before the fix list.
    let scores = body.find("q-meters").expect("scores");
    let map = body.find("q-urls-map").expect("map");
    let reach = body.find("q-reach-title").expect("reach");
    let fixes = body.find("q-fixlist").expect("fixes");
    assert!(scores < map && map < reach && reach < fixes);
    assert!(!body.contains('—'), "{body}");

    let data = app.get(&format!("/audit/{crawl}/graph.json"), None).await;
    assert_eq!(data.status, StatusCode::OK, "{}", data.body);
    let json: serde_json::Value = serde_json::from_str(&data.body).unwrap();
    let nodes = json["nodes"].as_array().expect("nodes");
    assert!(!nodes.is_empty(), "{json}");
    let h = nodes[0]["h"].as_str().unwrap();
    let one = app
        .get(&format!("/audit/{crawl}/page.json?h={h}"), None)
        .await;
    assert_eq!(one.status, StatusCode::OK, "{}", one.body);
    assert!(one.body.contains("example.com"), "{}", one.body);
    let bad = app
        .get(&format!("/audit/{crawl}/page.json?h=zz"), None)
        .await;
    assert_eq!(bad.status, StatusCode::NOT_FOUND);

    // An audit that kept no access report still draws the map, and leaves the flow out.
    sqlx::query("UPDATE crawls SET summary = summary - 'access' WHERE id = $1")
        .bind(crawl)
        .execute(app.pool())
        .await
        .unwrap();
    let body = app.get(&format!("/audit/{crawl}"), None).await.body;
    assert!(body.contains("q-urls-map"), "{body}");
    assert!(!body.contains("q-reach-title"), "{body}");
}

#[tokio::test]
async fn an_audit_from_before_its_report_was_kept_still_names_its_ai_fixes() {
    let app = cloud().await;
    let crawl = crawl_id(&submit(&app, "example.com").await);
    app.finalize_crawl_with_robots(
        crawl,
        messy_pages("example.com"),
        (200, "User-agent: OAI-SearchBot\nDisallow: /\n"),
    )
    .await;
    sqlx::query("UPDATE crawls SET summary = summary - 'access' WHERE id = $1")
        .bind(crawl)
        .execute(app.pool())
        .await
        .unwrap();

    let body = app.get(&format!("/audit/{crawl}"), None).await.body;
    assert!(body.contains(r#"data-kind="ai""#), "{body}");
    assert!(
        body.contains("AI search bots can reach your pages"),
        "{body}"
    );
    assert!(body.contains("Audit the site again"), "{body}");
}

#[tokio::test]
async fn a_site_that_cannot_be_audited_says_why_instead_of_scoring() {
    let app = cloud().await;
    let cases = [
        (
            "blocked.example",
            "site blocked our crawler: 403 on every request",
            "blocked",
        ),
        ("down.example", "site unreachable: dns error", "reach"),
        ("bug.example", "internal error", "went wrong"),
    ];
    for (domain, reason, expect) in cases {
        let crawl = crawl_id(&submit(&app, domain).await);
        sqlx::query(
            "UPDATE crawls SET status = 'failed', failure_reason = $2, finished_at = now() WHERE id = $1",
        )
        .bind(crawl)
        .bind(reason)
        .execute(app.pool())
        .await
        .unwrap();
        let res = app.get(&format!("/audit/{crawl}"), None).await;
        assert_eq!(res.status, StatusCode::OK, "{domain}");
        assert!(res.body.contains(expect), "{domain}: {}", res.body);
        assert!(
            !res.body.contains(r#"class="ring""#),
            "{domain}: no score for a failed audit"
        );
        assert!(
            !res.body.contains("every 2s"),
            "{domain}: no endless spinner"
        );
        assert!(
            res.body.contains(r#"href="/""#),
            "{domain}: a way to try another site"
        );
    }

    // robots.txt forbids crawling: the crawl finishes with no pages.
    let crawl = crawl_id(&submit(&app, "private.example").await);
    app.finalize_crawl(crawl, Vec::new(), Vec::new(), StopReason::RobotsBlocked)
        .await;
    let res = app.get(&format!("/audit/{crawl}"), None).await;
    assert!(res.body.contains("robots.txt"), "{}", res.body);
    assert!(!res.body.contains(r#"class="ring""#));
}

#[tokio::test]
async fn a_crawl_stopped_at_the_page_limit_says_so() {
    let app = cloud().await;
    let crawl = crawl_id(&submit(&app, "big.example").await);
    app.finalize_crawl(
        crawl,
        vec![page("big.example", "/")],
        Vec::new(),
        StopReason::PageLimit,
    )
    .await;
    let body = app.get(&format!("/audit/{crawl}"), None).await.body;
    assert!(body.contains("100 pages"), "{body}");
}

#[tokio::test]
async fn report_urls_that_should_not_resolve_are_all_the_same_404() {
    let app = cloud().await;
    let crawl = crawl_id(&submit(&app, "example.com").await);

    // A signed-in user's ordinary crawl id.
    let (ana, _) = app.login("ana@example.com").await;
    let site = app.site(&ana, "mine.example").await;
    let mine = app
        .finished_crawl(&site, vec![page("mine.example", "/")], Vec::new())
        .await;

    // A report past its seven days (the retention job deletes the unclaimed site).
    sqlx::query("DELETE FROM sites WHERE id = (SELECT site_id FROM crawls WHERE id = $1)")
        .bind(crawl)
        .execute(app.pool())
        .await
        .unwrap();

    for path in [
        format!("/audit/{crawl}"),
        format!("/audit/{mine}"),
        format!("/audit/{}", Uuid::new_v4()),
        "/audit/not-a-uuid".to_owned(),
        format!("/audit/{mine}/live"),
    ] {
        let res = app.get(&path, None).await;
        assert_eq!(res.status, StatusCode::NOT_FOUND, "{path}");
    }
    let res = app
        .post(
            &format!("/audit/{mine}/unlock"),
            "email=ana%40example.com",
            None,
        )
        .await;
    assert_eq!(res.status, StatusCode::NOT_FOUND);
}

/// Pulls the sign-in token out of the last captured email.
fn emailed_token(app: &TestApp) -> String {
    let mail = app.mail.lock().unwrap();
    let text = &mail.last().expect("an email was sent").text;
    let start = text.find("/auth/magic/").expect("a magic link") + "/auth/magic/".len();
    text[start..]
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect()
}

async fn unlock(app: &TestApp, crawl: Uuid, email: &str) -> TestResponse {
    app.post_hx(
        &format!("/audit/{crawl}/unlock"),
        &format!("email={}", encode(email)),
        None,
    )
    .await
}

#[tokio::test]
async fn unlocking_emails_a_link_that_attaches_the_audit_and_queues_the_first_crawl() {
    let app = cloud().await;
    let started = submit(&app, "example.com").await;
    let crawl = crawl_id(&started);
    let token = claim_token(&started);
    finish(&app, crawl, messy_pages("example.com")).await;

    let res = unlock(&app, crawl, "Ana@Example.com").await;
    assert_eq!(res.status, StatusCode::OK);
    assert!(res.body.contains("Check your email"), "{}", res.body);
    // The answer fills the form's inside, never the preserved box: htmx keeps a preserved box
    // over an answer that carries one, and the visitor would see nothing.
    assert!(
        res.body
            .starts_with(r#"<div id="unlock-form" class="q-unlock-in">"#),
        "{}",
        res.body
    );
    assert!(!res.body.contains("hx-preserve"), "{}", res.body);
    {
        let mail = app.mail.lock().unwrap();
        assert_eq!(mail.len(), 1);
        assert_eq!(mail[0].to, "Ana@Example.com");
    }
    assert_eq!(
        count(&app, "SELECT count(*) FROM accounts").await,
        0,
        "no account until the click"
    );

    // The link opens a confirm page, then the POST signs in and attaches the site.
    let link = emailed_token(&app);
    assert_eq!(
        app.get(&format!("/auth/magic/{link}"), None).await.status,
        StatusCode::OK
    );
    let res = app
        .post(
            &format!("/auth/magic/{link}"),
            "",
            Some(&format!("{CLAIM_COOKIE}={token}")),
        )
        .await;
    assert_eq!(res.status, StatusCode::SEE_OTHER);
    assert!(res.cookie("codoseo_session").is_some());
    let cleared = res.headers.get_all("set-cookie").iter().any(|v| {
        v.to_str()
            .unwrap()
            .starts_with(&format!("{CLAIM_COOKIE}=;"))
            && v.to_str().unwrap().contains("Max-Age=0")
    });
    assert!(cleared, "the spent claim cookie is cleared");

    let (account, plan): (Uuid, String) = sqlx::query_as("SELECT id, plan::text FROM accounts")
        .fetch_one(app.pool())
        .await
        .unwrap();
    assert_eq!(plan, "free");
    let (site, owner, claim): (Uuid, Option<Uuid>, Option<Vec<u8>>) = sqlx::query_as(
        "SELECT s.id, s.account_id, s.claim_token_hash FROM crawls c JOIN sites s ON s.id = c.site_id WHERE c.id = $1",
    )
    .bind(crawl)
    .fetch_one(app.pool())
    .await
    .unwrap();
    assert_eq!(
        (owner, claim),
        (Some(account), None),
        "the audited site now belongs to the account"
    );
    assert_eq!(res.location(), Some(format!("/s/{site}/audit").as_str()));
    assert_eq!(
        count(
            &app,
            &format!("SELECT count(*) FROM alert_rules WHERE site_id = '{site}'")
        )
        .await,
        codoseo_store::alert_rules::DEFAULT_INSTANT.len() as i64,
        "the default instant rules are on for the attached site"
    );

    let (priority, status): (i16, String) = sqlx::query_as(
        "SELECT priority, status::text FROM crawls WHERE site_id = $1 AND trigger = 'first'",
    )
    .bind(site)
    .fetch_one(app.pool())
    .await
    .unwrap();
    assert_eq!((priority, status.as_str()), (1, "queued"));
    for kind in ["email_given", "link_clicked"] {
        assert_eq!(
            count(
                &app,
                &format!("SELECT count(*) FROM events WHERE kind = '{kind}'")
            )
            .await,
            1,
            "{kind}"
        );
    }

    // The link works once.
    let again = app.post(&format!("/auth/magic/{link}"), "", None).await;
    assert_eq!(again.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn opening_the_link_in_another_browser_still_gives_the_account_the_site() {
    let app = cloud().await;
    let crawl = crawl_id(&submit(&app, "example.com").await);
    finish(&app, crawl, vec![page("example.com", "/")]).await;
    unlock(&app, crawl, "ana@example.com").await;
    let link = emailed_token(&app);

    // No claim cookie on this device.
    let res = app.post(&format!("/auth/magic/{link}"), "", None).await;
    assert_eq!(res.status, StatusCode::SEE_OTHER);

    let (sites, original_owner): (i64, Option<Uuid>) = (
        count(
            &app,
            "SELECT count(*) FROM sites WHERE account_id IS NOT NULL",
        )
        .await,
        sqlx::query_scalar(
            "SELECT s.account_id FROM crawls c JOIN sites s ON s.id = c.site_id WHERE c.id = $1",
        )
        .bind(crawl)
        .fetch_one(app.pool())
        .await
        .unwrap(),
    );
    assert_eq!(sites, 1, "a fresh site was created for the account");
    assert_eq!(
        original_owner, None,
        "the visitor's audit stays unclaimed until it expires"
    );
    assert_eq!(
        count(
            &app,
            "SELECT count(*) FROM crawls WHERE trigger = 'first' AND priority = 1"
        )
        .await,
        1
    );
    assert_eq!(location_site_domain(&app, &res).await, "example.com");
}

async fn location_site_domain(app: &TestApp, res: &TestResponse) -> String {
    let id = res
        .location()
        .and_then(|l| l.strip_prefix("/s/"))
        .and_then(|l| l.strip_suffix("/audit"))
        .expect("redirect to a site audit");
    sqlx::query_scalar("SELECT domain FROM sites WHERE id = $1::uuid")
        .bind(id)
        .fetch_one(app.pool())
        .await
        .unwrap()
}

#[tokio::test]
async fn an_email_variant_of_an_existing_account_signs_in_instead_of_creating_another() {
    let app = cloud().await;
    let (existing, _) = app.login("ana@gmail.com").await;
    let crawl = crawl_id(&submit(&app, "example.com").await);
    unlock(&app, crawl, "a.na+seo@gmail.com").await;
    let link = emailed_token(&app);
    let res = app.post(&format!("/auth/magic/{link}"), "", None).await;
    assert_eq!(res.status, StatusCode::SEE_OTHER);
    assert_eq!(count(&app, "SELECT count(*) FROM accounts").await, 1);
    let owner: Uuid = sqlx::query_scalar(
        "SELECT account_id FROM sites WHERE domain = 'example.com' AND account_id IS NOT NULL",
    )
    .fetch_one(app.pool())
    .await
    .unwrap();
    assert_eq!(owner, existing.id);
}

#[tokio::test]
async fn an_expired_unlock_link_explains_itself() {
    let app = cloud().await;
    let crawl = crawl_id(&submit(&app, "example.com").await);
    unlock(&app, crawl, "ana@example.com").await;
    let link = emailed_token(&app);
    sqlx::query("UPDATE login_tokens SET expires_at = now() - interval '1 minute'")
        .execute(app.pool())
        .await
        .unwrap();
    let res = app.post(&format!("/auth/magic/{link}"), "", None).await;
    assert_eq!(res.status, StatusCode::BAD_REQUEST);
    assert!(res.body.contains("expired"), "{}", res.body);
    assert_eq!(count(&app, "SELECT count(*) FROM accounts").await, 0);
}

#[tokio::test]
async fn a_free_account_that_already_has_its_site_keeps_it() {
    let app = cloud().await;
    let (ana, _) = app
        .login_with_plan("ana@example.com", Some(Plan::Free))
        .await;
    let other = app.site(&ana, "other.example").await;
    let crawl = crawl_id(&submit(&app, "example.com").await);
    unlock(&app, crawl, "ana@example.com").await;
    let link = emailed_token(&app);

    let res = app.post(&format!("/auth/magic/{link}"), "", None).await;
    assert_eq!(res.status, StatusCode::SEE_OTHER);
    assert_eq!(
        res.location(),
        Some(format!("/s/{}/audit", other.id).as_str())
    );
    assert_eq!(
        count(
            &app,
            "SELECT count(*) FROM sites WHERE account_id IS NOT NULL"
        )
        .await,
        1
    );
    assert_eq!(
        count(&app, "SELECT count(*) FROM crawls WHERE trigger = 'first'").await,
        0
    );
}

#[tokio::test]
async fn unlocking_rejects_a_bad_email_and_an_ordinary_login_link_has_no_audit() {
    let app = cloud().await;
    let crawl = crawl_id(&submit(&app, "example.com").await);
    let res = unlock(&app, crawl, "not-an-email").await;
    assert!(res.body.contains("email address"), "{}", res.body);
    assert!(app.mail.lock().unwrap().is_empty());

    // The normal login flow is untouched: no audit payload, no site created.
    app.post_hx("/login", "email=bo%40example.com&next=%2F", None)
        .await;
    let link = emailed_token(&app);
    let res = app.post(&format!("/auth/magic/{link}"), "", None).await;
    assert_eq!(res.status, StatusCode::SEE_OTHER);
    assert_eq!(
        count(
            &app,
            "SELECT count(*) FROM sites WHERE account_id IS NOT NULL"
        )
        .await,
        0
    );
}

#[tokio::test]
async fn the_bot_page_robots_and_llms_txt_are_served_in_the_cloud() {
    let app = TestApp::with_config(cloud_config_with(&[("CODOSEO_BOT_IP", "203.0.113.7")])).await;
    let res = app.get("/bot", None).await;
    assert_eq!(res.status, StatusCode::OK);
    for needle in [
        "Mozilla/5.0 (compatible; CodoSEObot/1.0; +https://codoseo.com/bot)",
        "Mobile Safari/537.36 (compatible; CodoSEObot/1.0; +https://codoseo.com/bot)",
        "The stable pattern to match on is <code>CodoSEObot/</code>",
        "<code>CodoSEObot/0.1 (+https://codoseo.com/bot)</code>",
        "Crawl-delay: 5",
        "contact@codoseo.com",
        "CodoSEObot's requests are not signed.",
        "match on <code>CodoSEObot</code> in the user agent",
        "203.0.113.7",
        "5 requests per second",
        "at most 2 requests per second over 1 connection",
        "User-agent: CodoSEObot",
        "CodoSEObot is operated by CodoSEO, a business in India.",
        "no other service uses this crawler or its data",
        r#"<link rel="canonical" href="https://codoseo.com/bot">"#,
        r#"<meta name="robots" content="index, follow, max-image-preview:large">"#,
        r#"<meta property="og:url" content="https://codoseo.com/bot">"#,
        r#"<meta name="twitter:card" content="summary_large_image">"#,
    ] {
        assert!(res.body.contains(needle), "{needle}: {}", res.body);
    }
    // The rules a verified bot must keep, as the page states them.
    for needle in [
        "keeps to robots.txt on every request, for every site, with no exceptions for anyone",
        "It keeps to <code>Crawl-delay</code> in full. If a site asks for more than 60 seconds",
        "A single <code>401</code> or <code>403</code>, or a bot challenge page, stops the crawl at once",
        "never tries again under another user agent or from another address",
        "waits the whole <code>Retry-After</code>",
        "If <code>Retry-After</code> asks for more than 60 seconds, it stops.",
        "has its own robots.txt read first",
    ] {
        assert!(res.body.contains(needle), "{needle}: {}", res.body);
    }
    // The other names, never CodoSEObot and never signed.
    for needle in [
        "CodoSEO-Render/1.0",
        "CodoSEO-CLI/1.0",
        "CodoSEO-SelfHosted/1.0",
    ] {
        assert!(res.body.contains(needle), "{needle}");
    }
    let at = |id: &str| {
        res.body
            .find(&format!("id=\"{id}\""))
            .unwrap_or_else(|| panic!("no #{id}"))
    };
    assert!(at("access") < at("what") && at("what") < at("ua") && at("ua") < at("verify"));
    assert!(at("verify") < at("robots") && at("robots") < at("other-agents"));
    assert!(at("other-agents") < at("ai-check") && at("ai-check") < at("operator"));
    assert!(at("operator") < at("contact"));
    let access = &res.body[at("access")..at("what")];
    for needle in [
        "An intermediary for CodoSEO's users.",
        "A signed agent.",
        "It is not a proxy, a browser extension or an agent a person drives page by page",
        "the crawler decides what to request",
        "It never logs in, except with a password or access header that a site's owner entered for their own site after proving they own it.",
    ] {
        assert!(access.contains(needle), "{needle}: {access}");
    }
    // Without a key, nothing about signatures is claimed.
    assert!(!access.contains("signs every request") && !access.contains("signed as CodoSEObot"));
    // No other bot's user agent is ever sent: no preset or probe lists one.
    for ua in [
        "Googlebot/2.1",
        "bingbot/2.0",
        "From: hello@codoseo.com",
        "Run fetch checks",
    ] {
        assert!(!res.body.contains(ua), "{ua}");
    }
    let ai = &res.body[at("ai-check")..at("operator")];
    assert!(
        ai.contains("It never sends requests with another bot's user agent"),
        "{ai}"
    );

    let res = app.get("/robots.txt", None).await;
    assert_eq!(res.status, StatusCode::OK);
    assert!(
        res.header("content-type")
            .unwrap()
            .starts_with("text/plain")
    );
    for rule in [
        "Disallow: /audit/",
        "Disallow: /s/",
        "Disallow: /auth/",
        "Disallow: /admin",
        "Disallow: /go/",
    ] {
        assert!(res.body.contains(rule), "{rule}: {}", res.body);
    }
    assert!(!res.body.contains("Disallow: /bot"));
    // Every page links to the sign-in page, so it stays crawlable.
    assert!(!res.body.contains("Disallow: /login"), "{}", res.body);
    // A bot with its own group ignores `*`, so the private paths are in every group.
    for agent in ["GPTBot", "ClaudeBot", "Googlebot"] {
        let group = res
            .body
            .split("\n\n")
            .find(|g| g.starts_with(&format!("User-agent: {agent}")))
            .unwrap_or_else(|| panic!("{agent}"));
        assert!(
            group.contains("Disallow: /audit/")
                && group.contains("Disallow: /s/")
                && group.contains("Content-Signal: search=yes, ai-input=yes, ai-train=yes"),
            "{agent}: {group}"
        );
    }
    assert!(
        res.body
            .contains("Sitemap: https://codoseo.com/sitemap.xml")
    );
    assert!(
        res.body
            .contains("Sitemap: https://codoseo.com/blog/sitemap.xml")
    );

    let res = app.get("/llms.txt", None).await;
    assert_eq!(res.status, StatusCode::OK);
    assert!(res.body.contains("CodoSEO"));
}

#[tokio::test]
async fn one_visitor_leaves_every_funnel_step_in_order() {
    let app = TestApp::with_config(cloud_config_with(&[(
        "RANKORG_URL",
        "https://rankorg.example/",
    )]))
    .await;
    let started = submit(&app, "example.com").await;
    let crawl = crawl_id(&started);
    finish(&app, crawl, messy_pages("example.com")).await;
    unlock(&app, crawl, "ana@example.com").await;
    let link = emailed_token(&app);
    let res = app
        .post(
            &format!("/auth/magic/{link}"),
            "",
            Some(&format!("{CLAIM_COOKIE}={}", claim_token(&started))),
        )
        .await;
    assert_eq!(res.status, StatusCode::SEE_OTHER);

    // The full 500-page crawl finishes, and the visitor follows the RankOrg link.
    let first: Uuid = sqlx::query_scalar("SELECT id FROM crawls WHERE trigger = 'first'")
        .fetch_one(app.pool())
        .await
        .unwrap();
    app.finalize_crawl(
        first,
        messy_pages("example.com"),
        Vec::new(),
        StopReason::Completed,
    )
    .await;
    let go = app
        .get(&format!("/go/rankorg?src=audit&audit={crawl}"), None)
        .await;
    assert_eq!(go.status, StatusCode::SEE_OTHER);

    let kinds: Vec<String> = sqlx::query_scalar("SELECT kind FROM events ORDER BY id")
        .fetch_all(app.pool())
        .await
        .unwrap();
    assert_eq!(
        kinds,
        [
            "audit_started",
            "audit_finished",
            "email_given",
            "link_clicked",
            "first_full_crawl",
            "rankorg_click"
        ]
    );
}

#[tokio::test]
async fn auditing_a_second_site_does_not_lose_the_first_ones_claim() {
    let app = cloud().await;
    let a = submit(&app, "a.com").await;
    let crawl_a = crawl_id(&a);
    let token_a = claim_token(&a);
    // The same browser audits another site: it sends its cookie and gets one holding both.
    let b = app
        .post(
            "/audit",
            "url=b.com",
            Some(&format!("{CLAIM_COOKIE}={token_a}")),
        )
        .await;
    let both = claim_token(&b);
    assert!(both.contains(&token_a) && both.contains('.'), "{both}");

    finish(&app, crawl_a, vec![page("a.com", "/")]).await;
    unlock(&app, crawl_a, "ana@example.com").await;
    let link = emailed_token(&app);
    let res = app
        .post(
            &format!("/auth/magic/{link}"),
            "",
            Some(&format!("{CLAIM_COOKIE}={both}")),
        )
        .await;
    assert_eq!(res.status, StatusCode::SEE_OTHER);
    let owner: Option<Uuid> = sqlx::query_scalar(
        "SELECT s.account_id FROM crawls c JOIN sites s ON s.id = c.site_id WHERE c.id = $1",
    )
    .bind(crawl_a)
    .fetch_one(app.pool())
    .await
    .unwrap();
    assert!(
        owner.is_some(),
        "the audited site itself was attached, not a duplicate"
    );
    assert_eq!(
        count(&app, "SELECT count(*) FROM sites WHERE domain = 'a.com'").await,
        1
    );
}

#[tokio::test]
async fn the_cookie_keeps_only_the_last_five_tokens() {
    let app = cloud().await;
    let mut cookie = String::new();
    for i in 0..7 {
        let res = app
            .post(
                "/audit",
                &format!("url=site{i}.com"),
                if cookie.is_empty() {
                    None
                } else {
                    Some(cookie.as_str())
                },
            )
            .await;
        cookie = format!("{CLAIM_COOKIE}={}", claim_token(&res));
    }
    let tokens = cookie.split_once('=').unwrap().1.split('.').count();
    assert_eq!(tokens, 5);
}

#[tokio::test]
async fn the_report_names_the_start_page_when_it_is_not_the_homepage() {
    let app = cloud().await;
    let shop = crawl_id(&submit(&app, "example.com/shop/").await);
    let body = app.get(&format!("/audit/{shop}"), None).await.body;
    assert!(body.contains("Started from"), "{body}");
    assert!(body.contains("https://example.com/shop/"));

    let root = crawl_id(&submit(&app, "other.com").await);
    let body = app.get(&format!("/audit/{root}"), None).await.body;
    assert!(!body.contains("Started from"), "{body}");
}

#[tokio::test]
async fn the_cloud_serves_the_sitemap_robots_txt_points_to() {
    let app = cloud().await;
    let res = app.get("/sitemap.xml", None).await;
    assert_eq!(res.status, StatusCode::OK);
    assert!(
        res.header("content-type")
            .unwrap()
            .starts_with("application/xml")
    );
    assert!(
        res.body.contains("<loc>https://codoseo.com/</loc>"),
        "{}",
        res.body
    );
    assert!(res.body.contains("<loc>https://codoseo.com/bot</loc>"));
    assert!(!res.body.contains("/audit/"), "private pages stay out");
    assert_eq!(
        TestApp::new().await.get("/sitemap.xml", None).await.status,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn a_finished_audit_shows_the_accessibility_score_and_its_failing_checks() {
    let app = cloud().await;
    let crawl = crawl_id(&submit(&app, "example.com").await);
    let mut pages = messy_pages("example.com");
    // Two pages with no language and an icon link without a name, one with its element kept.
    for p in pages.iter_mut().take(2) {
        p.fields.a11y.lang_missing = true;
        p.fields.a11y.unnamed_links = 1;
    }
    pages[0]
        .fields
        .a11y
        .examples
        .push(codoseo_core::page::A11yExample {
            check: "a11y_link_unnamed".into(),
            html: r#"<a href="/cart" class="icon">"#.into(),
        });
    finish(&app, crawl, pages).await;
    let stored: Option<i16> = sqlx::query_scalar("SELECT a11y_score FROM crawls WHERE id = $1")
        .bind(crawl)
        .fetch_one(app.pool())
        .await
        .unwrap();
    let score = stored.expect("finalize keeps the free audit's score too");

    let body = app.get(&format!("/audit/{crawl}"), None).await.body;
    // The meter beside SEO and GEO, with the same score as the section.
    assert!(
        body.contains(&format!(
            r#"aria-label="Accessibility score" aria-valuemin="0" aria-valuemax="100" aria-valuenow="{score}""#
        )),
        "{body}"
    );
    assert!(
        body.contains(&format!(r#"style="stroke-dasharray: {score} 100""#)),
        "{body}"
    );
    assert!(body.contains("3 to fix"), "{body}");
    // The section, as the site audit draws it: the failing checks with their criterion, the
    // element found, and what passes.
    assert!(
        body.contains(r#"<section id="a11y" class="card fx a11y""#),
        "{body}"
    );
    assert!(body.contains(r#"id="a11y-a11y_lang_missing""#), "{body}");
    assert!(body.contains(r#"id="a11y-a11y_link_unnamed""#), "{body}");
    assert!(body.contains(r#"id="a11y-images_missing_alt""#), "{body}");
    assert!(body.contains("WCAG 2.2: 3.1.1 Language of Page"), "{body}");
    assert!(
        body.contains("<code>&#60;a href=&#34;/cart&#34; class=&#34;icon&#34;&#62;</code>"),
        "{body}"
    );
    assert!(body.contains("✓ Zoom is allowed"), "{body}");
    assert!(body.contains("need a manual review"), "{body}");
    // Still nothing that needs a site behind it.
    assert!(!body.contains("/explorer"), "{body}");
    assert!(!body.contains("/export"), "{body}");
    assert!(!body.contains('—'), "{body}");
}

#[tokio::test]
async fn an_audit_from_before_the_accessibility_checks_says_they_are_not_available() {
    let app = cloud().await;
    let crawl = crawl_id(&submit(&app, "example.com").await);
    finish(&app, crawl, messy_pages("example.com")).await;
    // As an audit stored before the checks: no checks_through and no score column value.
    sqlx::query(
        "UPDATE crawls SET summary = summary - 'checks_through', a11y_score = NULL WHERE id = $1",
    )
    .bind(crawl)
    .execute(app.pool())
    .await
    .unwrap();

    let res = app.get(&format!("/audit/{crawl}"), None).await;
    assert_eq!(res.status, StatusCode::OK);
    let body = res.body;
    assert!(body.contains("Not available for this audit"), "{body}");
    assert!(
        body.contains("Not available for this audit: it ran before the accessibility checks."),
        "{body}"
    );
    assert!(!body.contains(r#"id="a11y-images_missing_alt""#), "{body}");
    // The rest of the report is all there.
    assert!(body.contains("Copy fix prompt"), "{body}");
}
