//! The accessibility reading of the raw HTML: each count with pages that should and should not
//! raise it.

use codoseo_core::Url;
use codoseo_core::page::{A11yCounts, MAX_A11Y_COUNT, MAX_A11Y_EXAMPLES};
use codoseo_crawler::extract::{Extractor, extract};

fn a11y(html: &str) -> A11yCounts {
    let url = Url::parse("https://northwind.test/page").unwrap();
    extract(&url, Some("text/html"), html.as_bytes())
        .fields
        .a11y
}

/// A page with a language and nothing else wrong, around `body`.
fn body(body: &str) -> A11yCounts {
    a11y(&format!(
        "<!doctype html><html lang=\"en\"><head><title>T</title></head><body>{body}</body></html>"
    ))
}

#[test]
fn a_clean_page_has_nothing() {
    let c = body(
        r#"<a href="/">Home</a><button>Go</button><label>Name <input name=n></label>
           <iframe src="/map" title="Map"></iframe>"#,
    );
    assert!(c.is_empty(), "{c:?}");
}

#[test]
fn page_language() {
    assert!(a11y("<html><body>Hi</body></html>").lang_missing);
    assert!(a11y("<html lang=\"\"><body>Hi</body></html>").lang_missing);
    assert!(a11y("<html lang=\"  \"><body>Hi</body></html>").lang_missing);
    // No <html> tag at all: the browser's has no language either.
    assert!(a11y("<p>Hi</p>").lang_missing);
    assert!(!a11y("<html lang=\"en-GB\"><body>Hi</body></html>").lang_missing);
    assert!(!a11y("<html xml:lang=\"fr\"><body>Hi</body></html>").lang_missing);
}

#[test]
fn zoom_blocked_by_the_viewport() {
    let page = |content: &str| {
        a11y(&format!(
            "<html lang=en><head><meta name=\"viewport\" content=\"{content}\"></head></html>"
        ))
    };
    assert!(page("width=device-width, initial-scale=1, user-scalable=no").zoom_disabled);
    assert!(page("width=device-width, maximum-scale=1").zoom_disabled);
    assert!(page("width=device-width,maximum-scale=1.0,user-scalable=0").zoom_disabled);
    assert!(!page("width=device-width, initial-scale=1").zoom_disabled);
    assert!(!page("width=device-width, maximum-scale=5").zoom_disabled);
    let c = page("user-scalable=no");
    assert_eq!(c.examples.len(), 1);
    assert_eq!(c.examples[0].check, "a11y_zoom_disabled");
    assert!(c.examples[0].html.starts_with("<meta"), "{:?}", c.examples);
}

#[test]
fn form_fields_without_a_label() {
    // Each of these has a label of some kind.
    let labelled = body(
        r#"<label for="email">Email</label><input id="email" type="email">
           <input id="later" type="text"><label for="later">Later</label>
           <label>Wrapped <select><option>1</option></select></label>
           <input aria-label="Search" type="search">
           <span id="pl">Phone</span><input aria-labelledby="pl" type="tel">
           <textarea title="Message"></textarea>
           <input type="hidden" name="csrf"><input type="submit"><input type="reset">
           <input type="button" value="Go"><input type="image" src="/go.png" alt="Go">"#,
    );
    assert_eq!(labelled.unlabelled_fields, 0, "{labelled:?}");
    assert_eq!(labelled.unnamed_buttons, 0, "{labelled:?}");

    // A placeholder is not a label, and neither is a label for another field.
    let unlabelled = body(
        r#"<input type="text" placeholder="Your name">
           <input id="mail" type="email"><label for="other">Other</label>
           <select name="size"><option>S</option></select>
           <textarea name="msg"></textarea>
           <input type="checkbox" name="agree">"#,
    );
    assert_eq!(unlabelled.unlabelled_fields, 5, "{unlabelled:?}");
    assert_eq!(
        unlabelled
            .examples
            .iter()
            .filter(|e| e.check == "a11y_field_unlabelled")
            .count(),
        2
    );
}

#[test]
fn hidden_fields_are_left_alone() {
    let c = body(
        r#"<input type="text" hidden>
           <input type="text" style="display: none">
           <div aria-hidden="true" style="position:absolute;left:-5000px"><input type="text" name="b_honeypot"></div>
           <div hidden><select><option>x</option></select></div>
           <template><input type="text"></template>
           <noscript><input type="text"></noscript>"#,
    );
    assert_eq!(c.unlabelled_fields, 0, "{c:?}");
}

#[test]
fn links_without_a_name() {
    let named = body(
        r#"<a href="/a">Text</a>
           <a href="/b" aria-label="Cart"><svg viewBox="0 0 1 1"></svg></a>
           <a href="/c"><img src="/logo.png" alt="Northwind"></a>
           <a href="/d" title="Help"><i class="icon"></i></a>
           <a href="/e"><span class="sr-only">Twitter</span><svg></svg></a>
           <a href="/f"><svg role="img" aria-label="Facebook"></svg></a>
           <a href="/g"><svg><title>Close</title></svg></a>
           <a href="/h"><span><b>Deep</b></span></a>"#,
    );
    assert_eq!(named.unnamed_links, 0, "{named:?}");

    let unnamed = body(
        r#"<a href="/x"></a>
           <a href="/y"><img src="/logo.png" alt=""></a>
           <a href="/z"><img src="/logo.png"></a>
           <a href="/w"><i class="fa fa-twitter"></i></a>
           <a href="/v">&nbsp;</a>
           <a href="/u"><span aria-hidden="true">Gone</span></a>"#,
    );
    assert_eq!(unnamed.unnamed_links, 6, "{unnamed:?}");
    let ex: Vec<&str> = unnamed
        .examples
        .iter()
        .filter(|e| e.check == "a11y_link_unnamed")
        .map(|e| e.html.as_str())
        .collect();
    assert_eq!(ex, ["<a href=\"/x\">", "<a href=\"/y\">"]);
}

#[test]
fn hidden_links_and_anchors_without_href_are_left_alone() {
    let c = body(
        r#"<a name="top"></a><a id="section"></a>
           <a href="/skip" aria-hidden="true" tabindex="-1"></a>
           <div hidden><a href="/x"></a></div>
           <template><a href="/t"></a></template>"#,
    );
    assert_eq!(c.unnamed_links, 0, "{c:?}");
}

#[test]
fn an_unclosed_link_ends_at_the_next_one() {
    let c = body(r#"<a href="/a"><a href="/b">B</a>"#);
    assert_eq!(c.unnamed_links, 1, "{c:?}");
}

#[test]
fn buttons_without_a_name() {
    let named = body(
        r#"<button>Send</button><button aria-label="Close">×</button>
           <button title="Menu"><svg></svg></button>
           <button><img src="/x.png" alt="Search"></button>
           <input type="submit"><input type="button" value="Go">
           <input type="image" src="/go.png" alt="Go">
           <input type="button" aria-label="Play">"#,
    );
    assert_eq!(named.unnamed_buttons, 0, "{named:?}");
    let unnamed = body(
        r#"<button></button><button><svg></svg></button>
           <button><i class="icon-menu"></i></button>
           <input type="button"><input type="image" src="/go.png">"#,
    );
    assert_eq!(unnamed.unnamed_buttons, 5, "{unnamed:?}");
}

#[test]
fn iframes_without_a_title() {
    let c = body(
        r#"<iframe src="/a"></iframe>
           <iframe src="/b" title="  "></iframe>
           <iframe src="/c" title="Video"></iframe>
           <iframe src="/d" aria-label="Map"></iframe>
           <iframe src="/e" aria-hidden="true"></iframe>
           <iframe src="/f" width="0" height="0" style="display:none"></iframe>
           <iframe src="/g" width="1" height="1"></iframe>
           <iframe src="/h" hidden></iframe>"#,
    );
    assert_eq!(c.untitled_iframes, 2, "{c:?}");
}

#[test]
fn references_to_a_duplicated_id() {
    let c = body(
        r#"<label for="q">Search</label><input id="q"><input id="q">
           <span id="hint">One</span><span id="hint">Two</span>
           <input id="a" aria-describedby="hint unique"><span id="unique">U</span>
           <button aria-labelledby="solo">x</button><span id="solo">Solo</span>"#,
    );
    // `for="q"` and the `hint` in `aria-describedby`.
    assert_eq!(c.duplicate_id_refs, 2, "{c:?}");
    // Duplicated ids nothing points at are not this check's business.
    let c = body(r#"<div id="x"></div><div id="x"></div><svg><g id="x"></g></svg>"#);
    assert_eq!(c.duplicate_id_refs, 0, "{c:?}");
}

#[test]
fn positive_tabindex() {
    let c = body(
        r#"<div tabindex="0">ok</div><div tabindex="-1">ok</div>
           <a href="/a" tabindex="1">A</a><input aria-label="x" tabindex=" 3 ">
           <div tabindex="x">ok</div>"#,
    );
    assert_eq!(c.positive_tabindex, 2, "{c:?}");
}

#[test]
fn invalid_roles() {
    let c = body(
        r#"<div role="navigation">ok</div><div role="none presentation">ok</div>
           <div role="Button">ok</div><div role="doc-chapter">ok</div>
           <div role="">ok</div><div role="foo button">fallback ok</div>
           <div role="nav">bad</div><div role="widget">abstract</div>
           <div role="link-button">bad</div>"#,
    );
    assert_eq!(c.invalid_roles, 3, "{c:?}");
}

#[test]
fn counts_and_examples_are_capped() {
    let many = "<a href=\"/x\"></a>".repeat(usize::from(MAX_A11Y_COUNT) + 50);
    let c = body(&format!(
        "{many}{}",
        "<div role=\"bogus\"></div>".repeat(20)
    ));
    assert_eq!(c.unnamed_links, MAX_A11Y_COUNT);
    assert_eq!(c.invalid_roles, 20);
    assert!(c.examples.len() <= MAX_A11Y_EXAMPLES);
    assert_eq!(
        c.examples
            .iter()
            .filter(|e| e.check == "a11y_link_unnamed")
            .count(),
        2
    );
    let long = format!("<a href=\"/{}\"></a>", "x".repeat(500));
    let c = body(&long);
    assert!(c.examples[0].html.chars().count() <= 160);
}

#[test]
fn the_same_counts_however_the_page_is_chunked() {
    let html = r#"<!doctype html><html><head><meta name=viewport content="maximum-scale=1"></head>
        <body><a href="/x"><img src="/y.png"></a><input type="text" id="f"><label for="f">F</label>
        <button></button><iframe src="/z"></iframe><div role="bogus" tabindex="2"></div></body></html>"#;
    let url = Url::parse("https://northwind.test/page").unwrap();
    let whole = extract(&url, Some("text/html"), html.as_bytes())
        .fields
        .a11y;
    for size in [1, 7, 64] {
        let mut e = Extractor::new(&url, Some("text/html"));
        for chunk in html.as_bytes().chunks(size) {
            e.write(chunk);
        }
        assert_eq!(e.finish().fields.a11y, whole, "chunks of {size}");
    }
    assert!(whole.lang_missing && whole.zoom_disabled);
    assert_eq!(
        (
            whole.unnamed_links,
            whole.unlabelled_fields,
            whole.unnamed_buttons,
            whole.untitled_iframes,
            whole.invalid_roles,
            whole.positive_tabindex
        ),
        (1, 0, 1, 1, 1, 1)
    );
}
