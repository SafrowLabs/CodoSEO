//! `codoseo web`: serves the web app until SIGTERM or Ctrl-C.

use std::net::SocketAddr;

use clap::Args;
use codoseo_web::auth::mailer::Mailer;
use codoseo_web::{AppState, Config, Mode};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

use super::{CliError, EXIT_OK, Outcome};

#[derive(Debug, Args)]
pub struct WebArgs {
    /// Address to listen on (overrides CODOSEO_BIND, default 0.0.0.0:8080)
    #[arg(long)]
    pub bind: Option<SocketAddr>,
    /// Google PageSpeed Insights API key (overrides CODOSEO_PSI_KEY): shows page speed. The
    /// worker tests the pages, so give it the key too.
    #[arg(long, value_name = "KEY")]
    pub psi_key: Option<String>,
}

/// The warning for a process running on the built-in development `SECRET_KEY`, if it is.
/// Every role that stores or reads channel secrets prints it at startup.
pub fn secret_key_warning(secret_key_set: bool) -> Option<&'static str> {
    (!secret_key_set).then_some(
        "SECRET_KEY is not set; using the built-in development key. Set it so stored \
         channel secrets are protected.",
    )
}

/// Logs [`secret_key_warning`] for this process's environment.
pub fn warn_if_dev_secret_key() {
    if let Some(warning) = secret_key_warning(std::env::var("SECRET_KEY").is_ok()) {
        tracing::warn!("{warning}");
    }
}

/// Who this server process is on the wire: the deployment's own crawler name when
/// `CRAWLER_USER_AGENT` is set (made `'static` once, at startup), otherwise CodoSEObot in the
/// cloud and the self-hosted name elsewhere.
pub fn process_user_agent(config: &Config) -> &'static str {
    match &config.crawler_user_agent {
        Some(ua) => Box::leak(ua.clone().into_boxed_str()),
        None => codoseo_core::crawl::server_user_agent(match config.mode {
            Mode::Cloud => codoseo_core::crawl::AddressPolicy::Public,
            Mode::SelfHost => codoseo_core::crawl::AddressPolicy::AllowPrivate,
        }),
    }
}

/// Makes the Web Bot Auth keys in `config` (if any) sign every request this process sends as
/// CodoSEObot, and says in the log whether signing is on. Only key ids are logged; a value that
/// can't be used is logged as an error with the reason, never the value.
pub fn install_bot_auth(config: &Config) {
    codoseo_crawler::botauth::install(config.bot_auth.clone());
    // CodoSEObot only from the hosted service; a self-hosted copy has a name of its own, and
    // `CRAWLER_USER_AGENT` gives any deployment (a licensee's brand) the name it chose.
    codoseo_crawler::fetch::set_process_user_agent(process_user_agent(config));
    match bot_auth_status(config) {
        Ok(info) => tracing::info!("{info}"),
        Err(error) => tracing::error!("{error}"),
    }
}

/// The startup line about Web Bot Auth: `Ok` for an info line, `Err` for an error line.
pub fn bot_auth_status(config: &Config) -> Result<String, String> {
    let var = codoseo_crawler::botauth::ENV_VAR;
    match (&config.bot_auth, &config.bot_auth_error) {
        (Some(auth), _) => Ok(format!(
            "Web Bot Auth: signing is on; key ids {} (the first signs requests); key directory {}",
            auth.keyids().join(", "),
            auth.directory_url()
        )),
        (None, Some(why)) => Err(format!(
            "Web Bot Auth: signing is OFF because {var} can't be used: {why}. Requests are sent \
             unsigned and the key directory answers 404; check the value with `codoseo bot-key \
             check`"
        )),
        (None, None) => Ok(format!(
            "Web Bot Auth: signing is off ({var} is not set); requests are not signed"
        )),
    }
}

/// Reads the web configuration and opens a lazy pool, so the web role starts (and serves its
/// 503 page) even while Postgres is down.
pub fn prepare(bind: Option<SocketAddr>, psi_key: Option<&str>) -> Result<AppState, CliError> {
    let mut config = Config::from_env().map_err(|e| CliError::msg(e.to_string()))?;
    warn_if_dev_secret_key();
    if psi_key.is_some_and(|k| !k.trim().is_empty()) {
        config.psi = true;
    }
    if let Some(bind) = bind {
        config.bind = bind;
        if std::env::var("BASE_URL").is_err() {
            let base = url::Url::parse(&format!("http://localhost:{}", bind.port()))
                .expect("localhost url is valid");
            // The key directory moves with the address.
            config.rebase(base, |k| std::env::var(k).ok());
        }
    }
    // After any change to the address, so requests name the directory actually served.
    install_bot_auth(&config);
    let database_url =
        std::env::var("DATABASE_URL").map_err(|_| CliError::msg("DATABASE_URL is not set"))?;
    let pool = codoseo_web::state::lazy_pool(&database_url)
        .map_err(|e| CliError::msg(format!("invalid DATABASE_URL: {e}")))?;
    let mailer = mailer_for(&config)?;
    Ok(AppState::new(pool, config, mailer))
}

/// The mailer for `SMTP_URL` and `MAIL_FROM`; a bad value stops the process at startup.
pub fn mailer_for(config: &Config) -> Result<Mailer, CliError> {
    Mailer::from_config(config.smtp_url.as_deref(), &config.mail_from)
        .map_err(|e| CliError::msg(e.to_string()))
}

pub async fn serve(state: AppState, shutdown: CancellationToken) -> Outcome {
    let listener = TcpListener::bind(state.config.bind)
        .await
        .map_err(|e| CliError::msg(format!("cannot listen on {}: {e}", state.config.bind)))?;
    let mode = match state.config.mode {
        Mode::SelfHost => "self-hosted",
        Mode::Cloud => "cloud",
    };
    tracing::info!(
        bind = %state.config.bind,
        base_url = %state.config.base_url,
        "CodoSEO web ({mode}) listening"
    );
    codoseo_web::serve(state, listener, async move { shutdown.cancelled().await })
        .await
        .map_err(|e| CliError::msg(format!("web server failed: {e}")))?;
    Ok(EXIT_OK)
}

/// Starts what the metrics need in a server role: the internal `/metrics` listener (when
/// `CODOSEO_METRICS_BIND` is set) and the pool gauges. A worker also publishes its memory budget.
pub async fn start_metrics(
    pool: &sqlx::PgPool,
    shutdown: &CancellationToken,
    worker_budget: Option<u64>,
) -> Result<(), CliError> {
    let listening = crate::telemetry::serve_metrics(shutdown)
        .await
        .map_err(CliError::msg)?;
    if listening.is_some() {
        crate::telemetry::sample_pool(pool.clone(), shutdown.clone());
        if let Some(budget) = worker_budget {
            codoseo_web::metrics::worker_memory_budget(budget);
        }
    }
    Ok(())
}

/// Cancels `token` on SIGTERM or Ctrl-C.
pub fn cancel_on_signal(token: CancellationToken) {
    tokio::spawn(async move {
        #[cfg(unix)]
        {
            let mut term =
                match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
                    Ok(t) => t,
                    Err(_) => return,
                };
            tokio::select! {
                _ = term.recv() => {}
                _ = tokio::signal::ctrl_c() => {}
            }
        }
        #[cfg(not(unix))]
        {
            let _ = tokio::signal::ctrl_c().await;
        }
        token.cancel();
    });
}

pub async fn run(args: WebArgs) -> Outcome {
    let state = prepare(args.bind, args.psi_key.as_deref())?;
    let shutdown = CancellationToken::new();
    cancel_on_signal(shutdown.clone());
    start_metrics(&state.pool, &shutdown, None).await?;
    // The scheduler runs in the web role; `CODOSEO_SCHEDULER=off` leaves it to another container.
    let scheduler = crate::scheduler::spawn(&state.pool, &state.config, &shutdown);
    let outcome = serve(state, shutdown.clone()).await;
    shutdown.cancel();
    if let Some(scheduler) = scheduler {
        let _ = scheduler.await;
    }
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_development_key_is_warned_about_only_when_secret_key_is_unset() {
        assert!(
            secret_key_warning(false)
                .unwrap()
                .contains("SECRET_KEY is not set")
        );
        assert_eq!(secret_key_warning(true), None);
    }

    #[test]
    fn the_process_names_itself_from_crawler_user_agent_when_set() {
        use codoseo_core::crawl::{SELF_HOSTED_USER_AGENT, USER_AGENT};
        let own = "Mozilla/5.0 (compatible; ExampleBot/1.0; +https://example.com/bot)";
        let with = |pairs: &[(&str, &str)]| {
            Config::from_lookup(|k| {
                pairs
                    .iter()
                    .find(|(name, _)| *name == k)
                    .map(|(_, v)| (*v).to_owned())
            })
            .unwrap()
        };
        let cloud = [
            ("CODOSEO_MODE", "cloud"),
            ("BASE_URL", "https://codoseo.com"),
            ("SECRET_KEY", "test-secret"),
            ("SMTP_URL", "smtp://127.0.0.1:2525"),
        ];
        assert_eq!(process_user_agent(&with(&cloud)), USER_AGENT);
        assert_eq!(process_user_agent(&with(&[])), SELF_HOSTED_USER_AGENT);
        let mut licensed = cloud.to_vec();
        licensed.push(("CRAWLER_USER_AGENT", own));
        assert_eq!(process_user_agent(&with(&licensed)), own);
        assert_eq!(
            process_user_agent(&with(&[("CRAWLER_USER_AGENT", own)])),
            own
        );
    }

    /// test-key-ed25519 from RFC 9421 appendix B.1.4 (published, never for use).
    const RFC_KEY: &str = "MC4CAQAwBQYDK2VwBCIEIJ+DYvh6SEqVTm50DFtMDoQikTmiCqirVv9mWG9qfSnF";

    fn config(key: Option<&str>, base: &str) -> Config {
        Config::from_lookup(|k| match k {
            "CODOSEO_MODE" => Some("cloud".into()),
            "BASE_URL" => Some(base.into()),
            "SECRET_KEY" => Some("test-secret".into()),
            "SMTP_URL" => Some("smtp://127.0.0.1:2525".into()),
            "CODOSEO_BOT_SIGNING_KEY" => key.map(str::to_owned),
            _ => None,
        })
        .expect("a bad signing key never stops startup")
    }

    #[test]
    fn the_startup_line_says_whether_signing_is_on_and_why_not() {
        let on = bot_auth_status(&config(Some(RFC_KEY), "https://codoseo.example")).unwrap();
        assert_eq!(
            on,
            "Web Bot Auth: signing is on; key ids poqkLGiymh_W0uP6PZFw-dvez3QJT5SolqXBCW38r0U \
             (the first signs requests); key directory \
             https://codoseo.example/.well-known/http-message-signatures-directory"
        );
        let unset = bot_auth_status(&config(None, "https://codoseo.example")).unwrap();
        assert!(unset.contains("signing is off (CODOSEO_BOT_SIGNING_KEY is not set)"));
        let secret = "c2VjcmV0LXZhbHVlLXRoYXQtaXMtbm90LWEta2V5";
        for (key, base) in [
            (secret, "https://codoseo.example"),
            (",,", "https://codoseo.example"),
            (RFC_KEY, "https://user:pw@codoseo.example"),
            (RFC_KEY, "https://localhost"),
        ] {
            let err = bot_auth_status(&config(Some(key), base)).unwrap_err();
            assert!(
                err.starts_with("Web Bot Auth: signing is OFF because"),
                "{err}"
            );
            assert!(err.contains("codoseo bot-key check"), "{err}");
            assert!(
                !err.contains(secret) && !err.contains("MC4C") && !err.contains("pw"),
                "{err}"
            );
        }
    }
}
