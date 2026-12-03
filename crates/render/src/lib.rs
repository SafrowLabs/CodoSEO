//! The rendered JavaScript sample: after a monitored crawl, a few of the site's key pages are
//! rendered in headless Chrome and compared with their HTML as served. It is a sample, not a
//! rendered crawl.
//!
//! This crate holds the parts that need no browser: [`compare`], which turns the HTML as served
//! and the HTML after rendering (both read by the crawler's own extractor) into a small, bounded
//! [`RenderResult`] and the [`CheckId::RENDER`](codoseo_core::check::CheckId::RENDER) findings
//! it fires. The findings are notices kept with the sample: never set on a crawl's pages, never
//! counted in the health score.

pub mod compare;

pub use compare::{
    Pair, RenderResult, RenderStats, Side, compare, findings_from_mask, findings_mask,
};
