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
/// A file's name and bytes.
type Upload<'a> = (&'a str, &'a [u8]);
const CHECKER: &str = "/dofollow-link-checker";

/// A `multipart/form-data` POST with text fields and, when named, a file (sent last).
async fn send(
    app: &TestApp,
    path: &str,
    cookie: Option<&str>,
    fields: &[(&str, &str)],
    file: Option<Upload<'_>>,
    ip: Option<&str>,
) -> TestResponse {
    let mut body = Vec::new();
    for (name, value) in fields {
        body.extend_from_slice(
            format!(
                "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
            )
            .as_bytes(),
        );
    }
    // Browsers send the field with an empty name when no file was chosen.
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
    let mut req = Request::builder().method(Method::POST).uri(path).header(
        header::CONTENT_TYPE,
        format!("multipart/form-data; boundary={BOUNDARY}"),
    );
    if let Some(cookie) = cookie {
        req = req.header(header::COOKIE, cookie);
    }
    if let Some(ip) = ip {
        req = req.header("CF-Connecting-IP", ip);
    }
    app.send(req.body(Body::from(body)).unwrap()).await
}

/// Pastes pages.
async fn add(app: &TestApp, site: Uuid, cookie: &str, urls: &str) -> TestResponse {
    app.post(
        &format!("/s/{site}/backlinks"),
        &format!("urls={}", encode(urls)),
        Some(cookie),
    )
    .await
}

/// Uploads a file of links.
async fn import(app: &TestApp, site: Uuid, cookie: &str, file: Option<Upload<'_>>) -> TestResponse {
    let path = format!("/s/{site}/backlinks/import");
    send(app, &path, Some(cookie), &[], file, None).await
}

/// The public form.
async fn submit(app: &TestApp, site: &str, pages: &str, file: Option<Upload<'_>>) -> TestResponse {
    send(
        app,
        CHECKER,
        None,
        &[("site", site), ("pages", pages)],
        file,
        None,
    )
    .await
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
async fn pasted_pages_are_added_and_the_rest_explained() {
    let app = TestApp::with_config(cloud_config()).await;
    let (account, cookie) = app
        .login_with_plan("ana@example.com", Some(Plan::Lite))
        .await;
    let site = app.site(&account, "shop.test").await;

    let page = app
        .get(&format!("/s/{}/backlinks", site.id), Some(&cookie))
        .await;
    assert_eq!(page.status, StatusCode::OK, "{}", page.body);
    for needle in [
        "Import your links from Google Search Console",
        "https://search.google.com/search-console/links",
        "Export external links",
        "Latest links",
        "Or paste the pages yourself",
    ] {
        assert!(page.body.contains(needle), "missing {needle:?}");
    }
    assert!(page.body.contains("0 of 100"));
    assert!(page.body.contains("every day"));

    let res = add(
        &app,
        site.id,
        &cookie,
        "https://blog.example.org/post\nnews.example.net/a\nhttps://blog.example.org/post\n\
         hello there\nhttps://www.shop.test/own\nhttp://10.0.0.1/x",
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

    // Past the plan's 100.
    let many: String = (0..120)
        .map(|i| format!("https://many.example.org/{i}\n"))
        .collect();
    let res = add(&app, site.id, &cookie, &many).await;
    assert!(res.body.contains("100 of 100"));
    assert!(res.body.contains("left out"));
    assert_eq!(urls(&app, site.id).await.len(), 100);

    // Nothing usable: said, and the text is kept.
    let res = add(&app, site.id, &cookie, "nothing here").await;
    assert!(res.body.contains("No page to add in that list."));
    assert!(res.body.contains(">nothing here</textarea>"));
    let res = add(&app, site.id, &cookie, "").await;
    assert!(res.body.contains("Paste the pages that link to you first."));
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
    add(&app, site.id, &cookie, &list).await;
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
    add(&app, site.id, &a, "https://p.example.org/").await;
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
    assert!(!body.contains("name=\"urls\"") && !body.contains("name=\"file\""));
    let res = add(&app, site.id, &cookie, "https://p.example.org/").await;
    assert!(res.status.is_client_error());
    let file: Upload = ("links.csv", b"https://p.example.org/\n");
    let res = import(&app, site.id, &cookie, Some(file)).await;
    assert!(res.status.is_client_error());
    assert!(urls(&app, site.id).await.is_empty());
}

fn encode(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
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

    let res = submit(
        &app,
        "shop.test",
        "https://a.example.org/1\nhttps://b.example.org/2",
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
        ("shop.test", "", "Upload your Search Console file, or paste"),
        ("shop.test", "https://shop.test/me", "on shop.test itself"),
        ("shop.test", "http://127.0.0.1/", "private or internal"),
        ("shop.test", "just words", "Line 1 is not a web address"),
    ] {
        let res = submit(&app, site, pages, None).await;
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
    let post = |pages: String| {
        let app = &app;
        async move {
            let fields = [("site", "shop.test"), ("pages", pages.as_str())];
            send(app, CHECKER, None, &fields, None, Some("203.0.113.7")).await
        }
    };
    let one = || "https://a.example.org/".to_owned();
    assert_eq!(post(many).await.status, StatusCode::SEE_OTHER);
    let pages: i32 = sqlx::query_scalar("SELECT cardinality(pages) FROM backlink_lookups")
        .fetch_one(app.pool())
        .await
        .unwrap();
    assert_eq!(pages, 20);
    // And a visitor's hour runs out.
    for _ in 1..lookups::PER_HOUR {
        assert_eq!(post(one()).await.status, StatusCode::SEE_OTHER);
    }
    let res = post(one()).await;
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
    let res = submit(&app, "shop.test", "https://a.example.org/", None).await;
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

/// Search Console's "Latest links": newest first, several pages from the busy sites.
fn export(sites: usize, pages_each: usize) -> String {
    let mut csv = String::from("Linking page,Last crawled\n");
    for site in 0..sites {
        for page in 0..pages_each {
            csv.push_str(&format!("https://s{site}.example.org/{page},2026-12-01\n"));
        }
    }
    csv
}

#[tokio::test]
async fn a_search_console_export_adds_a_page_from_each_site_first() {
    let app = TestApp::with_config(cloud_config()).await;
    let (account, cookie) = app
        .login_with_plan("ana@example.com", Some(Plan::Lite))
        .await;
    let site = app.site(&account, "shop.test").await;

    // 60 sites with 50 pages each: far more than Lite's 100.
    let csv = export(60, 50);
    let file: Upload = ("shop.test-Latest links.csv", csv.as_bytes());
    let res = import(&app, site.id, &cookie, Some(file)).await;
    assert_eq!(res.status, StatusCode::OK, "{}", res.body);
    for needle in [
        "Your file lists 3,000 pages. Added 100 pages from 60 sites. We are opening them now.",
        "Your plan watches 100 links a site, so we took one page from each site first.",
        "100 of 100",
        "Import new links from Google Search Console",
    ] {
        assert!(res.body.contains(needle), "missing {needle:?}");
    }
    let listed = urls(&app, site.id).await;
    assert_eq!(listed[0], "https://s0.example.org/0");
    assert_eq!(listed[59], "https://s59.example.org/0");
    assert_eq!(listed[60], "https://s0.example.org/1");

    // The answer's own address leads back to the list.
    let again = app
        .get(&format!("/s/{}/backlinks/import", site.id), Some(&cookie))
        .await;
    assert_eq!(
        again.location(),
        Some(format!("/s/{}/backlinks", site.id).as_str())
    );

    // Full: said before the file is read.
    let res = import(&app, site.id, &cookie, Some(file)).await;
    assert!(res.body.contains("Your list is full"));

    // With room again, a fresh export brings the sites not on the list yet.
    sqlx::query("DELETE FROM backlinks WHERE url LIKE '%/1'")
        .execute(app.pool())
        .await
        .unwrap();
    let fresh = format!("{}https://new.example.net/post,2026-12-20\n", export(60, 1));
    let res = import(
        &app,
        site.id,
        &cookie,
        Some(("links.csv", fresh.as_bytes())),
    )
    .await;
    assert!(
        res.body.contains("Added 1 page from 1 site."),
        "{}",
        res.body
    );
    let listed = urls(&app, site.id).await;
    assert_eq!(listed.last().unwrap(), "https://new.example.net/post");
    let res = import(
        &app,
        site.id,
        &cookie,
        Some(("links.csv", fresh.as_bytes())),
    )
    .await;
    assert!(res.body.contains("already on your list"));
}

#[tokio::test]
async fn the_wrong_file_is_answered_with_what_to_do() {
    let app = TestApp::with_config(cloud_config()).await;
    let (account, cookie) = app
        .login_with_plan("ana@example.com", Some(Plan::Pro))
        .await;
    let site = app.site(&account, "shop.test").await;
    let cases: [(Option<Upload>, &str); 5] = [
        (None, "Choose the file you downloaded"),
        (
            Some(("sites.csv", b"Site,Linking pages\ngithub.com,12\n")),
            "Top linking sites",
        ),
        (
            Some(("pages.csv", b"Target page,Links\nhttps://shop.test/a,12\n")),
            "Top linked pages",
        ),
        (Some(("links.xls", b"\xd0\xcf\x11\xe0\0\0")), "Download CSV"),
        (
            Some(("links.zip", b"PK\x03\x04 broken")),
            "could not be read",
        ),
    ];
    for (file, needle) in cases {
        let res = import(&app, site.id, &cookie, file).await;
        assert_eq!(res.status, StatusCode::OK);
        assert!(res.body.contains(needle), "missing {needle:?}");
        assert!(urls(&app, site.id).await.is_empty());
    }
    let (_, other) = app.login_with_plan("bo@example.com", Some(Plan::Pro)).await;
    let file: Upload = ("links.csv", b"https://p.example.org/\n");
    let res = import(&app, site.id, &other, Some(file)).await;
    assert_eq!(res.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_large_export_is_read_and_a_larger_file_refused() {
    let app = TestApp::with_config(cloud_config()).await;
    let (account, cookie) = app
        .login_with_plan("ana@example.com", Some(Plan::Pro))
        .await;
    let site = app.site(&account, "shop.test").await;
    // The most Search Console exports.
    let csv = export(1_000, 100);
    let file: Upload = ("links.csv", csv.as_bytes());
    let res = import(&app, site.id, &cookie, Some(file)).await;
    assert!(
        res.body
            .contains("Your file lists 100,000 pages. Added 500 pages from 500 sites."),
        "{}",
        res.body
    );
    sqlx::query("DELETE FROM backlinks")
        .execute(app.pool())
        .await
        .unwrap();
    let huge = vec![b'a'; 21 * 1024 * 1024];
    let res = import(&app, site.id, &cookie, Some(("links.csv", &huge))).await;
    assert!(res.body.contains("over 20 MB"), "{}", res.status);
}

#[tokio::test]
async fn the_public_page_takes_the_export_too() {
    let app = TestApp::with_config(cloud_config()).await;
    let page = app.get(CHECKER, None).await.body;
    for needle in [
        "Don&#39;t know who links to you?",
        "https://search.google.com/search-console/links",
    ] {
        assert!(
            page.contains(needle) || page.contains(&needle.replace("&#39;", "'")),
            "missing {needle:?}"
        );
    }
    let csv = export(30, 2);
    let res = submit(
        &app,
        "shop.test",
        "https://typed.example.net/post",
        Some(("links.csv", csv.as_bytes())),
    )
    .await;
    assert_eq!(res.status, StatusCode::SEE_OTHER, "{}", res.body);
    let to = res.location().unwrap();
    assert!(to.ends_with("?of=60"), "{to}");
    let pages: Vec<String> = sqlx::query_scalar("SELECT pages FROM backlink_lookups")
        .fetch_one(app.pool())
        .await
        .unwrap();
    assert_eq!(pages.len(), lookups::MAX_PAGES);
    assert_eq!(pages[0], "https://typed.example.net/post");
    assert_eq!(pages[19], "https://s18.example.org/0", "one from each site");
    let body = app.get(to, None).await.body;
    assert!(body.contains("20 of the 60 pages in your file"));

    let sites: Upload = ("sites.csv", b"Site,Linking pages\ngithub.com,12\n");
    let res = submit(&app, "shop.test", "", Some(sites)).await;
    assert_eq!(res.status, StatusCode::BAD_REQUEST);
    assert!(res.body.contains("Top linking sites"));
}
