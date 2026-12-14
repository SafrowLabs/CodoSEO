//! The Access group of the crawl settings screen: the plain-language steps to verify a site, saving
//! a password and headers (inactive until verified in the cloud, active at once self-hosted), the
//! verification check against a local fake site behind a password, errors shown beside their
//! fields with nothing saved, saved secrets never sent back to the browser or out through the API,
//! and another account getting a 404 everywhere.

mod support;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use codoseo_core::access::{Credentials, UserAgentChoice};
use codoseo_store::accounts::Account;
use codoseo_store::site_access::SavedCredentials;
use codoseo_store::sites::Site;
use codoseo_testkit::{Page, SiteBuilder, TestSite};
use support::{TestApp, TestResponse, cloud_config};

const PASSWORD: &str = "pw-hunter2-zq81";
const HEADER_VALUE: &str = "tok-bypass-77xq";
const TOKEN: &str = "feedfacecafebeef0011223344556677";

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

/// The access form with a password and one header.
fn full_form() -> String {
    encode(&[
        ("auth_user", "preview"),
        ("auth_pass", PASSWORD),
        ("h0_name", "x-vercel-protection-bypass"),
        ("h0_value", HEADER_VALUE),
        ("ignore_robots", "off"),
        ("ignore_robots", "on"),
        ("user_agent", "googlebot_smartphone"),
    ])
}

async fn site_at(app: &TestApp, account: &Account, start: &str) -> Site {
    codoseo_store::sites::create(
        app.pool(),
        account.id,
        "staging.test",
        start,
        Some("weekly"),
    )
    .await
    .expect("create site")
}

fn access_part(body: &str) -> &str {
    let start = body.find(r#"id="access""#).expect("the Access group");
    &body[start..]
}

fn assert_no_secret(label: &str, body: &str) {
    assert!(!body.contains(PASSWORD), "{label} holds the password");
    assert!(
        !body.contains(HEADER_VALUE),
        "{label} holds the header value"
    );
}

#[tokio::test]
async fn an_unverified_cloud_site_shows_the_steps_and_keeps_saved_settings_inactive() {
    let app = TestApp::with_config(cloud_config()).await;
    let (account, cookie) = app.login("ana@example.com").await;
    let site = app.site(&account, "staging.example.com").await;
    let path = format!("/s/{}/crawl-settings", site.id);

    let res = app.get(&path, Some(&cookie)).await;
    assert_eq!(res.status, StatusCode::OK);
    let part = access_part(&res.body);
    let token: Option<String> = sqlx::query_scalar("SELECT verify_token FROM sites WHERE id = $1")
        .bind(site.id)
        .fetch_one(app.pool())
        .await
        .unwrap();
    let token = token.expect("a code is made on first view");
    assert_eq!(token.len(), 32);
    for needle in [
        "Access: sites that aren't public yet",
        "Not set",
        "First, prove staging.example.com is yours",
        "https://staging.example.com/.well-known/codoseo-verify.txt",
        &format!("codoseo-verify={token}"),
        "Check now",
        "Password protection",
        "Example: username <code>preview</code>",
        "Extra request headers",
        "x-vercel-protection-bypass",
        "Our crawler always follows your robots.txt",
        "Crawl as",
        "CodoSEObot on a phone",
    ] {
        assert!(part.contains(needle), "missing {needle:?}");
    }
    assert!(!part.contains('\u{2014}'), "no em dash in the copy");

    let res = app
        .post_hx(&format!("{path}/access"), &full_form(), Some(&cookie))
        .await;
    assert_eq!(res.status, StatusCode::OK);
    assert!(
        res.header("hx-trigger")
            .unwrap()
            .contains("once you verify the site")
    );
    assert_no_secret("the save response", &res.body);
    let part = access_part(&res.body);
    assert!(part.contains("Saved, not active yet"));
    assert!(part.contains(r#"value="preview""#), "the username is shown");
    assert!(part.contains("Leave empty to keep the saved one"));
    // A retired choice sent by an old form is saved as the nearest CodoSEObot.
    assert!(part.contains(r#"value="codoseobot_mobile" selected"#));
    assert!(!part.contains("ignore_robots"), "no robots.txt switch");

    // Stored, sealed, and read back whole.
    let stored =
        codoseo_store::site_access::get(app.pool(), &app.state.access_key, account.id, site.id)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(stored.user_agent, UserAgentChoice::CodoseobotMobile);
    let SavedCredentials::Readable(c) = stored.credentials else {
        panic!("credentials saved");
    };
    assert_eq!(c.basic_auth.unwrap().password.expose(), PASSWORD);
    assert_eq!(c.headers[0].value.expose(), HEADER_VALUE);

    // The page again: no secret anywhere.
    let res = app.get(&path, Some(&cookie)).await;
    assert_no_secret("the settings page", &res.body);
}

#[tokio::test]
async fn saved_secrets_stay_out_of_every_page_export_and_api_answer() {
    let app = TestApp::with_config(cloud_config()).await;
    let (account, cookie) = app.login("ana@example.com").await;
    let site = app.site(&account, "staging.example.com").await;
    app.finished_crawl(
        &site,
        vec![support::page("staging.example.com", "/")],
        Vec::new(),
    )
    .await;
    let res = app
        .post(
            &format!("/s/{}/crawl-settings/access", site.id),
            &full_form(),
            Some(&cookie),
        )
        .await;
    assert_eq!(res.status, StatusCode::SEE_OTHER, "{}", res.body);

    let key = codoseo_web::agent::keys::generate();
    codoseo_store::api_keys::create(
        app.pool(),
        account.id,
        "test",
        &key.hash,
        &key.prefix,
        codoseo_store::api_keys::MAX_LIVE_KEYS,
    )
    .await
    .unwrap();
    let id = site.id;
    for path in [
        "/api/v1/sites".to_owned(),
        format!("/api/v1/sites/{id}"),
        format!("/api/v1/sites/{id}/changes"),
        format!("/api/v1/sites/{id}/ai-access"),
        format!("/api/v1/sites/{id}/policy"),
        "/api/v1/usage".to_owned(),
    ] {
        let req = Request::builder()
            .method(Method::GET)
            .uri(&path)
            .header(header::AUTHORIZATION, format!("Bearer {}", key.plaintext))
            .body(Body::empty())
            .unwrap();
        let res: TestResponse = app.send(req).await;
        assert_no_secret(&path, &res.body);
    }
    for path in [
        format!("/s/{id}/crawl-settings"),
        format!("/s/{id}/policy"),
        format!("/s/{id}/policy/export"),
        format!("/s/{id}/export.csv"),
        format!("/s/{id}/audit"),
        format!("/s/{id}/crawls"),
        "/sites".to_owned(),
    ] {
        let res = app.get(&path, Some(&cookie)).await;
        assert_no_secret(&path, &res.body);
    }
}

#[tokio::test]
async fn errors_show_beside_their_fields_and_nothing_is_saved() {
    let app = TestApp::with_config(cloud_config()).await;
    let (account, cookie) = app.login("ana@example.com").await;
    let site = app.site(&account, "staging.example.com").await;
    let form = encode(&[
        ("auth_user", "preview"),
        ("auth_pass", PASSWORD),
        ("h0_name", "Host"),
        ("h0_value", HEADER_VALUE),
        ("h1_name", ""),
        ("h1_value", "orphan-value"),
        ("ignore_robots", "on"),
    ]);
    let res = app
        .post_hx(
            &format!("/s/{}/crawl-settings/access", site.id),
            &form,
            Some(&cookie),
        )
        .await;
    assert_eq!(res.status, StatusCode::OK);
    assert!(res.body.contains("These settings can't be saved yet"));
    let part = access_part(&res.body);
    assert!(part.contains("Header 2: give it a name."), "{part}");
    assert!(part.contains("Host can&#39;t be set here."), "{part}");
    assert!(part.contains("enter them again before saving"));
    // What was typed is kept, except the secrets, which are never echoed.
    assert!(part.contains(r#"value="Host""#));
    assert_no_secret("the error page", &res.body);
    assert!(!res.body.contains("orphan-value"));
    let stored =
        codoseo_store::site_access::get(app.pool(), &app.state.access_key, account.id, site.id)
            .await
            .unwrap()
            .unwrap();
    assert!(stored.is_empty(), "nothing saved");
}

/// A staging site behind a password whose verification file holds `TOKEN`.
async fn staging_with_file() -> TestSite {
    SiteBuilder::new()
        .basic_auth("preview", PASSWORD)
        .page(
            "/.well-known/codoseo-verify.txt",
            Page::status(200, &format!("codoseo-verify={TOKEN}\n"))
                .header("content-type", "text/plain"),
        )
        .html("/", "Staging", &[])
        .start()
        .await
}

#[tokio::test]
async fn the_check_reads_the_file_behind_the_saved_password_and_activates_the_settings() {
    let app = TestApp::with_private_checks(cloud_config()).await;
    let (account, cookie) = app.login("ana@example.com").await;
    let fake = staging_with_file().await;
    let site = site_at(&app, &account, fake.url("/").as_str()).await;
    codoseo_store::site_access::ensure_token(app.pool(), account.id, site.id, TOKEN)
        .await
        .unwrap();
    let base = format!("/s/{}/crawl-settings", site.id);

    // Before the password is saved the file can't be read: the reason is shown.
    let res = app
        .post_hx(&format!("{base}/verify"), "", Some(&cookie))
        .await;
    assert_eq!(res.status, StatusCode::OK);
    assert!(res.header("hx-trigger").unwrap().contains("couldn"));
    assert!(
        access_part(&res.body)
            .contains("We could not find your code. If the site asks for a password")
    );

    app.post(&format!("{base}/access"), &full_form(), Some(&cookie))
        .await;
    // A second check right away is turned down.
    let res = app
        .post_hx(&format!("{base}/verify"), "", Some(&cookie))
        .await;
    assert!(res.header("hx-trigger").unwrap().contains("a moment ago"));
    sqlx::query("UPDATE sites SET verify_checked_at = now() - interval '1 minute' WHERE id = $1")
        .bind(site.id)
        .execute(app.pool())
        .await
        .unwrap();

    let res = app
        .post_hx(&format!("{base}/verify"), "", Some(&cookie))
        .await;
    assert!(
        res.header("hx-trigger").unwrap().contains("Site verified"),
        "{:?}",
        res.header("hx-trigger")
    );
    let part = access_part(&res.body);
    assert!(part.contains("You proved you control"));
    assert!(part.contains(">Active<"));
    assert_no_secret("the verified page", &res.body);
    let verified: bool =
        sqlx::query_scalar("SELECT verified_at IS NOT NULL FROM sites WHERE id = $1")
            .bind(site.id)
            .fetch_one(app.pool())
            .await
            .unwrap();
    assert!(verified);
    // The file was read with the password, and only the site was asked.
    assert!(fake.logged().iter().any(
        |r| r.path == "/.well-known/codoseo-verify.txt" && r.header("authorization").is_some()
    ));
    // An unverified site never gets the saved headers with a check.
    assert!(
        fake.logged()
            .iter()
            .all(|r| r.header("x-vercel-protection-bypass").is_none()),
        "{:?}",
        fake.logged()
    );
}

#[tokio::test]
async fn the_cloud_check_never_reaches_a_private_address() {
    let app = TestApp::with_config(cloud_config()).await;
    let (account, cookie) = app.login("ana@example.com").await;
    let fake = staging_with_file().await;
    let site = site_at(&app, &account, fake.url("/").as_str()).await;
    codoseo_store::site_access::ensure_token(app.pool(), account.id, site.id, TOKEN)
        .await
        .unwrap();
    app.post(
        &format!("/s/{}/crawl-settings/access", site.id),
        &full_form(),
        Some(&cookie),
    )
    .await;
    let res = app
        .post_hx(
            &format!("/s/{}/crawl-settings/verify", site.id),
            "",
            Some(&cookie),
        )
        .await;
    assert!(res.header("hx-trigger").unwrap().contains("couldn"));
    assert!(access_part(&res.body).contains("private or internal"));
    assert_eq!(fake.hits(), 0);
}

#[tokio::test]
async fn self_hosted_settings_apply_at_once_with_nothing_to_verify() {
    let app = TestApp::new().await;
    let (account, cookie) = app.login("ana@example.com").await;
    let site = app.site(&account, "staging.example.com").await;
    let path = format!("/s/{}/crawl-settings", site.id);
    let res = app
        .post_hx(&format!("{path}/access"), &full_form(), Some(&cookie))
        .await;
    assert!(
        res.header("hx-trigger")
            .unwrap()
            .contains("apply from the next crawl")
    );
    let part = access_part(&res.body);
    assert!(part.contains("There is nothing to verify"));
    assert!(part.contains(">Active<"));
    assert!(!part.contains("Check now"));
    assert_no_secret("the self-hosted page", &res.body);
}

#[tokio::test]
async fn removing_and_keeping_saved_values() {
    let app = TestApp::new().await;
    let (account, cookie) = app.login("ana@example.com").await;
    let site = app.site(&account, "staging.example.com").await;
    let path = format!("/s/{}/crawl-settings/access", site.id);
    app.post(&path, &full_form(), Some(&cookie)).await;
    // Empty secret fields keep what is saved; the header's remove box drops it.
    let keep = encode(&[
        ("auth_user", "preview"),
        ("auth_pass", ""),
        ("h0_name", "x-vercel-protection-bypass"),
        ("h0_value", ""),
        ("h0_remove", "on"),
    ]);
    app.post(&path, &keep, Some(&cookie)).await;
    let stored =
        codoseo_store::site_access::get(app.pool(), &app.state.access_key, account.id, site.id)
            .await
            .unwrap()
            .unwrap();
    let c: Credentials = stored.credentials.usable();
    assert_eq!(c.basic_auth.unwrap().password.expose(), PASSWORD);
    assert!(c.headers.is_empty());
}

#[tokio::test]
async fn another_account_gets_a_404_everywhere() {
    let app = TestApp::with_config(cloud_config()).await;
    let (ana, ana_cookie) = app.login("ana@example.com").await;
    let (_, bob_cookie) = app.login("bob@example.com").await;
    let site = app.site(&ana, "staging.example.com").await;
    app.post(
        &format!("/s/{}/crawl-settings/access", site.id),
        &full_form(),
        Some(&ana_cookie),
    )
    .await;
    let base = format!("/s/{}/crawl-settings", site.id);
    assert_eq!(
        app.get(&base, Some(&bob_cookie)).await.status,
        StatusCode::NOT_FOUND
    );
    let wipe = encode(&[("auth_user", ""), ("ignore_robots", "off")]);
    assert_eq!(
        app.post(&format!("{base}/access"), &wipe, Some(&bob_cookie))
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        app.post(&format!("{base}/verify"), "", Some(&bob_cookie))
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    let stored =
        codoseo_store::site_access::get(app.pool(), &app.state.access_key, ana.id, site.id)
            .await
            .unwrap()
            .unwrap();
    assert!(!stored.credentials.usable().is_empty(), "unchanged");
}

#[tokio::test]
async fn checks_at_once_make_one_fetch_and_an_account_has_an_hourly_cap() {
    let app = TestApp::with_private_checks(cloud_config()).await;
    let (account, cookie) = app.login("ana@example.com").await;
    let fake = SiteBuilder::new()
        .page(
            "/.well-known/codoseo-verify.txt",
            Page::status(200, TOKEN).header("content-type", "text/plain"),
        )
        .start()
        .await;
    let site = site_at(&app, &account, fake.url("/").as_str()).await;
    codoseo_store::site_access::ensure_token(app.pool(), account.id, site.id, TOKEN)
        .await
        .unwrap();
    let path = format!("/s/{}/crawl-settings/verify", site.id);
    let tries = (0..6).map(|_| app.post_hx(&path, "", Some(&cookie)));
    let results = futures_util::future::join_all(tries).await;
    let verified = results
        .iter()
        .filter(|r| {
            r.header("hx-trigger")
                .is_some_and(|t| t.contains("Site verified"))
        })
        .count();
    assert_eq!(verified, 1);
    assert_eq!(
        fake.path_hits("/.well-known/codoseo-verify.txt"),
        1,
        "one fetch"
    );
    // The second call right after is turned down too.
    let res = app.post_hx(&path, "", Some(&cookie)).await;
    assert!(res.header("hx-trigger").unwrap().contains("a moment ago"));

    // Another site of the same account, after 20 checks in the last hour: refused, no fetch.
    let other = SiteBuilder::new().start().await;
    let second = codoseo_store::sites::create(
        app.pool(),
        account.id,
        "second.test",
        other.url("/").as_str(),
        None,
    )
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO site_verify_checks (account_id, site_id) \
         SELECT $1, $2 FROM generate_series(1, 19)",
    )
    .bind(account.id)
    .bind(site.id)
    .execute(app.pool())
    .await
    .unwrap();
    let res = app
        .post_hx(
            &format!("/s/{}/crawl-settings/verify", second.id),
            "",
            Some(&cookie),
        )
        .await;
    assert!(
        res.header("hx-trigger")
            .unwrap()
            .contains("a lot of checks"),
        "{:?}",
        res.header("hx-trigger")
    );
    assert_eq!(other.hits(), 0);
}

/// Lets the next "Check now" through the 10-second gap.
async fn age_last_check(app: &TestApp, site: &Site) {
    sqlx::query("UPDATE sites SET verify_checked_at = now() - interval '1 minute' WHERE id = $1")
        .bind(site.id)
        .execute(app.pool())
        .await
        .unwrap();
}

#[tokio::test]
async fn once_the_proof_is_gone_the_headers_are_withheld_again() {
    let app = TestApp::with_private_checks(cloud_config()).await;
    let (account, cookie) = app.login("ana@example.com").await;
    // The file is there once, then gone.
    let fake = SiteBuilder::new()
        .basic_auth("preview", PASSWORD)
        .page(
            "/.well-known/codoseo-verify.txt",
            Page::sequence(vec![
                Page::status(200, TOKEN).header("content-type", "text/plain"),
                Page::status(404, "gone"),
            ]),
        )
        .html("/", "Staging", &[])
        .start()
        .await;
    let site = site_at(&app, &account, fake.url("/").as_str()).await;
    codoseo_store::site_access::ensure_token(app.pool(), account.id, site.id, TOKEN)
        .await
        .unwrap();
    let base = format!("/s/{}/crawl-settings", site.id);
    app.post(&format!("{base}/access"), &full_form(), Some(&cookie))
        .await;
    let header =
        |r: &codoseo_testkit::LoggedRequest| r.header("x-vercel-protection-bypass").is_some();

    // Proved, without the headers.
    let res = app
        .post_hx(&format!("{base}/verify"), "", Some(&cookie))
        .await;
    assert!(res.header("hx-trigger").unwrap().contains("Site verified"));
    assert!(!fake.logged().iter().any(header));
    // Verified now, so the next check carries them; it finds the proof gone and drops the site.
    age_last_check(&app, &site).await;
    app.post_hx(&format!("{base}/verify"), "", Some(&cookie))
        .await;
    assert!(fake.logged().iter().any(header));
    let verified: bool =
        sqlx::query_scalar("SELECT verified_at IS NOT NULL FROM sites WHERE id = $1")
            .bind(site.id)
            .fetch_one(app.pool())
            .await
            .unwrap();
    assert!(!verified);
    // Unverified again: no headers, although the site was seen once.
    let before = fake.logged().len();
    age_last_check(&app, &site).await;
    app.post_hx(&format!("{base}/verify"), "", Some(&cookie))
        .await;
    let after = fake.logged();
    assert!(after.len() > before);
    assert!(
        !after[before..].iter().any(header),
        "{:?}",
        &after[before..]
    );
}

#[tokio::test]
async fn an_unproven_site_never_learns_whether_a_password_was_right() {
    let app = TestApp::with_private_checks(cloud_config()).await;
    let (account, cookie) = app.login("ana@example.com").await;
    let fake = SiteBuilder::new()
        .basic_auth("preview", "the-real-one")
        .start()
        .await;
    let site = site_at(&app, &account, fake.url("/").as_str()).await;
    codoseo_store::site_access::ensure_token(app.pool(), account.id, site.id, TOKEN)
        .await
        .unwrap();
    let base = format!("/s/{}/crawl-settings", site.id);
    let error = || async {
        sqlx::query_scalar::<_, Option<String>>("SELECT verify_error FROM sites WHERE id = $1")
            .bind(site.id)
            .fetch_one(app.pool())
            .await
            .unwrap()
            .unwrap_or_default()
    };
    // A wrong password (every request 401) and a right one (the file simply missing) read the
    // same on the screen and in the stored note.
    app.post(&format!("{base}/access"), &full_form(), Some(&cookie))
        .await;
    let wrong = app
        .post_hx(&format!("{base}/verify"), "", Some(&cookie))
        .await;
    let wrong_note = error().await;
    let form = encode(&[("auth_user", "preview"), ("auth_pass", "the-real-one")]);
    app.post(&format!("{base}/access"), &form, Some(&cookie))
        .await;
    age_last_check(&app, &site).await;
    let right = app
        .post_hx(&format!("{base}/verify"), "", Some(&cookie))
        .await;
    let right_note = error().await;
    assert_eq!(wrong_note, right_note);
    assert!(
        wrong_note.starts_with("We could not find your code."),
        "{wrong_note}"
    );
    assert_eq!(wrong.header("hx-trigger"), right.header("hx-trigger"));
    assert!(!access_part(&wrong.body).contains("rejected"));

    // A site that has proved itself hears it plainly.
    sqlx::query("UPDATE sites SET verified_at = now(), verify_method = 'file' WHERE id = $1")
        .bind(site.id)
        .execute(app.pool())
        .await
        .unwrap();
    app.post(&format!("{base}/access"), &full_form(), Some(&cookie))
        .await;
    age_last_check(&app, &site).await;
    let res = app
        .post_hx(&format!("{base}/verify"), "", Some(&cookie))
        .await;
    assert!(
        res.header("hx-trigger")
            .unwrap()
            .contains("rejected the saved username or password"),
        "{:?}",
        res.header("hx-trigger")
    );
    assert!(error().await.contains("rejected the username or password"));
}
