//! Web Bot Auth on every path that sends requests as CodoSEObot, with the signer installed the
//! way the server roles install it. Each signature is checked here independently of the signing
//! code: the signature base is rebuilt from the headers the fake site received (its `Host`
//! included) and verified with ring's verifier against the published public key.
//!
//! This file is its own test binary, so installing the process-wide signer affects nothing
//! else. The fake sites are plain http, so the installed signer is the test variant that signs
//! http too; `plain_http_is_never_signed_by_a_real_signer` checks the real one does not. The
//! unsigned behaviour with no key is covered in `crawl.rs`.

use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use codoseo_core::Url;
use codoseo_core::access::UserAgentChoice;
use codoseo_core::access::{Access, AccessScope, BasicAuth, Credentials, CustomHeader, Secret};
use codoseo_core::crawl::{AddressPolicy, CrawlConfig, CrawlLimits, Politeness, USER_AGENT};
use codoseo_crawler::botauth::{self, BotAuth};
use codoseo_crawler::crawl::crawl;
use codoseo_crawler::fetch::{FetchAccess, Fetcher, FetcherConfig};
use codoseo_crawler::list::{ListHooks, RobotsMode, check_list};
use codoseo_crawler::llms::check_llms_txt;
use codoseo_crawler::probe::probe_page;
use codoseo_crawler::recheck::{RecheckFetch, recheck_fetch};
use codoseo_crawler::verify::{VerifyOutcome, verify};
use codoseo_testkit::{LoggedRequest, Page, SiteBuilder, TestSite, html_page};
use reqwest::header::{HeaderMap, HeaderValue};
use ring::rand::SystemRandom;
use ring::signature::{ED25519, Ed25519KeyPair, KeyPair, UnparsedPublicKey};

const DIRECTORY: &str = "https://codoseo.example/.well-known/http-message-signatures-directory";

/// The installed signer's public key, raw.
fn public_key() -> &'static [u8] {
    static KEY: OnceLock<Vec<u8>> = OnceLock::new();
    KEY.get_or_init(|| {
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
        let public = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref())
            .unwrap()
            .public_key()
            .as_ref()
            .to_vec();
        let auth = BotAuth::from_env_value(
            Some(&STANDARD.encode(pkcs8.as_ref())),
            &Url::parse("https://codoseo.example/").unwrap(),
            false,
        )
        .unwrap()
        .unwrap()
        // The fake sites are plain http; real requests are signed over https only.
        .signing_plain_http_for_tests();
        assert!(botauth::install(Some(Arc::new(auth))));
        public
    })
}

/// The JWK thumbprint, computed here from scratch (RFC 7638 / RFC 8037 A.3).
fn expected_keyid() -> String {
    let x = URL_SAFE_NO_PAD.encode(public_key());
    let json = format!(r#"{{"crv":"Ed25519","kty":"OKP","x":"{x}"}}"#);
    URL_SAFE_NO_PAD.encode(ring::digest::digest(&ring::digest::SHA256, json.as_bytes()))
}

fn is_signed(r: &LoggedRequest) -> bool {
    r.header("signature").is_some()
        || r.header("signature-input").is_some()
        || r.header("signature-agent").is_some()
}

/// Checks the request's signature the way a verifier would, for the `Host` it was sent to.
fn assert_verifies(r: &LoggedRequest) {
    let what = format!("{} (host {:?})", r.path, r.host);
    let agent = r
        .header("signature-agent")
        .unwrap_or_else(|| panic!("{what}: no agent"));
    assert_eq!(agent, format!("\"{DIRECTORY}\""), "{what}");
    let input = r
        .header("signature-input")
        .unwrap_or_else(|| panic!("{what}: no input"));
    let params = input
        .strip_prefix("sig1=")
        .unwrap_or_else(|| panic!("{input}"));
    assert!(
        params.starts_with(r#"("@authority" "signature-agent");"#),
        "{params}"
    );
    let param = |name: &str| -> String {
        params
            .split(';')
            .find_map(|p| p.strip_prefix(&format!("{name}=")))
            .unwrap_or_else(|| panic!("{name} missing in {params}"))
            .trim_matches('"')
            .to_owned()
    };
    assert_eq!(param("tag"), "web-bot-auth");
    assert_eq!(param("alg"), "ed25519");
    assert_eq!(param("keyid"), expected_keyid());
    let created: u64 = param("created").parse().unwrap();
    let expires: u64 = param("expires").parse().unwrap();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    assert!(
        created <= now && now <= expires,
        "{created} {now} {expires}"
    );
    assert_eq!(expires - created, 60);
    assert_eq!(STANDARD.decode(param("nonce")).unwrap().len(), 64);

    let host = r.host.as_deref().unwrap();
    let base = format!(
        "\"@authority\": {host}\n\"signature-agent\": {agent}\n\"@signature-params\": {params}"
    );
    let sig = r
        .header("signature")
        .and_then(|s| s.strip_prefix("sig1=:"))
        .and_then(|s| s.strip_suffix(':'))
        .unwrap_or_else(|| panic!("{what}: bad signature header"));
    UnparsedPublicKey::new(&ED25519, public_key())
        .verify(base.as_bytes(), &STANDARD.decode(sig).unwrap())
        .unwrap_or_else(|_| panic!("{what}: signature does not verify"));
}

fn assert_all_signed(site: &TestSite) {
    let logged = site.logged();
    assert!(!logged.is_empty());
    for r in &logged {
        assert_verifies(r);
    }
}

fn crawl_cfg(start: Url) -> CrawlConfig {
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
        access: Access::default(),
    }
}

#[tokio::test]
async fn a_crawl_signs_robots_sitemaps_pages_llms_txt_and_link_checks() {
    public_key();
    let other = SiteBuilder::new().html("/", "Elsewhere", &[]).start().await;
    let external = other.url("/");
    let site = SiteBuilder::new()
        .robots(200, "User-agent: *\nAllow: /\n")
        .sitemap(&["/", "/a"])
        .page(
            "/",
            Page::html(&html_page("Home", &["/a", external.as_str()])),
        )
        .html("/a", "A", &[])
        .page(
            "/llms.txt",
            Page::status(200, "# Site\n\n- [A](/a)\n").header("content-type", "text/plain"),
        )
        .start()
        .await;
    crawl(crawl_cfg(site.url("/")), |_| {}).await.unwrap();
    let paths: Vec<String> = site.logged().into_iter().map(|r| r.path).collect();
    for p in ["/robots.txt", "/sitemap.xml", "/", "/a", "/llms.txt"] {
        assert!(paths.iter().any(|x| x == p), "{p} not requested: {paths:?}");
    }
    assert_all_signed(&site);
    // The link check on the other site is signed for that site's own host and port.
    assert!(other.hits() > 0);
    assert_all_signed(&other);
}

#[tokio::test]
async fn each_redirect_hop_is_signed_for_the_host_it_goes_to() {
    public_key();
    let target = SiteBuilder::new().html("/end", "End", &[]).start().await;
    let end = target.server.localhost_url("/end");
    let site = SiteBuilder::new()
        .page("/start", Page::redirect(301, end.as_str()))
        .start()
        .await;
    let fetcher = Fetcher::new(FetcherConfig::new(AddressPolicy::AllowPrivate)).unwrap();
    let res = fetcher.fetch(&site.url("/start")).await.unwrap();
    assert_eq!(res.status, 200);
    let first = &site.logged()[0];
    let last = &target.logged()[0];
    assert!(first.host.as_deref().unwrap().starts_with("127.0.0.1:"));
    assert!(last.host.as_deref().unwrap().starts_with("localhost:"));
    assert_verifies(first);
    assert_verifies(last);
    assert_ne!(
        first.header("signature"),
        last.header("signature"),
        "a fresh signature per hop"
    );
}

#[tokio::test]
async fn a_list_check_a_recheck_and_the_llms_txt_lookup_sign() {
    public_key();
    let site = SiteBuilder::new()
        .robots(200, "User-agent: *\nAllow: /\n")
        .html("/", "Home", &[])
        .html("/a", "A", &[])
        .page(
            "/llms.txt",
            Page::status(200, "# Site\n\n- [A](/a)\n").header("content-type", "text/plain"),
        )
        .start()
        .await;
    let hooks = ListHooks {
        judge: &|_| Vec::new(),
        on_progress: &|_, _| {},
        cancel: None,
        budget: None,
    };
    check_list(
        &crawl_cfg(site.url("/")),
        &[site.url("/a")],
        RobotsMode::AsTheSite,
        hooks,
    )
    .await
    .unwrap();
    recheck_fetch(RecheckFetch {
        site: site.url("/"),
        pages: vec![site.url("/a")],
        llms: true,
        markdown: true,
        address_policy: AddressPolicy::AllowPrivate,
        politeness: Politeness {
            requests_per_sec: 1000.0,
            ..Politeness::default()
        },
        request_timeout: Duration::from_secs(2),
        deadline: tokio::time::Instant::now() + Duration::from_secs(20),
    })
    .await
    .unwrap();
    check_llms_txt(
        &site.url("/"),
        AddressPolicy::AllowPrivate,
        1,
        Duration::from_secs(10),
    )
    .await
    .unwrap();
    assert!(site.logged().len() >= 6, "{:?}", site.requests());
    // The Markdown request (Accept: text/markdown) is among them, signed like the rest.
    assert!(site.logged().iter().any(|r| {
        r.header("accept")
            .is_some_and(|a| a.contains("text/markdown"))
    }));
    assert_all_signed(&site);
}

#[tokio::test]
async fn the_ownership_check_signs_even_with_the_owners_password() {
    public_key();
    let site = SiteBuilder::new()
        .basic_auth("owner", "pw")
        .page(
            "/.well-known/codoseo-verify.txt",
            Page::status(200, "codoseo-verify=tok").header("content-type", "text/plain"),
        )
        .start()
        .await;
    let access = Access {
        credentials: Credentials {
            basic_auth: Some(BasicAuth {
                username: "owner".into(),
                password: Secret::new("pw"),
            }),
            headers: Vec::new(),
        },
        ..Access::default()
    };
    let out = verify(
        &site.url("/"),
        "tok",
        &access,
        AddressPolicy::AllowPrivate,
        None,
        false,
    )
    .await;
    assert!(matches!(out, VerifyOutcome::Verified(_)), "{out:?}");
    assert_all_signed(&site);
    // The credentials are sent, and are not part of what is signed.
    let r = &site.logged()[0];
    assert!(r.header("authorization").is_some());
    assert!(
        !r.header("signature-input")
            .unwrap()
            .contains("authorization")
    );
}

#[tokio::test]
async fn the_probes_are_unsigned_but_their_robots_txt_is_signed() {
    public_key();
    let site = SiteBuilder::new()
        .robots(200, "User-agent: *\nAllow: /\n")
        .html("/", "Home", &[])
        .start()
        .await;
    probe_page(
        &site.url("/"),
        None,
        AddressPolicy::AllowPrivate,
        "hello@example.com",
        Duration::from_millis(10),
        Duration::from_secs(20),
    )
    .await
    .unwrap();
    let logged = site.logged();
    let (robots, probes): (Vec<_>, Vec<_>) =
        logged.into_iter().partition(|r| r.path == "/robots.txt");
    assert_eq!(robots.len(), 1);
    assert_verifies(&robots[0]);
    assert!(probes.len() >= 2, "the baseline and at least one bot");
    for r in &probes {
        assert!(
            !is_signed(r),
            "probe as {:?} was signed",
            r.header("user-agent")
        );
    }
    assert!(
        probes
            .iter()
            .any(|r| r.header("user-agent") == Some(USER_AGENT)),
        "the CodoSEObot baseline is among the unsigned probe requests"
    );
}

#[tokio::test]
async fn presets_sign_only_when_they_go_out_as_codoseobot() {
    public_key();
    let site = SiteBuilder::new().html("/", "Home", &[]).start().await;
    let scope = AccessScope::new(&site.url("/"), false);
    for choice in UserAgentChoice::ALL {
        let access = Access {
            user_agent: choice.override_string(),
            ..Access::default()
        };
        let fetcher = Fetcher::new(FetcherConfig {
            access: FetchAccess::new(&access, scope.clone())
                .unwrap()
                .map(Arc::new),
            ..FetcherConfig::new(AddressPolicy::AllowPrivate)
        })
        .unwrap();
        fetcher.fetch(&site.url("/")).await.unwrap();
        let r = site.logged().pop().unwrap();
        assert_eq!(r.header("user-agent"), Some(choice.user_agent().as_str()));
        if choice.goes_out_as_codoseobot() {
            assert_verifies(&r);
        } else {
            assert!(!is_signed(&r), "{choice:?} was signed");
        }
    }
    // Googlebot, Googlebot smartphone and Bingbot stay unsigned.
    assert_eq!(
        UserAgentChoice::ALL
            .iter()
            .filter(|c| !c.goes_out_as_codoseobot())
            .count(),
        3
    );
}

#[tokio::test]
async fn another_bots_user_agent_or_a_sites_own_signature_header_is_not_signed() {
    public_key();
    let site = SiteBuilder::new().html("/", "Home", &[]).start().await;
    let fetcher = Fetcher::new(FetcherConfig::new(AddressPolicy::AllowPrivate)).unwrap();
    let mut other = HeaderMap::new();
    other.insert(
        "user-agent",
        HeaderValue::from_static(
            "Mozilla/5.0 (compatible; GPTBot/1.2; +https://openai.com/gptbot)",
        ),
    );
    fetcher
        .fetch_with(&site.url("/"), &other, 1024)
        .await
        .unwrap();
    assert!(!is_signed(&site.logged()[0]));

    // Our own user agent through fetch_with is signed.
    let mut ours = HeaderMap::new();
    ours.insert("accept", HeaderValue::from_static("text/markdown"));
    fetcher
        .fetch_with(&site.url("/"), &ours, 1024)
        .await
        .unwrap();
    assert_verifies(&site.logged()[1]);

    // A site whose owner configured a header named Signature keeps it, unsigned by us.
    let access = Access {
        credentials: Credentials {
            basic_auth: None,
            headers: vec![CustomHeader {
                name: "Signature".into(),
                value: Secret::new("their-own"),
            }],
        },
        ..Access::default()
    };
    let fetcher = Fetcher::new(FetcherConfig {
        access: FetchAccess::new(&access, AccessScope::new(&site.url("/"), false))
            .unwrap()
            .map(Arc::new),
        ..FetcherConfig::new(AddressPolicy::AllowPrivate)
    })
    .unwrap();
    fetcher.fetch(&site.url("/")).await.unwrap();
    let r = site.logged().pop().unwrap();
    assert_eq!(r.header("signature"), Some("their-own"));
    assert!(r.header("signature-input").is_none());
    assert!(r.header("signature-agent").is_none());
}

#[tokio::test]
async fn plain_http_is_never_signed_by_a_real_signer() {
    let pkcs8 = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
    let real = BotAuth::from_env_value(
        Some(&STANDARD.encode(pkcs8.as_ref())),
        &Url::parse("https://codoseo.example/").unwrap(),
        false,
    )
    .unwrap()
    .unwrap();
    // An http redirect chain: every hop is plain http, so none is signed.
    let target = SiteBuilder::new().html("/end", "End", &[]).start().await;
    let end = target.server.localhost_url("/end");
    let site = SiteBuilder::new()
        .page("/start", Page::redirect(301, end.as_str()))
        .start()
        .await;
    let fetcher = Fetcher::new(FetcherConfig {
        bot_auth: Some(Arc::new(real)),
        ..FetcherConfig::new(AddressPolicy::AllowPrivate)
    })
    .unwrap();
    assert_eq!(
        fetcher.fetch(&site.url("/start")).await.unwrap().status,
        200
    );
    assert!(!is_signed(&site.logged()[0]));
    assert!(!is_signed(&target.logged()[0]));
}
