//! `codoseo all`: the self-hosted single process. Applies migrations, then runs the web app and
//! a crawl worker, a job runner and the scheduler side by side until SIGTERM or Ctrl-C.

use std::net::SocketAddr;

use clap::Args;
use codoseo_store::crawl_queue::CrawlQueue;
use codoseo_store::jobs::JobQueue;
use tokio_util::sync::CancellationToken;

use super::web::{cancel_on_signal, prepare, serve, start_metrics};
use super::{CliError, Outcome};
use crate::jobs::{JobContext, job_loop};
use crate::worker::{
    DEFAULT_MEMORY_BUDGET, WorkerSettings, address_policy_from_env, prune_loop,
    requeue_stale_sweep, worker_loop,
};

#[derive(Debug, Args)]
pub struct AllArgs {
    /// Address to listen on (overrides CODOSEO_BIND, default 0.0.0.0:8080)
    #[arg(long)]
    pub bind: Option<SocketAddr>,
    /// Google PageSpeed Insights API key (overrides CODOSEO_PSI_KEY): tests the main pages of
    /// each monitored crawl for page speed and Core Web Vitals.
    #[arg(long, value_name = "KEY")]
    pub psi_key: Option<String>,
}

pub async fn run(args: AllArgs) -> Outcome {
    let state = prepare(args.bind, args.psi_key.as_deref())?;
    codoseo_store::pool::migrate(&state.pool)
        .await
        .map_err(|e| CliError::msg(format!("migration failed: {e}")))?;

    let shutdown = CancellationToken::new();
    cancel_on_signal(shutdown.clone());
    start_metrics(
        &state.pool,
        &shutdown,
        Some(crate::worker::budget::memory_budget_bytes(
            DEFAULT_MEMORY_BUDGET,
        )),
    )
    .await?;

    let pool = state.pool.clone();
    let crawl_queue = CrawlQueue::new(pool.clone());
    let job_queue = JobQueue::new(pool.clone());
    let worker_id = format!(
        "{}-{}",
        std::env::var("HOSTNAME").unwrap_or_else(|_| "codoseo".to_owned()),
        std::process::id()
    );
    let jobs = JobContext::from_config(pool.clone(), state.mailer.clone(), &state.config);
    let job_runner = tokio::spawn(job_loop(
        jobs,
        job_queue.clone(),
        worker_id.clone(),
        shutdown.clone(),
    ));
    let sweep = tokio::spawn(requeue_stale_sweep(crawl_queue.clone(), shutdown.clone()));
    // Deletes older crawls' per-page rows that finalize queued; a batch cut off rolls back.
    let prune = tokio::spawn(prune_loop(pool.clone(), shutdown.clone()));
    let worker_settings =
        WorkerSettings::from_env(&state.config.secret_key).with_psi_key(args.psi_key.as_deref());
    let psi = crate::worker::pagespeed::spawn(&pool, &worker_id, &worker_settings, &shutdown);
    let backlinks =
        crate::worker::backlinks::spawn(&pool, &worker_id, address_policy_from_env(), &shutdown);
    let render = crate::worker::render::spawn(
        &pool,
        &worker_id,
        &worker_settings,
        address_policy_from_env(),
        &shutdown,
    );
    let worker = {
        let shutdown = shutdown.clone();
        tokio::spawn(async move {
            worker_loop(
                &pool,
                &crawl_queue,
                &job_queue,
                &worker_id,
                DEFAULT_MEMORY_BUDGET,
                address_policy_from_env(),
                worker_settings,
                shutdown,
            )
            .await;
        })
    };
    let scheduler = crate::scheduler::spawn(&state.pool, &state.config, &shutdown);
    let outcome = serve(state, shutdown.clone()).await;
    shutdown.cancel();
    // Each finishes what it is doing, as before; the worker hands its crawl back within its stop
    // budget (`CODOSEO_STOP_BUDGET_SECS`).
    if let Some(scheduler) = scheduler {
        let _ = scheduler.await;
    }
    let _ = worker.await;
    for task in render.into_iter().chain(psi).chain(backlinks) {
        let _ = task.await;
    }
    let _ = job_runner.await;
    sweep.abort();
    prune.abort();
    outcome
}
