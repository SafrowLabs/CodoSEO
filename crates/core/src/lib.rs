//! Shared types for CodoSEO. No I/O lives here.

pub mod access;
pub mod audit;
pub mod backlink;
pub mod change;
pub mod check;
pub mod crawl;
pub mod crawl_settings;
pub mod graph;
pub mod list_check;
pub mod output;
pub mod page;
pub mod pagespeed;
pub mod pattern;
pub mod plan;
pub mod report;
pub mod serp;
pub mod simhash;
pub mod sitemap;
pub mod snapshot;
pub mod structured;
pub mod svss;
pub mod url;

pub use ::url::Url;
