//! The render gateway's forward proxy: the only way out for the browser.
//!
//! One connection, one request:
//!
//! 1. A pre-auth slot ([`crate::admission`]: [`ProxyLimits::max_pre_auth`] overall,
//!    [`ProxyLimits::max_pre_auth_per_peer`] per peer address); none free: the connection is
//!    closed. Once the credential holds (step 4) it becomes a session slot
//!    ([`ProxyLimits::max_clients`]; none free: 503).
//! 2. The request head, at most [`ProxyLimits::max_head`] bytes within
//!    [`ProxyLimits::head_timeout`] (a slow or oversized head is cut off: 408 or 431).
//! 3. `CONNECT host:port`, or an absolute `http://` URL (any other form: 400; `https://` in a
//!    request line: 400, since the browser tunnels those).
//! 4. A valid page credential in `Proxy-Authorization` ([`crate::token`]); none, forged or
//!    expired: 407.
//! 5. The page's connection cap and byte budget ([`crate::token::Claims`]), and at most
//!    [`ProxyLimits::max_open_per_page`] of its connections open at once; past either: 429.
//! 6. [`Guard::admit`] (every address decision, see [`crate::guard`]); refused: 403.
//! 7. A connection to exactly the address the guard returned, within
//!    [`ProxyLimits::connect_timeout`]; failed: 502.
//! 8. CONNECT: `200`, then a tunnel (end to end, so only that host is ever reached through it).
//!    Plain http, one request per connection: the head in origin form with `Connection: close`
//!    and without the `Proxy-*` headers, exactly the body its `Content-Length` declares
//!    (`Transfer-Encoding`: 501; bytes past the body: 400), then one response, its head
//!    rewritten with `Connection: close` and `Proxy-Connection: close` and nothing about proxies
//!    (an origin's 407 or 1xx: 502), then its body. Any byte from the client after its request
//!    ends the connection, so a second request never reaches the first one's origin.
//!    Either way the bytes count against the page's budget, an idle connection ends after
//!    [`ProxyLimits::idle`], and every connection of the page ends when its credential expires.
//!
//! Each refusal and upstream failure after step 4 is counted for the page ([`crate::report`]),
//! so the worker can tell a page the gateway refused from a gateway that failed.

use std::collections::HashMap;
use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use codoseo_crawler::guard::Lookup;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::admission::{Admission, PreAuth, Slots};
use crate::guard::{Guard, Refusal};
use crate::head::{HeadError, RequestHead, read_head, read_response_head};
use crate::pipe::{Budget, PipeLimits, pipe};
use crate::report::{Reports, Seen};
use crate::token::{Claims, Keys, basic_credentials};

/// Largest response head read from an origin.
pub const MAX_RESPONSE_HEAD: usize = 64 * 1024;

/// The proxy's own limits.
#[derive(Debug, Clone)]
pub struct ProxyLimits {
    /// Authenticated connections served at once; more are answered 503.
    pub max_clients: usize,
    /// Connections still showing their credential, all peers together; more are closed.
    pub max_pre_auth: usize,
    /// Connections still showing their credential, per peer address (the browser opens many at
    /// once from one address).
    pub max_pre_auth_per_peer: u32,
    /// Largest request head.
    pub max_head: usize,
    /// Time for the whole request head.
    pub head_timeout: Duration,
    /// Time to connect upstream.
    pub connect_timeout: Duration,
    /// A connection with no byte either way for this long ends.
    pub idle: Duration,
    /// Pages tracked at once (their connection counts and budgets).
    pub max_pages: usize,
    /// Connections one page (one credential) may have open at once, so a few pages can't take
    /// every session slot.
    pub max_open_per_page: u32,
}

impl Default for ProxyLimits {
    fn default() -> ProxyLimits {
        ProxyLimits {
            max_clients: 256,
            max_pre_auth: 128,
            max_pre_auth_per_peer: 64,
            max_head: 16 * 1024,
            head_timeout: Duration::from_secs(3),
            connect_timeout: Duration::from_secs(10),
            idle: Duration::from_secs(30),
            max_pages: 1024,
            max_open_per_page: 32,
        }
    }
}

/// Opens upstream connections. Tests replace it to see which address the proxy asked for.
pub trait Connect: Send + Sync + 'static {
    fn connect(&self, addr: SocketAddr) -> impl Future<Output = io::Result<TcpStream>> + Send;
}

/// The real connector.
#[derive(Debug, Clone, Copy, Default)]
pub struct TcpConnect;

impl Connect for TcpConnect {
    fn connect(&self, addr: SocketAddr) -> impl Future<Output = io::Result<TcpStream>> + Send {
        TcpStream::connect(addr)
    }
}

/// What one page has used.
struct PageUse {
    budget: Arc<Budget>,
    opened: u32,
    /// Connections open now.
    open_now: Arc<AtomicU32>,
    expires: u64,
}

/// One open connection of a page; counted down when dropped.
struct OpenConn(Arc<AtomicU32>);

impl Drop for OpenConn {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

/// The proxy.
pub struct Proxy<L: Lookup + Clone, C: Connect> {
    guard: Guard<L>,
    keys: Keys,
    connector: C,
    limits: ProxyLimits,
    admission: Arc<Admission>,
    pages: Mutex<HashMap<String, PageUse>>,
    reports: Arc<Reports>,
    /// Names known to resolve, looked up when a page's name could not be: if any resolves, the
    /// failure is the page's (its name's servers); only if all fail is the gateway's resolver
    /// in trouble. Empty: every failed lookup is the gateway's.
    probe_names: Vec<String>,
    /// The last probe: when, and whether the resolver answered.
    probe: Mutex<Option<(std::time::Instant, bool)>>,
}

/// How long one resolver probe's answer is reused.
const PROBE_TTL: Duration = Duration::from_secs(10);

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// The answer to a refused request: a status line and nothing else.
fn status(code: u16, reason: &str, extra: &str) -> Vec<u8> {
    format!("HTTP/1.1 {code} {reason}\r\n{extra}Content-Length: 0\r\nConnection: close\r\n\r\n")
        .into_bytes()
}

impl<L: Lookup + Clone, C: Connect> Proxy<L, C> {
    pub fn new(guard: Guard<L>, keys: Keys, connector: C, limits: ProxyLimits) -> Proxy<L, C> {
        Proxy {
            guard,
            keys,
            connector,
            admission: Admission::new(Slots {
                pre_auth: limits.max_pre_auth,
                pre_auth_per_peer: limits.max_pre_auth_per_peer,
                sessions: limits.max_clients,
            }),
            limits,
            pages: Mutex::new(HashMap::new()),
            reports: Arc::new(Reports::new()),
            probe_names: Vec::new(),
            probe: Mutex::new(None),
        }
    }

    /// Checks the gateway's own resolver with `names` when a page's name could not be looked up.
    pub fn with_probe_names(mut self, names: Vec<String>) -> Proxy<L, C> {
        self.probe_names = names.into_iter().filter(|n| !n.is_empty()).collect();
        self
    }

    /// Whether the gateway's resolver works now (its last answer reused for [`PROBE_TTL`]).
    async fn resolver_works(&self) -> bool {
        if self.probe_names.is_empty() {
            return false;
        }
        if let Some((at, ok)) = *self.probe.lock().unwrap_or_else(|p| p.into_inner())
            && at.elapsed() < PROBE_TTL
        {
            return ok;
        }
        let mut ok = false;
        for name in &self.probe_names {
            if self.guard.resolver_answers(name).await {
                ok = true;
                break;
            }
        }
        if !ok {
            tracing::warn!(names = ?self.probe_names, "render proxy: the gateway's resolver did not answer");
        }
        *self.probe.lock().unwrap_or_else(|p| p.into_inner()) =
            Some((std::time::Instant::now(), ok));
        ok
    }

    /// What the proxy saw of each page, for the relay to hand to the worker.
    pub fn reports(&self) -> Arc<Reports> {
        Arc::clone(&self.reports)
    }

    /// Accepts connections until `shutdown`.
    pub async fn serve(self: Arc<Self>, listener: TcpListener, shutdown: CancellationToken) {
        loop {
            let accepted = tokio::select! {
                a = listener.accept() => a,
                () = shutdown.cancelled() => return,
            };
            let Ok((stream, peer)) = accepted else {
                // Out of file descriptors and the like: let it pass.
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            };
            let Some(pre) = self.admission.enter(peer.ip()) else {
                tracing::warn!(%peer, "render proxy: too many unauthenticated clients, closing");
                continue;
            };
            let me = Arc::clone(&self);
            tokio::spawn(async move {
                me.handle(stream, pre).await;
            });
        }
    }

    /// Serves one client connection to the end, starting in its pre-auth slot.
    pub async fn handle(&self, mut client: TcpStream, pre: PreAuth) {
        let head = match read_head(&mut client, self.limits.max_head, self.limits.head_timeout)
            .await
        {
            Ok(h) => h,
            Err(e) => {
                let answer = match e {
                    HeadError::Timeout => Some(status(408, "Request Timeout", "")),
                    HeadError::TooLarge => Some(status(431, "Request Header Fields Too Large", "")),
                    HeadError::Malformed => Some(status(400, "Bad Request", "")),
                    HeadError::Closed | HeadError::Io(_) => None,
                };
                if let Some(a) = answer {
                    let _ = client.write_all(&a).await;
                }
                return;
            }
        };

        // The target, before anything else is believed.
        enum Kind {
            Tunnel(String),
            Plain(Url),
        }
        let kind = if head.method.eq_ignore_ascii_case("CONNECT") {
            Kind::Tunnel(head.target.clone())
        } else {
            match Url::parse(&head.target) {
                Ok(u)
                    if u.scheme() == "http"
                        && u.username().is_empty()
                        && u.password().is_none()
                        && head.target.len() <= codoseo_core::url::MAX_URL_LEN
                        && is_token(&head.method) =>
                {
                    Kind::Plain(u)
                }
                _ => {
                    let _ = client.write_all(&status(400, "Bad Request", "")).await;
                    return;
                }
            }
        };

        // The page's credential.
        let claims = match head
            .header("proxy-authorization")
            .and_then(basic_credentials)
            .map(|(u, p)| self.keys.verify(&u, &p, now_secs()))
        {
            Some(Ok(c)) => c,
            other => {
                if let Some(Err(e)) = other {
                    tracing::info!(error = %e, "render proxy: credential refused");
                }
                let _ = client
                    .write_all(&status(
                        407,
                        "Proxy Authentication Required",
                        "Proxy-Authenticate: Basic realm=\"codoseo-render\"\r\n",
                    ))
                    .await;
                return;
            }
        };

        let page_key = crate::report::key(&claims.page, claims.expires);
        let seen = |s: Seen| self.reports.record(&page_key, claims.expires, s);
        let Some(_session) = self.admission.authenticate(pre) else {
            tracing::warn!(page = %claims.page, "render proxy: every session slot is taken");
            seen(Seen::Busy);
            let _ = client
                .write_all(&status(503, "Service Unavailable", ""))
                .await;
            return;
        };

        let Some((budget, _open)) = self.open(&claims) else {
            tracing::info!(page = %claims.page, "render proxy: page over its connection caps");
            seen(Seen::Refused);
            let _ = client
                .write_all(&status(429, "Too Many Requests", ""))
                .await;
            return;
        };

        let admitted = match &kind {
            Kind::Tunnel(authority) => {
                self.guard
                    .admit_for(&page_key, authority, claims.port.as_ref())
                    .await
            }
            Kind::Plain(url) => match (url.host(), url.port_or_known_default()) {
                (Some(host), Some(port)) => {
                    self.guard
                        .admit_host_for(&page_key, host.to_owned(), port, claims.port.as_ref())
                        .await
                }
                _ => Err(Refusal::BadTarget),
            },
        };
        let addr = match admitted {
            Ok(a) => a,
            Err(refusal) => {
                tracing::info!(page = %claims.page, %refusal, "render proxy: refused");
                // A page's name that could not be looked up is the page's doing (a hostile page
                // can point at servers that answer SERVFAIL or never answer) unless the
                // gateway's own resolver fails a known-good name too.
                seen(match refusal {
                    // Every lookup slot taken: the gateway's trouble.
                    Refusal::LookupBusy => Seen::Busy,
                    Refusal::LookupFailed if !self.resolver_works().await => Seen::LookupFailed,
                    _ => Seen::Refused,
                });
                let _ = client.write_all(&status(403, "Forbidden", "")).await;
                return;
            }
        };

        let upstream =
            tokio::time::timeout(self.limits.connect_timeout, self.connector.connect(addr)).await;
        let mut upstream = match upstream {
            Ok(Ok(s)) => s,
            other => {
                seen(if other.is_err() {
                    Seen::TimedOut
                } else {
                    Seen::Unreachable
                });
                let _ = client.write_all(&status(502, "Bad Gateway", "")).await;
                return;
            }
        };

        let left = claims.expires.saturating_sub(now_secs());
        let deadline = tokio::time::Instant::now() + Duration::from_secs(left);
        match kind {
            Kind::Tunnel(_) => {
                if client
                    .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                    .await
                    .is_err()
                {
                    return;
                }
                if !budget.take(head.rest.len() as u64)
                    || upstream.write_all(&head.rest).await.is_err()
                {
                    return;
                }
                let limits = PipeLimits {
                    idle: self.limits.idle,
                    deadline: Some(deadline),
                    budget: Some(budget),
                };
                let end = pipe(client, upstream, limits).await;
                tracing::debug!(page = %claims.page, ?end, "render proxy: tunnel ended");
            }
            Kind::Plain(url) => {
                let end = tokio::time::timeout_at(
                    deadline,
                    self.plain(&mut client, &mut upstream, &head, &url, &budget),
                )
                .await;
                if let Ok(Err(code)) = end {
                    let _ = client.write_all(&status(code, reason(code), "")).await;
                }
            }
        }
    }

    /// One plain http request: its head in origin form and exactly the body it declared go
    /// upstream; one response comes back, its head rewritten to end the connection and with
    /// nothing in it about proxies, then its body. A second request on the same connection
    /// never reaches upstream: any byte the client sends after its body ends the connection, so
    /// a hostile origin answering keep-alive gets nothing more. An error code is answered to
    /// the client (only before any of the response went out).
    async fn plain(
        &self,
        client: &mut TcpStream,
        upstream: &mut TcpStream,
        head: &RequestHead,
        url: &Url,
        budget: &Budget,
    ) -> Result<(), u16> {
        let body = request_body_len(&head.headers)?;
        if head.rest.len() as u64 > body {
            // Bytes past the declared body: a pipelined request. Never forwarded.
            return Err(400);
        }
        let mut out = origin_request(&head.method, url, &head.headers);
        out.extend_from_slice(&head.rest);
        if !budget.take(out.len() as u64) {
            return Err(429);
        }
        upstream.write_all(&out).await.map_err(|_| 502u16)?;
        let mut left = body - head.rest.len() as u64;
        let mut buf = vec![0u8; crate::pipe::BUFFER];
        while left > 0 {
            let want = buf.len().min(usize::try_from(left).unwrap_or(usize::MAX));
            let n = tokio::time::timeout(self.limits.idle, client.read(&mut buf[..want]))
                .await
                .map_err(|_| 408u16)?
                .map_err(|_| 400u16)?;
            if n == 0 {
                return Err(400);
            }
            if !budget.take(n as u64) {
                return Err(429);
            }
            upstream.write_all(&buf[..n]).await.map_err(|_| 502u16)?;
            left -= n as u64;
        }

        let answer = read_response_head(upstream, MAX_RESPONSE_HEAD, self.limits.idle)
            .await
            .map_err(|_| 502u16)?;
        // A proxy challenge from an origin must never reach the browser (it would answer with
        // the page's credential), nor an informational or protocol-switching answer.
        if answer.code == 407 || answer.code < 200 {
            tracing::info!(
                code = answer.code,
                "render proxy: refused an upstream answer"
            );
            return Err(502);
        }
        let mut out = format!(
            "HTTP/1.1 {} {}\r\n",
            answer.code,
            clean_reason(&answer.reason)
        )
        .into_bytes();
        for (name, value) in &answer.headers {
            if RESPONSE_HOP_HEADERS
                .iter()
                .any(|h| name.eq_ignore_ascii_case(h))
            {
                continue;
            }
            out.extend_from_slice(name.as_bytes());
            out.extend_from_slice(b": ");
            out.extend_from_slice(value);
            out.extend_from_slice(b"\r\n");
        }
        out.extend_from_slice(b"Connection: close\r\nProxy-Connection: close\r\n\r\n");
        // How much body follows: none for HEAD, 204 and 304; the declared length; or (chunked,
        // or no length) until the origin closes.
        let length: Option<u64> =
            if head.method == "HEAD" || answer.code == 204 || answer.code == 304 {
                Some(0)
            } else if answer.header("transfer-encoding").is_some() {
                None
            } else {
                match answer.header("content-length").map(parse_length) {
                    Some(Some(n)) => Some(n),
                    Some(None) => return Err(502),
                    None => None,
                }
            };
        let mut rest = answer.rest;
        if let Some(n) = length {
            rest.truncate(usize::try_from(n).unwrap_or(usize::MAX));
        }
        out.extend_from_slice(&rest);
        if !budget.take(out.len() as u64) {
            return Err(429);
        }
        if client.write_all(&out).await.is_err() {
            return Ok(());
        }
        let mut left = length.map(|n| n - rest.len() as u64);
        let mut probe = [0u8; 1];
        loop {
            if left == Some(0) {
                return Ok(());
            }
            let want = match left {
                Some(l) => buf.len().min(usize::try_from(l).unwrap_or(usize::MAX)),
                None => buf.len(),
            };
            let n = tokio::select! {
                r = upstream.read(&mut buf[..want]) => match r {
                    Ok(0) | Err(_) => return Ok(()),
                    Ok(n) => n,
                },
                // Anything from the client now (a second request, or closing) ends it.
                _ = client.read(&mut probe) => return Ok(()),
                () = tokio::time::sleep(self.limits.idle) => return Ok(()),
            };
            if !budget.take(n as u64) || client.write_all(&buf[..n]).await.is_err() {
                return Ok(());
            }
            if let Some(l) = left.as_mut() {
                *l -= n as u64;
            }
        }
    }

    /// Counts a new connection for the page; `None` when it is over its cap, or when too many
    /// pages are tracked to take a new one.
    fn open(&self, claims: &Claims) -> Option<(Arc<Budget>, OpenConn)> {
        let mut pages = self.pages.lock().unwrap_or_else(|p| p.into_inner());
        let now = now_secs();
        // Keyed by the page and its credential's expiry: a page ID signed again later (a retry)
        // starts its own counts rather than inheriting a spent budget, and an old credential
        // can't add to a new one's.
        let key = format!("{}.{}", claims.page, claims.expires);
        if !pages.contains_key(&key) && pages.len() >= self.limits.max_pages {
            pages.retain(|_, u| u.expires > now);
            if pages.len() >= self.limits.max_pages {
                return None;
            }
        }
        let entry = pages.entry(key).or_insert_with(|| PageUse {
            budget: Budget::new(claims.max_bytes),
            opened: 0,
            open_now: Arc::new(AtomicU32::new(0)),
            expires: claims.expires,
        });
        if entry.opened >= claims.max_conns
            || entry.open_now.load(Ordering::Relaxed) >= self.limits.max_open_per_page
        {
            return None;
        }
        entry.opened += 1;
        entry.open_now.fetch_add(1, Ordering::Relaxed);
        Some((
            Arc::clone(&entry.budget),
            OpenConn(Arc::clone(&entry.open_now)),
        ))
    }
}

/// The length of a request body: `Content-Length` once, plain digits; none means 0. A
/// `Transfer-Encoding` body is refused (501): the browser sends lengths.
fn request_body_len(headers: &[(String, Vec<u8>)]) -> Result<u64, u16> {
    if headers
        .iter()
        .any(|(n, _)| n.eq_ignore_ascii_case("transfer-encoding"))
    {
        return Err(501);
    }
    let mut lengths = headers
        .iter()
        .filter(|(n, _)| n.eq_ignore_ascii_case("content-length"));
    let length = match (lengths.next(), lengths.next()) {
        (None, _) => return Ok(0),
        (Some((_, v)), None) => parse_length(v).ok_or(400u16)?,
        (Some(_), Some(_)) => return Err(400),
    };
    Ok(length)
}

/// A `Content-Length` value: 1 to 18 plain digits.
fn parse_length(v: &[u8]) -> Option<u64> {
    let v = std::str::from_utf8(v).ok()?.trim();
    if v.is_empty() || v.len() > 18 || !v.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    v.parse().ok()
}

/// A reason phrase as passed on: printable ASCII, at most 64 characters.
fn clean_reason(r: &str) -> String {
    r.chars()
        .filter(|c| c.is_ascii_graphic() || *c == ' ')
        .take(64)
        .collect()
}

fn reason(code: u16) -> &'static str {
    match code {
        400 => "Bad Request",
        408 => "Request Timeout",
        429 => "Too Many Requests",
        501 => "Not Implemented",
        _ => "Bad Gateway",
    }
}

/// Response headers never passed to the browser: the connection's and anything about proxies.
const RESPONSE_HOP_HEADERS: [&str; 6] = [
    "connection",
    "proxy-connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "upgrade",
];

/// An HTTP method token: letters only, at most 16.
fn is_token(method: &str) -> bool {
    !method.is_empty() && method.len() <= 16 && method.bytes().all(|b| b.is_ascii_uppercase())
}

/// Headers never passed upstream: the proxy's own and the connection's.
const HOP_HEADERS: [&str; 6] = [
    "proxy-authorization",
    "proxy-connection",
    "connection",
    "keep-alive",
    "host",
    "upgrade",
];

/// The request in origin form for the upstream server: the path and query, `Host` from the URL,
/// the client's other headers, and `Connection: close`.
fn origin_request(method: &str, url: &Url, headers: &[(String, Vec<u8>)]) -> Vec<u8> {
    let mut target = url.path().to_owned();
    if let Some(q) = url.query() {
        target.push('?');
        target.push_str(q);
    }
    let host = match url.port() {
        Some(p) => format!("{}:{p}", url.host_str().unwrap_or("")),
        None => url.host_str().unwrap_or("").to_owned(),
    };
    let mut out = format!("{method} {target} HTTP/1.1\r\nHost: {host}\r\n").into_bytes();
    for (name, value) in headers {
        if HOP_HEADERS.iter().any(|h| name.eq_ignore_ascii_case(h)) {
            continue;
        }
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(b": ");
        out.extend_from_slice(value);
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(b"Connection: close\r\n\r\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_origin_request_drops_the_proxy_headers() {
        let url = Url::parse("http://a.com:8080/p?q=1").unwrap();
        let headers = vec![
            ("Host".to_owned(), b"evil.com".to_vec()),
            ("Proxy-Authorization".to_owned(), b"Basic xyz".to_vec()),
            ("Proxy-Connection".to_owned(), b"keep-alive".to_vec()),
            ("Accept".to_owned(), b"*/*".to_vec()),
        ];
        let out = String::from_utf8(origin_request("GET", &url, &headers)).unwrap();
        assert_eq!(
            out,
            "GET /p?q=1 HTTP/1.1\r\nHost: a.com:8080\r\nAccept: */*\r\nConnection: close\r\n\r\n"
        );
    }

    #[test]
    fn methods_are_plain_tokens() {
        assert!(is_token("GET"));
        assert!(is_token("POST"));
        assert!(!is_token("get"));
        assert!(!is_token("G T"));
        assert!(!is_token(""));
    }
}
