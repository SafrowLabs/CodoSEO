//! `/s/{site}/list-checks`: checking a list of URLs. Pasted text and uploaded files are read
//! (bounded, text only), lines that can't be checked come back with the reason before anything
//! starts, a check runs once per site at a time within the plan's allowance and the account's
//! caps, its page shows how far it has got and then the results (summary, verdicts, hops,
//! filters, CSV), and only the site's owner can see any of it. It is labelled as a list check,
//! never as a crawl, and it never shows on the demo or a no-signup audit.

mod support;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use codoseo_core::list_check::{Hop, ListResult, Verdict};
use codoseo_core::page::Indexability;
use codoseo_core::plan::Plan;
use codoseo_store::list_checks::{self, ListProgress};
use futures_util::StreamExt as _;
use support::{TestApp, TestResponse, cloud_config};
use uuid::Uuid;

const BOUNDARY: &str = "----codoseo-test-boundary";

/// A `multipart/form-data` body with the pasted text and, when given, a file.
fn multipart(urls: &str, file: Option<(&str, &[u8])>) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(
        format!("--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"urls\"\r\n\r\n{urls}\r\n")
            .as_bytes(),
    );
    let (name, bytes) = file.unwrap_or(("", b""));
    body.extend_from_slice(
        format!(
            "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{name}\"\r\n\
             Content-Type: application/octet-stream\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(bytes);
    body.extend_from_slice(format!("\r\n--{BOUNDARY}--\r\n").as_bytes());
    body
}

async fn preview(
    app: &TestApp,
    site: Uuid,
    cookie: &str,
    urls: &str,
    file: Option<(&str, &[u8])>,
) -> TestResponse {
    let req = Request::builder()
        .method(Method::POST)
        .uri(format!("/s/{site}/list-checks/preview"))
        .header(header::COOKIE, cookie)
        .header(
            header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={BOUNDARY}"),
        )
        .body(Body::from(multipart(urls, file)))
        .unwrap();
    app.send(req).await
}

fn form(urls: &str) -> String {
    format!("urls={}", urlencode(urls))
}

fn urlencode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

async fn checks(app: &TestApp, site: Uuid) -> Vec<list_checks::ListCheck> {
    list_checks::history(app.pool(), site, 100).await.unwrap()
}

/// The part of the page between the head and the end of `main`: the screen's own copy.
fn main_part(body: &str) -> &str {
    let start = body.find("<main").unwrap_or(0);
    let end = body.rfind("</main>").unwrap_or(body.len());
    &body[start..end]
}

/// Runs the queued check as a worker would, with the given results.
async fn finish_with(app: &TestApp, id: Uuid, results: Vec<ListResult>) {
    let claimed = list_checks::claim(app.pool(), "w").await.unwrap().unwrap();
    assert_eq!(claimed.id, id);
    assert!(
        list_checks::finish(app.pool(), id, "w", &results, false)
            .await
            .unwrap()
    );
}

fn ok(url: &str) -> ListResult {
    ListResult {
        url: url.to_owned(),
        verdict: Verdict::Ok,
        hops: Vec::new(),
        final_url: Some(url.to_owned()),
        final_status: Some(200),
        indexability: Some(Indexability::Indexable),
        issues: Some(Vec::new()),
        note: None,
    }
}

#[tokio::test]
async fn the_page_explains_itself_and_the_crawls_page_links_to_it() {
    let app = TestApp::new().await;
    let (account, cookie) = app.login("ana@example.com").await;
    let site = app.site(&account, "shop.example").await;
    let crawls = app
        .get(&format!("/s/{}/crawls", site.id), Some(&cookie))
        .await;
    assert!(
        crawls
            .body
            .contains(&format!("href=\"/s/{}/list-checks\"", site.id)),
        "the Crawls page links to the list check"
    );
    assert!(crawls.body.contains("Check a list of URLs"));

    let res = app
        .get(&format!("/s/{}/list-checks", site.id), Some(&cookie))
        .await;
    assert_eq!(res.status, StatusCode::OK);
    let main = main_part(&res.body);
    for part in [
        "Check a list of URLs",
        "List check, not a crawl",
        "<code>/old-page</code>",
        "https://shop.example/old-page",
        "Upload a .txt or .csv file",
        "never changes your audit, scores, changes or alerts",
        "No list check of shop.example yet",
        "pages to skip and pages to keep to don't apply to a list check",
    ] {
        assert!(main.contains(part), "missing {part:?}");
    }
    assert!(!main.contains('\u{2014}'), "no em dash in the copy");
}

#[tokio::test]
async fn a_clean_pasted_list_starts_at_once_in_the_order_given() {
    let app = TestApp::new().await;
    let (account, cookie) = app.login("ana@example.com").await;
    let site = app.site(&account, "shop.example").await;
    let res = preview(
        &app,
        site.id,
        &cookie,
        "/old-b\r\nhttps://shop.example/old-a\r\nwww.shop.example/c\r\n",
        None,
    )
    .await;
    assert_eq!(res.status, StatusCode::SEE_OTHER, "{}", res.body);
    let all = checks(&app, site.id).await;
    assert_eq!(all.len(), 1);
    let id = all[0].id;
    assert_eq!(
        res.location(),
        Some(format!("/s/{}/list-checks/{id}", site.id).as_str())
    );
    let rows = list_checks::rows(app.pool(), id, None).await.unwrap();
    assert_eq!(
        rows.iter().map(|r| r.url.as_str()).collect::<Vec<_>>(),
        [
            "https://shop.example/old-b",
            "https://shop.example/old-a",
            "https://www.shop.example/c"
        ]
    );

    // Its page says it is waiting, and polls.
    let page = app
        .get(&format!("/s/{}/list-checks/{id}", site.id), Some(&cookie))
        .await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(page.body.contains("Waiting for the checker"));
    assert!(page.body.contains("?part=status"));
    assert!(page.body.contains("Not a crawl"));
}

#[tokio::test]
async fn lines_that_cant_be_checked_come_back_with_the_reason_before_anything_starts() {
    let app = TestApp::with_config(cloud_config()).await;
    let (account, cookie) = app
        .login_with_plan("ana@example.com", Some(Plan::Free))
        .await;
    let site = app.site(&account, "shop.example").await;
    let mut lines = vec![
        "/old-1".to_owned(),
        "https://elsewhere.org/page".to_owned(),
        "not-a-web-address".to_owned(),
        "/old-1".to_owned(),
        "mailto:hi@shop.example".to_owned(),
    ];
    // Past the Free plan's 500 addresses.
    for i in 0..500 {
        lines.push(format!("/p/{i}"));
    }
    let res = preview(&app, site.id, &cookie, &lines.join("\n"), None).await;
    assert_eq!(res.status, StatusCode::OK);
    let main = main_part(&res.body);
    assert!(main.contains("500 addresses ready to check"), "{main}");
    assert!(
        main.contains("5 lines can&#39;t be checked") || main.contains("5 lines can't be checked")
    );
    for part in [
        "Not this site",
        "Only addresses on shop.example can be checked here",
        "Not a web address",
        "Start it with / or https://",
        "Duplicate",
        "Same address as line 1",
        "Over the limit",
        "One check takes up to 500 addresses on your plan",
        "elsewhere.org/page",
        "mailto:hi@shop.example",
        "Check 500 addresses",
    ] {
        assert!(main.contains(part), "missing {part:?}");
    }
    assert!(!main.contains('\u{2014}'));
    assert!(
        checks(&app, site.id).await.is_empty(),
        "nothing started yet"
    );

    // Start takes what the preview took, and checks it again.
    let accepted: Vec<String> = std::iter::once("https://shop.example/old-1".to_owned())
        .chain((0..499).map(|i| format!("https://shop.example/p/{i}")))
        .collect();
    let res = app
        .post(
            &format!("/s/{}/list-checks", site.id),
            &form(&accepted.join("\n")),
            Some(&cookie),
        )
        .await;
    assert_eq!(res.status, StatusCode::SEE_OTHER, "{}", res.body);
    let all = checks(&app, site.id).await;
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].url_count, 500);

    // A start that sneaks in another site's address is shown back, not started.
    let other = app.site(&account, "other.example").await;
    let res = app
        .post(
            &format!("/s/{}/list-checks", other.id),
            &form("https://shop.example/x\n/ok"),
            Some(&cookie),
        )
        .await;
    assert_eq!(res.status, StatusCode::OK);
    assert!(res.body.contains("Not this site"));
    assert!(checks(&app, other.id).await.is_empty());
}

#[tokio::test]
async fn uploads_are_read_as_text_with_csv_columns_bom_and_crlf() {
    let app = TestApp::new().await;
    let (account, cookie) = app.login("ana@example.com").await;
    let site = app.site(&account, "shop.example").await;
    let csv = "\u{feff}Address,Status\r\n\"https://shop.example/a,b\",301\r\n/plain,200\r\n";
    let res = preview(
        &app,
        site.id,
        &cookie,
        "",
        Some(("old.csv", csv.as_bytes())),
    )
    .await;
    // The heading row is shown back.
    assert_eq!(res.status, StatusCode::OK);
    assert!(
        res.body.contains("2 addresses ready to check"),
        "{}",
        res.body
    );
    assert!(res.body.contains("Address"));
    assert!(res.body.contains("https://shop.example/a,b"));

    let txt = "/one\n/two\n";
    let res = preview(
        &app,
        site.id,
        &cookie,
        "",
        Some(("old.txt", txt.as_bytes())),
    )
    .await;
    assert_eq!(res.status, StatusCode::SEE_OTHER);
    let id = checks(&app, site.id).await[0].id;
    let rows = list_checks::rows(app.pool(), id, None).await.unwrap();
    assert_eq!(rows.len(), 2);
    // The file itself is never kept: only the URLs.
    let stored: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM list_check_urls WHERE url NOT LIKE 'https://shop.example/%'",
    )
    .fetch_one(app.pool())
    .await
    .unwrap();
    assert_eq!(stored, 0);
}

#[tokio::test]
async fn large_binary_and_double_inputs_are_refused_with_a_reason() {
    let app = TestApp::new().await;
    let (account, cookie) = app.login("ana@example.com").await;
    let site = app.site(&account, "shop.example").await;

    let big = "/a\n".repeat(200_000);
    let res = preview(
        &app,
        site.id,
        &cookie,
        "",
        Some(("big.txt", big.as_bytes())),
    )
    .await;
    assert_eq!(res.status, StatusCode::OK);
    assert!(res.body.contains("The file is over 512 KB"), "{}", res.body);

    let res = preview(
        &app,
        site.id,
        &cookie,
        "",
        Some(("logo.png", b"\x89PNG\r\n\x1a\n\0\0")),
    )
    .await;
    assert!(res.body.contains("Upload a .txt or .csv file"));

    let res = preview(
        &app,
        site.id,
        &cookie,
        "",
        Some(("list.txt", b"/a\n\0\0\0binary")),
    )
    .await;
    assert!(res.body.contains("isn&#39;t plain text") || res.body.contains("isn't plain text"));

    let res = preview(&app, site.id, &cookie, "/a", Some(("list.txt", b"/b\n"))).await;
    assert!(res.body.contains("Paste a list or upload a file, not both"));

    let res = preview(&app, site.id, &cookie, "  ", None).await;
    assert!(
        res.body
            .contains("Paste some addresses or choose a file first")
    );

    // A body past the limit is cut off unread.
    let huge = vec![b'a'; 3 * 512 * 1024];
    let res = preview(&app, site.id, &cookie, "", Some(("huge.txt", &huge))).await;
    assert_eq!(res.status, StatusCode::OK);
    assert!(res.body.contains("can be up to 512 KB"), "{}", res.body);
    assert!(checks(&app, site.id).await.is_empty());
}

#[tokio::test]
async fn one_check_per_site_at_a_time() {
    let app = TestApp::new().await;
    let (account, cookie) = app.login("ana@example.com").await;
    let site = app.site(&account, "shop.example").await;
    let path = format!("/s/{}/list-checks", site.id);
    assert_eq!(
        app.post(&path, &form("/a"), Some(&cookie)).await.status,
        StatusCode::SEE_OTHER
    );
    let res = app.post(&path, &form("/b"), Some(&cookie)).await;
    assert_eq!(res.status, StatusCode::OK);
    assert!(res.body.contains("already under way"), "{}", res.body);
    // Refused before the list is read, so it is not shown back.
    assert!(!res.body.contains("https://shop.example/b"));
    assert!(res.body.contains("A list check is under way"));
    assert_eq!(checks(&app, site.id).await.len(), 1);
}

#[tokio::test]
async fn the_running_check_shows_its_progress_and_the_page_reloads_when_it_ends() {
    let app = TestApp::new().await;
    let (account, cookie) = app.login("ana@example.com").await;
    let site = app.site(&account, "shop.example").await;
    app.post(
        &format!("/s/{}/list-checks", site.id),
        &form("/a\n/b\n/c"),
        Some(&cookie),
    )
    .await;
    let id = checks(&app, site.id).await[0].id;
    let claimed = list_checks::claim(app.pool(), "w").await.unwrap().unwrap();
    list_checks::heartbeat(
        app.pool(),
        id,
        "w",
        Some(ListProgress { done: 2, total: 3 }),
    )
    .await
    .unwrap();
    let path = format!("/s/{}/list-checks/{id}", site.id);
    let page = app.get(&path, Some(&cookie)).await;
    assert!(page.body.contains("Checking the addresses"));
    assert!(page.body.contains("2 of 3 checked"));
    let poll = app
        .get_hx(&format!("{path}?part=status"), Some(&cookie))
        .await;
    assert!(poll.body.contains("2 of 3 checked"));
    assert!(poll.header("hx-refresh").is_none());
    // The history lists it as under way.
    let index = app
        .get(&format!("/s/{}/list-checks", site.id), Some(&cookie))
        .await;
    assert!(index.body.contains("A list check is under way"));

    let results: Vec<ListResult> = claimed.urls.iter().map(|u| ok(u)).collect();
    list_checks::finish(app.pool(), id, "w", &results, false)
        .await
        .unwrap();
    let poll = app
        .get_hx(&format!("{path}?part=status"), Some(&cookie))
        .await;
    assert_eq!(poll.header("hx-refresh"), Some("true"));
}

#[tokio::test]
async fn the_results_say_where_each_address_ends_up_and_download_as_csv() {
    let app = TestApp::new().await;
    let (account, cookie) = app.login("ana@example.com").await;
    let site = app.site(&account, "shop.example").await;
    app.post(
        &format!("/s/{}/list-checks", site.id),
        &form("/old\n/chain\n/gone\n/=cmd\n/loop"),
        Some(&cookie),
    )
    .await;
    let id = checks(&app, site.id).await[0].id;
    let hop = |s: u16, u: &str| Hop {
        status: s,
        url: u.to_owned(),
    };
    let results = vec![
        ListResult {
            verdict: Verdict::RedirectsToLive,
            hops: vec![hop(301, "https://shop.example/old")],
            final_url: Some("https://shop.example/new".to_owned()),
            ..ok("https://shop.example/old")
        },
        ListResult {
            verdict: Verdict::RedirectChain,
            hops: vec![
                hop(301, "https://shop.example/chain"),
                hop(302, "https://shop.example/step"),
            ],
            final_url: Some("https://shop.example/end".to_owned()),
            indexability: Some(Indexability::Noindex),
            issues: Some(vec!["title_missing".to_owned()]),
            ..ok("https://shop.example/chain")
        },
        ListResult {
            verdict: Verdict::Broken,
            final_status: Some(404),
            indexability: Some(Indexability::ClientError),
            issues: None,
            ..ok("https://shop.example/gone")
        },
        // A cell a spreadsheet would run as a formula stays text.
        ListResult {
            note: Some("=1+1".to_owned()),
            ..ok("https://shop.example/=cmd")
        },
        ListResult {
            verdict: Verdict::Loop,
            hops: vec![
                hop(301, "https://shop.example/loop"),
                hop(301, "https://shop.example/loop2"),
            ],
            final_url: None,
            final_status: None,
            indexability: None,
            issues: None,
            note: Some("The redirects lead back to an address already visited".to_owned()),
            url: "https://shop.example/loop".to_owned(),
        },
    ];
    finish_with(&app, id, results).await;

    let path = format!("/s/{}/list-checks/{id}", site.id);
    let page = app.get(&path, Some(&cookie)).await;
    assert_eq!(page.status, StatusCode::OK);
    let main = main_part(&page.body);
    for part in [
        "3 of 5 addresses land on a live page; 1 is broken; 1 redirects more than once; \
         1 never settles; 1 lands on a page that can&#39;t be indexed",
        "Redirects to a live page",
        "Redirect chain of 2 hops",
        "Broken",
        "Loop",
        "https://shop.example/step",
        "https://shop.example/new",
        "Noindex",
        "The redirects lead back to an address already visited",
        "Download CSV",
        "?verdict=broken",
    ] {
        assert!(main.contains(part), "missing {part:?}:\n{main}");
    }
    assert!(!main.contains('\u{2014}'));

    // The filter shows one verdict.
    let broken = app
        .get(&format!("{path}?verdict=broken"), Some(&cookie))
        .await;
    let main = main_part(&broken.body);
    assert!(main.contains("https://shop.example/gone"));
    assert!(!main.contains("https://shop.example/step"));

    let csv = app.get(&format!("{path}/export.csv"), Some(&cookie)).await;
    assert_eq!(csv.status, StatusCode::OK);
    assert_eq!(csv.header("content-type"), Some("text/csv; charset=utf-8"));
    assert!(
        csv.header("content-disposition")
            .unwrap()
            .contains("shop.example-list-check-")
    );
    let mut lines = csv.body.lines();
    assert_eq!(
        lines.next().unwrap(),
        "Listed address,Verdict,Final status,Final address,Redirects,Redirect chain,\
         Indexability,Issues,Failing checks,Note"
    );
    assert!(csv.body.contains(
        "https://shop.example/chain,Redirect chain of 2 hops,200,https://shop.example/end,2,\
         301 https://shop.example/chain > 302 https://shop.example/step > 200 https://shop.example/end"
    ));
    assert!(csv.body.contains("https://shop.example/=cmd"));
    assert!(csv.body.contains(",'=1+1"), "{}", csv.body);
    assert_eq!(csv.body.lines().count(), 6);
}

#[tokio::test]
async fn another_account_gets_404_everywhere() {
    let app = TestApp::new().await;
    let (ana, ana_cookie) = app.login("ana@example.com").await;
    let (_bob, bob_cookie) = app.login("bob@example.com").await;
    let site = app.site(&ana, "shop.example").await;
    app.post(
        &format!("/s/{}/list-checks", site.id),
        &form("/a"),
        Some(&ana_cookie),
    )
    .await;
    let id = checks(&app, site.id).await[0].id;
    finish_with(&app, id, vec![ok("https://shop.example/a")]).await;
    let base = format!("/s/{}/list-checks", site.id);
    for path in [
        base.clone(),
        format!("{base}/{id}"),
        format!("{base}/{id}/export.csv"),
    ] {
        assert_eq!(
            app.get(&path, Some(&bob_cookie)).await.status,
            StatusCode::NOT_FOUND,
            "{path}"
        );
    }
    assert_eq!(
        app.post(&base, &form("/b"), Some(&bob_cookie)).await.status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        preview(&app, site.id, &bob_cookie, "/b", None).await.status,
        StatusCode::NOT_FOUND
    );
    // Signed out: to the login page.
    let res = app.get(&base, None).await;
    assert!(res.status.is_redirection() || res.status == StatusCode::UNAUTHORIZED);
    assert_eq!(checks(&app, site.id).await.len(), 1);
}

#[tokio::test]
async fn the_demo_and_no_signup_audits_have_no_list_check() {
    let app = TestApp::with_config(cloud_config()).await;
    let demo = app.get("/demo", None).await;
    assert_eq!(demo.status, StatusCode::OK);
    assert!(!demo.body.contains("list-checks"));
    // A no-signup audit's site belongs to no account: nobody can check a list on it.
    let quick: Uuid = sqlx::query_scalar(
        "INSERT INTO sites (domain, start_url) VALUES ('quick.example', 'https://quick.example/') \
         RETURNING id",
    )
    .fetch_one(app.pool())
    .await
    .unwrap();
    let (_ana, cookie) = app.login("ana@example.com").await;
    assert_eq!(
        app.get(&format!("/s/{quick}/list-checks"), Some(&cookie))
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        preview(&app, quick, &cookie, "/a", None).await.status,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn a_list_check_uses_the_free_plans_manual_crawl() {
    let app = TestApp::with_config(cloud_config()).await;
    let (account, cookie) = app
        .login_with_plan("ana@example.com", Some(Plan::Free))
        .await;
    let site = app.site(&account, "shop.example").await;
    let page = app
        .get(&format!("/s/{}/list-checks", site.id), Some(&cookie))
        .await;
    assert!(page.body.contains(
        "A list check counts as a manual crawl. Free plan: 1 manual crawl a week · available now"
    ));
    let res = app
        .post(
            &format!("/s/{}/list-checks", site.id),
            &form("/a"),
            Some(&cookie),
        )
        .await;
    assert_eq!(res.status, StatusCode::SEE_OTHER);
    let id = checks(&app, site.id).await[0].id;
    finish_with(&app, id, vec![ok("https://shop.example/a")]).await;

    // The week's manual crawl is used: the Crawls page and Run crawl say so, and so does a
    // second list check.
    let crawls = app
        .get(&format!("/s/{}/crawls", site.id), Some(&cookie))
        .await;
    assert!(
        crawls
            .body
            .contains("next one available in 7 days · 1 was a list check"),
        "{}",
        crawls.body
    );
    let run = app
        .post_hx(&format!("/s/{}/crawls", site.id), "", Some(&cookie))
        .await;
    assert_eq!(run.status, StatusCode::FORBIDDEN, "{}", run.body);
    let res = app
        .post(
            &format!("/s/{}/list-checks", site.id),
            &form("/b"),
            Some(&cookie),
        )
        .await;
    assert!(
        res.body.contains(
            "A list check counts as a manual crawl, and your Free plan includes 1 manual crawl a week."
        ),
        "{}",
        res.body
    );
    assert_eq!(checks(&app, site.id).await.len(), 1);
}

#[tokio::test]
async fn the_cloud_caps_list_checks_per_account() {
    let app = TestApp::with_config(cloud_config()).await;
    let (account, cookie) = app
        .login_with_plan("ana@example.com", Some(Plan::Pro))
        .await;
    let a = app.site(&account, "a.example").await;
    let b = app.site(&account, "b.example").await;
    for i in 0..list_checks::STARTS_PER_HOUR {
        let site = if i % 2 == 0 { &a } else { &b };
        let res = app
            .post(
                &format!("/s/{}/list-checks", site.id),
                &form("/x"),
                Some(&cookie),
            )
            .await;
        assert_eq!(res.status, StatusCode::SEE_OTHER, "start {i}: {}", res.body);
        let id = checks(&app, site.id).await[0].id;
        finish_with(&app, id, vec![ok(&format!("https://{}/x", site.domain))]).await;
    }
    let res = app
        .post(
            &format!("/s/{}/list-checks", a.id),
            &form("/y"),
            Some(&cookie),
        )
        .await;
    assert_eq!(res.status, StatusCode::OK);
    assert!(
        res.body
            .contains("An account can start 6 list checks an hour. The next one is available"),
        "{}",
        res.body
    );
}

#[tokio::test]
async fn the_sites_skip_and_keep_to_paths_dont_apply_to_a_list() {
    let app = TestApp::new().await;
    let (account, cookie) = app.login("ana@example.com").await;
    let site = app.site(&account, "shop.example").await;
    let settings = codoseo_core::crawl_settings::CrawlSettings {
        exclude: vec![codoseo_core::pattern::PathPattern("/old/*".to_owned())],
        include: vec![codoseo_core::pattern::PathPattern("/blog/*".to_owned())],
        ..Default::default()
    };
    assert!(
        codoseo_store::sites::set_crawl_settings(app.pool(), account.id, site.id, &settings)
            .await
            .unwrap()
    );
    let res = preview(
        &app,
        site.id,
        &cookie,
        "/old/page-1\n/shop/item?utm_source=mail\n",
        None,
    )
    .await;
    assert_eq!(res.status, StatusCode::SEE_OTHER, "{}", res.body);
    let id = checks(&app, site.id).await[0].id;
    let rows = list_checks::rows(app.pool(), id, None).await.unwrap();
    // Exactly as listed: paths the crawl skips, and the query string kept.
    assert_eq!(
        rows.iter().map(|r| r.url.as_str()).collect::<Vec<_>>(),
        [
            "https://shop.example/old/page-1",
            "https://shop.example/shop/item?utm_source=mail"
        ]
    );
}

#[tokio::test]
async fn cancel_ends_a_waiting_check_and_only_its_owner_can() {
    let app = TestApp::new().await;
    let (ana, cookie) = app.login("ana@example.com").await;
    let (_bob, bob_cookie) = app.login("bob@example.com").await;
    let site = app.site(&ana, "shop.example").await;
    app.post(
        &format!("/s/{}/list-checks", site.id),
        &form("/a\n/b"),
        Some(&cookie),
    )
    .await;
    let id = checks(&app, site.id).await[0].id;
    let path = format!("/s/{}/list-checks/{id}", site.id);
    let page = app.get(&path, Some(&cookie)).await;
    assert!(page.body.contains(&format!("action=\"{path}/cancel\"")));
    assert!(page.body.contains(">Cancel</button>"));

    // Another account: 404, and nothing changes.
    let res = app
        .post(&format!("{path}/cancel"), "", Some(&bob_cookie))
        .await;
    assert_eq!(res.status, StatusCode::NOT_FOUND);
    // A cross-site form post (wrong Origin) is refused like every other POST.
    let res = app
        .post_with_headers(
            &format!("{path}/cancel"),
            "",
            Some(&cookie),
            &[("origin", "https://evil.example")],
        )
        .await;
    assert_eq!(res.status, StatusCode::FORBIDDEN);
    assert_eq!(
        checks(&app, site.id).await[0].status,
        list_checks::ListStatus::Queued
    );

    let res = app.post(&format!("{path}/cancel"), "", Some(&cookie)).await;
    assert_eq!(res.status, StatusCode::SEE_OTHER);
    assert_eq!(res.location(), Some(path.as_str()));
    let page = app.get(&path, Some(&cookie)).await;
    assert!(
        page.body.contains("Cancelled before it started"),
        "{}",
        page.body
    );
    assert!(!page.body.contains(">Cancel</button>"));
    let index = app
        .get(&format!("/s/{}/list-checks", site.id), Some(&cookie))
        .await;
    assert!(index.body.contains("Cancelled"));
    // The slot is free again.
    assert_eq!(
        app.post(
            &format!("/s/{}/list-checks", site.id),
            &form("/c"),
            Some(&cookie)
        )
        .await
        .status,
        StatusCode::SEE_OTHER
    );
}

#[tokio::test]
async fn cancelling_a_running_check_says_it_is_stopping_then_shows_what_it_checked() {
    let app = TestApp::new().await;
    let (account, cookie) = app.login("ana@example.com").await;
    let site = app.site(&account, "shop.example").await;
    app.post(
        &format!("/s/{}/list-checks", site.id),
        &form("/a\n/b"),
        Some(&cookie),
    )
    .await;
    let id = checks(&app, site.id).await[0].id;
    list_checks::claim(app.pool(), "w").await.unwrap().unwrap();
    let path = format!("/s/{}/list-checks/{id}", site.id);
    app.post(&format!("{path}/cancel"), "", Some(&cookie)).await;
    let page = app.get(&path, Some(&cookie)).await;
    assert!(
        page.body
            .contains("Stopping after the address being checked")
    );
    assert!(!page.body.contains(">Cancel</button>"));
    // The worker stops and keeps what it checked.
    let results = vec![
        ok("https://shop.example/a"),
        ListResult::not_checked(
            "https://shop.example/b",
            "The check was cancelled before this address",
        ),
    ];
    list_checks::finish(app.pool(), id, "w", &results, true)
        .await
        .unwrap();
    let page = app.get(&path, Some(&cookie)).await;
    let main = main_part(&page.body);
    assert!(main.contains("You cancelled this list check"));
    assert!(main.contains("1 of 2 addresses land on a live page; 1 was not checked"));
    assert!(main.contains("The check was cancelled before this address"));
    let csv = app.get(&format!("{path}/export.csv"), Some(&cookie)).await;
    assert_eq!(csv.status, StatusCode::OK);
    assert_eq!(csv.body.lines().count(), 3);
}

#[tokio::test]
async fn on_a_limited_plan_a_clean_list_asks_before_it_uses_a_manual_crawl() {
    let app = TestApp::with_config(cloud_config()).await;
    let (account, cookie) = app
        .login_with_plan("ana@example.com", Some(Plan::Free))
        .await;
    let site = app.site(&account, "shop.example").await;
    let res = preview(&app, site.id, &cookie, "/a\n/b\n", None).await;
    assert_eq!(res.status, StatusCode::OK);
    let main = main_part(&res.body);
    assert!(main.contains("2 addresses ready to check"));
    assert!(
        main.contains("This uses your 1 manual crawl for this week. You can run another on "),
        "{main}"
    );
    assert!(main.contains("Check 2 addresses"));
    assert!(main.contains(">Back</a>"));
    assert!(!main.contains('\u{2014}'));
    assert!(
        checks(&app, site.id).await.is_empty(),
        "nothing started yet"
    );
    let res = app
        .post(
            &format!("/s/{}/list-checks", site.id),
            &form("https://shop.example/a\nhttps://shop.example/b"),
            Some(&cookie),
        )
        .await;
    assert_eq!(res.status, StatusCode::SEE_OTHER);
    let id = checks(&app, site.id).await[0].id;
    finish_with(
        &app,
        id,
        vec![ok("https://shop.example/a"), ok("https://shop.example/b")],
    )
    .await;
    // Used up: it says when the next one is available, before reading the list.
    let res = preview(&app, site.id, &cookie, "/c\n", None).await;
    let main = main_part(&res.body);
    assert!(
        main.contains("your Free plan includes 1 manual crawl a week. The next one is available"),
        "{main}"
    );
    assert!(!main.contains("Check 1 address"));

    // Lite: 5 a day, and it says how many are left.
    let (lite, lite_cookie) = app
        .login_with_plan("li@example.com", Some(Plan::Lite))
        .await;
    let lsite = app.site(&lite, "lite.example").await;
    let res = preview(&app, lsite.id, &lite_cookie, "/a\n", None).await;
    assert!(
        main_part(&res.body)
            .contains("This uses 1 of your 5 manual crawls a day; 4 left after this.")
    );

    // Pro has no limit: a clean list starts at once.
    let (pro, pro_cookie) = app
        .login_with_plan("pro@example.com", Some(Plan::Pro))
        .await;
    let psite = app.site(&pro, "pro.example").await;
    let res = preview(&app, psite.id, &pro_cookie, "/a\n", None).await;
    assert_eq!(res.status, StatusCode::SEE_OTHER);
}

#[tokio::test]
async fn start_takes_every_list_the_preview_can_take() {
    let app = TestApp::new().await;
    let (account, cookie) = app.login("ana@example.com").await;
    let site = app.site(&account, "shop.example").await;
    // 600 paths of 330 non-ASCII letters: about 400 KB pasted, but about 1.2 MB once
    // percent-encoded, and three times that form-encoded by the browser.
    let path = format!("/{}", "\u{e9}".repeat(330));
    let mut lines: Vec<String> = (0..600).map(|i| format!("{path}{i}")).collect();
    lines.push("not-a-url".to_owned());
    let text = lines.join("\n");
    assert!(text.len() < 512 * 1024);
    let res = preview(&app, site.id, &cookie, &text, None).await;
    assert_eq!(res.status, StatusCode::OK);
    assert!(main_part(&res.body).contains("600 addresses ready to check"));
    let accepted: Vec<String> = (0..600)
        .map(|i| {
            let mut u = url::Url::parse("https://shop.example/").unwrap();
            u.set_path(&format!("{path}{i}"));
            u.to_string()
        })
        .collect();
    let body = accepted.join("\n");
    assert!(body.len() > 512 * 1024, "{} bytes", body.len());
    assert!(accepted.iter().all(|u| u.len() <= 2048));
    let res = app
        .post(
            &format!("/s/{}/list-checks", site.id),
            &form(&body),
            Some(&cookie),
        )
        .await;
    assert_eq!(res.status, StatusCode::SEE_OTHER, "{}", res.body);
    assert_eq!(checks(&app, site.id).await[0].url_count, 600);
}

/// A body that counts the chunks the server pulled from it: 300 chunks of 64 KB (about 19 MB,
/// past every limit).
fn counted_body(pulled: std::sync::Arc<std::sync::atomic::AtomicUsize>) -> Body {
    let chunk = bytes::Bytes::from(vec![b'a'; 64 * 1024]);
    let mut first = true;
    let stream = futures_util::stream::iter(0..300).map(move |_| {
        pulled.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let c = if first {
            first = false;
            bytes::Bytes::from_static(b"urls=")
        } else {
            chunk.clone()
        };
        Ok::<_, std::io::Error>(c)
    });
    Body::from_stream(stream)
}

async fn post_counted(
    app: &TestApp,
    path: &str,
    cookie: &str,
    multipart: bool,
) -> (TestResponse, usize) {
    let pulled = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let content_type = if multipart {
        format!("multipart/form-data; boundary={BOUNDARY}")
    } else {
        "application/x-www-form-urlencoded".to_owned()
    };
    let req = Request::builder()
        .method(Method::POST)
        .uri(path)
        .header(header::COOKIE, cookie)
        .header(header::CONTENT_TYPE, content_type)
        .body(counted_body(pulled.clone()))
        .unwrap();
    let started = std::time::Instant::now();
    let res = app.send(req).await;
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
    (res, pulled.load(std::sync::atomic::Ordering::SeqCst))
}

#[tokio::test]
async fn a_list_is_not_read_for_another_accounts_site_or_a_start_that_cant_happen() {
    let app = TestApp::with_config(cloud_config()).await;
    let (ana, ana_cookie) = app
        .login_with_plan("ana@example.com", Some(Plan::Free))
        .await;
    let (_bob, bob_cookie) = app
        .login_with_plan("bob@example.com", Some(Plan::Pro))
        .await;
    let site = app.site(&ana, "shop.example").await;
    for (path, multipart) in [
        (format!("/s/{}/list-checks", site.id), false),
        (format!("/s/{}/list-checks/preview", site.id), true),
    ] {
        let (res, pulled) = post_counted(&app, &path, &bob_cookie, multipart).await;
        assert_eq!(res.status, StatusCode::NOT_FOUND, "{path}");
        assert!(
            pulled <= 1,
            "{path}: {pulled} chunks read for another account's site"
        );
    }
    // Ana's own site, with her week's manual crawl used: refused before the list is read.
    app.post(
        &format!("/s/{}/list-checks", site.id),
        &form("/a"),
        Some(&ana_cookie),
    )
    .await;
    let id = checks(&app, site.id).await[0].id;
    finish_with(&app, id, vec![ok("https://shop.example/a")]).await;
    let (res, pulled) = post_counted(
        &app,
        &format!("/s/{}/list-checks", site.id),
        &ana_cookie,
        false,
    )
    .await;
    assert_eq!(res.status, StatusCode::OK);
    assert!(
        res.body.contains("The next one is available"),
        "{}",
        res.body
    );
    assert!(
        pulled <= 1,
        "{pulled} chunks read for a start that can't happen"
    );
    assert_eq!(checks(&app, site.id).await.len(), 1);
}

#[tokio::test]
async fn an_account_reads_at_most_two_lists_at_once() {
    let app = TestApp::new().await;
    let (account, cookie) = app.login("ana@example.com").await;
    let site = app.site(&account, "shop.example").await;
    let held: Vec<_> = (0..codoseo_web::routes::list_checks::MAX_READS_PER_ACCOUNT)
        .map(|_| codoseo_web::routes::list_checks::reading_slot(account.id).unwrap())
        .collect();
    let res = preview(&app, site.id, &cookie, "/a\n", None).await;
    assert_eq!(res.status, StatusCode::TOO_MANY_REQUESTS);
    assert!(
        res.body
            .contains("Another list is being read for your account")
    );
    let res = app
        .post(
            &format!("/s/{}/list-checks", site.id),
            &form("/a"),
            Some(&cookie),
        )
        .await;
    assert_eq!(res.status, StatusCode::TOO_MANY_REQUESTS);
    assert!(checks(&app, site.id).await.is_empty());
    // Another account is not held up.
    let (other, other_cookie) = app.login("bob@example.com").await;
    let osite = app.site(&other, "other.example").await;
    assert_eq!(
        preview(&app, osite.id, &other_cookie, "/a\n", None)
            .await
            .status,
        StatusCode::SEE_OTHER
    );
    drop(held);
    assert_eq!(
        preview(&app, site.id, &cookie, "/a\n", None).await.status,
        StatusCode::SEE_OTHER
    );
}
