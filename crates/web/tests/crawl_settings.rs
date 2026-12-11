//! The crawl settings screen: the form and its plain-language help, saving (htmx and plain
//! posts), validation errors shown beside their fields with nothing saved, the latest crawl's
//! skipped count on the screen and on the audit, the links to it, and that another account can
//! neither see nor change a site's settings.

mod support;

use axum::http::StatusCode;
use codoseo_core::crawl_settings::{CrawlSettings, QueryParams};
use codoseo_core::pattern::PathPattern;
use codoseo_store::sites::Site;
use support::{TestApp, cloud_config, page};

const DOMAIN: &str = "shop.example.com";

async fn setup() -> (TestApp, Site, String, uuid::Uuid) {
    let app = TestApp::new().await;
    let (account, cookie) = app.login("ana@example.com").await;
    let site = app.site(&account, DOMAIN).await;
    (app, site, cookie, account.id)
}

async fn saved(app: &TestApp, account: uuid::Uuid, site: &Site) -> CrawlSettings {
    codoseo_store::sites::crawl_settings(app.pool(), account, site.id)
        .await
        .unwrap()
        .expect("the site")
}

fn encode(pairs: &[(&str, &str)]) -> String {
    pairs
        .iter()
        .map(|(k, v)| format!("{k}={}", urlencode(v)))
        .collect::<Vec<_>>()
        .join("&")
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

/// The screen's own part: the header, the form and the rail.
fn section(body: &str) -> &str {
    let start = body
        .find(r#"<div class="page pol cs">"#)
        .expect("the screen");
    let end = body[start..].find("</aside>").expect("the rail") + start;
    &body[start..end]
}

#[tokio::test]
async fn the_screen_explains_each_setting_with_an_example() {
    let (app, site, cookie, _) = setup().await;
    let res = app
        .get(&format!("/s/{}/crawl-settings", site.id), Some(&cookie))
        .await;
    assert_eq!(res.status, StatusCode::OK);
    let s = section(&res.body);
    for needle in [
        "<h1>Crawl settings</h1>",
        "Skip these pages",
        "Example: <code>/search</code> and <code>/cart/*</code>",
        "Only crawl these pages",
        "Your start page is always opened",
        "How many clicks deep",
        "Extra bits after the ? in addresses",
        "Subdomains",
        "blog.shop.example.com",
        "Crawl speed",
        "We never go faster than 5 pages a second",
        "Changes take effect on the next crawl",
        "No finished crawl yet",
        r#"aria-current="page">Crawl settings</a>"#,
        "Using the defaults",
    ] {
        assert!(s.contains(needle), "missing {needle:?}");
    }
    assert!(!s.contains('\u{2014}'), "no em dash in the copy");
    // The speed only goes down from the default.
    assert!(s.contains(r#"<option value="5" selected>"#));
    assert!(!s.contains(r#"<option value="10""#));
}

#[tokio::test]
async fn the_policy_tabs_and_the_site_menu_link_here() {
    let (app, site, cookie, _) = setup().await;
    let href = format!(r#"href="/s/{}/crawl-settings""#, site.id);
    let policy = app
        .get(&format!("/s/{}/policy", site.id), Some(&cookie))
        .await;
    assert!(policy.body.contains(&href));
    let sites = app.get("/sites", Some(&cookie)).await;
    assert!(sites.body.contains(&href));
}

#[tokio::test]
async fn saving_stores_the_settings_and_shows_them_again() {
    let (app, site, cookie, account) = setup().await;
    let path = format!("/s/{}/crawl-settings", site.id);
    let form = encode(&[
        ("exclude", "/search\ncart/*"),
        ("include", ""),
        ("depth", "4"),
        ("params", "strip"),
        ("param_names", "utm_*, sort"),
        ("subdomains", "off"),
        ("subdomains", "on"),
        ("speed", "2"),
    ]);
    let res = app.post_hx(&path, &form, Some(&cookie)).await;
    assert_eq!(res.status, StatusCode::OK);
    let trigger = res.header("hx-trigger").expect("a toast");
    assert!(trigger.contains("apply from the next crawl"), "{trigger}");
    assert_eq!(res.header("hx-replace-url"), Some(path.as_str()));
    assert_eq!(
        saved(&app, account, &site).await,
        CrawlSettings {
            exclude: vec![PathPattern("/search".into()), PathPattern("/cart/*".into())],
            include: Vec::new(),
            max_depth: Some(4),
            query_params: QueryParams::Strip(vec!["utm_*".into(), "sort".into()]),
            subdomains: true,
            requests_per_sec: Some(2),
        }
    );
    let s = section(&res.body);
    assert!(s.contains("/search\n/cart/*</textarea>"));
    assert!(s.contains(r#"value="utm_*, sort""#));
    assert!(s.contains(r#"<option value="2" selected>"#));
    assert!(s.contains(r#"id="cs-subdomains" name="subdomains" value="on" checked"#));
    assert!(s.contains("Your settings apply to every crawl"));

    // A plain post redirects back; the defaults again store no speed.
    let form = encode(&[("params", "keep"), ("subdomains", "off"), ("speed", "5")]);
    let res = app.post(&path, &form, Some(&cookie)).await;
    assert_eq!(res.status, StatusCode::SEE_OTHER);
    assert_eq!(res.location(), Some(path.as_str()));
    assert_eq!(saved(&app, account, &site).await, CrawlSettings::default());
}

#[tokio::test]
async fn problems_are_shown_beside_their_fields_and_nothing_is_saved() {
    let (app, site, cookie, account) = setup().await;
    let path = format!("/s/{}/crawl-settings", site.id);
    let form = encode(&[
        ("exclude", "/ok\n/has space"),
        ("depth", "0"),
        ("params", "strip"),
        ("param_names", ""),
        ("speed", "20"),
    ]);
    let res = app.post_hx(&path, &form, Some(&cookie)).await;
    assert_eq!(res.status, StatusCode::OK);
    assert!(res.header("hx-trigger").is_none(), "no saved toast");
    let s = section(&res.body);
    for needle in [
        "These settings can't be saved yet",
        "can&#39;t contain spaces",
        "between 1 and 100",
        "Name at least one parameter",
        "between 1 and 5 pages a second",
        // What was typed stays in the form.
        "/ok\n/has space</textarea>",
        r#"aria-invalid="true""#,
    ] {
        assert!(s.contains(needle), "missing {needle:?}");
    }
    assert_eq!(saved(&app, account, &site).await, CrawlSettings::default());
}

#[tokio::test]
async fn another_account_can_neither_see_nor_change_the_settings() {
    let (app, site, cookie, account) = setup().await;
    let path = format!("/s/{}/crawl-settings", site.id);
    app.post(&path, &encode(&[("exclude", "/cart/*")]), Some(&cookie))
        .await;
    let (_, other) = app.login("bo@example.com").await;
    assert_eq!(
        app.get(&path, Some(&other)).await.status,
        StatusCode::NOT_FOUND
    );
    let res = app
        .post(
            &path,
            &encode(&[("exclude", "/everything/*")]),
            Some(&other),
        )
        .await;
    assert_eq!(res.status, StatusCode::NOT_FOUND);
    assert_eq!(
        saved(&app, account, &site).await.exclude,
        vec![PathPattern("/cart/*".into())]
    );
    // Signed out: to the login page, nothing saved.
    let res = app
        .post(&path, &encode(&[("exclude", "/everything/*")]), None)
        .await;
    assert_ne!(res.status, StatusCode::OK);
    assert_eq!(
        saved(&app, account, &site).await.exclude,
        vec![PathPattern("/cart/*".into())]
    );
}

#[tokio::test]
async fn the_latest_crawl_shows_how_many_urls_the_settings_skipped() {
    let (app, site, cookie, _) = setup().await;
    let crawl = app
        .finished_crawl(
            &site,
            vec![page(DOMAIN, "/"), page(DOMAIN, "/shoes")],
            Vec::new(),
        )
        .await;
    sqlx::query(
        "UPDATE crawls SET summary = jsonb_set(summary, '{report_summary,skipped_by_settings}', \
         '1204') WHERE id = $1",
    )
    .bind(crawl)
    .execute(app.pool())
    .await
    .unwrap();
    let res = app
        .get(&format!("/s/{}/crawl-settings", site.id), Some(&cookie))
        .await;
    let s = section(&res.body);
    assert!(
        s.contains("<b>1,204</b><span>skipped by your settings</span>"),
        "{s}"
    );
    assert!(s.contains("<b>2</b><span>pages crawled</span>"));
    let audit = app
        .get(&format!("/s/{}/audit", site.id), Some(&cookie))
        .await;
    assert!(audit.body.contains("1,204 skipped by your crawl settings"));
}

#[tokio::test]
async fn an_unverified_cloud_site_is_told_its_crawls_go_at_two_pages_a_second() {
    let app = TestApp::with_config(cloud_config()).await;
    let (account, cookie) = app.login("ana@example.com").await;
    let site = app.site(&account, DOMAIN).await;
    let path = format!("/s/{}/crawl-settings", site.id);

    let res = app.get(&path, Some(&cookie)).await;
    assert_eq!(res.status, StatusCode::OK);
    assert!(
        res.body
            .contains("Using the defaults: the whole site, 2 pages a second")
    );
    assert!(res.body.contains("we crawl it at 2 pages a second at most"));

    sqlx::query("UPDATE sites SET verified_at = now(), verify_method = 'file' WHERE id = $1")
        .bind(site.id)
        .execute(app.pool())
        .await
        .unwrap();
    let res = app.get(&path, Some(&cookie)).await;
    assert!(
        res.body
            .contains("Using the defaults: the whole site, 5 pages a second")
    );
    assert!(!res.body.contains("we crawl it at 2 pages a second at most"));
}

#[tokio::test]
async fn self_hosted_never_mentions_the_unverified_pace() {
    let (app, site, cookie, _) = setup().await;
    let res = app
        .get(&format!("/s/{}/crawl-settings", site.id), Some(&cookie))
        .await;
    assert!(
        res.body
            .contains("Using the defaults: the whole site, 5 pages a second")
    );
    assert!(!res.body.contains("we crawl it at 2 pages a second at most"));
}
