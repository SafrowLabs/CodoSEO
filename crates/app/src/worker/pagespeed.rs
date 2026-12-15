//! Page speed in the worker: queuing a finished crawl's main pages ([`enqueue_run`]) and testing
//! them one at a time with the Google PageSpeed Insights API ([`psi_loop`]), which runs
//! Lighthouse on Google's side and adds the Chrome UX Report's field data. Nothing runs
//! Lighthouse or a browser here.
//!
//! All of it is off unless `CODOSEO_PSI_KEY` is set (or `--psi-key` is given):
//! [`PsiSettings::from_vars`] is `None`, nothing is queued, no loop runs.
//!
//! Each test:
//!
//! 1. reuses the newest test of the same URL and device when it is under 24 hours old (so a
//!    manual crawl soon after another spends nothing);
//! 2. otherwise counts one call against the install's daily budget and the account's daily share
//!    of it (`store::reserve_call`), failing plainly when either is spent;
//! 3. calls `runPagespeed` (up to [`CALL_TIMEOUT`]), retrying a 429, a 5xx or a timeout up to
//!    [`RETRIES`] times with a growing pause, each try counted;
//! 4. stores what it found, or why it failed, and closes the run once its last test ends
//!    (summary score, alerts).
//!
//! A test never fails or slows the crawl: the crawl is finished before its run is queued.

use std::sync::Arc;
use std::time::Duration;

use codoseo_core::output::CrawlOutput;
use codoseo_core::pagespeed::{PsiResult, Strategy, main_pages, parse};
use codoseo_core::plan::{Plan, PlanLimits};
use codoseo_store::pagespeed::{self as store, ClaimedTest, Outcome, Reserve};
use sqlx::PgPool;
use time::OffsetDateTime;
use tokio_util::sync::CancellationToken;
use url::Url;
use uuid::Uuid;

/// The API's address.
pub const ENDPOINT: &str = "https://www.googleapis.com/pagespeedonline/v5/runPagespeed";
/// How long one call may take: a test usually takes 10 to 40 seconds.
pub const CALL_TIMEOUT: Duration = Duration::from_secs(90);
/// Further tries after a 429, a 5xx or a timeout.
pub const RETRIES: u32 = 2;
/// The pause before the first retry, doubled for the next.
pub const RETRY_PAUSE: Duration = Duration::from_secs(20);
/// The install's calls per UTC day (`CODOSEO_PSI_DAILY_BUDGET`): under the API's default
/// quota of 25,000 a day, with room for retries made elsewhere with the same key.
pub const DEFAULT_INSTALL_DAILY: u32 = 20_000;
/// One account's calls per UTC day (`CODOSEO_PSI_ACCOUNT_DAILY`): a Pro account's 10 sites
/// crawled daily, 10 pages on two devices each, is 200.
pub const DEFAULT_ACCOUNT_DAILY: u32 = 300;
/// The most pages `CODOSEO_PSI_PAGES` may set for a self-hosted install.
pub const MAX_PAGES: u8 = 20;
/// How long the loop waits when nothing is queued.
const IDLE_POLL: Duration = Duration::from_secs(5);
/// A test running this long has lost its worker: the sweep queues it again (once).
pub const STALE_AFTER: Duration = Duration::from_secs(600);
const SWEEP_EVERY: Duration = Duration::from_secs(60);

/// How the worker reaches PageSpeed Insights.
#[derive(Clone)]
pub struct PsiSettings {
    /// The API key. Never logged, and never in an error a person sees.
    pub key: String,
    pub endpoint: Url,
    pub timeout: Duration,
    pub retry_pause: Duration,
    pub install_daily: u32,
    pub account_daily: u32,
    /// `CODOSEO_PSI_PAGES`: the pages tested per crawl on a self-hosted install.
    pub self_hosted_pages: Option<u8>,
}

impl std::fmt::Debug for PsiSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PsiSettings")
            .field("endpoint", &self.endpoint.as_str())
            .field("install_daily", &self.install_daily)
            .field("account_daily", &self.account_daily)
            .field("self_hosted_pages", &self.self_hosted_pages)
            .finish()
    }
}

impl PsiSettings {
    /// The settings for `key` with the defaults.
    pub fn with_key(key: &str) -> PsiSettings {
        PsiSettings {
            key: key.trim().to_owned(),
            endpoint: Url::parse(ENDPOINT).expect("the endpoint parses"),
            timeout: CALL_TIMEOUT,
            retry_pause: RETRY_PAUSE,
            install_daily: DEFAULT_INSTALL_DAILY,
            account_daily: DEFAULT_ACCOUNT_DAILY,
            self_hosted_pages: None,
        }
    }

    /// The settings from these variable values: `None` (the feature off) when `CODOSEO_PSI_KEY`
    /// is unset or empty. A budget or page count that doesn't read keeps its default (logged).
    pub fn from_vars(get: impl Fn(&str) -> Option<String>) -> Option<PsiSettings> {
        let var = |n: &str| {
            get(n)
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty())
        };
        let mut s = PsiSettings::with_key(&var("CODOSEO_PSI_KEY")?);
        let number = |n: &str, default: u32, max: u32| -> u32 {
            match var(n).map(|v| v.parse::<u32>()) {
                None => default,
                Some(Ok(v)) if (1..=max).contains(&v) => v,
                Some(_) => {
                    tracing::warn!(variable = n, "not a number in range; using the default");
                    default
                }
            }
        };
        s.install_daily = number(
            "CODOSEO_PSI_DAILY_BUDGET",
            DEFAULT_INSTALL_DAILY,
            10_000_000,
        );
        s.account_daily = number(
            "CODOSEO_PSI_ACCOUNT_DAILY",
            DEFAULT_ACCOUNT_DAILY,
            10_000_000,
        );
        s.self_hosted_pages = var("CODOSEO_PSI_PAGES")
            .map(|_| number("CODOSEO_PSI_PAGES", 10, u32::from(MAX_PAGES)) as u8);
        if let Some(endpoint) = var("CODOSEO_PSI_ENDPOINT") {
            match Url::parse(&endpoint) {
                Ok(u) if matches!(u.scheme(), "http" | "https") => s.endpoint = u,
                _ => tracing::warn!("CODOSEO_PSI_ENDPOINT is not an http(s) URL; using Google's"),
            }
        }
        Some(s)
    }

    /// [`PsiSettings::from_vars`] on the environment.
    pub fn from_env() -> Option<PsiSettings> {
        PsiSettings::from_vars(|n| std::env::var(n).ok())
    }

    /// The pages and devices a crawl on `plan` gets tested on.
    pub fn plan_for(&self, plan: Plan, limits: &PlanLimits) -> (usize, bool) {
        let pages = match (plan, self.self_hosted_pages) {
            (Plan::SelfHosted, Some(n)) => n,
            _ => limits.psi_pages,
        };
        (usize::from(pages), limits.psi_desktop)
    }
}

/// Queues the page speed run of a finished crawl, if its plan has one. Never for a no-signup
/// audit (`plan` is `None`, and the store refuses its crawl too). Best effort: a failure is
/// logged and the crawl is unaffected.
pub async fn enqueue_run(
    pool: &PgPool,
    settings: &PsiSettings,
    crawl_id: Uuid,
    plan: Option<Plan>,
    limits: &PlanLimits,
    out: &CrawlOutput,
) {
    let Some(plan) = plan else { return };
    let (pages, desktop) = settings.plan_for(plan, limits);
    if pages == 0 {
        return;
    }
    let urls = main_pages(&out.pages, &out.origin, pages);
    let queued = tokio::time::timeout(
        Duration::from_secs(10),
        store::enqueue(pool, crawl_id, &urls, desktop),
    )
    .await;
    match queued {
        Ok(Ok(Some(id))) => tracing::info!(run = %id, pages = urls.len(), "page speed run queued"),
        Ok(Ok(None)) => {}
        Ok(Err(e)) => tracing::warn!(error = %e, "could not queue the page speed run"),
        Err(_) => tracing::warn!("queuing the page speed run took too long; skipped"),
    }
}

/// Why a call failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallError {
    /// Worth another try (429, 5xx, a timeout or a dropped connection).
    Retry(String),
    /// Not worth another try.
    Fatal(String),
}

impl CallError {
    pub fn message(&self) -> &str {
        match self {
            CallError::Retry(m) | CallError::Fatal(m) => m,
        }
    }
}

/// The HTTP client the loop uses.
pub fn client(settings: &PsiSettings) -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(settings.timeout)
        .user_agent(concat!("CodoSEO/", env!("CARGO_PKG_VERSION")))
        .build()
        .expect("http client builds")
}

/// One `runPagespeed` call for `url` on `strategy` with the four categories. The messages are
/// plain and never carry the key or the request URL.
pub async fn call(
    client: &reqwest::Client,
    settings: &PsiSettings,
    url: &str,
    strategy: Strategy,
) -> Result<PsiResult, CallError> {
    let mut endpoint = settings.endpoint.clone();
    endpoint
        .query_pairs_mut()
        .append_pair("url", url)
        .append_pair("strategy", strategy.slug())
        .append_pair("category", "performance")
        .append_pair("category", "accessibility")
        .append_pair("category", "best-practices")
        .append_pair("category", "seo")
        .append_pair("key", &settings.key);
    let response = client.get(endpoint).send().await.map_err(|e| {
        if e.is_timeout() {
            CallError::Retry(format!(
                "PageSpeed Insights took longer than {} seconds",
                settings.timeout.as_secs()
            ))
        } else {
            CallError::Retry("PageSpeed Insights could not be reached".to_owned())
        }
    })?;
    let status = response.status();
    let body = response.bytes().await.map_err(|e| {
        if e.is_timeout() {
            CallError::Retry(format!(
                "PageSpeed Insights took longer than {} seconds",
                settings.timeout.as_secs()
            ))
        } else {
            CallError::Retry("PageSpeed Insights' answer was cut off".to_owned())
        }
    })?;
    let json: Option<serde_json::Value> = serde_json::from_slice(&body).ok();
    let api_message = json
        .as_ref()
        .and_then(|j| j.pointer("/error/message"))
        .and_then(serde_json::Value::as_str)
        .map(|m| clip(&m.replace(&settings.key, "[key]"), 200));
    match status.as_u16() {
        200 => {
            let json = json.ok_or_else(|| {
                CallError::Retry("PageSpeed Insights answered with something unreadable".to_owned())
            })?;
            parse(&json).map_err(CallError::Fatal)
        }
        429 => Err(CallError::Retry(
            "PageSpeed Insights is over its quota for now".to_owned(),
        )),
        s @ 500..=599 => Err(CallError::Retry(format!(
            "PageSpeed Insights failed (HTTP {s})"
        ))),
        400 => Err(CallError::Fatal(match api_message {
            Some(m) => format!("PageSpeed Insights could not test the page: {m}"),
            None => "PageSpeed Insights could not test the page".to_owned(),
        })),
        401 | 403 => Err(CallError::Fatal(format!(
            "PageSpeed Insights refused the install's API key (HTTP {})",
            status.as_u16()
        ))),
        s => Err(CallError::Fatal(format!(
            "PageSpeed Insights answered HTTP {s}"
        ))),
    }
}

/// What the plain failure for a spent budget says.
pub const INSTALL_FULL: &str = "Not tested: today's page speed budget for this install is used up. The next crawl tries again.";
pub const ACCOUNT_FULL: &str = "Not tested: your account's page speed tests for today are used up. The next crawl tries again.";

/// Runs one claimed test: reuse, else budget, call and retries (see the module doc).
pub async fn test_one(
    pool: &PgPool,
    client: &reqwest::Client,
    settings: &PsiSettings,
    test: &ClaimedTest,
) -> Result<Outcome, sqlx::Error> {
    if let Some((result, fetched_at)) =
        store::reusable(pool, &test.url, test.url_hash, &test.strategy).await?
    {
        return Ok(Outcome::Done {
            result: Box::new(result),
            fetched_at,
            reused: true,
        });
    }
    let mut pause = settings.retry_pause;
    for attempt in 0..=RETRIES {
        match store::reserve_call(
            pool,
            test.account_id,
            settings.install_daily,
            settings.account_daily,
        )
        .await?
        {
            Reserve::Granted => {}
            Reserve::InstallFull => {
                return Ok(Outcome::Failed {
                    error: INSTALL_FULL.to_owned(),
                });
            }
            Reserve::AccountFull => {
                return Ok(Outcome::Failed {
                    error: ACCOUNT_FULL.to_owned(),
                });
            }
        }
        match call(client, settings, &test.url, test.strategy()).await {
            Ok(result) => {
                return Ok(Outcome::Done {
                    result: Box::new(result),
                    fetched_at: OffsetDateTime::now_utc(),
                    reused: false,
                });
            }
            Err(CallError::Retry(m)) if attempt < RETRIES => {
                tracing::info!(reason = %m, attempt, "page speed: retrying");
                tokio::time::sleep(pause).await;
                pause *= 2;
            }
            Err(e) => {
                return Ok(Outcome::Failed {
                    error: e.message().to_owned(),
                });
            }
        }
    }
    unreachable!("the last try returns")
}

/// One turn of the loop: claims a test, runs it, stores it and settles its run. `Ok(false)` when
/// nothing was queued.
pub async fn psi_once(
    pool: &PgPool,
    client: &reqwest::Client,
    worker_id: &str,
    settings: &PsiSettings,
    shutdown: &CancellationToken,
) -> Result<bool, sqlx::Error> {
    let Some(test) = store::claim(pool, worker_id).await? else {
        return Ok(false);
    };
    let outcome = tokio::select! {
        o = test_one(pool, client, settings, &test) => o,
        () = shutdown.cancelled() => {
            store::unclaim(pool, &test, worker_id).await?;
            return Ok(true);
        }
    };
    let outcome = match outcome {
        Ok(o) => o,
        Err(e) => {
            // The test goes back; the sweep fails it if this keeps happening.
            let _ = store::unclaim(pool, &test, worker_id).await;
            return Err(e);
        }
    };
    if let Outcome::Failed { error } = &outcome {
        tracing::info!(run = %test.run_id, n = test.n, strategy = %test.strategy, %error, "page speed test failed");
    }
    if store::finish(pool, &test, worker_id, &outcome).await? {
        settle(pool, test.run_id).await;
    }
    Ok(true)
}

async fn settle(pool: &PgPool, run_id: Uuid) {
    match store::settle(pool, run_id).await {
        Ok(Some(s)) => {
            tracing::info!(run = %run_id, score = ?s.score, alerts = s.changes, "page speed run done")
        }
        Ok(None) => {}
        Err(e) => tracing::warn!(error = %e, run = %run_id, "could not close the page speed run"),
    }
}

/// Tests one page at a time until shutdown.
pub async fn psi_loop(
    pool: PgPool,
    worker_id: String,
    settings: Arc<PsiSettings>,
    shutdown: CancellationToken,
) {
    let client = client(&settings);
    let mut backoff = Duration::from_secs(1);
    loop {
        if shutdown.is_cancelled() {
            return;
        }
        let wait = match psi_once(&pool, &client, &worker_id, &settings, &shutdown).await {
            Ok(true) => {
                backoff = Duration::from_secs(1);
                continue;
            }
            Ok(false) => IDLE_POLL,
            Err(e) => {
                tracing::error!(error = %e, "page speed: database error, backing off");
                backoff = (backoff * 2).min(Duration::from_secs(60));
                backoff
            }
        };
        tokio::select! {
            () = tokio::time::sleep(wait) => {}
            () = shutdown.cancelled() => return,
        }
    }
}

/// Queues again tests whose worker died, closes runs not finished within a day, and settles
/// the runs either touched.
pub async fn psi_sweep(pool: PgPool, shutdown: CancellationToken) {
    loop {
        tokio::select! {
            () = tokio::time::sleep(SWEEP_EVERY) => {}
            () = shutdown.cancelled() => return,
        }
        sweep_once(&pool, STALE_AFTER).await;
    }
}

/// One pass of [`psi_sweep`].
pub async fn sweep_once(pool: &PgPool, stale_after: Duration) {
    let mut runs = match store::requeue_stale(pool, stale_after).await {
        Ok(r) => r,
        Err(e) => {
            tracing::error!(error = %e, "page speed: stale sweep failed");
            Vec::new()
        }
    };
    match store::expire(pool).await {
        Ok(r) => runs.extend(r),
        Err(e) => tracing::error!(error = %e, "page speed: expiry sweep failed"),
    }
    for run in runs {
        settle(pool, run).await;
    }
}

/// Starts the loop and its sweep when the feature is on; nothing otherwise.
pub fn spawn(
    pool: &PgPool,
    worker_id: &str,
    settings: &crate::worker::WorkerSettings,
    shutdown: &CancellationToken,
) -> Vec<tokio::task::JoinHandle<()>> {
    let Some(psi) = settings.psi.clone() else {
        return Vec::new();
    };
    tracing::info!(
        install_daily = psi.install_daily,
        account_daily = psi.account_daily,
        "page speed on"
    );
    vec![
        tokio::spawn(psi_loop(
            pool.clone(),
            format!("{worker_id}-psi"),
            psi,
            shutdown.clone(),
        )),
        tokio::spawn(psi_sweep(pool.clone(), shutdown.clone())),
    ]
}

fn clip(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((i, _)) => s[..i].to_owned(),
        None => s.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let pairs: Vec<(String, String)> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        move |n| pairs.iter().find(|(k, _)| k == n).map(|(_, v)| v.clone())
    }

    #[test]
    fn no_key_means_off() {
        assert!(PsiSettings::from_vars(vars(&[])).is_none());
        assert!(PsiSettings::from_vars(vars(&[("CODOSEO_PSI_KEY", "  ")])).is_none());
    }

    #[test]
    fn the_budgets_read_with_defaults() {
        let s = PsiSettings::from_vars(vars(&[("CODOSEO_PSI_KEY", "k")])).unwrap();
        assert_eq!(s.install_daily, DEFAULT_INSTALL_DAILY);
        assert_eq!(s.account_daily, DEFAULT_ACCOUNT_DAILY);
        assert_eq!(s.self_hosted_pages, None);
        assert_eq!(s.endpoint.as_str(), ENDPOINT);
        let s = PsiSettings::from_vars(vars(&[
            ("CODOSEO_PSI_KEY", "k"),
            ("CODOSEO_PSI_DAILY_BUDGET", "500"),
            ("CODOSEO_PSI_ACCOUNT_DAILY", "nope"),
            ("CODOSEO_PSI_PAGES", "3"),
        ]))
        .unwrap();
        assert_eq!(s.install_daily, 500);
        assert_eq!(s.account_daily, DEFAULT_ACCOUNT_DAILY);
        assert_eq!(s.self_hosted_pages, Some(3));
        // The key never shows in Debug.
        assert!(!format!("{s:?}").contains("\"k\""));
    }

    #[test]
    fn pages_follow_the_plan_and_only_self_hosted_overrides() {
        let mut s = PsiSettings::with_key("k");
        s.self_hosted_pages = Some(3);
        for (plan, want) in [
            (Plan::Free, (1, false)),
            (Plan::Lite, (5, false)),
            (Plan::Pro, (10, true)),
            (Plan::SelfHosted, (3, true)),
        ] {
            assert_eq!(
                s.plan_for(plan, &PlanLimits::for_plan(plan)),
                want,
                "{plan:?}"
            );
        }
    }
}
