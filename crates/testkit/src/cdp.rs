//! A fake Chrome DevTools endpoint for the renderer's tests: `/json/version` and one browser
//! websocket, answering the commands the renderer sends and playing a scripted page.
//!
//! On `Page.navigate` it pauses the page's document request (`Fetch.requestPaused`) and answers
//! the navigation only once the renderer continues it (as Chrome does), then pauses each
//! redirect hop the same way, then plays the rest of the [`FakePage`]: its subrequests, proxy
//! and server challenges, a popup, a crash, a flood of events, an oversized message, and the
//! `load` and `networkIdle` lifecycle events. Every command is logged for the test to read.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::derive_accept_key;
use tokio_tungstenite::tungstenite::protocol::Role;

/// One request the page makes after its document.
#[derive(Debug, Clone)]
pub struct FakeRequest {
    pub url: String,
    pub resource_type: String,
    pub headers: Vec<(String, String)>,
}

impl FakeRequest {
    pub fn new(url: &str, resource_type: &str) -> FakeRequest {
        FakeRequest {
            url: url.to_owned(),
            resource_type: resource_type.to_owned(),
            headers: Vec::new(),
        }
    }
}

/// The page the fake plays.
#[derive(Debug, Clone, Default)]
pub struct FakePage {
    /// What the snapshot returns.
    pub html: String,
    /// The document's address in the snapshot (the navigated URL when `None`).
    pub final_url: Option<String>,
    /// Redirect hops of the document after its first request, each paused in turn.
    pub redirects: Vec<String>,
    pub requests: Vec<FakeRequest>,
    /// Challenges sent after the requests: `"Proxy"` or `"Server"`.
    pub challenges: Vec<String>,
    /// `Page.navigate` answers with this error text.
    pub nav_error: Option<String>,
    /// Announce a paused target on the browser's own channel, as another client's browser-wide
    /// auto-attach would (session `POPUP-SESSION`): nobody here takes it.
    pub popup: bool,
    /// Crash after the requests.
    pub crash: bool,
    /// Never send `load`.
    pub hang_load: bool,
    /// Never answer `Runtime.evaluate`.
    pub hang_evaluate: bool,
    /// Send this many extra events at once: while the renderer waits for the answer to its
    /// decision on the first request, or after the document when there is none.
    pub flood: usize,
    /// Send one message of this many bytes after the requests.
    pub oversized: usize,
    /// Close the socket instead of answering `Page.navigate`.
    pub drop_on_navigate: bool,
    /// Pad each flood event to about this many bytes.
    pub flood_bytes: usize,
    /// A child target attached to the page after the requests, and its own requests.
    pub child: Option<FakeChild>,
    /// A request with a URL of this many characters, after the requests.
    pub big_url: Option<usize>,
    /// A child attaches (paused) just after the snapshot, as the render ends.
    pub late_child: bool,
    /// A POST with a body of this many bytes (Chrome sends the body in the event).
    pub post_body: Option<usize>,
    /// A later navigation of the main frame to this URL, after the requests.
    pub later_navigation: Option<String>,
    /// Refuse every answer to the page's requests (not its document) with this message:
    /// "Invalid InterceptionId." is what Chromium says when the page gave them up meanwhile.
    pub refuse_requests: Option<String>,
    /// Answer `GET /render/pages/<key>` (the gateway's page report) with this; 404 when `None`.
    pub report: Option<Value>,
    /// Refuse `POST /render/recycle` (502), as a gateway whose browser didn't come back would.
    pub refuse_recycle: bool,
    /// Refuse this command, as a browser that can't set the render up would.
    pub refuse: Option<String>,
    /// Close the socket once the navigation is answered, as a browser the page crashed would.
    pub close_after_navigation: bool,
}

/// A child target of the page (an out-of-process iframe, a worker).
#[derive(Debug, Clone)]
pub struct FakeChild {
    /// `iframe`, `worker`, ...
    pub kind: String,
    pub url: String,
    pub requests: Vec<FakeRequest>,
}

/// A command the fake received.
#[derive(Debug, Clone)]
pub struct Logged {
    pub method: String,
    pub params: Value,
    pub session: Option<String>,
}

/// The fake browser.
pub struct FakeChrome {
    pub addr: SocketAddr,
    /// Which browser process the fake plays: its id in `/json/version` changes with it.
    generation: Arc<std::sync::atomic::AtomicU64>,
    log: Arc<Mutex<Vec<Logged>>>,
    heads: Arc<Mutex<Vec<String>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for FakeChrome {
    fn drop(&mut self) {
        self.task.abort();
    }
}

const SESSION: &str = "SESSION";
const TARGET: &str = "TARGET";
const CONTEXT: &str = "CONTEXT";
const LOADER: &str = "LOADER";
const CHILD: &str = "CHILD";

impl FakeChrome {
    /// Starts the fake on a free local port, playing `page` on every connection.
    pub async fn start(page: FakePage) -> FakeChrome {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let log = Arc::new(Mutex::new(Vec::new()));
        let heads = Arc::new(Mutex::new(Vec::new()));
        let task_log = Arc::clone(&log);
        let task_heads = Arc::clone(&heads);
        let generation = Arc::new(std::sync::atomic::AtomicU64::new(1));
        let task_generation = Arc::clone(&generation);
        let task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let page = page.clone();
                let log = Arc::clone(&task_log);
                let heads = Arc::clone(&task_heads);
                let generation = task_generation.load(std::sync::atomic::Ordering::SeqCst);
                tokio::spawn(async move {
                    let _ = serve(stream, addr, page, log, heads, generation).await;
                });
            }
        });
        FakeChrome {
            addr,
            generation,
            log,
            heads,
            task,
        }
    }

    /// Plays a restarted browser from now on: a new id in `/json/version`.
    pub fn restart(&self) {
        self.generation
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    /// Every command received so far.
    pub fn calls(&self) -> Vec<Logged> {
        self.log.lock().expect("log").clone()
    }

    /// The HTTP request heads received (`/json/version` and websocket handshakes), as sent.
    pub fn heads(&self) -> Vec<String> {
        self.heads.lock().expect("heads").clone()
    }

    /// The params of every `method` received so far.
    pub fn calls_to(&self, method: &str) -> Vec<Value> {
        self.calls()
            .into_iter()
            .filter(|c| c.method == method)
            .map(|c| c.params)
            .collect()
    }
}

async fn serve(
    mut stream: TcpStream,
    addr: SocketAddr,
    page: FakePage,
    log: Arc<Mutex<Vec<Logged>>>,
    heads: Arc<Mutex<Vec<String>>>,
    generation: u64,
) -> std::io::Result<()> {
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        if head.len() > 16 * 1024 || stream.read(&mut byte).await? == 0 {
            return Ok(());
        }
        head.push(byte[0]);
    }
    let text = String::from_utf8_lossy(&head).to_string();
    heads.lock().expect("heads").push(text.clone());
    let first = text.lines().next().unwrap_or("").to_owned();
    if first.starts_with("POST /render/recycle ") {
        let answer = if page.refuse_recycle {
            "HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n".to_owned()
        } else {
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\n\r\n{\"ok\":true}"
                .to_owned()
        };
        stream.write_all(answer.as_bytes()).await?;
        return Ok(());
    }
    if first.starts_with("GET /render/pages/") {
        let answer = match &page.report {
            Some(r) => {
                let body = r.to_string();
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                )
            }
            None => "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n".to_owned(),
        };
        stream.write_all(answer.as_bytes()).await?;
        return Ok(());
    }
    if first.starts_with("GET /json/version ") {
        let body = json!({
            "Browser": "FakeChrome/1.0",
            "webSocketDebuggerUrl": format!("ws://{addr}/devtools/browser/fake-{generation}"),
        })
        .to_string();
        let answer = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(answer.as_bytes()).await?;
        return Ok(());
    }
    let key = text
        .lines()
        .find_map(|l| {
            let (n, v) = l.split_once(':')?;
            n.trim()
                .eq_ignore_ascii_case("sec-websocket-key")
                .then(|| v.trim().to_owned())
        })
        .unwrap_or_default();
    if !first.starts_with("GET /devtools/browser/") || key.is_empty() {
        stream
            .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n")
            .await?;
        return Ok(());
    }
    let answer = format!(
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n\r\n",
        derive_accept_key(key.as_bytes())
    );
    stream.write_all(answer.as_bytes()).await?;
    let ws = WebSocketStream::from_raw_socket(stream, Role::Server, None).await;
    play(ws, page, log).await;
    Ok(())
}

struct Player {
    page: FakePage,
    url: String,
    nav_id: Option<u64>,
    /// Document hops still to pause, the first being the page itself.
    hops: Vec<String>,
    played: bool,
}

async fn play(ws: WebSocketStream<TcpStream>, page: FakePage, log: Arc<Mutex<Vec<Logged>>>) {
    let (mut tx, mut rx) = ws.split();
    let mut p = Player {
        page,
        url: String::new(),
        nav_id: None,
        hops: Vec::new(),
        played: false,
    };
    while let Some(Ok(msg)) = rx.next().await {
        let Message::Text(text) = msg else { continue };
        let Ok(v) = serde_json::from_str::<Value>(text.as_str()) else {
            continue;
        };
        let id = v["id"].as_u64().unwrap_or(0);
        let method = v["method"].as_str().unwrap_or("").to_owned();
        let params = v["params"].clone();
        let session = v["sessionId"].as_str().map(str::to_owned);
        log.lock().expect("log").push(Logged {
            method: method.clone(),
            params: params.clone(),
            session: session.clone(),
        });
        let mut out: Vec<Value> = Vec::new();
        let reply = |result: Value| json!({ "id": id, "result": result });
        if p.page.refuse.as_deref() == Some(method.as_str()) {
            out.push(
                json!({ "id": id, "error": { "code": -32000, "message": "Refused by the fake." } }),
            );
            for m in out {
                if tx.send(Message::text(m.to_string())).await.is_err() {
                    return;
                }
            }
            continue;
        }
        match method.as_str() {
            "Target.createBrowserContext" => out.push(reply(json!({ "browserContextId": CONTEXT }))),
            "Target.createTarget" => out.push(reply(json!({ "targetId": TARGET }))),
            "Target.attachToTarget" => out.push(reply(json!({ "sessionId": SESSION }))),
            "Page.getFrameTree" => out.push(reply(
                json!({ "frameTree": { "frame": { "id": TARGET, "loaderId": "L0", "url": "about:blank" } } }),
            )),
            "Page.navigate" => {
                if p.page.drop_on_navigate {
                    return;
                }
                p.url = params["url"].as_str().unwrap_or("").to_owned();
                if let Some(err) = &p.page.nav_error {
                    out.push(reply(json!({ "frameId": TARGET, "loaderId": LOADER, "errorText": err })));
                } else {
                    p.nav_id = Some(id);
                    p.hops = std::iter::once(p.url.clone())
                        .chain(p.page.redirects.iter().cloned())
                        .collect();
                    out.push(paused("doc", &p.hops.remove(0), "Document", &[]));
                }
            }
            "Fetch.continueRequest" | "Fetch.failRequest" => {
                // A flood arrives while the renderer waits for this answer, so it can't keep
                // up by reading as fast as the fake writes.
                if params["requestId"] == "r0" {
                    out.extend(p.flood());
                }
                if let Some(msg) = p.page.refuse_requests.as_ref().filter(|_| params["requestId"] != "doc") {
                    out.push(json!({ "id": id, "error": { "code": -32602, "message": msg } }));
                } else {
                    out.push(reply(json!({})));
                }
                if params["requestId"] == "doc" {
                    if method == "Fetch.failRequest" {
                        if let Some(nav) = p.nav_id.take() {
                            out.push(json!({ "id": nav, "result": { "frameId": TARGET, "loaderId": LOADER, "errorText": "net::ERR_BLOCKED_BY_CLIENT" } }));
                        }
                    } else if !p.hops.is_empty() {
                        out.push(paused("doc", &p.hops.remove(0), "Document", &[]));
                    } else if let Some(nav) = p.nav_id.take() {
                        out.push(json!({ "id": nav, "result": { "frameId": TARGET, "loaderId": LOADER } }));
                        if p.page.close_after_navigation {
                            for m in out {
                                let _ = tx.send(Message::text(m.to_string())).await;
                            }
                            let _ = tx.close().await;
                            return;
                        }
                        if !p.played {
                            p.played = true;
                            out.extend(p.rest());
                        }
                    }
                }
            }
            "Runtime.runIfWaitingForDebugger" if session.as_deref() == Some(CHILD) => {
                out.push(reply(json!({})));
                if let Some(c) = &p.page.child {
                    for (i, r) in c.requests.iter().enumerate() {
                        let mut ev = paused(&format!("c{i}"), &r.url, &r.resource_type, &r.headers);
                        ev["sessionId"] = Value::String(CHILD.to_owned());
                        out.push(ev);
                    }
                }
                // The page settles once its child's requests are out.
                out.extend(p.lifecycle());
            }
            "Page.createIsolatedWorld" => out.push(reply(json!({ "executionContextId": 9 }))),
            "Runtime.evaluate" => {
                if !p.page.hang_evaluate {
                    let snapshot = json!({
                        "url": p.page.final_url.clone().unwrap_or_else(|| p.url.clone()),
                        "html": p.page.html,
                        "cut": false,
                    })
                    .to_string();
                    out.push(reply(json!({ "result": { "type": "string", "value": snapshot } })));
                    if p.page.late_child {
                        out.push(attached(Some(SESSION), "LATE-SESSION", "LATE", "iframe", "https://late.test/"));
                    }
                }
            }
            _ => out.push(reply(json!({}))),
        }
        for m in out {
            let text = m.to_string();
            if text == "\"OVERSIZED\"" {
                let big = "x".repeat(p.page.oversized);
                if tx.send(Message::text(big)).await.is_err() {
                    return;
                }
                continue;
            }
            if tx.send(Message::text(text)).await.is_err() {
                return;
            }
        }
    }
}

/// `Target.attachedToTarget` for a paused target: on the browser's own channel (`parent`
/// `None`) or on a page's.
fn attached(parent: Option<&str>, session: &str, target: &str, kind: &str, url: &str) -> Value {
    let mut ev = json!({
        "method": "Target.attachedToTarget",
        "params": {
            "sessionId": session,
            "targetInfo": { "targetId": target, "type": kind, "browserContextId": CONTEXT, "url": url, "attached": true },
            "waitingForDebugger": true,
        }
    });
    if let Some(p) = parent {
        ev["sessionId"] = Value::String(p.to_owned());
    }
    ev
}

fn paused(request_id: &str, url: &str, resource_type: &str, headers: &[(String, String)]) -> Value {
    let headers: serde_json::Map<String, Value> = headers
        .iter()
        .map(|(n, v)| (n.clone(), Value::String(v.clone())))
        .collect();
    json!({
        "method": "Fetch.requestPaused",
        "sessionId": SESSION,
        "params": {
            "requestId": request_id,
            "request": { "url": url, "method": "GET", "headers": headers },
            "frameId": TARGET,
            "resourceType": resource_type,
        }
    })
}

fn event(method: &str, params: Value) -> Value {
    json!({ "method": method, "sessionId": SESSION, "params": params })
}

impl Player {
    fn flood(&self) -> Vec<Value> {
        (0..self.page.flood)
            .map(|i| {
                event(
                    "Page.frameNavigated",
                    json!({ "frame": { "id": format!("f{i}"), "pad": "p".repeat(self.page.flood_bytes) } }),
                )
            })
            .collect()
    }

    /// Everything after the document: requests, challenges, popup, crash, flood, oversized, and
    /// the lifecycle events.
    fn rest(&self) -> Vec<Value> {
        let mut out = Vec::new();
        for (i, r) in self.page.requests.iter().enumerate() {
            out.push(paused(
                &format!("r{i}"),
                &r.url,
                &r.resource_type,
                &r.headers,
            ));
        }
        for (i, source) in self.page.challenges.iter().enumerate() {
            out.push(event(
                "Fetch.authRequired",
                json!({
                    "requestId": format!("a{i}"),
                    "request": { "url": self.url, "method": "GET", "headers": {} },
                    "frameId": TARGET,
                    "resourceType": "Document",
                    "authChallenge": { "source": source, "origin": "http://proxy:3128", "scheme": "basic", "realm": "r" },
                }),
            ));
        }
        if self.page.popup {
            out.push(attached(
                None,
                "POPUP-SESSION",
                "POPUP",
                "page",
                "about:blank",
            ));
        }
        if let Some(c) = &self.page.child {
            out.push(attached(
                Some(SESSION),
                CHILD,
                "CHILD-TARGET",
                &c.kind,
                &c.url,
            ));
            for (i, r) in c.requests.iter().enumerate() {
                let mut ev = paused(&format!("c{i}"), &r.url, &r.resource_type, &r.headers);
                ev["sessionId"] = Value::String(CHILD.to_owned());
                out.push(ev);
            }
        }
        if let Some(n) = self.page.big_url {
            let url = format!("https://shop.test/{}", "a".repeat(n));
            out.push(paused("big", &url, "XHR", &[]));
        }
        if let Some(n) = self.page.post_body {
            let mut ev = paused("post", "https://shop.test/api", "Fetch", &[]);
            ev["params"]["request"]["method"] = Value::String("POST".into());
            ev["params"]["request"]["postData"] = Value::String("x".repeat(n));
            ev["params"]["request"]["hasPostData"] = Value::Bool(true);
            out.push(ev);
        }
        if let Some(url) = &self.page.later_navigation {
            out.push(paused("nav2", url, "Document", &[]));
        }
        if self.page.requests.is_empty() {
            out.extend(self.flood());
        }
        if self.page.oversized > 0 {
            out.push(Value::String("OVERSIZED".into()));
        }
        if self.page.crash {
            out.push(event("Inspector.targetCrashed", json!({})));
        }
        if self.page.child.is_none() {
            out.extend(self.lifecycle());
        }
        out
    }

    fn lifecycle(&self) -> Vec<Value> {
        let mut out = Vec::new();
        if !self.page.hang_load {
            for name in ["DOMContentLoaded", "load", "networkIdle"] {
                out.push(event(
                    "Page.lifecycleEvent",
                    json!({ "frameId": TARGET, "loaderId": LOADER, "name": name, "timestamp": 1.0 }),
                ));
            }
        }
        out
    }
}
