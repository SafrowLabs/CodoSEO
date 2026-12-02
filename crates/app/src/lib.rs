//! The `codoseo` binary's internals, as a library so integration tests can exercise the
//! worker loop directly instead of only through the compiled binary.

pub mod alerts;
pub mod cli;
pub mod digest;
pub mod jobs;
pub mod list_check;
pub mod recheck;
pub mod scheduler;
pub mod telemetry;
pub mod worker;
