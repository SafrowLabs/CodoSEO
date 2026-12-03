//! The rendered JavaScript sample: after a monitored crawl, a few of the site's key pages are
//! rendered in headless Chrome and compared with their HTML as served. It is a sample, not a
//! rendered crawl.
//!
//! - [`compare`]: the HTML as served against the HTML after rendering (both read by the
//!   crawler's own extractor), as a small, bounded [`RenderResult`] and the
//!   [`CheckId::RENDER`](codoseo_core::check::CheckId::RENDER) findings it fires. The findings
//!   are notices kept with the sample: never set on a crawl's pages, never counted in the
//!   health score.
//! - [`renderer`] and [`cdp`]: rendering one page through the Chrome DevTools Protocol.
//! - [`gateway`], the security boundary, run by the `render-gateway` role only: [`proxy`] (the
//!   browser's only way out, every address decision in [`guard`]), [`relay`] (the worker's
//!   token-gated way in to the browser) and [`token`] (their credentials).

pub mod admission;
pub mod cdp;
pub mod compare;
pub mod gateway;
pub mod guard;
pub mod head;
pub mod pipe;
pub mod proxy;
pub mod relay;
pub mod renderer;
pub mod report;
pub mod token;

pub use compare::{
    Pair, RenderResult, RenderStats, Side, compare, findings_from_mask, findings_mask,
};
