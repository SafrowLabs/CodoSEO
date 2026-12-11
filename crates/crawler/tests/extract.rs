use codoseo_core::Url;
use codoseo_core::page::{JsonLdStatus, MountPoint, PageFlags, RawSignals};
use codoseo_crawler::extract::{Extracted, Extractor, extract};

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(format!(
        "{}/tests/fixtures/{name}",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap()
}

fn page(url: &str) -> Url {
    Url::parse(url).unwrap()
}

fn extract_at(name: &str, url: &str, content_type: Option<&str>) -> Extracted {
    extract(&page(url), content_type, &fixture(name))
}

fn extract_file(name: &str) -> Extracted {
    extract_at(name, "https://northwind.test/tents", Some("text/html"))
}

fn extract_chunked(name: &str, size: usize) -> Extracted {
    let mut e = Extractor::new(&page("https://northwind.test/tents"), Some("text/html"));
    for chunk in fixture(name).chunks(size) {
        e.write(chunk);
    }
    e.finish()
}

#[test]
fn basic_page_snapshot() {
    insta::assert_yaml_snapshot!(extract_file("basic.html"));
}

#[test]
fn basic_page_fields() {
    let e = extract_file("basic.html");
    let f = &e.fields;
    assert_eq!(f.title.as_deref(), Some("Tents & Shelters | Northwind"));
    assert_eq!(f.title_count, 1);
    assert_eq!(
        f.meta_description.as_deref(),
        Some("Backpacking tents & tarps.")
    );
    assert_eq!(
        f.canonical.as_ref().map(Url::as_str),
        Some("https://northwind.test/tents")
    );
    assert_eq!(
        f.hreflang,
        vec![("de".to_owned(), page("https://northwind.test/de/zelte"))]
    );
    assert_eq!(f.h1, vec!["Tents & Shelters"]);
    assert_eq!(f.h2, vec!["Two person", "Family"]);
    assert_eq!(
        f.word_count, 16,
        "script, style and title text are not counted"
    );
    assert_ne!(f.content_hash, 0);
    let links: Vec<(&str, &str)> = e
        .links
        .iter()
        .map(|l| (l.url.as_str(), l.anchor.as_str()))
        .collect();
    assert_eq!(
        links,
        vec![
            ("https://northwind.test/tents/ridgeline-2p", "Ridgeline 2P"),
            ("https://other.test/x", "Partner"),
        ]
    );
}

#[test]
fn collects_robots_meta_case_insensitively() {
    let f = extract_file("noindex.html").fields;
    assert_eq!(f.meta_robots.as_deref(), Some("noindex, follow, nosnippet"));
    assert_eq!(f.x_robots_tag, None, "headers are the crawler's job");
}

#[test]
fn resolves_a_relative_canonical() {
    let f = extract_at("canonical_relative.html", "https://ex.test/a/b/page", None).fields;
    assert_eq!(
        f.canonical.unwrap().as_str(),
        "https://ex.test/a/shop/item?id=1"
    );
}

#[test]
fn keeps_every_h1_and_ignores_svg_titles() {
    let f = extract_file("multi_h1.html").fields;
    assert_eq!(f.h1, vec!["One", "Two"]);
    assert_eq!(f.title.as_deref(), Some("Real"));
    assert_eq!(f.title_count, 1);
}

#[test]
fn checks_json_ld_blocks() {
    assert_eq!(
        extract_file("jsonld_valid.html").fields.jsonld,
        JsonLdStatus::Valid(2)
    );
    assert_eq!(
        extract_file("jsonld_invalid.html").fields.jsonld,
        JsonLdStatus::Invalid
    );
    assert_eq!(
        extract_file("basic.html").fields.jsonld,
        JsonLdStatus::Absent
    );
}

#[test]
fn reads_open_graph_tags() {
    let og = extract_file("og.html").fields.og;
    assert_eq!(og.title.as_deref(), Some("OG Title"));
    assert_eq!(og.description.as_deref(), Some("OG desc"));
    assert_eq!(og.image.as_deref(), Some("https://img.test/a.jpg"));
}

#[test]
fn counts_images_without_alt_but_not_empty_alt() {
    assert_eq!(extract_file("img_alt.html").fields.images_missing_alt, 2);
}

#[test]
fn counts_http_resources_on_https_pages() {
    assert_eq!(extract_file("mixed_content.html").fields.mixed_content, 3);
    let on_http = extract_at("mixed_content.html", "http://northwind.test/", None);
    assert_eq!(on_http.fields.mixed_content, 0);
}

#[test]
fn records_nofollow() {
    let flags: Vec<bool> = extract_file("nofollow.html")
        .links
        .iter()
        .map(|l| l.nofollow)
        .collect();
    assert_eq!(flags, vec![true, true, false]);
}

#[test]
fn resolves_everything_against_the_first_base_href() {
    let e = extract_file("base_href.html");
    assert_eq!(
        e.fields.canonical.unwrap().as_str(),
        "https://cdn.test/docs/page"
    );
    assert_eq!(e.links[0].url.as_str(), "https://cdn.test/docs/intro");
}

#[test]
fn leaves_out_cloudflare_email_protection_links() {
    let html = br#"<a href="/cdn-cgi/l/email-protection#e4878b8a90858790a4818a8a8b">Email us</a>
        <a href="https://e.test/cdn-cgi/l/email-protection">mail</a>
        <a href="mailto:hi@e.test">mail</a>
        <a href="/contact">Contact</a>
        <a href="/docs/cdn-cgi/guide">Guide</a>"#;
    let e = extract(&page("https://e.test/a"), Some("text/html"), html);
    let urls: Vec<&str> = e.links.iter().map(|l| l.url.as_str()).collect();
    assert_eq!(
        urls,
        vec![
            "https://e.test/contact",
            "https://e.test/docs/cdn-cgi/guide"
        ]
    );
}

// Review focus 1: legacy encodings and broken markup.

#[test]
fn decodes_windows_1252_from_the_meta_tag() {
    let f = extract_file("win1252.html").fields;
    assert_eq!(f.title.as_deref(), Some("Café café"));
}

#[test]
fn header_charset_wins() {
    let f = extract_at(
        "win1252_no_meta.html",
        "https://e.test/",
        Some("text/html; charset=windows-1252"),
    )
    .fields;
    assert_eq!(f.title.as_deref(), Some("Café"));
}

#[test]
fn decodes_shift_jis() {
    assert_eq!(
        extract_file("shift_jis.html").fields.title.as_deref(),
        Some("日本語のページ")
    );
}

#[test]
fn strips_a_utf8_bom() {
    assert_eq!(
        extract_file("bom_utf8.html").fields.title.as_deref(),
        Some("BOM page")
    );
}

#[test]
fn transcodes_utf16() {
    let e = extract_file("utf16le.html");
    assert_eq!(e.fields.title.as_deref(), Some("Wide page"));
    assert_eq!(e.links[0].url.as_str(), "https://northwind.test/w");
}

#[test]
fn keeps_the_first_of_two_titles() {
    let f = extract_file("two_titles.html").fields;
    assert_eq!(f.title.as_deref(), Some("First"));
    assert_eq!(f.title_count, 2);
}

#[test]
fn copes_with_missing_closing_tags() {
    let f = extract_file("no_head_close.html").fields;
    assert_eq!(f.title.as_deref(), Some("Open"));
    assert_eq!(f.meta_description.as_deref(), Some("Still found"));
}

#[test]
fn chunk_boundaries_do_not_change_the_result() {
    let whole = extract_file("basic.html");
    assert_eq!(extract_chunked("basic.html", 1), whole);
    assert_eq!(extract_chunked("basic.html", 7), whole);
}

#[test]
fn never_panics_on_binary_garbage() {
    let garbage: Vec<u8> = (0..20_000u32).map(|i| (i * 31 % 256) as u8).collect();
    let e = extract(&page("https://e.test/"), Some("text/html"), &garbage);
    assert!(e.fields.title.is_none());
}

// Fixes from the M1 review.

fn extract_html(html: &str) -> Extracted {
    extract(
        &page("https://northwind.test/"),
        Some("text/html"),
        html.as_bytes(),
    )
}

#[test]
fn attribute_urls_keep_legacy_entity_lookalikes() {
    let e = extract_html(
        r#"<link rel="canonical" href="/s?q=tent&region=us&section=2"><a href="/p?a=1&copy=2&amp;b=3&not=4">x</a>"#,
    );
    assert_eq!(
        e.fields.canonical.unwrap().as_str(),
        "https://northwind.test/s?q=tent&region=us&section=2"
    );
    assert_eq!(
        e.links[0].url.as_str(),
        "https://northwind.test/p?a=1&copy=2&b=3&not=4"
    );
}

#[test]
fn oversized_json_ld_is_reported_as_too_large() {
    let html = format!(
        r#"<script type="application/ld+json">[{}[]]</script>"#,
        "[],".repeat(400_000)
    );
    assert_eq!(extract_html(&html).fields.jsonld, JsonLdStatus::TooLarge);
}

#[test]
fn finds_a_meta_charset_after_the_title() {
    let mut html = b"<html><head><title>Caf".to_vec();
    html.push(0xE9);
    html.extend_from_slice(b"</title><meta charset=\"windows-1252\"></head><body></body></html>");
    let whole = extract(&page("https://e.test/"), None, &html);
    assert_eq!(whole.fields.title.as_deref(), Some("Café"));
    let mut chunked = Extractor::new(&page("https://e.test/"), None);
    for b in &html {
        chunked.write(std::slice::from_ref(b));
    }
    assert_eq!(chunked.finish(), whole);
}

#[test]
fn heading_and_link_text_keep_word_breaks() {
    let e = extract_html(
        r#"<h1>Tents<br>Shelters</h1><a href="/r"><h3>Ridgeline 2P</h3><p>Light tent</p></a><h1>A<h2>B</h2>"#,
    );
    assert_eq!(e.fields.h1, vec!["Tents Shelters", "A"]);
    assert_eq!(e.fields.h2, vec!["B"]);
    assert_eq!(e.links[0].anchor, "Ridgeline 2P Light tent");
}

// AI answer-engine markup (GA.3).

#[test]
fn ai_meta_snapshot() {
    insta::assert_yaml_snapshot!(extract_file("ai_meta.html").fields.ai);
}

#[test]
fn collects_bot_named_metas_and_tdm() {
    let ai = extract_file("ai_meta.html").fields.ai;
    assert_eq!(
        ai.bot_meta,
        vec![
            (
                "googlebot".to_owned(),
                "noarchive, max-snippet: 50".to_owned()
            ),
            ("bingbot".to_owned(), "nosnippet".to_owned()),
            ("oai-searchbot".to_owned(), "noindex".to_owned()),
            ("claude-searchbot".to_owned(), "noindex".to_owned()),
        ],
        "plain robots and unrelated metas are not bot metas"
    );
    assert_eq!(ai.tdm_reservation.as_deref(), Some("1"));
    assert_eq!(
        ai.tdm_policy.as_deref(),
        Some("https://northwind.test/tdm-policy.json")
    );
}

#[test]
fn nested_data_nosnippet_counts_each_word_once() {
    let e = extract_file("ai_meta.html");
    // "Two nested words here" and "hidden"; the script text is not visible text.
    assert_eq!(e.fields.ai.nosnippet_words, 5);
    // 5 open words, the 4 in the first block, then "Open again hidden".
    assert_eq!(e.fields.word_count, 5 + 4 + 3);
}

#[test]
fn bot_meta_is_capped_and_empty_without_markup() {
    let metas: String = (0..40)
        .map(|i| format!(r#"<meta name="googlebot" content="max-snippet:{i}">"#))
        .collect();
    let e = extract_html(&format!("<head>{metas}</head><body>x</body>"));
    assert_eq!(e.fields.ai.bot_meta.len(), 16);
    assert!(extract_html("<p>plain</p>").fields.ai.is_empty());
}

#[test]
fn data_nosnippet_edge_cases_never_stick() {
    let n = |html: &str| extract_html(html).fields.ai.nosnippet_words;
    // Void elements have no content.
    assert_eq!(n(r#"<img data-nosnippet src="a.png"> after one"#), 0);
    assert_eq!(n(r#"<br data-nosnippet>one two"#), 0);
    // Self-closing and empty attribute forms.
    assert_eq!(n(r#"<div data-nosnippet>a b</div> c d e"#), 2);
    assert_eq!(n(r#"<div data-nosnippet="">a b</div> c d e"#), 2);
    assert_eq!(n(r#"<DIV DATA-NOSNIPPET>a b</DIV> c"#), 2);
    // Words glued across the boundary stay separate counts.
    assert_eq!(n(r#"x<span data-nosnippet>y</span>z"#), 1);
    // Style and script inside are ignored.
    assert_eq!(n(r#"<div data-nosnippet>a<style>b c d</style> e</div>"#), 2);
    // Broken markup: missing end tags, stray end tags and unclosed elements must not panic.
    // An unclosed element runs to the end of the document, like the browser's tree would.
    assert_eq!(n(r#"<div data-nosnippet>a b"#), 2);
    assert_eq!(n(r#"</div></div><div data-nosnippet>a</div></div> b c"#), 1);
    // Only span, div and section count (Google's list): they need end tags, so an unclosed
    // `<p>` or `<li>` can't mark the rest of the page.
    assert_eq!(n("<ul><li data-nosnippet>a<li>b</ul> c d"), 0);
    assert_eq!(n("<p data-nosnippet>a<p>b c<div>d</div> e"), 0);
    assert_eq!(n(r#"<p>Open again <b data-nosnippet>hidden</b></p>"#), 0);
    // Never past the element's parent.
    assert_eq!(n("<div><div data-nosnippet>a</div></div> b c"), 1);
}

// Raw-HTML signals for SPA-shell detection (B2.2).

#[test]
fn a_create_react_app_shell_has_an_empty_mount_and_a_noscript_notice() {
    let f = extract_file("cra_shell.html").fields;
    assert_eq!(f.word_count, 0, "the noscript notice is not visible text");
    assert_eq!(
        f.raw,
        RawSignals {
            main_words: 0,
            script_bytes: 0,
            scripts_external: 1,
            mount: Some(MountPoint::Root),
            mount_empty: true,
            noscript_js: true,
        }
    );
}

#[test]
fn a_server_rendered_next_page_has_a_filled_mount_and_a_big_data_script() {
    let f = extract_file("next_ssr.html").fields;
    let raw = f.raw;
    assert_eq!(raw.mount, Some(MountPoint::Next));
    assert!(!raw.mount_empty);
    assert!(
        !raw.noscript_js,
        "an empty `<noscript data-n-css>` says nothing"
    );
    // polyfills, five chunks and the two manifests.
    assert_eq!(raw.scripts_external, 8);
    // Only `__NEXT_DATA__` is inline.
    assert_eq!(raw.script_bytes, 3984);
    // The nav and footer links are outside `<main>`.
    assert!(raw.main_words > 50, "{raw:?}");
    assert_eq!(f.word_count - raw.main_words, 4, "{raw:?}");
}

#[test]
fn a_tag_manager_noscript_iframe_is_not_a_javascript_notice() {
    let raw = extract_file("gtm_noscript.html").fields.raw;
    assert!(!raw.noscript_js);
    assert_eq!(raw.mount, None);
    assert!(!raw.mount_empty);
    assert_eq!(raw.scripts_external, 0);
    assert!(raw.script_bytes > 300, "{raw:?}");
    assert_eq!(raw.main_words, 9, "Spring sale, then seven words");
}

#[test]
fn raw_signals_do_not_depend_on_chunk_boundaries() {
    for name in ["cra_shell.html", "next_ssr.html", "gtm_noscript.html"] {
        for size in [1, 7, 64] {
            assert_eq!(
                extract_chunked(name, size).fields.raw,
                extract_file(name).fields.raw,
                "{name} in {size}-byte chunks"
            );
        }
    }
}

#[test]
fn noscript_notices_match_ignoring_case_and_markup() {
    let js = |html: &str| extract_html(html).fields.raw.noscript_js;
    // Vue CLI's template, with markup inside (lol_html reads noscript as raw text).
    assert!(js(
        "<noscript><strong>We're sorry but Shop doesn't work properly without \
         JavaScript enabled. Please enable it to continue.</strong></noscript>"
    ));
    // Angular's.
    assert!(js(
        "<noscript>Please enable JavaScript to continue using this application.</noscript>"
    ));
    assert!(js("<NOSCRIPT>This site REQUIRES\n  JavaScript.</NOSCRIPT>"));
    assert!(js(
        "<noscript>JavaScript is disabled in your browser.</noscript>"
    ));
    assert!(js("<noscript>Turn on JavaScript to see prices.</noscript>"));
    assert!(js(
        "<noscript><p>JavaScript must be enabled.</p></noscript>"
    ));
    // A tag's attributes are not text.
    assert!(!js(
        r#"<noscript><img alt="please enable javascript" src="/px.gif"></noscript>"#
    ));
    // AMP's boilerplate style, a tracking pixel, and no notice at all.
    assert!(!js(
        "<noscript><style amp-boilerplate>body{-webkit-animation:none;animation:none}</style></noscript>"
    ));
    assert!(!js(
        r#"<noscript><img height="1" width="1" src="https://www.facebook.com/tr?id=1&ev=PageView&noscript=1"/></noscript>"#
    ));
    assert!(
        !js("<p>Please enable JavaScript.</p>"),
        "only inside noscript"
    );
    // Only the first 256 bytes of a block are read.
    let long = format!(
        "<noscript>{} enable JavaScript</noscript>",
        "padding ".repeat(40)
    );
    assert!(!js(&long));
    // Each block is read on its own.
    assert!(js(&format!(
        "<noscript>{}</noscript><noscript>Enable JavaScript</noscript>",
        "padding ".repeat(40)
    )));
}

#[test]
fn mount_points_are_empty_only_without_children_or_text() {
    let raw = |html: &str| extract_html(html).fields.raw;
    let mount = |html: &str| {
        let r = raw(html);
        (r.mount, r.mount_empty)
    };
    assert_eq!(
        mount("<body><app-root></app-root></body>"),
        (Some(MountPoint::AppRoot), true)
    );
    assert_eq!(
        mount("<div id=\"app\">\n  \n</div><p>after</p>"),
        (Some(MountPoint::App), true)
    );
    assert_eq!(
        mount(r#"<div id="__nuxt"><!-- spa --></div>"#),
        (Some(MountPoint::Nuxt), true)
    );
    assert_eq!(
        mount(r#"<div id="___gatsby"><div id="gatsby-focus-wrapper"></div></div>"#),
        (Some(MountPoint::Gatsby), false),
        "a child element fills it"
    );
    assert_eq!(
        mount(r#"<div id="q-app">Loading</div>"#),
        (Some(MountPoint::QApp), false)
    );
    assert_eq!(
        mount(r#"<div id="svelte"><img src="/hero.jpg"></div>"#),
        (Some(MountPoint::Svelte), false)
    );
    // The first mount point is the one reported.
    assert_eq!(
        mount(r#"<div id="root"><div id="app"></div></div>"#),
        (Some(MountPoint::Root), false)
    );
    assert_eq!(mount(r#"<div id="main"></div>"#), (None, false));
}

#[test]
fn void_and_svg_elements_are_not_mount_points() {
    let mount = |html: &str| {
        let r = extract_html(html).fields.raw;
        (r.mount, r.mount_empty)
    };
    assert_eq!(
        mount(r#"<link id="app" rel="stylesheet" href="/a.css"><p>Hello</p>"#),
        (None, false)
    );
    assert_eq!(
        mount(r#"<img id="root" src="/logo.png"><p>Hello</p>"#),
        (None, false)
    );
    assert_eq!(
        mount(r#"<svg><symbol id="app" viewBox="0 0 1 1"/></svg><p>Hello</p>"#),
        (None, false)
    );
    assert_eq!(
        mount(r#"<svg><g id="root"></g></svg><p>Hello</p>"#),
        (None, false),
        "SVG content is not an app container"
    );
    // A skipped match does not hide the real mount point after it.
    assert_eq!(
        mount(r#"<link id="app" rel="stylesheet" href="/a.css"><div id="root"></div>"#),
        (Some(MountPoint::Root), true)
    );
    // Containers other than div that apps mount on still count.
    assert_eq!(
        mount(r#"<main id="app"></main>"#),
        (Some(MountPoint::App), true)
    );
}

#[test]
fn inline_script_bytes_leave_out_json_ld_and_external_scripts_count_module_preloads() {
    let raw = extract_html(
        r#"<link rel="modulepreload" href="/c.js"><link rel="preload" as="script" href="/d.js"><script>var a=1;</script><script src="/a.js"></script><script type="module" src="/b.js"></script><script type="application/ld+json">{"@type":"Thing"}</script><script type="application/json">{"x":1}</script>"#,
    )
    .fields
    .raw;
    assert_eq!(raw.script_bytes, "var a=1;".len() as u32 + 7);
    // Two `<script src>` and one modulepreload; a plain preload is only a hint.
    assert_eq!(raw.scripts_external, 3);
}

#[test]
fn main_words_count_main_article_and_role_main_once() {
    let words = |html: &str| extract_html(html).fields.raw.main_words;
    assert_eq!(
        words("<nav>a b</nav><main>c d <article>e f</article></main>"),
        4
    );
    assert_eq!(
        words(r#"<div role="main">one two three</div><p>four</p>"#),
        3
    );
    assert_eq!(words("<article>x<script>y z</script></article>"), 1);
    assert_eq!(words("<p>no landmark at all</p>"), 0);
}

fn flags_of(html: &str) -> PageFlags {
    flags_at("https://e.test/a", html)
}

fn flags_at(url: &str, html: &str) -> PageFlags {
    extract(&page(url), Some("text/html"), html.as_bytes())
        .fields
        .flags
}

/// The flags for the markup only, the header policies aside.
fn markup(f: PageFlags) -> PageFlags {
    let mut f = f;
    f.remove(PageFlags::NO_CSP);
    f.remove(PageFlags::NO_REFERRER_POLICY);
    f
}

#[test]
fn a_clean_page_has_no_markup_flags() {
    let html = r#"<!doctype html><html><head><title>T</title>
        <meta name="description" content="D"><link rel="stylesheet" href="/s.css">
        <meta name="twitter:card" content="summary_large_image">
        <script src="https://cdn.e.test/a.js"></script></head>
        <body><h1>One</h1><h2>Two</h2><h3>Three</h3><h2>Four</h2>
        <a href="https://other.test/" target="_blank" rel="noopener">o</a>
        <a href="/same" target="_blank">same site</a>
        <form action="/search"><input name="q"></form></body></html>"#;
    assert_eq!(markup(flags_of(html)), PageFlags::EMPTY);
}

#[test]
fn csp_and_referrer_policy_metas_count() {
    let none = flags_of("<title>T</title>");
    assert!(none.contains(PageFlags::NO_CSP) && none.contains(PageFlags::NO_REFERRER_POLICY));
    let both = flags_of(
        r#"<meta http-equiv="Content-Security-Policy" content="default-src 'self'">
           <meta name="referrer" content="strict-origin-when-cross-origin"><title>T</title>"#,
    );
    assert!(!both.contains(PageFlags::NO_CSP) && !both.contains(PageFlags::NO_REFERRER_POLICY));
    // An empty value sets nothing.
    let empty = flags_of(r#"<meta name="referrer" content=" ">"#);
    assert!(empty.contains(PageFlags::NO_REFERRER_POLICY));
}

#[test]
fn a_second_meta_description_is_flagged() {
    let one = r#"<meta name="description" content="A"><title>T</title>"#;
    assert!(!flags_of(one).contains(PageFlags::MULTIPLE_DESCRIPTIONS));
    let two = r#"<meta name="description" content="A"><meta name="Description" content="B">"#;
    let e = extract(&page("https://e.test/a"), Some("text/html"), two.as_bytes());
    assert!(e.fields.flags.contains(PageFlags::MULTIPLE_DESCRIPTIONS));
    // The first one is still the description.
    assert_eq!(e.fields.meta_description.as_deref(), Some("A"));
}

#[test]
fn title_and_description_after_the_body_starts_are_outside_the_head() {
    // Head elements with no <head> tag, and after </head> but before anything visible, are in
    // the head as a browser builds it.
    for html in [
        r#"<title>T</title><meta name="description" content="D"><p>x</p>"#,
        r#"<html><head></head><title>T</title><meta name="description" content="D"><body>x"#,
        r#"<head><script>var a = "<div>";</script><noscript><img src="/p.gif"></noscript>
           <template><div>t</div></template><title>T</title><meta name="description" content="D">"#,
    ] {
        let f = flags_of(html);
        assert!(!f.contains(PageFlags::TITLE_OUTSIDE_HEAD), "{html}");
        assert!(!f.contains(PageFlags::DESCRIPTION_OUTSIDE_HEAD), "{html}");
    }
    // A visible element or text ends the head.
    for html in [
        r#"<head><div>banner</div><title>T</title><meta name="description" content="D"></head>"#,
        r#"<body><title>T</title><meta name="description" content="D">"#,
        r#"Hello<title>T</title><meta name="description" content="D">"#,
    ] {
        let f = flags_of(html);
        assert!(f.contains(PageFlags::TITLE_OUTSIDE_HEAD), "{html}");
        assert!(f.contains(PageFlags::DESCRIPTION_OUTSIDE_HEAD), "{html}");
    }
    // An SVG's own <title> is not the page's.
    let f = flags_of("<title>T</title><body><svg><title>icon</title></svg>");
    assert!(!f.contains(PageFlags::TITLE_OUTSIDE_HEAD));
}

#[test]
fn heading_order() {
    let out_of_order = |html: &str| flags_of(html).contains(PageFlags::HEADINGS_OUT_OF_ORDER);
    assert!(!out_of_order(
        "<h1>a</h1><h2>b</h2><h3>c</h3><h2>d</h2><h3>e</h3><h4>f</h4>"
    ));
    // Going back up any number of levels is fine.
    assert!(!out_of_order(
        "<h1>a</h1><h2>b</h2><h3>c</h3><h4>d</h4><h2>e</h2>"
    ));
    // A skipped level.
    assert!(out_of_order("<h1>a</h1><h3>b</h3>"));
    assert!(out_of_order("<h1>a</h1><h2>b</h2><h4>c</h4>"));
    // A heading before the H1.
    assert!(out_of_order("<h2>site name</h2><h1>a</h1><h2>b</h2>"));
    // No H1 at all is `h1_missing`'s business; only skips count then.
    assert!(!out_of_order("<h2>a</h2><h3>b</h3>"));
    assert!(out_of_order("<h2>a</h2><h4>b</h4>"));
    // Headings in a template are not shown.
    assert!(!out_of_order(
        "<template><h3>x</h3></template><h1>a</h1><h2>b</h2>"
    ));
    // No headings, nothing to order.
    assert!(!out_of_order("<p>text</p>"));
}

#[test]
fn heading_levels_leave_the_h1_and_h2_text_as_it_was() {
    // An H3 opened inside an unclosed H1 does not cut the H1's text short: the stored H1 (and
    // the change detection that reads it) is the same as before the outline was tracked.
    let e = extract(
        &page("https://e.test/a"),
        Some("text/html"),
        b"<h1>Big <h3>small</h3> end</h1><h2>Two</h2>",
    );
    assert_eq!(e.fields.h1, vec!["Big small end"]);
    assert_eq!(e.fields.h2, vec!["Two"]);
}

#[test]
fn insecure_forms() {
    let https = |html: &str| flags_at("https://e.test/a", html).contains(PageFlags::INSECURE_FORM);
    let http = |html: &str| flags_at("http://e.test/a", html).contains(PageFlags::INSECURE_FORM);
    assert!(!https(r#"<form action="/login" method="post"></form>"#));
    assert!(!https(
        r#"<form action="https://pay.test/"></form><form></form>"#
    ));
    assert!(https(
        r#"<form action="http://e.test/subscribe" method="post"></form>"#
    ));
    assert!(https(r#"<form action=" HTTP://e.test/x"></form>"#));
    // On an HTTP page every form sends in the clear.
    assert!(http(r#"<form action="/login"></form>"#));
    assert!(!http("<p>no form</p>"));
}

#[test]
fn unsafe_cross_origin_links() {
    let unsafe_link = |html: &str| flags_of(html).contains(PageFlags::UNSAFE_BLANK_LINK);
    assert!(unsafe_link(
        r#"<a href="https://other.test/" target="_blank">o</a>"#
    ));
    assert!(unsafe_link(
        r#"<a href="//other.test/" target="_BLANK" rel="nofollow">o</a>"#
    ));
    for safe in [
        r#"<a href="https://other.test/" target="_blank" rel="noopener">o</a>"#,
        r#"<a href="https://other.test/" target="_blank" rel="nofollow noreferrer">o</a>"#,
        r#"<a href="https://other.test/">same tab</a>"#,
        r#"<a href="/inside" target="_blank">same origin</a>"#,
        r#"<a href="https://e.test/x" target="_blank">same origin, absolute</a>"#,
        r#"<a href="mailto:a@e.test" target="_blank">mail</a>"#,
    ] {
        assert!(!unsafe_link(safe), "{safe}");
    }
}

#[test]
fn protocol_relative_addresses() {
    let rel = |html: &str| flags_of(html).contains(PageFlags::PROTOCOL_RELATIVE);
    assert!(rel(r#"<script src="//cdn.test/a.js"></script>"#));
    assert!(rel(r#"<link rel="stylesheet" href="//cdn.test/a.css">"#));
    assert!(rel(r#"<img src=" //cdn.test/a.png">"#));
    assert!(rel(r#"<a href="//other.test/">o</a>"#));
    assert!(rel(r#"<iframe src="//player.test/1"></iframe>"#));
    // dns-prefetch and preconnect only name a host; `//host` is how they are written.
    assert!(!rel(
        r#"<link rel="dns-prefetch" href="//s.w.org"><link rel="preconnect" href="//fonts.test">"#
    ));
    assert!(!rel(
        r#"<script src="/a.js"></script><a href="https://o.test/">o</a>"#
    ));
}

/// The wave 3 flags of a page whose head holds `head` (a twitter card added unless given).
fn head_flags(head: &str) -> PageFlags {
    let card = if head.contains("twitter:card") {
        ""
    } else {
        r#"<meta name="twitter:card" content="summary">"#
    };
    markup(flags_of(&format!(
        "<html><head><title>T</title>{card}{head}</head><body><p>Hi</p></body></html>"
    )))
}

#[test]
fn canonical_markup_flags() {
    let one = r#"<link rel="canonical" href="https://e.test/a">"#;
    assert_eq!(head_flags(one), PageFlags::EMPTY);
    assert_eq!(head_flags(&one.repeat(2)), PageFlags::CANONICAL_MULTIPLE);
    let two = r#"<link rel="canonical" href="https://e.test/a"><link rel="canonical" href="https://e.test/b">"#;
    assert_eq!(head_flags(two), PageFlags::CANONICAL_CONFLICTING);
    // Relative forms resolve to the same address: several tags, not a conflict.
    let same = r#"<link rel="canonical" href="/a"><link rel="canonical" href="https://e.test/a">"#;
    assert_eq!(
        head_flags(same),
        PageFlags::CANONICAL_MULTIPLE.union(PageFlags::CANONICAL_RELATIVE)
    );
    assert_eq!(
        head_flags(r#"<link rel="canonical" href="a">"#),
        PageFlags::CANONICAL_RELATIVE
    );
    // `//host/a` is left to protocol_relative_urls.
    assert!(
        !head_flags(r#"<link rel="canonical" href="//e.test/a">"#)
            .contains(PageFlags::CANONICAL_RELATIVE)
    );
    assert_eq!(
        head_flags(r#"<link rel="canonical" href="https://e.test/a#top">"#),
        PageFlags::CANONICAL_FRAGMENT
    );
    assert_eq!(
        head_flags(r#"<link rel="canonical" href="https://e.test/a#">"#),
        PageFlags::EMPTY
    );
    let e = extract(
        &page("https://e.test/a"),
        Some("text/html"),
        br#"<html><head><title>T</title></head><body><p>x</p><link rel="canonical" href="https://e.test/b"></body></html>"#,
    );
    assert!(e.fields.flags.contains(PageFlags::CANONICAL_OUTSIDE_HEAD));
    // The first canonical is still the page's canonical.
    assert_eq!(e.fields.canonical, Some(page("https://e.test/b")));
    assert!(e.head.html_canonical);
}

#[test]
fn pagination_links_are_kept_and_repeats_flagged() {
    let e = extract(
        &page("https://e.test/blog/2"),
        Some("text/html"),
        br#"<head><link rel="next" href="/blog/3"><link rel="prev" href="/blog/1"><link rel="next" href="/blog/3"></head><body><a rel="next" href="/elsewhere">n</a></body>"#,
    );
    let p = e.fields.pagination.as_deref().expect("pagination");
    assert_eq!(p.next, Some(page("https://e.test/blog/3")));
    assert_eq!(p.prev, Some(page("https://e.test/blog/1")));
    assert!(!e.fields.flags.contains(PageFlags::PAGINATION_MULTIPLE));
    assert!(
        head_flags(r#"<link rel="next" href="/2"><link rel="next" href="/3">"#)
            .contains(PageFlags::PAGINATION_MULTIPLE)
    );
    assert!(
        extract(
            &page("https://e.test/"),
            Some("text/html"),
            b"<title>T</title>"
        )
        .fields
        .pagination
        .is_none()
    );
}

#[test]
fn open_graph_and_x_card_flags() {
    let full = r#"<meta property="og:title" content="T"><meta property="og:image" content="https://e.test/i.png">
        <meta property="og:url" content="https://e.test/a"><meta property="og:type" content="website">
        <meta property="og:description" content="D">"#;
    assert_eq!(head_flags(full), PageFlags::EMPTY);
    // No Open Graph at all is og_missing's, not incomplete.
    assert_eq!(head_flags(""), PageFlags::EMPTY);
    let partial = r#"<meta property="og:title" content="T"><meta property="og:image" content="https://e.test/i.png">"#;
    assert_eq!(head_flags(partial), PageFlags::OG_INCOMPLETE);
    let twice = format!(r#"{full}<meta property="og:title" content="T2">"#);
    assert_eq!(head_flags(&twice), PageFlags::OG_DUPLICATE);
    // og:image may repeat.
    let images = format!(r#"{full}<meta property="og:image" content="https://e.test/j.png">"#);
    assert_eq!(head_flags(&images), PageFlags::EMPTY);
    for (image, insecure) in [
        ("/i.png", true),
        ("//cdn.e.test/i.png", true),
        ("http://e.test/i.png", true),
        ("HTTPS://e.test/i.png", false),
    ] {
        let html = full.replace("https://e.test/i.png", image);
        assert_eq!(
            head_flags(&html).contains(PageFlags::OG_IMAGE_INSECURE),
            insecure,
            "{image}"
        );
    }
    // On an HTTP page an http:// image is what the page itself uses.
    let http_page = format!(
        r#"<html><head><meta name="twitter:card" content="summary">{}</head></html>"#,
        full.replace("https://e.test/i.png", "http://e.test/i.png")
    );
    assert!(!flags_at("http://e.test/a", &http_page).contains(PageFlags::OG_IMAGE_INSECURE));

    assert!(markup(flags_of("<title>T</title>")).contains(PageFlags::NO_TWITTER_CARD));
    assert_eq!(
        head_flags(r#"<meta property="twitter:card" content="summary">"#),
        PageFlags::EMPTY
    );
    assert_eq!(
        head_flags(r#"<meta name="twitter:card" content="large">"#),
        PageFlags::TWITTER_CARD_INVALID
    );
    assert_eq!(
        head_flags(r#"<meta name="twitter:card" content=" Summary_Large_Image ">"#),
        PageFlags::EMPTY
    );
    let e = extract(
        &page("https://e.test/a"),
        Some("text/html"),
        br#"<html lang=" en-GB "><meta property="og:url" content="/a?x=1">"#,
    );
    assert_eq!(e.head.og_url, Some(page("https://e.test/a?x=1")));
    assert_eq!(e.head.html_lang.as_deref(), Some("en-GB"));
}

#[test]
fn meta_refresh_and_robots_placement() {
    assert_eq!(
        head_flags(r#"<meta http-equiv="refresh" content="300">"#),
        PageFlags::META_REFRESH
    );
    for to in [
        r#"0; url=https://e.test/b"#,
        r#"0;URL='/b'"#,
        r#"5, url = /b"#,
        r#"0; /b"#,
    ] {
        assert_eq!(
            head_flags(&format!(r#"<meta http-equiv="Refresh" content="{to}">"#)),
            PageFlags::META_REFRESH_REDIRECT,
            "{to}"
        );
    }
    // A refresh to the page itself reloads it.
    assert_eq!(
        head_flags(r#"<meta http-equiv="refresh" content="60; url=/a">"#),
        PageFlags::META_REFRESH
    );
    // A refresh inside <noscript> is for visitors without JavaScript only and is not read.
    assert_eq!(
        head_flags(r#"<noscript><meta http-equiv="refresh" content="0; url=/nojs"></noscript>"#),
        PageFlags::EMPTY
    );
    assert_eq!(
        head_flags(r#"<meta name="robots" content="index">"#),
        PageFlags::EMPTY
    );
    let late = markup(flags_of(
        r#"<title>T</title><meta name="twitter:card" content="summary"><p>x</p><meta name="robots" content="noindex">"#,
    ));
    assert_eq!(late, PageFlags::ROBOTS_META_OUTSIDE_HEAD);
}

/// `n` words of body text that read differently for each `seed`.
fn body_words(n: usize, seed: &str) -> String {
    (0..n)
        .map(|i| format!("{seed}{i}"))
        .collect::<Vec<_>>()
        .join(" ")
}

#[test]
fn the_fingerprint_reads_the_main_text_only() {
    let body = body_words(150, "tent");
    let page_with = |menu: &str, footer: &str| {
        format!(
            "<html><body><header><nav>{menu}</nav></header><main><p>{body}</p>\
             <aside>{menu}</aside></main><div role=\"contentinfo\">{footer}</div>\
             <footer>{footer}</footer><script>var x = '{menu}';</script></body></html>"
        )
    };
    let a = extract_html(&page_with(&body_words(80, "menu"), "Shop terms"));
    let b = extract_html(&page_with(&body_words(80, "other"), "Other footer words"));
    let a = a.fields.content_simhash.expect("150 words of main text");
    let b = b.fields.content_simhash.expect("150 words of main text");
    assert_eq!(a, b, "menus, side panels and footers are left out");

    let plain = extract_html(&format!("<p>{body}</p>"));
    assert_eq!(plain.fields.content_simhash, Some(a));
    // Text across elements reads as separate words, as the word count does.
    let split = extract_html(&format!("<p>{}</p>", body.replace(' ', "</p><p>")));
    assert_eq!(split.fields.content_simhash, Some(a));
    assert_eq!(split.fields.word_count, 150);
}

#[test]
fn a_page_with_little_main_text_has_no_fingerprint() {
    let e = extract_html(&format!(
        "<html><body><nav>{}</nav><p>{}</p></body></html>",
        body_words(300, "menu"),
        body_words(99, "tent")
    ));
    assert_eq!(e.fields.word_count, 399);
    assert_eq!(e.fields.content_simhash, None);
    assert_eq!(extract_file("basic.html").fields.content_simhash, None);
}

#[test]
fn the_fingerprint_is_the_same_however_the_page_arrives() {
    let html = format!(
        "<html><body><article><p>{}</p></article></body></html>",
        body_words(200, "w")
    );
    let whole = extract_html(&html).fields.content_simhash;
    assert!(whole.is_some());
    let mut e = Extractor::new(&page("https://northwind.test/tents"), Some("text/html"));
    for chunk in html.as_bytes().chunks(5) {
        e.write(chunk);
    }
    assert_eq!(e.finish().fields.content_simhash, whole);
}
