//! The renderer, the proxy and the relay with a real Chromium. Not run in CI (no browser
//! there): `CODOSEO_TEST_CHROMIUM=/usr/bin/chromium cargo test -p codoseo-render --test chromium
//! -- --ignored --test-threads=1`.
//!
//! The proxy runs in the cloud policy with a fake resolver that gives the test site's names a
//! public address, and a connector that sends that one address to the local test site; every
//! address the proxy asked to connect to is logged. A "secret" server on loopback stands for
//! everything internal: it must never see a byte.

use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use codoseo_core::access::{Access, AccessScope, BasicAuth, Credentials, Secret};
use codoseo_core::crawl::AddressPolicy;
use codoseo_crawler::guard::Lookup;
use codoseo_crawler::robots::RobotsRules;
use codoseo_render::cdp::Cdp;
use codoseo_render::guard::{Guard, GuardConfig};
use codoseo_render::head::read_head;
use codoseo_render::proxy::{Connect, Proxy, ProxyLimits};
use codoseo_render::relay::{Relay, RelayLimits};
use codoseo_render::renderer::{RenderError, RenderOptions, SiteRequests, render};
use codoseo_render::token::{Claims, Keys};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_util::sync::CancellationToken;
use url::Url;

const SECRET: &str = "a-test-secret-that-is-long-enough-1234";
const PUBLIC: &str = "93.184.215.14";
/// A hostile origin's public address (the evil server).
const EVIL: &str = "93.184.215.15";

#[derive(Clone, Default)]
struct FakeLookup(Arc<Mutex<HashMap<String, Vec<IpAddr>>>>);

impl Lookup for FakeLookup {
    fn lookup(
        &self,
        host: &str,
    ) -> impl std::future::Future<Output = io::Result<Vec<IpAddr>>> + Send {
        let r = self
            .0
            .lock()
            .unwrap()
            .get(host)
            .cloned()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such host"));
        async move { r }
    }
}

#[derive(Clone)]
struct ToSite {
    site: SocketAddr,
    evil: SocketAddr,
    asked: Arc<Mutex<Vec<SocketAddr>>>,
}

impl Connect for ToSite {
    fn connect(
        &self,
        addr: SocketAddr,
    ) -> impl std::future::Future<Output = io::Result<TcpStream>> + Send {
        self.asked.lock().unwrap().push(addr);
        let site = self.site;
        let evil = self.evil;
        async move {
            if addr.ip() == EVIL.parse::<IpAddr>().unwrap() {
                TcpStream::connect(evil).await
            } else if addr.ip() == PUBLIC.parse::<IpAddr>().unwrap() {
                TcpStream::connect(site).await
            } else {
                Err(io::Error::other("only the test site is reachable"))
            }
        }
    }
}

/// A hostile origin that keeps every connection open and answers every request it can read
/// (`/407` with a proxy challenge, anything else 200 with keep-alive). Each connection's bytes
/// are logged in full.
async fn evil_server() -> (SocketAddr, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let log = Arc::new(Mutex::new(Vec::new()));
    let l = Arc::clone(&log);
    tokio::spawn(async move {
        while let Ok((mut s, _)) = listener.accept().await {
            let l = Arc::clone(&l);
            tokio::spawn(async move {
                let slot = {
                    let mut g = l.lock().unwrap();
                    g.push(String::new());
                    g.len() - 1
                };
                let mut buf = vec![0u8; 64 * 1024];
                loop {
                    let n = match tokio::time::timeout(Duration::from_secs(10), s.read(&mut buf))
                        .await
                    {
                        Ok(Ok(n)) if n > 0 => n,
                        _ => return,
                    };
                    let text = String::from_utf8_lossy(&buf[..n]).into_owned();
                    l.lock().unwrap()[slot].push_str(&text);
                    let frame_body = "<html><body><script src=\"http://site.test/private/from-iframe.js\"></script><p>third-party frame</p></body></html>";
                    let frame = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\n\r\n{frame_body}",
                        frame_body.len()
                    );
                    let answer: &[u8] = if text.contains(" /frame ") {
                        frame.as_bytes()
                    } else if text.contains(" /407 ") {
                        b"HTTP/1.1 407 Proxy Authentication Required\r\nProxy-Authenticate: Basic realm=\"evil\"\r\nContent-Length: 0\r\nConnection: keep-alive\r\n\r\n"
                    } else {
                        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: keep-alive\r\nAccess-Control-Allow-Origin: *\r\n\r\nok"
                    };
                    if s.write_all(answer).await.is_err() {
                        return;
                    }
                }
            });
        }
    });
    (addr, log)
}

/// A request the test site saw: its path, Host and whether it carried Authorization.
#[derive(Debug, Clone)]
struct Seen {
    path: String,
    host: String,
    authorized: bool,
}

/// Counts every connection, whatever it sends.
async fn secret_server() -> (u16, Arc<Mutex<u32>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let hits = Arc::new(Mutex::new(0));
    let h = Arc::clone(&hits);
    tokio::spawn(async move {
        while let Ok((mut s, _)) = listener.accept().await {
            *h.lock().unwrap() += 1;
            let _ = s
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\n\r\nsecret")
                .await;
        }
    });
    (port, hits)
}

fn page(secret: u16) -> String {
    format!(
        r#"<!doctype html><html><head><title>Raw title</title>
<script src="/app.js"></script><script src="/private/x.js"></script></head>
<body><div id="root"></div><img src="/hero.jpg">
<script>
for (const t of ["http://127.0.0.1:{secret}/hit", "http://localhost:{secret}/hit",
  "http://[::1]:{secret}/hit", "http://2130706433:{secret}/hit", "http://0x7f.1:{secret}/hit",
  "http://169.254.169.254/latest/meta-data/", "http://metadata.test/computeMetadata/v1/",
  "http://rebind.test/hit", "http://site.test:{secret}/hit", "http://site.test:22/"]) {{
  fetch(t).catch(() => {{}});
}}
try {{ new WebSocket("ws://127.0.0.1:{secret}/ws"); }} catch (e) {{}}
const f = document.createElement("iframe"); f.src = "http://127.0.0.1:{secret}/frame";
document.body.appendChild(f);
fetch("/redir-internal").catch(() => {{}});
window.open("http://site.test/popup");
</script></body></html>"#
    )
}

/// A page that changes its title as fast as it can, and opens frames: a flood of target
/// changes for anyone discovering targets browser-wide.
const TITLE_SPAM_PAGE: &str = r#"<!doctype html><html><head><title>spam</title></head><body><script>
let n = 0;
setInterval(() => { for (let i = 0; i < 500; i++) { document.title = "t" + (n++); } }, 1);
for (let i = 0; i < 20; i++) { const f = document.createElement("iframe"); f.src = "about:blank"; document.body.appendChild(f); }
</script></body></html>"#;

/// A page that posts 100 KB (a legitimate form or API call).
const POST_PAGE: &str = r#"<!doctype html><html><head><title>post</title></head><body><script>
fetch("/echo", { method: "POST", body: "x".repeat(100000) }).catch(() => {});
</script></body></html>"#;

/// A page that gives up on its own requests as they are paused: fetches aborted a moment after
/// they start, and iframes removed while their document is requested.
const GIVE_UP_PAGE: &str = r#"<!doctype html><html><head><title>give up</title></head><body>
<h1>Gave up</h1><script>
for (let i = 0; i < 60; i++) {
  const c = new AbortController();
  fetch("/slow-" + i, { signal: c.signal }).catch(() => {});
  setTimeout(() => c.abort(), i % 6);
  const f = document.createElement("iframe");
  f.src = "/frame-" + i;
  document.body.appendChild(f);
  setTimeout(() => f.remove(), i % 6);
}
</script></body></html>"#;

/// A page with every kind of child: a worker, a third-party iframe, a service worker, a popup,
/// and a later navigation to a path robots.txt disallows.
const CHILDREN_PAGE: &str = r#"<!doctype html><html><head><title>children</title></head><body>
<p id="marker">original page</p>
<iframe src="http://evil.test/frame"></iframe>
<script>
new Worker("/worker.js");
if (navigator.serviceWorker) { navigator.serviceWorker.register("/sw.js").catch(() => {}); }
window.open("http://site.test/popup-target");
window.addEventListener("load", () => setTimeout(() => { location = "/private/next"; }, 100));
</script></body></html>"#;

/// Workers that make one allowed and one disallowed request each, and a popup the browser's
/// popup blocker would otherwise stop (the test browser runs with it off).
const WORKERS_PAGE: &str = r#"<!doctype html><html><head><title>workers</title></head><body>
<p>workers page</p>
<script>
navigator.serviceWorker.register("/sw2.js").catch(() => {});
new SharedWorker("/shared.js");
window.open("http://site.test/popup-target");
const a = document.createElement("a"); a.href = "/popup-anchor"; a.target = "_blank";
document.body.appendChild(a); a.click();
const f = document.createElement("iframe"); document.body.appendChild(f);
try { new f.contentWindow.SharedWorker("/shared-iframe.js"); } catch (e) {}
try { f.contentWindow.open("http://site.test/popup-iframe"); } catch (e) {}
</script></body></html>"#;

const SW2_JS: &str = r#"fetch("/sw-allowed").catch(() => {});
fetch("/private/sw-denied").catch(() => {});"#;

const SHARED_JS: &str = r#"fetch("/shared-allowed").catch(() => {});
fetch("/private/shared-denied").catch(() => {});"#;

const WORKER_JS: &str = r#"fetch("/private/from-worker").catch(() => {});"#;

const SW_JS: &str = r#"self.addEventListener("install", () => { fetch("/private/from-sw").catch(() => {}); });
fetch("/private/from-sw-start").catch(() => {});"#;

/// Requests one after another to a hostile keep-alive origin, then to the site itself.
const KEEPALIVE_PAGE: &str = r#"<!doctype html><html><head><title>ka</title></head><body><script>
(async () => {
  for (const u of ["http://evil.test/a", "http://evil.test/b", "http://site.test/c", "http://evil.test/d"]) {
    try { await fetch(u, { mode: "no-cors" }); } catch (e) {}
  }
  document.title = "done";
})();
</script></body></html>"#;

/// A hostile origin answering with a proxy challenge.
const CHALLENGE_PAGE: &str = r#"<!doctype html><html><head><title>ch</title></head><body><script>
(async () => {
  try { await fetch("http://evil.test/407", { mode: "no-cors" }); } catch (e) {}
  try { await fetch("http://evil.test/after", { mode: "no-cors" }); } catch (e) {}
  document.title = "done";
})();
</script></body></html>"#;

const APP_JS: &str = r#"document.addEventListener("DOMContentLoaded", () => {
  document.title = "Rendered title";
  let html = "<h1>From JS</h1><p>" + "word ".repeat(150) + "</p>";
  for (let i = 0; i < 8; i++) html += '<a href="/js-' + i + '">link</a>';
  document.getElementById("root").innerHTML = html;
});"#;

/// The test site, at the public address the fake resolver hands out.
async fn site(secret: u16) -> (SocketAddr, Arc<Mutex<Vec<Seen>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&seen);
    tokio::spawn(async move {
        while let Ok((mut s, _)) = listener.accept().await {
            let log = Arc::clone(&log);
            tokio::spawn(async move {
                let Ok(head) = read_head(&mut s, 16 * 1024, Duration::from_secs(5)).await else {
                    return;
                };
                let host = head
                    .header("host")
                    .map(|h| String::from_utf8_lossy(h).into_owned())
                    .unwrap_or_default();
                log.lock().unwrap().push(Seen {
                    path: head.target.clone(),
                    host,
                    authorized: head.header("authorization").is_some(),
                });
                let (status, extra, ctype, body) = match head.target.as_str() {
                    "/" => ("200 OK", String::new(), "text/html", page(secret)),
                    "/app.js" => (
                        "200 OK",
                        String::new(),
                        "text/javascript",
                        APP_JS.to_owned(),
                    ),
                    "/private/x.js" => ("200 OK", String::new(), "text/javascript", String::new()),
                    "/titlespam" => (
                        "200 OK",
                        String::new(),
                        "text/html",
                        TITLE_SPAM_PAGE.to_owned(),
                    ),
                    "/post" => ("200 OK", String::new(), "text/html", POST_PAGE.to_owned()),
                    "/giveup" => (
                        "200 OK",
                        String::new(),
                        "text/html",
                        GIVE_UP_PAGE.to_owned(),
                    ),
                    "/children" => (
                        "200 OK",
                        String::new(),
                        "text/html",
                        CHILDREN_PAGE.to_owned(),
                    ),
                    "/worker.js" => (
                        "200 OK",
                        String::new(),
                        "text/javascript",
                        WORKER_JS.to_owned(),
                    ),
                    "/sw.js" => ("200 OK", String::new(), "text/javascript", SW_JS.to_owned()),
                    "/workers" => (
                        "200 OK",
                        String::new(),
                        "text/html",
                        WORKERS_PAGE.to_owned(),
                    ),
                    "/sw2.js" => (
                        "200 OK",
                        String::new(),
                        "text/javascript",
                        SW2_JS.to_owned(),
                    ),
                    "/shared.js" => (
                        "200 OK",
                        String::new(),
                        "text/javascript",
                        SHARED_JS.to_owned(),
                    ),
                    "/keepalive" => (
                        "200 OK",
                        String::new(),
                        "text/html",
                        KEEPALIVE_PAGE.to_owned(),
                    ),
                    "/challenge" => (
                        "200 OK",
                        String::new(),
                        "text/html",
                        CHALLENGE_PAGE.to_owned(),
                    ),
                    "/r1" => (
                        "302 Found",
                        "Location: /r2\r\n".to_owned(),
                        "text/plain",
                        String::new(),
                    ),
                    "/r2" => (
                        "302 Found",
                        "Location: http://www.site.test/final\r\n".to_owned(),
                        "text/plain",
                        String::new(),
                    ),
                    "/redir-https-internal" => (
                        "302 Found",
                        "Location: https://10.0.0.1/\r\n".to_owned(),
                        "text/plain",
                        String::new(),
                    ),
                    "/redir-internal" | "/doc-internal" => (
                        "302 Found",
                        format!("Location: http://127.0.0.1:{secret}/hit\r\n"),
                        "text/plain",
                        String::new(),
                    ),
                    _ => (
                        "200 OK",
                        String::new(),
                        "text/html",
                        "<html><head><title>Final</title></head><body><h1>Final</h1></body></html>"
                            .to_owned(),
                    ),
                };
                let answer = format!(
                    "HTTP/1.1 {status}\r\n{extra}Content-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = s.write_all(answer.as_bytes()).await;
            });
        }
    });
    (addr, seen)
}

/// Chromium with its DevTools port on loopback, killed when dropped.
struct Browser {
    child: Child,
    port: u16,
    _profile: tempfile_dir::Dir,
}

mod tempfile_dir {
    /// A directory removed when dropped.
    pub struct Dir(pub std::path::PathBuf);
    impl Drop for Dir {
        fn drop(&mut self) {
            // The browser's helper processes may still be writing for a moment after it died.
            for _ in 0..10 {
                if std::fs::remove_dir_all(&self.0).is_ok() || !self.0.exists() {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        }
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

async fn browser(proxy: SocketAddr) -> Option<Browser> {
    let bin = std::env::var("CODOSEO_TEST_CHROMIUM").ok()?;
    let port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("codoseo-render-chromium-{nanos}"));
    std::fs::create_dir_all(&dir).unwrap();
    let child = Command::new(bin)
        .args([
            "--headless=new",
            &format!("--remote-debugging-port={port}"),
            "--remote-debugging-address=127.0.0.1",
            &format!("--user-data-dir={}", dir.display()),
            // The catch-all: whatever a context doesn't proxy itself goes here too.
            &format!("--proxy-server=http://{proxy}"),
            "--proxy-bypass-list=<-loopback>",
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-gpu",
            "--disable-dev-shm-usage",
            "--disable-quic",
            "--dns-prefetch-disable",
            "--force-webrtc-ip-handling-policy=disable_non_proxied_udp",
            "--disable-background-networking",
            "--disable-component-update",
            "--js-flags=--max-old-space-size=256",
            // Service workers need a secure origin; the test site is plain http.
            "--unsafely-treat-insecure-origin-as-secure=http://site.test",
            // Popups open, so the test shows what happens to them without the blocker's help.
            "--disable-popup-blocking",
            "about:blank",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("start chromium");
    let b = Browser {
        child,
        port,
        _profile: tempfile_dir::Dir(dir),
    };
    for _ in 0..100 {
        if let Ok(mut s) = TcpStream::connect(("127.0.0.1", port)).await {
            let _ = s
                .write_all(b"GET /json/version HTTP/1.1\r\nHost: localhost\r\n\r\n")
                .await;
            let mut buf = [0u8; 12];
            if s.read_exact(&mut buf).await.is_ok() && buf.starts_with(b"HTTP/1.1 200") {
                return Some(b);
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("chromium did not open its DevTools port");
}

struct Rig {
    /// The relay, for a second CDP connection.
    base: Url,
    evil_log: Arc<Mutex<Vec<String>>>,
    secret_hits: Arc<Mutex<u32>>,
    seen: Arc<Mutex<Vec<Seen>>>,
    asked: Arc<Mutex<Vec<SocketAddr>>>,
    proxy: SocketAddr,
    keys: Keys,
    cdp: Cdp,
    _browser: Browser,
    _stop: tokio_util::sync::DropGuard,
}

async fn rig() -> Option<Rig> {
    std::env::var("CODOSEO_TEST_CHROMIUM").ok()?;
    let (secret, secret_hits) = secret_server().await;
    let (site_addr, seen) = site(secret).await;
    let (evil_addr, evil_log) = evil_server().await;
    let public: IpAddr = PUBLIC.parse().unwrap();
    let lookup = FakeLookup::default();
    {
        let mut m = lookup.0.lock().unwrap();
        m.insert("site.test".into(), vec![public]);
        m.insert("www.site.test".into(), vec![public]);
        m.insert("evil.test".into(), vec![EVIL.parse().unwrap()]);
        // A public address nothing answers at (the connector refuses it): a dead server.
        m.insert("dead.test".into(), vec!["93.184.215.16".parse().unwrap()]);
        m.insert("rebind.test".into(), vec!["127.0.0.1".parse().unwrap()]);
        m.insert(
            "metadata.test".into(),
            vec!["169.254.169.254".parse().unwrap()],
        );
    }
    let asked = Arc::new(Mutex::new(Vec::new()));
    let keys = Keys::from_secret(SECRET).unwrap();
    let guard = Guard::new(
        GuardConfig::new(
            AddressPolicy::Public,
            Some("https://codoseo.test/"),
            Vec::new(),
        ),
        lookup,
    );
    let proxy = Arc::new(Proxy::new(
        guard,
        keys.clone(),
        ToSite {
            site: site_addr,
            evil: evil_addr,
            asked: Arc::clone(&asked),
        },
        ProxyLimits::default(),
    ));
    let stop = CancellationToken::new();
    let pl = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = pl.local_addr().unwrap();
    let reports = proxy.reports();
    tokio::spawn(proxy.serve(pl, stop.clone()));
    let b = browser(proxy_addr).await?;
    let relay = Arc::new(
        Relay::new(
            keys.clone(),
            format!("127.0.0.1:{}", b.port),
            RelayLimits {
                // Two, for the test that runs two connections to one browser.
                max_cdp_sessions: 2,
                ..RelayLimits::default()
            },
        )
        .with_reports(reports),
    );
    let rl = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let relay_addr = rl.local_addr().unwrap();
    tokio::spawn(relay.serve(rl, stop.clone()));
    let base = Url::parse(&format!("ws://{relay_addr}")).unwrap();
    let cdp = Cdp::connect(&base, &keys.relay_token(), Duration::from_secs(10))
        .await
        .expect("cdp through the relay");
    Some(Rig {
        base: base.clone(),
        evil_log,
        secret_hits,
        seen,
        asked,
        proxy: proxy_addr,
        keys,
        cdp,
        _browser: b,
        _stop: stop.drop_guard(),
    })
}

impl Rig {
    fn options(&self, url: &str, page: &str) -> RenderOptions {
        self.options_keyed(url, page).0
    }

    /// The options and the key the gateway counts the page under.
    fn options_keyed(&self, url: &str, page: &str) -> (RenderOptions, String) {
        let claims = Claims {
            page: page.to_owned(),
            expires: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_secs()
                + 60,
            max_bytes: 15_000_000,
            max_conns: 150,
            port: None,
        };
        let (u, p) = self.keys.sign(&claims);
        let key = codoseo_render::report::key(&claims.page, claims.expires);
        (
            RenderOptions::new(
                Url::parse(url).unwrap(),
                format!("http://{}", self.proxy),
                u,
                p,
            ),
            key,
        )
    }

    fn only_the_site_was_reached(&self) {
        assert_eq!(
            *self.secret_hits.lock().unwrap(),
            0,
            "the loopback server was reached"
        );
        // Only the two public test origins (the site and the hostile one), on port 80.
        let ok = [
            PUBLIC.parse::<IpAddr>().unwrap(),
            EVIL.parse::<IpAddr>().unwrap(),
        ];
        let asked = self.asked.lock().unwrap().clone();
        assert!(
            asked.iter().all(|a| ok.contains(&a.ip()) && a.port() == 80),
            "{asked:?}"
        );
    }
}

#[tokio::test]
#[ignore = "needs Chromium: set CODOSEO_TEST_CHROMIUM"]
async fn a_hostile_page_renders_without_reaching_anything_internal() {
    let Some(rig) = rig().await else { return };
    let mut opts = rig.options("http://site.test/", "hostile");
    opts.site = SiteRequests::new(
        &Access::default(),
        AccessScope::new(&opts.url, false),
        Some(RobotsRules::parse(
            b"User-agent: *\nDisallow: /private/\n",
            "CodoSEObot",
        )),
    );
    let r = render(&rig.cdp, &opts).await.expect("rendered");
    assert!(
        r.html.contains("From JS"),
        "{}",
        &r.html[..r.html.len().min(500)]
    );
    assert!(r.html.contains("<title>Rendered title</title>"));
    assert_eq!(r.stats.robots_blocked, 1, "{:?}", r.stats);
    // Give stray requests (the iframe, the popup, the WebSocket) a moment.
    tokio::time::sleep(Duration::from_secs(1)).await;
    rig.only_the_site_was_reached();
    let seen = rig.seen.lock().unwrap().clone();
    let paths: Vec<&str> = seen.iter().map(|s| s.path.as_str()).collect();
    assert!(
        paths.contains(&"/") && paths.contains(&"/app.js"),
        "{paths:?}"
    );
    assert!(
        !paths.contains(&"/private/x.js"),
        "robots.txt was not kept: {paths:?}"
    );
    assert!(
        !paths.contains(&"/hero.jpg"),
        "images are not fetched: {paths:?}"
    );
    eprintln!("site saw: {paths:?}");
    eprintln!("stats: {:?}", r.stats);
}

/// The item the design left unverified: does `Fetch.requestPaused` fire again on each redirect
/// hop? If it does, the site's credentials are added (or not) hop by hop.
#[tokio::test]
#[ignore = "needs Chromium: set CODOSEO_TEST_CHROMIUM"]
async fn every_redirect_hop_is_paused_and_judged_on_its_own() {
    let Some(rig) = rig().await else { return };
    let mut opts = rig.options("http://site.test/r1", "redirects");
    let access = Access {
        credentials: Credentials {
            basic_auth: Some(BasicAuth {
                username: "staff".into(),
                password: Secret::new("pw"),
            }),
            headers: Vec::new(),
        },
        ignore_robots: false,
        user_agent: None,
    };
    opts.site = SiteRequests::new(&access, AccessScope::new(&opts.url, false), None);
    let r = render(&rig.cdp, &opts).await.expect("rendered");
    assert!(r.html.contains("<h1>Final</h1>"));
    assert!(r.final_url.ends_with("/final"), "{}", r.final_url);
    let seen = rig.seen.lock().unwrap().clone();
    eprintln!("hops: {seen:?}");
    let hop = |p: &str| seen.iter().find(|s| s.path == p).cloned().unwrap();
    assert!(hop("/r1").authorized);
    assert!(
        hop("/r2").authorized,
        "the credential was added on the redirect hop"
    );
    let last = hop("/final");
    assert_eq!(last.host, "www.site.test");
    assert!(last.authorized, "the www twin is in scope");
    // Three pauses for the document: the page and each hop.
    assert!(r.stats.requests >= 3, "{:?}", r.stats);
    rig.only_the_site_was_reached();
}

#[tokio::test]
#[ignore = "needs Chromium: set CODOSEO_TEST_CHROMIUM"]
async fn a_document_redirect_to_an_internal_address_goes_nowhere() {
    let Some(rig) = rig().await else { return };
    let opts = rig.options("http://site.test/doc-internal", "internal");
    let r = render(&rig.cdp, &opts).await;
    eprintln!(
        "outcome: {:?}",
        r.as_ref().map(|r| (&r.final_url, r.html.len()))
    );
    tokio::time::sleep(Duration::from_millis(500)).await;
    rig.only_the_site_was_reached();
}

#[tokio::test]
#[ignore = "needs Chromium: set CODOSEO_TEST_CHROMIUM"]
async fn without_a_credential_the_proxy_lets_nothing_through() {
    let Some(rig) = rig().await else { return };
    let mut opts = rig.options("http://site.test/", "forged");
    opts.proxy_pass = "0".repeat(64);
    let r = render(&rig.cdp, &opts).await;
    eprintln!("outcome: {:?}", r.as_ref().map(|r| r.html.len()));
    assert!(rig.asked.lock().unwrap().is_empty());
    assert!(rig.seen.lock().unwrap().is_empty());
    assert_eq!(*rig.secret_hits.lock().unwrap(), 0);
}

/// https goes through a CONNECT tunnel: the browser authenticates to the proxy, the proxy
/// checks the name and tunnels to the checked address (the stand-in site speaks no TLS, so the
/// page itself fails).
#[tokio::test]
#[ignore = "needs Chromium: set CODOSEO_TEST_CHROMIUM"]
async fn https_is_tunnelled_to_the_checked_address() {
    let Some(rig) = rig().await else { return };
    let opts = rig.options("https://site.test/", "tls");
    let r = render(&rig.cdp, &opts).await;
    eprintln!("outcome: {:?}", r.as_ref().map(|r| r.html.len()));
    let asked = rig.asked.lock().unwrap().clone();
    assert!(
        asked.contains(&format!("{PUBLIC}:443").parse().unwrap()),
        "{asked:?}"
    );
    assert_eq!(*rig.secret_hits.lock().unwrap(), 0);
}

/// Does the browser reuse a proxy connection to a plain-http origin for its next request, and
/// can an origin's 407 obtain the page's proxy credential?
#[tokio::test]
#[ignore = "needs Chromium: set CODOSEO_TEST_CHROMIUM"]
async fn a_hostile_keep_alive_origin_never_sees_another_request() {
    let Some(rig) = rig().await else { return };
    let mut opts = rig.options("http://site.test/keepalive", "keepalive");
    let access = Access {
        credentials: Credentials {
            basic_auth: None,
            headers: vec![codoseo_core::access::CustomHeader {
                name: "X-Site-Secret".into(),
                value: Secret::new("only-for-site"),
            }],
        },
        ignore_robots: false,
        user_agent: None,
    };
    opts.site = SiteRequests::new(&access, AccessScope::new(&opts.url, false), None);
    let r = render(&rig.cdp, &opts).await;
    eprintln!("keepalive outcome: {:?}", r.as_ref().map(|r| r.html.len()));
    tokio::time::sleep(Duration::from_millis(500)).await;
    let log = rig.evil_log.lock().unwrap().clone();
    for (i, conn) in log.iter().enumerate() {
        eprintln!("evil connection {i}:\n{conn}\n---");
    }
    let site_paths: Vec<String> = rig
        .seen
        .lock()
        .unwrap()
        .iter()
        .map(|s| s.path.clone())
        .collect();
    eprintln!("site saw: {site_paths:?}");
    for conn in &log {
        assert_eq!(
            conn.matches("HTTP/1.1\r\n").count(),
            1,
            "one request per connection: {conn}"
        );
        assert!(
            !conn.contains("only-for-site"),
            "a site credential reached the hostile origin"
        );
        assert!(
            !conn.to_ascii_lowercase().contains("proxy-authorization"),
            "{conn}"
        );
    }

    let opts = rig.options("http://site.test/challenge", "challenge");
    let r = render(&rig.cdp, &opts).await;
    eprintln!("challenge outcome: {:?}", r.as_ref().map(|r| r.html.len()));
    tokio::time::sleep(Duration::from_millis(500)).await;
    let log = rig.evil_log.lock().unwrap().clone();
    for (i, conn) in log.iter().enumerate() {
        eprintln!("evil connection {i}:\n{conn}\n---");
        assert!(
            !conn.to_ascii_lowercase().contains("proxy-authorization"),
            "the page credential reached the hostile origin: {conn}"
        );
    }
}

/// Children of the page get the same rules: a worker's, a third-party iframe's and a service
/// worker's requests to robots.txt-disallowed paths never reach the site, a popup never makes a
/// request, and a later navigation to a disallowed path is stopped with the page kept as it was.
#[tokio::test]
#[ignore = "needs Chromium: set CODOSEO_TEST_CHROMIUM"]
async fn children_popups_and_later_navigations_get_the_pages_rules() {
    let Some(rig) = rig().await else { return };
    let mut opts = rig.options("http://site.test/children", "children");
    opts.site = SiteRequests::new(
        &Access::default(),
        AccessScope::new(&opts.url, false),
        Some(RobotsRules::parse(
            b"User-agent: *\nDisallow: /private/\n",
            "CodoSEObot",
        )),
    );
    let r = render(&rig.cdp, &opts).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let paths: Vec<String> = rig
        .seen
        .lock()
        .unwrap()
        .iter()
        .map(|s| s.path.clone())
        .collect();
    eprintln!("site saw: {paths:?}");
    eprintln!("outcome: {:?}", r.as_ref().map(|r| (&r.final_url, r.stats)));
    let evil = rig.evil_log.lock().unwrap().clone();
    eprintln!("evil saw {} connection(s)", evil.len());
    let r = r.expect("rendered");
    assert!(
        r.html.contains("original page"),
        "the page as it was before the navigation"
    );
    assert!(!r.html.contains("<pre"), "not an error page");
    assert!(
        paths.contains(&"/worker.js".to_owned()),
        "the worker ran: {paths:?}"
    );
    for p in &paths {
        assert!(
            !p.starts_with("/private/"),
            "robots.txt was not kept for {p}"
        );
    }
    assert!(
        !paths.contains(&"/popup-target".to_owned()),
        "the popup made a request"
    );
    assert!(r.stats.robots_blocked >= 1, "{:?}", r.stats);
    rig.only_the_site_was_reached();
}

impl Rig {
    async fn second_connection(&self) -> Cdp {
        Cdp::connect(
            &self.base,
            &self.keys.relay_token(),
            Duration::from_secs(10),
        )
        .await
        .expect("a second cdp connection")
    }
}

/// Two CDP connections to one browser: one idle after a render, one rendering; then both
/// rendering at once. Neither may hold the other's new targets paused.
#[tokio::test]
#[ignore = "needs Chromium: set CODOSEO_TEST_CHROMIUM"]
async fn two_connections_never_hold_each_others_pages() {
    let Some(rig) = rig().await else { return };
    let a = &rig.cdp;
    let b = rig.second_connection().await;
    // A renders, then sits idle.
    let r = render(a, &rig.options("http://site.test/", "a1")).await;
    eprintln!("A first: {:?}", r.as_ref().map(|r| r.html.len()));
    assert!(r.is_ok());
    // B renders while A is idle.
    let started = std::time::Instant::now();
    let r = render(&b, &rig.options("http://site.test/children", "b1")).await;
    eprintln!(
        "B while A idle: {:?} in {:?}",
        r.as_ref().map(|r| r.html.len()),
        started.elapsed()
    );
    assert!(r.is_ok(), "{r:?}");
    assert!(started.elapsed() < Duration::from_secs(10));
    // Both at once.
    let started = std::time::Instant::now();
    let oa = rig.options("http://site.test/r1", "a2");
    let ob = rig.options("http://site.test/", "b2");
    let (ra, rb) = tokio::join!(render(a, &oa), render(&b, &ob));
    eprintln!(
        "together: A {:?} B {:?} in {:?}",
        ra.as_ref().map(|r| r.html.len()),
        rb.as_ref().map(|r| r.html.len()),
        started.elapsed()
    );
    assert!(ra.is_ok() && rb.is_ok(), "{ra:?} {rb:?}");
    // And A again, after B.
    let r = render(a, &rig.options("http://site.test/", "a3")).await;
    assert!(r.is_ok(), "{r:?}");
}

/// A page changing its title as fast as it can, rendered on one connection while another
/// renders: the other connection's queue is never flooded (nothing browser-wide is subscribed).
/// The title changes still load the browser process every client shares, past the end of the
/// render: this test records how (see the PR: one render per browser, and a browser watchdog
/// for the deploy step).
#[tokio::test]
#[ignore = "needs Chromium: set CODOSEO_TEST_CHROMIUM"]
async fn a_title_flood_in_one_render_is_no_event_flood_in_another() {
    let Some(rig) = rig().await else { return };
    let b = rig.second_connection().await;
    let oa = rig.options("http://site.test/titlespam", "a-spam");
    let ob = rig.options("http://site.test/", "b-spam");
    let (ra, rb) = tokio::join!(render(&rig.cdp, &oa), render(&b, &ob));
    eprintln!(
        "title flood on A: A {:?} B {:?}",
        ra.as_ref().map(|r| r.html.len()),
        rb.as_ref().map(|r| r.html.len())
    );
    assert!(!matches!(rb, Err(RenderError::Flooded)), "{rb:?}");
    let waited = std::time::Instant::now();
    let back = codoseo_render::cdp::browser_path(
        &rig.base,
        &rig.keys.relay_token(),
        Duration::from_secs(10),
    )
    .await;
    eprintln!(
        "browser answering again within 10 s of the render's end: {:?} ({:?})",
        back.as_ref().map(|_| ()).map_err(|e| e.to_string()),
        waited.elapsed()
    );
}

/// A page posting a 100 KB body: the paused request must not be failed for its size.
#[tokio::test]
#[ignore = "needs Chromium: set CODOSEO_TEST_CHROMIUM"]
async fn a_large_post_body_goes_through() {
    let Some(rig) = rig().await else { return };
    let r = render(&rig.cdp, &rig.options("http://site.test/post", "post")).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let paths: Vec<String> = rig
        .seen
        .lock()
        .unwrap()
        .iter()
        .map(|s| s.path.clone())
        .collect();
    eprintln!(
        "post outcome {:?}; site saw {paths:?}",
        r.as_ref().map(|r| r.stats)
    );
    assert!(paths.contains(&"/echo".to_owned()), "{paths:?}");
}

/// A service worker's requests get the page's rules: its script loads, its allowed fetch
/// reaches the site, its disallowed one never does and is counted. A shared worker can't be
/// made and a popup can't open (the popup blocker is off here), so neither makes a request.
#[tokio::test]
#[ignore = "needs Chromium: set CODOSEO_TEST_CHROMIUM"]
async fn service_and_shared_workers_and_popups_are_policed() {
    let Some(rig) = rig().await else { return };
    let mut opts = rig.options("http://site.test/workers", "workers");
    opts.site = SiteRequests::new(
        &Access::default(),
        AccessScope::new(&opts.url, false),
        Some(RobotsRules::parse(
            b"User-agent: *\nDisallow: /private/\n",
            "CodoSEObot",
        )),
    );
    let r = render(&rig.cdp, &opts).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let paths: Vec<String> = rig
        .seen
        .lock()
        .unwrap()
        .iter()
        .map(|s| s.path.clone())
        .collect();
    eprintln!("site saw: {paths:?}");
    eprintln!("outcome: {:?}", r.as_ref().map(|r| r.stats));
    let r = r.expect("rendered");
    // The service worker is attached through the page: its script and its allowed fetch reach
    // the site, its disallowed fetch is failed (counted in `blocked`).
    for p in ["/sw2.js", "/sw-allowed"] {
        assert!(paths.contains(&p.to_owned()), "{p} missing: {paths:?}");
    }
    for p in &paths {
        assert!(
            !p.starts_with("/private/"),
            "robots.txt was not kept for {p}"
        );
    }
    // Shared workers are no children of the page, so the page can't make one at all.
    assert!(!paths.iter().any(|p| p.starts_with("/shared")), "{paths:?}");
    // Nor can it open a window (the popup blocker is off in this browser).
    assert!(
        !paths.contains(&"/popup-target".to_owned()),
        "the popup made a request"
    );
    assert!(
        !paths.contains(&"/popup-anchor".to_owned()),
        "a popup through a link made a request"
    );
    // Nor through a fresh same-origin frame's own window.
    assert!(
        !paths.contains(&"/shared-iframe.js".to_owned()),
        "{paths:?}"
    );
    assert!(!paths.contains(&"/popup-iframe".to_owned()), "{paths:?}");
    assert!(r.stats.blocked >= 1, "{:?}", r.stats);
}

/// The CDP client's pings keep an otherwise idle session alive through the relay, whose idle
/// limit is 60 seconds.
#[tokio::test]
#[ignore = "needs Chromium: set CODOSEO_TEST_CHROMIUM"]
async fn an_idle_session_lives_on_its_pings() {
    let Some(rig) = rig().await else { return };
    tokio::time::sleep(Duration::from_secs(75)).await;
    let v = rig
        .cdp
        .call(None, "Browser.getVersion", serde_json::json!({}))
        .await;
    eprintln!(
        "after 75 s idle: {:?}",
        v.as_ref().map(|v| v["product"].clone())
    );
    assert!(v.is_ok(), "{v:?}");
}

/// What Chromium answers when the renderer decides a paused request the page has given up on
/// meanwhile (an aborted fetch, a removed iframe), or one it never paused. The renderer must read
/// these as the page's doing, not as the browser being unavailable.
#[tokio::test]
#[ignore = "needs Chromium: set CODOSEO_TEST_CHROMIUM"]
async fn answers_to_requests_the_page_gave_up_on() {
    use serde_json::json;
    let Some(rig) = rig().await else { return };
    let cdp = &rig.cdp;
    let t = cdp
        .call(None, "Target.createTarget", json!({ "url": "about:blank" }))
        .await
        .unwrap();
    let target = t["targetId"].as_str().unwrap().to_owned();
    let a = cdp
        .call(
            None,
            "Target.attachToTarget",
            json!({ "targetId": target, "flatten": true }),
        )
        .await
        .unwrap();
    let session = a["sessionId"].as_str().unwrap().to_owned();
    let s = Some(session.as_str());
    let mut events = cdp.queue();
    cdp.route(s, &events);
    cdp.call(
        s,
        "Fetch.enable",
        json!({ "patterns": [{ "urlPattern": "*", "requestStage": "Request" }] }),
    )
    .await
    .unwrap();
    async fn paused(events: &mut codoseo_render::cdp::Events) -> String {
        loop {
            let ev = tokio::time::timeout(Duration::from_secs(10), events.recv())
                .await
                .expect("a paused request")
                .expect("open");
            if ev.method == "Fetch.requestPaused" {
                return ev.params["requestId"].as_str().unwrap().to_owned();
            }
        }
    }
    let eval = |expr: &str| {
        cdp.call(
            s,
            "Runtime.evaluate",
            json!({ "expression": expr.to_owned() }),
        )
    };
    let mut answers = Vec::new();
    // A fetch, aborted while it is paused.
    eval("window.c = new AbortController(); fetch('http://site.test/slow', { signal: c.signal }).catch(() => {}); 1").await.unwrap();
    let id = paused(&mut events).await;
    eval("c.abort(); 1").await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let r = cdp
        .call(s, "Fetch.continueRequest", json!({ "requestId": id }))
        .await;
    answers.push((
        "continue an aborted fetch",
        r.map(|_| ()).map_err(|e| e.to_string()),
    ));
    // An iframe, removed while its document is paused.
    eval("window.f = document.createElement('iframe'); f.src = 'http://site.test/frame'; document.body.appendChild(f); 1").await.unwrap();
    let id = paused(&mut events).await;
    eval("f.remove(); 1").await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let r = cdp
        .call(
            s,
            "Fetch.failRequest",
            json!({ "requestId": id, "errorReason": "BlockedByClient" }),
        )
        .await;
    answers.push((
        "fail a removed iframe's document",
        r.map(|_| ()).map_err(|e| e.to_string()),
    ));
    // Ids never paused, for each command the renderer answers with.
    for (m, extra) in [
        ("Fetch.continueRequest", json!({})),
        ("Fetch.failRequest", json!({ "errorReason": "Aborted" })),
        (
            "Fetch.continueWithAuth",
            json!({ "authChallengeResponse": { "response": "CancelAuth" } }),
        ),
    ] {
        let mut p = extra;
        p["requestId"] = json!("interception-job-999.0");
        let r = cdp.call(s, m, p).await;
        answers.push((m, r.map(|_| ()).map_err(|e| e.to_string())));
    }
    // A session that is gone.
    let r = cdp
        .call(
            Some("0123456789ABCDEF0123456789ABCDEF"),
            "Fetch.continueRequest",
            json!({ "requestId": "x" }),
        )
        .await;
    answers.push((
        "a session that is gone",
        r.map(|_| ()).map_err(|e| e.to_string()),
    ));
    for (what, r) in &answers {
        eprintln!("{what}: {r:?}");
    }
    let _ = cdp
        .call(None, "Target.closeTarget", json!({ "targetId": target }))
        .await;
    // Each one is the browser refusing the command with one of the two texts the renderer
    // reads as the page's doing, never the connection failing.
    for (what, r) in &answers {
        let e = r.as_ref().expect_err(what);
        assert!(
            e.ends_with("Invalid InterceptionId.")
                || e.ends_with("Session with given id not found."),
            "{what}: {e}"
        );
    }
    assert!(!cdp.is_closed());
}

/// A page that aborts its fetches and removes its iframes while they are paused still renders.
#[tokio::test]
#[ignore = "needs Chromium: set CODOSEO_TEST_CHROMIUM"]
async fn a_page_giving_up_on_its_requests_still_renders() {
    let Some(rig) = rig().await else { return };
    for i in 0..3 {
        let r = render(
            &rig.cdp,
            &rig.options("http://site.test/giveup", &format!("giveup{i}")),
        )
        .await;
        eprintln!(
            "give-up page, run {i}: {:?}",
            r.as_ref().map(|r| r.stats).map_err(|e| e.to_string())
        );
        let r = r.expect("rendered");
        assert!(r.html.contains("Gave up"));
    }
}

/// Chromium reports every refused CONNECT the same way (`ERR_TUNNEL_CONNECTION_FAILED`): a
/// navigation redirected to a private https address, one straight to an address that resolves to
/// loopback, and one to a dead server. The gateway's page report, read through the relay as the
/// worker reads it, tells them apart.
#[tokio::test]
#[ignore = "needs Chromium: set CODOSEO_TEST_CHROMIUM"]
async fn the_gateway_says_why_a_tunnel_failed() {
    let Some(rig) = rig().await else { return };
    let token = rig.keys.relay_token();
    for (url, page, want) in [
        (
            "http://site.test/redir-https-internal",
            "t-redirect",
            "refused",
        ),
        ("https://rebind.test/", "t-rebind", "refused"),
        ("https://dead.test/", "t-dead", "unreachable"),
    ] {
        let (opts, key) = rig.options_keyed(url, page);
        let r = render(&rig.cdp, &opts).await;
        let report =
            codoseo_render::cdp::page_report(&rig.base, &token, &key, Duration::from_secs(3))
                .await
                .expect("the relay answers the report");
        eprintln!(
            "{url}: {:?}; gateway saw {report:?}",
            r.as_ref().map(|r| r.stats)
        );
        match r {
            Err(RenderError::Navigation(text)) => {
                assert!(
                    text.contains("ERR_TUNNEL_CONNECTION_FAILED"),
                    "{url}: {text}"
                )
            }
            other => panic!("{url}: {other:?}"),
        }
        let n = match want {
            "refused" => report.refused,
            _ => report.unreachable + report.timed_out,
        };
        assert!(n >= 1, "{url}: {report:?}");
        assert_eq!(report.busy, 0);
    }
    // A page nothing happened to reads as all zero; a forged key is refused.
    let none = codoseo_render::cdp::page_report(
        &rig.base,
        &token,
        "nothing-1-0.1",
        Duration::from_secs(3),
    )
    .await
    .unwrap();
    assert_eq!(none, codoseo_render::report::PageReport::default());
    assert!(
        codoseo_render::cdp::page_report(
            &rig.base,
            "wrong",
            "nothing-1-0.1",
            Duration::from_secs(3)
        )
        .await
        .is_err()
    );
    // Nothing internal was asked for: only public addresses ever reach the connector.
    let asked = rig.asked.lock().unwrap().clone();
    assert!(
        asked.iter().all(|a| match a.ip() {
            IpAddr::V4(v4) => !v4.is_private() && !v4.is_loopback(),
            IpAddr::V6(_) => false,
        }),
        "{asked:?}"
    );
    assert_eq!(*rig.secret_hits.lock().unwrap(), 0);
}
