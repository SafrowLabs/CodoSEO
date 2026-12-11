//! Checks that need the whole crawl: duplicates, links to bad pages, orphans, canonical and
//! sitemap problems, and the two site-wide facts.

use std::collections::{HashMap, HashSet};
use std::hash::Hash;

use codoseo_core::check::{CheckId, IssueBits};
use codoseo_core::output::{CrawlOutput, OutboundKind, StopReason};
use codoseo_core::page::{Indexability, PageRecord};
use codoseo_core::simhash;
use url::Url;

use crate::{is_broken, is_redirect};

/// The Site-scope bits for every page, in page order. Needs `inlinks` to be set.
pub(crate) fn site_issues(out: &CrawlOutput) -> Vec<IssueBits> {
    let mut bits = vec![IssueBits::default(); out.pages.len()];
    let pages = &out.pages;

    duplicates(pages, &mut bits, CheckId::TitleDuplicate, |p| {
        normalised(p.fields.title.as_deref())
    });
    duplicates(pages, &mut bits, CheckId::DescriptionDuplicate, |p| {
        normalised(p.fields.meta_description.as_deref())
    });
    duplicates(pages, &mut bits, CheckId::H1Duplicate, |p| {
        normalised(p.fields.h1.first().map(String::as_str))
    });
    // Every H2 of the page, in order. A template's standard section ("Summary", "Related
    // posts") repeats one H2 on every page by design; pages whose whole outline is the same
    // say the same thing.
    duplicates(pages, &mut bits, CheckId::H2Duplicate, |p| {
        let outline: Vec<String> = p
            .fields
            .h2
            .iter()
            .filter_map(|h| normalised(Some(h)))
            .collect();
        (!outline.is_empty()).then_some(outline)
    });
    duplicates(pages, &mut bits, CheckId::ContentDuplicate, |p| {
        Some(p.fields.content_hash)
    });
    near_duplicates(pages, &mut bits);

    for e in &out.links.edges {
        if e.from == e.to {
            continue;
        }
        let target = &pages[e.to as usize];
        if is_broken(target) {
            bits[e.from as usize].insert(CheckId::LinksToBroken);
        } else if is_redirect(target) {
            bits[e.from as usize].insert(CheckId::LinksToRedirect);
        }
    }

    // What the checks after the crawl found gone, on every page that uses it.
    for target in &out.outbound.broken {
        let id = match target.kind {
            OutboundKind::Link => CheckId::LinksToBrokenExternal,
            OutboundKind::Image => CheckId::BrokenImages,
            OutboundKind::Script | OutboundKind::Stylesheet => CheckId::BrokenResources,
        };
        for &from in &target.from {
            if let Some(b) = bits.get_mut(from as usize) {
                b.insert(id);
            }
        }
    }

    // A crawl told to ignore robots.txt fetched the pages it disallows: the finding stays, since
    // that is what search engines will meet once the site is live.
    if let Some(ignored) = &out.robots_ignored {
        let blocked: HashSet<u64> = ignored.pages.iter().copied().collect();
        for (i, p) in pages.iter().enumerate() {
            if blocked.contains(&p.url_hash) {
                bits[i].insert(CheckId::BlockedByRobots);
            }
        }
    }

    let by_url: HashMap<&Url, &PageRecord> = pages.iter().map(|p| (&p.url, p)).collect();
    let sitemap_has_urls = out.sitemap.url_count > 0;
    // Each live, indexable page's own hreflang codes (lower-cased, `x-default` left out): the
    // languages it says it is in.
    let own_codes: HashMap<&Url, Vec<String>> = pages
        .iter()
        .filter(|p| p.is_html_ok() && p.indexability == Indexability::Indexable)
        .filter_map(|p| {
            let codes: Vec<String> = p
                .fields
                .hreflang
                .iter()
                .filter(|(code, u)| *u == p.url && !code.trim().eq_ignore_ascii_case("x-default"))
                .map(|(code, _)| code.trim().to_ascii_lowercase())
                .collect();
            (!codes.is_empty()).then_some((&p.url, codes))
        })
        .collect();

    for (i, p) in pages.iter().enumerate() {
        let b = &mut bits[i];
        // Hreflang alternates that are pages of this crawl. Ones on other sites (a ccTLD per
        // country) were not fetched, so nothing can be said about them.
        if p.is_html_ok() {
            for (_, target) in &p.fields.hreflang {
                if *target == p.url {
                    continue;
                }
                let Some(t) = by_url.get(target) else {
                    continue;
                };
                if !t.is_html_ok() || t.indexability != Indexability::Indexable {
                    b.insert(CheckId::HreflangToBroken);
                } else if !t.fields.hreflang.iter().any(|(_, back)| *back == p.url) {
                    b.insert(CheckId::HreflangNoReturn);
                }
            }
        }
        // Listed in the sitemap but never reached by links: a page with a depth was found
        // by following links (the origin, or a redirect target), so it isn't an orphan.
        if p.in_sitemap && p.depth.is_none() && p.inlinks == 0 {
            b.insert(CheckId::Orphan);
        }
        if let Some(target) = p.fields.canonical.as_ref().filter(|c| **c != p.url)
            && by_url
                .get(target)
                .is_some_and(|t| !(200..300).contains(&t.status))
        {
            b.insert(CheckId::CanonicalToNon200);
        }
        // The canonical names a page that names yet another canonical: search engines may not
        // follow the chain to its end.
        if let Some(target) = p.fields.canonical.as_ref().filter(|c| **c != p.url)
            && by_url.get(target).is_some_and(|t| {
                t.is_html_ok()
                    && t.fields
                        .canonical
                        .as_ref()
                        .is_some_and(|next| *next != t.url)
            })
        {
            b.insert(CheckId::CanonicalChain);
        }
        if p.is_html_ok() {
            hreflang_codes(p, &by_url, &own_codes, b);
            if let Some(pages) = p.fields.pagination.as_deref() {
                // A next or prev page of this crawl that is not a live, indexable page.
                let bad = |u: &Url| {
                    by_url
                        .get(u)
                        .is_some_and(|t| !t.is_html_ok() || t.fields.is_noindex())
                };
                if pages.next.iter().chain(&pages.prev).any(bad) {
                    b.insert(CheckId::PaginationToBroken);
                }
                // A page after the first (it has a prev) canonicalised to the first page of
                // the series: one with a next and no prev of its own.
                if pages.prev.is_some()
                    && let Some(c) = p.fields.canonical.as_ref().filter(|c| **c != p.url)
                    && by_url.get(c).is_some_and(|t| {
                        t.fields
                            .pagination
                            .as_deref()
                            .is_some_and(|tp| tp.next.is_some() && tp.prev.is_none())
                    })
                {
                    b.insert(CheckId::PaginationCanonicalToFirst);
                }
            }
        }
        if p.in_sitemap {
            if !(200..300).contains(&p.status) {
                b.insert(CheckId::SitemapNon200);
            }
            match p.indexability {
                Indexability::Noindex => b.insert(CheckId::SitemapNoindex),
                Indexability::Canonicalised => b.insert(CheckId::SitemapCanonicalised),
                _ => {}
            }
        } else if sitemap_has_urls && p.indexability == Indexability::Indexable {
            b.insert(CheckId::NotInSitemap);
        }
    }
    bits
}

/// Sets `hreflang_return_code_mismatch` on `p` when it names another page of the crawl under a
/// code that page doesn't use for itself (it lists itself as `fr`, this page calls it `de`).
/// Pages that list no code for themselves are left to `hreflang_missing_self`.
fn hreflang_codes(
    p: &PageRecord,
    by_url: &HashMap<&Url, &PageRecord>,
    own_codes: &HashMap<&Url, Vec<String>>,
    b: &mut IssueBits,
) {
    let mismatch = p.fields.hreflang.iter().any(|(code, target)| {
        let code = code.trim().to_ascii_lowercase();
        *target != p.url
            && code != "x-default"
            && by_url.contains_key(target)
            && own_codes
                .get(target)
                .is_some_and(|theirs| !theirs.contains(&code))
    });
    if mismatch {
        b.insert(CheckId::HreflangReturnCodeMismatch);
    }
}

/// The site-wide checks that fire; each counts as 1 and sets no page bit.
pub(crate) fn site_wide_issues(out: &CrawlOutput) -> Vec<CheckId> {
    let mut fired = Vec::new();
    // Also when the crawl went past robots.txt because the owner asked it to.
    if out.stop == StopReason::RobotsBlocked
        || out.robots_ignored.as_ref().is_some_and(|r| r.blocks_site)
    {
        fired.push(CheckId::RobotsBlocksSite);
    }
    if out.sitemap.url_count == 0 {
        fired.push(CheckId::SitemapMissing);
    }
    if out.signals.home_variants.iter().any(|v| !v.ok) {
        fired.push(CheckId::HomeVariantBroken);
    }
    fired
}

/// The most bits two pages' [`simhash`] fingerprints may differ in for the pages to count as
/// nearly the same. Pages that share about nine in ten of their three-word runs land within it;
/// pages on one template that say different things land far outside (see the tests).
pub const NEAR_DUPLICATE_BITS: u32 = 6;

/// Sets `near_duplicate` on every live, indexable HTML page whose main text is nearly the same
/// as another such page's. A pair is left out when the two are exact copies (that is
/// `content_duplicate`), when one canonicalises to the other or both name the same canonical,
/// and when one lists the other as a language alternate.
///
/// Every pair is compared: one XOR and a popcount each, about 50 million for 10,000 pages.
fn near_duplicates(pages: &[PageRecord], bits: &mut [IssueBits]) {
    let fingerprinted: Vec<(usize, u64)> = pages
        .iter()
        .enumerate()
        .filter(|(_, p)| p.is_html_ok() && p.indexability == Indexability::Indexable)
        .filter(|(_, p)| p.fields.word_count >= simhash::MIN_WORDS)
        .filter_map(|(i, p)| Some((i, p.fields.content_simhash?)))
        .collect();
    let mut near = vec![false; fingerprinted.len()];
    for (x, &(i, a)) in fingerprinted.iter().enumerate() {
        for (y, &(j, b)) in fingerprinted.iter().enumerate().skip(x + 1) {
            if (near[x] && near[y]) || simhash::distance(a, b) > NEAR_DUPLICATE_BITS {
                continue;
            }
            if !meant_alike(&pages[i], &pages[j]) {
                near[x] = true;
                near[y] = true;
            }
        }
    }
    for (x, &(i, _)) in fingerprinted.iter().enumerate() {
        if near[x] {
            bits[i].insert(CheckId::NearDuplicate);
        }
    }
}

/// Two pages that are alike on purpose, or already reported as exact copies.
fn meant_alike(a: &PageRecord, b: &PageRecord) -> bool {
    let (fa, fb) = (&a.fields, &b.fields);
    fa.content_hash == fb.content_hash
        || fa.canonical.as_ref() == Some(&b.url)
        || fb.canonical.as_ref() == Some(&a.url)
        || fa.canonical.is_some() && fa.canonical == fb.canonical
        || fa.hreflang.iter().any(|(_, u)| *u == b.url)
        || fb.hreflang.iter().any(|(_, u)| *u == a.url)
}

/// Trimmed and lower-cased; `None` when nothing is left.
fn normalised(text: Option<&str>) -> Option<String> {
    let t = text?.trim();
    (!t.is_empty()).then(|| t.to_lowercase())
}

/// Sets `id` on every page whose key is shared with another page. Only indexable HTML
/// pages take part; pages with no key (`None`) are left out.
fn duplicates<K: Hash + Eq>(
    pages: &[PageRecord],
    bits: &mut [IssueBits],
    id: CheckId,
    key: impl Fn(&PageRecord) -> Option<K>,
) {
    let eligible = |p: &PageRecord| p.is_html_ok() && p.indexability == Indexability::Indexable;
    let mut counts: HashMap<K, u32> = HashMap::new();
    for p in pages.iter().filter(|p| eligible(p)) {
        if let Some(k) = key(p) {
            *counts.entry(k).or_default() += 1;
        }
    }
    for (i, p) in pages.iter().enumerate() {
        if eligible(p) && key(p).is_some_and(|k| counts[&k] > 1) {
            bits[i].insert(id);
        }
    }
}
