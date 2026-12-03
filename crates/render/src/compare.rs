//! What changes on a page once its JavaScript runs.
//!
//! Both sides are read by the crawler's extractor ([`codoseo_crawler::extract::extract`]), the
//! HTML as served and the DOM serialised after rendering, so a difference is never a difference
//! between two parsers. The values are compared in full and only then cut for storage, so a cut
//! never hides or invents a change.
//!
//! The findings ([`CheckId::RENDER`], all notices):
//!
//! - [`CheckId::RenderTitleChanged`], [`CheckId::RenderH1Changed`]: the title, or the first H1,
//!   differs once JavaScript ran, or exists on one side only. Whitespace runs count as one space.
//! - [`CheckId::RenderCanonicalChanged`]: the canonical is added, removed or changed.
//! - [`CheckId::RenderRobotsChanged`]: the meta robots directives differ, read as a set
//!   (`index, follow` and `follow,index` are the same).
//! - [`CheckId::RenderContentJsOnly`]: the rendered page has at least [`CONTENT_RATIO`] times
//!   the words of the HTML as served, and at least [`CONTENT_MIN_GAIN`] more.
//! - [`CheckId::RenderLinksJsOnly`]: at least [`LINKS_MIN`] internal links exist only after
//!   rendering, or at least [`LINKS_MIN_SHARE`] that are [`LINKS_SHARE_PERCENT`]% or more of the
//!   rendered page's internal links. Internal means the page's own host, `www.` aside.
//! - [`CheckId::RenderEmptyShell`]: the HTML as served is an empty app shell
//!   ([`codoseo_geo::content::classify`]) and the rendered page has at least
//!   [`SHELL_MAX_WORDS`] words: the shell heuristic, confirmed.
//! - [`CheckId::RenderResourcesBlocked`]: the renderer had to skip scripts or stylesheets on the
//!   site's own hosts because robots.txt disallows them ([`RenderStats::robots_blocked`]).

use std::collections::HashSet;

use codoseo_core::check::{CheckId, IssueBits};
use codoseo_core::page::{Indexability, PageRecord};
use codoseo_core::url::url_hash;
use codoseo_crawler::extract::Extracted;
use codoseo_geo::content::{ContentVerdict, SHELL_MAX_WORDS, ShellSignal, classify, shell_signals};
use serde::{Deserialize, Serialize};
use url::Url;

/// Longest title, H1 and meta robots value a result keeps, in characters.
pub const MAX_TEXT_CHARS: usize = 200;
/// Longest canonical a result keeps, in characters.
pub const MAX_URL_CHARS: usize = 500;
/// Most links that appear only after rendering a result lists (all of them are counted).
pub const MAX_JS_ONLY_SAMPLES: usize = 10;
/// Longest listed link, in characters.
pub const MAX_SAMPLE_CHARS: usize = 300;
/// The most a result takes as JSON, in bytes: the `render_pages.result` column refuses more.
pub const MAX_RESULT_BYTES: usize = 16_384;
/// [`CheckId::RenderContentJsOnly`]: rendered words at least this many times those served.
pub const CONTENT_RATIO: u32 = 2;
/// [`CheckId::RenderContentJsOnly`]: and at least this many more words.
pub const CONTENT_MIN_GAIN: u32 = 100;
/// [`CheckId::RenderLinksJsOnly`]: this many internal links only after rendering always fire.
pub const LINKS_MIN: u32 = 5;
/// [`CheckId::RenderLinksJsOnly`]: fewer fire when they are at least this many...
pub const LINKS_MIN_SHARE: u32 = 2;
/// ...and this share of the rendered page's internal links, in percent.
pub const LINKS_SHARE_PERCENT: u32 = 20;

/// What the renderer saw while loading the page, kept with the result.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RenderStats {
    /// Requests the page made, the document included.
    #[serde(default)]
    pub requests: u32,
    /// Requests the renderer refused (resource types it skips, caps, addresses it never reaches).
    #[serde(default)]
    pub blocked: u32,
    /// Scripts and stylesheets on the site's own hosts skipped because robots.txt disallows them.
    #[serde(default)]
    pub robots_blocked: u32,
    /// Bytes received.
    #[serde(default)]
    pub bytes: u64,
    /// Errors the page logged to the console.
    #[serde(default)]
    pub console_errors: u32,
    /// Time from navigation to the snapshot, in milliseconds.
    #[serde(default)]
    pub ms: u32,
}

/// One side of the comparison as stored: the values cut to their caps.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Side {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The first H1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub h1: Option<String>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub h1_count: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canonical: Option<String>,
    /// The meta robots value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub robots: Option<String>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub words: u32,
    /// Distinct internal links.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub links_internal: u32,
    /// Distinct links to other hosts.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub links_external: u32,
}

/// What one sampled page shows, raw against rendered, and the findings it fires. Its JSON is
/// never more than [`MAX_RESULT_BYTES`] ([`RenderResult::to_json`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RenderResult {
    pub raw: Side,
    pub rendered: Side,
    /// What the HTML as served holds, before any JavaScript runs.
    pub raw_verdict: ContentVerdict,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub raw_signals: Vec<ShellSignal>,
    /// Internal links that exist only after rendering.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub js_only_links: u32,
    /// The first [`MAX_JS_ONLY_SAMPLES`] of them, in the rendered page's order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub js_only_samples: Vec<String>,
    #[serde(default)]
    pub stats: RenderStats,
    /// In check ID order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub findings: Vec<CheckId>,
}

fn is_zero<T: Default + PartialEq>(n: &T) -> bool {
    *n == T::default()
}

/// The two readings of one page.
#[derive(Debug, Clone, Copy)]
pub struct Pair<'a> {
    /// The page's address (the final one, after redirects).
    pub url: &'a Url,
    /// The HTML as served.
    pub raw: &'a Extracted,
    /// Bytes of the HTML as served, for the inline script share.
    pub raw_bytes: u64,
    /// The DOM after rendering, serialised.
    pub rendered: &'a Extracted,
    pub stats: RenderStats,
}

/// Compares the two readings of a page.
pub fn compare(pair: &Pair<'_>) -> RenderResult {
    let raw = &pair.raw.fields;
    let rendered = &pair.rendered.fields;
    let host = host_key(pair.url);
    let (raw_internal, raw_external) = link_sets(pair.raw, &host);
    let (rendered_internal, rendered_external) = link_sets(pair.rendered, &host);

    // Internal links only after rendering, in the rendered page's order, each once.
    let mut seen = HashSet::new();
    let js_only: Vec<&Url> = pair
        .rendered
        .links
        .iter()
        .map(|l| &l.url)
        .filter(|u| host_key(u) == host)
        .filter(|u| {
            let h = url_hash(u);
            !raw_internal.contains(&h) && seen.insert(h)
        })
        .collect();
    let js_only_links = js_only.len() as u32;

    let record = raw_record(
        pair.url,
        pair.raw,
        pair.raw_bytes,
        raw_internal.len() as u32,
    );
    let raw_verdict = classify(&record);

    let mut findings = Vec::new();
    if text_differs(raw.title.as_deref(), rendered.title.as_deref()) {
        findings.push(CheckId::RenderTitleChanged);
    }
    if text_differs(first(&raw.h1), first(&rendered.h1)) {
        findings.push(CheckId::RenderH1Changed);
    }
    if raw.canonical != rendered.canonical {
        findings.push(CheckId::RenderCanonicalChanged);
    }
    if directives(raw.meta_robots.as_deref()) != directives(rendered.meta_robots.as_deref()) {
        findings.push(CheckId::RenderRobotsChanged);
    }
    if content_js_only(raw.word_count, rendered.word_count) {
        findings.push(CheckId::RenderContentJsOnly);
    }
    if links_js_only(js_only_links, rendered_internal.len() as u32) {
        findings.push(CheckId::RenderLinksJsOnly);
    }
    if raw_verdict.is_shell() && rendered.word_count >= SHELL_MAX_WORDS {
        findings.push(CheckId::RenderEmptyShell);
    }
    if pair.stats.robots_blocked > 0 {
        findings.push(CheckId::RenderResourcesBlocked);
    }

    RenderResult {
        raw: side(pair.raw, raw_internal.len(), raw_external.len()),
        rendered: side(
            pair.rendered,
            rendered_internal.len(),
            rendered_external.len(),
        ),
        raw_verdict,
        raw_signals: shell_signals(&record),
        js_only_links,
        js_only_samples: js_only
            .iter()
            .take(MAX_JS_ONLY_SAMPLES)
            .map(|u| cut(u.as_str(), MAX_SAMPLE_CHARS))
            .collect(),
        stats: pair.stats,
        findings,
    }
}

impl RenderResult {
    /// The findings as the `render_pages.findings` column keeps them ([`findings_mask`]).
    pub fn mask(&self) -> i32 {
        findings_mask(&self.findings)
    }

    /// The result as stored: never more than [`MAX_RESULT_BYTES`] of JSON. The caps keep any
    /// result well under it; should one still be over, the listed links go first, then the
    /// texts are cut shorter.
    pub fn to_json(&self) -> serde_json::Value {
        let mut r = self.clone();
        let mut chars = MAX_TEXT_CHARS;
        loop {
            let len = serde_json::to_vec(&r).map_or(usize::MAX, |b| b.len());
            if len <= MAX_RESULT_BYTES {
                return serde_json::to_value(&r).unwrap_or(serde_json::Value::Null);
            }
            if r.js_only_samples.pop().is_some() {
                continue;
            }
            if chars == 0 {
                // Nothing left to cut: unreachable with the caps above.
                return serde_json::Value::Null;
            }
            chars /= 2;
            for s in [&mut r.raw, &mut r.rendered] {
                for t in [&mut s.title, &mut s.h1, &mut s.robots, &mut s.canonical]
                    .into_iter()
                    .flatten()
                {
                    *t = cut(t, chars);
                }
            }
        }
    }
}

/// The render findings as bits from [`CheckId::RENDER`]'s first ID: bit 0 is
/// [`CheckId::RenderTitleChanged`]. Other checks are ignored.
pub fn findings_mask(findings: &[CheckId]) -> i32 {
    let base = CheckId::RENDER[0].bit();
    findings
        .iter()
        .filter(|c| c.is_render())
        .fold(0, |m, c| m | (1 << (c.bit() - base)))
}

/// The findings a [`findings_mask`] holds, in check ID order.
pub fn findings_from_mask(mask: i32) -> Vec<CheckId> {
    let base = CheckId::RENDER[0].bit();
    CheckId::RENDER
        .into_iter()
        .filter(|c| mask & (1 << (c.bit() - base)) != 0)
        .collect()
}

fn first(v: &[String]) -> Option<&str> {
    v.first().map(String::as_str)
}

/// Whitespace runs as one space, no control characters, trimmed; `None` when nothing is left.
fn clean(s: Option<&str>) -> Option<String> {
    let s = s?;
    let joined = s
        .split_whitespace()
        .map(|w| w.chars().filter(|c| !c.is_control()).collect::<String>())
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    (!joined.is_empty()).then_some(joined)
}

fn text_differs(a: Option<&str>, b: Option<&str>) -> bool {
    clean(a) != clean(b)
}

/// The meta robots directives as a set: lowercase, trimmed, sorted, each once.
fn directives(value: Option<&str>) -> Vec<String> {
    let mut out: Vec<String> = value
        .unwrap_or("")
        .split(',')
        .map(|d| d.trim().to_ascii_lowercase())
        .filter(|d| !d.is_empty())
        .collect();
    out.sort();
    out.dedup();
    out
}

fn content_js_only(raw: u32, rendered: u32) -> bool {
    rendered >= raw.saturating_mul(CONTENT_RATIO)
        && rendered >= raw.saturating_add(CONTENT_MIN_GAIN)
}

fn links_js_only(js_only: u32, rendered_internal: u32) -> bool {
    js_only >= LINKS_MIN
        || (js_only >= LINKS_MIN_SHARE
            && u64::from(js_only) * 100
                >= u64::from(LINKS_SHARE_PERCENT) * u64::from(rendered_internal))
}

/// The host without a leading `www.`, lowercase.
fn host_key(url: &Url) -> String {
    let host = url.host_str().unwrap_or("").to_ascii_lowercase();
    match host.strip_prefix("www.") {
        Some(rest) => rest.to_owned(),
        None => host,
    }
}

/// The distinct internal and external link hashes of a page.
fn link_sets(e: &Extracted, host: &str) -> (HashSet<u64>, HashSet<u64>) {
    let mut internal = HashSet::new();
    let mut external = HashSet::new();
    for l in &e.links {
        if host_key(&l.url) == host {
            internal.insert(url_hash(&l.url));
        } else {
            external.insert(url_hash(&l.url));
        }
    }
    (internal, external)
}

/// The first `max` characters of a cleaned value.
fn cut(s: &str, max: usize) -> String {
    clean(Some(s))
        .unwrap_or_default()
        .chars()
        .take(max)
        .collect()
}

fn side(e: &Extracted, internal: usize, external: usize) -> Side {
    let f = &e.fields;
    let text = |s: Option<&str>| clean(s).map(|s| cut(&s, MAX_TEXT_CHARS));
    Side {
        title: text(f.title.as_deref()),
        h1: text(first(&f.h1)),
        h1_count: u8::try_from(f.h1.len()).unwrap_or(u8::MAX),
        canonical: f.canonical.as_ref().map(|u| cut(u.as_str(), MAX_URL_CHARS)),
        robots: text(f.meta_robots.as_deref()),
        words: f.word_count,
        links_internal: u32::try_from(internal).unwrap_or(u32::MAX),
        links_external: u32::try_from(external).unwrap_or(u32::MAX),
    }
}

/// The HTML as served as a crawled page, for the app shell heuristic.
fn raw_record(url: &Url, raw: &Extracted, bytes: u64, internal: u32) -> PageRecord {
    PageRecord {
        url_hash: url_hash(url),
        url: url.clone(),
        status: 200,
        redirect_chain: Vec::new(),
        response_ms: 0,
        size_bytes: bytes,
        content_type: Some("text/html".to_owned()),
        depth: None,
        in_sitemap: false,
        indexability: Indexability::Indexable,
        fields: raw.fields.clone(),
        inlinks: 0,
        outlinks_internal: internal,
        outlinks_external: 0,
        issues: IssueBits::default(),
        key_hash: 0,
        redirect_target: None,
        outlinks_nofollow: 0,
        error: None,
    }
}
