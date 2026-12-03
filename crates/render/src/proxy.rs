//! The render gateway's forward proxy: the only way out for the browser.
//!
//! One connection, one request:
//!
//! 1. A client slot ([`ProxyLimits::max_clients`]); none free: the connection is closed.
//! 2. The request head, at most [`ProxyLimits::max_head`] bytes within
//!    [`ProxyLimits::head_timeout`] (a slow or oversized head is cut off: 408 or 431).
//! 3. `CONNECT host:port`, or an absolute `http://` URL (any other form: 400; `https://` in a
//!    request line: 400, since the browser tunnels those).
//! 4. A valid page credential in `Proxy-Authorization` ([`crate::token`]); none, forged or
//!    expired: 407.
//! 5. The page's connection cap and byte budget ([`crate::token::Claims`]); spent: 429.
//! 6. [`Guard::admit`] (every address decision, see [`crate::guard`]); refused: 403.
//! 7. A connection to exactly the address the guard returned, within
//!    [`ProxyLimits::connect_timeout`]; failed: 502.
//! 8. CONNECT: `200`, then a tunnel. Plain http: the request goes on in origin form with
//!    `Connection: close` and without the `Proxy-*` headers, and the answer comes back as sent.
//!    Either way the bytes count against the page's budget, an idle connection ends after
//!    [`ProxyLimits::idle`], and every connection of the page ends when its credential expires.

use std::collections::HashMap;
use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use codoseo_crawler::guard::Lookup;
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::guard::{Guard, Refusal};
use crate::head::{HeadError, read_head};
use crate::pipe::{Budget, PipeLimits, pipe};
use crate::token::{Claims, Keys, basic_credentials};

/// The proxy's own limits.
#[derive(Debug, Clone)]
pub struct ProxyLimits {
    /// Client connections served at once; more are closed straight away.
    pub max_clients: usize,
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
}

impl Default for ProxyLimits {
    fn default() -> ProxyLimits {
        ProxyLimits {
            max_clients: 256,
            max_head: 16 * 1024,
            head_timeout: Duration::from_secs(10),
            connect_timeout: Duration::from_secs(10),
            idle: Duration::from_secs(30),
            max_pages: 1024,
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
    expires: u64,
}

/// The proxy.
pub struct Proxy<L: Lookup + Clone, C: Connect> {
    guard: Guard<L>,
    keys: Keys,
    connector: C,
    limits: ProxyLimits,
    clients: Arc<Semaphore>,
    pages: Mutex<HashMap<String, PageUse>>,
}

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
            clients: Arc::new(Semaphore::new(limits.max_clients)),
            limits,
            pages: Mutex::new(HashMap::new()),
        }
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
            let Ok(permit) = Arc::clone(&self.clients).try_acquire_owned() else {
                tracing::warn!(%peer, "render proxy: too many clients, closing");
                continue;
            };
            let me = Arc::clone(&self);
            tokio::spawn(async move {
                me.handle(stream).await;
                drop(permit);
            });
        }
    }

    /// Serves one client connection to the end.
    pub async fn handle(&self, mut client: TcpStream) {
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

        let Some(budget) = self.open(&claims) else {
            tracing::info!(page = %claims.page, "render proxy: page over its connection cap");
            let _ = client
                .write_all(&status(429, "Too Many Requests", ""))
                .await;
            return;
        };

        let admitted = match &kind {
            Kind::Tunnel(authority) => self.guard.admit(authority, claims.port).await,
            Kind::Plain(url) => match (url.host(), url.port_or_known_default()) {
                (Some(host), Some(port)) => {
                    self.guard
                        .admit_host(host.to_owned(), port, claims.port)
                        .await
                }
                _ => Err(Refusal::BadTarget),
            },
        };
        let addr = match admitted {
            Ok(a) => a,
            Err(refusal) => {
                tracing::info!(page = %claims.page, %refusal, "render proxy: refused");
                let _ = client.write_all(&status(403, "Forbidden", "")).await;
                return;
            }
        };

        let upstream =
            tokio::time::timeout(self.limits.connect_timeout, self.connector.connect(addr)).await;
        let mut upstream = match upstream {
            Ok(Ok(s)) => s,
            _ => {
                let _ = client.write_all(&status(502, "Bad Gateway", "")).await;
                return;
            }
        };

        let first: Vec<u8> = match &kind {
            Kind::Tunnel(_) => {
                if client
                    .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                    .await
                    .is_err()
                {
                    return;
                }
                head.rest.clone()
            }
            Kind::Plain(url) => {
                let mut out = origin_request(&head.method, url, &head.headers);
                out.extend_from_slice(&head.rest);
                out
            }
        };
        if !budget.take(first.len() as u64) || upstream.write_all(&first).await.is_err() {
            return;
        }
        let left = claims.expires.saturating_sub(now_secs());
        let limits = PipeLimits {
            idle: self.limits.idle,
            deadline: Some(tokio::time::Instant::now() + Duration::from_secs(left)),
            budget: Some(budget),
        };
        let end = pipe(client, upstream, limits).await;
        tracing::debug!(page = %claims.page, ?end, "render proxy: connection ended");
    }

    /// Counts a new connection for the page; `None` when it is over its cap, or when too many
    /// pages are tracked to take a new one.
    fn open(&self, claims: &Claims) -> Option<Arc<Budget>> {
        let mut pages = self.pages.lock().unwrap_or_else(|p| p.into_inner());
        let now = now_secs();
        if !pages.contains_key(&claims.page) && pages.len() >= self.limits.max_pages {
            pages.retain(|_, u| u.expires > now);
            if pages.len() >= self.limits.max_pages {
                return None;
            }
        }
        let entry = pages.entry(claims.page.clone()).or_insert_with(|| PageUse {
            budget: Budget::new(claims.max_bytes),
            opened: 0,
            expires: claims.expires,
        });
        if entry.opened >= claims.max_conns {
            return None;
        }
        entry.opened += 1;
        Some(Arc::clone(&entry.budget))
    }
}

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
