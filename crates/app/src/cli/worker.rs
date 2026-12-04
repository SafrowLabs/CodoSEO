//! `codoseo worker`: claims crawls from Postgres and runs them until `SIGTERM`.

use clap::Args;
use codoseo_store::crawl_queue::CrawlQueue;
use codoseo_store::jobs::JobQueue;
use tokio_util::sync::CancellationToken;

use crate::jobs::{JobContext, job_loop};
use crate::worker::finish_within_budget;
use crate::worker::{
    DEFAULT_MEMORY_BUDGET, WorkerSettings, address_policy_from_env, prune_loop,
    requeue_stale_sweep, worker_loop,
};

use super::web::{mailer_for, start_metrics, warn_if_dev_secret_key};
use super::{CliError, EXIT_OK, Outcome};

#[derive(Debug, Args)]
pub struct WorkerArgs {}

pub async fn run(_args: WorkerArgs) -> Outcome {
    let database_url =
        std::env::var("DATABASE_URL").map_err(|_| CliError::msg("DATABASE_URL is not set"))?;
    let pool = codoseo_store::pool::connect(&database_url)
        .await
        .map_err(|e| CliError::msg(format!("could not connect to Postgres: {e}")))?;

    // The same SMTP_URL, MAIL_FROM, SECRET_KEY, BASE_URL and CODOSEO_MODE the web role reads.
    // SECRET_KEY and BASE_URL are required in the cloud; elsewhere the dev defaults apply.
    let config = codoseo_web::Config::from_env().map_err(|e| CliError::msg(e.to_string()))?;
    warn_if_dev_secret_key();
    let jobs = JobContext::from_config(pool.clone(), mailer_for(&config)?, &config);

    let crawl_queue = CrawlQueue::new(pool.clone());
    let job_queue = JobQueue::new(pool.clone());
    let worker_id = format!("{}-{}", hostname(), std::process::id());

    let shutdown = CancellationToken::new();
    #[cfg(unix)]
    {
        let shutdown = shutdown.clone();
        tokio::spawn(async move {
            let mut term =
                match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
                    Ok(term) => term,
                    Err(_) => return,
                };
            term.recv().await;
            shutdown.cancel();
        });
    }

    start_metrics(
        &pool,
        &shutdown,
        Some(crate::worker::budget::memory_budget_bytes(
            DEFAULT_MEMORY_BUDGET,
        )),
    )
    .await?;
    tracing::info!(%worker_id, "worker started");
    let sweep = tokio::spawn(requeue_stale_sweep(crawl_queue.clone(), shutdown.clone()));
    // Deletes older crawls' per-page rows that finalize queued; a batch cut off rolls back.
    let prune = tokio::spawn(prune_loop(pool.clone(), shutdown.clone()));
    let job_runner = tokio::spawn(job_loop(
        jobs,
        job_queue.clone(),
        worker_id.clone(),
        shutdown.clone(),
    ));
    let settings = WorkerSettings::from_env(&config.secret_key);
    // SIGTERM's time, so everything after the crawl loop fits in the stop budget too.
    let stop_budget = settings.stop_budget;
    let stopped_at = {
        let shutdown = shutdown.clone();
        tokio::spawn(async move {
            shutdown.cancelled().await;
            tokio::time::Instant::now()
        })
    };
    let render = crate::worker::render::spawn(
        &pool,
        &worker_id,
        &settings,
        address_policy_from_env(),
        &shutdown,
    );
    worker_loop(
        &pool,
        &crawl_queue,
        &job_queue,
        &worker_id,
        DEFAULT_MEMORY_BUDGET,
        address_policy_from_env(),
        settings,
        shutdown,
    )
    .await;
    sweep.abort();
    prune.abort();
    // The crawl loop returns once shutdown is cancelled; the render loop and the job runner
    // finish what they are doing, within the stop budget.
    let stopped_at = stopped_at
        .await
        .unwrap_or_else(|_| tokio::time::Instant::now());
    let mut rest = render;
    rest.push(job_runner);
    finish_within_budget(stopped_at, stop_budget, rest).await;
    Ok(EXIT_OK)
}

fn hostname() -> String {
    std::env::var("HOSTNAME").unwrap_or_else(|_| "codoseo-worker".to_owned())
}
