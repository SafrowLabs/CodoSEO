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
//! | 2. Port | not 80 or 443, nor the one extra port the page's credential names | `Port` |
//! | 3. Our own host | the host (lowercase, trailing dot and leading `www.` aside) is one of ours (`BASE_URL`'s) | `OwnHost` |
//! | 4. Name | `localhost` or a name under `.localhost` | `Blocked` |
//! | 5. IP literal | see step 7, for the literal itself (the URL parser reads `127.1`, `0x7f.0.0.1`, `2130706433` and `[::ffff:127.0.0.1]` as the addresses they are) | `Blocked` |
//! | 6. Resolve | the lookup fails or takes longer than [`LOOKUP_TIMEOUT`] | `Lookup` |
//! | 7. Every resolved address | in the cloud ([`AddressPolicy::Public`]): `codoseo_crawler::guard::is_blocked` (private, loopback, link-local and cloud metadata, CGNAT, documentation, multicast, reserved, and the IPv4 embedded in mapped, compatible, NAT64 and 6to4 IPv6); always: loopback, unspecified, and the addresses listed in `never` (the browser's own CDP address) | dropped from the answer |
//! | 8. | no address is left | `Blocked` |
//!
//! In the cloud, step 7 for names is `GuardedResolver::lookup_checked`, the crawler's own
//! filter; self-hosted ([`AddressPolicy::AllowPrivate`]) reaches private addresses as the crawler
//! does there, but still never loopback or the browser's own address.

use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use codoseo_core::crawl::AddressPolicy;
use codoseo_crawler::guard::{GuardedResolver, Lookup, is_blocked};
use url::{Host, Url};

/// Longest `host:port` the proxy reads.
pub const MAX_AUTHORITY_LEN: usize = 300;
/// Longest a name lookup may take.
pub const LOOKUP_TIMEOUT: Duration = Duration::from_secs(5);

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
    /// Addresses never reached whatever the policy: the browser's own CDP address.
    pub never: Vec<IpAddr>,
}

impl GuardConfig {
    /// The config for `policy`, refusing the host of `base_url` (if it parses).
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
            never,
        }
    }
}

/// The guard: the config and the resolver it checks names with.
pub struct Guard<L: Lookup + Clone> {
    cfg: GuardConfig,
    lookup: L,
    resolver: GuardedResolver<L>,
}

impl<L: Lookup + Clone> Guard<L> {
    pub fn new(cfg: GuardConfig, lookup: L) -> Guard<L> {
        Guard {
            resolver: GuardedResolver::new(lookup.clone()),
            lookup,
            cfg,
        }
    }

    pub fn config(&self) -> &GuardConfig {
        &self.cfg
    }

    /// Where a connection to `authority` (`host:port`, as in a CONNECT request) may go, with
    /// `extra_port` allowed besides 80 and 443.
    pub async fn admit(
        &self,
        authority: &str,
        extra_port: Option<u16>,
    ) -> Result<SocketAddr, Refusal> {
        let (host, port) = parse_authority(authority)?;
        self.admit_host(host, port, extra_port).await
    }

    /// [`Guard::admit`] for a host already read (from a plain `http://` request URL).
    pub async fn admit_host(
        &self,
        host: Host<String>,
        port: u16,
        extra_port: Option<u16>,
    ) -> Result<SocketAddr, Refusal> {
        if !allowed_port(port, extra_port) {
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
        if self.cfg.own_hosts.iter().any(|h| *h == key) {
            return Err(Refusal::OwnHost);
        }
        let bare = name.trim_end_matches('.').to_ascii_lowercase();
        if bare == "localhost" || bare.ends_with(".localhost") {
            return Err(Refusal::Blocked);
        }
        let addrs: Vec<IpAddr> = match self.cfg.policy {
            AddressPolicy::Public => {
                let checked =
                    tokio::time::timeout(LOOKUP_TIMEOUT, self.resolver.lookup_checked(name))
                        .await
                        .map_err(|_| Refusal::Lookup)?;
                match checked {
                    Ok(a) => a.into_iter().map(|a| a.ip()).collect(),
                    Err(codoseo_crawler::guard::GuardError::Lookup { .. }) => {
                        return Err(Refusal::Lookup);
                    }
                    Err(_) => return Err(Refusal::Blocked),
                }
            }
            AddressPolicy::AllowPrivate => {
                tokio::time::timeout(LOOKUP_TIMEOUT, self.lookup.lookup(name))
                    .await
                    .map_err(|_| Refusal::Lookup)?
                    .map_err(|_| Refusal::Lookup)?
            }
        };
        addrs
            .into_iter()
            .find(|ip| self.ip_allowed(*ip))
            .map(|ip| SocketAddr::new(ip, port))
            .ok_or(Refusal::Blocked)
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

/// Step 2: 80, 443 and the credential's own port.
pub fn allowed_port(port: u16, extra: Option<u16>) -> bool {
    port == 80 || port == 443 || Some(port) == extra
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
    fn only_web_ports_and_the_credentials_one() {
        assert!(allowed_port(80, None));
        assert!(allowed_port(443, None));
        assert!(!allowed_port(22, None));
        assert!(!allowed_port(8080, None));
        assert!(allowed_port(8080, Some(8080)));
        assert!(!allowed_port(8081, Some(8080)));
    }
}
