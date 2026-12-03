//! Robots directives beyond noindex: a page-level nofollow, noarchive, nosnippet,
//! max-snippet:0 and a passed unavailable_after date, a meta refresh, a robots meta tag outside
//! the head, and a meta tag and `X-Robots-Tag` header that say opposite things.
//!
//! The directives are read from the stored meta robots and `X-Robots-Tag` values with
//! [`codoseo_core::page::directives_for`], as `noindex` and the AI answer eligibility read
//! them, so each applies only when it addresses every bot, Googlebot or CodoSEObot.

use codoseo_core::page::{PageFlags, PageRecord, directives_for};

const OUR_AGENTS: [&str; 2] = ["codoseobot", "googlebot"];

fn has(p: &PageRecord, words: &[&str]) -> bool {
    p.fields
        .our_directives()
        .iter()
        .any(|d| words.contains(&d.as_str()))
}

/// The snippet directives only matter on a page that can be indexed at all.
fn indexable_html(p: &PageRecord) -> bool {
    p.is_html_ok() && !p.fields.is_noindex()
}

/// `nofollow` or `none` for the whole page: search engines don't follow any of its links.
pub fn nofollow_page(p: &PageRecord) -> bool {
    p.is_html_ok() && p.fields.is_nofollow()
}

pub fn noarchive(p: &PageRecord) -> bool {
    indexable_html(p) && has(p, &["noarchive"])
}

pub fn nosnippet(p: &PageRecord) -> bool {
    indexable_html(p) && has(p, &["nosnippet"])
}

pub fn max_snippet_zero(p: &PageRecord) -> bool {
    indexable_html(p) && has(p, &["max-snippet:0"])
}

pub fn unavailable_after_past(p: &PageRecord) -> bool {
    indexable_html(p) && p.fields.flags.contains(PageFlags::UNAVAILABLE_AFTER_PAST)
}

pub fn meta_refresh(p: &PageRecord) -> bool {
    p.is_html_ok() && p.fields.flags.contains(PageFlags::META_REFRESH)
}

pub fn meta_refresh_redirect(p: &PageRecord) -> bool {
    p.is_html_ok() && p.fields.flags.contains(PageFlags::META_REFRESH_REDIRECT)
}

pub fn robots_meta_outside_head(p: &PageRecord) -> bool {
    p.is_html_ok() && p.fields.flags.contains(PageFlags::ROBOTS_META_OUTSIDE_HEAD)
}

/// The meta robots tag and the `X-Robots-Tag` header say opposite things: one `index` (or
/// `all`) and the other `noindex` (or `none`), or the same for `follow` and `nofollow`. Search
/// engines then follow the stricter one, which is rarely what both authors meant.
pub fn robots_conflict(p: &PageRecord) -> bool {
    if !p.is_html_ok() {
        return false;
    }
    let meta = directives_for(p.fields.meta_robots.as_deref(), &OUR_AGENTS);
    let header = directives_for(p.fields.x_robots_tag.as_deref(), &OUR_AGENTS);
    let says = |list: &[String], words: &[&str]| list.iter().any(|d| words.contains(&d.as_str()));
    let opposite = |yes: &[&str], no: &[&str]| {
        (says(&meta, yes) && says(&header, no)) || (says(&header, yes) && says(&meta, no))
    };
    opposite(&["index", "all"], &["noindex", "none"])
        || opposite(&["follow", "all"], &["nofollow", "none"])
}
