//! Every decision the render gateway's proxy makes about where the browser may connect, in one
//! place. The proxy calls [`Guard::admit`] once per connection and connects to exactly the
//! [`SocketAddr`] it returns: the name is resolved here, once, and never again, so a DNS answer
//! that changes between a check and a connection (rebinding) can't move the connection.
//!
//! The decision, in order (the first refusal wins):
//!
//! | Step | Refused when | [`Refusal`] |
//! |---|---|---|
//! | 1. Read the target | not `host:port`; longer than [`MAX_AUTHORITY_LEN`]; userinfo (`@`), a path, query, fragment, backslash, `%` escape, whitespace or control character; an empty host; a port that is not 1 to 5 plain digits in 1..=65535 | `BadTarget` |
//! | 2. Port | not 80 or 443, nor the one extra port the page's credential names on the one host it names (or that host's `www.` twin) | `Port` |
//! | 3. Our own host | the host (lowercase, trailing dot and leading `www.` aside) is one of ours (`BASE_URL`'s) | `OwnHost` |
//! | 4. Name | `localhost` or a name under `.localhost` | `Blocked` |
//! | 5. IP literal | see step 7, for the literal itself (the URL parser reads `127.1`, `0x7f.0.0.1`, `2130706433` and `[::ffff:127.0.0.1]` as the addresses they are) | `Blocked` |
//! | 6. Resolve | the lookup fails, takes longer than [`LOOKUP_TIMEOUT`], or waits that long for one of [`MAX_LOOKUPS`] slots | `Lookup` |
//! | 7. Every resolved address | in the cloud ([`AddressPolicy::Public`]): `codoseo_crawler::guard::is_blocked` (private, loopback, link-local and cloud metadata, CGNAT, documentation, multicast, reserved, and the IPv4 embedded in mapped, compatible, NAT64 and 6to4 IPv6); always: loopback, unspecified, and the addresses in `never` (the browser's, the gateway's own, and `CODOSEO_RENDER_DENY`, kept fresh by the gateway) | dropped from the answer |
//! | 8. | no address is left | `Blocked` |
//!
//! In the cloud, step 7 for names is `GuardedResolver::lookup_checked`, the crawler's own
//! filter; self-hosted ([`AddressPolicy::AllowPrivate`]) reaches private addresses as the crawler
//! does there, but still never loopback or the browser's own address.
//!
//! Step 3 compares names only. It is not a trust boundary: our own app is public, and reaching
//! it through its address is no more than any visitor can do. It is not extended to the
//! addresses `BASE_URL` resolves to, because behind a CDN (codoseo.com is behind Cloudflare)
//! those are shared with many other sites, which would then never render; the origin server's
//! own public address belongs in `CODOSEO_RENDER_DENY` instead.

use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use codoseo_core::crawl::AddressPolicy;
use codoseo_crawler::guard::{GuardError, GuardedResolver, Lookup, is_blocked};
use tokio::sync::Semaphore;
use url::{Host, Url};

use crate::token::ExtraPort;

/// Longest `host:port` the proxy reads.
pub const MAX_AUTHORITY_LEN: usize = 300;
/// Longest a name lookup may take.
pub const LOOKUP_TIMEOUT: Duration = Duration::from_secs(5);
/// Name lookups running at once. A lookup that times out keeps its slot until the resolver
/// thread it runs on is done, so slow lookups can't pile up threads.
pub const MAX_LOOKUPS: usize = 32;

/// Why a connection was refused. The proxy answers 403 for each and logs the reason.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    #[error("not a host:port target")]
    BadTarget,
    #[error("port {0} is not allowed")]
    Port(u16),
    #[error("our own host")]
    OwnHost,
    #[error("a private or internal address")]
    Blocked,
    #[error("the name did not resolve")]
    Lookup,
}

/// What the guard knows of the install.
#[derive(Debug, Clone)]
pub struct GuardConfig {
    pub policy: AddressPolicy,
    /// Our own host names (from `BASE_URL`), compared without a trailing dot or a leading
    /// `www.`.
    pub own_hosts: Vec<String>,
    /// Addresses never reached whatever the policy: the browser's own address, the gateway's
    /// own, and any the operator lists (`CODOSEO_RENDER_DENY`). Shared, so the gateway can
    /// refresh it while it runs.
    never: Arc<RwLock<Vec<IpAddr>>>,
}

impl GuardConfig {
    /// The config for `policy`, refusing the host of `base_url` (if it parses) and `never`.
    pub fn new(policy: AddressPolicy, base_url: Option<&str>, never: Vec<IpAddr>) -> GuardConfig {
        let own_hosts = base_url
            .and_then(|b| Url::parse(b).ok())
            .and_then(|u| u.host_str().map(name_key))
            .filter(|h| !h.is_empty())
            .into_iter()
            .collect();
        GuardConfig {
            policy,
            own_hosts,
            never: Arc::new(RwLock::new(never)),
        }
    }

    /// Replaces the never-reached addresses.
    pub fn set_never(&self, never: Vec<IpAddr>) {
        *self.never.write().unwrap_or_else(|p| p.into_inner()) = never;
    }

    /// The never-reached addresses now.
    pub fn never(&self) -> Vec<IpAddr> {
        self.never.read().unwrap_or_else(|p| p.into_inner()).clone()
    }
}

/// The guard: the config and the resolver it checks names with.
pub struct Guard<L: Lookup + Clone> {
    cfg: GuardConfig,
    lookup: L,
    lookups: Arc<Semaphore>,
}

impl<L: Lookup + Clone> Guard<L> {
    pub fn new(cfg: GuardConfig, lookup: L) -> Guard<L> {
        Guard {
            lookup,
            cfg,
            lookups: Arc::new(Semaphore::new(MAX_LOOKUPS)),
        }
    }

    pub fn config(&self) -> &GuardConfig {
        &self.cfg
    }

    /// Where a connection to `authority` (`host:port`, as in a CONNECT request) may go, with
    /// the credential's `extra` port allowed on its host besides 80 and 443.
    pub async fn admit(
        &self,
        authority: &str,
        extra: Option<&ExtraPort>,
    ) -> Result<SocketAddr, Refusal> {
        let (host, port) = parse_authority(authority)?;
        self.admit_host(host, port, extra).await
    }

    /// [`Guard::admit`] for a host already read (from a plain `http://` request URL).
    pub async fn admit_host(
        &self,
        host: Host<String>,
        port: u16,
        extra: Option<&ExtraPort>,
    ) -> Result<SocketAddr, Refusal> {
        if !allowed_port(port, &host, extra) {
            return Err(Refusal::Port(port));
        }
        let ip = match host {
            Host::Ipv4(v4) => IpAddr::V4(v4),
            Host::Ipv6(v6) => IpAddr::V6(v6),
            Host::Domain(name) => return self.admit_name(&name, port).await,
        };
        if self.ip_allowed(ip) {
            Ok(SocketAddr::new(ip, port))
        } else {
            Err(Refusal::Blocked)
        }
    }

    async fn admit_name(&self, name: &str, port: u16) -> Result<SocketAddr, Refusal> {
        let key = name_key(name);
        if self.cfg.own_hosts.contains(&key) {
            return Err(Refusal::OwnHost);
        }
        let bare = name.trim_end_matches('.').to_ascii_lowercase();
        if bare == "localhost" || bare.ends_with(".localhost") {
            return Err(Refusal::Blocked);
        }
        let addrs = self.resolve(name).await?;
        addrs
            .into_iter()
            .find(|ip| self.ip_allowed(*ip))
            .map(|ip| SocketAddr::new(ip, port))
            .ok_or(Refusal::Blocked)
    }

    /// Step 6: the name's addresses (in the cloud, through the crawler's `GuardedResolver`,
    /// which already drops blocked ones). The lookup runs in a task of its own that holds one
    /// of [`MAX_LOOKUPS`] slots until it is done, even after [`LOOKUP_TIMEOUT`] gave up on it.
    async fn resolve(&self, name: &str) -> Result<Vec<IpAddr>, Refusal> {
        let wait = tokio::time::Instant::now() + LOOKUP_TIMEOUT;
        let permit = tokio::time::timeout_at(wait, Arc::clone(&self.lookups).acquire_owned())
            .await
            .map_err(|_| Refusal::Lookup)?
            .map_err(|_| Refusal::Lookup)?;
        let lookup = self.lookup.clone();
        let policy = self.cfg.policy;
        let name = name.to_owned();
        let task = tokio::spawn(async move {
            let r = match policy {
                AddressPolicy::Public => {
                    match GuardedResolver::new(lookup).lookup_checked(&name).await {
                        Ok(a) => Ok(a.into_iter().map(|a| a.ip()).collect()),
                        Err(GuardError::Lookup { .. }) => Err(Refusal::Lookup),
                        Err(_) => Err(Refusal::Blocked),
                    }
                }
                AddressPolicy::AllowPrivate => {
                    lookup.lookup(&name).await.map_err(|_| Refusal::Lookup)
                }
            };
            drop(permit);
            r
        });
        match tokio::time::timeout_at(wait, task).await {
            Ok(Ok(r)) => r,
            _ => Err(Refusal::Lookup),
        }
    }

    /// Step 7 of the table: whether the proxy may connect to `ip`.
    pub fn ip_allowed(&self, ip: IpAddr) -> bool {
        let canonical = canonical(ip);
        if canonical.is_loopback() || canonical.is_unspecified() {
            return false;
        }
        if self
            .cfg
            .never
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .any(|n| canonical == self::canonical(*n))
        {
            return false;
        }
        match self.cfg.policy {
            AddressPolicy::Public => !is_blocked(ip),
            AddressPolicy::AllowPrivate => true,
        }
    }
}

/// An IPv4-mapped IPv6 address as its IPv4 address; anything else as it is.
fn canonical(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(ip, IpAddr::V4),
        v4 => v4,
    }
}

/// Step 2: 80, 443, and the credential's extra port on the credential's host (its `www.` twin
/// too) and no other.
pub fn allowed_port(port: u16, host: &Host<String>, extra: Option<&ExtraPort>) -> bool {
    if port == 80 || port == 443 {
        return true;
    }
    let Some(extra) = extra else { return false };
    let host = match host {
        Host::Domain(d) => name_key(d),
        Host::Ipv4(v4) => v4.to_string(),
        Host::Ipv6(_) => return false,
    };
    port == extra.port && host == name_key(&extra.host)
}

/// A host name as compared with our own: lowercase, without a trailing dot or a leading
/// `www.`.
fn name_key(host: &str) -> String {
    let h = host.trim_end_matches('.').to_ascii_lowercase();
    match h.strip_prefix("www.") {
        Some(rest) => rest.to_owned(),
        None => h,
    }
}

/// Step 1: the host and port of a `host:port` target. The host is read by the URL parser, the
/// way a browser reads it (IDNA, IPv4 in its shorthand forms); anything a host name never needs
/// is refused before it gets there.
pub fn parse_authority(authority: &str) -> Result<(Host<String>, u16), Refusal> {
    if authority.is_empty() || authority.len() > MAX_AUTHORITY_LEN {
        return Err(Refusal::BadTarget);
    }
    if authority.bytes().any(|b| {
        b.is_ascii_control()
            || b.is_ascii_whitespace()
            || matches!(b, b'@' | b'/' | b'\\' | b'?' | b'#' | b'%')
            || !b.is_ascii()
    }) {
        return Err(Refusal::BadTarget);
    }
    let (host, port) = if let Some(rest) = authority.strip_prefix('[') {
        let (v6, port) = rest.split_once("]:").ok_or(Refusal::BadTarget)?;
        (format!("[{v6}]"), port)
    } else {
        let (host, port) = authority.rsplit_once(':').ok_or(Refusal::BadTarget)?;
        if host.contains(':') || host.contains('[') || host.contains(']') {
            return Err(Refusal::BadTarget);
        }
        (host.to_owned(), port)
    };
    if host.is_empty()
        || port.is_empty()
        || port.len() > 5
        || !port.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(Refusal::BadTarget);
    }
    let port: u16 = port.parse().map_err(|_| Refusal::BadTarget)?;
    if port == 0 {
        return Err(Refusal::BadTarget);
    }
    let url = Url::parse(&format!("http://{host}/")).map_err(|_| Refusal::BadTarget)?;
    let host = url.host().ok_or(Refusal::BadTarget)?.to_owned();
    if matches!(&host, Host::Domain(d) if d.is_empty()) {
        return Err(Refusal::BadTarget);
    }
    Ok((host, port))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targets_read_like_a_browser_reads_them() {
        let ip = |s: &str| match parse_authority(s).unwrap() {
            (Host::Ipv4(v4), p) => (IpAddr::V4(v4), p),
            (Host::Ipv6(v6), p) => (IpAddr::V6(v6), p),
            other => panic!("{s}: {other:?}"),
        };
        assert_eq!(ip("127.1:80").0, "127.0.0.1".parse::<IpAddr>().unwrap());
        assert_eq!(
            ip("0x7f.0.0.1:80").0,
            "127.0.0.1".parse::<IpAddr>().unwrap()
        );
        assert_eq!(
            ip("2130706433:80").0,
            "127.0.0.1".parse::<IpAddr>().unwrap()
        );
        assert_eq!(
            ip("0177.0.0.1:80").0,
            "127.0.0.1".parse::<IpAddr>().unwrap()
        );
        assert_eq!(
            ip("169.254.169.254:80").0,
            "169.254.169.254".parse::<IpAddr>().unwrap()
        );
        assert_eq!(ip("[::ffff:127.0.0.1]:443").1, 443);
        assert_eq!(
            parse_authority("Example.COM.:443").unwrap(),
            (Host::Domain("example.com.".to_owned()), 443)
        );
        // IDNA to punycode.
        assert_eq!(
            parse_authority("bücher.de:443").map(|(h, _)| h),
            Err(Refusal::BadTarget),
            "non-ASCII bytes are refused before parsing"
        );
        assert_eq!(
            parse_authority("xn--bcher-kva.de:443").unwrap().0,
            Host::Domain("xn--bcher-kva.de".to_owned())
        );
    }

    #[test]
    fn odd_targets_are_refused() {
        for bad in [
            "",
            "example.com",
            "example.com:",
            ":443",
            "example.com:0",
            "example.com:65536",
            "example.com:+443",
            "example.com: 443",
            "example.com:443 ",
            "example.com:4430000",
            "user@example.com:443",
            "example.com/x:443",
            "example.com\\x:443",
            "exa%6dple.com:443",
            "127.0.0.1%2e:443",
            "example.com?:443",
            "example.com#:443",
            "exam ple.com:443",
            "exam\tple.com:443",
            "::1:443",
            "[::1]443",
            "[::1:443",
            "a:b:443",
            "[]:443",
            "999.1.1.1.1:443",
        ] {
            assert_eq!(parse_authority(bad), Err(Refusal::BadTarget), "{bad:?}");
        }
        assert_eq!(
            parse_authority(&format!("{}.com:443", "a".repeat(400))),
            Err(Refusal::BadTarget)
        );
    }

    #[test]
    fn only_web_ports_and_the_credentials_one_on_its_host() {
        let d = |s: &str| Host::Domain(s.to_owned());
        let extra = ExtraPort::new(8080, "shop.com").unwrap();
        assert!(allowed_port(80, &d("x.com"), None));
        assert!(allowed_port(443, &d("x.com"), Some(&extra)));
        assert!(!allowed_port(22, &d("shop.com"), None));
        assert!(!allowed_port(8080, &d("shop.com"), None));
        assert!(allowed_port(8080, &d("shop.com"), Some(&extra)));
        assert!(allowed_port(8080, &d("WWW.Shop.com."), Some(&extra)));
        assert!(!allowed_port(8081, &d("shop.com"), Some(&extra)));
        assert!(!allowed_port(8080, &d("other.com"), Some(&extra)));
        assert!(!allowed_port(8080, &d("shop.com.evil.com"), Some(&extra)));
        let ip = ExtraPort::new(8080, "203.0.113.9").unwrap();
        assert!(allowed_port(
            8080,
            &Host::Ipv4("203.0.113.9".parse().unwrap()),
            Some(&ip)
        ));
        assert!(!allowed_port(
            8080,
            &Host::Ipv4("203.0.113.8".parse().unwrap()),
            Some(&ip)
        ));
        assert!(!allowed_port(
            8080,
            &Host::Ipv6("::1".parse().unwrap()),
            Some(&ip)
        ));
    }
}
