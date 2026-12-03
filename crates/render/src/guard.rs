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
//! | 6. Resolve | waiting [`LOOKUP_TIMEOUT`] for one of the page's [`MAX_LOOKUPS_PER_PAGE`] slots and one of all pages' [`MAX_LOOKUPS`]; then the lookup fails or itself takes longer than [`LOOKUP_TIMEOUT`] (the name is then refused to that page, and only to it, for [`NEGATIVE_TTL`]) | `Lookup` |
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

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex, RwLock};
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
/// Name lookups running at once, all pages together. A lookup that times out keeps its slot
/// until the resolver thread it runs on is done, so slow lookups can't pile up threads.
pub const MAX_LOOKUPS: usize = 128;
/// Name lookups one page (one credential) may have running at once.
pub const MAX_LOOKUPS_PER_PAGE: usize = 4;
/// How long a name whose lookup timed out is refused to the page that asked, without being
/// looked up again.
pub const NEGATIVE_TTL: Duration = Duration::from_secs(60);
/// Names remembered as timed out, at most.
const MAX_NEGATIVE: usize = 4096;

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
    /// The name does not exist (or has no address): the page's doing.
    #[error("the name did not resolve")]
    Lookup,
    /// The name could not be looked up: the resolver failed or did not answer in time. Not known
    /// to be the page's doing.
    #[error("the name could not be looked up")]
    LookupFailed,
    /// Every lookup slot of the gateway was taken: the gateway's trouble, not the page's.
    #[error("the gateway's lookups were all busy")]
    LookupBusy,
}

/// Whether a failed lookup's error says the name does not exist (or has no address), as glibc
/// and musl word it, rather than that the resolver failed.
pub fn name_does_not_exist(reason: &str) -> bool {
    [
        "Name or service not known",
        "No address associated with hostname",
        "Name does not resolve",
        "Name has no usable address",
        "no such host",
    ]
    .iter()
    .any(|m| reason.contains(m))
}

fn lookup_error(reason: &str) -> Refusal {
    if name_does_not_exist(reason) {
        Refusal::Lookup
    } else {
        Refusal::LookupFailed
    }
}

/// What the guard knows of the install.
#[derive(Debug, Clone)]
pub struct GuardConfig {
    pub policy: AddressPolicy,
    /// Our own host names (from `BASE_URL`), compared without a trailing dot or a leading
    /// `www.`.
    pub own_hosts: Vec<String>,
    /// Addresses never reached whatever the policy: the browser's own address, the gateway's
    /// own, and any the operator lists (`CODOSEO_RENDER_DENY`, ranges allowed). Shared, so the
    /// gateway can refresh it while it runs.
    never: Arc<RwLock<Vec<Cidr>>>,
}

impl GuardConfig {
    /// The config for `policy`, refusing the host of `base_url` (if it parses) and `never`.
    pub fn new(policy: AddressPolicy, base_url: Option<&str>, never: Vec<Cidr>) -> GuardConfig {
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
    pub fn set_never(&self, never: Vec<Cidr>) {
        *self.never.write().unwrap_or_else(|p| p.into_inner()) = never;
    }

    /// The never-reached addresses now.
    pub fn never(&self) -> Vec<Cidr> {
        self.never.read().unwrap_or_else(|p| p.into_inner()).clone()
    }
}

/// The guard: the config and the resolver it checks names with.
pub struct Guard<L: Lookup + Clone> {
    cfg: GuardConfig,
    lookup: L,
    lookups: Arc<Semaphore>,
    per_page: Mutex<HashMap<String, Arc<Semaphore>>>,
    timed_out: Arc<Mutex<HashMap<String, tokio::time::Instant>>>,
}

impl<L: Lookup + Clone> Guard<L> {
    /// Whether the gateway's own resolver answers for `name` (a name known to resolve) within
    /// [`LOOKUP_TIMEOUT`]: a failed lookup of a page's name is the gateway's trouble only if this
    /// fails too.
    pub async fn resolver_answers(&self, name: &str) -> bool {
        matches!(
            tokio::time::timeout(LOOKUP_TIMEOUT, self.lookup.lookup(name)).await,
            Ok(Ok(addrs)) if !addrs.is_empty()
        )
    }

    pub fn new(cfg: GuardConfig, lookup: L) -> Guard<L> {
        Guard {
            lookup,
            cfg,
            lookups: Arc::new(Semaphore::new(MAX_LOOKUPS)),
            per_page: Mutex::new(HashMap::new()),
            timed_out: Arc::new(Mutex::new(HashMap::new())),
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
        self.admit_for("", authority, extra).await
    }

    /// [`Guard::admit`] for one page (its credential), whose lookups count against its own
    /// [`MAX_LOOKUPS_PER_PAGE`].
    pub async fn admit_for(
        &self,
        page: &str,
        authority: &str,
        extra: Option<&ExtraPort>,
    ) -> Result<SocketAddr, Refusal> {
        let (host, port) = parse_authority(authority)?;
        self.admit_host_for(page, host, port, extra).await
    }

    /// [`Guard::admit`] for a host already read (from a plain `http://` request URL).
    pub async fn admit_host(
        &self,
        host: Host<String>,
        port: u16,
        extra: Option<&ExtraPort>,
    ) -> Result<SocketAddr, Refusal> {
        self.admit_host_for("", host, port, extra).await
    }

    /// [`Guard::admit_host`] for one page.
    pub async fn admit_host_for(
        &self,
        page: &str,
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
            Host::Domain(name) => return self.admit_name(page, &name, port).await,
        };
        if self.ip_allowed(ip) {
            Ok(SocketAddr::new(ip, port))
        } else {
            Err(Refusal::Blocked)
        }
    }

    async fn admit_name(&self, page: &str, name: &str, port: u16) -> Result<SocketAddr, Refusal> {
        let key = name_key(name);
        if self.cfg.own_hosts.contains(&key) {
            return Err(Refusal::OwnHost);
        }
        let bare = name.trim_end_matches('.').to_ascii_lowercase();
        if bare == "localhost" || bare.ends_with(".localhost") {
            return Err(Refusal::Blocked);
        }
        let addrs = self.resolve(page, name).await?;
        addrs
            .into_iter()
            .find(|ip| self.ip_allowed(*ip))
            .map(|ip| SocketAddr::new(ip, port))
            .ok_or(Refusal::Blocked)
    }

    /// Step 6: the name's addresses (in the cloud, through the crawler's `GuardedResolver`,
    /// which already drops blocked ones).
    ///
    /// The lookup runs in a task of its own that holds a slot of the page's
    /// ([`MAX_LOOKUPS_PER_PAGE`]) and one of all pages' ([`MAX_LOOKUPS`]) until it is done, even
    /// after [`LOOKUP_TIMEOUT`] gave up on it. Its timeout starts once both slots are held, and
    /// only a lookup that ran that whole time marks its name as timed out, for the asking page
    /// alone, for [`NEGATIVE_TTL`]. So a page that asks for many names in a zone whose servers
    /// never answer holds at most its own few slots and pays only for fresh names, and it can't
    /// make a name (a CDN's, another customer's) fail for any other page.
    async fn resolve(&self, page: &str, name: &str) -> Result<Vec<IpAddr>, Refusal> {
        let name_key = name.trim_end_matches('.').to_ascii_lowercase();
        // Per page: one page's slow names never make a name fail for another page.
        let key = format!("{page}\n{name_key}");
        if lock(&self.timed_out)
            .get(&key)
            .is_some_and(|until| *until > tokio::time::Instant::now())
        {
            return Err(Refusal::LookupFailed);
        }
        // Waiting for a slot has its own limit; the lookup's starts once both are held.
        let wait = tokio::time::Instant::now() + LOOKUP_TIMEOUT;
        let page_slots = {
            let mut map = lock(&self.per_page);
            if map.len() >= 4096 {
                // Pages with no lookup running are forgotten.
                map.retain(|_, s| s.available_permits() < MAX_LOOKUPS_PER_PAGE);
            }
            Arc::clone(
                map.entry(page.to_owned())
                    .or_insert_with(|| Arc::new(Semaphore::new(MAX_LOOKUPS_PER_PAGE))),
            )
        };
        // Waiting on the page's own slots is the page's doing (it holds them); waiting on the
        // gateway's is not.
        let page_permit = tokio::time::timeout_at(wait, page_slots.acquire_owned())
            .await
            .map_err(|_| Refusal::Lookup)?
            .map_err(|_| Refusal::Lookup)?;
        let permit = tokio::time::timeout_at(wait, Arc::clone(&self.lookups).acquire_owned())
            .await
            .map_err(|_| Refusal::LookupBusy)?
            .map_err(|_| Refusal::LookupBusy)?;
        let lookup = self.lookup.clone();
        let policy = self.cfg.policy;
        let task_name = name.to_owned();
        let task = tokio::spawn(async move {
            let r = match policy {
                AddressPolicy::Public => {
                    match GuardedResolver::new(lookup)
                        .lookup_checked(&task_name)
                        .await
                    {
                        Ok(a) => Ok(a.into_iter().map(|a| a.ip()).collect()),
                        Err(GuardError::Lookup { reason, .. }) => Err(lookup_error(&reason)),
                        Err(_) => Err(Refusal::Blocked),
                    }
                }
                AddressPolicy::AllowPrivate => lookup
                    .lookup(&task_name)
                    .await
                    .map_err(|e| lookup_error(&e.to_string())),
            };
            drop(permit);
            drop(page_permit);
            r
        });
        match tokio::time::timeout(LOOKUP_TIMEOUT, task).await {
            Ok(Ok(r)) => r,
            Ok(Err(_)) => Err(Refusal::LookupFailed),
            Err(_) => {
                // The lookup itself ran its whole time: remembered, for this page only.
                let mut cache = lock(&self.timed_out);
                if cache.len() >= MAX_NEGATIVE {
                    let now = tokio::time::Instant::now();
                    cache.retain(|_, until| *until > now);
                }
                if cache.len() < MAX_NEGATIVE {
                    cache.insert(key, tokio::time::Instant::now() + NEGATIVE_TTL);
                }
                Err(Refusal::LookupFailed)
            }
        }
    }

    /// Step 7 of the table: whether the proxy may connect to `ip`.
    pub fn ip_allowed(&self, ip: IpAddr) -> bool {
        let canonical = canonical(ip);
        if canonical.is_loopback() || canonical.is_unspecified() {
            return false;
        }
        let never = self.cfg.never.read().unwrap_or_else(|p| p.into_inner());
        if forms(ip)
            .iter()
            .any(|f| never.iter().any(|n| n.contains(*f)))
        {
            return false;
        }
        match self.cfg.policy {
            AddressPolicy::Public => !is_blocked(ip),
            AddressPolicy::AllowPrivate => true,
        }
    }
}

/// An address, or a range of them, never reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cidr {
    net: IpAddr,
    prefix: u8,
}

impl From<IpAddr> for Cidr {
    fn from(ip: IpAddr) -> Cidr {
        Cidr::host(ip)
    }
}

impl Cidr {
    /// One address.
    pub fn host(ip: IpAddr) -> Cidr {
        Cidr {
            net: ip,
            prefix: if ip.is_ipv4() { 32 } else { 128 },
        }
    }

    /// `a.b.c.d`, `a.b.c.d/n`, an IPv6 address, or `x::/n`.
    pub fn parse(s: &str) -> Option<Cidr> {
        let s = s.trim();
        let (ip, prefix) = match s.split_once('/') {
            Some((ip, p)) => {
                if p.is_empty() || p.len() > 3 || !p.bytes().all(|b| b.is_ascii_digit()) {
                    return None;
                }
                (ip.parse::<IpAddr>().ok()?, Some(p.parse::<u8>().ok()?))
            }
            None => (s.parse::<IpAddr>().ok()?, None),
        };
        let max = if ip.is_ipv4() { 32 } else { 128 };
        let prefix = prefix.unwrap_or(max);
        if prefix > max {
            return None;
        }
        Some(Cidr {
            net: mask(ip, prefix),
            prefix,
        })
    }

    /// Whether `ip` is in the range (same family only).
    pub fn contains(&self, ip: IpAddr) -> bool {
        match (self.net, ip) {
            (IpAddr::V4(_), IpAddr::V4(_)) | (IpAddr::V6(_), IpAddr::V6(_)) => {
                mask(ip, self.prefix) == self.net
            }
            _ => false,
        }
    }
}

fn mask(ip: IpAddr, prefix: u8) -> IpAddr {
    match ip {
        IpAddr::V4(v4) => {
            let bits = u32::from(v4);
            let m = if prefix == 0 {
                0
            } else {
                u32::MAX << (32 - u32::from(prefix))
            };
            IpAddr::V4(Ipv4Addr::from(bits & m))
        }
        IpAddr::V6(v6) => {
            let bits = u128::from(v6);
            let m = if prefix == 0 {
                0
            } else {
                u128::MAX << (128 - u32::from(prefix))
            };
            IpAddr::V6(Ipv6Addr::from(bits & m))
        }
    }
}

/// Every address `ip` reaches as: itself, and the IPv4 address inside an IPv6 one (mapped,
/// compatible, NAT64 `64:ff9b::/96` and 6to4 `2002::/16`), so a denied IPv4 address is denied
/// in each of those spellings too.
pub fn forms(ip: IpAddr) -> Vec<IpAddr> {
    let mut out = vec![ip];
    if let IpAddr::V6(v6) = ip {
        let s = v6.segments();
        let tail = |hi: u16, lo: u16| {
            IpAddr::V4(Ipv4Addr::new(
                (hi >> 8) as u8,
                hi as u8,
                (lo >> 8) as u8,
                lo as u8,
            ))
        };
        if let Some(v4) = v6.to_ipv4_mapped() {
            out.push(IpAddr::V4(v4));
        } else if (s[..6].iter().all(|&x| x == 0) && !(s[6] == 0 && s[7] <= 1))
            || (s[0] == 0x0064 && s[1] == 0xff9b && s[2..6].iter().all(|&x| x == 0))
        {
            // Compatible (`::a.b.c.d`) and NAT64 (`64:ff9b::/96`): the last 32 bits.
            out.push(tail(s[6], s[7]));
        } else if s[0] == 0x2002 {
            out.push(tail(s[1], s[2]));
        }
    }
    out
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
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
    fn a_name_that_does_not_exist_is_told_from_a_resolver_that_failed() {
        for nx in [
            "failed to lookup address information: Name or service not known",
            "failed to lookup address information: Name does not resolve",
            "failed to lookup address information: No address associated with hostname",
        ] {
            assert_eq!(lookup_error(nx), Refusal::Lookup, "{nx}");
        }
        for outage in [
            "failed to lookup address information: Temporary failure in name resolution",
            "failed to lookup address information: Try again",
            "connection refused",
        ] {
            assert_eq!(lookup_error(outage), Refusal::LookupFailed, "{outage}");
        }
    }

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
    fn deny_ranges_cover_every_spelling_of_an_address() {
        let c = |s: &str| Cidr::parse(s).unwrap();
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        assert!(c("203.0.113.0/24").contains(ip("203.0.113.77")));
        assert!(!c("203.0.113.0/24").contains(ip("203.0.114.1")));
        assert!(c("203.0.113.7").contains(ip("203.0.113.7")));
        assert!(c("2001:db8::/32").contains(ip("2001:db8:1::5")));
        assert!(!c("203.0.113.0/24").contains(ip("::ffff:203.0.113.7")));
        assert_eq!(Cidr::parse("1.2.3.4/33"), None);
        assert_eq!(Cidr::parse("1.2.3.4/+8"), None);
        assert_eq!(Cidr::parse("1.2.3.4/"), None);
        assert_eq!(Cidr::parse("nope"), None);
        assert_eq!(c("10.1.2.3/8"), c("10.0.0.0/8"));
        let denied = c("203.0.113.0/24");
        for spelling in [
            "203.0.113.7",
            "::ffff:203.0.113.7",
            "::203.0.113.7",
            "64:ff9b::cb00:7107",
            "2002:cb00:7107::1",
        ] {
            assert!(
                forms(ip(spelling)).iter().any(|f| denied.contains(*f)),
                "{spelling}"
            );
        }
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
