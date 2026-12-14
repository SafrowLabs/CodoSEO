//! List mode against local fake sites: only the listed URLs and their redirect targets are
//! requested (no link on any page is followed), robots.txt and the access settings are obeyed as
//! for a crawl, the address guard stops private addresses, loops and long chains are reported,
//! and the time cap leaves the rest unchecked.

use std::time::Duration;

use codoseo_core::Url;
use codoseo_core::access::{Access, BasicAuth, Credentials, Secret};
use codoseo_core::crawl::{AddressPolicy, CrawlConfig, CrawlLimits, Politeness, USER_AGENT};
use codoseo_core::list_check::Ending;
use codoseo_crawler::list::{ListFetch, ListHooks, ListRun, RobotsMode, check_list};
use codoseo_testkit::{Page, SiteBuilder, TestSite, html_page};

fn cfg(start: Url) -> CrawlConfig {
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
        site_signals: false,
        extra_seeds: Vec::new(),
        settings: Default::default(),
        access: Access::default(),
    }
}

async fn run(cfg: &CrawlConfig, site: &TestSite, paths: &[&str]) -> ListRun {
    let urls: Vec<Url> = paths.iter().map(|p| site.url(p)).collect();
    check_list(cfg, &urls, RobotsMode::AsTheSite, hooks())
        .await
        .expect("the check runs")
}

/// The judge names the page's title, so a test can see it ran on the final page.
fn title_judge(p: &codoseo_core::page::PageRecord) -> Vec<String> {
    vec![format!("title:{}", p.fields.title.as_deref().unwrap_or(""))]
}

fn hooks() -> ListHooks<'static> {
    ListHooks {
        judge: &title_judge,
        on_progress: &|_, _| {},
        cancel: None,
        budget: None,
    }
}

fn paths(site: &TestSite) -> Vec<String> {
    site.requests().into_iter().map(|r| r.path).collect()
}

fn hop_paths(f: &ListFetch) -> Vec<(u16, String)> {
    f.hops
        .iter()
        .map(|h| (h.status, h.url.path().to_owned()))
        .collect()
}

#[tokio::test]
async fn only_the_listed_urls_and_their_redirect_targets_are_requested() {
    let site = SiteBuilder::new()
        .html("/", "Home", &["/a", "/b"])
        .html("/a", "A", &[])
        .html("/b", "B", &[])
        .page("/old", Page::redirect(301, "/new"))
        .html("/new", "New", &["/c", "/d"])
        .html("/c", "C", &[])
        .start()
        .await;
    let out = run(&cfg(site.url("/")), &site, &["/old", "/gone", "/"]).await;

    // robots.txt once, then each listed URL and the one redirect target; never /a, /b, /c, /d.
    let mut seen = paths(&site);
    seen.sort();
    assert_eq!(seen, ["/", "/gone", "/new", "/old", "/robots.txt"]);
    assert_eq!(out.requests, 5);
    assert_eq!(out.stopped, None);

    let [old, gone, home] = &out.fetches[..] else {
        panic!("one result per listed URL, in order")
    };
    assert_eq!(old.url.path(), "/old");
    assert_eq!(hop_paths(old), [(301, "/old".to_owned())]);
    assert_eq!(old.ending, Ending::Answered { status: 200 });
    let landed = old.landed.as_ref().expect("the final page");
    assert_eq!(landed.url.path(), "/new");
    assert_eq!(landed.status, 200);
    // Judged as it arrived (the judge sees the page's own fields), then dropped.
    assert_eq!(
        landed.issues.as_deref(),
        Some(&["title:New".to_owned()][..])
    );
    assert!(
        gone.landed.as_ref().unwrap().issues.is_none(),
        "not a 2xx HTML page"
    );
    assert_eq!(gone.ending, Ending::Answered { status: 404 });
    assert!(gone.hops.is_empty());
    assert_eq!(home.ending, Ending::Answered { status: 200 });
}

#[tokio::test]
async fn robots_txt_is_obeyed_unless_the_access_settings_ignore_it() {
    let site = SiteBuilder::new()
        .robots(200, "User-agent: *\nDisallow: /private\n")
        .html("/", "Home", &[])
        .html("/private/1", "Private", &[])
        .html("/open", "Open", &[])
        .start()
        .await;
    let out = run(&cfg(site.url("/")), &site, &["/private/1", "/open"]).await;
    assert_eq!(out.fetches[0].ending, Ending::RobotsBlocked);
    assert_eq!(out.fetches[1].ending, Ending::Answered { status: 200 });
    assert_eq!(site.path_hits("/private/1"), 0);

    // The owner's "ignore robots.txt" covers the site's own host.
    let mut ignoring = cfg(site.url("/"));
    ignoring.access.ignore_robots = true;
    let out = run(&ignoring, &site, &["/private/1"]).await;
    assert_eq!(out.fetches[0].ending, Ending::Answered { status: 200 });
    assert_eq!(site.path_hits("/private/1"), 1);

    // The CLI's --ignore-robots covers every host.
    let urls = [site.url("/private/1")];
    let out = check_list(
        &cfg(site.url("/")),
        &urls,
        RobotsMode::IgnoreEverywhere,
        hooks(),
    )
    .await
    .unwrap();
    assert_eq!(out.fetches[0].ending, Ending::Answered { status: 200 });
}

#[tokio::test]
async fn a_failing_robots_txt_keeps_the_check_off_the_host() {
    let site = SiteBuilder::new()
        .robots(503, "down")
        .html("/a", "A", &[])
        .start()
        .await;
    let out = run(&cfg(site.url("/")), &site, &["/a"]).await;
    assert_eq!(out.fetches[0].ending, Ending::Failed);
    assert!(out.fetches[0].note.as_deref().unwrap().contains("503"));
    assert_eq!(site.path_hits("/a"), 0);
}

#[tokio::test]
async fn the_access_settings_get_the_check_into_a_protected_site() {
    let site = SiteBuilder::new()
        .basic_auth("preview", "s3cret")
        .html("/", "Home", &[])
        .html("/a", "A", &[])
        .start()
        .await;
    // Without them robots.txt answers 401: the host refused us, so the page is never asked for.
    let out = run(&cfg(site.url("/")), &site, &["/a"]).await;
    assert_eq!(out.fetches[0].ending, Ending::Failed);
    assert!(
        site.logged().iter().all(|r| r.path != "/a"),
        "{:?}",
        site.requests()
    );

    let mut with_auth = cfg(site.url("/"));
    with_auth.access = Access {
        credentials: Credentials {
            basic_auth: Some(BasicAuth {
                username: "preview".to_owned(),
                password: Secret::new("s3cret"),
            }),
            headers: Vec::new(),
        },
        ..Access::default()
    };
    let out = run(&with_auth, &site, &["/a"]).await;
    assert_eq!(out.fetches[0].ending, Ending::Answered { status: 200 });
}

#[tokio::test]
async fn loops_and_long_chains_are_reported_with_every_hop() {
    let site = SiteBuilder::new()
        .page("/l1", Page::redirect(301, "/l2"))
        .page("/l2", Page::redirect(302, "/l1"))
        .page("/c1", Page::redirect(301, "/c2"))
        .page("/c2", Page::redirect(308, "/c3"))
        .page("/c3", Page::redirect(301, "/c4"))
        .html("/c4", "End", &[])
        .page("/e1", Page::redirect(301, "/e2"))
        .page("/t1", Page::redirect(301, "/t2"))
        .page("/t2", Page::redirect(301, "/t3"))
        .page("/t3", Page::redirect(301, "/t4"))
        .page("/t4", Page::redirect(301, "/t5"))
        .html("/t5", "Far", &[])
        .start()
        .await;
    let mut short = cfg(site.url("/"));
    short.limits.max_redirects = 3;
    let out = run(&short, &site, &["/l1", "/c1", "/e1", "/t1"]).await;
    let [lp, chain, to_error, too_many] = &out.fetches[..] else {
        panic!("four results")
    };
    assert_eq!(lp.ending, Ending::Loop);
    assert_eq!(
        hop_paths(lp),
        [(301, "/l1".to_owned()), (302, "/l2".to_owned())]
    );
    assert_eq!(chain.ending, Ending::Answered { status: 200 });
    assert_eq!(
        hop_paths(chain),
        [
            (301, "/c1".to_owned()),
            (308, "/c2".to_owned()),
            (301, "/c3".to_owned())
        ]
    );
    assert_eq!(chain.landed.as_ref().unwrap().url.path(), "/c4");
    assert_eq!(to_error.ending, Ending::Answered { status: 404 });
    assert_eq!(hop_paths(to_error), [(301, "/e1".to_owned())]);
    assert_eq!(too_many.ending, Ending::TooManyRedirects);
    assert_eq!(too_many.hops.len(), 4);
    assert_eq!(site.path_hits("/t5"), 0);
}

#[tokio::test]
async fn the_address_guard_refuses_private_addresses_in_the_cloud() {
    let site = SiteBuilder::new().html("/a", "A", &[]).start().await;
    let mut cloud = cfg(site.url("/"));
    cloud.address_policy = AddressPolicy::Public;
    let out = run(&cloud, &site, &["/a"]).await;
    assert_eq!(out.fetches[0].ending, Ending::Failed);
    assert_eq!(site.hits(), 0, "nothing reaches a private address");
}

#[tokio::test]
async fn the_time_cap_leaves_the_rest_unchecked() {
    let slow = Page::html(&html_page("Slow", &[])).delayed(Duration::from_millis(700));
    let site = SiteBuilder::new().every_path(slow).start().await;
    let mut capped = cfg(site.url("/"));
    capped.limits.max_duration = Duration::from_millis(1000);
    capped.politeness.per_site_connections = 1;
    let out = run(&capped, &site, &["/1", "/2", "/3", "/4", "/5"]).await;
    assert!(out.stopped.is_some());
    let unchecked = out
        .fetches
        .iter()
        .filter(|f| f.ending == Ending::NotChecked)
        .count();
    assert!(unchecked >= 3, "{unchecked} of 5 left unchecked");
    assert_eq!(out.fetches.len(), 5);
}

#[tokio::test]
async fn progress_is_reported_as_each_url_settles() {
    let site = SiteBuilder::new()
        .html("/a", "A", &[])
        .html("/b", "B", &[])
        .start()
        .await;
    let seen = std::sync::Mutex::new(Vec::new());
    let urls = [site.url("/a"), site.url("/b")];
    check_list(
        &cfg(site.url("/")),
        &urls,
        RobotsMode::AsTheSite,
        ListHooks {
            on_progress: &|done, total| {
                seen.lock().unwrap().push((done, total));
            },
            ..hooks()
        },
    )
    .await
    .unwrap();
    assert_eq!(*seen.lock().unwrap(), [(1, 2), (2, 2)]);
}

/// Every `/r{n}` redirects to its own, very long address: the attack a hostile site could mount
/// on a list check's memory and storage.
fn long_redirects(n: usize, len: usize) -> SiteBuilder {
    let mut b = SiteBuilder::new();
    for i in 0..n {
        let target = format!("/{}{i}", "x".repeat(len));
        b = b.page(&format!("/r{i}"), Page::redirect(301, &target));
    }
    b
}

#[tokio::test]
async fn a_redirect_to_an_overlong_address_ends_the_chain_and_stays_small() {
    // Over the cap as sent, and under it as sent but over it once percent-encoded.
    let encoded = format!("/{}", "\u{e9}".repeat(700));
    let site = long_redirects(3, 5000)
        .page("/enc", Page::redirect(302, &encoded))
        .page("/ok", Page::redirect(301, "/fine"))
        .html("/fine", "Fine", &[])
        .start()
        .await;
    let out = run(&cfg(site.url("/")), &site, &["/r0", "/r1", "/enc", "/ok"]).await;
    for f in &out.fetches[..3] {
        assert_eq!(f.ending, Ending::RedirectTooLong, "{:?}", f.url);
        assert_eq!(f.hops.len(), 1);
        assert!(f.landed.is_none());
        assert!(f.size() < 1024, "{} bytes kept", f.size());
        assert!(f.hops.iter().all(|h| h.url.as_str().len() <= 2048));
    }
    assert_eq!(out.fetches[3].ending, Ending::Answered { status: 200 });
    // The long targets were never requested.
    assert!(
        paths(&site).iter().all(|p| p.len() < 100),
        "{:?}",
        paths(&site)
    );
}

#[tokio::test]
async fn the_results_budget_stops_the_check_and_says_so() {
    // Each result keeps a hop of about 1,500 bytes; a 4 KB budget holds two.
    let site = long_redirects(6, 1500).start().await;
    let paths: Vec<String> = (0..6).map(|i| format!("/r{i}")).collect();
    let urls: Vec<Url> = paths.iter().map(|p| site.url(p)).collect();
    let mut c = cfg(site.url("/"));
    c.politeness.per_site_connections = 1;
    let out = check_list(
        &c,
        &urls,
        RobotsMode::AsTheSite,
        ListHooks {
            budget: Some(4096),
            ..hooks()
        },
    )
    .await
    .unwrap();
    assert_eq!(
        out.stopped.as_deref(),
        Some(codoseo_crawler::list::BUDGET_NOTE)
    );
    let kept: usize = out.fetches.iter().map(ListFetch::size).sum();
    let unchecked = out
        .fetches
        .iter()
        .filter(|f| f.ending == Ending::NotChecked)
        .count();
    assert!(unchecked >= 3, "{unchecked} not checked");
    assert!(
        kept < 4096 + 6 * 400,
        "the kept results stay near the budget: {kept}"
    );
    assert_eq!(out.fetches.len(), 6);
}

#[tokio::test]
async fn a_cancelled_check_keeps_what_it_checked_and_stops() {
    let slow = Page::html(&html_page("Slow", &[])).delayed(Duration::from_millis(150));
    let site = SiteBuilder::new().every_path(slow).start().await;
    let urls: Vec<Url> = (0..10).map(|i| site.url(&format!("/{i}"))).collect();
    let mut c = cfg(site.url("/"));
    c.politeness.per_site_connections = 1;
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let out = check_list(
        &c,
        &urls,
        RobotsMode::AsTheSite,
        ListHooks {
            on_progress: &|done, _| {
                if done == 2 {
                    cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                }
            },
            cancel: Some(&cancel),
            ..hooks()
        },
    )
    .await
    .unwrap();
    assert!(out.cancelled);
    let answered = out
        .fetches
        .iter()
        .filter(|f| f.ending == Ending::Answered { status: 200 })
        .count();
    assert_eq!(answered, 2, "the two checked before the cancel are kept");
    let rest = &out.fetches[2..];
    assert!(rest.iter().all(|f| f.ending == Ending::NotChecked
        && f.note.as_deref() == Some(codoseo_crawler::list::CANCELLED_NOTE)));
    assert!(
        site.hits() <= 4,
        "it stopped at the next URL: {} requests",
        site.hits()
    );
}

#[tokio::test]
async fn access_settings_stay_on_the_sites_own_host_and_scheme() {
    use codoseo_core::access::{CustomHeader, UserAgentChoice};
    let other = SiteBuilder::new()
        .every_path(Page::html(&html_page("Elsewhere", &[])))
        .start()
        .await;
    let landing = other.url("/landing");
    let site = SiteBuilder::new()
        .page("/away", Page::redirect(301, landing.as_str()))
        .html("/own", "Own", &[])
        .start()
        .await;
    let preset = UserAgentChoice::CodoseobotMobile.user_agent();
    let access = Access {
        credentials: Credentials {
            basic_auth: Some(BasicAuth {
                username: "preview".to_owned(),
                password: Secret::new("s3cret"),
            }),
            headers: vec![CustomHeader {
                name: "X-Bypass".to_owned(),
                value: Secret::new("token-value"),
            }],
        },
        ignore_robots: false,
        user_agent: Some(preset.clone()),
    };
    let mut c = cfg(site.url("/"));
    c.access = access.clone();
    run(&c, &site, &["/own", "/away"]).await;
    for r in site.logged() {
        assert!(r.header("authorization").is_some(), "{r:?}");
        assert_eq!(r.header("x-bypass"), Some("token-value"));
        assert_eq!(r.header("user-agent"), Some(preset.as_str()));
    }
    let theirs = other.logged();
    assert!(theirs.iter().any(|r| r.path == "/landing"), "{theirs:?}");
    for r in &theirs {
        assert!(r.header("authorization").is_none(), "{r:?}");
        assert!(r.header("x-bypass").is_none(), "{r:?}");
        assert_eq!(r.header("user-agent"), Some(USER_AGENT));
    }

    // A site whose address is https: a listed http address of the same host gets nothing.
    let plain = SiteBuilder::new().html("/p", "P", &[]).start().await;
    let mut https_site = plain.url("/");
    https_site.set_scheme("https").unwrap();
    let mut c = cfg(https_site);
    c.access = access;
    run(&c, &plain, &["/p"]).await;
    let logged = plain.logged();
    assert!(logged.iter().any(|r| r.path == "/p"));
    for r in &logged {
        assert!(r.header("authorization").is_none(), "{r:?}");
        assert!(r.header("x-bypass").is_none(), "{r:?}");
        assert_eq!(r.header("user-agent"), Some(USER_AGENT));
    }
}
