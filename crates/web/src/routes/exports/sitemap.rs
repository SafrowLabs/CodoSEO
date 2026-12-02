//! A sitemap built from a crawl, in the sitemaps.org format: one `<urlset>` file, or numbered
//! files and an index listing them once the pages pass either limit of one file (50,000 URLs
//! or 50 MB). Each `<url>` has its `<loc>` only: the crawl does not record when a page last
//! changed, so no `<lastmod>` is written rather than a made-up one.
//!
//! [`Planner`] splits the pages into files in one streamed pass over their URLs, keeping only
//! where each file starts and ends, so every file can then be written by reading its own range.

use std::fmt::Write;

/// The most URLs one sitemap file may list.
pub const MAX_URLS: usize = 50_000;
/// The most bytes one sitemap file may hold, uncompressed.
pub const MAX_BYTES: usize = 50 * 1024 * 1024;

pub const URLSET_OPEN: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
    <urlset xmlns=\"http://www.sitemaps.org/schemas/sitemap/0.9\">\n";
pub const URLSET_CLOSE: &str = "</urlset>\n";
const INDEX_OPEN: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
    <sitemapindex xmlns=\"http://www.sitemaps.org/schemas/sitemap/0.9\">\n";
const INDEX_CLOSE: &str = "</sitemapindex>\n";

/// How much one file may hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub urls: usize,
    pub bytes: usize,
}

impl Limits {
    pub const SITEMAPS_ORG: Limits = Limits {
        urls: MAX_URLS,
        bytes: MAX_BYTES,
    };
}

/// A URL as a sitemap `<loc>`: any byte outside printable ASCII percent-encoded (the protocol
/// wants URLs escaped), then `&`, `<`, `>`, `'` and `"` written as entities.
pub fn loc(url: &str) -> String {
    let mut out = String::with_capacity(url.len() + 8);
    for c in url.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\'' => out.push_str("&apos;"),
            '"' => out.push_str("&quot;"),
            '!'..='~' => out.push(c),
            _ => {
                let mut buf = [0u8; 4];
                for b in c.encode_utf8(&mut buf).bytes() {
                    let _ = write!(out, "%{b:02X}");
                }
            }
        }
    }
    out
}

/// One `<url>` entry, with its line break.
pub fn entry(url: &str) -> String {
    format!("<url><loc>{}</loc></url>\n", loc(url))
}

/// The file name of part `n` (from 1) of a split sitemap, as the index lists it.
pub fn part_name(n: usize) -> String {
    format!("sitemap-{n}.xml")
}

/// The index of a sitemap split into `parts` files, each at `origin` (ending in `/`) under its
/// [`part_name`].
pub fn index(origin: &str, parts: usize) -> String {
    let mut out = String::from(INDEX_OPEN);
    for n in 1..=parts {
        let _ = writeln!(
            out,
            "<sitemap><loc>{}</loc></sitemap>",
            loc(&format!("{origin}{}", part_name(n)))
        );
    }
    out.push_str(INDEX_CLOSE);
    out
}

/// One file of a split sitemap: the pages with `after < pages.id <= last`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Part {
    pub after: i64,
    pub last: i64,
    pub urls: usize,
}

/// Splits pages, fed in `pages.id` order, into files within `limits`.
#[derive(Debug)]
pub struct Planner {
    limits: Limits,
    parts: Vec<Part>,
    /// The file being filled: its start, last page, URL count and bytes so far.
    current: Option<(i64, i64, usize, usize)>,
    /// The last page of the previous file.
    after: i64,
}

impl Planner {
    pub fn new(limits: Limits) -> Planner {
        Planner {
            limits,
            parts: Vec::new(),
            current: None,
            after: 0,
        }
    }

    pub fn add(&mut self, id: i64, url: &str) {
        let size = entry(url).len();
        let frame = URLSET_OPEN.len() + URLSET_CLOSE.len();
        if let Some((start, last, urls, bytes)) = self.current
            && (urls + 1 > self.limits.urls || bytes + size > self.limits.bytes)
        {
            self.parts.push(Part {
                after: start,
                last,
                urls,
            });
            self.after = last;
            self.current = None;
        }
        let (start, _, urls, bytes) = self.current.unwrap_or((self.after, 0, 0, frame));
        self.current = Some((start, id, urls + 1, bytes + size));
    }

    /// The files, in order; none when no page was added.
    pub fn finish(mut self) -> Vec<Part> {
        if let Some((start, last, urls, _)) = self.current {
            self.parts.push(Part {
                after: start,
                last,
                urls,
            });
        }
        self.parts
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codoseo_crawler::sitemap::{SitemapKind, parse_sitemap};

    fn urlset(urls: &[&str]) -> String {
        let mut out = URLSET_OPEN.to_owned();
        for u in urls {
            out.push_str(&entry(u));
        }
        out.push_str(URLSET_CLOSE);
        out
    }

    #[test]
    fn locs_are_escaped_and_ascii() {
        assert_eq!(
            loc("https://e.com/a?x=1&y=<2>'\""),
            "https://e.com/a?x=1&amp;y=&lt;2&gt;&apos;&quot;"
        );
        // The crawl stores URLs already percent-encoded; anything that slipped through is
        // encoded here, byte by byte.
        assert_eq!(loc("https://e.com/café"), "https://e.com/caf%C3%A9");
        assert_eq!(loc("https://e.com/a b"), "https://e.com/a%20b");
        assert!(loc("https://e.com/日本").is_ascii());
    }

    #[test]
    fn a_sitemap_round_trips_through_the_parser() {
        let urls = [
            "https://e.com/",
            "https://e.com/a?x=1&y=2",
            "https://e.com/caf%C3%A9",
            "https://e.com/q?s=<b>",
        ];
        let xml = urlset(&urls);
        let doc = parse_sitemap(xml.as_bytes()).expect("parses");
        assert_eq!(doc.kind, SitemapKind::UrlSet);
        assert_eq!(doc.locs, urls);
        assert_eq!(doc.lastmod.with, 0, "no lastmod is written");

        // Non-ASCII in, percent-encoded out, and the parser reads the encoded form.
        let doc = parse_sitemap(urlset(&["https://e.com/café"]).as_bytes()).unwrap();
        assert_eq!(doc.locs, ["https://e.com/caf%C3%A9"]);
    }

    #[test]
    fn an_index_round_trips_through_the_parser() {
        let xml = index("https://e.com/", 3);
        let doc = parse_sitemap(xml.as_bytes()).expect("parses");
        assert_eq!(doc.kind, SitemapKind::Index);
        assert_eq!(
            doc.locs,
            [
                "https://e.com/sitemap-1.xml",
                "https://e.com/sitemap-2.xml",
                "https://e.com/sitemap-3.xml"
            ]
        );
    }

    #[test]
    fn one_file_holds_everything_under_the_limits() {
        let mut p = Planner::new(Limits::SITEMAPS_ORG);
        for id in [3, 5, 9] {
            p.add(id, "https://e.com/x");
        }
        assert_eq!(
            p.finish(),
            [Part {
                after: 0,
                last: 9,
                urls: 3
            }]
        );
        assert!(Planner::new(Limits::SITEMAPS_ORG).finish().is_empty());
    }

    #[test]
    fn files_split_at_the_url_limit() {
        let mut p = Planner::new(Limits {
            urls: 2,
            bytes: MAX_BYTES,
        });
        for id in 1..=5 {
            p.add(id * 10, "https://e.com/x");
        }
        assert_eq!(
            p.finish(),
            [
                Part {
                    after: 0,
                    last: 20,
                    urls: 2
                },
                Part {
                    after: 20,
                    last: 40,
                    urls: 2
                },
                Part {
                    after: 40,
                    last: 50,
                    urls: 1
                },
            ]
        );
    }

    #[test]
    fn files_split_at_the_byte_limit() {
        let one = entry("https://e.com/x").len();
        let frame = URLSET_OPEN.len() + URLSET_CLOSE.len();
        // Room for exactly two entries per file.
        let limits = Limits {
            urls: MAX_URLS,
            bytes: frame + 2 * one,
        };
        let mut p = Planner::new(limits);
        for id in 1..=3 {
            p.add(id, "https://e.com/x");
        }
        let parts = p.finish();
        assert_eq!(parts.len(), 2);
        assert_eq!((parts[0].urls, parts[1].urls), (2, 1));
        // Each planned file really is within the byte limit.
        let two = urlset(&["https://e.com/x", "https://e.com/x"]);
        assert_eq!(two.len(), limits.bytes);
    }
}
