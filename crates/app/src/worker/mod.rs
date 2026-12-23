//! The crawl worker: claims queued crawls from Postgres, runs them end to end (crawl → checks
//! → site policy → diff → synthetic probes → finalize), and drains in-flight work on shutdown.

pub mod access;
pub mod backlinks;
pub mod budget;
pub mod list;
pub mod live;
pub mod pagespeed;
pub mod probes;
pub mod prune;
pub mod render;
pub mod run;
pub mod site_policy;

pub use list::list_check_loop_once;
pub use probes::ProbeSettings;
pub use prune::prune_loop;
pub use run::{
    DEFAULT_MEMORY_BUDGET, DEFAULT_STOP_BUDGET, WorkerError, WorkerSettings,
    address_policy_for_mode, address_policy_from_env, requeue_stale_sweep, resolve_limits,
    stop_budget_from, worker_loop, worker_loop_once, worker_loop_once_with,
};
