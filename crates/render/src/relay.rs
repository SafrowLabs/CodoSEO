//! The render gateway's CDP relay: how the worker reaches the browser, which sits on a network
//! the worker is not on.
//!
//! One connection, one request: a client slot ([`RelayLimits::max_clients`]), a bounded head
//! read in time, then
//!
//! - only `GET /json/version` and `GET /devtools/browser/<id>` (`<id>` letters, digits and `-`,
//!   at most 64): anything else is 404;
//! - only with `Authorization: Bearer <relay token>` ([`Keys::verify_relay`], constant time):
//!   otherwise 401;
//!
//! then the head goes on to the browser without the `Authorization` header and with
//! `Host: localhost` (the DevTools server refuses other host names), and bytes flow both ways
//! until either side closes or the connection idles for [`RelayLimits::idle`].

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

use crate::head::{HeadError, RequestHead, read_head};
use crate::pipe::{PipeLimits, pipe};
use crate::token::Keys;

/// The relay's limits.
#[derive(Debug, Clone)]
pub struct RelayLimits {
    pub max_clients: usize,
    pub max_head: usize,
    pub head_timeout: Duration,
    pub connect_timeout: Duration,
    /// A CDP session with no message either way for this long ends.
    pub idle: Duration,
}

impl Default for RelayLimits {
    fn default() -> RelayLimits {
        RelayLimits {
            max_clients: 16,
            max_head: 8 * 1024,
            head_timeout: Duration::from_secs(10),
            connect_timeout: Duration::from_secs(5),
            idle: Duration::from_secs(600),
        }
    }
}

/// The relay.
pub struct Relay {
    keys: Keys,
    /// The browser's DevTools address, as `host:port`.
    browser: String,
    limits: RelayLimits,
    clients: Arc<Semaphore>,
}

fn answer(code: u16, reason: &str) -> Vec<u8> {
    format!("HTTP/1.1 {code} {reason}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
        .into_bytes()
}

/// Whether the relay passes this request on (the path check alone).
pub fn allowed_path(head: &RequestHead) -> bool {
    if head.method != "GET" {
        return false;
    }
    if head.target == "/json/version" {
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
            clients: Arc::new(Semaphore::new(limits.max_clients)),
            limits,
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
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            };
            let Ok(permit) = Arc::clone(&self.clients).try_acquire_owned() else {
                tracing::warn!(%peer, "render relay: too many clients, closing");
                continue;
            };
            let me = Arc::clone(&self);
            tokio::spawn(async move {
                me.handle(stream, peer).await;
                drop(permit);
            });
        }
    }

    async fn handle(&self, mut client: TcpStream, peer: SocketAddr) {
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
        if !allowed_path(&head) {
            let _ = client.write_all(&answer(404, "Not Found")).await;
            return;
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
        pipe(client, upstream, limits).await;
    }
}
