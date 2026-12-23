//! Pulls SEO fields out of an HTML page as it streams in, without building a DOM.
//!
//! Encoding: a BOM wins, then the `Content-Type` charset, then `<meta charset>`
//! (which lol_html switches to mid-stream), then UTF-8. Encodings that aren't
//! ASCII-compatible (UTF-16) are transcoded to UTF-8 before parsing.
//!
//! Text comes from one document-wide handler and is routed by state that the
//! element handlers keep (inside `<title>`, a heading, a link, a skipped element).
//! Malformed input never panics: a parser error just ends extraction early.
//!
//! The raw-HTML signals ([`RawSignals`]) describe the page as served, before any script runs:
//! the app mount element and whether it is empty, inline script bytes, external scripts (with
//! `modulepreload` links), a
//! `<noscript>` notice asking for JavaScript, and the words inside the main landmarks.

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::OnceLock;

use codoseo_core::output::OutboundKind;
use codoseo_core::page::{
    AiMeta, JsonLdStatus, MountPoint, OgTags, PageFields, PageFlags, Pagination, RawSignals,
};
use codoseo_core::simhash::SimHasher;
use codoseo_core::structured::ItemReport;
use codoseo_core::url::{MAX_URL_LEN, normalize, too_long, url_hash};
use encoding_rs::{Decoder, Encoding, UTF_8, UTF_16BE, UTF_16LE};
use lol_html::html_content::{Element, EndTag};
use lol_html::{AsciiCompatibleEncoding, HandlerResult, HtmlRewriter, Settings, doc_text, element};
use serde::Serialize;
use url::Url;
use xxhash_rust::xxh3::Xxh3;

use crate::a11y::A11yScan;
use crate::structured::StructuredReader;

pub const MAX_TITLE_CHARS: usize = 1_000;
pub const MAX_HEADING_CHARS: usize = 300;
const MAX_ANCHOR_CHARS: usize = 200;
pub const MAX_HEADINGS: usize = 50;
const MAX_LINKS: usize = 5_000;
/// `hreflang` alternates kept per page: more languages and regions than real sites list (the
/// largest have a hundred or so).
pub const MAX_HREFLANG: usize = 200;
/// The most address text kept in a page's `hreflang` alternates, in bytes: 150 locales at 100
/// characters each (more than the largest sites list) take 15 KB.
pub const MAX_HREFLANG_BYTES: usize = 32 * 1024;
/// The longest `hreflang` value kept, in characters (a language-region code is a few).
pub const MAX_HREFLANG_CODE: usize = 35;
/// Bot-named robots metas kept per page.
pub const MAX_BOT_META: usize = 16;
/// Robots-style meta names read besides every registry token (lower-cased).
const BOT_META_NAMES: [&str; 8] = [
    "googlebot",
    "googlebot-news",
    "bingbot",
    "msnbot",
    "applebot",
    "amazonbot",
    "amzn-searchbot",
    "codoseobot",
];
/// JSON-LD blocks bigger than this are reported as too large instead of parsed.
const MAX_JSONLD_BYTES: usize = 1024 * 1024;
/// How far to look for `<meta charset>` before parsing, as browsers do.
const PRESCAN_BYTES: usize = 1024;
/// Text read from each `<noscript>` block when looking for a JavaScript notice.
const MAX_NOSCRIPT_BYTES: usize = 256;
/// What a `<noscript>` notice says when the page needs JavaScript, matched lower-cased with
/// whitespace collapsed: React's, Vue CLI's and Angular's templates and common hand-written ones.
const NOSCRIPT_JS_PHRASES: [&str; 6] = [
    "enable javascript",
    "javascript is disabled",
    "requires javascript",
    "without javascript enabled",
    "turn on javascript",
    "javascript must be enabled",
];
/// The elements the HTML parser keeps in the `<head>`. Any other element (or visible text)
/// starts the body, as it does in a browser, so a `<title>` or description meta after it is
/// outside the head.
const HEAD_TAGS: [&str; 13] = [
    "html", "head", "title", "meta", "link", "base", "style", "script", "noscript", "template",
    "basefont", "bgsound", "noframes",
];
/// `<link rel>` values whose address only names a host to connect to early: the scheme doesn't
/// matter, and `//host` is the usual way to write them.
const HOST_ONLY_RELS: [&str; 2] = ["dns-prefetch", "preconnect"];
/// The elements client-side frameworks render into.
const MOUNT_SELECTOR: &str = "#root, #app, #__next, #__nuxt, #___gatsby, #q-app, app-root, #svelte";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Link {
    pub url: Url,
    pub anchor: String,
    pub nofollow: bool,
    /// `rel` has `sponsored`.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub sponsored: bool,
    /// `rel` has `ugc`.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub ugc: bool,
}

/// An image, script or stylesheet the page loads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Resource {
    pub url: Url,
    pub kind: OutboundKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Extracted {
    pub fields: PageFields,
    pub links: Vec<Link>,
    pub resources: Vec<Resource>,
    /// The page's structured data items and what is wrong with them (see
    /// [`codoseo_core::structured`]); `fields.structured` has the summary.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub structured: Vec<ItemReport>,
    /// Links, resources, canonical and hreflang targets left out for being longer than
    /// [`codoseo_core::url::MAX_URL_LEN`], by URL hash (each
    /// once per page): counted, never kept or queued.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub too_long: Vec<u64>,
    /// What the crawler compares with the response headers before it drops them: never kept.
    #[serde(skip)]
    pub head: HeadExtras,
}

/// Facts from the page's markup that only matter next to its response headers (a `Link` header
/// can set the canonical or the hreflang alternates). The crawler reads them into
/// [`PageFlags`] and drops them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HeadExtras {
    /// `og:url`, resolved like the canonical.
    pub og_url: Option<Url>,
    /// The `<html lang>` value, trimmed and cut to [`MAX_HREFLANG_CODE`] characters.
    pub html_lang: Option<String>,
    /// The HTML had a `<link rel="canonical">` (even one whose address doesn't resolve).
    pub html_canonical: bool,
}

/// Extracts everything from a complete body in one call.
pub fn extract(page_url: &Url, content_type: Option<&str>, body: &[u8]) -> Extracted {
    let mut e = Extractor::new(page_url, content_type);
    e.write(body);
    e.finish()
}

type Rewriter = HtmlRewriter<'static, fn(&[u8])>;

enum Stage {
    /// Holding the first bytes until we can check for a BOM.
    Sniffing(Vec<u8>),
    Direct(Rewriter),
    Transcoding(Decoder, Rewriter),
    Stopped,
}

pub struct Extractor {
    page_url: Url,
    header_encoding: Option<&'static Encoding>,
    state: Rc<RefCell<State>>,
    stage: Stage,
}

impl Extractor {
    pub fn new(page_url: &Url, content_type: Option<&str>) -> Extractor {
        Extractor {
            page_url: page_url.clone(),
            header_encoding: content_type.and_then(charset_from_content_type),
            state: Rc::new(RefCell::new(State::new(page_url.scheme() == "https"))),
            stage: Stage::Sniffing(Vec::new()),
        }
    }

    pub fn write(&mut self, chunk: &[u8]) {
        if let Stage::Sniffing(pending) = &mut self.stage {
            pending.extend_from_slice(chunk);
            if pending.len() >= PRESCAN_BYTES {
                let first = std::mem::take(pending);
                self.begin(&first);
            }
            return;
        }
        self.feed(chunk);
    }

    pub fn finish(mut self) -> Extracted {
        if let Stage::Sniffing(pending) = &mut self.stage {
            let first = std::mem::take(pending);
            self.begin(&first);
        }
        match std::mem::replace(&mut self.stage, Stage::Stopped) {
            Stage::Direct(rw) => {
                let _ = rw.end();
            }
            Stage::Transcoding(mut decoder, mut rw) => {
                let tail = decode(&mut decoder, &[], true);
                if rw.write(tail.as_bytes()).is_ok() {
                    let _ = rw.end();
                }
            }
            Stage::Sniffing(_) | Stage::Stopped => {}
        }
        let mut state = self.state.borrow_mut();
        state.close_open_elements();
        state.build(&self.page_url)
    }

    fn begin(&mut self, first: &[u8]) {
        let (encoding, skip, adjust_on_meta) = if first.starts_with(&[0xEF, 0xBB, 0xBF]) {
            (UTF_8, 3, false)
        } else if first.starts_with(&[0xFF, 0xFE]) {
            (UTF_16LE, 2, false)
        } else if first.starts_with(&[0xFE, 0xFF]) {
            (UTF_16BE, 2, false)
        } else if let Some(enc) = self.header_encoding {
            (enc, 0, false)
        } else if let Some(enc) = prescan_meta_charset(first) {
            (enc, 0, false)
        } else {
            // A meta tag past the pre-scan window can still switch encoding mid-stream.
            (UTF_8, 0, true)
        };
        self.stage = match AsciiCompatibleEncoding::new(encoding) {
            Some(ascii) => Stage::Direct(build_rewriter(&self.state, ascii, adjust_on_meta)),
            None => {
                let utf8 = AsciiCompatibleEncoding::new(UTF_8).expect("UTF-8 is ASCII-compatible");
                Stage::Transcoding(
                    encoding.new_decoder_without_bom_handling(),
                    build_rewriter(&self.state, utf8, false),
                )
            }
        };
        self.feed(&first[skip.min(first.len())..]);
    }

    fn feed(&mut self, chunk: &[u8]) {
        let ok = match &mut self.stage {
            Stage::Direct(rw) => rw.write(chunk).is_ok(),
            Stage::Transcoding(decoder, rw) => {
                let text = decode(decoder, chunk, false);
                rw.write(text.as_bytes()).is_ok()
            }
            Stage::Sniffing(_) | Stage::Stopped => true,
        };
        if !ok {
            self.stage = Stage::Stopped;
        }
    }
}

fn decode(decoder: &mut Decoder, src: &[u8], last: bool) -> String {
    let mut out = String::with_capacity(
        decoder
            .max_utf8_buffer_length(src.len())
            .unwrap_or(src.len() * 3),
    );
    let _ = decoder.decode_to_string(src, &mut out, last);
    out
}

fn charset_from_content_type(ct: &str) -> Option<&'static Encoding> {
    ct.split(';').skip(1).find_map(|param| {
        let (key, value) = param.split_once('=')?;
        if !key.trim().eq_ignore_ascii_case("charset") {
            return None;
        }
        Encoding::for_label(value.trim().trim_matches(['"', '\'']).as_bytes())
    })
}

fn discard(_: &[u8]) {}

fn build_rewriter(
    state: &Rc<RefCell<State>>,
    encoding: AsciiCompatibleEncoding,
    adjust_on_meta: bool,
) -> Rewriter {
    let s = |state: &Rc<RefCell<State>>| Rc::clone(state);
    let s_boiler = s(state);
    let (s_a11y, s_label, s_field, s_named, s_iframe) =
        (s(state), s(state), s(state), s(state), s(state));
    let (
        s_any,
        s_svg,
        s_title,
        s_meta,
        s_link,
        s_base,
        s_head,
        s_a,
        s_img,
        s_script,
        s_skip,
        s_media,
        s_text,
        s_nosnippet,
        s_mount,
        s_main,
        s_noscript,
        s_levels,
        s_form,
        s_sd,
    ) = (
        s(state),
        s(state),
        s(state),
        s(state),
        s(state),
        s(state),
        s(state),
        s(state),
        s(state),
        s(state),
        s(state),
        s(state),
        s(state),
        s(state),
        s(state),
        s(state),
        s(state),
        s(state),
        s(state),
        s(state),
    );
    let settings = Settings::new()
        .with_encoding(encoding)
        .with_adjust_charset_on_meta_tag(adjust_on_meta)
        .append_element_content_handler(element!("*", move |el| {
            let mut st = s_any.borrow_mut();
            st.words.break_word();
            st.simhash.break_word();
            st.nosnippet.in_word = false;
            st.main_words.in_word = false;
            // Runs before the mount handler, so the mount element doesn't fill itself.
            if st.mount_open {
                st.mount_filled = true;
            }
            let tag = el.tag_name().to_ascii_lowercase();
            if is_block_or_break(&tag) {
                st.separate_open_text();
            }
            if !st.body_started
                && st.svg_depth == 0
                && st.skip_depth == 0
                && !HEAD_TAGS.contains(&tag.as_str())
            {
                st.body_started = true;
            }
            if tag == "html" && st.html_lang.is_none() {
                st.html_lang = el
                    .get_attribute("lang")
                    .map(|l| l.trim().chars().take(MAX_HREFLANG_CODE).collect::<String>())
                    .filter(|l| !l.is_empty());
            }
            let Some(seq) = st.sd.element(el, &tag) else {
                return Ok(());
            };
            drop(st);
            let st = Rc::clone(&s_any);
            on_end(el, move || st.borrow_mut().sd.end(seq))
        }))
        // The accessibility reading: ids, references, roles, tabindex and hidden subtrees.
        .append_element_content_handler(element!("*", move |el| {
            let mut st = s_a11y.borrow_mut();
            let tag = el.tag_name().to_ascii_lowercase();
            let skipped = st.skip_depth > 0;
            if !st.a11y.element(el, &tag, skipped) {
                return Ok(());
            }
            drop(st);
            let st = Rc::clone(&s_a11y);
            on_end(el, move || st.borrow_mut().a11y.end_hidden())
        }))
        .append_element_content_handler(element!("label", move |el| {
            let mut st = s_label.borrow_mut();
            let skipped = st.skip_depth > 0;
            if !st.a11y.label(el, skipped) {
                return Ok(());
            }
            drop(st);
            let st = Rc::clone(&s_label);
            on_end(el, move || st.borrow_mut().a11y.end_label())
        }))
        .append_element_content_handler(element!("input, select, textarea", move |el| {
            let mut st = s_field.borrow_mut();
            let tag = el.tag_name().to_ascii_lowercase();
            let skipped = st.skip_depth > 0;
            st.a11y.field(el, &tag, skipped);
            Ok(())
        }))
        .append_element_content_handler(element!("a[href], button", move |el| {
            let mut st = s_named.borrow_mut();
            let tag = el.tag_name().to_ascii_lowercase();
            let skipped = st.skip_depth > 0;
            if !st.a11y.named(el, &tag, skipped) {
                return Ok(());
            }
            drop(st);
            let st = Rc::clone(&s_named);
            let link = tag == "a";
            on_end(el, move || st.borrow_mut().a11y.end_named(link))
        }))
        .append_element_content_handler(element!("iframe", move |el| {
            let mut st = s_iframe.borrow_mut();
            let skipped = st.skip_depth > 0;
            st.a11y.iframe(el, skipped);
            Ok(())
        }))
        // Microdata and RDFa: lol_html matches the attributes, so pages without them pay nothing
        // more. Runs after the handler above for the same element.
        .append_element_content_handler(element!(
            "[itemscope], [itemtype], [itemprop], [typeof], [vocab], [property]",
            move |el| {
                let mut st = s_sd.borrow_mut();
                let in_template = st.skip_depth > 0;
                let tag = el.tag_name().to_ascii_lowercase();
                let Some(seq) = st.sd.attributes(el, &tag, in_template) else {
                    return Ok(());
                };
                drop(st);
                let st = Rc::clone(&s_sd);
                on_end(el, move || st.borrow_mut().sd.end(seq))
            }
        ))
        .append_element_content_handler(
            // Only the elements Google documents (`span`, `div`, `section`): they need an end tag, so an
            // unclosed `<p data-nosnippet>` (lol_html never fires its end) can't leave the counter open
            // for the rest of the page, and void elements have no text to count.
            element!(
                "span[data-nosnippet], div[data-nosnippet], section[data-nosnippet]",
                move |el| {
                    s_nosnippet.borrow_mut().nosnippet_depth += 1;
                    let st = Rc::clone(&s_nosnippet);
                    on_end(el, move || {
                        let mut st = st.borrow_mut();
                        st.nosnippet_depth = st.nosnippet_depth.saturating_sub(1);
                        st.nosnippet.in_word = false;
                    })
                }
            ),
        )
        .append_element_content_handler(element!("svg", move |el| {
            s_svg.borrow_mut().svg_depth += 1;
            let st = Rc::clone(&s_svg);
            on_end(el, move || st.borrow_mut().svg_depth -= 1)
        }))
        .append_element_content_handler(element!("title", move |el| {
            let mut st = s_title.borrow_mut();
            if st.svg_depth > 0 {
                return Ok(());
            }
            st.title_count = st.title_count.saturating_add(1);
            if st.body_started {
                st.flags.insert(PageFlags::TITLE_OUTSIDE_HEAD);
            }
            st.title_buf = Some(String::new());
            drop(st);
            let st = Rc::clone(&s_title);
            on_end(el, move || st.borrow_mut().close_title())
        }))
        .append_element_content_handler(element!("meta", move |el| {
            s_meta.borrow_mut().on_meta(el);
            Ok(())
        }))
        .append_element_content_handler(element!("link[href]", move |el| {
            s_link.borrow_mut().on_link(el);
            Ok(())
        }))
        .append_element_content_handler(element!("base[href]", move |el| {
            let mut st = s_base.borrow_mut();
            if st.base_raw.is_none() {
                st.base_raw = el.get_attribute("href");
            }
            Ok(())
        }))
        .append_element_content_handler(element!("h1, h2", move |el| {
            let level = if el.tag_name().eq_ignore_ascii_case("h1") {
                1
            } else {
                2
            };
            let mut st = s_head.borrow_mut();
            st.heading_level(level);
            st.close_heading(); // an unclosed heading ends where the next one starts
            st.heading = Some((level, String::new()));
            drop(st);
            let st = Rc::clone(&s_head);
            on_end(el, move || st.borrow_mut().close_heading())
        }))
        // Only the outline: the H1 and H2 text comes from the handler above, which these leave
        // alone so the stored headings read as they always have.
        .append_element_content_handler(element!("h3, h4, h5, h6", move |el| {
            let level = el.tag_name().as_bytes().get(1).map_or(3, |b| b - b'0');
            s_levels.borrow_mut().heading_level(level);
            Ok(())
        }))
        .append_element_content_handler(element!("form", move |el| {
            s_form
                .borrow_mut()
                .on_form(el.get_attribute("action").as_deref());
            Ok(())
        }))
        .append_element_content_handler(element!("a[href]", move |el| {
            let mut st = s_a.borrow_mut();
            let href = el.get_attribute("href").unwrap_or_default();
            st.check_protocol_relative(Some(&href));
            if st.links_raw.len() >= MAX_LINKS {
                return Ok(());
            }
            let rel = el
                .get_attribute("rel")
                .unwrap_or_default()
                .to_ascii_lowercase();
            let has = |value: &str| rel.split_ascii_whitespace().any(|r| r == value);
            let nofollow = has("nofollow");
            let (sponsored, ugc) = (has("sponsored"), has("ugc"));
            let new_tab = el
                .get_attribute("target")
                .is_some_and(|t| t.trim().eq_ignore_ascii_case("_blank"));
            let opener_cut = rel
                .split_ascii_whitespace()
                .any(|r| r == "noopener" || r == "noreferrer");
            st.links_raw.push(RawLink {
                href,
                anchor: String::new(),
                nofollow,
                sponsored,
                ugc,
                blank_with_opener: new_tab && !opener_cut,
            });
            st.anchor_open = true;
            drop(st);
            let st = Rc::clone(&s_a);
            on_end(el, move || st.borrow_mut().anchor_open = false)
        }))
        .append_element_content_handler(element!("img", move |el| {
            let mut st = s_img.borrow_mut();
            if !el.has_attribute("alt") {
                st.images_missing_alt += 1;
            }
            let src = el.get_attribute("src");
            st.check_mixed(src.as_deref());
            st.check_protocol_relative(src.as_deref());
            st.resource(src, OutboundKind::Image);
            Ok(())
        }))
        .append_element_content_handler(element!("script", move |el| {
            let mut st = s_script.borrow_mut();
            let src = el.get_attribute("src");
            st.check_mixed(src.as_deref());
            st.check_protocol_relative(src.as_deref());
            st.resource(src.clone(), OutboundKind::Script);
            let is_jsonld = el
                .get_attribute("type")
                .is_some_and(|t| t.trim().eq_ignore_ascii_case("application/ld+json"));
            if is_jsonld {
                st.jsonld_buf = Some(String::new());
            }
            if src.is_some() {
                st.scripts_external = st.scripts_external.saturating_add(1);
            } else if !is_jsonld {
                st.inline_script = true;
            }
            st.skip_depth += 1;
            drop(st);
            let st = Rc::clone(&s_script);
            on_end(el, move || st.borrow_mut().close_script())
        }))
        .append_element_content_handler(element!("noscript", move |el| {
            let mut st = s_noscript.borrow_mut();
            st.skip_depth += 1;
            st.noscript = Some(NoscriptText::default());
            drop(st);
            let st = Rc::clone(&s_noscript);
            on_end(el, move || st.borrow_mut().close_noscript())
        }))
        .append_element_content_handler(element!(MOUNT_SELECTOR, move |el| {
            let mut st = s_mount.borrow_mut();
            // A void or SVG element with a mount id (`<link id="app">`, `<symbol id="root"/>`)
            // holds no app; the search goes on for a real one.
            if st.mount.is_some() || !is_mount_container(el) {
                return Ok(());
            }
            st.mount = Some(mount_point(el));
            st.mount_open = true;
            drop(st);
            let st = Rc::clone(&s_mount);
            on_end(el, move || st.borrow_mut().mount_open = false)
        }))
        .append_element_content_handler(element!("main, article, [role=main]", move |el| {
            s_main.borrow_mut().main_depth += 1;
            let st = Rc::clone(&s_main);
            on_end(el, move || {
                let mut st = st.borrow_mut();
                st.main_depth = st.main_depth.saturating_sub(1);
                st.main_words.in_word = false;
            })
        }))
        .append_element_content_handler(element!(BOILERPLATE_SELECTOR, move |el| {
            s_boiler.borrow_mut().boiler_depth += 1;
            let st = Rc::clone(&s_boiler);
            on_end(el, move || {
                let mut st = st.borrow_mut();
                st.boiler_depth = st.boiler_depth.saturating_sub(1);
            })
        }))
        .append_element_content_handler(element!("style, template", move |el| {
            s_skip.borrow_mut().skip_depth += 1;
            let st = Rc::clone(&s_skip);
            on_end(el, move || st.borrow_mut().skip_depth -= 1)
        }))
        .append_element_content_handler(element!(
            "iframe[src], video[src], audio[src], source[src], embed[src]",
            move |el| {
                let src = el.get_attribute("src");
                let mut st = s_media.borrow_mut();
                st.check_mixed(src.as_deref());
                st.check_protocol_relative(src.as_deref());
                Ok(())
            }
        ))
        .append_document_content_handler(doc_text!(move |t| {
            s_text.borrow_mut().on_text(t.as_str());
            Ok(())
        }));
    HtmlRewriter::new(settings, discard as fn(&[u8]))
}

/// Runs `f` at the element's end tag, or right away if it can't have one.
fn on_end(el: &mut Element<'_, '_>, f: impl FnOnce() + 'static) -> HandlerResult {
    if el.can_have_content() && !el.is_self_closing() {
        el.on_end_tag(Box::new(move |_: &mut EndTag<'_>| {
            f();
            Ok(())
        }))?;
    } else {
        f();
    }
    Ok(())
}

struct RawLink {
    href: String,
    anchor: String,
    nofollow: bool,
    sponsored: bool,
    ugc: bool,
    /// `target="_blank"` without `rel="noopener"` or `noreferrer`; a problem only when the link
    /// leads to another origin, which is known once it is resolved.
    blank_with_opener: bool,
}

/// The most images, scripts and stylesheets kept from one page.
const MAX_RESOURCES: usize = 500;

/// Counts words and hashes the visible text with whitespace collapsed.
struct WordCounter {
    count: u32,
    in_word: bool,
    space_pending: bool,
    hashed_any: bool,
    hasher: Xxh3,
}

impl WordCounter {
    fn feed(&mut self, text: &str) {
        let mut buf = [0u8; 4];
        for ch in text.chars() {
            if ch.is_whitespace() {
                self.break_word();
                continue;
            }
            if !self.in_word {
                self.count = self.count.saturating_add(1);
                self.in_word = true;
                if self.space_pending && self.hashed_any {
                    self.hasher.update(b" ");
                }
                self.space_pending = false;
            }
            self.hasher.update(ch.encode_utf8(&mut buf).as_bytes());
            self.hashed_any = true;
        }
    }

    fn break_word(&mut self) {
        if self.in_word {
            self.in_word = false;
            self.space_pending = true;
        }
    }
}

/// Counts words like [`WordCounter`] does (whitespace-separated, broken at every element
/// start) so its total is comparable with the page's `word_count`, without hashing.
#[derive(Default)]
struct SnippetWords {
    count: u32,
    in_word: bool,
}

impl SnippetWords {
    fn feed(&mut self, text: &str) {
        for ch in text.chars() {
            if ch.is_whitespace() {
                self.in_word = false;
            } else if !self.in_word {
                self.in_word = true;
                self.count = self.count.saturating_add(1);
            }
        }
    }
}

/// Site-wide blocks a template repeats on every page: menus, the page header and footer, side
/// panels. Their text is left out of the near-duplicate fingerprint so that it compares what the
/// pages themselves say.
const BOILERPLATE_SELECTOR: &str = "nav, header, footer, aside, [role=navigation], [role=banner], \
     [role=contentinfo], [role=complementary]";

/// Elements an app mounts into: HTML containers that can hold content. A mount id on anything
/// else (a `<link>`, an `<img>`, an SVG `<symbol>`) is not an app's mount point.
const MOUNT_TAGS: [&str; 6] = ["div", "main", "section", "article", "body", "app-root"];

fn is_mount_container(el: &Element<'_, '_>) -> bool {
    el.namespace_uri() == "http://www.w3.org/1999/xhtml"
        && el.can_have_content()
        && MOUNT_TAGS
            .iter()
            .any(|t| el.tag_name().eq_ignore_ascii_case(t))
}

/// Which framework's mount element `el` is (it matched [`MOUNT_SELECTOR`]).
fn mount_point(el: &Element<'_, '_>) -> MountPoint {
    if el.tag_name().eq_ignore_ascii_case("app-root") {
        return MountPoint::AppRoot;
    }
    match el.get_attribute("id").as_deref() {
        Some("app") => MountPoint::App,
        Some("__next") => MountPoint::Next,
        Some("__nuxt") => MountPoint::Nuxt,
        Some("___gatsby") => MountPoint::Gatsby,
        Some("q-app") => MountPoint::QApp,
        Some("svelte") => MountPoint::Svelte,
        _ => MountPoint::Root,
    }
}

/// The start of one `<noscript>` block's text. lol_html reads `<noscript>` as raw text (as a
/// browser with scripting on does), so markup inside arrives as text and is dropped here.
#[derive(Default)]
struct NoscriptText {
    text: String,
    in_tag: bool,
}

impl NoscriptText {
    fn feed(&mut self, raw: &str) {
        for ch in raw.chars() {
            match ch {
                '<' => self.in_tag = true,
                '>' if self.in_tag => {
                    self.in_tag = false;
                    self.push(' ');
                }
                _ if self.in_tag => {}
                _ => self.push(ch),
            }
        }
    }

    fn push(&mut self, ch: char) {
        if self.text.len() + ch.len_utf8() <= MAX_NOSCRIPT_BYTES {
            self.text.push(ch);
        }
    }

    /// The text asks the visitor to turn JavaScript on.
    fn asks_for_javascript(&self) -> bool {
        let text = self
            .text
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase();
        NOSCRIPT_JS_PHRASES.iter().any(|p| text.contains(p))
    }
}

/// Lower-cased names of the `<meta name>` tags that address one crawler.
fn bot_meta_names() -> &'static HashSet<String> {
    static NAMES: OnceLock<HashSet<String>> = OnceLock::new();
    NAMES.get_or_init(|| {
        BOT_META_NAMES
            .iter()
            .map(|n| (*n).to_owned())
            .chain(
                codoseo_geo::registry::registry()
                    .bots
                    .iter()
                    .map(|b| b.token.to_ascii_lowercase()),
            )
            .collect()
    })
}

struct State {
    page_is_https: bool,
    svg_depth: u32,
    skip_depth: u32,
    title: Option<String>,
    title_count: u8,
    title_buf: Option<String>,
    meta_description: Option<String>,
    meta_robots: Vec<String>,
    canonical_raw: Option<String>,
    hreflang_raw: Vec<(String, String)>,
    base_raw: Option<String>,
    h1: Vec<String>,
    h2: Vec<String>,
    heading: Option<(u8, String)>,
    links_raw: Vec<RawLink>,
    resources_raw: Vec<(String, OutboundKind)>,
    anchor_open: bool,
    images_missing_alt: u32,
    og: OgTags,
    jsonld_buf: Option<String>,
    /// The open JSON-LD block went over [`MAX_JSONLD_BYTES`]; its text is dropped.
    jsonld_overflow: bool,
    jsonld_valid: u16,
    jsonld_invalid: bool,
    jsonld_too_large: bool,
    /// The structured data read so far: JSON-LD, Microdata and RDFa.
    sd: StructuredReader,
    mixed_content: u32,
    words: WordCounter,
    ai_bot_meta: Vec<(String, String)>,
    tdm_reservation: Option<String>,
    tdm_policy: Option<String>,
    /// Open elements that carry `data-nosnippet`; their text is counted once however deep.
    nosnippet_depth: u32,
    nosnippet: SnippetWords,
    /// The first app mount element, while its content streams in and once it has ended.
    mount: Option<MountPoint>,
    mount_open: bool,
    /// The mount element got a child element or non-whitespace text.
    mount_filled: bool,
    /// Open `main`, `article` and `[role=main]` elements; their text is counted once however deep.
    main_depth: u32,
    main_words: SnippetWords,
    /// Open navigation, header, footer and aside elements: their text is left out of the
    /// near-duplicate fingerprint, since a template repeats it on every page.
    boiler_depth: u32,
    /// The near-duplicate fingerprint of the text outside them.
    simhash: SimHasher,
    /// Inside a `<script>` without `src` that isn't JSON-LD.
    inline_script: bool,
    script_bytes: u32,
    /// `<script src>` and `<link rel=modulepreload>`.
    scripts_external: u16,
    /// The open `<noscript>` block's text.
    noscript: Option<NoscriptText>,
    noscript_js: bool,
    /// An element or text that belongs in the body has appeared: the head is over.
    body_started: bool,
    /// `<meta name="description">` tags seen.
    description_count: u32,
    /// `<meta name="referrer">` with a value.
    referrer_meta: bool,
    /// `<meta http-equiv="Content-Security-Policy">` with a value.
    csp_meta: bool,
    /// The level of the last heading (H1 to H6), 0 before the first.
    heading_prev: u8,
    /// A heading other than an H1 came before the first H1.
    heading_before_h1: bool,
    seen_h1: bool,
    /// The markup problems found so far; `build` adds the ones it can only judge at the end.
    flags: PageFlags,
    /// `<link rel="canonical">` addresses as written, the first [`MAX_REPEATED_LINKS`].
    canonicals_raw: Vec<String>,
    /// `<link rel="next">` and `<link rel="prev">` addresses, the first [`MAX_REPEATED_LINKS`]
    /// of each.
    next_raw: Vec<String>,
    prev_raw: Vec<String>,
    /// The `<html lang>` value.
    html_lang: Option<String>,
    /// `og:url` as written, the first one.
    og_url_raw: Option<String>,
    /// How many times each single-valued Open Graph property appears: title, description,
    /// url, type.
    og_counts: [u8; 4],
    /// The first `twitter:card` value; `Some("")` for one with no content.
    twitter_card: Option<String>,
    /// The first `<meta http-equiv="refresh">`: the address it sends to, `None` for a reload.
    refresh: Option<Option<String>>,
    /// What the accessibility checks read.
    a11y: A11yScan,
}

/// Canonical, next and prev links kept per page to compare: a page has one of each.
const MAX_REPEATED_LINKS: usize = 8;
/// The `twitter:card` values X reads.
const TWITTER_CARDS: [&str; 4] = ["summary", "summary_large_image", "app", "player"];

impl State {
    fn new(page_is_https: bool) -> State {
        State {
            page_is_https,
            svg_depth: 0,
            skip_depth: 0,
            title: None,
            title_count: 0,
            title_buf: None,
            meta_description: None,
            meta_robots: Vec::new(),
            canonical_raw: None,
            hreflang_raw: Vec::new(),
            base_raw: None,
            h1: Vec::new(),
            h2: Vec::new(),
            heading: None,
            links_raw: Vec::new(),
            resources_raw: Vec::new(),
            anchor_open: false,
            images_missing_alt: 0,
            og: OgTags::default(),
            jsonld_buf: None,
            jsonld_overflow: false,
            jsonld_valid: 0,
            jsonld_invalid: false,
            jsonld_too_large: false,
            sd: StructuredReader::new(),
            mixed_content: 0,
            words: WordCounter {
                count: 0,
                in_word: false,
                space_pending: false,
                hashed_any: false,
                hasher: Xxh3::new(),
            },
            ai_bot_meta: Vec::new(),
            tdm_reservation: None,
            tdm_policy: None,
            nosnippet_depth: 0,
            nosnippet: SnippetWords::default(),
            mount: None,
            mount_open: false,
            mount_filled: false,
            main_depth: 0,
            main_words: SnippetWords::default(),
            boiler_depth: 0,
            simhash: SimHasher::new(),
            inline_script: false,
            script_bytes: 0,
            scripts_external: 0,
            noscript: None,
            noscript_js: false,
            body_started: false,
            description_count: 0,
            referrer_meta: false,
            csp_meta: false,
            heading_prev: 0,
            heading_before_h1: false,
            seen_h1: false,
            flags: PageFlags::EMPTY,
            canonicals_raw: Vec::new(),
            next_raw: Vec::new(),
            prev_raw: Vec::new(),
            html_lang: None,
            og_url_raw: None,
            og_counts: [0; 4],
            twitter_card: None,
            refresh: None,
            a11y: A11yScan::default(),
        }
    }

    fn on_text(&mut self, raw: &str) {
        if self.mount_open && !self.mount_filled && raw.chars().any(|c| !c.is_whitespace()) {
            self.mount_filled = true;
        }
        if self.inline_script {
            let len = u32::try_from(raw.len()).unwrap_or(u32::MAX);
            self.script_bytes = self.script_bytes.saturating_add(len);
        }
        if let Some(noscript) = &mut self.noscript {
            noscript.feed(raw);
        }
        if let Some(buf) = &mut self.jsonld_buf {
            if !self.jsonld_overflow {
                if buf.len() + raw.len() > MAX_JSONLD_BYTES {
                    self.jsonld_overflow = true;
                    *buf = String::new();
                } else {
                    buf.push_str(raw);
                }
            }
            return;
        }
        if self.skip_depth == 0 {
            self.sd.text(raw);
        }
        if let Some(buf) = &mut self.title_buf {
            push_capped(buf, raw, MAX_TITLE_CHARS * 4);
            return;
        }
        if self.skip_depth > 0 {
            return;
        }
        if !self.body_started && self.svg_depth == 0 && raw.chars().any(|c| !c.is_whitespace()) {
            self.body_started = true;
        }
        if let Some((_, buf)) = &mut self.heading {
            push_capped(buf, raw, MAX_HEADING_CHARS * 4);
        }
        self.a11y.text(raw);
        if self.anchor_open
            && let Some(link) = self.links_raw.last_mut()
        {
            push_capped(&mut link.anchor, raw, MAX_ANCHOR_CHARS * 4);
        }
        self.words.feed(raw);
        if self.boiler_depth == 0 {
            self.simhash.feed(raw);
        }
        if self.nosnippet_depth > 0 {
            self.nosnippet.feed(raw);
        }
        if self.main_depth > 0 {
            self.main_words.feed(raw);
        }
    }

    /// A block element or `<br>` starts: keep words apart in open heading and link text.
    fn separate_open_text(&mut self) {
        if let Some((_, buf)) = &mut self.heading {
            push_capped(buf, " ", MAX_HEADING_CHARS * 4);
        }
        if self.anchor_open
            && let Some(link) = self.links_raw.last_mut()
        {
            push_capped(&mut link.anchor, " ", MAX_ANCHOR_CHARS * 4);
        }
    }

    fn on_meta(&mut self, el: &Element<'_, '_>) {
        let content = || {
            el.get_attribute("content")
                .map(|c| clean_attribute(&c, MAX_TITLE_CHARS))
        };
        if let Some(name) = el.get_attribute("name") {
            let name = name.trim().to_ascii_lowercase();
            if name == "description" {
                self.description_count += 1;
                if self.body_started {
                    self.flags.insert(PageFlags::DESCRIPTION_OUTSIDE_HEAD);
                }
            }
            if name == "robots" && self.body_started {
                self.flags.insert(PageFlags::ROBOTS_META_OUTSIDE_HEAD);
            }
            match name.as_str() {
                "description" if self.meta_description.is_none() => {
                    self.meta_description = content()
                }
                "referrer" => self.referrer_meta |= content().is_some_and(|c| !c.is_empty()),
                "viewport" => {
                    if let Some(c) = el.get_attribute("content") {
                        self.a11y.viewport(el, &c);
                    }
                }
                "robots" if self.meta_robots.len() < MAX_BOT_META => {
                    self.meta_robots.extend(content())
                }
                "twitter:card" => self.on_twitter_card(content()),
                "tdm-reservation" if self.tdm_reservation.is_none() => {
                    self.tdm_reservation = content().filter(|c| !c.is_empty())
                }
                "tdm-policy" if self.tdm_policy.is_none() => {
                    self.tdm_policy = content().filter(|c| !c.is_empty())
                }
                _ if self.ai_bot_meta.len() < MAX_BOT_META && bot_meta_names().contains(&name) => {
                    if let Some(c) = content() {
                        self.ai_bot_meta.push((name, c));
                    }
                }
                _ => {}
            }
        }
        if el
            .get_attribute("http-equiv")
            .is_some_and(|h| h.trim().eq_ignore_ascii_case("content-security-policy"))
        {
            self.csp_meta |= content().is_some_and(|c| !c.is_empty());
        }
        if el
            .get_attribute("http-equiv")
            .is_some_and(|h| h.trim().eq_ignore_ascii_case("refresh"))
            && self.refresh.is_none()
            && let Some(c) = el.get_attribute("content")
        {
            self.refresh = Some(refresh_target(&c));
        }
        if let Some(property) = el.get_attribute("property") {
            let property = property.trim().to_ascii_lowercase();
            let counted = match property.as_str() {
                "og:title" => Some(0),
                "og:description" => Some(1),
                "og:url" => Some(2),
                "og:type" => Some(3),
                _ => None,
            };
            if let Some(i) = counted {
                self.og_counts[i] = self.og_counts[i].saturating_add(1);
            }
            let slot = match property.as_str() {
                "og:title" => &mut self.og.title,
                "og:description" => &mut self.og.description,
                "og:image" => &mut self.og.image,
                "og:url" => &mut self.og_url_raw,
                "twitter:card" => {
                    self.on_twitter_card(content());
                    return;
                }
                _ => return,
            };
            if slot.is_none() {
                *slot = content();
            }
        }
    }

    fn on_twitter_card(&mut self, content: Option<String>) {
        if self.twitter_card.is_none() {
            self.twitter_card = Some(content.unwrap_or_default());
        }
    }

    /// One `<link rel="canonical">`: the first is the page's canonical; the address as written
    /// is checked for being relative, carrying a fragment or sitting outside the head.
    fn on_canonical(&mut self, href: &str) {
        if self.canonical_raw.is_none() {
            self.canonical_raw = Some(href.to_owned());
        }
        if self.canonicals_raw.len() < MAX_REPEATED_LINKS {
            self.canonicals_raw.push(href.to_owned());
        }
        let raw = unescape_attribute(href);
        let raw = raw.trim();
        if raw.is_empty() {
            return;
        }
        if !has_scheme(raw) && !raw.starts_with("//") {
            self.flags.insert(PageFlags::CANONICAL_RELATIVE);
        }
        if raw.split_once('#').is_some_and(|(_, f)| !f.is_empty()) {
            self.flags.insert(PageFlags::CANONICAL_FRAGMENT);
        }
        if self.body_started {
            self.flags.insert(PageFlags::CANONICAL_OUTSIDE_HEAD);
        }
    }

    fn on_link(&mut self, el: &Element<'_, '_>) {
        let rel = el
            .get_attribute("rel")
            .unwrap_or_default()
            .to_ascii_lowercase();
        let href = el.get_attribute("href").unwrap_or_default();
        if !rel
            .split_ascii_whitespace()
            .any(|r| HOST_ONLY_RELS.contains(&r))
        {
            self.check_protocol_relative(Some(&href));
        }
        for r in rel.split_ascii_whitespace() {
            match r {
                "canonical" => self.on_canonical(&href),
                "next" if self.next_raw.len() < MAX_REPEATED_LINKS => {
                    self.next_raw.push(href.clone())
                }
                "prev" | "previous" if self.prev_raw.len() < MAX_REPEATED_LINKS => {
                    self.prev_raw.push(href.clone())
                }
                "alternate" if self.hreflang_raw.len() < MAX_HREFLANG => {
                    if let Some(lang) = el.get_attribute("hreflang") {
                        let lang: String = lang.trim().chars().take(MAX_HREFLANG_CODE).collect();
                        self.hreflang_raw.push((lang, href.clone()));
                    }
                }
                "stylesheet" => {
                    self.check_mixed(Some(&href));
                    self.resource(Some(href.clone()), OutboundKind::Stylesheet);
                }
                // A module the page will run: SvelteKit and Vite list their chunks this way and
                // load them from an inline script, with no `<script src>` at all.
                "modulepreload" => self.scripts_external = self.scripts_external.saturating_add(1),
                _ => {}
            }
        }
    }

    /// Keeps the address of an image, script or stylesheet for the status checks. Inline
    /// `data:` content has nothing to request.
    fn resource(&mut self, src: Option<String>, kind: OutboundKind) {
        let Some(src) = src else { return };
        let trimmed = src.trim_start();
        let inline = trimmed
            .get(..5)
            .is_some_and(|p| p.eq_ignore_ascii_case("data:"));
        if trimmed.is_empty() || inline || self.resources_raw.len() >= MAX_RESOURCES {
            return;
        }
        self.resources_raw.push((src, kind));
    }

    /// An address that starts with `//` takes the page's scheme: plain HTTP on an HTTP page.
    fn check_protocol_relative(&mut self, src: Option<&str>) {
        if src.is_some_and(|s| s.trim_start().starts_with("//")) {
            self.flags.insert(PageFlags::PROTOCOL_RELATIVE);
        }
    }

    /// A form on an HTTP page sends over HTTP whatever its action; on an HTTPS page, only an
    /// `http://` action does.
    fn on_form(&mut self, action: Option<&str>) {
        let action_http = action
            .map(str::trim_start)
            .and_then(|a| a.get(..5))
            .is_some_and(|p| p.eq_ignore_ascii_case("http:"));
        if !self.page_is_https || action_http {
            self.flags.insert(PageFlags::INSECURE_FORM);
        }
    }

    /// The outline so far gets a heading of `level` (1 to 6). Headings in a `<template>` aren't
    /// shown, so they don't count.
    fn heading_level(&mut self, level: u8) {
        if self.skip_depth > 0 || !(1..=6).contains(&level) {
            return;
        }
        if self.heading_prev != 0 && level > self.heading_prev + 1 {
            self.flags.insert(PageFlags::HEADINGS_OUT_OF_ORDER);
        }
        if level == 1 {
            self.seen_h1 = true;
        } else if !self.seen_h1 {
            self.heading_before_h1 = true;
        }
        self.heading_prev = level;
    }

    fn check_mixed(&mut self, src: Option<&str>) {
        let is_http = src
            .map(str::trim_start)
            .and_then(|s| s.get(..5))
            .is_some_and(|p| p.eq_ignore_ascii_case("http:"));
        if self.page_is_https && is_http {
            self.mixed_content += 1;
        }
    }

    fn close_title(&mut self) {
        if let Some(buf) = self.title_buf.take() {
            let text = clean(&buf, MAX_TITLE_CHARS);
            if self.title.is_none() && !text.is_empty() {
                self.title = Some(text);
            }
        }
    }

    fn close_heading(&mut self) {
        if let Some((level, buf)) = self.heading.take() {
            let text = clean(&buf, MAX_HEADING_CHARS);
            let list = if level == 1 {
                &mut self.h1
            } else {
                &mut self.h2
            };
            if !text.is_empty() && list.len() < MAX_HEADINGS {
                list.push(text);
            }
        }
    }

    fn close_noscript(&mut self) {
        self.skip_depth = self.skip_depth.saturating_sub(1);
        if let Some(noscript) = self.noscript.take() {
            self.noscript_js |= noscript.asks_for_javascript();
        }
    }

    fn close_script(&mut self) {
        self.skip_depth = self.skip_depth.saturating_sub(1);
        self.inline_script = false;
        if let Some(buf) = self.jsonld_buf.take() {
            let text = buf.trim();
            if std::mem::take(&mut self.jsonld_overflow) {
                self.jsonld_too_large = true;
            } else if self.sd.wants_json_ld(text.len()) {
                // Parsed once into a value, read for the structured data checks. A block parses
                // here exactly when it parses as `IgnoredAny` (the same parser and limits).
                match serde_json::from_str::<serde_json::Value>(text) {
                    Ok(value) => {
                        self.jsonld_valid = self.jsonld_valid.saturating_add(1);
                        self.sd.json_ld(&value, text.len());
                    }
                    Err(_) => self.jsonld_invalid = true,
                }
            } else if serde_json::from_str::<serde::de::IgnoredAny>(text).is_ok() {
                self.jsonld_valid = self.jsonld_valid.saturating_add(1);
            } else {
                self.jsonld_invalid = true;
            }
        }
    }

    fn close_open_elements(&mut self) {
        self.close_title();
        self.close_heading();
        if self.jsonld_buf.is_some() {
            self.close_script();
        }
        if self.noscript.is_some() {
            self.close_noscript();
        }
    }

    fn build(&mut self, page_url: &Url) -> Extracted {
        let base = self
            .base_raw
            .as_deref()
            .and_then(|b| normalize(page_url, &unescape_attribute(b)))
            .filter(|b| !too_long(b))
            .unwrap_or_else(|| page_url.clone());
        let resolve = |raw: &str| normalize(&base, &unescape_attribute(raw));

        let mut flags = self.flags;
        // Every address read from the page goes through here: one over the limit is counted (once
        // per page) and left out. A raw value already over it is not resolved at all, so a huge
        // `<base>` or page address with thousands of short relative links never builds thousands
        // of huge URLs.
        let mut too_long_seen: HashSet<u64> = HashSet::new();
        let mut target = |raw: &str| -> Option<Url> {
            if raw.len() > MAX_URL_LEN {
                too_long_seen.insert(xxhash_rust::xxh3::xxh3_64(raw.as_bytes()));
                return None;
            }
            let url = resolve(raw)?;
            if too_long(&url) {
                too_long_seen.insert(url_hash(&url));
                return None;
            }
            Some(url)
        };
        let links = self
            .links_raw
            .drain(..)
            .filter_map(|l| {
                let url = target(&l.href)?;
                if is_cloudflare_internal(&url) {
                    return None;
                }
                if l.blank_with_opener && url.origin() != page_url.origin() {
                    flags.insert(PageFlags::UNSAFE_BLANK_LINK);
                }
                Some(Link {
                    url,
                    anchor: clean(&l.anchor, MAX_ANCHOR_CHARS),
                    nofollow: l.nofollow,
                    sponsored: l.sponsored,
                    ugc: l.ugc,
                })
            })
            .collect();
        flags.set(PageFlags::MULTIPLE_DESCRIPTIONS, self.description_count > 1);
        // An H1 that some other heading comes before. A page without an H1 is `h1_missing`'s.
        flags.set(
            PageFlags::HEADINGS_OUT_OF_ORDER,
            self.seen_h1 && self.heading_before_h1,
        );
        // The markup's answer for the two policies a meta tag can also set; the crawler clears
        // them when a response header sets the policy (`record::apply_headers`).
        flags.set(PageFlags::NO_CSP, !self.csp_meta);
        flags.set(PageFlags::NO_REFERRER_POLICY, !self.referrer_meta);

        // Several canonicals: the same address repeated, or different ones (then search engines
        // may ignore them all). Addresses that don't resolve don't count.
        let canonicals: HashSet<Url> = self
            .canonicals_raw
            .iter()
            .filter_map(|raw| target(raw))
            .collect();
        if canonicals.len() > 1 {
            flags.insert(PageFlags::CANONICAL_CONFLICTING);
        } else if self.canonicals_raw.len() > 1 && canonicals.len() == 1 {
            flags.insert(PageFlags::CANONICAL_MULTIPLE);
        }

        let mut first_and_distinct = |raw: &[String]| -> (Option<Url>, usize) {
            let urls: Vec<Url> = raw.iter().filter_map(|r| target(r)).collect();
            let distinct = urls.iter().collect::<HashSet<_>>().len();
            (urls.into_iter().next(), distinct)
        };
        let (next, next_distinct) = first_and_distinct(&self.next_raw);
        let (prev, prev_distinct) = first_and_distinct(&self.prev_raw);
        flags.set(
            PageFlags::PAGINATION_MULTIPLE,
            next_distinct > 1 || prev_distinct > 1,
        );
        let pagination =
            (next.is_some() || prev.is_some()).then(|| Box::new(Pagination { next, prev }));

        // Open Graph: a page that has some tags but not the url, type and description; a
        // single-valued property given twice; an image address a sharing site can't fetch as is.
        let [_, og_description_n, og_url_n, og_type_n] = self.og_counts;
        let any_og = self.og.title.is_some()
            || self.og.image.is_some()
            || og_description_n > 0
            || og_url_n > 0
            || og_type_n > 0;
        let og_description_blank = self
            .og
            .description
            .as_deref()
            .is_none_or(|d| d.trim().is_empty());
        flags.set(
            PageFlags::OG_INCOMPLETE,
            any_og && (og_url_n == 0 || og_type_n == 0 || og_description_blank),
        );
        flags.set(
            PageFlags::OG_DUPLICATE,
            self.og_counts.iter().any(|n| *n > 1),
        );
        if let Some(image) = self.og.image.as_deref().map(str::trim)
            && !image.is_empty()
        {
            let lower = image.to_ascii_lowercase();
            let insecure = if lower.starts_with("https://") {
                false
            } else if lower.starts_with("http://") {
                self.page_is_https
            } else {
                // Relative (`/img.png`, `//cdn/img.png`); another scheme is left alone.
                !has_scheme(image)
            };
            flags.set(PageFlags::OG_IMAGE_INSECURE, insecure);
        }
        match self.twitter_card.as_deref() {
            None => flags.insert(PageFlags::NO_TWITTER_CARD),
            Some(card) => flags.set(
                PageFlags::TWITTER_CARD_INVALID,
                !TWITTER_CARDS.contains(&card.trim().to_ascii_lowercase().as_str()),
            ),
        }
        match self.refresh.take() {
            None => {}
            Some(to) => {
                let elsewhere = to
                    .as_deref()
                    .and_then(resolve)
                    .is_some_and(|u| u != *page_url);
                flags.insert(if elsewhere {
                    PageFlags::META_REFRESH_REDIRECT
                } else {
                    PageFlags::META_REFRESH
                });
            }
        }
        let head = HeadExtras {
            og_url: self.og_url_raw.take().as_deref().and_then(&mut target),
            html_lang: self.html_lang.take(),
            html_canonical: self.canonical_raw.is_some(),
        };

        let mut seen = HashSet::new();
        let resources = self
            .resources_raw
            .drain(..)
            .filter_map(|(raw, kind)| {
                let url = target(&raw)?;
                seen.insert(url.clone()).then_some(Resource { url, kind })
            })
            .collect();

        let jsonld = if self.jsonld_invalid {
            JsonLdStatus::Invalid
        } else if self.jsonld_too_large {
            JsonLdStatus::TooLarge
        } else if self.jsonld_valid > 0 {
            JsonLdStatus::Valid(self.jsonld_valid)
        } else {
            JsonLdStatus::Absent
        };

        let structured = std::mem::replace(&mut self.sd, StructuredReader::new()).finish();

        let fields = PageFields {
            title: self.title.take(),
            title_count: self.title_count,
            meta_description: self.meta_description.take(),
            meta_robots: (!self.meta_robots.is_empty()).then(|| self.meta_robots.join(", ")),
            x_robots_tag: None,
            // An address over the limit reads as no address, as one that doesn't parse does.
            canonical: self.canonical_raw.as_deref().and_then(&mut target),
            hreflang: {
                // Up to MAX_HREFLANG_BYTES of addresses in all: far more than real sites list,
                // and it keeps a hostile page's alternates to a fraction of what 200 addresses at
                // the URL limit would take.
                let mut bytes = 0usize;
                self.hreflang_raw
                    .drain(..)
                    .filter_map(|(lang, href)| Some((lang, target(&href)?)))
                    .take_while(|(_, u)| {
                        bytes += u.as_str().len();
                        bytes <= MAX_HREFLANG_BYTES
                    })
                    .collect()
            },
            h1: std::mem::take(&mut self.h1),
            h2: std::mem::take(&mut self.h2),
            word_count: self.words.count,
            content_hash: self.words.hasher.digest(),
            content_simhash: std::mem::take(&mut self.simhash).finish(),
            images_missing_alt: self.images_missing_alt,
            og: std::mem::take(&mut self.og),
            jsonld,
            mixed_content: self.mixed_content,
            ai: AiMeta {
                bot_meta: std::mem::take(&mut self.ai_bot_meta),
                nosnippet_words: self.nosnippet.count,
                tdm_reservation: self.tdm_reservation.take(),
                tdm_policy: self.tdm_policy.take(),
            },
            raw: RawSignals {
                main_words: self.main_words.count,
                script_bytes: self.script_bytes,
                scripts_external: self.scripts_external,
                mount: self.mount,
                // A mount left open at the end of the document counts as it stands.
                mount_empty: self.mount.is_some() && !self.mount_filled,
                noscript_js: self.noscript_js,
            },
            flags,
            structured: structured.summary,
            pagination,
            a11y: self.a11y.finish(),
        };
        Extracted {
            fields,
            links,
            resources,
            structured: structured.items,
            too_long: too_long_seen.into_iter().collect(),
            head,
        }
    }
}

/// Whether a link points into `/cdn-cgi/`, the path Cloudflare reserves on every site it fronts.
/// These are not pages: Email Address Obfuscation rewrites each `mailto:` link to
/// `/cdn-cgi/l/email-protection#…` (a script turns it back in the browser, and the bare address
/// answers 404 with `noindex`). They are left out like any other `mailto:` link, so they are
/// never crawled or reported as broken pages.
fn is_cloudflare_internal(url: &Url) -> bool {
    url.path().starts_with("/cdn-cgi/")
}

/// Whether an address starts with a scheme (`https:`, `mailto:`), so it is not relative.
pub(crate) fn has_scheme(s: &str) -> bool {
    let Some((scheme, _)) = s.split_once(':') else {
        return false;
    };
    let mut bytes = scheme.bytes();
    bytes.next().is_some_and(|b| b.is_ascii_alphabetic())
        && bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
}

/// Where a `<meta http-equiv="refresh">` content sends the visitor: `5` reloads (`None`),
/// `0; url=/next`, `0,URL='/next'` and `0; /next` send to `/next`.
fn refresh_target(content: &str) -> Option<String> {
    let content = unescape_attribute(content);
    let (_, rest) = content.split_once([';', ','])?;
    let rest = rest.trim();
    let rest = match rest.get(..3) {
        Some(p) if p.eq_ignore_ascii_case("url") => {
            let after = rest[3..].trim_start();
            match after.strip_prefix('=') {
                Some(v) => v.trim(),
                None => rest,
            }
        }
        _ => rest,
    };
    let url = rest.trim_matches(['"', '\'']).trim();
    (!url.is_empty()).then(|| url.to_owned())
}

fn push_capped(buf: &mut String, text: &str, max_bytes: usize) {
    if buf.len() < max_bytes {
        buf.push_str(text);
    }
}

fn unescape(raw: &str) -> String {
    htmlize::unescape(raw).into_owned()
}

/// Attribute values follow different rules: a legacy entity without `;` followed by
/// `=` or a letter stays as written, so `?a=1&region=us` is not turned into `®ion`.
fn unescape_attribute(raw: &str) -> String {
    htmlize::unescape_attribute(raw).into_owned()
}

fn clean_attribute(raw: &str, max_chars: usize) -> String {
    let decoded = unescape_attribute(raw);
    let collapsed = decoded.split_whitespace().collect::<Vec<_>>().join(" ");
    match collapsed.char_indices().nth(max_chars) {
        Some((cut, _)) => collapsed[..cut].to_owned(),
        None => collapsed,
    }
}

/// Decodes entities, collapses whitespace and caps the length in characters.
fn clean(raw: &str, max_chars: usize) -> String {
    let decoded = unescape(raw);
    let collapsed = decoded.split_whitespace().collect::<Vec<_>>().join(" ");
    match collapsed.char_indices().nth(max_chars) {
        Some((cut, _)) => collapsed[..cut].to_owned(),
        None => collapsed,
    }
}

fn is_block_or_break(tag: &str) -> bool {
    matches!(
        tag,
        "br" | "p"
            | "div"
            | "li"
            | "ul"
            | "ol"
            | "dl"
            | "dt"
            | "dd"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "section"
            | "article"
            | "header"
            | "footer"
            | "nav"
            | "aside"
            | "main"
            | "table"
            | "tr"
            | "td"
            | "th"
            | "thead"
            | "tbody"
            | "blockquote"
            | "figure"
            | "figcaption"
            | "hr"
            | "pre"
            | "address"
            | "details"
            | "summary"
            | "form"
            | "fieldset"
            | "legend"
            | "option"
            | "button"
    )
}

/// The HTML spec's encoding pre-scan, simplified: the first `<meta>` in the first
/// 1024 bytes that declares a charset (via `charset` or `http-equiv` + `content`).
fn prescan_meta_charset(bytes: &[u8]) -> Option<&'static Encoding> {
    let s = &bytes[..bytes.len().min(PRESCAN_BYTES)];
    let mut i = 0;
    while i < s.len() {
        if s[i..].starts_with(b"<!--") {
            i = find(s, i + 4, b"-->")? + 3;
            continue;
        }
        let is_meta = s[i] == b'<'
            && s.len() > i + 5
            && s[i + 1..i + 5].eq_ignore_ascii_case(b"meta")
            && matches!(s[i + 5], b' ' | b'\t' | b'\n' | b'\r' | b'\x0c' | b'/');
        if is_meta {
            let (attrs, end) = meta_attributes(s, i + 5);
            if let Some(enc) = charset_from_meta(&attrs) {
                return Some(match enc.name() {
                    "UTF-16LE" | "UTF-16BE" => UTF_8,
                    "x-user-defined" => encoding_rs::WINDOWS_1252,
                    _ => enc,
                });
            }
            i = end;
            continue;
        }
        i += 1;
    }
    None
}

fn find(s: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    s.get(from..)?
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|p| p + from)
}

fn meta_attributes(s: &[u8], mut i: usize) -> (Vec<(String, String)>, usize) {
    let mut attrs = Vec::new();
    loop {
        while i < s.len() && (s[i].is_ascii_whitespace() || s[i] == b'/') {
            i += 1;
        }
        if i >= s.len() || s[i] == b'>' {
            return (attrs, i + 1);
        }
        let start = i;
        while i < s.len() && !s[i].is_ascii_whitespace() && !matches!(s[i], b'=' | b'>' | b'/') {
            i += 1;
        }
        let name = String::from_utf8_lossy(&s[start..i]).to_ascii_lowercase();
        while i < s.len() && s[i].is_ascii_whitespace() {
            i += 1;
        }
        let mut value = String::new();
        if i < s.len() && s[i] == b'=' {
            i += 1;
            while i < s.len() && s[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < s.len() && matches!(s[i], b'"' | b'\'') {
                let quote = s[i];
                let vstart = i + 1;
                i = vstart;
                while i < s.len() && s[i] != quote {
                    i += 1;
                }
                value = String::from_utf8_lossy(&s[vstart..i.min(s.len())]).into_owned();
                i += 1;
            } else {
                let vstart = i;
                while i < s.len() && !s[i].is_ascii_whitespace() && s[i] != b'>' {
                    i += 1;
                }
                value = String::from_utf8_lossy(&s[vstart..i]).into_owned();
            }
        }
        attrs.push((name, value));
    }
}

fn charset_from_meta(attrs: &[(String, String)]) -> Option<&'static Encoding> {
    let get = |name: &str| {
        attrs
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    };
    if let Some(charset) = get("charset") {
        return Encoding::for_label(charset.trim().as_bytes());
    }
    if get("http-equiv").is_some_and(|v| v.trim().eq_ignore_ascii_case("content-type")) {
        let content = get("content")?;
        let lower = content.to_ascii_lowercase();
        let at = lower.find("charset")? + "charset".len();
        let rest = content[at..].trim_start().strip_prefix('=')?.trim_start();
        let label: String = rest
            .trim_start_matches(['"', '\''])
            .chars()
            .take_while(|c| !matches!(c, ';' | '"' | '\'' | ' '))
            .collect();
        return Encoding::for_label(label.as_bytes());
    }
    None
}
