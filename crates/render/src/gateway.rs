//! The render gateway: the proxy and the CDP relay, started together by the `render-gateway`
//! role and by nothing else. It reads its settings from the environment:
//!
//! - `CODOSEO_RENDER_TOKEN` (required): the shared secret, at least 32 characters.
//! - `CODOSEO_RENDER_CHROME` (required): the browser's DevTools address, `host:port`.
//! - `CODOSEO_RENDER_PROXY_BIND` (default `0.0.0.0:3128`) and `CODOSEO_RENDER_RELAY_BIND`
//!   (default `0.0.0.0:9223`).
//! - `CODOSEO_MODE` (`cloud` refuses private addresses, as the crawler does) and `BASE_URL`
//!   (whose host the browser is never let reach).

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use codoseo_core::crawl::AddressPolicy;
use codoseo_crawler::guard::SystemLookup;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

use crate::guard::{Guard, GuardConfig};
use crate::proxy::{Proxy, ProxyLimits, TcpConnect};
use crate::relay::{Relay, RelayLimits};
use crate::token::Keys;

/// The gateway's settings.
#[derive(Debug, Clone)]
pub struct GatewayConfig {
    pub keys: Keys,
    pub browser: String,
    pub proxy_bind: SocketAddr,
    pub relay_bind: SocketAddr,
    pub policy: AddressPolicy,
    pub base_url: Option<String>,
}

impl GatewayConfig {
    /// The settings from these variable values (`get` reads one by name).
    pub fn from_vars(get: impl Fn(&str) -> Option<String>) -> Result<GatewayConfig, String> {
        let var = |name: &str| {
            get(name)
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty())
        };
        let keys = Keys::from_secret(
            &var("CODOSEO_RENDER_TOKEN").ok_or("CODOSEO_RENDER_TOKEN is not set")?,
        )?;
        let browser = var("CODOSEO_RENDER_CHROME").ok_or("CODOSEO_RENDER_CHROME is not set")?;
        if !browser.contains(':') {
            return Err("CODOSEO_RENDER_CHROME must be host:port".to_owned());
        }
        let bind = |name: &str, default: &str| -> Result<SocketAddr, String> {
            var(name)
                .unwrap_or_else(|| default.to_owned())
                .parse()
                .map_err(|_| format!("{name} must be ip:port"))
        };
        let policy = match var("CODOSEO_MODE").as_deref() {
            Some("cloud") => AddressPolicy::Public,
            Some("selfhost") => AddressPolicy::AllowPrivate,
            // Anything else gets the strict policy: the gateway is for the hosted app first.
            _ => AddressPolicy::Public,
        };
        Ok(GatewayConfig {
            keys,
            browser,
            proxy_bind: bind("CODOSEO_RENDER_PROXY_BIND", "0.0.0.0:3128")?,
            relay_bind: bind("CODOSEO_RENDER_RELAY_BIND", "0.0.0.0:9223")?,
            policy,
            base_url: var("BASE_URL"),
        })
    }
}

/// Runs the proxy and the relay until `shutdown`.
pub async fn run(cfg: GatewayConfig, shutdown: CancellationToken) -> std::io::Result<()> {
    // The browser's own address is never a proxy target, whatever the policy.
    let never: Vec<IpAddr> = tokio::net::lookup_host(cfg.browser.as_str())
        .await
        .map(|a| a.map(|a| a.ip()).collect())
        .unwrap_or_default();
    let guard = Guard::new(
        GuardConfig::new(cfg.policy, cfg.base_url.as_deref(), never),
        SystemLookup,
    );
    let proxy = Arc::new(Proxy::new(
        guard,
        cfg.keys.clone(),
        TcpConnect,
        ProxyLimits::default(),
    ));
    let relay = Arc::new(Relay::new(cfg.keys, cfg.browser, RelayLimits::default()));
    let proxy_listener = TcpListener::bind(cfg.proxy_bind).await?;
    let relay_listener = TcpListener::bind(cfg.relay_bind).await?;
    tracing::info!(proxy = %cfg.proxy_bind, relay = %cfg.relay_bind, "render gateway listening");
    tokio::join!(
        proxy.serve(proxy_listener, shutdown.clone()),
        relay.serve(relay_listener, shutdown),
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: std::collections::HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        move |k| map.get(k).cloned()
    }

    #[test]
    fn the_gateway_needs_its_secret_and_the_browser() {
        let secret = "x".repeat(40);
        assert!(GatewayConfig::from_vars(vars(&[])).is_err());
        assert!(GatewayConfig::from_vars(vars(&[("CODOSEO_RENDER_TOKEN", &secret)])).is_err());
        assert!(
            GatewayConfig::from_vars(vars(&[
                ("CODOSEO_RENDER_TOKEN", "short"),
                ("CODOSEO_RENDER_CHROME", "chrome:9222")
            ]))
            .is_err()
        );
        let cfg = GatewayConfig::from_vars(vars(&[
            ("CODOSEO_RENDER_TOKEN", &secret),
            ("CODOSEO_RENDER_CHROME", "chrome:9222"),
        ]))
        .unwrap();
        assert_eq!(cfg.policy, AddressPolicy::Public);
        assert_eq!(cfg.proxy_bind, "0.0.0.0:3128".parse().unwrap());
        assert_eq!(cfg.relay_bind, "0.0.0.0:9223".parse().unwrap());
        let selfhost = GatewayConfig::from_vars(vars(&[
            ("CODOSEO_RENDER_TOKEN", &secret),
            ("CODOSEO_RENDER_CHROME", "chrome:9222"),
            ("CODOSEO_MODE", "selfhost"),
            ("CODOSEO_RENDER_PROXY_BIND", "127.0.0.1:1"),
        ]))
        .unwrap();
        assert_eq!(selfhost.policy, AddressPolicy::AllowPrivate);
        assert_eq!(selfhost.proxy_bind, "127.0.0.1:1".parse().unwrap());
        assert!(
            GatewayConfig::from_vars(vars(&[
                ("CODOSEO_RENDER_TOKEN", &secret),
                ("CODOSEO_RENDER_CHROME", "chrome:9222"),
                ("CODOSEO_RENDER_RELAY_BIND", "nope"),
            ]))
            .is_err()
        );
    }
}
