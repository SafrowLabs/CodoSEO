//! A small Chrome DevTools Protocol client over one websocket (through the gateway's relay).
//!
//! - Messages are capped at [`MAX_MESSAGE`] bytes: a larger one ends the connection. Only a
//!   reply to a command we sent may be that large (the snapshot). An event is queued as text
//!   and parsed only when taken. One larger than [`MAX_EVENT_BYTES`] is never queued as it is:
//!   a paused request with a large body is queued without the body (see
//!   [`MAX_LARGE_EVENT_BYTES`]); one that is still too large, or a challenge that big, reaches
//!   its queue as [`OVERSIZED_REQUEST`] or [`OVERSIZED_AUTH`] with its request ID only (so the
//!   renderer can fail it); any other is dropped.
//! - A target attached paused (`Target.attachedToTarget` with `waitingForDebugger`) whose
//!   session no queue takes is let run and detached by the reader itself, so a connection that
//!   is not rendering never holds a target paused.
//! - Every command has a timeout ([`Cdp::call_timeout`]); its reply is matched by ID, and a reply
//!   nobody waits for is not parsed.
//! - Events go to the queue their session is routed to (`None` for the browser's own; several
//!   sessions may share one queue). A queue holds at most [`EVENT_QUEUE`] events and
//!   [`MAX_QUEUE_BYTES`] bytes of them; past either it is marked overflowed and gets no more
//!   (its page fails), rather than buffering without end.
//! - When the socket closes, every waiting command fails with [`CdpError::Closed`] and every
//!   queue ends.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use url::Url;

/// Largest message accepted from the browser (a command's reply: the snapshot).
pub const MAX_MESSAGE: usize = 16 * 1024 * 1024;
/// Largest event queued as received. A larger `Fetch.requestPaused` (a request with a large
/// body: Chrome sends the body with the event) is queued without its body, so long as its URL
/// and headers are small (see [`MAX_LARGE_EVENT_BYTES`]).
pub const MAX_EVENT_BYTES: usize = 64 * 1024;
/// Largest `Fetch.requestPaused` read at all (to take its URL and headers out of it); past
/// this, or with a URL past `MAX_URL_LEN` or headers past [`MAX_EVENT_BYTES`], it becomes an
/// [`OVERSIZED_REQUEST`] and is failed.
pub const MAX_LARGE_EVENT_BYTES: usize = 4 * 1024 * 1024;
/// Events queued per queue.
pub const EVENT_QUEUE: usize = 1024;
/// Bytes of events (as received) queued per queue.
pub const MAX_QUEUE_BYTES: usize = 32 * 1024 * 1024;
/// How often the client pings the browser (through the relay).
pub const PING_EVERY: Duration = Duration::from_secs(15);
/// Commands waiting for a reply at once.
pub const MAX_PENDING: usize = 256;
/// Largest `/json/version` answer read.
const MAX_VERSION_BYTES: usize = 64 * 1024;
/// The method of a `Fetch.requestPaused` too large to read: `params` holds its `requestId`.
pub const OVERSIZED_REQUEST: &str = "codoseo.oversizedRequestPaused";
/// The method of a `Fetch.authRequired` too large to read: `params` holds its `requestId`.
pub const OVERSIZED_AUTH: &str = "codoseo.oversizedAuthRequired";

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
    /// The session it came from (`None`: the browser's own).
    pub session: Option<String>,
}

/// An event as queued: its text, parsed only when it is taken (so the queue's byte count is
/// what it really holds).
struct Queued {
    method: String,
    session: Option<String>,
    raw: String,
}

/// A queue's sending side and its counters, shared by every session routed to it.
#[derive(Clone)]
struct Route {
    tx: mpsc::Sender<Queued>,
    overflowed: Arc<AtomicBool>,
    bytes: Arc<AtomicUsize>,
}

struct Shared {
    pending: Mutex<HashMap<u64, oneshot::Sender<Result<Value, CdpError>>>>,
    routes: Mutex<HashMap<String, Route>>,
    /// Sessions routed to [`Shared::sink`] until their context is disposed.
    held: Mutex<Vec<String>>,
    /// A queue nobody reads: events routed to it are dropped, and a target attached paused on
    /// it stays paused (the reader lets run only targets of sessions no route takes).
    sink: Route,
    closed: AtomicBool,
}

/// A connection to the browser.
pub struct Cdp {
    out: mpsc::Sender<Message>,
    shared: Arc<Shared>,
    next_id: AtomicU64,
    busy: AtomicBool,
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

/// An event queue.
pub struct Events {
    rx: mpsc::Receiver<Queued>,
    route: Route,
}

impl Events {
    /// The next event; `None` once the connection closed.
    pub async fn recv(&mut self) -> Option<Event> {
        let q = self.rx.recv().await?;
        self.route.bytes.fetch_sub(q.raw.len(), Ordering::Relaxed);
        let params = serde_json::from_str::<Value>(&q.raw)
            .ok()
            .and_then(|mut v| v.get_mut("params").map(Value::take))
            .unwrap_or(Value::Null);
        Some(Event {
            method: q.method,
            params,
            session: q.session,
        })
    }

    /// The browser sent more events than the queue holds: some were lost.
    pub fn overflowed(&self) -> bool {
        self.route.overflowed.load(Ordering::Relaxed)
    }
}

/// Marks this connection as rendering; cleared when dropped.
pub struct Exclusive<'a>(&'a AtomicBool);

impl Drop for Exclusive<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

fn session_key(session: Option<&str>) -> String {
    session.unwrap_or("").to_owned()
}

/// `GET path` on the relay at `base` (`ws://host:port`) with the relay `token`: the JSON body of
/// a 200 answer, at most `MAX_VERSION_BYTES`.
async fn relay_get(
    base: &Url,
    token: &str,
    path: &str,
    timeout: Duration,
) -> Result<Value, CdpError> {
    relay_request(base, token, "GET", path, timeout).await
}

/// `method path` on the relay (see [`relay_get`]).
async fn relay_request(
    base: &Url,
    token: &str,
    method: &str,
    path: &str,
    timeout: Duration,
) -> Result<Value, CdpError> {
    let host = base.host_str().ok_or(CdpError::Connect("no host".into()))?;
    let port = base.port_or_known_default().unwrap_or(80);
    let run = async {
        let mut s = TcpStream::connect((host, port))
            .await
            .map_err(|e| CdpError::Connect(e.to_string()))?;
        let req = format!(
            "{method} {path} HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {token}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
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
                return Err(CdpError::Connect(format!("{path}: answer too large")));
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
        .map_err(|_| CdpError::Timeout(path.chars().take(40).collect()))??;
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
    serde_json::from_str(body.trim())
        .map_err(|_| CdpError::Connect(format!("{path}: unreadable answer")))
}

/// The browser's websocket path from its `/json/version`, read through the relay at `base`
/// (`ws://host:port`) with the relay `token`.
pub async fn browser_path(base: &Url, token: &str, timeout: Duration) -> Result<String, CdpError> {
    let v = relay_get(base, token, "/json/version", timeout).await?;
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

/// Asks the gateway for a fresh browser (a new process, an empty profile) and waits until it
/// answers. An error means there is no fresh browser.
pub async fn recycle(base: &Url, token: &str, timeout: Duration) -> Result<(), CdpError> {
    let v = relay_request(base, token, "POST", "/render/recycle", timeout).await?;
    if v["ok"] == Value::Bool(true) {
        Ok(())
    } else {
        Err(CdpError::Connect("the browser was not recycled".into()))
    }
}

/// What the gateway's proxy saw of the page credential `key` ([`crate::report::key`]), through
/// the relay at `base`. An error means the gateway could not say.
pub async fn page_report(
    base: &Url,
    token: &str,
    key: &str,
    timeout: Duration,
) -> Result<crate::report::PageReport, CdpError> {
    if !crate::report::valid_key(key) {
        return Err(CdpError::Connect("not a page key".into()));
    }
    let v = relay_get(base, token, &format!("/render/pages/{key}"), timeout).await?;
    serde_json::from_value(v).map_err(|_| CdpError::Connect("unreadable page report".into()))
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
            routes: Mutex::new(HashMap::new()),
            held: Mutex::new(Vec::new()),
            sink: {
                let (tx, _) = mpsc::channel(1);
                Route {
                    tx,
                    overflowed: Arc::new(AtomicBool::new(true)),
                    bytes: Arc::new(AtomicUsize::new(0)),
                }
            },
            closed: AtomicBool::new(false),
        });
        let (out, mut out_rx) = mpsc::channel::<Message>(64);
        let writer = tokio::spawn(async move {
            // A ping every PING_EVERY keeps a quiet session alive through the relay, whose idle
            // limit ends sessions a dead worker left behind.
            let mut ping = tokio::time::interval(PING_EVERY);
            ping.tick().await;
            loop {
                let m = tokio::select! {
                    m = out_rx.recv() => match m {
                        Some(m) => m,
                        None => return,
                    },
                    _ = ping.tick() => Message::Ping(Vec::new().into()),
                };
                if sink.send(m).await.is_err() {
                    return;
                }
            }
        });
        let reader_shared = Arc::clone(&shared);
        let reader_out = out.clone();
        let reader = tokio::spawn(async move {
            // IDs for the reader's own commands (never waited for), apart from `call`'s.
            let mut own_id = u64::MAX / 2;
            while let Some(msg) = stream.next().await {
                let Ok(msg) = msg else { break };
                let text = match &msg {
                    Message::Text(t) => t.as_str(),
                    Message::Close(_) => break,
                    _ => continue,
                };
                if let Some(child) = dispatch(&reader_shared, text) {
                    // A target attached paused that no render takes: let it run and let go.
                    for (method, params, session) in [
                        (
                            "Runtime.runIfWaitingForDebugger",
                            json!({}),
                            Some(child.clone()),
                        ),
                        (
                            "Target.detachFromTarget",
                            json!({ "sessionId": child }),
                            None,
                        ),
                    ] {
                        own_id += 1;
                        let mut msg = json!({ "id": own_id, "method": method, "params": params });
                        if let Some(s) = session {
                            msg["sessionId"] = Value::String(s);
                        }
                        // Never waits: if the command can't be queued (the browser stopped
                        // reading), the connection is given up.
                        if reader_out.try_send(Message::text(msg.to_string())).is_err() {
                            close(&reader_shared);
                            return;
                        }
                    }
                }
            }
            close(&reader_shared);
        });
        Cdp {
            out,
            shared,
            next_id: AtomicU64::new(1),
            busy: AtomicBool::new(false),
            call_timeout: Duration::from_secs(10),
            reader,
            writer,
        }
    }

    /// Whether the connection has closed.
    pub fn is_closed(&self) -> bool {
        self.shared.closed.load(Ordering::Relaxed)
    }

    /// Claims the connection for one render; `None` while another holds it (a connection
    /// renders one page at a time: its event routes are the render's).
    pub fn exclusive(&self) -> Option<Exclusive<'_>> {
        self.busy
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| Exclusive(&self.busy))
    }

    /// A new event queue, with nothing routed to it yet.
    pub fn queue(&self) -> Events {
        let (tx, rx) = mpsc::channel(EVENT_QUEUE);
        Events {
            rx,
            route: Route {
                tx,
                overflowed: Arc::new(AtomicBool::new(false)),
                bytes: Arc::new(AtomicUsize::new(0)),
            },
        }
    }

    /// Sends the events of `session` (`None`: the browser's own) to `to`, in place of wherever
    /// they went before.
    pub fn route(&self, session: Option<&str>, to: &Events) {
        lock(&self.shared.routes).insert(session_key(session), to.route.clone());
    }

    /// A new queue with `session`'s events routed to it.
    pub fn events(&self, session: Option<&str>) -> Events {
        let q = self.queue();
        self.route(session, &q);
        q
    }

    /// Routes `session` to a sink until [`Cdp::release_held`]: its events are dropped, and a
    /// target attaching on it stays paused.
    pub fn hold(&self, session: Option<&str>) {
        let key = session_key(session);
        lock(&self.shared.routes).insert(key.clone(), self.shared.sink.clone());
        let mut held = lock(&self.shared.held);
        if held.len() < 4096 {
            held.push(key);
        }
    }

    /// Forgets every held session (after their context was disposed).
    pub fn release_held(&self) {
        let held: Vec<String> = lock(&self.shared.held).drain(..).collect();
        let mut routes = lock(&self.shared.routes);
        for k in held {
            routes.remove(&k);
        }
    }

    /// Stops routing `session`'s events.
    pub fn forget(&self, session: Option<&str>) {
        lock(&self.shared.routes).remove(&session_key(session));
    }

    /// Sends a command without waiting for (or reading) its reply. Waits for room to send it, so
    /// it is never silently lost.
    pub async fn send(
        &self,
        session: Option<&str>,
        method: &str,
        params: Value,
    ) -> Result<(), CdpError> {
        self.queue_command(self.command(session, method, params))
            .await
    }

    /// Queues a message within [`Cdp::call_timeout`]; past it (the browser stopped reading and
    /// everything backed up) the connection is closed.
    async fn queue_command(&self, m: Message) -> Result<(), CdpError> {
        if self.is_closed() {
            return Err(CdpError::Closed);
        }
        match tokio::time::timeout(self.call_timeout, self.out.send(m)).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(_)) => Err(CdpError::Closed),
            Err(_) => {
                self.close();
                Err(CdpError::Timeout("sending".into()))
            }
        }
    }

    /// [`Cdp::send`] from where nothing can wait (a render dropped half-way): if the command
    /// can't be queued at once, the whole connection is closed instead, which disposes of every
    /// browser context it created.
    pub fn send_or_close(&self, session: Option<&str>, method: &str, params: Value) {
        if self
            .out
            .try_send(self.command(session, method, params))
            .is_err()
        {
            self.close();
        }
    }

    /// Ends the connection.
    pub fn close(&self) {
        self.writer.abort();
        self.reader.abort();
        close(&self.shared);
    }

    fn command(&self, session: Option<&str>, method: &str, params: Value) -> Message {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let mut msg = json!({ "id": id, "method": method, "params": params });
        if let Some(s) = session {
            msg["sessionId"] = Value::String(s.to_owned());
        }
        Message::text(msg.to_string())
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
        if let Err(e) = self.queue_command(Message::text(msg.to_string())).await {
            lock(&self.shared.pending).remove(&id);
            return Err(e);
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

/// The fields of a message read without parsing the rest (`params` and `result` are skipped,
/// not built).
#[derive(Deserialize)]
struct Envelope<'a> {
    id: Option<u64>,
    #[serde(borrow)]
    method: Option<Cow<'a, str>>,
    #[serde(borrow, rename = "sessionId")]
    session_id: Option<Cow<'a, str>>,
}

/// The request ID of an oversized event, read without the rest of it.
#[derive(Deserialize)]
struct OversizedParams<'a> {
    #[serde(borrow)]
    params: Option<RequestIdOnly<'a>>,
}

#[derive(Deserialize)]
struct RequestIdOnly<'a> {
    #[serde(borrow, rename = "requestId")]
    request_id: Option<Cow<'a, str>>,
}

/// What the renderer reads of a large `Fetch.requestPaused`: everything but the request body,
/// which is skipped unread.
#[derive(Deserialize)]
struct LargePaused<'a> {
    #[serde(borrow)]
    params: LargePausedParams<'a>,
}

#[derive(Deserialize)]
struct LargePausedParams<'a> {
    #[serde(borrow, rename = "requestId")]
    request_id: Cow<'a, str>,
    #[serde(borrow)]
    request: LargeRequest<'a>,
    #[serde(borrow, rename = "resourceType", default)]
    resource_type: Option<Cow<'a, str>>,
    #[serde(borrow, rename = "frameId", default)]
    frame_id: Option<Cow<'a, str>>,
    #[serde(borrow, rename = "redirectedRequestId", default)]
    redirected_request_id: Option<Cow<'a, str>>,
}

#[derive(Deserialize)]
struct LargeRequest<'a> {
    #[serde(borrow)]
    url: Cow<'a, str>,
    #[serde(borrow, default)]
    method: Option<Cow<'a, str>>,
    #[serde(default)]
    headers: serde_json::Map<String, Value>,
}

/// An unrouted `Target.attachedToTarget`: the child's session, and whether it waits.
#[derive(Deserialize)]
struct Attached<'a> {
    #[serde(borrow)]
    params: AttachedParams<'a>,
}

#[derive(Deserialize)]
struct AttachedParams<'a> {
    #[serde(borrow, rename = "sessionId")]
    session_id: Cow<'a, str>,
    #[serde(rename = "waitingForDebugger", default)]
    waiting: bool,
}

/// A large `Fetch.requestPaused` without its body, or `None` when even that is too large.
fn without_body(text: &str) -> Option<String> {
    if text.len() > MAX_LARGE_EVENT_BYTES {
        return None;
    }
    let p = serde_json::from_str::<LargePaused<'_>>(text).ok()?.params;
    if p.request.url.len() > codoseo_core::url::MAX_URL_LEN {
        return None;
    }
    let lite = json!({
        "params": {
            "requestId": p.request_id,
            "request": { "url": p.request.url, "method": p.request.method, "headers": p.request.headers },
            "resourceType": p.resource_type,
            "frameId": p.frame_id,
            "redirectedRequestId": p.redirected_request_id,
        }
    })
    .to_string();
    (lite.len() <= MAX_EVENT_BYTES).then_some(lite)
}

/// Queues one message's event, or hands a reply to its caller. Returns the session of a target
/// that was attached paused but that no queue takes (to be let run).
fn dispatch(shared: &Shared, text: &str) -> Option<String> {
    let env = serde_json::from_str::<Envelope<'_>>(text).ok()?;
    if let Some(id) = env.id {
        let tx = lock(&shared.pending).remove(&id)?;
        let r = match serde_json::from_str::<Value>(text) {
            Ok(v) => match v.get("error") {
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
            },
            Err(_) => Err(CdpError::Closed),
        };
        let _ = tx.send(r);
        return None;
    }
    let method = env.method?;
    let session = env.session_id.map(Cow::into_owned);
    let route = lock(&shared.routes)
        .get(session.as_deref().unwrap_or(""))
        .cloned();
    let Some(route) = route else {
        if method == "Target.attachedToTarget" && text.len() <= MAX_EVENT_BYTES {
            let a = serde_json::from_str::<Attached<'_>>(text).ok()?.params;
            return a.waiting.then(|| a.session_id.into_owned());
        }
        return None;
    };
    if route.overflowed.load(Ordering::Relaxed) {
        return None;
    }
    let raw = if text.len() <= MAX_EVENT_BYTES {
        text.to_owned()
    } else {
        let lite = match method.as_ref() {
            "Fetch.requestPaused" => without_body(text),
            "Fetch.authRequired" => None,
            _ => return None,
        };
        match lite {
            Some(l) => l,
            None => {
                let stand_in = if method == "Fetch.authRequired" {
                    OVERSIZED_AUTH
                } else {
                    OVERSIZED_REQUEST
                };
                let id = serde_json::from_str::<OversizedParams<'_>>(text)
                    .ok()
                    .and_then(|o| o.params)
                    .and_then(|p| p.request_id)
                    .map(|id| id.chars().take(128).collect::<String>())
                    .unwrap_or_default();
                return queue(
                    &route,
                    Queued {
                        method: stand_in.to_owned(),
                        session,
                        raw: json!({ "params": { "requestId": id } }).to_string(),
                    },
                );
            }
        }
    };
    queue(
        &route,
        Queued {
            method: method.into_owned(),
            session,
            raw,
        },
    )
}

fn queue(route: &Route, q: Queued) -> Option<String> {
    let size = q.raw.len();
    if route.bytes.load(Ordering::Relaxed) + size > MAX_QUEUE_BYTES {
        route.overflowed.store(true, Ordering::Relaxed);
        return None;
    }
    route.bytes.fetch_add(size, Ordering::Relaxed);
    if route.tx.try_send(q).is_err() {
        route.bytes.fetch_sub(size, Ordering::Relaxed);
        route.overflowed.store(true, Ordering::Relaxed);
    }
    None
}

fn close(shared: &Shared) {
    shared.closed.store(true, Ordering::Relaxed);
    for (_, tx) in lock(&shared.pending).drain() {
        let _ = tx.send(Err(CdpError::Closed));
    }
    lock(&shared.routes).clear();
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio_tungstenite::WebSocketStream;
    use tokio_tungstenite::tungstenite::protocol::Role;

    #[tokio::test]
    async fn a_browser_that_stops_reading_closes_the_connection_instead_of_hanging() {
        // The other end never reads: once the pipe is full, nothing more can be sent.
        let (ours, _theirs) = tokio::io::duplex(256);
        let ws = WebSocketStream::from_raw_socket(ours, Role::Client, None).await;
        let mut cdp = Cdp::from_stream(ws);
        cdp.call_timeout = Duration::from_millis(300);
        let started = std::time::Instant::now();
        let mut failed = None;
        for _ in 0..1000 {
            if let Err(e) = cdp
                .send(None, "Page.enable", json!({ "pad": "x".repeat(100) }))
                .await
            {
                failed = Some(e);
                break;
            }
        }
        assert!(failed.is_some(), "a send gave up");
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(cdp.is_closed());
        // And a call fails at once rather than waiting.
        assert!(matches!(
            cdp.call(None, "Page.enable", json!({})).await,
            Err(CdpError::Closed)
        ));
    }
}
