//! Accessibility checks: what the extractor found in the raw HTML ([`A11yCounts`]). Only HTML
//! pages that answered 200 are judged. They never count in the health score; with
//! `images_missing_alt` they make up the accessibility score ([`crate::accessibility`]).
//!
//! [`A11yCounts`]: codoseo_core::page::A11yCounts

use codoseo_core::page::{A11yCounts, PageRecord};

fn counted(p: &PageRecord, f: impl Fn(&A11yCounts) -> bool) -> bool {
    p.is_html_ok() && f(&p.fields.a11y)
}

pub fn lang_missing(p: &PageRecord) -> bool {
    counted(p, |a| a.lang_missing)
}

pub fn zoom_disabled(p: &PageRecord) -> bool {
    counted(p, |a| a.zoom_disabled)
}

pub fn field_unlabelled(p: &PageRecord) -> bool {
    counted(p, |a| a.unlabelled_fields > 0)
}

pub fn link_unnamed(p: &PageRecord) -> bool {
    counted(p, |a| a.unnamed_links > 0)
}

pub fn button_unnamed(p: &PageRecord) -> bool {
    counted(p, |a| a.unnamed_buttons > 0)
}

pub fn iframe_untitled(p: &PageRecord) -> bool {
    counted(p, |a| a.untitled_iframes > 0)
}

pub fn duplicate_id_ref(p: &PageRecord) -> bool {
    counted(p, |a| a.duplicate_id_refs > 0)
}

pub fn tabindex_positive(p: &PageRecord) -> bool {
    counted(p, |a| a.positive_tabindex > 0)
}

pub fn role_invalid(p: &PageRecord) -> bool {
    counted(p, |a| a.invalid_roles > 0)
}
