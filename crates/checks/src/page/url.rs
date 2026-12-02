//! URL checks: the address of the page itself. Only HTML pages that answered 200 are judged, so
//! a redirect from a badly formed address to a clean one is not reported twice. The character
//! checks read the path only: a query is the site's own business (`?Sort=Name` is fine), and the
//! host is the site's own name.
//!
//! The parameter checks (`url_parameters`, `url_internal_search`) only look at indexable pages:
//! a filtered, sorted or search URL that is canonicalised elsewhere or set to noindex is handled
//! as it should be.

use codoseo_core::page::PageRecord;

use super::is_indexable;

/// A URL longer than this many characters is too long (Screaming Frog's default).
pub const MAX_URL_CHARS: usize = 115;

/// Query keys that carry an internal search: WordPress's `s`, the common `q` and their longer
/// forms.
const SEARCH_KEYS: [&str; 8] = [
    "s",
    "q",
    "query",
    "search",
    "search_query",
    "searchterm",
    "keyword",
    "keywords",
];

/// Query keys added by ad and email platforms to attribute a visit, besides every `utm_` key.
const TRACKING_KEYS: [&str; 16] = [
    "gclid",
    "gclsrc",
    "dclid",
    "gbraid",
    "wbraid",
    "fbclid",
    "msclkid",
    "yclid",
    "twclid",
    "ttclid",
    "li_fat_id",
    "igshid",
    "mc_cid",
    "mc_eid",
    "_hsenc",
    "_hsmi",
];

/// Query keys that page through a list. A paginated page is correct as it is, so a query made
/// only of these is not reported.
const PAGINATION_KEYS: [&str; 4] = ["page", "p", "paged", "pg"];

fn applies(p: &PageRecord) -> bool {
    p.is_html_ok()
}

/// The path's characters with percent escapes (`%2F`) left out, so their hex digits don't read
/// as letters.
fn literal_path_chars(path: &str) -> impl Iterator<Item = u8> + '_ {
    let bytes = path.as_bytes();
    let mut i = 0;
    std::iter::from_fn(move || {
        while i < bytes.len() {
            if bytes[i] == b'%'
                && bytes.get(i + 1).is_some_and(u8::is_ascii_hexdigit)
                && bytes.get(i + 2).is_some_and(u8::is_ascii_hexdigit)
            {
                i += 3;
                continue;
            }
            i += 1;
            return Some(bytes[i - 1]);
        }
        None
    })
}

/// The bytes the path's percent escapes stand for.
fn escaped_bytes(path: &str) -> impl Iterator<Item = u8> + '_ {
    let bytes = path.as_bytes();
    (0..bytes.len()).filter_map(move |i| {
        if bytes[i] != b'%' {
            return None;
        }
        let hex = path.get(i + 1..i + 3)?;
        u8::from_str_radix(hex, 16).ok()
    })
}

pub fn url_uppercase(p: &PageRecord) -> bool {
    applies(p) && literal_path_chars(p.url.path()).any(|b| b.is_ascii_uppercase())
}

pub fn url_underscores(p: &PageRecord) -> bool {
    applies(p) && p.url.path().contains('_')
}

/// A space in the address: the parser writes it as `%20`.
pub fn url_spaces(p: &PageRecord) -> bool {
    applies(p) && escaped_bytes(p.url.path()).any(|b| b == b' ')
}

/// Letters outside ASCII (`/café`), which the parser writes as percent escapes of their UTF-8
/// bytes.
pub fn url_non_ascii(p: &PageRecord) -> bool {
    applies(p) && escaped_bytes(p.url.path()).any(|b| b >= 0x80)
}

pub fn url_repeated_slashes(p: &PageRecord) -> bool {
    applies(p) && p.url.path().contains("//")
}

/// A run of path segments repeated right after itself: `/page/page/`, `/a/b/a/b/`. A repeat
/// of numbers only (`/2024/12/12/`, a date) is not one.
pub fn url_repeated_path(p: &PageRecord) -> bool {
    applies(p) && has_repeated_run(p.url.path())
}

fn has_repeated_run(path: &str) -> bool {
    let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).take(64).collect();
    let numeric = |s: &&str| s.bytes().all(|b| b.is_ascii_digit());
    for k in 1..=segs.len() / 2 {
        for i in 0..=segs.len() - 2 * k {
            let (a, b) = (&segs[i..i + k], &segs[i + k..i + 2 * k]);
            if a == b && !a.iter().all(numeric) {
                return true;
            }
        }
    }
    false
}

pub fn url_too_long(p: &PageRecord) -> bool {
    applies(p) && p.url.as_str().chars().count() > MAX_URL_CHARS
}

/// The query's keys, lower-cased.
fn query_keys(p: &PageRecord) -> Vec<String> {
    p.url
        .query_pairs()
        .map(|(k, _)| k.trim().to_ascii_lowercase())
        .filter(|k| !k.is_empty())
        .collect()
}

fn is_tracking_key(key: &str) -> bool {
    key.starts_with("utm_") || TRACKING_KEYS.contains(&key)
}

/// An internal search results page: a search key in the query (`?s=`, `?q=`), or a `search`
/// path segment with a term after it or a query (`/search/shoes`, `/search?type=all`).
fn is_search(p: &PageRecord) -> bool {
    if query_keys(p)
        .iter()
        .any(|k| SEARCH_KEYS.contains(&k.as_str()))
    {
        return true;
    }
    let segs: Vec<&str> = p.url.path().split('/').filter(|s| !s.is_empty()).collect();
    segs.iter().enumerate().any(|(i, s)| {
        s.eq_ignore_ascii_case("search") && (i + 1 < segs.len() || p.url.query().is_some())
    })
}

/// An indexable page whose address has a query (`?color=red&sort=price`). Pagination alone
/// (`?page=2`) is fine, and search and tracking parameters have checks of their own, so a query
/// made only of those is left alone.
pub fn url_parameters(p: &PageRecord) -> bool {
    if !applies(p) || !is_indexable(p) || is_search(p) {
        return false;
    }
    query_keys(p)
        .iter()
        .any(|k| !is_tracking_key(k) && !PAGINATION_KEYS.contains(&k.as_str()))
}

/// An internal search results page search engines can index.
pub fn url_internal_search(p: &PageRecord) -> bool {
    applies(p) && is_indexable(p) && is_search(p)
}

/// The site links to (or lists in its sitemap) its own page with tracking parameters. The
/// address the crawl started from is left alone: whoever started it typed it.
pub fn url_tracking_parameters(p: &PageRecord) -> bool {
    applies(p) && p.depth != Some(0) && query_keys(p).iter().any(|k| is_tracking_key(k))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_runs() {
        for path in ["/page/page/", "/a/b/a/b/", "/x/a/b/c/a/b/c", "/en/en"] {
            assert!(has_repeated_run(path), "{path}");
        }
        for path in [
            "/",
            "/a/b/c",
            "/blog/2024/12/12/post",
            "/a/b/a",
            "/docs/api/docs",
            "/1/1",
        ] {
            assert!(!has_repeated_run(path), "{path}");
        }
    }
}
