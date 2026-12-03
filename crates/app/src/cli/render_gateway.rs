//! `codoseo render-gateway`: the rendered sample's gateway (the browser's filtering proxy and
//! the worker's CDP relay, `codoseo_render::gateway`) until `SIGTERM` or Ctrl-C. Only this role
//! opens those listeners; it needs no database.

use clap::Args;
use codoseo_render::gateway::{GatewayConfig, run as run_gateway};
use tokio_util::sync::CancellationToken;

use super::{CliError, EXIT_OK, Outcome};

#[derive(Debug, Args)]
pub struct RenderGatewayArgs {}

pub async fn run(_args: RenderGatewayArgs) -> Outcome {
    let cfg = GatewayConfig::from_vars(|name| std::env::var(name).ok()).map_err(CliError::msg)?;
    let shutdown = CancellationToken::new();
    {
        let shutdown = shutdown.clone();
        tokio::spawn(async move {
            #[cfg(unix)]
            {
                if let Ok(mut term) =
                    tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                {
                    tokio::select! {
                        _ = term.recv() => {}
                        _ = tokio::signal::ctrl_c() => {}
                    }
                    shutdown.cancel();
                    return;
                }
            }
            let _ = tokio::signal::ctrl_c().await;
            shutdown.cancel();
        });
    }
    run_gateway(cfg, shutdown)
        .await
        .map_err(|e| CliError::msg(format!("render gateway: {e}")))?;
    Ok(EXIT_OK)
}
