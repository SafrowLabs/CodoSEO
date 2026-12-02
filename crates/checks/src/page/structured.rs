//! Structured data checks: types and properties against the Schema.org vocabulary, Google's
//! rich result rules, and markup that can't be read. They read the summary the crawler keeps
//! per page ([`StructuredSummary`]); the detail per item is stored apart for the page view.
//! Only HTML pages that answered 200 are judged, and the rich result checks only on indexable
//! pages, the only ones that can show a rich result.
//!
//! [`StructuredSummary`]: codoseo_core::structured::StructuredSummary

use codoseo_core::page::PageRecord;
use codoseo_core::structured::StructuredFlags;

use super::is_indexable;

fn flagged(p: &PageRecord, flag: StructuredFlags) -> bool {
    p.is_html_ok() && p.fields.structured.flags.contains(flag)
}

pub fn schema_type_unknown(p: &PageRecord) -> bool {
    flagged(p, StructuredFlags::UNKNOWN_TYPE)
}

pub fn schema_property_unknown(p: &PageRecord) -> bool {
    flagged(p, StructuredFlags::UNKNOWN_PROPERTY)
}

pub fn rich_result_missing_required(p: &PageRecord) -> bool {
    is_indexable(p) && flagged(p, StructuredFlags::REQUIRED_MISSING)
}

pub fn rich_result_missing_recommended(p: &PageRecord) -> bool {
    is_indexable(p) && flagged(p, StructuredFlags::RECOMMENDED_MISSING)
}

pub fn structured_data_unreadable(p: &PageRecord) -> bool {
    flagged(p, StructuredFlags::UNREADABLE)
}
