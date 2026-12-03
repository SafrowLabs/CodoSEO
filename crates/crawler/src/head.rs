//! What the response headers add to the page's markup: a canonical or hreflang alternates in
//! the HTTP `Link` header, and the facts that need both (an `og:url` against the final
//! canonical, the page's hreflang against its `<html lang>`, an `unavailable_after` date
//! against the day it was fetched). The results are [`PageFlags`] bits and, where the header
//! is the only source, the page's canonical and hreflang; no header is kept.

use std::time::{SystemTime, UNIX_EPOCH};

use codoseo_core::page::{PageFields, PageFlags, directives_for};
use codoseo_core::url::{normalize, too_long};
use reqwest::header::HeaderMap;
use url::Url;

use crate::extract::{HeadExtras, MAX_HREFLANG, MAX_HREFLANG_BYTES, MAX_HREFLANG_CODE};

/// Entries read from one response's `Link` headers; real ones list a handful.
const MAX_LINK_ENTRIES: usize = 64;

/// One `<address>; rel=...; hreflang=...` entry of a `Link` header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LinkEntry {
    pub href: String,
    /// The `rel` tokens, lower-cased.
    pub rels: Vec<String>,
    pub hreflang: Option<String>,
}

/// The entries of every `Link` header in `headers` (RFC 8288), at most [`MAX_LINK_ENTRIES`].
/// The address sits between `<` and `>`, so a comma inside it doesn't split the entry.
pub(crate) fn link_entries(headers: &HeaderMap) -> Vec<LinkEntry> {
    let mut out = Vec::new();
    for value in headers.get_all("link").iter() {
        let Ok(value) = value.to_str() else { continue };
        let mut rest = value;
        while let Some(open) = rest.find('<') {
            if out.len() >= MAX_LINK_ENTRIES {
                return out;
            }
            let after = &rest[open + 1..];
            let Some(close) = after.find('>') else { break };
            let href = after[..close].trim().to_owned();
            let params_end = after[close + 1..]
                .find('<')
                .map_or(after.len(), |i| close + 1 + i);
            let params = &after[close + 1..params_end];
            let mut entry = LinkEntry {
                href,
                rels: Vec::new(),
                hreflang: None,
            };
            for param in params.split([';', ',']) {
                let Some((key, val)) = param.split_once('=') else {
                    continue;
                };
                let val = val.trim().trim_matches('"').trim();
                match key.trim().to_ascii_lowercase().as_str() {
                    "rel" => {
                        entry.rels = val
                            .split_ascii_whitespace()
                            .map(str::to_ascii_lowercase)
                            .collect()
                    }
                    "hreflang" => {
                        entry.hreflang = Some(val.chars().take(MAX_HREFLANG_CODE).collect())
                    }
                    _ => {}
                }
            }
            out.push(entry);
            rest = &after[params_end..];
        }
    }
    out
}

/// Applies the `Link` header and the facts that need the final canonical and hreflang. A
/// header canonical is the page's canonical when the HTML has none, as search engines read
/// it, and flagged when it names a different address from the HTML's. Header hreflang
/// alternates are used only when the HTML lists none.
pub(crate) fn apply(fields: &mut PageFields, head: &HeadExtras, headers: &HeaderMap, url: &Url) {
    let resolve = |raw: &str| normalize(url, raw).filter(|u| !too_long(u));
    let entries = link_entries(headers);

    let header_canonical = entries
        .iter()
        .filter(|e| e.rels.iter().any(|r| r == "canonical"))
        .find_map(|e| resolve(&e.href));
    if let Some(c) = header_canonical {
        if !head.html_canonical {
            fields.canonical = Some(c);
        } else if fields.canonical.as_ref().is_some_and(|html| *html != c) {
            fields.flags.insert(PageFlags::CANONICAL_HEADER_MISMATCH);
        }
    }

    if fields.hreflang.is_empty() {
        let mut bytes = 0usize;
        fields.hreflang = entries
            .iter()
            .filter(|e| e.rels.iter().any(|r| r == "alternate"))
            .filter_map(|e| Some((e.hreflang.clone()?, resolve(&e.href)?)))
            .take(MAX_HREFLANG)
            .take_while(|(_, u)| {
                bytes += u.as_str().len();
                bytes <= MAX_HREFLANG_BYTES
            })
            .collect();
    }

    if let (Some(og), Some(canonical)) = (&head.og_url, &fields.canonical)
        && og != canonical
    {
        fields.flags.insert(PageFlags::OG_URL_MISMATCH);
    }

    if let Some(lang) = head.html_lang.as_deref().and_then(primary_language) {
        let own: Vec<&str> = fields
            .hreflang
            .iter()
            .filter(|(code, target)| target == url && !code.eq_ignore_ascii_case("x-default"))
            .map(|(code, _)| code.as_str())
            .collect();
        if !own.is_empty()
            && !own
                .iter()
                .any(|code| primary_language(code).is_some_and(|l| l == lang))
        {
            fields.flags.insert(PageFlags::HREFLANG_LANG_MISMATCH);
        }
    }

    if unavailable_after_passed(fields, today()) {
        fields.flags.insert(PageFlags::UNAVAILABLE_AFTER_PAST);
    }
}

/// The language part of a language tag (`en` of `en-GB`, `en_US`), lower-cased.
fn primary_language(tag: &str) -> Option<String> {
    let lang = tag.trim().split(['-', '_']).next()?.to_ascii_lowercase();
    (!lang.is_empty()).then_some(lang)
}

/// Days since 1970-01-01 (UTC) now.
fn today() -> i64 {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    i64::try_from(secs / 86_400).unwrap_or(i64::MAX)
}

/// An `unavailable_after` that applies to us (meta robots, `X-Robots-Tag`, the `googlebot`
/// and `codoseobot` metas) whose date is over a day before `today` (days since 1970), so time
/// zones can't make a date of today or yesterday read as passed. A date that can't be read
/// counts as not passed.
pub(crate) fn unavailable_after_passed(fields: &PageFields, today: i64) -> bool {
    let mut values: Vec<&str> = Vec::new();
    values.extend(fields.meta_robots.as_deref());
    values.extend(fields.x_robots_tag.as_deref());
    for (name, content) in &fields.ai.bot_meta {
        if name == "googlebot" || name == "codoseobot" {
            values.push(content);
        }
    }
    values.into_iter().any(|value| {
        let applies = directives_for(Some(value), &["codoseobot", "googlebot"])
            .iter()
            .any(|d| d.starts_with("unavailable_after"));
        applies && unavailable_after_date(value).is_some_and(|day| day.saturating_add(1) < today)
    })
}

/// The date of the first `unavailable_after:` in a robots directive list, in days since 1970.
/// Reads the formats Google documents: RFC 822 (`25 Jun 2010 15:00:00 PST`), RFC 850
/// (`Friday, 25-Jun-10 15:00:00 PST`) and ISO 8601 (`2010-06-25T15:00:00Z`).
pub(crate) fn unavailable_after_date(value: &str) -> Option<i64> {
    let lower = value.to_ascii_lowercase();
    let at = lower.find("unavailable_after")?;
    let rest = lower[at + "unavailable_after".len()..].trim_start();
    let rest = rest.strip_prefix(':')?;
    parse_date(rest)
}

fn parse_date(text: &str) -> Option<i64> {
    let tokens: Vec<&str> = text
        .split([' ', ',', '\t'])
        .filter(|t| !t.is_empty())
        .take(6)
        .collect();
    let first = *tokens.first()?;
    // ISO 8601: 2010-06-25, then anything.
    if first.len() >= 10 && first.as_bytes()[4] == b'-' && first.as_bytes()[7] == b'-' {
        let y: i64 = first.get(..4)?.parse().ok()?;
        let m: u32 = first.get(5..7)?.parse().ok()?;
        let d: u32 = first.get(8..10)?.parse().ok()?;
        return civil_days(y, m, d);
    }
    // Leave out a weekday name, then read day, month and year, as separate words or joined by
    // dashes (RFC 850).
    let mut parts: Vec<&str> = Vec::new();
    for t in &tokens {
        if weekday(t) {
            continue;
        }
        parts.extend(t.split('-').filter(|p| !p.is_empty()));
        if parts.len() >= 3 {
            break;
        }
    }
    let [a, b, c] = parts.get(..3)? else {
        return None;
    };
    // `25 Jun 2010` or `Jun 25 2010`.
    let (day, month, year) = match (month_of(a), month_of(b)) {
        (None, Some(m)) => (a, m, c),
        (Some(m), None) => (b, m, c),
        _ => return None,
    };
    let day: u32 = day.parse().ok()?;
    let year = year.get(
        ..year
            .find(|ch: char| !ch.is_ascii_digit())
            .unwrap_or(year.len()),
    )?;
    let year: i64 = match year.len() {
        4 => year.parse().ok()?,
        2 => {
            let y: i64 = year.parse().ok()?;
            if y < 70 { 2000 + y } else { 1900 + y }
        }
        _ => return None,
    };
    civil_days(year, month, day)
}

fn weekday(t: &str) -> bool {
    ["mon", "tue", "wed", "thu", "fri", "sat", "sun"]
        .iter()
        .any(|d| t.starts_with(d) && t.bytes().all(|b| b.is_ascii_alphabetic()))
}

fn month_of(t: &str) -> Option<u32> {
    const MONTHS: [&str; 12] = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ];
    if t.len() < 3 || !t.bytes().all(|b| b.is_ascii_alphabetic()) {
        return None;
    }
    MONTHS
        .iter()
        .position(|m| t.starts_with(m))
        .map(|i| i as u32 + 1)
}

/// Days since 1970-01-01 of a calendar date; `None` for one that doesn't exist.
fn civil_days(y: i64, m: u32, d: u32) -> Option<i64> {
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    // Howard Hinnant's days_from_civil.
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = i64::from(m);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146_097 + doe - 719_468)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(values: &[&'static str]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for v in values {
            h.append("link", v.parse().unwrap());
        }
        h
    }

    fn u(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn link_header_entries() {
        let e = link_entries(&headers(&[
            r#"<https://e.com/a?x=1,2>; rel="canonical", </de/a>; rel=alternate; hreflang="de""#,
            "<https://e.com/wp-json/>; rel=\"https://api.w.org/\"",
        ]));
        assert_eq!(e.len(), 3);
        assert_eq!(e[0].href, "https://e.com/a?x=1,2");
        assert_eq!(e[0].rels, ["canonical"]);
        assert_eq!(
            (e[1].href.as_str(), e[1].hreflang.as_deref()),
            ("/de/a", Some("de"))
        );
        assert_eq!(e[2].rels, ["https://api.w.org/"]);
        assert!(link_entries(&headers(&["garbage"])).is_empty());
    }

    fn applied(html_canonical: Option<&str>, link: &[&'static str]) -> PageFields {
        let url = u("https://e.com/a");
        let mut f = PageFields {
            canonical: html_canonical.map(u),
            ..PageFields::default()
        };
        let head = HeadExtras {
            html_canonical: html_canonical.is_some(),
            ..HeadExtras::default()
        };
        apply(&mut f, &head, &headers(link), &url);
        f
    }

    #[test]
    fn a_header_canonical_fills_in_or_is_compared() {
        let f = applied(None, &[r#"<https://e.com/b>; rel="canonical""#]);
        assert_eq!(f.canonical, Some(u("https://e.com/b")));
        assert!(!f.flags.contains(PageFlags::CANONICAL_HEADER_MISMATCH));

        let same = applied(
            Some("https://e.com/a"),
            &["<https://e.com/a>; rel=canonical"],
        );
        assert!(!same.flags.contains(PageFlags::CANONICAL_HEADER_MISMATCH));

        let differ = applied(
            Some("https://e.com/a"),
            &["<https://e.com/b>; rel=canonical"],
        );
        assert!(differ.flags.contains(PageFlags::CANONICAL_HEADER_MISMATCH));
        assert_eq!(differ.canonical, Some(u("https://e.com/a")));

        let none = applied(
            Some("https://e.com/a"),
            &["<https://e.com/b>; rel=shortlink"],
        );
        assert!(none.flags.is_empty());
    }

    #[test]
    fn header_hreflang_only_when_the_html_has_none() {
        let f = applied(
            None,
            &[
                r#"<https://e.com/a>; rel="alternate"; hreflang="en", <https://e.com/de>; rel="alternate"; hreflang="de""#,
            ],
        );
        assert_eq!(
            f.hreflang,
            vec![
                ("en".to_owned(), u("https://e.com/a")),
                ("de".to_owned(), u("https://e.com/de"))
            ]
        );
        let url = u("https://e.com/a");
        let mut g = PageFields {
            hreflang: vec![("en".into(), url.clone())],
            ..PageFields::default()
        };
        apply(
            &mut g,
            &HeadExtras::default(),
            &headers(&[r#"<https://e.com/fr>; rel="alternate"; hreflang="fr""#]),
            &url,
        );
        assert_eq!(g.hreflang.len(), 1);
    }

    #[test]
    fn og_url_and_html_lang_against_the_final_values() {
        let url = u("https://e.com/a");
        let run = |og: &str, lang: &str, hreflang: Vec<(String, Url)>| {
            let mut f = PageFields {
                canonical: Some(url.clone()),
                hreflang,
                ..PageFields::default()
            };
            let head = HeadExtras {
                og_url: Some(u(og)),
                html_lang: Some(lang.to_owned()),
                html_canonical: true,
            };
            apply(&mut f, &head, &HeaderMap::new(), &url);
            f.flags
        };
        let own = |code: &str| vec![(code.to_owned(), url.clone())];
        assert!(!run("https://e.com/a", "en", own("en-GB")).contains(PageFlags::OG_URL_MISMATCH));
        assert!(run("https://e.com/a/", "en", own("en")).contains(PageFlags::OG_URL_MISMATCH));
        assert!(
            !run("https://e.com/a", "en_US", own("en-GB"))
                .contains(PageFlags::HREFLANG_LANG_MISMATCH)
        );
        assert!(
            run("https://e.com/a", "en", own("de")).contains(PageFlags::HREFLANG_LANG_MISMATCH)
        );
        // x-default and other pages' entries are not the page's own language.
        let mixed = vec![
            ("x-default".to_owned(), url.clone()),
            ("de".to_owned(), u("https://e.com/de")),
        ];
        assert!(!run("https://e.com/a", "en", mixed).contains(PageFlags::HREFLANG_LANG_MISMATCH));
    }

    #[test]
    fn unavailable_after_dates() {
        let day = |s: &str| unavailable_after_date(s);
        let june_25_2010 = civil_days(2010, 6, 25);
        assert!(june_25_2010.is_some());
        for v in [
            "unavailable_after: 25 Jun 2010 15:00:00 PST",
            "noindex, unavailable_after: Friday, 25-Jun-10 15:00:00 PST",
            "unavailable_after: Fri, 25-Jun-2010 15:00:00 GMT",
            "UNAVAILABLE_AFTER: 2010-06-25T15:00:00Z",
            "unavailable_after:2010-06-25",
            "unavailable_after: June 25 2010",
        ] {
            assert_eq!(day(v), june_25_2010, "{v}");
        }
        for v in [
            "unavailable_after:",
            "unavailable_after: soon",
            "noindex",
            "unavailable_after: 99 Foo 2010",
        ] {
            assert_eq!(day(v), None, "{v}");
        }
        assert_eq!(civil_days(1970, 1, 1), Some(0));
        assert_eq!(civil_days(2000, 3, 1), Some(11_017));
    }

    #[test]
    fn only_a_date_well_in_the_past_counts() {
        let today = civil_days(2026, 12, 3).unwrap();
        let fields = |meta: &str| PageFields {
            meta_robots: Some(meta.to_owned()),
            ..PageFields::default()
        };
        assert!(unavailable_after_passed(
            &fields("unavailable_after: 2026-11-01"),
            today
        ));
        assert!(!unavailable_after_passed(
            &fields("unavailable_after: 2026-12-02"),
            today
        ));
        assert!(!unavailable_after_passed(
            &fields("unavailable_after: 2027-01-01"),
            today
        ));
        assert!(!unavailable_after_passed(
            &fields("unavailable_after: whenever"),
            today
        ));
        // Addressed to another bot only.
        assert!(!unavailable_after_passed(
            &fields("bingbot: unavailable_after: 2020-01-01"),
            today
        ));
        let header = PageFields {
            x_robots_tag: Some("unavailable_after: 25 Jun 2010 15:00:00 PST".into()),
            ..PageFields::default()
        };
        assert!(unavailable_after_passed(&header, today));
    }
}
