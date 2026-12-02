//! Shared state handed to every handler.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;

use codoseo_core::crawl::AddressPolicy;
use codoseo_notify::{AccessKey, ChannelKey, GuardedHttp};

use crate::auth::mailer::Mailer;
use crate::config::{Config, Mode};

#[derive(Clone)]
pub struct AppState {
    pub pool: PgPool,
    pub config: Arc<Config>,
    pub mailer: Mailer,
    /// For outgoing calls (GitHub OAuth).
    pub http: reqwest::Client,
    /// Encrypts and decrypts alert channel targets (derived from `SECRET_KEY`).
    pub channel_key: ChannelKey,
    /// Seals and opens the credentials in sites' access settings (derived from `SECRET_KEY`,
    /// its own key).
    pub access_key: AccessKey,
    /// Which addresses a site verification check may reach: the cloud refuses private and
    /// internal ones, as its crawls do.
    pub verify_policy: AddressPolicy,
    /// For "Send test" and for checking a webhook address when it is saved: the same guarded
    /// client the job runner delivers with (the cloud refuses private and internal addresses,
    /// self-hosted allows them).
    pub notify_http: GuardedHttp,
    /// Cancelled when the server begins shutting down ([`crate::serve`]), so long-lived
    /// connections that axum's graceful shutdown would wait for (`/mcp` calls) end.
    pub shutdown: tokio_util::sync::CancellationToken,
    /// Calls per minute of the no-key MCP tools, per client address.
    pub anon_calls: Arc<crate::agent::limiter::CallLimiter>,
    /// The landing page's crawl totals, read from the database at most every few seconds.
    pub crawl_stats: Arc<crate::crawl_stats::StatsCache>,
    /// Signs the unsubscribe links in emails (derived from `SECRET_KEY`).
    pub unsubscribe: crate::unsubscribe::Signer,
    /// SNS signing certificates by URL, for the SES feedback hook: fetched once each.
    pub sns_certs: Arc<Mutex<HashMap<String, Arc<Vec<u8>>>>>,
}

impl AppState {
    /// Where the pictures in emails are: `BASE_URL/email/`.
    pub fn email_images(&self) -> String {
        let mut url = self.config.base_url.clone();
        url.set_path("/email/");
        url.to_string()
    }

    pub fn new(pool: PgPool, config: Config, mailer: Mailer) -> AppState {
        let policy = match config.mode {
            Mode::Cloud => AddressPolicy::Public,
            Mode::SelfHost => AddressPolicy::AllowPrivate,
        };
        AppState {
            pool,
            channel_key: ChannelKey::derive(&config.secret_key),
            access_key: AccessKey::derive(&config.secret_key),
            verify_policy: policy,
            unsubscribe: crate::unsubscribe::Signer::derive(&config.secret_key),
            sns_certs: Arc::default(),
            notify_http: GuardedHttp::new(policy).expect("http client builds"),
            config: Arc::new(config),
            mailer,
            shutdown: tokio_util::sync::CancellationToken::new(),
            anon_calls: Arc::new(crate::agent::limiter::CallLimiter::for_anon_tools()),
            crawl_stats: Arc::default(),
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .user_agent(concat!("CodoSEO/", env!("CARGO_PKG_VERSION")))
                .build()
                .expect("http client builds"),
        }
    }
}

/// A pool that connects on first use with a short acquire timeout, so the web role starts and
/// serves its 503 page while Postgres is down instead of refusing to boot.
pub fn lazy_pool(database_url: &str) -> Result<PgPool, sqlx::Error> {
    PgPoolOptions::new()
        .max_connections(5)
        .acquire_timeout(Duration::from_secs(3))
        .connect_lazy(database_url)
}
