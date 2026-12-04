//! The render gateway's CDP relay: how the worker reaches the browser, which sits on a network
//! the worker is not on.
//!
//! One connection, one request: a pre-auth slot ([`crate::admission`]: few, a few per peer, a
//! 2 s head deadline), then a session slot ([`RelayLimits::max_clients`]) once the token holds,
//! so clients that never authenticate can't lock the worker out. Then
//!
//! - only `GET /json/version` and `GET /devtools/browser/<id>` (`<id>` letters, digits and `-`,
//!   at most 64), passed on to the browser, and `GET /render/pages/<key>`, answered by the relay
//!   itself with what the proxy saw of that page ([`crate::report`]), and `POST /render/recycle`,
//!   which asks the browser's watchdog for a fresh browser on its control port and answers once
//!   that browser answers (the worker asks before every page). The relay checks the browser it
//!   then reaches is another one: the id in `/json/version` must have changed. Anything else is
//!   404;
//! - only with `Authorization: Bearer <relay token>` ([`Keys::verify_relay`], constant time):
//!   otherwise 401;
//!
//! and at most [`RelayLimits::max_cdp_sessions`] DevTools sessions at once (with one, the
//! default, a new authenticated session replaces the old one; with more, 409 past them);
//! then the head goes on to the browser without the `Authorization` header and with
//! `Host: localhost` (the DevTools server refuses other host names), and bytes flow both ways
//! until either side closes or the connection idles for [`RelayLimits::idle`].

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};
use tokio_util::sync::CancellationToken;

use crate::admission::{Admission, PreAuth, Slots};
use crate::head::{HeadError, RequestHead, read_head};
use crate::pipe::{PipeLimits, pipe};
use crate::report::{Reports, valid_key};
use crate::token::Keys;

/// The relay's limits.
#[derive(Debug, Clone)]
pub struct RelayLimits {
    /// Authenticated sessions.
    pub max_clients: usize,
    /// DevTools websocket sessions at once (`/devtools/browser/...`): one by default, since
    /// renders sharing a browser share its process too (a page that floods it, by changing its
    /// title as fast as it can, slows every render in that browser). Run more browsers for more
    /// renders at once.
    pub max_cdp_sessions: usize,
    /// Connections still showing the token, overall and per peer address.
    pub max_pre_auth: usize,
    pub max_pre_auth_per_peer: u32,
    pub max_head: usize,
    pub head_timeout: Duration,
    pub connect_timeout: Duration,
    /// A CDP session with no message either way for this long ends (the CDP client pings every
    /// 15 seconds, so a live session never idles).
    pub idle: Duration,
}

impl Default for RelayLimits {
    fn default() -> RelayLimits {
        RelayLimits {
            max_clients: 16,
            max_cdp_sessions: 1,
            max_pre_auth: 32,
            max_pre_auth_per_peer: 4,
            max_head: 8 * 1024,
            head_timeout: Duration::from_secs(2),
            connect_timeout: Duration::from_secs(5),
            idle: Duration::from_secs(60),
        }
    }
}

/// The relay.
pub struct Relay {
    keys: Keys,
    /// The browser's DevTools address, as `host:port`.
    browser: String,
    limits: RelayLimits,
    admission: Arc<Admission>,
    cdp_sessions: Arc<tokio::sync::Semaphore>,
    /// The newest DevTools session, to cut when another replaces it.
    current: std::sync::Mutex<Option<CancellationToken>>,
    /// The proxy's per-page counts (none: every page reads as unseen).
    reports: Option<Arc<Reports>>,
    /// The browser watchdog's control port, `host:port` (none: recycling is refused).
    control: Option<String>,
}

/// How long a recycle may take: the watchdog gives a fresh browser 60 s to answer.
pub const RECYCLE_TIMEOUT: Duration = Duration::from_secs(65);

/// Whether the request asks for a fresh browser.
fn is_recycle(head: &RequestHead) -> bool {
    head.method == "POST" && head.target == "/render/recycle"
}

/// The page key of a `GET /render/pages/<key>` request.
fn report_key(head: &RequestHead) -> Option<&str> {
    if head.method != "GET" {
        return None;
    }
    head.target
        .strip_prefix("/render/pages/")
        .filter(|k| valid_key(k))
}

/// TCP keepalive, so a peer that vanished without closing (a dead container) is noticed in
/// about half a minute rather than never.
fn keepalive(s: &TcpStream) {
    let ka = socket2::TcpKeepalive::new().with_time(Duration::from_secs(15));
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let ka = ka.with_interval(Duration::from_secs(5)).with_retries(3);
    let _ = socket2::SockRef::from(s).set_tcp_keepalive(&ka);
}

fn answer(code: u16, reason: &str) -> Vec<u8> {
    format!("HTTP/1.1 {code} {reason}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
        .into_bytes()
}

/// Whether the relay passes this request on (the path check alone).
pub fn allowed_path(head: &RequestHead) -> bool {
    if is_recycle(head) {
        return true;
    }
    if head.method != "GET" {
        return false;
    }
    if head.target == "/json/version" || report_key(head).is_some() {
        return true;
    }
    head.target
        .strip_prefix("/devtools/browser/")
        .is_some_and(|id| {
            !id.is_empty()
                && id.len() <= 64
                && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

/// Whether the request carries the relay token.
pub fn authorized(keys: &Keys, head: &RequestHead) -> bool {
    let Some(value) = head.header("authorization") else {
        return false;
    };
    let Ok(value) = std::str::from_utf8(value) else {
        return false;
    };
    let Some((scheme, token)) = value.trim().split_once(' ') else {
        return false;
    };
    scheme.eq_ignore_ascii_case("bearer") && keys.verify_relay(token.trim())
}

impl Relay {
    pub fn new(keys: Keys, browser: String, limits: RelayLimits) -> Relay {
        Relay {
            keys,
            browser,
            cdp_sessions: Arc::new(tokio::sync::Semaphore::new(limits.max_cdp_sessions)),
            current: std::sync::Mutex::new(None),
            reports: None,
            control: None,
            admission: Admission::new(Slots {
                pre_auth: limits.max_pre_auth,
                pre_auth_per_peer: limits.max_pre_auth_per_peer,
                sessions: limits.max_clients,
            }),
            limits,
        }
    }

    /// Answers `GET /render/pages/<key>` from the proxy's counts.
    pub fn with_reports(mut self, reports: Arc<Reports>) -> Relay {
        self.reports = Some(reports);
        self
    }

    /// Answers `POST /render/recycle` through the watchdog's control port at `addr`.
    pub fn with_control(mut self, addr: String) -> Relay {
        self.control = Some(addr);
        self
    }

    /// The id of the browser answering now (from its `/json/version`), if it answers.
    async fn browser_id(&self) -> Option<String> {
        let base = url::Url::parse(&format!("ws://{}", self.browser)).ok()?;
        crate::cdp::browser_path(&base, "", self.limits.connect_timeout)
            .await
            .ok()
    }

    /// Asks the watchdog for a fresh browser and waits for its answer: `true` once the watchdog
    /// says a fresh browser answers and the browser the relay reaches is indeed another one (its
    /// id changed), so the watchdog's word alone is not enough.
    async fn recycle(&self) -> bool {
        let before = self.browser_id().await;
        if !self.ask_watchdog().await {
            return false;
        }
        match self.browser_id().await {
            Some(after) => before.as_deref() != Some(after.as_str()),
            None => false,
        }
    }

    /// The watchdog's answer to one recycle request: `true` for "ok".
    async fn ask_watchdog(&self) -> bool {
        use tokio::io::AsyncReadExt;
        let Some(addr) = &self.control else {
            return false;
        };
        let run = async {
            let mut s = tokio::time::timeout(
                self.limits.connect_timeout,
                TcpStream::connect(addr.as_str()),
            )
            .await
            .ok()?
            .ok()?;
            s.write_all(b"recycle\n").await.ok()?;
            let mut buf = Vec::new();
            let mut byte = [0u8; 1];
            while buf.len() < 16 && !buf.ends_with(b"\n") {
                if s.read(&mut byte).await.ok()? == 0 {
                    break;
                }
                buf.push(byte[0]);
            }
            Some(buf.starts_with(b"ok"))
        };
        tokio::time::timeout(RECYCLE_TIMEOUT, run)
            .await
            .ok()
            .flatten()
            .unwrap_or(false)
    }

    /// Accepts connections until `shutdown`.
    pub async fn serve(self: Arc<Self>, listener: TcpListener, shutdown: CancellationToken) {
        loop {
            let accepted = tokio::select! {
                a = listener.accept() => a,
                () = shutdown.cancelled() => return,
            };
            let Ok((stream, peer)) = accepted else {
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            };
            let Some(pre) = self.admission.enter(peer.ip()) else {
                tracing::warn!(%peer, "render relay: too many unauthenticated clients, closing");
                continue;
            };
            let me = Arc::clone(&self);
            tokio::spawn(async move {
                me.handle(stream, peer, pre).await;
            });
        }
    }

    async fn handle(&self, mut client: TcpStream, peer: SocketAddr, pre: PreAuth) {
        let head =
            match read_head(&mut client, self.limits.max_head, self.limits.head_timeout).await {
                Ok(h) => h,
                Err(HeadError::Closed | HeadError::Io(_)) => return,
                Err(_) => {
                    let _ = client.write_all(&answer(400, "Bad Request")).await;
                    return;
                }
            };
        if !authorized(&self.keys, &head) {
            tracing::warn!(%peer, "render relay: missing or wrong token");
            let _ = client.write_all(&answer(401, "Unauthorized")).await;
            return;
        }
        let Some(_session) = self.admission.authenticate(pre) else {
            tracing::warn!(%peer, "render relay: every session slot is taken");
            let _ = client.write_all(&answer(503, "Service Unavailable")).await;
            return;
        };
        if !allowed_path(&head) {
            let _ = client.write_all(&answer(404, "Not Found")).await;
            return;
        }
        if is_recycle(&head) {
            let started = std::time::Instant::now();
            let fresh = self.recycle().await;
            // The old browser's session went with it.
            if let Some(old) = self
                .current
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .take()
            {
                old.cancel();
            }
            tracing::info!(%peer, fresh, ms = started.elapsed().as_millis() as u64, "render relay: browser recycle");
            let out: &[u8] = if fresh {
                b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"ok\":true}"
            } else {
                b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            };
            let _ = client.write_all(out).await;
            return;
        }
        if let Some(key) = report_key(&head) {
            let Some(reports) = &self.reports else {
                let _ = client.write_all(&answer(404, "Not Found")).await;
                return;
            };
            let body = serde_json::to_string(&reports.get(key)).unwrap_or_default();
            let out = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = client.write_all(out.as_bytes()).await;
            return;
        }
        // A DevTools session holds one of the few CDP slots for as long as it lasts.
        let devtools = head.target.starts_with("/devtools/browser/");
        let _cdp = if devtools {
            match Arc::clone(&self.cdp_sessions).try_acquire_owned() {
                Ok(p) => Some(p),
                // With one session per browser, the newest authenticated one wins: the old one
                // is cut (a worker that died without closing its socket can't lock its
                // replacement out until the idle limit).
                Err(_) if self.limits.max_cdp_sessions == 1 => {
                    if let Some(old) = self
                        .current
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .take()
                    {
                        old.cancel();
                    }
                    let freed = tokio::time::timeout(
                        Duration::from_secs(2),
                        Arc::clone(&self.cdp_sessions).acquire_owned(),
                    )
                    .await;
                    match freed {
                        Ok(Ok(p)) => {
                            tracing::warn!(%peer, "render relay: a new session replaced the old one");
                            Some(p)
                        }
                        _ => {
                            let _ = client.write_all(&answer(409, "Conflict")).await;
                            return;
                        }
                    }
                }
                Err(_) => {
                    tracing::warn!(%peer, "render relay: the browser already has its sessions");
                    let _ = client.write_all(&answer(409, "Conflict")).await;
                    return;
                }
            }
        } else {
            None
        };
        let cut = CancellationToken::new();
        if devtools {
            *self.current.lock().unwrap_or_else(|p| p.into_inner()) = Some(cut.clone());
        }
        let upstream = tokio::time::timeout(
            self.limits.connect_timeout,
            TcpStream::connect(self.browser.as_str()),
        )
        .await;
        let Ok(Ok(mut upstream)) = upstream else {
            let _ = client.write_all(&answer(502, "Bad Gateway")).await;
            return;
        };
        let mut out = format!("GET {} HTTP/1.1\r\nHost: localhost\r\n", head.target).into_bytes();
        for (name, value) in &head.headers {
            if name.eq_ignore_ascii_case("authorization") || name.eq_ignore_ascii_case("host") {
                continue;
            }
            out.extend_from_slice(name.as_bytes());
            out.extend_from_slice(b": ");
            out.extend_from_slice(value);
            out.extend_from_slice(b"\r\n");
        }
        out.extend_from_slice(b"\r\n");
        out.extend_from_slice(&head.rest);
        if upstream.write_all(&out).await.is_err() {
            return;
        }
        let limits = PipeLimits {
            idle: self.limits.idle,
            deadline: None,
            budget: None,
        };
        keepalive(&client);
        keepalive(&upstream);
        tokio::select! {
            _ = pipe(client, upstream, limits) => {}
            () = cut.cancelled() => {}
        }
    }
}
