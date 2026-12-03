//! A small Chrome DevTools Protocol client over one websocket (through the gateway's relay).
//!
//! - Messages are capped at [`MAX_MESSAGE`] bytes: a larger one ends the connection.
//! - Every command has a timeout ([`Cdp::call_timeout`]); its reply is matched by ID.
//! - Events go to the channel registered for their session (`None` for the browser's own),
//!   each holding at most [`EVENT_QUEUE`] events; a session that falls further behind is marked
//!   overflowed and gets no more events (its page fails), rather than buffering without end.
//! - When the socket closes, every waiting command fails with [`CdpError::Closed`] and every
//!   event channel ends.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use url::Url;

/// Largest message accepted from the browser.
pub const MAX_MESSAGE: usize = 16 * 1024 * 1024;
/// Events queued per session.
pub const EVENT_QUEUE: usize = 1024;
/// Commands waiting for a reply at once.
pub const MAX_PENDING: usize = 256;
/// Largest `/json/version` answer read.
const MAX_VERSION_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, thiserror::Error)]
pub enum CdpError {
    #[error("the browser connection closed")]
    Closed,
    #[error("the browser did not answer {0} in time")]
    Timeout(String),
    #[error("the browser refused {method}: {message}")]
    Protocol { method: String, message: String },
    #[error("could not reach the browser: {0}")]
    Connect(String),
    #[error("too many commands waiting")]
    Busy,
}

/// One event.
#[derive(Debug, Clone)]
pub struct Event {
    pub method: String,
    pub params: Value,
}

struct Session {
    tx: mpsc::Sender<Event>,
    overflowed: Arc<AtomicBool>,
}

struct Shared {
    pending: Mutex<HashMap<u64, oneshot::Sender<Result<Value, CdpError>>>>,
    sessions: Mutex<HashMap<String, Session>>,
    closed: AtomicBool,
}

/// A connection to the browser.
pub struct Cdp {
    out: mpsc::Sender<Message>,
    shared: Arc<Shared>,
    next_id: AtomicU64,
    pub call_timeout: Duration,
    reader: tokio::task::JoinHandle<()>,
    writer: tokio::task::JoinHandle<()>,
}

impl Drop for Cdp {
    fn drop(&mut self) {
        self.reader.abort();
        self.writer.abort();
    }
}

/// An event channel and its overflow flag.
pub struct Events {
    pub rx: mpsc::Receiver<Event>,
    overflowed: Arc<AtomicBool>,
}

impl Events {
    /// The browser sent more events than the queue holds: some were lost.
    pub fn overflowed(&self) -> bool {
        self.overflowed.load(Ordering::Relaxed)
    }
}

fn session_key(session: Option<&str>) -> String {
    session.unwrap_or("").to_owned()
}

/// The browser's websocket path from its `/json/version`, read through the relay at `base`
/// (`ws://host:port`) with the relay `token`.
pub async fn browser_path(base: &Url, token: &str, timeout: Duration) -> Result<String, CdpError> {
    let host = base.host_str().ok_or(CdpError::Connect("no host".into()))?;
    let port = base.port_or_known_default().unwrap_or(80);
    let run = async {
        let mut s = TcpStream::connect((host, port))
            .await
            .map_err(|e| CdpError::Connect(e.to_string()))?;
        let req = format!(
            "GET /json/version HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n"
        );
        s.write_all(req.as_bytes())
            .await
            .map_err(|e| CdpError::Connect(e.to_string()))?;
        // Read the head, then the body its Content-Length gives (the DevTools server keeps the
        // connection open), never more than MAX_VERSION_BYTES.
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            if let Some(at) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&buf[..at]).to_ascii_lowercase();
                let length = head
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length:"))
                    .and_then(|v| v.trim().parse::<usize>().ok());
                if let Some(length) = length
                    && buf.len() >= at + 4 + length
                {
                    buf.truncate(at + 4 + length);
                    break;
                }
            }
            if buf.len() >= MAX_VERSION_BYTES {
                return Err(CdpError::Connect("/json/version answer too large".into()));
            }
            let n = s
                .read(&mut chunk)
                .await
                .map_err(|e| CdpError::Connect(e.to_string()))?;
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
        }
        Ok::<Vec<u8>, CdpError>(buf)
    };
    let buf = tokio::time::timeout(timeout, run)
        .await
        .map_err(|_| CdpError::Timeout("/json/version".into()))??;
    let text = String::from_utf8_lossy(&buf);
    let (head, body) = text
        .split_once("\r\n\r\n")
        .ok_or(CdpError::Connect("no answer".into()))?;
    if !head.starts_with("HTTP/1.1 200") && !head.starts_with("HTTP/1.0 200") {
        return Err(CdpError::Connect(
            head.lines()
                .next()
                .unwrap_or("")
                .chars()
                .take(100)
                .collect(),
        ));
    }
    let v: Value = serde_json::from_str(body.trim())
        .map_err(|_| CdpError::Connect("unreadable /json/version".into()))?;
    let ws = v["webSocketDebuggerUrl"]
        .as_str()
        .ok_or(CdpError::Connect("no webSocketDebuggerUrl".into()))?;
    let path = Url::parse(ws)
        .map_err(|_| CdpError::Connect("bad webSocketDebuggerUrl".into()))?
        .path()
        .to_owned();
    if !path.starts_with("/devtools/browser/") {
        return Err(CdpError::Connect("unexpected webSocketDebuggerUrl".into()));
    }
    Ok(path)
}

impl Cdp {
    /// Connects to the browser through the relay at `base` (`ws://host:port`).
    pub async fn connect(base: &Url, token: &str, timeout: Duration) -> Result<Cdp, CdpError> {
        let path = browser_path(base, token, timeout).await?;
        let host = base.host_str().ok_or(CdpError::Connect("no host".into()))?;
        let port = base.port_or_known_default().unwrap_or(80);
        let url = format!("ws://{host}:{port}{path}");
        let mut request = url
            .as_str()
            .into_client_request()
            .map_err(|e| CdpError::Connect(e.to_string()))?;
        request.headers_mut().insert(
            "authorization",
            format!("Bearer {token}")
                .parse()
                .map_err(|_| CdpError::Connect("bad token".into()))?,
        );
        let config = WebSocketConfig::default()
            .max_message_size(Some(MAX_MESSAGE))
            .max_frame_size(Some(MAX_MESSAGE));
        let connect = async {
            let stream = TcpStream::connect((host, port))
                .await
                .map_err(|e| CdpError::Connect(e.to_string()))?;
            tokio_tungstenite::client_async_with_config(request, stream, Some(config))
                .await
                .map_err(|e| CdpError::Connect(e.to_string()))
        };
        let (ws, _) = tokio::time::timeout(timeout, connect)
            .await
            .map_err(|_| CdpError::Timeout("connect".into()))??;
        Ok(Cdp::from_stream(ws))
    }

    /// A client over an open websocket.
    pub fn from_stream<S>(ws: tokio_tungstenite::WebSocketStream<S>) -> Cdp
    where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
    {
        let (mut sink, mut stream) = ws.split();
        let shared = Arc::new(Shared {
            pending: Mutex::new(HashMap::new()),
            sessions: Mutex::new(HashMap::new()),
            closed: AtomicBool::new(false),
        });
        let (out, mut out_rx) = mpsc::channel::<Message>(64);
        let writer = tokio::spawn(async move {
            while let Some(m) = out_rx.recv().await {
                if sink.send(m).await.is_err() {
                    return;
                }
            }
        });
        let reader_shared = Arc::clone(&shared);
        let reader = tokio::spawn(async move {
            while let Some(msg) = stream.next().await {
                let Ok(msg) = msg else { break };
                let text = match &msg {
                    Message::Text(t) => t.as_str(),
                    Message::Close(_) => break,
                    _ => continue,
                };
                let Ok(v) = serde_json::from_str::<Value>(text) else {
                    continue;
                };
                dispatch(&reader_shared, v);
            }
            close(&reader_shared);
        });
        Cdp {
            out,
            shared,
            next_id: AtomicU64::new(1),
            call_timeout: Duration::from_secs(10),
            reader,
            writer,
        }
    }

    /// Whether the connection has closed.
    pub fn is_closed(&self) -> bool {
        self.shared.closed.load(Ordering::Relaxed)
    }

    /// Registers the event channel of `session` (`None`: the browser's own events), replacing
    /// any earlier one.
    pub fn events(&self, session: Option<&str>) -> Events {
        let (tx, rx) = mpsc::channel(EVENT_QUEUE);
        let overflowed = Arc::new(AtomicBool::new(false));
        lock(&self.shared.sessions).insert(
            session_key(session),
            Session {
                tx,
                overflowed: Arc::clone(&overflowed),
            },
        );
        Events { rx, overflowed }
    }

    /// Drops the event channel of `session`.
    pub fn forget(&self, session: Option<&str>) {
        lock(&self.shared.sessions).remove(&session_key(session));
    }

    /// Sends `method` and waits for its result, at most [`Cdp::call_timeout`].
    pub async fn call(
        &self,
        session: Option<&str>,
        method: &str,
        params: Value,
    ) -> Result<Value, CdpError> {
        self.call_within(session, method, params, self.call_timeout)
            .await
    }

    /// [`Cdp::call`] with its own timeout.
    pub async fn call_within(
        &self,
        session: Option<&str>,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, CdpError> {
        if self.is_closed() {
            return Err(CdpError::Closed);
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        {
            let mut pending = lock(&self.shared.pending);
            if pending.len() >= MAX_PENDING {
                return Err(CdpError::Busy);
            }
            pending.insert(id, tx);
        }
        let mut msg = json!({ "id": id, "method": method, "params": params });
        if let Some(s) = session {
            msg["sessionId"] = Value::String(s.to_owned());
        }
        if self.out.send(Message::text(msg.to_string())).await.is_err() {
            lock(&self.shared.pending).remove(&id);
            return Err(CdpError::Closed);
        }
        let result = tokio::time::timeout(timeout, rx).await;
        match result {
            Ok(Ok(r)) => r.map_err(|e| match e {
                CdpError::Protocol { message, .. } => CdpError::Protocol {
                    method: method.to_owned(),
                    message,
                },
                other => other,
            }),
            Ok(Err(_)) => Err(CdpError::Closed),
            Err(_) => {
                lock(&self.shared.pending).remove(&id);
                Err(CdpError::Timeout(method.to_owned()))
            }
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

fn dispatch(shared: &Shared, v: Value) {
    if let Some(id) = v.get("id").and_then(Value::as_u64) {
        let Some(tx) = lock(&shared.pending).remove(&id) else {
            return;
        };
        let r = match v.get("error") {
            Some(e) => Err(CdpError::Protocol {
                method: String::new(),
                message: e["message"]
                    .as_str()
                    .unwrap_or("error")
                    .chars()
                    .take(200)
                    .collect(),
            }),
            None => Ok(v.get("result").cloned().unwrap_or(Value::Null)),
        };
        let _ = tx.send(r);
        return;
    }
    let Some(method) = v.get("method").and_then(Value::as_str) else {
        return;
    };
    let key = v
        .get("sessionId")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let sessions = lock(&shared.sessions);
    let Some(session) = sessions.get(&key) else {
        return;
    };
    if session.overflowed.load(Ordering::Relaxed) {
        return;
    }
    let event = Event {
        method: method.to_owned(),
        params: v.get("params").cloned().unwrap_or(Value::Null),
    };
    if session.tx.try_send(event).is_err() {
        session.overflowed.store(true, Ordering::Relaxed);
    }
}

fn close(shared: &Shared) {
    shared.closed.store(true, Ordering::Relaxed);
    for (_, tx) in lock(&shared.pending).drain() {
        let _ = tx.send(Err(CdpError::Closed));
    }
    lock(&shared.sessions).clear();
}
