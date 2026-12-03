//! The render gateway: the proxy and the CDP relay, started together by the `render-gateway`
//! role and by nothing else. It reads its settings from the environment:
//!
//! - `CODOSEO_RENDER_TOKEN` (required): the shared secret, at least 32 characters.
//! - `CODOSEO_RENDER_CHROME` (required): the browser's DevTools address, `host:port`.
//! - `CODOSEO_RENDER_CONTROL`: the browser watchdog's control port, `host:port` (default: the
//!   browser's host, port 9224). The relay asks it for a fresh browser when the worker says.
//! - `CODOSEO_RENDER_PROXY_BIND` (default `0.0.0.0:3128`, for the browser on the internal
//!   network) and `CODOSEO_RENDER_RELAY_BIND` (default `127.0.0.1:9223`: the relay listens beyond
//!   loopback only when told where, on the network the worker reaches it from). Either is
//!   `ip:port` or `name:port`: a name is resolved at start (waiting for it like the browser's)
//!   and the listener bound to its first address. In Docker, a network alias of the gateway
//!   that only one network has (`render-relay` on the app's network) resolves to the gateway's
//!   own address on that network, so the relay listens there and nowhere else.
//! - `CODOSEO_MODE`: `selfhost` lets the browser reach private addresses, as the crawler does
//!   there; anything else, unset included, is the strict cloud policy. (The worker reads unset
//!   as self-hosted; the gateway errs the other way, since it exists for the hosted app.)
//! - `BASE_URL`: its host is never reached by name.
//! - `CODOSEO_RENDER_PROBE_NAME` and `CODOSEO_RENDER_PROBE_NAME_2`: names known to resolve
//!   (defaults: `BASE_URL`'s host, and `dns.google`; `none` turns one off). When a page's name
//!   can't be looked up, the gateway looks these up: if either resolves, the failure is the
//!   page's; only if both fail is the gateway's resolver in trouble.
//! - `CODOSEO_RENDER_DENY`: more addresses or ranges never reached, comma-separated (the origin
//!   server's public address); a denied IPv4 address is denied in its IPv6 spellings too.
//!   Required in the cloud policy, where `none` says there is nothing to list.
//! - `CODOSEO_RENDER_CDP_SESSIONS`: DevTools sessions at once, 1 (the default) to 16. Renders
//!   sharing a browser share its process, which a hostile page can load for all of them, so
//!   more renders at once should mean more browsers, each with its own gateway.
//!
//! The browser's address (and this machine's own, from `/etc/hostname`) are resolved at start,
//! which waits for the browser's name to resolve, and every 30 seconds after.

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use codoseo_core::crawl::AddressPolicy;
use codoseo_crawler::guard::SystemLookup;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

use crate::guard::{Cidr, Guard, GuardConfig};
use crate::proxy::{Proxy, ProxyLimits, TcpConnect};
use crate::relay::{Relay, RelayLimits};
use crate::token::Keys;

/// Where a listener binds: an address, or a name resolved at start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Bind {
    Addr(SocketAddr),
    Name(String, u16),
}

impl Bind {
    /// `ip:port`, `[v6]:port` or `name:port` (a plain host name: letters, digits, `-`, `.`).
    pub fn parse(s: &str) -> Option<Bind> {
        if let Ok(a) = s.parse::<SocketAddr>() {
            return Some(Bind::Addr(a));
        }
        let (host, port) = s.rsplit_once(':')?;
        let port = port.parse::<u16>().ok()?;
        let plain = !host.is_empty()
            && host.len() <= 253
            && host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.');
        plain.then(|| Bind::Name(host.to_ascii_lowercase(), port))
    }

    /// The address to bind, waiting up to [`BROWSER_RESOLVE_WAIT`] for a name to resolve.
    async fn resolve(&self) -> std::io::Result<SocketAddr> {
        let (name, port) = match self {
            Bind::Addr(a) => return Ok(*a),
            Bind::Name(n, p) => (n, *p),
        };
        let started = tokio::time::Instant::now();
        loop {
            if let Some(ip) = resolve(name).await.into_iter().next() {
                return Ok(SocketAddr::new(ip, port));
            }
            if started.elapsed() >= BROWSER_RESOLVE_WAIT {
                return Err(std::io::Error::other(format!(
                    "the bind address {name} did not resolve"
                )));
            }
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        }
    }
}

impl std::fmt::Display for Bind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Bind::Addr(a) => write!(f, "{a}"),
            Bind::Name(n, p) => write!(f, "{n}:{p}"),
        }
    }
}

/// The gateway's settings.
#[derive(Debug, Clone)]
pub struct GatewayConfig {
    pub keys: Keys,
    pub browser: String,
    pub control: String,
    /// Names known to resolve, for telling the gateway's resolver trouble from a page's.
    pub probe_names: Vec<String>,
    pub proxy_bind: Bind,
    pub relay_bind: Bind,
    pub policy: AddressPolicy,
    pub base_url: Option<String>,
    /// Addresses never reached besides the built-in ones (`CODOSEO_RENDER_DENY`): the origin
    /// server's own public address belongs here.
    pub deny: Vec<Cidr>,
    /// DevTools sessions the relay lets in at once (`CODOSEO_RENDER_CDP_SESSIONS`, 1 to 16,
    /// default 1): renders sharing a browser share its process.
    pub cdp_sessions: usize,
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
        let bind = |name: &str, default: &str| -> Result<Bind, String> {
            Bind::parse(&var(name).unwrap_or_else(|| default.to_owned()))
                .ok_or_else(|| format!("{name} must be ip:port or name:port"))
        };
        let policy = match var("CODOSEO_MODE").as_deref() {
            Some("cloud") => AddressPolicy::Public,
            Some("selfhost") => AddressPolicy::AllowPrivate,
            // Anything else gets the strict policy: the gateway is for the hosted app first.
            _ => AddressPolicy::Public,
        };
        let control = match var("CODOSEO_RENDER_CONTROL") {
            Some(c) if c.contains(':') => c,
            Some(_) => return Err("CODOSEO_RENDER_CONTROL must be host:port".to_owned()),
            None => format!(
                "{}:9224",
                browser
                    .rsplit_once(':')
                    .map_or(browser.as_str(), |(h, _)| h)
            ),
        };
        let base_url = var("BASE_URL");
        let probe = |name: &str, default: Option<String>| match var(name) {
            Some(n) if n.eq_ignore_ascii_case("none") => None,
            Some(n) => Some(n),
            None => default,
        };
        let probe_names: Vec<String> = [
            probe(
                "CODOSEO_RENDER_PROBE_NAME",
                base_url
                    .as_deref()
                    .and_then(|b| url::Url::parse(b).ok())
                    .and_then(|u| u.host_str().map(str::to_owned)),
            ),
            probe(
                "CODOSEO_RENDER_PROBE_NAME_2",
                Some(DEFAULT_PROBE_NAME_2.to_owned()),
            ),
        ]
        .into_iter()
        .flatten()
        .collect();
        Ok(GatewayConfig {
            keys,
            browser,
            control,
            probe_names,
            proxy_bind: bind("CODOSEO_RENDER_PROXY_BIND", "0.0.0.0:3128")?,
            relay_bind: bind("CODOSEO_RENDER_RELAY_BIND", "127.0.0.1:9223")?,
            policy,
            base_url,
            cdp_sessions: match var("CODOSEO_RENDER_CDP_SESSIONS") {
                None => 1,
                Some(n) => n
                    .parse::<usize>()
                    .ok()
                    .filter(|n| (1..=16).contains(n))
                    .ok_or("CODOSEO_RENDER_CDP_SESSIONS must be a number from 1 to 16")?,
            },
            deny: match var("CODOSEO_RENDER_DENY") {
                // In the cloud policy the server's own public addresses must be listed (they are
                // public, so nothing else keeps a page from them); `none` says there are none
                // to list.
                None if policy == AddressPolicy::Public => {
                    return Err(
                        "CODOSEO_RENDER_DENY must list this server's public addresses in \
                                the cloud policy (or be `none`)"
                            .to_owned(),
                    );
                }
                None => Vec::new(),
                Some(list) if list.eq_ignore_ascii_case("none") => Vec::new(),
                Some(list) => list
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|s| {
                        Cidr::parse(s).ok_or_else(|| {
                            format!("CODOSEO_RENDER_DENY: {s} is not an IP address or range")
                        })
                    })
                    .collect::<Result<_, _>>()?,
            },
        })
    }
}

/// How long the gateway waits at startup for the browser's name to resolve.
/// The second name the gateway looks up to tell its resolver's trouble from a page's.
pub const DEFAULT_PROBE_NAME_2: &str = "dns.google";

pub const BROWSER_RESOLVE_WAIT: std::time::Duration = std::time::Duration::from_secs(60);
/// How often the never-reached addresses are resolved again.
pub const NEVER_REFRESH: std::time::Duration = std::time::Duration::from_secs(30);

/// The addresses of a `host:port`, or of a bare host name.
async fn resolve(host: &str) -> Vec<IpAddr> {
    let target = if host.contains(':') {
        host.to_owned()
    } else {
        format!("{host}:0")
    };
    match tokio::time::timeout(
        crate::guard::LOOKUP_TIMEOUT,
        tokio::net::lookup_host(target),
    )
    .await
    {
        Ok(Ok(a)) => a.map(|a| a.ip()).collect(),
        _ => Vec::new(),
    }
}

/// This machine's (container's) own name, from `/etc/hostname`.
fn own_hostname() -> Option<String> {
    let name = std::fs::read_to_string("/etc/hostname").ok()?;
    let name = name.trim();
    (!name.is_empty() && name.len() <= 253).then(|| name.to_owned())
}

/// What is never reached: the operator's list, the listeners' own addresses, the browser's
/// addresses and this machine's own. The last two are resolved again on every refresh; a
/// refresh that can't resolve keeps what it had.
struct Never {
    fixed: Vec<Cidr>,
    browser: Vec<IpAddr>,
    own: Vec<IpAddr>,
}

impl Never {
    fn all(&self) -> Vec<Cidr> {
        let mut v: Vec<Cidr> = self.fixed.clone();
        for ip in self.browser.iter().chain(&self.own) {
            let c = Cidr::host(*ip);
            if !v.contains(&c) {
                v.push(c);
            }
        }
        v
    }
}

/// Runs the proxy and the relay until `shutdown`. Refuses to start until the browser's address
/// resolves (it is what the proxy must never reach), waiting [`BROWSER_RESOLVE_WAIT`] at most.
pub async fn run(cfg: GatewayConfig, shutdown: CancellationToken) -> std::io::Result<()> {
    let started = tokio::time::Instant::now();
    let browser = loop {
        let found = resolve(&cfg.browser).await;
        if !found.is_empty() {
            break found;
        }
        if started.elapsed() >= BROWSER_RESOLVE_WAIT {
            return Err(std::io::Error::other(format!(
                "the browser's address {} did not resolve",
                cfg.browser
            )));
        }
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    };
    let proxy_bind = cfg.proxy_bind.resolve().await?;
    let relay_bind = cfg.relay_bind.resolve().await?;
    let mut fixed = cfg.deny.clone();
    for bind in [proxy_bind, relay_bind] {
        if !bind.ip().is_unspecified() {
            fixed.push(Cidr::host(bind.ip()));
        }
    }
    let own = match own_hostname() {
        Some(h) => resolve(&h).await,
        None => Vec::new(),
    };
    let mut never = Never {
        fixed,
        browser,
        own,
    };
    if cfg.policy == AddressPolicy::Public && cfg.deny.is_empty() {
        tracing::warn!(
            "render gateway: CODOSEO_RENDER_DENY is none in the cloud policy: pages can reach this \
             server's own public addresses; list them unless the server truly has none"
        );
    }
    let guard_cfg = GuardConfig::new(cfg.policy, cfg.base_url.as_deref(), never.all());
    tracing::info!(never = ?never.all(), "render gateway: addresses never reached");
    let refresher = {
        let guard_cfg = guard_cfg.clone();
        let browser_name = cfg.browser.clone();
        let shutdown = shutdown.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    () = tokio::time::sleep(NEVER_REFRESH) => {}
                    () = shutdown.cancelled() => return,
                }
                let b = resolve(&browser_name).await;
                if !b.is_empty() {
                    never.browser = b;
                }
                if let Some(h) = own_hostname() {
                    let o = resolve(&h).await;
                    if !o.is_empty() {
                        never.own = o;
                    }
                }
                guard_cfg.set_never(never.all());
            }
        })
    };
    let guard = Guard::new(guard_cfg, SystemLookup);
    let proxy = Arc::new(
        Proxy::new(guard, cfg.keys.clone(), TcpConnect, ProxyLimits::default())
            .with_probe_names(cfg.probe_names.clone()),
    );
    let relay = Arc::new(
        Relay::new(
            cfg.keys,
            cfg.browser,
            RelayLimits {
                max_cdp_sessions: cfg.cdp_sessions,
                ..RelayLimits::default()
            },
        )
        .with_reports(proxy.reports())
        .with_control(cfg.control),
    );
    let proxy_listener = TcpListener::bind(proxy_bind).await?;
    let relay_listener = TcpListener::bind(relay_bind).await?;
    tracing::info!(proxy = %proxy_bind, relay = %relay_bind, "render gateway listening");
    tokio::join!(
        proxy.serve(proxy_listener, shutdown.clone()),
        relay.serve(relay_listener, shutdown),
    );
    refresher.abort();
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
        // The cloud policy (the default) needs the server's own addresses, or an explicit none.
        assert!(
            GatewayConfig::from_vars(vars(&[
                ("CODOSEO_RENDER_TOKEN", &secret),
                ("CODOSEO_RENDER_CHROME", "chrome:9222"),
            ]))
            .is_err()
        );
        let cfg = GatewayConfig::from_vars(vars(&[
            ("CODOSEO_RENDER_TOKEN", &secret),
            ("CODOSEO_RENDER_CHROME", "chrome:9222"),
            ("CODOSEO_RENDER_DENY", "none"),
        ]))
        .unwrap();
        assert_eq!(cfg.policy, AddressPolicy::Public);
        assert_eq!(cfg.proxy_bind, Bind::Addr("0.0.0.0:3128".parse().unwrap()));
        assert_eq!(
            cfg.relay_bind,
            Bind::Addr("127.0.0.1:9223".parse().unwrap())
        );
        assert!(cfg.deny.is_empty());
        assert_eq!(cfg.cdp_sessions, 1);
        assert_eq!(cfg.control, "chrome:9224");
        assert_eq!(cfg.probe_names, vec![DEFAULT_PROBE_NAME_2.to_owned()]);
        let probed = GatewayConfig::from_vars(vars(&[
            ("CODOSEO_RENDER_TOKEN", &secret),
            ("CODOSEO_RENDER_CHROME", "chrome:9222"),
            ("CODOSEO_RENDER_DENY", "none"),
            ("BASE_URL", "https://app.example.com/"),
        ]))
        .unwrap();
        assert_eq!(
            probed.probe_names,
            vec![
                "app.example.com".to_owned(),
                DEFAULT_PROBE_NAME_2.to_owned()
            ]
        );
        let selfhost = GatewayConfig::from_vars(vars(&[
            ("CODOSEO_RENDER_TOKEN", &secret),
            ("CODOSEO_RENDER_CHROME", "chrome:9222"),
            ("CODOSEO_MODE", "selfhost"),
            ("CODOSEO_RENDER_PROXY_BIND", "127.0.0.1:1"),
            (
                "CODOSEO_RENDER_DENY",
                "203.0.113.7, 2001:db8::/32, 198.51.100.0/24",
            ),
        ]))
        .unwrap();
        assert_eq!(selfhost.deny.len(), 3);
        assert_eq!(selfhost.policy, AddressPolicy::AllowPrivate);
        assert_eq!(
            selfhost.proxy_bind,
            Bind::Addr("127.0.0.1:1".parse().unwrap())
        );
        let named = GatewayConfig::from_vars(vars(&[
            ("CODOSEO_RENDER_TOKEN", &secret),
            ("CODOSEO_RENDER_CHROME", "chrome:9222"),
            ("CODOSEO_RENDER_RELAY_BIND", "Render-Relay:9223"),
            ("CODOSEO_RENDER_DENY", "203.0.113.7"),
            ("CODOSEO_RENDER_PROXY_BIND", "[::1]:3128"),
        ]))
        .unwrap();
        assert_eq!(named.relay_bind, Bind::Name("render-relay".into(), 9223));
        assert_eq!(named.proxy_bind, Bind::Addr("[::1]:3128".parse().unwrap()));
        for bad in ["nope", "a b:1", ":1", "x:70000", "x:"] {
            assert!(Bind::parse(bad).is_none(), "{bad}");
        }
        assert!(
            GatewayConfig::from_vars(vars(&[
                ("CODOSEO_RENDER_TOKEN", &secret),
                ("CODOSEO_RENDER_CHROME", "chrome:9222"),
                ("CODOSEO_RENDER_RELAY_BIND", "nope"),
            ]))
            .is_err()
        );
        assert!(
            GatewayConfig::from_vars(vars(&[
                ("CODOSEO_RENDER_TOKEN", &secret),
                ("CODOSEO_RENDER_CHROME", "chrome:9222"),
                ("CODOSEO_RENDER_DENY", "1.2.3.4,nope"),
            ]))
            .is_err()
        );
        for bad in ["0", "17", "x"] {
            assert!(
                GatewayConfig::from_vars(vars(&[
                    ("CODOSEO_RENDER_TOKEN", &secret),
                    ("CODOSEO_RENDER_CHROME", "chrome:9222"),
                    ("CODOSEO_RENDER_CDP_SESSIONS", bad),
                ]))
                .is_err()
            );
        }
    }
}
