//! The CodoSEO crawler. No database: the CLI, local MCP and the worker all use it directly.

pub use codoseo_core::output::*;

pub(crate) mod a11y;
pub mod backlinks;
pub mod botauth;
pub mod crawl;
pub mod extract;
pub mod fetch;
pub mod frontier;
pub mod guard;
pub(crate) mod head;
pub mod icon;
pub mod list;
pub mod llms;
pub mod markdown;
pub(crate) mod other_host;
pub(crate) mod outbound;
pub mod politeness;
pub mod preflight;
pub mod probe;
pub mod recheck;
pub(crate) mod record;
pub mod robots;
pub mod scope;
pub mod sitemap;
pub(crate) mod structured;
pub(crate) mod variants;
pub mod verify;
