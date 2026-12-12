//! One crawled URL and the fields pulled out of it.

use serde::{Deserialize, Serialize};
use url::Url;
use xxhash_rust::xxh3::Xxh3;

use crate::check::IssueBits;
use crate::structured::StructuredSummary;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Indexability {
    Indexable,
    Noindex,
    Canonicalised,
    Redirected,
    ClientError,
    ServerError,
    BlockedByRobots,
}

/// Why a fetch produced no response.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FetchFailure {
    Timeout,
    Connect,
    RedirectLoop,
    TooManyRedirects,
    InvalidRedirect,
    Blocked,
    Other,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OgTags {
    pub title: Option<String>,
    pub description: Option<String>,
    pub image: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JsonLdStatus {
    #[default]
    Absent,
    /// Number of JSON-LD blocks, all of which parse as JSON.
    Valid(u16),
    /// At least one block does not parse as JSON.
    Invalid,
    /// A block is too big to check (over 1 MB).
    TooLarge,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageFields {
    pub title: Option<String>,
    pub title_count: u8,
    pub meta_description: Option<String>,
    pub meta_robots: Option<String>,
    /// From the `X-Robots-Tag` header; filled by the crawler, not the extractor.
    pub x_robots_tag: Option<String>,
    pub canonical: Option<Url>,
    pub hreflang: Vec<(String, Url)>,
    pub h1: Vec<String>,
    pub h2: Vec<String>,
    pub word_count: u32,
    pub content_hash: u64,
    /// A [`crate::simhash`] fingerprint of the page's main text (navigation, header, footer and
    /// aside text left out), to find pages that are nearly the same. `None` for a page with under
    /// [`crate::simhash::MIN_WORDS`] such words, and for one recorded before it was taken.
    #[serde(default)]
    pub content_simhash: Option<u64>,
    pub images_missing_alt: u32,
    pub og: OgTags,
    pub jsonld: JsonLdStatus,
    pub mixed_content: u32,
    /// What the page says to AI answer engines; empty for pages without any such markup.
    #[serde(default)]
    pub ai: AiMeta,
    /// What the raw HTML (before any JavaScript) holds, to spot SPA shells. Kept in memory
    /// for the audit; never written to the `pages` table.
    #[serde(default, skip_serializing_if = "RawSignals::is_empty")]
    pub raw: RawSignals,
    /// Problems found in the response headers and the raw HTML that the security, head and
    /// heading checks read. Empty for a page without them, and for a page recorded before they
    /// were.
    #[serde(default, skip_serializing_if = "PageFlags::is_empty")]
    pub flags: PageFlags,
    /// The page's structured data in a few bytes: the formats, what is wrong, the rich result
    /// features found and those it is eligible for. Empty for a page without any, and for a
    /// page recorded before structured data was read; the per-item detail is kept apart.
    #[serde(default, skip_serializing_if = "StructuredSummary::is_empty")]
    pub structured: StructuredSummary,
    /// The page's `<link rel="next">` and `<link rel="prev">`, for the pagination checks after
    /// the crawl. `None` for a page with neither; kept in memory only, never stored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pagination: Option<Box<Pagination>>,
    /// What the accessibility checks found in the raw HTML. Empty for a page without any of
    /// these problems, and for a page recorded before they were looked for.
    #[serde(default, skip_serializing_if = "A11yCounts::is_empty")]
    pub a11y: A11yCounts,
}

/// The most of any one accessibility problem counted on a page.
pub const MAX_A11Y_COUNT: u16 = 999;
/// Elements kept per page as examples of its accessibility problems.
pub const MAX_A11Y_EXAMPLES: usize = 12;
/// The longest example kept, in characters.
pub const MAX_A11Y_EXAMPLE_CHARS: usize = 160;

/// Accessibility problems found in a page's raw HTML, before any script runs: what the
/// `a11y_*` checks read. Counts stop at [`MAX_A11Y_COUNT`]. Stored as the `pages.a11y` JSON,
/// NULL when empty.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct A11yCounts {
    /// The `<html>` element has no `lang` (or `xml:lang`) with a value.
    #[serde(default, skip_serializing_if = "is_false")]
    pub lang_missing: bool,
    /// The viewport meta tag stops zooming: `user-scalable=no` (or `0`), or a `maximum-scale`
    /// under 2.
    #[serde(default, skip_serializing_if = "is_false")]
    pub zoom_disabled: bool,
    /// Form fields (inputs other than hidden and button types, selects, text areas) with no
    /// label: no `<label for>`, no wrapping `<label>`, no `aria-label`, `aria-labelledby` or
    /// `title`.
    #[serde(default, skip_serializing_if = "is_zero16")]
    pub unlabelled_fields: u16,
    /// Links with no text, no `aria-label`, `aria-labelledby` or `title`, and no image with alt
    /// text inside.
    #[serde(default, skip_serializing_if = "is_zero16")]
    pub unnamed_links: u16,
    /// Buttons with nothing for a screen reader to say: `<button>` like a link above,
    /// `<input type=button>` without a value, `<input type=image>` without alt text.
    #[serde(default, skip_serializing_if = "is_zero16")]
    pub unnamed_buttons: u16,
    /// Visible iframes with no `title`, `aria-label` or `aria-labelledby`.
    #[serde(default, skip_serializing_if = "is_zero16")]
    pub untitled_iframes: u16,
    /// References from `<label for>`, `aria-labelledby` or `aria-describedby` to an `id` more
    /// than one element on the page has.
    #[serde(default, skip_serializing_if = "is_zero16")]
    pub duplicate_id_refs: u16,
    /// Elements with a `tabindex` above 0.
    #[serde(default, skip_serializing_if = "is_zero16")]
    pub positive_tabindex: u16,
    /// Elements whose `role` names no WAI-ARIA role.
    #[serde(default, skip_serializing_if = "is_zero16")]
    pub invalid_roles: u16,
    /// The first few elements behind these counts, as short markup (`<a href="/cart">`), with
    /// the check each one is for.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub examples: Vec<A11yExample>,
}

/// One element behind an accessibility count.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct A11yExample {
    /// The `a11y_*` check slug.
    pub check: String,
    /// The element's start tag, shortened to [`MAX_A11Y_EXAMPLE_CHARS`].
    pub html: String,
}

impl A11yCounts {
    pub fn is_empty(&self) -> bool {
        *self == A11yCounts::default()
    }
}

fn is_false(b: &bool) -> bool {
    !*b
}

fn is_zero16(n: &u16) -> bool {
    *n == 0
}

/// Where a paginated page's `<link rel="next">` and `<link rel="prev">` lead (the first of each).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pagination {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<Url>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prev: Option<Url>,
}

/// Problems with a page's response headers and markup, one bit each, set only when the page has
/// the problem. A set with no bit means nothing was found, which is also how a page recorded
/// before these flags existed reads: an old crawl never shows these issues. Stored as the
/// `pages.page_flags` integer; the bit numbers never change.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PageFlags(u32);

impl PageFlags {
    /// No `Strict-Transport-Security` header with a `max-age` above 0.
    pub const NO_HSTS: PageFlags = PageFlags(1 << 0);
    /// No `Content-Security-Policy` header or `<meta http-equiv>`.
    pub const NO_CSP: PageFlags = PageFlags(1 << 1);
    /// No `X-Content-Type-Options: nosniff` header.
    pub const NO_NOSNIFF: PageFlags = PageFlags(1 << 2);
    /// No `X-Frame-Options` header and no `frame-ancestors` in the `Content-Security-Policy`
    /// header.
    pub const NO_FRAME_PROTECTION: PageFlags = PageFlags(1 << 3);
    /// No `Referrer-Policy` header and no `<meta name="referrer">`.
    pub const NO_REFERRER_POLICY: PageFlags = PageFlags(1 << 4);
    /// A form sends what is typed into it over plain HTTP: its action is an `http://` address,
    /// or the page itself is on HTTP.
    pub const INSECURE_FORM: PageFlags = PageFlags(1 << 5);
    /// A link with `target="_blank"` to another origin has neither `rel="noopener"` nor
    /// `rel="noreferrer"`.
    pub const UNSAFE_BLANK_LINK: PageFlags = PageFlags(1 << 6);
    /// A link, image, script, stylesheet or embed address starts with `//`.
    pub const PROTOCOL_RELATIVE: PageFlags = PageFlags(1 << 7);
    /// More than one `<meta name="description">`.
    pub const MULTIPLE_DESCRIPTIONS: PageFlags = PageFlags(1 << 8);
    /// A `<title>` after the body has started, where browsers and search engines don't read it
    /// as the page's title.
    pub const TITLE_OUTSIDE_HEAD: PageFlags = PageFlags(1 << 9);
    /// A `<meta name="description">` after the body has started.
    pub const DESCRIPTION_OUTSIDE_HEAD: PageFlags = PageFlags(1 << 10);
    /// The headings skip a level (an H1 then an H3), or the page has an H1 and some other
    /// heading comes before it.
    pub const HEADINGS_OUT_OF_ORDER: PageFlags = PageFlags(1 << 11);
    /// More than one `<link rel="canonical">`, all naming the same address.
    pub const CANONICAL_MULTIPLE: PageFlags = PageFlags(1 << 12);
    /// More than one `<link rel="canonical">`, naming different addresses.
    pub const CANONICAL_CONFLICTING: PageFlags = PageFlags(1 << 13);
    /// A `<link rel="canonical">` address is relative (`/page`, `page`), not absolute.
    pub const CANONICAL_RELATIVE: PageFlags = PageFlags(1 << 14);
    /// A `<link rel="canonical">` address has a `#fragment`.
    pub const CANONICAL_FRAGMENT: PageFlags = PageFlags(1 << 15);
    /// A `<link rel="canonical">` after the body has started, where search engines ignore it.
    pub const CANONICAL_OUTSIDE_HEAD: PageFlags = PageFlags(1 << 16);
    /// The HTTP `Link` header names a different canonical from the HTML.
    pub const CANONICAL_HEADER_MISMATCH: PageFlags = PageFlags(1 << 17);
    /// The page's own hreflang entries name a language other than its `<html lang>`.
    pub const HREFLANG_LANG_MISMATCH: PageFlags = PageFlags(1 << 18);
    /// More than one `<link rel="next">` or `<link rel="prev">`, to different addresses.
    pub const PAGINATION_MULTIPLE: PageFlags = PageFlags(1 << 19);
    /// The page has Open Graph tags but no `og:url`, `og:type` or `og:description`.
    pub const OG_INCOMPLETE: PageFlags = PageFlags(1 << 20);
    /// `og:url` names a different address from the canonical.
    pub const OG_URL_MISMATCH: PageFlags = PageFlags(1 << 21);
    /// `og:title`, `og:description`, `og:url` or `og:type` appears more than once.
    pub const OG_DUPLICATE: PageFlags = PageFlags(1 << 22);
    /// No `twitter:card` meta tag.
    pub const NO_TWITTER_CARD: PageFlags = PageFlags(1 << 23);
    /// `twitter:card` is not `summary`, `summary_large_image`, `app` or `player`.
    pub const TWITTER_CARD_INVALID: PageFlags = PageFlags(1 << 24);
    /// `og:image` is a relative address, or a plain `http://` one on an HTTPS page.
    pub const OG_IMAGE_INSECURE: PageFlags = PageFlags(1 << 25);
    /// An `unavailable_after` robots directive whose date had passed when the page was fetched.
    pub const UNAVAILABLE_AFTER_PAST: PageFlags = PageFlags(1 << 26);
    /// A `<meta http-equiv="refresh">` that reloads the page itself.
    pub const META_REFRESH: PageFlags = PageFlags(1 << 27);
    /// A `<meta http-equiv="refresh">` that sends the visitor to another address.
    pub const META_REFRESH_REDIRECT: PageFlags = PageFlags(1 << 28);
    /// A `<meta name="robots">` after the body has started.
    pub const ROBOTS_META_OUTSIDE_HEAD: PageFlags = PageFlags(1 << 29);

    pub const EMPTY: PageFlags = PageFlags(0);

    /// The set as stored.
    pub const fn bits(self) -> u32 {
        self.0
    }

    /// The set from its stored integer. Bits this version has no flag for are kept as they are.
    pub const fn from_bits(bits: u32) -> PageFlags {
        PageFlags(bits)
    }

    pub const fn contains(self, flag: PageFlags) -> bool {
        self.0 & flag.0 == flag.0
    }

    pub fn insert(&mut self, flag: PageFlags) {
        self.0 |= flag.0;
    }

    pub fn remove(&mut self, flag: PageFlags) {
        self.0 &= !flag.0;
    }

    /// `flag` is set when `on` is.
    pub fn set(&mut self, flag: PageFlags, on: bool) {
        if on {
            self.insert(flag);
        }
    }

    pub const fn union(self, other: PageFlags) -> PageFlags {
        PageFlags(self.0 | other.0)
    }

    pub const fn is_empty(&self) -> bool {
        self.0 == 0
    }
}

/// Counts and markers read from the raw HTML of a page, before any script has run.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawSignals {
    /// Words of visible text inside `<main>`, `<article>` and `[role=main]` elements, nested ones
    /// once.
    #[serde(default)]
    pub main_words: u32,
    /// Bytes of inline `<script>` content, capped by the extractor.
    #[serde(default)]
    pub script_bytes: u32,
    /// `<script src>` elements and `<link rel=modulepreload>` modules.
    #[serde(default)]
    pub scripts_external: u16,
    /// The app mount element found in the body, if any.
    #[serde(default)]
    pub mount: Option<MountPoint>,
    /// The mount element holds no text or child elements.
    #[serde(default)]
    pub mount_empty: bool,
    /// A `<noscript>` block tells the visitor to enable JavaScript.
    #[serde(default)]
    pub noscript_js: bool,
}

impl RawSignals {
    pub fn is_empty(&self) -> bool {
        *self == RawSignals::default()
    }
}

/// The element a client-side app renders into.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[repr(u8)]
pub enum MountPoint {
    /// `#root` (React, Preact).
    Root,
    /// `#app` (Vue, others).
    App,
    /// `#__next` (Next.js).
    Next,
    /// `#__nuxt` (Nuxt).
    Nuxt,
    /// `#___gatsby` (Gatsby).
    Gatsby,
    /// `#q-app` (Quasar).
    QApp,
    /// `<app-root>` (Angular).
    AppRoot,
    /// `#svelte` (SvelteKit).
    Svelte,
}

/// Page-level markup that speaks to AI and answer engines, read by the extractor.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiMeta {
    /// `<meta name="X" content="…">` for robots-style names other than `robots`
    /// (`googlebot`, `bingbot`, a registry token…): name lower-cased, content cleaned like
    /// `meta_robots`. At most 16 entries.
    #[serde(default)]
    pub bot_meta: Vec<(String, String)>,
    /// Words of visible text inside elements carrying `data-nosnippet`, nested ones once.
    #[serde(default)]
    pub nosnippet_words: u32,
    /// `<meta name="tdm-reservation">`.
    #[serde(default)]
    pub tdm_reservation: Option<String>,
    /// `<meta name="tdm-policy">`.
    #[serde(default)]
    pub tdm_policy: Option<String>,
}

impl AiMeta {
    pub fn is_empty(&self) -> bool {
        *self == AiMeta::default()
    }
}

impl PageFields {
    /// [`is_noindex`] plus `<meta name="googlebot">` and `<meta name="codoseobot">`, which
    /// apply to us like the `googlebot:` prefix does.
    pub fn is_noindex(&self) -> bool {
        is_noindex(self.meta_robots.as_deref(), self.x_robots_tag.as_deref())
            || self.our_bot_meta_has(["noindex", "none"])
    }

    /// [`is_nofollow`] plus the bot-named metas, as for [`PageFields::is_noindex`].
    pub fn is_nofollow(&self) -> bool {
        is_nofollow(self.meta_robots.as_deref(), self.x_robots_tag.as_deref())
            || self.our_bot_meta_has(["nofollow", "none"])
    }

    /// Every robots directive that applies to us, from the meta robots tag, the `X-Robots-Tag`
    /// header and the `googlebot` and `codoseobot` metas, read with [`directives_for`] as
    /// [`PageFields::is_noindex`] and the AI answer eligibility read them.
    pub fn our_directives(&self) -> Vec<String> {
        let mut out = directives_for(self.meta_robots.as_deref(), &OUR_AGENTS);
        out.extend(directives_for(self.x_robots_tag.as_deref(), &OUR_AGENTS));
        for (name, content) in &self.ai.bot_meta {
            if OUR_AGENTS.contains(&name.as_str()) {
                out.extend(directives_for(Some(content), &OUR_AGENTS));
            }
        }
        out
    }

    fn our_bot_meta_has(&self, words: [&str; 2]) -> bool {
        self.ai
            .bot_meta
            .iter()
            .filter(|(name, _)| OUR_AGENTS.contains(&name.as_str()))
            .any(|(_, content)| has_directive(Some(content), words))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageRecord {
    pub url: Url,
    pub url_hash: u64,
    pub status: u16,
    /// Every redirect hop in order: the status returned and the URL that returned it.
    pub redirect_chain: Vec<(u16, Url)>,
    pub response_ms: u32,
    pub size_bytes: u64,
    pub content_type: Option<String>,
    /// Clicks from the homepage; `None` for pages only found in sitemaps.
    pub depth: Option<u16>,
    pub in_sitemap: bool,
    pub indexability: Indexability,
    pub fields: PageFields,
    pub inlinks: u32,
    pub outlinks_internal: u32,
    pub outlinks_external: u32,
    pub issues: IssueBits,
    /// Hash of the fields change detection compares.
    pub key_hash: u64,
    /// Where a redirecting URL ends up.
    #[serde(default)]
    pub redirect_target: Option<Url>,
    /// Internal links on the page marked `rel=nofollow`.
    #[serde(default)]
    pub outlinks_nofollow: u32,
    /// Set when there was no response (`status` is 0).
    #[serde(default)]
    pub error: Option<FetchFailure>,
}

impl PageRecord {
    /// The bytes this record keeps, near enough: its own size plus every string, URL and list it
    /// owns on the heap (by capacity). What a crawl's memory budget counts per page.
    pub fn retained_bytes(&self) -> usize {
        fn opt(s: &Option<String>) -> usize {
            s.as_ref().map_or(0, String::capacity)
        }
        fn url(u: &Url) -> usize {
            u.as_str().len()
        }
        let f = &self.fields;
        let pair = std::mem::size_of::<(String, String)>();
        std::mem::size_of::<PageRecord>()
            + url(&self.url)
            + self.redirect_chain.capacity() * std::mem::size_of::<(u16, Url)>()
            + self
                .redirect_chain
                .iter()
                .map(|(_, u)| url(u))
                .sum::<usize>()
            + self.redirect_target.as_ref().map_or(0, url)
            + opt(&self.content_type)
            + opt(&f.title)
            + opt(&f.meta_description)
            + opt(&f.meta_robots)
            + opt(&f.x_robots_tag)
            + f.canonical.as_ref().map_or(0, url)
            + f.hreflang.capacity() * std::mem::size_of::<(String, Url)>()
            + f.hreflang
                .iter()
                .map(|(l, u)| l.capacity() + url(u))
                .sum::<usize>()
            + (f.h1.capacity() + f.h2.capacity()) * std::mem::size_of::<String>()
            + f.h1
                .iter()
                .chain(&f.h2)
                .map(String::capacity)
                .sum::<usize>()
            + opt(&f.og.title)
            + opt(&f.og.description)
            + opt(&f.og.image)
            + f.ai.bot_meta.capacity() * pair
            + f.ai
                .bot_meta
                .iter()
                .map(|(a, b)| a.capacity() + b.capacity())
                .sum::<usize>()
            + opt(&f.ai.tdm_reservation)
            + opt(&f.ai.tdm_policy)
            + f.pagination.as_ref().map_or(0, |p| {
                std::mem::size_of::<Pagination>()
                    + p.next.as_ref().map_or(0, url)
                    + p.prev.as_ref().map_or(0, url)
            })
    }

    /// Hash of the fields change detection compares: status, title, description, first H1,
    /// canonical, both robots directives, indexability, redirect target and sitemap
    /// membership. Timings and counts are left out so they don't read as changes.
    pub fn compute_key_hash(&self) -> u64 {
        let mut h = Xxh3::new();
        h.update(&self.status.to_le_bytes());
        hash_str(&mut h, self.fields.title.as_deref());
        hash_str(&mut h, self.fields.meta_description.as_deref());
        hash_str(&mut h, self.fields.h1.first().map(String::as_str));
        hash_str(&mut h, self.fields.canonical.as_ref().map(Url::as_str));
        hash_str(&mut h, self.fields.meta_robots.as_deref());
        hash_str(&mut h, self.fields.x_robots_tag.as_deref());
        h.update(&[indexability_code(self.indexability)]);
        hash_str(&mut h, self.redirect_target.as_ref().map(Url::as_str));
        h.update(&[u8::from(self.in_sitemap)]);
        // Only when present, so pages without bot-named metas keep the hash they had before.
        if !self.fields.ai.bot_meta.is_empty() {
            h.update(&(self.fields.ai.bot_meta.len() as u64).to_le_bytes());
            for (name, content) in &self.fields.ai.bot_meta {
                hash_str(&mut h, Some(name));
                hash_str(&mut h, Some(content));
            }
        }
        h.digest()
    }

    /// A successful response that can be read as an HTML page.
    pub fn is_html_ok(&self) -> bool {
        if !(200..300).contains(&self.status) || self.error.is_some() {
            return false;
        }
        match &self.content_type {
            None => true,
            Some(ct) => {
                let ct = ct.to_ascii_lowercase();
                ct.contains("text/html") || ct.contains("application/xhtml+xml")
            }
        }
    }
}

/// Length-prefixed, so neighbouring fields can't blur into each other.
fn hash_str(h: &mut Xxh3, value: Option<&str>) {
    match value {
        None => h.update(&[0]),
        Some(s) => {
            h.update(&[1]);
            h.update(&(s.len() as u64).to_le_bytes());
            h.update(s.as_bytes())
        }
    };
}

/// Fixed codes, so the hash doesn't change if variants are reordered.
fn indexability_code(i: Indexability) -> u8 {
    match i {
        Indexability::Indexable => 0,
        Indexability::Noindex => 1,
        Indexability::Canonicalised => 2,
        Indexability::Redirected => 3,
        Indexability::ClientError => 4,
        Indexability::ServerError => 5,
        Indexability::BlockedByRobots => 6,
    }
}

/// Bots whose scoped robots directives (`googlebot: noindex`) apply to us.
const OUR_AGENTS: [&str; 2] = ["codoseobot", "googlebot"];

/// Directives that carry a value after a colon; these are not agent prefixes.
const VALUE_DIRECTIVES: [&str; 4] = [
    "unavailable_after",
    "max-snippet",
    "max-image-preview",
    "max-video-preview",
];

/// True when a robots directive list (meta robots or `X-Robots-Tag`) contains one of `words`
/// for us. Follows Google's rules: an `agent:` prefix scopes every following comma-separated
/// directive until the next prefix, directives before any prefix apply to all bots, and only
/// `codoseobot` and `googlebot` scopes apply to us.
fn has_directive(value: Option<&str>, words: [&str; 2]) -> bool {
    directives_for(value, &OUR_AGENTS)
        .iter()
        .any(|d| words.contains(&d.as_str()))
}

/// The directives of a robots list (meta robots or `X-Robots-Tag`) that apply to a crawler
/// answering to any of `scopes` (lower-case agent names, e.g. `robots`, `googlebot`).
/// Same rules as Google's: an `agent:` prefix scopes every following comma-separated directive
/// until the next prefix, and directives before any prefix apply to all. Directives come back
/// lower-cased and trimmed; value directives (`max-snippet:50`) are kept whole with the
/// whitespace after the colon removed.
pub fn directives_for(value: Option<&str>, scopes: &[&str]) -> Vec<String> {
    let Some(value) = value else {
        return Vec::new();
    };
    let mut applies = true;
    let mut out = Vec::new();
    for token in value.to_ascii_lowercase().split(',') {
        let directive = match token.split_once(':') {
            // A prefix is a bare agent token; anything else (the date in `unavailable_after:
            // Fri, 25-Aug-2010 15:00:00 PST` after its comma) is not one and must not rescope.
            Some((name, rest))
                if !VALUE_DIRECTIVES.contains(&name.trim())
                    && !name.trim().is_empty()
                    && name
                        .trim()
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') =>
            {
                applies = scopes.contains(&name.trim());
                rest
            }
            _ => token,
        };
        if applies {
            let directive = directive.trim();
            if directive.is_empty() {
                continue;
            }
            if directive.contains(':') {
                out.push(directive.split_whitespace().collect());
            } else {
                out.push(directive.to_owned());
            }
        }
    }
    out
}

/// `noindex` or `none` in the meta robots tag or the `X-Robots-Tag` header.
pub fn is_noindex(meta_robots: Option<&str>, x_robots_tag: Option<&str>) -> bool {
    let words = ["noindex", "none"];
    has_directive(meta_robots, words) || has_directive(x_robots_tag, words)
}

/// `nofollow` or `none` in the meta robots tag or the `X-Robots-Tag` header.
pub fn is_nofollow(meta_robots: Option<&str>, x_robots_tag: Option<&str>) -> bool {
    let words = ["nofollow", "none"];
    has_directive(meta_robots, words) || has_directive(x_robots_tag, words)
}

/// Whether search engines would index this URL. Status 0 (no response) counts as a server error.
pub fn indexability(
    url: &Url,
    status: u16,
    fields: &PageFields,
    robots_blocked: bool,
) -> Indexability {
    if robots_blocked {
        return Indexability::BlockedByRobots;
    }
    match status {
        0..=199 | 500.. => Indexability::ServerError,
        300..=399 => Indexability::Redirected,
        400..=499 => Indexability::ClientError,
        200..=299 => {
            if fields.is_noindex() {
                Indexability::Noindex
            } else if fields.canonical.as_ref().is_some_and(|c| c != url) {
                Indexability::Canonicalised
            } else {
                Indexability::Indexable
            }
        }
    }
}
