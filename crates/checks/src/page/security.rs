//! Security checks: the protective response headers, forms that send over plain HTTP, links that
//! open another site in a new tab with access back to this one, and protocol-relative
//! addresses. They read [`PageFlags`] the crawler sets from the final response's headers and
//! the raw HTML; only HTML pages that answered 200 are judged.

use codoseo_core::page::{PageFlags, PageRecord};

fn flagged(p: &PageRecord, flag: PageFlags) -> bool {
    p.is_html_ok() && p.fields.flags.contains(flag)
}

/// Browsers only honour the header over HTTPS, so an HTTP page is left to `not_https`.
pub fn hsts_missing(p: &PageRecord) -> bool {
    p.url.scheme() == "https" && flagged(p, PageFlags::NO_HSTS)
}

pub fn csp_missing(p: &PageRecord) -> bool {
    flagged(p, PageFlags::NO_CSP)
}

pub fn content_type_options_missing(p: &PageRecord) -> bool {
    flagged(p, PageFlags::NO_NOSNIFF)
}

/// Neither `X-Frame-Options` nor a `frame-ancestors` rule in the `Content-Security-Policy`
/// header, which replaces it.
pub fn frame_options_missing(p: &PageRecord) -> bool {
    flagged(p, PageFlags::NO_FRAME_PROTECTION)
}

pub fn referrer_policy_missing(p: &PageRecord) -> bool {
    flagged(p, PageFlags::NO_REFERRER_POLICY)
}

pub fn insecure_form(p: &PageRecord) -> bool {
    flagged(p, PageFlags::INSECURE_FORM)
}

pub fn unsafe_cross_origin_links(p: &PageRecord) -> bool {
    flagged(p, PageFlags::UNSAFE_BLANK_LINK)
}

pub fn protocol_relative_urls(p: &PageRecord) -> bool {
    flagged(p, PageFlags::PROTOCOL_RELATIVE)
}
