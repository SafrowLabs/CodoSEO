//! URL normalisation, so the same page always maps to the same URL and hash.

use ::url::{Host, Url};
use xxhash_rust::xxh3::xxh3_64;

use crate::crawl_settings::{QueryParams, drops_param};

/// Resolves `href` against `base` and normalises it. Returns `None` for links that
/// aren't crawlable pages: non-HTTP schemes, fragment-only links and blanks.
///
/// On top of what the URL parser already does (lowercase scheme and host, punycode,
/// default ports, dot segments), this drops the fragment and a trailing dot on the
/// host, upper-cases percent-escapes and decodes escaped unreserved characters.
/// An empty query (`/a?`) is dropped; other query strings are kept as written.
pub fn normalize(base: &Url, href: &str) -> Option<Url> {
    let href = href.trim();
    if href.is_empty() || href.starts_with('#') {
        return None;
    }
    let mut url = base.join(href).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    url.set_fragment(None);

    if let Some(Host::Domain(domain)) = url.host() {
        if domain.is_empty() {
            return None;
        }
        if let Some(stripped) = domain.strip_suffix('.') {
            let stripped = stripped.to_owned();
            url.set_host(Some(&stripped)).ok()?;
        }
    } else if url.host().is_none() {
        return None;
    }

    let path = normalize_escapes(url.path());
    if path != url.path() {
        url.set_path(&path);
    }
    if let Some(query) = url.query() {
        let query = normalize_escapes(query);
        if Some(query.as_str()) != url.query() {
            url.set_query(Some(&query));
        }
    }
    if url.query() == Some("") {
        url.set_query(None);
    }
    Some(url)
}

/// Drops the query parameters `rule` names from a normalised URL, so URLs that differ only by
/// them become one. The parameters kept stay as written, in their order; a query left empty is
/// dropped. With [`QueryParams::Keep`] the URL is returned untouched.
///
/// Names are compared with their percent-escapes undone (`utm%5Fsource` is `utm_source`).
pub fn strip_params(mut url: Url, rule: &QueryParams) -> Url {
    if *rule == QueryParams::Keep {
        return url;
    }
    let Some(query) = url.query() else {
        return url;
    };
    let kept: Vec<&str> = query
        .split('&')
        .filter(|pair| {
            let name = pair.split('=').next().unwrap_or_default();
            !drops_param(rule, &decode_name(name))
        })
        .collect();
    if kept.len() == query.split('&').count() {
        return url;
    }
    let kept = kept.join("&");
    url.set_query((!kept.is_empty()).then_some(kept.as_str()));
    url
}

/// A parameter name with `+` and percent-escapes undone, for comparing.
fn decode_name(name: &str) -> String {
    let bytes = name.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < bytes.len() => {
                match (hex_value(bytes[i + 1]), hex_value(bytes[i + 2])) {
                    (Some(h), Some(l)) => {
                        out.push(h * 16 + l);
                        i += 3;
                        continue;
                    }
                    _ => out.push(b'%'),
                }
            }
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The longest URL a crawl or list check keeps, in bytes of its normalised form: the sitemaps
/// protocol's limit for `<loc>` ("less than 2,048 characters"), and about what browsers and
/// search engines handle. A redirect to a longer address is not followed, and longer links,
/// sitemap entries and other targets are left out (counted, not kept).
pub const MAX_URL_LEN: usize = 2048;

/// Whether `url` is longer than [`MAX_URL_LEN`].
pub fn too_long(url: &Url) -> bool {
    url.as_str().len() > MAX_URL_LEN
}

/// Stable 64-bit hash of a normalised URL.
pub fn url_hash(url: &Url) -> u64 {
    xxh3_64(url.as_str().as_bytes())
}

fn normalize_escapes(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let (hi, lo) = (bytes[i + 1], bytes[i + 2]);
            if let (Some(h), Some(l)) = (hex_value(hi), hex_value(lo)) {
                let decoded = h * 16 + l;
                if is_unreserved(decoded) {
                    out.push(decoded as char);
                } else {
                    out.push('%');
                    out.push(hi.to_ascii_uppercase() as char);
                    out.push(lo.to_ascii_uppercase() as char);
                }
                i += 3;
                continue;
            }
        }
        // The input is a valid &str, so copying char by char keeps it valid.
        let ch = s[i..].chars().next().expect("index is on a char boundary");
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn hex_value(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn is_unreserved(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~')
}

/// Hosting suffixes where every subdomain is a different customer's site. Without a public
/// suffix list in the tree, these are the common ones; a site on one of them (or the suffix
/// itself, as `www.github.io`) is only ever its exact host: never widened to its subdomains or
/// its `www.` twin for access settings, nor to its subdomains for the crawl scope.
pub const SHARED_HOST_SUFFIXES: [&str; 24] = [
    "github.io",
    "gitlab.io",
    "pages.dev",
    "workers.dev",
    "vercel.app",
    "netlify.app",
    "herokuapp.com",
    "web.app",
    "firebaseapp.com",
    "azurewebsites.net",
    "cloudfront.net",
    "amazonaws.com",
    "blogspot.com",
    "wordpress.com",
    "wixsite.com",
    "webflow.io",
    "onrender.com",
    "fly.dev",
    "railway.app",
    "surge.sh",
    "glitch.me",
    "replit.app",
    "ngrok.io",
    "ngrok-free.app",
];

/// Whether `host` (lower-case, without a leading `www.`) is a shared hosting suffix or a site on
/// one, or has a single label (`localhost`, `com`): its subdomains may belong to someone else.
pub fn is_shared_host(host: &str) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    !host.contains('.')
        || SHARED_HOST_SUFFIXES
            .iter()
            .any(|s| host == *s || host.ends_with(&format!(".{s}")))
}
