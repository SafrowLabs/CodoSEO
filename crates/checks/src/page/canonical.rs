//! Canonical and pagination markup on one page: several canonicals, a relative or fragment
//! address, a canonical outside the head or one the `Link` header contradicts, and more than one
//! next or prev link. They read [`PageFlags`] the crawler sets; only HTML pages that answered
//! 200 are judged. The checks that follow a canonical or a next link to the page it names are
//! in `site.rs`.

use codoseo_core::page::{PageFlags, PageRecord};

fn flagged(p: &PageRecord, flag: PageFlags) -> bool {
    p.is_html_ok() && p.fields.flags.contains(flag)
}

pub fn canonical_multiple(p: &PageRecord) -> bool {
    flagged(p, PageFlags::CANONICAL_MULTIPLE)
}

pub fn canonical_conflicting(p: &PageRecord) -> bool {
    flagged(p, PageFlags::CANONICAL_CONFLICTING)
}

pub fn canonical_relative(p: &PageRecord) -> bool {
    flagged(p, PageFlags::CANONICAL_RELATIVE)
}

pub fn canonical_fragment(p: &PageRecord) -> bool {
    flagged(p, PageFlags::CANONICAL_FRAGMENT)
}

pub fn canonical_outside_head(p: &PageRecord) -> bool {
    flagged(p, PageFlags::CANONICAL_OUTSIDE_HEAD)
}

pub fn canonical_header_mismatch(p: &PageRecord) -> bool {
    flagged(p, PageFlags::CANONICAL_HEADER_MISMATCH)
}

pub fn pagination_multiple(p: &PageRecord) -> bool {
    flagged(p, PageFlags::PAGINATION_MULTIPLE)
}
