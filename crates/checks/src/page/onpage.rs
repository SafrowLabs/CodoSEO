//! Title, description and heading checks. All need a readable HTML response, so a 404 page is
//! reported once (as `http_4xx`) and not again as having no title.

use codoseo_core::page::{PageFlags, PageRecord};
use codoseo_core::serp::{DESCRIPTION_LIMIT_PX, TITLE_LIMIT_PX, description_px, title_px};

use super::{char_len, is_blank, is_indexable};
use crate::Thresholds;

pub fn title_missing(p: &PageRecord) -> bool {
    p.is_html_ok() && is_blank(&p.fields.title)
}

pub fn title_too_long(p: &PageRecord, t: &Thresholds) -> bool {
    p.is_html_ok() && char_len(&p.fields.title) > usize::from(t.title_max)
}

pub fn title_too_short(p: &PageRecord, t: &Thresholds) -> bool {
    p.is_html_ok() && (1..usize::from(t.title_min)).contains(&char_len(&p.fields.title))
}

pub fn title_multiple(p: &PageRecord) -> bool {
    p.is_html_ok() && p.fields.title_count > 1
}

pub fn description_missing(p: &PageRecord) -> bool {
    p.is_html_ok() && is_blank(&p.fields.meta_description)
}

pub fn description_too_long(p: &PageRecord, t: &Thresholds) -> bool {
    p.is_html_ok() && char_len(&p.fields.meta_description) > usize::from(t.description_max)
}

pub fn description_too_short(p: &PageRecord, t: &Thresholds) -> bool {
    p.is_html_ok()
        && (1..usize::from(t.description_min)).contains(&char_len(&p.fields.meta_description))
}

pub fn h1_missing(p: &PageRecord) -> bool {
    p.is_html_ok() && p.fields.h1.iter().all(|h| h.trim().is_empty())
}

pub fn h1_multiple(p: &PageRecord) -> bool {
    p.is_html_ok() && p.fields.h1.len() > 1
}

/// A heading longer than this many characters is too long (Screaming Frog's default for H1 and
/// H2).
pub const MAX_HEADING_CHARS: usize = 70;

/// The trimmed text, `None` when blank.
fn text(t: &Option<String>) -> Option<&str> {
    t.as_deref().map(str::trim).filter(|t| !t.is_empty())
}

/// Wider than Google shows on desktop, as the SERP preview measures it.
pub fn title_too_wide(p: &PageRecord) -> bool {
    p.is_html_ok() && text(&p.fields.title).is_some_and(|t| title_px(t) > TITLE_LIMIT_PX)
}

pub fn description_too_wide(p: &PageRecord) -> bool {
    p.is_html_ok()
        && text(&p.fields.meta_description)
            .is_some_and(|d| description_px(d) > DESCRIPTION_LIMIT_PX)
}

/// Whitespace collapsed and lower-cased, for comparing two texts.
fn folded(t: &str) -> String {
    t.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// The title says exactly what the main (first) H1 says.
pub fn title_same_as_h1(p: &PageRecord) -> bool {
    if !p.is_html_ok() {
        return false;
    }
    let (Some(title), Some(h1)) = (text(&p.fields.title), p.fields.h1.first()) else {
        return false;
    };
    !h1.trim().is_empty() && folded(title) == folded(h1)
}

pub fn description_multiple(p: &PageRecord) -> bool {
    p.is_html_ok() && p.fields.flags.contains(PageFlags::MULTIPLE_DESCRIPTIONS)
}

pub fn title_outside_head(p: &PageRecord) -> bool {
    p.is_html_ok() && p.fields.flags.contains(PageFlags::TITLE_OUTSIDE_HEAD)
}

pub fn description_outside_head(p: &PageRecord) -> bool {
    p.is_html_ok() && p.fields.flags.contains(PageFlags::DESCRIPTION_OUTSIDE_HEAD)
}

fn too_long(headings: &[String]) -> bool {
    headings
        .iter()
        .any(|h| h.trim().chars().count() > MAX_HEADING_CHARS)
}

pub fn h1_too_long(p: &PageRecord) -> bool {
    p.is_html_ok() && too_long(&p.fields.h1)
}

/// An indexable page with no H2 at all. Pages kept out of search are left alone.
pub fn h2_missing(p: &PageRecord) -> bool {
    p.is_html_ok() && is_indexable(p) && p.fields.h2.iter().all(|h| h.trim().is_empty())
}

pub fn h2_too_long(p: &PageRecord) -> bool {
    p.is_html_ok() && too_long(&p.fields.h2)
}

pub fn headings_out_of_order(p: &PageRecord) -> bool {
    p.is_html_ok() && p.fields.flags.contains(PageFlags::HEADINGS_OUT_OF_ORDER)
}
