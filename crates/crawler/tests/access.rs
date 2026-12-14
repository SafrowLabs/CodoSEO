//! A site's access settings against local fake sites: basic auth and custom headers reach the
//! site's own host and nothing else (not another host on a redirect, not a link or image check on
//! another site, not a sitemap elsewhere, not the same server under another name), the user agent
//! choice likewise; wrong credentials stop the crawl with a plain message; robots.txt ignored for
//! crawling still reports what it would block; and the ownership check reads the file or the tag
//! only on the site's own host.

use std::time::Duration;

use codoseo_core::Url;
use codoseo_core::access::{Access, BasicAuth, Credentials, CustomHeader, Secret};
use codoseo_core::crawl::{AddressPolicy, CrawlConfig, CrawlLimits, Politeness, USER_AGENT};
use codoseo_core::url::url_hash;
use codoseo_crawler::crawl::crawl;
use codoseo_crawler::preflight::{AUTH_REJECTED_MSG, LOGIN_MSG};
use codoseo_crawler::verify::{Proof, VerifyOutcome, verify};
use codoseo_crawler::{CrawlOutput, StopReason};
use codoseo_testkit::{LoggedRequest, Page, SiteBuilder, TestSite, html_page};

const USER: &str = "preview";
const PASS: &str = "s3cret-launch";
const BYPASS: &str = "x-bypass-token";
const BYPASS_VALUE: &str = "bypass-hunter2";
const TOKEN: &str = "0123456789abcdef0123456789abcdef";

fn cfg(start: Url, access: Access) -> CrawlConfig {
    CrawlConfig {
        start_url: start,
        limits: CrawlLimits {
            request_timeout: Duration::from_secs(2),
            max_duration: Duration::from_secs(30),
            ..CrawlLimits::default()
        },
        politeness: Politeness {
            requests_per_sec: 1000.0,
            ..Politeness::default()
        },
        address_policy: AddressPolicy::AllowPrivate,
        user_agent: USER_AGENT.to_owned(),
        site_signals: true,
        extra_seeds: Vec::new(),
        settings: Default::default(),
        access,
    }
}

fn creds(user: &str, pass: &str) -> Credentials {
    Credentials {
        basic_auth: Some(BasicAuth {
            username: user.to_owned(),
            password: Secret::new(pass),
        }),
        headers: vec![CustomHeader {
            name: "X-Bypass-Token".to_owned(),
            value: Secret::new(BYPASS_VALUE),
        }],
    }
}

fn with_creds(user: &str, pass: &str) -> Access {
    Access {
        credentials: creds(user, pass),
        ..Access::default()
    }
}

fn expected_auth() -> String {
    use base64::Engine as _;
    format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode(format!("{USER}:{PASS}"))
    )
}

/// `host:port` of a site's own address.
fn host_of(site: &TestSite) -> String {
    let u = site.url("/");
    format!("{}:{}", u.host_str().unwrap(), u.port().unwrap())
}

fn carries_access(r: &LoggedRequest) -> bool {
    r.header("authorization").is_some() || r.header(BYPASS).is_some()
}

/// Another site: answers everything, lists one page in its sitemap.
async fn elsewhere() -> TestSite {
    SiteBuilder::new()
        .every_path(Page::html(&html_page("Elsewhere", &[])))
        .sitemap(&["/listed"])
        .start()
        .await
}

#[tokio::test]
async fn credentials_and_headers_reach_the_site_host_and_nothing_else() {
    let other = elsewhere().await;
    let other_base = other.url("/").as_str().trim_end_matches('/').to_owned();
    // The home page links to another site and to a page that redirects there, and loads an image
    // from it; robots.txt lists a sitemap there too.
    let home = format!(
        "<!doctype html><html><head><title>Home</title></head><body>\
         <a href=\"/a\">a</a><a href=\"/b\">b</a>\
         <a href=\"{other_base}/ext\">ext</a>\
         <img src=\"{other_base}/img.png\" alt=\"x\"></body></html>"
    );
    let robots = format!("User-agent: *\nAllow: /\nSitemap: {other_base}/sitemap.xml\n");
    let site = SiteBuilder::new()
        .basic_auth(USER, PASS)
        .robots(200, &robots)
        .page("/", Page::html(&home))
        .page("/a", Page::redirect(301, &format!("{other_base}/landing")))
        .html("/b", "B", &[])
        .start()
        .await;
    let out = crawl(cfg(site.url("/"), with_creds(USER, PASS)), |_| {})
        .await
        .unwrap();
    assert_eq!(out.stop, StopReason::Completed, "{:?}", out.stop);
    assert!(
        out.pages
            .iter()
            .any(|p| p.url.path() == "/b" && p.status == 200),
        "{:?}",
        out.pages
            .iter()
            .map(|p| (&p.url, p.status))
            .collect::<Vec<_>>()
    );

    let own = host_of(&site);
    let mine = site.logged();
    assert!(mine.len() >= 4, "{mine:?}");
    for r in &mine {
        assert_eq!(r.host.as_deref(), Some(own.as_str()));
        assert_eq!(
            r.header("authorization"),
            Some(expected_auth().as_str()),
            "{r:?}"
        );
        assert_eq!(r.header(BYPASS), Some(BYPASS_VALUE), "{r:?}");
    }
    let theirs = other.logged();
    let paths: Vec<&str> = theirs.iter().map(|r| r.path.as_str()).collect();
    for wanted in ["/landing", "/ext", "/img.png", "/sitemap.xml"] {
        assert!(paths.contains(&wanted), "{wanted} not requested: {paths:?}");
    }
    assert!(
        theirs.iter().all(|r| !carries_access(r)),
        "another site got the credentials: {theirs:?}"
    );
}

#[tokio::test]
async fn another_host_name_of_the_same_server_gets_nothing() {
    // The same server reached as localhost is another host: its robots.txt is read first, without
    // the credentials, and the protection answers it 401, so the link itself is never requested.
    let site = SiteBuilder::new()
        .basic_auth(USER, PASS)
        .robots(200, "User-agent: *\nAllow: /\n")
        .every_path(Page::html(&html_page("Page", &[])))
        .start()
        .await;
    let other_name = site.server.localhost_url("/via-localhost");
    let site2 = SiteBuilder::new()
        .basic_auth(USER, PASS)
        .robots(200, "User-agent: *\nAllow: /\n")
        .html("/", "Home", &[other_name.as_str(), "/b"])
        .html("/b", "B", &[])
        .start()
        .await;
    let out = crawl(cfg(site2.url("/"), with_creds(USER, PASS)), |_| {})
        .await
        .unwrap();
    assert_eq!(out.stop, StopReason::Completed);
    let logged = site.logged();
    assert!(
        logged.iter().all(|r| r.path != "/via-localhost"),
        "a host that refused robots.txt got nothing more: {logged:?}"
    );
    let robots: Vec<&LoggedRequest> = logged.iter().filter(|r| r.path == "/robots.txt").collect();
    assert_eq!(robots.len(), 1, "{logged:?}");
    assert!(!carries_access(robots[0]), "{:?}", robots[0]);
    assert!(
        site2
            .logged()
            .iter()
            .all(|r| r.header("authorization") == Some(expected_auth().as_str()))
    );
}

#[tokio::test]
async fn the_user_agent_choice_reaches_the_site_only() {
    let other = elsewhere().await;
    let site = SiteBuilder::new()
        .html("/", "Home", &[other.url("/ext").as_str(), "/b"])
        .html("/b", "B", &[])
        .start()
        .await;
    let preset = "Mozilla/5.0 (compatible; Googlebot/2.1; +http://www.google.com/bot.html) CodoSEObot/1.0 (+https://codoseo.com/bot)";
    let access = Access {
        user_agent: Some(preset.to_owned()),
        ..Access::default()
    };
    let out = crawl(cfg(site.url("/"), access), |_| {}).await.unwrap();
    assert_eq!(out.stop, StopReason::Completed);
    let mine = site.requests();
    assert!(!mine.is_empty());
    assert!(
        mine.iter().all(|r| r.user_agent.as_deref() == Some(preset)),
        "{mine:?}"
    );
    let theirs = other.requests();
    assert!(!theirs.is_empty());
    assert!(
        theirs
            .iter()
            .all(|r| r.user_agent.as_deref() == Some(USER_AGENT)),
        "another site saw the preset: {theirs:?}"
    );
}

#[tokio::test]
async fn the_right_password_passes_the_login_wall_and_a_wrong_one_says_so() {
    let site = || {
        SiteBuilder::new()
            .basic_auth(USER, PASS)
            .html("/", "Home", &["/a"])
            .html("/a", "A", &[])
            .start()
    };

    let s = site().await;
    let out = crawl(cfg(s.url("/"), with_creds(USER, PASS)), |_| {})
        .await
        .unwrap();
    assert_eq!(out.stop, StopReason::Completed);
    assert_eq!(out.pages.len(), 2);
    assert!(out.pages.iter().all(|p| p.status == 200));

    let s = site().await;
    let out = crawl(cfg(s.url("/"), with_creds(USER, "wrong")), |_| {})
        .await
        .unwrap();
    assert_eq!(out.stop, StopReason::Blocked(AUTH_REJECTED_MSG.to_owned()));
    assert!(s.hits() <= 3, "stopped early: {} requests", s.hits());
    let message = format!("{:?}", out.stop);
    assert!(!message.contains("wrong") && !message.contains(PASS));

    // Without any credentials it is a login wall, as before.
    let s = site().await;
    let out = crawl(cfg(s.url("/"), Access::default()), |_| {})
        .await
        .unwrap();
    assert_eq!(out.stop, StopReason::Blocked(LOGIN_MSG.to_owned()));
}

#[tokio::test]
async fn a_protection_header_alone_opens_the_site() {
    let site = SiteBuilder::new()
        .require_header(BYPASS, BYPASS_VALUE)
        .html("/", "Home", &["/a"])
        .html("/a", "A", &[])
        .start()
        .await;
    let access = Access {
        credentials: Credentials {
            basic_auth: None,
            headers: vec![CustomHeader {
                name: "X-Bypass-Token".into(),
                value: Secret::new(BYPASS_VALUE),
            }],
        },
        ..Access::default()
    };
    let out = crawl(cfg(site.url("/"), access), |_| {}).await.unwrap();
    assert_eq!(out.stop, StopReason::Completed);
    assert_eq!(out.pages.len(), 2);
}

fn page_paths(out: &CrawlOutput) -> Vec<String> {
    let mut v: Vec<String> = out.pages.iter().map(|p| p.url.path().to_owned()).collect();
    v.sort();
    v
}

#[tokio::test]
async fn robots_ignored_crawls_what_it_blocks_and_keeps_saying_so() {
    let site = || {
        SiteBuilder::new()
            .robots(200, "User-agent: *\nDisallow: /\n")
            .html("/", "Home", &["/a"])
            .html("/a", "A", &[])
            .start()
    };

    // Obeyed: nothing but robots.txt is requested.
    let s = site().await;
    let out = crawl(cfg(s.url("/"), Access::default()), |_| {})
        .await
        .unwrap();
    assert_eq!(out.stop, StopReason::RobotsBlocked);
    assert!(out.robots_ignored.is_none());
    assert_eq!(s.path_hits("/"), 0);

    // Ignored: every page is crawled, robots.txt is still read and kept, and what it blocks is
    // listed.
    let s = site().await;
    let access = Access {
        ignore_robots: true,
        ..Access::default()
    };
    let out = crawl(cfg(s.url("/"), access), |_| {}).await.unwrap();
    assert_eq!(out.stop, StopReason::Completed);
    assert_eq!(page_paths(&out), ["/", "/a"]);
    assert_eq!(s.path_hits("/robots.txt"), 1);
    assert!(out.robots.as_ref().unwrap().body.contains("Disallow: /"));
    let ignored = out.robots_ignored.as_ref().expect("the findings are kept");
    assert!(ignored.blocks_site);
    let mut want: Vec<u64> = out.pages.iter().map(|p| p.url_hash).collect();
    let mut got = ignored.pages.clone();
    want.sort_unstable();
    got.sort_unstable();
    assert_eq!(got, want);
}

#[tokio::test]
async fn robots_ignored_lists_only_the_pages_it_disallows() {
    let s = SiteBuilder::new()
        .robots(200, "User-agent: *\nDisallow: /private\n")
        .html("/", "Home", &["/private", "/open"])
        .html("/private", "Private", &[])
        .html("/open", "Open", &[])
        .start()
        .await;
    let access = Access {
        ignore_robots: true,
        ..Access::default()
    };
    let out = crawl(cfg(s.url("/"), access), |_| {}).await.unwrap();
    assert_eq!(page_paths(&out), ["/", "/open", "/private"]);
    let ignored = out.robots_ignored.unwrap();
    assert!(!ignored.blocks_site);
    assert_eq!(ignored.pages, [url_hash(&s.url("/private"))]);
}

async fn verify_site(builder: SiteBuilder) -> TestSite {
    builder.basic_auth(USER, PASS).start().await
}

#[tokio::test]
async fn the_file_proves_it_even_behind_a_password() {
    let site = verify_site(
        SiteBuilder::new().page(
            "/.well-known/codoseo-verify.txt",
            Page::status(200, &format!("codoseo-verify={TOKEN}\n"))
                .header("content-type", "text/plain"),
        ),
    )
    .await;
    let start = site.url("/");
    let ok = verify(
        &start,
        TOKEN,
        &with_creds(USER, PASS),
        AddressPolicy::AllowPrivate,
        None,
        false,
    )
    .await;
    assert_eq!(ok, VerifyOutcome::Verified(Proof::File));
    assert!(
        site.logged()
            .iter()
            .all(|r| r.header("authorization") == Some(expected_auth().as_str()))
    );

    let wrong = verify(
        &start,
        TOKEN,
        &with_creds(USER, "nope"),
        AddressPolicy::AllowPrivate,
        None,
        false,
    )
    .await;
    assert_eq!(wrong, VerifyOutcome::AuthRejected);

    match verify(
        &start,
        TOKEN,
        &Access::default(),
        AddressPolicy::AllowPrivate,
        None,
        false,
    )
    .await
    {
        VerifyOutcome::Missing(why) => assert!(why.contains("asked for a password"), "{why}"),
        other => panic!("{other:?}"),
    }
    match verify(
        &start,
        "another-code-entirely-000000000000",
        &with_creds(USER, PASS),
        AddressPolicy::AllowPrivate,
        None,
        false,
    )
    .await
    {
        VerifyOutcome::Missing(why) => assert!(why.contains("doesn't hold the code"), "{why}"),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn the_tag_on_the_start_page_proves_it() {
    let head = format!(
        "<!doctype html><html><head><meta name=\"codoseo-verify\" content=\"{TOKEN}\"></head><body>Hi</body></html>"
    );
    let site = SiteBuilder::new()
        .page("/", Page::html(&head))
        .start()
        .await;
    let out = verify(
        &site.url("/"),
        TOKEN,
        &Access::default(),
        AddressPolicy::AllowPrivate,
        None,
        false,
    )
    .await;
    assert_eq!(out, VerifyOutcome::Verified(Proof::Meta));
    // The method that worked before goes first.
    let out = verify(
        &site.url("/"),
        TOKEN,
        &Access::default(),
        AddressPolicy::AllowPrivate,
        Some(Proof::Meta),
        false,
    )
    .await;
    assert_eq!(out, VerifyOutcome::Verified(Proof::Meta));
}

#[tokio::test]
async fn a_proof_on_another_site_does_not_count_and_gets_no_credentials() {
    let other = SiteBuilder::new()
        .page(
            "/.well-known/codoseo-verify.txt",
            Page::status(200, TOKEN).header("content-type", "text/plain"),
        )
        .every_path(Page::html(&format!(
            "<html><head><meta name=\"codoseo-verify\" content=\"{TOKEN}\"></head></html>"
        )))
        .start()
        .await;
    let site = SiteBuilder::new()
        .basic_auth(USER, PASS)
        .page(
            "/.well-known/codoseo-verify.txt",
            Page::redirect(302, other.url("/.well-known/codoseo-verify.txt").as_str()),
        )
        .page("/", Page::redirect(302, other.url("/").as_str()))
        .start()
        .await;
    let out = verify(
        &site.url("/"),
        TOKEN,
        &with_creds(USER, PASS),
        AddressPolicy::AllowPrivate,
        None,
        false,
    )
    .await;
    match out {
        VerifyOutcome::Missing(why) => assert!(why.contains("another site"), "{why}"),
        other => panic!("{other:?}"),
    }
    assert!(other.logged().is_empty(), "the other site was never asked");
}

#[tokio::test]
async fn the_cloud_check_keeps_to_public_addresses() {
    let site = SiteBuilder::new()
        .page(
            "/.well-known/codoseo-verify.txt",
            Page::status(200, TOKEN).header("content-type", "text/plain"),
        )
        .start()
        .await;
    let out = verify(
        &site.url("/"),
        TOKEN,
        &with_creds(USER, PASS),
        AddressPolicy::Public,
        None,
        false,
    )
    .await;
    assert!(matches!(out, VerifyOutcome::Unreachable(_)), "{out:?}");
    assert_eq!(site.hits(), 0);
}

async fn check(
    site: &TestSite,
    start: &str,
    access: &Access,
    proven_before: bool,
) -> VerifyOutcome {
    verify(
        &site.url(start),
        TOKEN,
        access,
        AddressPolicy::AllowPrivate,
        None,
        proven_before,
    )
    .await
}

fn head_tag() -> String {
    format!(
        "<!doctype html><html><head><title>x</title><meta name=\"codoseo-verify\" content=\"{TOKEN}\"></head><body>x</body></html>"
    )
}

#[tokio::test]
async fn the_tag_counts_only_on_the_home_page_in_its_head_served_as_html() {
    // A start address on a host that serves visitors' content: the tag at that path proves
    // nothing about the host.
    let paste = SiteBuilder::new()
        .page("/paste/1", Page::html(&head_tag()))
        .html("/", "Home", &[])
        .start()
        .await;
    for start in ["/paste/1", "/paste/1?raw=1"] {
        let out = check(&paste, start, &Access::default(), false).await;
        assert!(matches!(out, VerifyOutcome::Missing(_)), "{start}: {out:?}");
    }
    assert_eq!(paste.path_hits("/paste/1"), 0, "only the root was read");

    // The home page itself, but not as HTML.
    let raw = SiteBuilder::new()
        .page(
            "/",
            Page::status(200, &head_tag()).header("content-type", "text/plain"),
        )
        .start()
        .await;
    match check(&raw, "/", &Access::default(), false).await {
        VerifyOutcome::Missing(why) => assert!(why.contains("not served as an HTML page"), "{why}"),
        other => panic!("{other:?}"),
    }

    // In the body, where visitors' content goes.
    let in_body = SiteBuilder::new()
        .page(
            "/",
            Page::html(&format!(
                "<html><head><title>x</title></head><body><meta name=\"codoseo-verify\" content=\"{TOKEN}\"></body></html>"
            )),
        )
        .start()
        .await;
    assert!(matches!(
        check(&in_body, "/", &Access::default(), false).await,
        VerifyOutcome::Missing(_)
    ));

    // The home page's head: accepted, whatever path the start address has.
    let home = SiteBuilder::new()
        .page("/", Page::html(&head_tag()))
        .html("/shop", "Shop", &[])
        .start()
        .await;
    assert_eq!(
        check(&home, "/shop?x=1", &Access::default(), false).await,
        VerifyOutcome::Verified(Proof::Meta)
    );
}

#[tokio::test]
async fn the_file_is_read_at_the_root_and_must_not_move_elsewhere_on_the_host() {
    let site = SiteBuilder::new()
        .page(
            "/.well-known/codoseo-verify.txt",
            Page::status(200, TOKEN).header("content-type", "text/plain"),
        )
        .page(
            "/users/me/.well-known/codoseo-verify.txt",
            Page::status(200, "nothing").header("content-type", "text/plain"),
        )
        .start()
        .await;
    assert_eq!(
        check(&site, "/users/me/", &Access::default(), false).await,
        VerifyOutcome::Verified(Proof::File)
    );
    assert_eq!(
        site.path_hits("/users/me/.well-known/codoseo-verify.txt"),
        0
    );

    // A redirect from the file to a page a user controls on the same host doesn't count.
    let moved = SiteBuilder::new()
        .page(
            "/.well-known/codoseo-verify.txt",
            Page::redirect(302, "/uploads/u1.txt"),
        )
        .page(
            "/uploads/u1.txt",
            Page::status(200, TOKEN).header("content-type", "text/plain"),
        )
        .html("/", "Home", &[])
        .start()
        .await;
    match check(&moved, "/", &Access::default(), false).await {
        VerifyOutcome::Missing(why) => assert!(why.contains("must be served at"), "{why}"),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn an_unproven_site_gets_the_password_but_never_the_headers() {
    let site = SiteBuilder::new()
        .basic_auth(USER, PASS)
        .page(
            "/.well-known/codoseo-verify.txt",
            Page::status(200, TOKEN).header("content-type", "text/plain"),
        )
        .start()
        .await;
    let out = check(&site, "/", &with_creds(USER, PASS), false).await;
    assert_eq!(out, VerifyOutcome::Verified(Proof::File));
    let seen = site.logged();
    assert!(!seen.is_empty());
    assert!(seen.iter().all(|r| r.header("authorization").is_some()));
    assert!(
        seen.iter().all(|r| r.header(BYPASS).is_none()),
        "headers went to an unproven host: {seen:?}"
    );
    // A site that proved itself before gets them.
    check(&site, "/", &with_creds(USER, PASS), true).await;
    assert!(
        site.logged()
            .iter()
            .any(|r| r.header(BYPASS) == Some(BYPASS_VALUE))
    );
}

#[tokio::test]
async fn a_missing_proof_wins_over_a_refused_password_elsewhere() {
    // The file is plainly gone (404); the home page answers 401 although basic auth was sent.
    let site = SiteBuilder::new()
        .page("/", Page::status(401, "<title>no</title>"))
        .start()
        .await;
    let out = check(&site, "/", &with_creds(USER, PASS), false).await;
    assert!(matches!(out, VerifyOutcome::Missing(_)), "{out:?}");
    // Both places refusing the password is still that.
    let walled = SiteBuilder::new().basic_auth(USER, PASS).start().await;
    assert_eq!(
        check(&walled, "/", &with_creds(USER, "wrong"), false).await,
        VerifyOutcome::AuthRejected
    );
}

#[tokio::test]
async fn robots_ignored_never_follows_the_start_page_to_another_host() {
    // The owner's verified host redirects its home page to someone else's site, whose
    // robots.txt keeps every robot out.
    let victim = SiteBuilder::new()
        .robots(200, "User-agent: *\nDisallow: /\n")
        .html("/", "Victim", &["/secret"])
        .html("/secret", "Secret", &[])
        .start()
        .await;
    let start = SiteBuilder::new()
        .page("/", Page::redirect(301, victim.url("/").as_str()))
        .start()
        .await;
    let access = Access {
        ignore_robots: true,
        ..with_creds(USER, PASS)
    };
    let out = crawl(cfg(start.url("/"), access), |_| {}).await.unwrap();
    assert_eq!(out.stop, StopReason::RobotsBlocked);
    assert!(out.robots_ignored.is_none());
    assert_eq!(victim.path_hits("/secret"), 0);
    assert!(victim.logged().iter().all(|r| !carries_access(r)));
}
