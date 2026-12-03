//! The raw against rendered comparison, on fixture pairs.

use codoseo_core::check::CheckId;
use codoseo_crawler::extract::{Extracted, extract};
use codoseo_geo::content::ContentVerdict;
use codoseo_render::compare::{
    MAX_JS_ONLY_SAMPLES, MAX_RESULT_BYTES, MAX_SAMPLE_CHARS, MAX_TEXT_CHARS, MAX_URL_CHARS,
};
use codoseo_render::{Pair, RenderResult, RenderStats, compare, findings_from_mask, findings_mask};
use url::Url;

fn url() -> Url {
    Url::parse("https://example.com/page").unwrap()
}

fn ex(html: &str) -> Extracted {
    extract(&url(), Some("text/html; charset=utf-8"), html.as_bytes())
}

fn run_with(raw: &str, rendered: &str, stats: RenderStats) -> RenderResult {
    let u = url();
    let (r, d) = (ex(raw), ex(rendered));
    compare(&Pair {
        url: &u,
        raw: &r,
        raw_bytes: raw.len() as u64,
        rendered: &d,
        stats,
    })
}

fn run(raw: &str, rendered: &str) -> RenderResult {
    run_with(raw, rendered, RenderStats::default())
}

fn words(n: usize) -> String {
    (0..n).map(|i| format!("word{i} ")).collect()
}

fn links(paths: impl IntoIterator<Item = String>) -> String {
    paths
        .into_iter()
        .map(|p| format!("<a href=\"{p}\">link</a>"))
        .collect()
}

fn page(head: &str, body: &str) -> String {
    format!("<!doctype html><html><head>{head}</head><body>{body}</body></html>")
}

const HEAD: &str = r#"<title>Blue widgets</title><link rel="canonical" href="https://example.com/page"><meta name="robots" content="index, follow">"#;

#[test]
fn a_server_rendered_page_fires_nothing() {
    let body = format!(
        "<h1>Blue widgets</h1><p>{}</p>{}",
        words(300),
        links((0..8).map(|i| format!("/p{i}")))
    );
    let html = page(HEAD, &body);
    let r = run(&html, &html);
    assert!(r.findings.is_empty(), "{:?}", r.findings);
    assert_eq!(r.raw_verdict, ContentVerdict::Present);
    assert_eq!(r.raw, r.rendered);
    assert_eq!(r.raw.title.as_deref(), Some("Blue widgets"));
    assert_eq!(r.raw.h1_count, 1);
    assert_eq!(r.raw.links_internal, 8);
    assert_eq!(r.js_only_links, 0);
    assert_eq!(r.mask(), 0);
}

#[test]
fn a_client_side_app_shell_is_confirmed_once_rendered() {
    let raw = include_str!("../../crawler/tests/fixtures/content/shell_cra.html");
    let rendered = page(
        "<title>Blue widgets | Shop</title>",
        &format!(
            "<div id=\"root\"><h1>Blue widgets</h1><p>{}</p>{}</div>",
            words(200),
            links((0..12).map(|i| format!("/p{i}")))
        ),
    );
    let r = run(raw, &rendered);
    assert!(r.raw_verdict.is_shell(), "{:?}", r.raw_verdict);
    assert!(!r.raw_signals.is_empty());
    for id in [
        CheckId::RenderTitleChanged,
        CheckId::RenderH1Changed,
        CheckId::RenderContentJsOnly,
        CheckId::RenderLinksJsOnly,
        CheckId::RenderEmptyShell,
    ] {
        assert!(r.findings.contains(&id), "{id:?} in {:?}", r.findings);
    }
    assert!(!r.findings.contains(&CheckId::RenderResourcesBlocked));
    assert_eq!(r.js_only_links, 12);
    assert_eq!(r.js_only_samples.len(), MAX_JS_ONLY_SAMPLES);
    assert_eq!(r.js_only_samples[0], "https://example.com/p0");
}

#[test]
fn a_shell_that_stays_empty_is_not_confirmed() {
    let raw = include_str!("../../crawler/tests/fixtures/content/shell_cra.html");
    let r = run(raw, raw);
    assert!(r.raw_verdict.is_shell());
    assert!(!r.findings.contains(&CheckId::RenderEmptyShell));
}

#[test]
fn whitespace_alone_is_no_change() {
    let raw = page(
        "<title>Blue   widgets</title>",
        &format!("<h1> Blue\nwidgets </h1><p>{}</p>", words(80)),
    );
    let rendered = page(
        "<title>Blue widgets</title>",
        &format!("<h1>Blue widgets</h1><p>{}</p>", words(80)),
    );
    assert!(run(&raw, &rendered).findings.is_empty());
}

#[test]
fn a_title_or_h1_on_one_side_only_is_a_change() {
    let body = format!("<p>{}</p>", words(80));
    let bare = page("", &body);
    let titled = page(
        "<title>Blue widgets</title>",
        &format!("<h1>Blue widgets</h1>{body}"),
    );
    let r = run(&bare, &titled);
    assert_eq!(
        r.findings,
        vec![CheckId::RenderTitleChanged, CheckId::RenderH1Changed]
    );
    assert_eq!(r.raw.title, None);
    // A script can take them away just as well.
    let r = run(&titled, &bare);
    assert_eq!(
        r.findings,
        vec![CheckId::RenderTitleChanged, CheckId::RenderH1Changed]
    );
}

#[test]
fn a_canonical_set_or_changed_by_javascript_fires() {
    let body = format!("<p>{}</p>", words(80));
    let none = page("", &body);
    let set = page(r#"<link rel="canonical" href="/page">"#, &body);
    let other = page(r#"<link rel="canonical" href="/other">"#, &body);
    assert_eq!(
        run(&none, &set).findings,
        vec![CheckId::RenderCanonicalChanged]
    );
    assert_eq!(
        run(&set, &other).findings,
        vec![CheckId::RenderCanonicalChanged]
    );
    assert!(run(&set, &set).findings.is_empty());
    assert_eq!(
        run(&set, &other).rendered.canonical.as_deref(),
        Some("https://example.com/other")
    );
}

#[test]
fn robots_directives_are_compared_as_a_set() {
    let body = format!("<p>{}</p>", words(80));
    let a = page(r#"<meta name="robots" content="index, follow">"#, &body);
    let b = page(r#"<meta name="robots" content="FOLLOW,index">"#, &body);
    let noindex = page(r#"<meta name="robots" content="noindex">"#, &body);
    assert!(run(&a, &b).findings.is_empty());
    assert_eq!(
        run(&a, &noindex).findings,
        vec![CheckId::RenderRobotsChanged]
    );
    // Added where there was none.
    assert_eq!(
        run(&page("", &body), &noindex).findings,
        vec![CheckId::RenderRobotsChanged]
    );
}

#[test]
fn content_counts_only_when_it_doubles_and_grows_by_100_words() {
    let at = |n| page("", &format!("<p>{}</p>", words(n)));
    let fires = |raw, rendered| {
        run(&at(raw), &at(rendered))
            .findings
            .contains(&CheckId::RenderContentJsOnly)
    };
    assert!(fires(60, 160));
    assert!(fires(0, 100));
    assert!(!fires(0, 99));
    assert!(!fires(200, 350));
    assert!(fires(200, 400));
    assert!(!fires(300, 300));
}

#[test]
fn links_only_after_rendering_need_five_or_a_fifth() {
    let base: Vec<String> = (0..25).map(|i| format!("/a{i}")).collect();
    let fires = |raw: &[String], extra: usize| {
        let added = (0..extra).map(|i| format!("/js{i}"));
        let raw_html = page("", &links(raw.iter().cloned()));
        let rendered = page("", &links(raw.iter().cloned().chain(added)));
        let r = run(&raw_html, &rendered);
        assert_eq!(r.js_only_links as usize, extra);
        r.findings.contains(&CheckId::RenderLinksJsOnly)
    };
    // Among 25 served links: 4 more is under a fifth, 5 always count.
    assert!(!fires(&base, 4));
    assert!(fires(&base, 5));
    // Among 3: 2 more are 40%.
    assert!(fires(&base[..3], 2));
    // One alone never does.
    assert!(!fires(&[], 1));
    assert!(!fires(&base, 0));
}

#[test]
fn links_to_other_hosts_are_not_internal_but_the_www_twin_is() {
    let raw = page("", "");
    let rendered = page(
        "",
        &links(
            (0..6)
                .map(|i| format!("https://other.example/x{i}"))
                .chain((0..2).map(|i| format!("https://www.example.com/w{i}"))),
        ),
    );
    let r = run(&raw, &rendered);
    assert_eq!(r.rendered.links_external, 6);
    assert_eq!(r.rendered.links_internal, 2);
    assert_eq!(r.js_only_links, 2);
    // 2 of 2 internal links: a share large enough.
    assert!(r.findings.contains(&CheckId::RenderLinksJsOnly));
}

#[test]
fn the_same_link_twice_counts_once() {
    let raw = page("", "");
    let rendered = page("", &links((0..10).map(|_| "/same".to_owned())));
    let r = run(&raw, &rendered);
    assert_eq!(r.js_only_links, 1);
    assert_eq!(r.rendered.links_internal, 1);
}

#[test]
fn scripts_blocked_by_robots_txt_fire() {
    let html = page("", &format!("<p>{}</p>", words(80)));
    let stats = RenderStats {
        requests: 12,
        robots_blocked: 2,
        ..RenderStats::default()
    };
    let r = run_with(&html, &html, stats);
    assert_eq!(r.findings, vec![CheckId::RenderResourcesBlocked]);
    assert_eq!(r.stats, stats);
}

#[test]
fn the_mask_round_trips_and_ignores_other_checks() {
    let all = CheckId::RENDER.to_vec();
    assert_eq!(findings_mask(&all), 0xff);
    assert_eq!(findings_from_mask(0xff), all);
    let some = vec![CheckId::RenderH1Changed, CheckId::RenderEmptyShell];
    assert_eq!(findings_mask(&some), 0b0100_0010);
    assert_eq!(findings_from_mask(findings_mask(&some)), some);
    assert_eq!(findings_mask(&[CheckId::TitleMissing]), 0);
    assert!(findings_from_mask(0).is_empty());
}

#[test]
fn the_result_reads_back_from_its_json() {
    let raw = include_str!("../../crawler/tests/fixtures/content/shell_vue_cli.html");
    let rendered = page(HEAD, &format!("<h1>Hi</h1><p>{}</p>", words(120)));
    let r = run(raw, &rendered);
    let back: RenderResult = serde_json::from_value(r.to_json()).unwrap();
    assert_eq!(back, r);
}

/// A hostile page: every value as long as it can be, in four-byte characters and characters
/// JSON escapes, and hundreds of long links only after rendering.
#[test]
fn a_hostile_page_stays_under_the_stored_size() {
    let long = "\u{1F600}\"\\<>&".repeat(5_000);
    let long_path = format!("/{}", "a%22b\u{1F600}".repeat(100));
    let head = format!(
        "<title>{long}</title><link rel=\"canonical\" href=\"{long_path}\"><meta name=\"robots\" content=\"{long}\">"
    );
    let raw = page(&head, &format!("<h1>{long}</h1>"));
    let rendered = page(
        &head.replace("<title>", "<title>x"),
        &format!(
            "<h1>y{long}</h1>{}",
            links((0..500).map(|i| format!("{long_path}{i}")))
        ),
    );
    let r = run(&raw, &rendered);
    assert_eq!(r.js_only_links, 500);
    assert_eq!(r.js_only_samples.len(), MAX_JS_ONLY_SAMPLES);
    assert!(
        r.js_only_samples
            .iter()
            .all(|s| s.chars().count() <= MAX_SAMPLE_CHARS)
    );
    for side in [&r.raw, &r.rendered] {
        for t in [&side.title, &side.h1, &side.robots] {
            assert!(t.as_ref().unwrap().chars().count() <= MAX_TEXT_CHARS);
        }
        assert!(side.canonical.as_ref().unwrap().chars().count() <= MAX_URL_CHARS);
    }
    // The caps alone keep it under the column's limit; `to_json` never has to cut further.
    let plain = serde_json::to_vec(&r).unwrap().len();
    assert!(plain <= MAX_RESULT_BYTES, "{plain} bytes");
    let stored = serde_json::to_vec(&r.to_json()).unwrap().len();
    assert_eq!(stored, plain);
}

#[test]
fn to_json_cuts_a_result_that_is_still_too_big() {
    let html = page("", "");
    let mut r = run(&html, &html);
    let big = "\u{1F600}".repeat(MAX_RESULT_BYTES);
    r.raw.title = Some(big.clone());
    r.rendered.h1 = Some(big);
    r.js_only_samples = vec!["https://example.com/x".to_owned(); 20];
    let stored = r.to_json();
    assert!(serde_json::to_vec(&stored).unwrap().len() <= MAX_RESULT_BYTES);
    let back: RenderResult = serde_json::from_value(stored).unwrap();
    assert!(back.js_only_samples.is_empty());
}
