//! Checks that look at one page on its own.
//!
//! Each check is a `fn(&PageRecord) -> bool`, kept in the file for its group:
//!
//! - `response.rs`: Response and Indexability checks
//! - `onpage.rs`: title, description and heading checks
//! - `content.rs`: thin content and image alt text
//! - `technical.rs`: Technical checks, plus the Links page checks (`no_internal_outlinks`,
//!   `nofollow_internal_links`, `deep_page`)
//! - `url.rs`: the page's own address (`url_*`)
//! - `security.rs`: security headers, insecure forms, unsafe and protocol-relative links
//! - `social.rs`: Open Graph, plus the Schema checks (`jsonld_invalid`, `hreflang_missing_self`)
//! - `structured.rs`: structured data against Schema.org and Google's rich result rules
//! - `canonical.rs`: canonical and pagination markup (several, relative, outside the head)
//! - `directives.rs`: robots directives beyond noindex, meta refresh, robots meta placement
//! - `accessibility.rs`: the accessibility checks of the raw HTML (`a11y_*`)

mod accessibility;
mod canonical;
mod content;
mod directives;
mod onpage;
mod response;
mod security;
mod social;
mod structured;
mod technical;
mod url;

use codoseo_core::check::{CheckId, IssueBits};
use codoseo_core::page::PageRecord;

use crate::Thresholds;

type PageCheck = fn(&PageRecord) -> bool;
type ThresholdCheck = fn(&PageRecord, &Thresholds) -> bool;

/// The Page-scope checks whose verdict depends on the [`Thresholds`], in `CheckId` order. Each
/// reads only page fields the database keeps, so a policy save can run them again on a stored
/// crawl.
const THRESHOLD_CHECKS: [(CheckId, ThresholdCheck); 8] = [
    (CheckId::RedirectChain, response::redirect_chain),
    (CheckId::TitleTooLong, onpage::title_too_long),
    (CheckId::TitleTooShort, onpage::title_too_short),
    (CheckId::DescriptionTooLong, onpage::description_too_long),
    (CheckId::DescriptionTooShort, onpage::description_too_short),
    (CheckId::ThinContent, content::thin_content),
    (CheckId::ImagesMissingAlt, content::images_missing_alt),
    (CheckId::SlowResponse, technical::slow_response),
];

/// The checks the [`Thresholds`] change.
pub const THRESHOLD_CHECK_IDS: [CheckId; 8] = {
    let mut ids = [CheckId::Http4xx; 8];
    let mut i = 0;
    while i < 8 {
        ids[i] = THRESHOLD_CHECKS[i].0;
        i += 1;
    }
    ids
};

/// The issue bits of [`THRESHOLD_CHECK_IDS`].
pub fn threshold_mask() -> IssueBits {
    IssueBits::from_checks(&THRESHOLD_CHECK_IDS)
}

/// The threshold checks ([`THRESHOLD_CHECK_IDS`]) that fail on this page under `t`.
pub fn threshold_issues(page: &PageRecord, t: &Thresholds) -> IssueBits {
    let mut bits = IssueBits::default();
    for (id, check) in THRESHOLD_CHECKS {
        if check(page, t) {
            bits.insert(id);
        }
    }
    bits
}

/// Every other Page-scope check, in `CheckId` order.
const PAGE_CHECKS: [(CheckId, PageCheck); 90] = [
    (CheckId::Http4xx, response::http_4xx),
    (CheckId::Http5xx, response::http_5xx),
    (CheckId::FetchFailed, response::fetch_failed),
    (CheckId::RedirectLoop, response::redirect_loop),
    (CheckId::Redirected, response::redirected),
    (CheckId::Noindex, response::noindex),
    (CheckId::Canonicalised, response::canonicalised),
    (CheckId::CanonicalMissing, response::canonical_missing),
    (CheckId::BlockedByRobots, response::blocked_by_robots),
    (CheckId::TitleMissing, onpage::title_missing),
    (CheckId::TitleMultiple, onpage::title_multiple),
    (CheckId::DescriptionMissing, onpage::description_missing),
    (CheckId::H1Missing, onpage::h1_missing),
    (CheckId::H1Multiple, onpage::h1_multiple),
    (CheckId::NoInternalOutlinks, technical::no_internal_outlinks),
    (
        CheckId::NofollowInternalLinks,
        technical::nofollow_internal_links,
    ),
    (CheckId::DeepPage, technical::deep_page),
    (CheckId::MixedContent, technical::mixed_content),
    (CheckId::NotHttps, technical::not_https),
    (CheckId::OgMissing, social::og_missing),
    (CheckId::JsonldInvalid, social::jsonld_invalid),
    (CheckId::HreflangMissingSelf, social::hreflang_missing_self),
    (CheckId::HreflangInvalidCode, social::hreflang_invalid_code),
    (CheckId::UrlUppercase, url::url_uppercase),
    (CheckId::UrlUnderscores, url::url_underscores),
    (CheckId::UrlSpaces, url::url_spaces),
    (CheckId::UrlNonAscii, url::url_non_ascii),
    (CheckId::UrlRepeatedSlashes, url::url_repeated_slashes),
    (CheckId::UrlRepeatedPath, url::url_repeated_path),
    (CheckId::UrlTooLong, url::url_too_long),
    (CheckId::UrlParameters, url::url_parameters),
    (CheckId::UrlInternalSearch, url::url_internal_search),
    (CheckId::UrlTrackingParameters, url::url_tracking_parameters),
    (CheckId::HstsMissing, security::hsts_missing),
    (CheckId::CspMissing, security::csp_missing),
    (
        CheckId::ContentTypeOptionsMissing,
        security::content_type_options_missing,
    ),
    (
        CheckId::FrameOptionsMissing,
        security::frame_options_missing,
    ),
    (
        CheckId::ReferrerPolicyMissing,
        security::referrer_policy_missing,
    ),
    (CheckId::InsecureForm, security::insecure_form),
    (
        CheckId::UnsafeCrossOriginLinks,
        security::unsafe_cross_origin_links,
    ),
    (
        CheckId::ProtocolRelativeUrls,
        security::protocol_relative_urls,
    ),
    (CheckId::TitleTooWide, onpage::title_too_wide),
    (CheckId::DescriptionTooWide, onpage::description_too_wide),
    (CheckId::TitleSameAsH1, onpage::title_same_as_h1),
    (CheckId::DescriptionMultiple, onpage::description_multiple),
    (CheckId::TitleOutsideHead, onpage::title_outside_head),
    (
        CheckId::DescriptionOutsideHead,
        onpage::description_outside_head,
    ),
    (CheckId::H1TooLong, onpage::h1_too_long),
    (CheckId::H2Missing, onpage::h2_missing),
    (CheckId::H2TooLong, onpage::h2_too_long),
    (CheckId::HeadingsOutOfOrder, onpage::headings_out_of_order),
    (CheckId::SchemaTypeUnknown, structured::schema_type_unknown),
    (
        CheckId::SchemaPropertyUnknown,
        structured::schema_property_unknown,
    ),
    (
        CheckId::RichResultMissingRequired,
        structured::rich_result_missing_required,
    ),
    (
        CheckId::RichResultMissingRecommended,
        structured::rich_result_missing_recommended,
    ),
    (
        CheckId::StructuredDataUnreadable,
        structured::structured_data_unreadable,
    ),
    (CheckId::CanonicalMultiple, canonical::canonical_multiple),
    (
        CheckId::CanonicalConflicting,
        canonical::canonical_conflicting,
    ),
    (CheckId::CanonicalRelative, canonical::canonical_relative),
    (CheckId::CanonicalFragment, canonical::canonical_fragment),
    (
        CheckId::CanonicalOutsideHead,
        canonical::canonical_outside_head,
    ),
    (
        CheckId::CanonicalHeaderMismatch,
        canonical::canonical_header_mismatch,
    ),
    (
        CheckId::HreflangXDefaultMissing,
        social::hreflang_x_default_missing,
    ),
    (CheckId::HreflangDuplicate, social::hreflang_duplicate),
    (
        CheckId::HreflangLangMismatch,
        social::hreflang_lang_mismatch,
    ),
    (CheckId::PaginationMultiple, canonical::pagination_multiple),
    (CheckId::OgIncomplete, social::og_incomplete),
    (CheckId::OgUrlMismatch, social::og_url_mismatch),
    (CheckId::OgDuplicate, social::og_duplicate),
    (CheckId::TwitterCardMissing, social::twitter_card_missing),
    (CheckId::TwitterCardInvalid, social::twitter_card_invalid),
    (CheckId::OgImageInsecure, social::og_image_insecure),
    (CheckId::NofollowPage, directives::nofollow_page),
    (CheckId::Noarchive, directives::noarchive),
    (CheckId::Nosnippet, directives::nosnippet),
    (CheckId::MaxSnippetZero, directives::max_snippet_zero),
    (
        CheckId::UnavailableAfterPast,
        directives::unavailable_after_past,
    ),
    (CheckId::MetaRefresh, directives::meta_refresh),
    (
        CheckId::MetaRefreshRedirect,
        directives::meta_refresh_redirect,
    ),
    (
        CheckId::RobotsMetaOutsideHead,
        directives::robots_meta_outside_head,
    ),
    (CheckId::RobotsConflict, directives::robots_conflict),
    (CheckId::A11yLangMissing, accessibility::lang_missing),
    (CheckId::A11yZoomDisabled, accessibility::zoom_disabled),
    (
        CheckId::A11yFieldUnlabelled,
        accessibility::field_unlabelled,
    ),
    (CheckId::A11yLinkUnnamed, accessibility::link_unnamed),
    (CheckId::A11yButtonUnnamed, accessibility::button_unnamed),
    (CheckId::A11yIframeUntitled, accessibility::iframe_untitled),
    (CheckId::A11yDuplicateIdRef, accessibility::duplicate_id_ref),
    (
        CheckId::A11yTabindexPositive,
        accessibility::tabindex_positive,
    ),
    (CheckId::A11yRoleInvalid, accessibility::role_invalid),
];

/// The Page-scope checks that fail on this page, under the default thresholds.
pub fn page_issues(page: &PageRecord) -> IssueBits {
    page_issues_with(page, &Thresholds::DEFAULT)
}

/// The Page-scope checks that fail on this page under `t`.
pub fn page_issues_with(page: &PageRecord, t: &Thresholds) -> IssueBits {
    let mut bits = threshold_issues(page, t);
    for (id, check) in PAGE_CHECKS {
        if check(page) {
            bits.insert(id);
        }
    }
    bits
}

/// An indexable page: the checks about search appearance only apply to these.
fn is_indexable(page: &PageRecord) -> bool {
    page.indexability == codoseo_core::page::Indexability::Indexable
}

fn is_blank(text: &Option<String>) -> bool {
    text.as_deref().is_none_or(|t| t.trim().is_empty())
}

/// Length in characters after trimming; 0 for missing or blank text.
fn char_len(text: &Option<String>) -> usize {
    text.as_deref().map_or(0, |t| t.trim().chars().count())
}
