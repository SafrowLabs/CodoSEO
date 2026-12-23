//! `/s/{site}/backlinks`: on Lite and Pro the owner lists pages (pasted, or a Search Console
//! export), sees what the last check read, filters, rechecks and removes; Free sees what it is and
//! where to get it; nobody sees another account's. And `/dofollow-link-checker`: the public form,
//! what it refuses, its limits and its results.

mod support;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use codoseo_core::backlink::{BacklinkCheck, FoundLink, Reading};
use codoseo_core::plan::Plan;
use codoseo_store::backlink_lookups as lookups;
use codoseo_store::backlinks::{self, Show};
use support::{TestApp, TestResponse, cloud_config, cloud_config_with};
use uuid::Uuid;

const BOUNDARY: &str = "----codoseo-test-boundary";
const CHECKER: &str = "/dofollow-link-checker";

async fn add(
    app: &TestApp,
    site: Uuid,
    cookie: &str,
    urls: &str,
    file: Option<(&str, &str)>,
) -> TestResponse {
    let (name, text) = file.unwrap_or(("", ""));
    let body = format!(
        "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"urls\"\r\n\r\n{urls}\r\n\
         --{BOUNDARY}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{name}\"\r\n\
         Content-Type: application/octet-stream\r\n\r\n{text}\r\n--{BOUNDARY}--\r\n"
    );
    let req = Request::builder()
        .method(Method::POST)
        .uri(format!("/s/{site}/backlinks"))
        .header(header::COOKIE, cookie)
        .header(
            header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={BOUNDARY}"),
        )
        .body(Body::from(body))
        .unwrap();
    app.send(req).await
}

fn check(reading: Reading) -> BacklinkCheck {
    BacklinkCheck {
        reading,
        final_url: None,
        out_of_time: false,
    }
}

fn link(anchor: &str, nofollow: bool) -> FoundLink {
    FoundLink {
        anchor: anchor.to_owned(),
        target: "https://shop.test/sale".to_owned(),
        nofollow,
        links: 1,
        ..FoundLink::default()
    }
}

/// Gives the due links these checks, in the order listed.
async fn checked(app: &TestApp, checks: &[BacklinkCheck]) {
    sqlx::query("UPDATE backlinks SET next_check_at = now() - interval '1 second'")
        .execute(app.pool())
        .await
        .unwrap();
    let batch = backlinks::claim(app.pool(), "w").await.unwrap().unwrap();
    assert_eq!(batch.links.len(), checks.len());
    backlinks::finish(app.pool(), "w", &batch, checks)
        .await
        .unwrap();
}

async fn urls(app: &TestApp, site: Uuid) -> Vec<String> {
    backlinks::list(app.pool(), site, Show::All, 1000, 0)
        .await
        .unwrap()
        .into_iter()
        .map(|l| l.url)
        .collect()
}

#[tokio::test]
async fn pages_are_added_from_text_or_an_export_and_the_rest_explained() {
    let app = TestApp::with_config(cloud_config()).await;
    let (account, cookie) = app
        .login_with_plan("ana@example.com", Some(Plan::Lite))
        .await;
    let site = app.site(&account, "shop.test").await;

    let page = app
        .get(&format!("/s/{}/backlinks", site.id), Some(&cookie))
        .await;
    assert_eq!(page.status, StatusCode::OK, "{}", page.body);
    assert!(page.body.contains("Pages that link to you"));
    assert!(page.body.contains("0 of 100"));
    assert!(page.body.contains("every day"));

    let res = add(
        &app,
        site.id,
        &cookie,
        "https://blog.example.org/post\nnews.example.net/a\nhttps://blog.example.org/post\n\
         hello there\nhttps://www.shop.test/own\nhttp://10.0.0.1/x",
        None,
    )
    .await;
    assert_eq!(res.status, StatusCode::OK, "{}", res.body);
    for needle in [
        "Added 2 pages. We are opening them now.",
        "Line 4 is not a web address: hello",
        "a page on shop.test itself",
        "private or internal addresses",
        "2 of 100",
        "Checking 2 links",
        "hx-trigger=\"every 4s\"",
    ] {
        assert!(res.body.contains(needle), "missing {needle:?}");
    }
    assert_eq!(
        urls(&app, site.id).await,
        [
            "https://blog.example.org/post",
            "https://news.example.net/a"
        ]
    );

    // A Search Console export: the heading row is not an error, the date column is ignored.
    let csv = "Linking page,Last crawled\nhttps://a.example.org/1,2026-12-01\n\
               https://blog.example.org/post,2026-12-02\n";
    let res = add(&app, site.id, &cookie, "", Some(("links.csv", csv))).await;
    assert!(
        res.body
            .contains("Added 1 page. We are opening it now. 1 page was already on your list.")
    );
    assert!(!res.body.contains("is not a web address"));

    // Past the plan's 100.
    let many: String = (0..120)
        .map(|i| format!("https://many.example.org/{i}\n"))
        .collect();
    let res = add(&app, site.id, &cookie, &many, None).await;
    assert!(res.body.contains("100 of 100"));
    assert!(res.body.contains("left out"));
    assert_eq!(urls(&app, site.id).await.len(), 100);

    // Nothing usable: said, and the text is kept.
    let res = add(&app, site.id, &cookie, "nothing here", None).await;
    assert!(res.body.contains("No page to add in that list."));
    assert!(res.body.contains(">nothing here</textarea>"));
    let res = add(&app, site.id, &cookie, "", None).await;
    assert!(res.body.contains("or choose a file first"));
}

#[tokio::test]
async fn the_list_says_what_each_check_read() {
    let app = TestApp::with_config(cloud_config()).await;
    let (account, cookie) = app
        .login_with_plan("ana@example.com", Some(Plan::Pro))
        .await;
    let site = app.site(&account, "shop.test").await;
    let list: String = (1..=5)
        .map(|i| format!("https://p{i}.example.org/\n"))
        .collect();
    add(&app, site.id, &cookie, &list, None).await;
    checked(
        &app,
        &[
            check(Reading::Found {
                link: link("Best <shop>", false),
            }),
            check(Reading::Found {
                link: FoundLink {
                    noindex: true,
                    ..link("", true)
                },
            }),
            check(Reading::Missing),
            check(Reading::PageGone { status: 404 }),
            BacklinkCheck::unknown("p5.example.org refused our checker (HTTP 403)"),
        ],
    )
    .await;
    let base = format!("/s/{}/backlinks", site.id);
    let body = app.get(&base, Some(&cookie)).await.body;
    for needle in [
        "Best &#60;shop&#62;",
        "Image or icon, no text",
        "Noindex page",
        "No link found",
        "Page gone",
        "refused our checker (HTTP 403).",
        "shop.test/sale",
        "Check now",
    ] {
        assert!(body.contains(needle), "missing {needle:?}");
    }
    assert!(!body.contains("every 4s"), "nothing is being checked");
    // Two lost ones, in red in the sidebar.
    assert!(body.contains("<span class=\"count alert\">2</span>"));

    // The live one misses once: still live, and it says so.
    sqlx::query("DELETE FROM backlinks WHERE url <> 'https://p1.example.org/'")
        .execute(app.pool())
        .await
        .unwrap();
    checked(&app, &[check(Reading::Missing)]).await;
    let body = app.get(&base, Some(&cookie)).await.body;
    assert!(body.contains("Not found on the last check. We look again"));
    checked(&app, &[check(Reading::Missing)]).await;
    let body = app
        .get(&format!("{base}?show=missing"), Some(&cookie))
        .await
        .body;
    assert!(body.contains(">Lost</span>") && body.contains("last seen"));
    let body = app
        .get(&format!("{base}?show=dofollow"), Some(&cookie))
        .await
        .body;
    assert!(body.contains("No link here."));

    // The poll gets the list alone.
    let part = app.get_hx(&base, Some(&cookie)).await.body;
    assert!(part.contains("id=\"bl-list\"") && !part.contains("<html"));
}

#[tokio::test]
async fn rechecking_and_removing_are_the_owners() {
    let app = TestApp::with_config(cloud_config()).await;
    let (ana, a) = app
        .login_with_plan("ana@example.com", Some(Plan::Pro))
        .await;
    let (_, b) = app.login_with_plan("bo@example.com", Some(Plan::Pro)).await;
    let site = app.site(&ana, "shop.test").await;
    add(&app, site.id, &a, "https://p.example.org/", None).await;
    checked(&app, &[check(Reading::Missing)]).await;
    let id = backlinks::list(app.pool(), site.id, Show::All, 1, 0)
        .await
        .unwrap()[0]
        .id;
    let base = format!("/s/{}/backlinks", site.id);
    let checking = || async {
        backlinks::counts(app.pool(), site.id, 500)
            .await
            .unwrap()
            .checking
    };

    for path in [format!("{base}/check"), format!("{base}/{id}/remove")] {
        assert_eq!(
            app.post(&path, "", Some(&b)).await.status,
            StatusCode::NOT_FOUND
        );
    }
    assert_eq!(app.get(&base, Some(&b)).await.status, StatusCode::NOT_FOUND);
    assert_eq!(checking().await, 0);

    // Checked under an hour ago: said, and nothing is opened again.
    let res = app.post(&format!("{base}/check"), "", Some(&a)).await;
    assert!(
        res.body.contains("checked in the last hour"),
        "{}",
        res.body
    );
    assert_eq!(checking().await, 0);
    sqlx::query("UPDATE backlinks SET checked_at = now() - interval '2 hours'")
        .execute(app.pool())
        .await
        .unwrap();
    let res = app.post(&format!("{base}/check"), "", Some(&a)).await;
    assert_eq!(res.location(), Some(base.as_str()));
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert_eq!(checking().await, 1);
    app.post(&format!("{base}/{id}/remove"), "", Some(&a)).await;
    assert!(urls(&app, site.id).await.is_empty());
}

#[tokio::test]
async fn free_sees_what_it_is_and_cannot_add() {
    let app = TestApp::with_config(cloud_config()).await;
    let (account, cookie) = app
        .login_with_plan("ana@example.com", Some(Plan::Free))
        .await;
    let site = app.site(&account, "shop.test").await;
    let body = app
        .get(&format!("/s/{}/backlinks", site.id), Some(&cookie))
        .await
        .body;
    for needle in [
        "Know when you lose a link",
        "Lite watches 100 links",
        "Pro 500",
        CHECKER,
    ] {
        assert!(body.contains(needle), "missing {needle:?}");
    }
    assert!(!body.contains("name=\"urls\""));
    let res = add(&app, site.id, &cookie, "https://p.example.org/", None).await;
    assert!(res.status.is_client_error());
    assert!(urls(&app, site.id).await.is_empty());
}

fn encode(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

fn form(site: &str, pages: &str) -> String {
    format!("site={}&pages={}", encode(site), encode(pages))
}

#[tokio::test]
async fn the_public_page_is_for_search_engines_and_its_results_are_not() {
    let app = TestApp::with_config(cloud_config()).await;
    let page = app.get(CHECKER, None).await;
    assert_eq!(page.status, StatusCode::OK, "{}", page.body);
    for needle in [
        "<title>Dofollow link checker: are your backlinks still live?</title>",
        "index, follow",
        "rel=\"canonical\"",
        "Lite watches 100 links for each site and Pro 500",
        "Up to 20 pages. No sign-up.",
    ] {
        assert!(page.body.contains(needle), "missing {needle:?}");
    }
    assert!(!page.body.contains('\u{2014}'), "no em dash in the copy");
    let sitemap = app.get("/sitemap.xml", None).await.body;
    assert!(sitemap.contains(CHECKER));
    let alias = app.get("/backlink-monitor", None).await;
    assert_eq!(alias.location(), Some(CHECKER));

    let res = app
        .post(
            CHECKER,
            &form(
                "shop.test",
                "https://a.example.org/1\nhttps://b.example.org/2",
            ),
            None,
        )
        .await;
    assert_eq!(res.status, StatusCode::SEE_OTHER, "{}", res.body);
    let to = res.location().unwrap().to_owned();
    let body = app.get(&to, None).await.body;
    assert!(body.contains("noindex, nofollow"));
    assert!(body.contains("Links to shop.test") && body.contains("every 2s"));

    let run = lookups::claim(app.pool(), "w").await.unwrap().unwrap();
    let found = check(Reading::Found {
        link: link("Shop", false),
    });
    lookups::settle(app.pool(), run.id, "w", 0, &found)
        .await
        .unwrap();
    let part = app.get_hx(&to, None).await.body;
    assert!(part.contains("Opened 1 of 2 pages") && !part.contains("<html"));
    lookups::settle(
        app.pool(),
        run.id,
        "w",
        1,
        &check(Reading::PageGone { status: 0 }),
    )
    .await
    .unwrap();
    lookups::finish(app.pool(), run.id, "w", true)
        .await
        .unwrap();
    let body = app.get(&to, None).await.body;
    assert!(body.contains("Dofollow") && body.contains("No server answers at this address."));
    assert!(!body.contains("every 2s"));

    for gone in [
        format!("{CHECKER}/{}", Uuid::new_v4()),
        format!("{CHECKER}/x"),
    ] {
        assert_eq!(app.get(&gone, None).await.status, StatusCode::NOT_FOUND);
    }
}

#[tokio::test]
async fn the_public_form_refuses_in_plain_words_and_keeps_what_was_typed() {
    let app = TestApp::with_config(cloud_config()).await;
    for (site, pages, needle) in [
        ("", "https://a.example.org/", "Enter your site"),
        ("localhost", "https://a.example.org/", "private or internal"),
        ("shop.test", "", "Add at least one page"),
        ("shop.test", "https://shop.test/me", "on shop.test itself"),
        ("shop.test", "http://127.0.0.1/", "private or internal"),
        ("shop.test", "just words", "Line 1 is not a web address"),
    ] {
        let res = app.post(CHECKER, &form(site, pages), None).await;
        assert_eq!(res.status, StatusCode::BAD_REQUEST, "{site} {pages}");
        assert!(res.body.contains(needle), "missing {needle:?}");
        if !pages.is_empty() {
            assert!(res.body.contains(&format!(">{pages}</textarea>")));
        }
    }
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM backlink_lookups")
        .fetch_one(app.pool())
        .await
        .unwrap();
    assert_eq!(n, 0);

    // More than 20 pages: the first 20 run.
    let many: String = (0..25)
        .map(|i| format!("https://many.example.org/{i}\n"))
        .collect();
    let ip = [("CF-Connecting-IP", "203.0.113.7")];
    let post = |body: String| {
        let app = &app;
        async move { app.post_with_headers(CHECKER, &body, None, &ip).await }
    };
    assert_eq!(
        post(form("shop.test", &many)).await.status,
        StatusCode::SEE_OTHER
    );
    let pages: i32 = sqlx::query_scalar("SELECT cardinality(pages) FROM backlink_lookups")
        .fetch_one(app.pool())
        .await
        .unwrap();
    assert_eq!(pages, 20);
    // And a visitor's hour runs out.
    for _ in 1..lookups::PER_HOUR {
        assert_eq!(
            post(form("shop.test", "https://a.example.org/"))
                .await
                .status,
            StatusCode::SEE_OTHER
        );
    }
    let res = post(form("shop.test", "https://a.example.org/")).await;
    assert_eq!(res.status, StatusCode::TOO_MANY_REQUESTS);
    assert!(res.header("retry-after").is_some());
    assert!(res.body.contains("5 checks an hour and 20 a day"));
}

#[tokio::test]
async fn the_public_form_needs_the_bot_check_when_there_is_one() {
    let app = TestApp::with_config(cloud_config_with(&[
        ("TURNSTILE_SITE_KEY", "site-key"),
        ("TURNSTILE_SECRET", "secret"),
    ]))
    .await;
    let page = app.get(CHECKER, None).await.body;
    assert!(page.contains("data-action=\"backlinks\""));
    let res = app
        .post(CHECKER, &form("shop.test", "https://a.example.org/"), None)
        .await;
    assert_eq!(res.status, StatusCode::BAD_REQUEST);
    assert!(res.body.contains("The bot check didn&#39;t pass") || res.body.contains("bot check"));
}

#[tokio::test]
async fn a_self_hosted_copy_has_the_monitor_and_no_public_page() {
    let app = TestApp::new().await;
    for path in [CHECKER, "/backlink-monitor"] {
        assert_eq!(app.get(path, None).await.status, StatusCode::NOT_FOUND);
    }
    let (account, cookie) = app
        .login_with_plan("ana@example.com", Some(Plan::SelfHosted))
        .await;
    let site = app.site(&account, "shop.test").await;
    let body = app
        .get(&format!("/s/{}/backlinks", site.id), Some(&cookie))
        .await
        .body;
    assert!(body.contains("0 of 2,000"));
}
