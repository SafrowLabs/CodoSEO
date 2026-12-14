//! The landing page's "Listed on" directory badges, from `LANDING_BADGES`: the snippets the
//! directories hand out (`<a href="…"><img src="…" alt="…" width="…" height="…"></a>`), pasted
//! one after another. Read once at startup into checked fields; unset shows no row, so a
//! self-hosted instance has none.
//!
//! The snippets are only ever parsed: the page renders the checked fields through the template's
//! escaping, so whatever else a snippet carries (scripts, styles, handlers) is dropped.

use url::Url;

/// The height every badge is drawn at on the landing page; its width keeps the badge's ratio.
pub const ROW_HEIGHT: u32 = 40;

const MAX_URL: usize = 2048;
const MAX_ALT: usize = 200;

/// A badge as the landing page draws it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Badge {
    /// Where it links, kept exactly as given (directories track `?ref=badge` and check backlinks).
    pub link_url: String,
    /// The picture, loaded from the directory's own server.
    pub image_url: String,
    pub alt: String,
    /// Drawn size: [`ROW_HEIGHT`] tall, as wide as the snippet's ratio makes it.
    pub width: u32,
    pub height: u32,
}

/// Every badge in `value`, in order. The error names the badge and what is wrong with it.
pub fn parse_list(value: &str) -> Result<Vec<Badge>, String> {
    let lower = value.to_ascii_lowercase();
    let mut badges = Vec::new();
    let mut from = 0;
    while let Some(at) = find_tag(&lower[from..], "a") {
        let start = from + at;
        let end = lower[start..]
            .find("</a>")
            .map(|e| start + e + "</a>".len())
            .ok_or_else(|| format!("badge {} has no closing </a>", badges.len() + 1))?;
        let badge = parse_snippet(&value[start..end])
            .map_err(|e| format!("badge {}: {e}", badges.len() + 1))?;
        badges.push(badge);
        from = end;
    }
    if badges.is_empty() && !value.trim().is_empty() {
        return Err("no <a href=\"…\"><img …></a> snippet found".into());
    }
    Ok(badges)
}

/// Reads one directory snippet.
pub fn parse_snippet(snippet: &str) -> Result<Badge, String> {
    let a = tag(snippet, "a").ok_or("no link (<a href=\"…\">)")?;
    let img = tag(snippet, "img").ok_or("no picture (<img src=\"…\">)")?;
    let link_url = https_url(attr(a, "href").as_deref(), "link")?;
    let image_url = https_url(attr(img, "src").as_deref(), "picture")?;
    let size = |key: &str| -> Result<u32, String> {
        attr(img, key)
            .ok_or_else(|| format!("the picture has no {key}"))?
            .trim()
            .trim_end_matches("px")
            .parse::<u32>()
            .ok()
            .filter(|n| (1..=1000).contains(n))
            .ok_or_else(|| format!("the picture's {key} isn't a pixel size from 1 to 1000"))
    };
    let (width, height) = (size("width")?, size("height")?);
    let alt = attr(img, "alt")
        .map(|a| a.trim().to_owned())
        .filter(|a| !a.is_empty())
        .ok_or("the picture has no alt text")?;
    if alt.chars().count() > MAX_ALT {
        return Err("the alt text is too long".into());
    }
    Ok(Badge {
        link_url,
        image_url,
        alt,
        width: (width * ROW_HEIGHT / height).clamp(1, 1000),
        height: ROW_HEIGHT,
    })
}

/// Where the next `<name …>` opening tag starts in lower-cased `html`.
fn find_tag(lower: &str, name: &str) -> Option<usize> {
    let open = format!("<{name}");
    let mut from = 0;
    while let Some(at) = lower[from..].find(&open) {
        let start = from + at;
        // `<a` must not match `<abbr` or `<area`.
        if lower[start + open.len()..].starts_with(|c: char| c.is_ascii_whitespace()) {
            return Some(start);
        }
        from = start + open.len();
    }
    None
}

/// The first `<name …>` opening tag's attribute text, matched case-insensitively.
fn tag<'a>(html: &'a str, name: &str) -> Option<&'a str> {
    let start = find_tag(&html.to_ascii_lowercase(), name)? + name.len() + 1;
    let end = start + html[start..].find('>')?;
    Some(&html[start..end])
}

/// An attribute's value from a tag's attribute text: quoted with `"` or `'`, or bare, with the
/// common entities decoded.
fn attr(tag: &str, key: &str) -> Option<String> {
    let lower = tag.to_ascii_lowercase();
    let mut from = 0;
    while let Some(at) = lower[from..].find(key) {
        let start = from + at;
        from = start + key.len();
        // A whole attribute name: `data-src` is not `src`.
        let before_ok = start == 0 || lower.as_bytes()[start - 1].is_ascii_whitespace();
        let rest = tag[from..].trim_start();
        if !before_ok || !rest.starts_with('=') {
            continue;
        }
        let value = rest[1..].trim_start();
        let raw = match value.chars().next()? {
            q @ ('"' | '\'') => &value[1..1 + value[1..].find(q)?],
            _ => value
                .split(|c: char| c.is_ascii_whitespace() || c == '/')
                .next()?,
        };
        return Some(decode(raw));
    }
    None
}

fn decode(s: &str) -> String {
    s.replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&#x27;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

fn https_url(raw: Option<&str>, what: &str) -> Result<String, String> {
    let raw = raw
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("the {what} has no address"))?;
    let url = Url::parse(raw).map_err(|_| format!("the {what} address isn't a full URL"))?;
    if url.scheme() != "https" || url.host_str().is_none() {
        return Err(format!("the {what} address must start with https://"));
    }
    if !url.username().is_empty() || url.password().is_some() || raw.len() > MAX_URL {
        return Err(format!("the {what} address can't be used"));
    }
    // Kept as given (not re-serialized) so `?ref=badge` and the like stay exactly as they were.
    Ok(raw.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    const APPROVED: &str = r#"<a href="https://approved.tools/codoseo.com/?ref=badge" target="_blank"><img src="https://approved.tools/badge/codoseo.com.svg" alt="Approved on approved.tools" width="200" height="54"></a>"#;

    #[test]
    fn reads_a_directory_snippet_at_the_row_height() {
        let b = parse_snippet(APPROVED).unwrap();
        assert_eq!(b.link_url, "https://approved.tools/codoseo.com/?ref=badge");
        assert_eq!(b.image_url, "https://approved.tools/badge/codoseo.com.svg");
        assert_eq!(b.alt, "Approved on approved.tools");
        assert_eq!((b.width, b.height), (148, 40));
    }

    #[test]
    fn reads_several_snippets_in_order() {
        let second = "<A HREF='https://www.dir.io/p?a=1&amp;ref=badge'><IMG ALT='On dir' SRC='https://dir.io/b.png' WIDTH='150px' HEIGHT=50 /></A>";
        let list = parse_list(&format!("{APPROVED}\n\n  {second}\n")).unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[1].link_url, "https://www.dir.io/p?a=1&ref=badge");
        assert_eq!(list[1].alt, "On dir");
        assert_eq!((list[1].width, list[1].height), (120, 40));
        assert!(parse_list("").unwrap().is_empty());
        assert!(parse_list("   \n").unwrap().is_empty());
    }

    #[test]
    fn refuses_what_it_cannot_show_safely() {
        let bad = [
            "just some text",
            r#"<img src="https://x.io/b.svg" alt="x" width="1" height="1">"#,
            r#"<a href="javascript:alert(1)"><img src="https://x.io/b.svg" alt="x" width="1" height="1"></a>"#,
            r#"<a href="http://x.io/"><img src="https://x.io/b.svg" alt="x" width="1" height="1"></a>"#,
            r#"<a href="https://x.io/"><img src="data:image/svg+xml,<svg/>" alt="x" width="1" height="1"></a>"#,
            r#"<a href="https://x.io/"><img src="https://x.io/b.svg" alt="x" height="54"></a>"#,
            r#"<a href="https://x.io/"><img src="https://x.io/b.svg" alt="x" width="5000" height="54"></a>"#,
            r#"<a href="https://x.io/"><img src="https://x.io/b.svg" width="200" height="54"></a>"#,
            r#"<a href="https://u:p@x.io/"><img src="https://x.io/b.svg" alt="x" width="1" height="1"></a>"#,
            r#"<a href="https://x.io/"><img src="https://x.io/b.svg" alt="x" width="1" height="1">"#,
        ];
        for s in bad {
            assert!(parse_list(s).is_err(), "{s}");
        }
        // The error says which badge is wrong.
        let err = parse_list(&format!("{APPROVED}{}", bad[3])).unwrap_err();
        assert!(err.starts_with("badge 2:"), "{err}");
    }

    #[test]
    fn data_attributes_and_lookalike_tags_dont_count() {
        let b = parse_snippet(
            r#"<abbr>x</abbr><a data-href="https://evil.io/" href="https://x.io/"><img data-src="https://evil.io/x" src="https://x.io/b.svg" alt="x" width="100" height="50"></a>"#,
        )
        .unwrap();
        assert_eq!(b.link_url, "https://x.io/");
        assert_eq!(b.image_url, "https://x.io/b.svg");
    }
}
