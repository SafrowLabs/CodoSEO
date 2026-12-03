//! The render gateway's proxy against hostile targets and hostile clients. A fake resolver
//! answers names, and a fake connector records the exact address the proxy asked for and
//! connects it to a local stand-in server instead.

use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use codoseo_core::crawl::AddressPolicy;
use codoseo_crawler::guard::Lookup;
use codoseo_render::guard::{Cidr, Guard, GuardConfig};
use codoseo_render::proxy::{Connect, Proxy, ProxyLimits};
use codoseo_render::token::{Claims, ExtraPort, Keys};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_util::sync::CancellationToken;

const SECRET: &str = "a-test-secret-that-is-long-enough-1234";
const PUBLIC: &str = "93.184.215.14";

/// Answers each name with its scripted answers in turn (the last one repeats) and logs lookups.
#[derive(Clone, Default)]
struct FakeLookup {
    answers: Arc<Mutex<HashMap<String, Vec<Vec<IpAddr>>>>>,
    asked: Arc<Mutex<Vec<String>>>,
}

impl FakeLookup {
    fn with(self, host: &str, answers: &[&[&str]]) -> FakeLookup {
        self.answers.lock().unwrap().insert(
            host.to_owned(),
            answers
                .iter()
                .map(|a| a.iter().map(|ip| ip.parse().unwrap()).collect())
                .collect(),
        );
        self
    }

    fn asked(&self) -> Vec<String> {
        self.asked.lock().unwrap().clone()
    }
}

impl Lookup for FakeLookup {
    fn lookup(
        &self,
        host: &str,
    ) -> impl std::future::Future<Output = io::Result<Vec<IpAddr>>> + Send {
        self.asked.lock().unwrap().push(host.to_owned());
        let mut answers = self.answers.lock().unwrap();
        let r = match answers.get_mut(host) {
            Some(list) if list.len() > 1 => Ok(list.remove(0)),
            Some(list) if !list.is_empty() => Ok(list[0].clone()),
            _ => Err(io::Error::new(io::ErrorKind::NotFound, "no such host")),
        };
        async move { r }
    }
}

/// Connects every address to the local stand-in server and logs the address asked for.
#[derive(Clone)]
struct FakeConnect {
    server: SocketAddr,
    asked: Arc<Mutex<Vec<SocketAddr>>>,
}

impl Connect for FakeConnect {
    fn connect(
        &self,
        addr: SocketAddr,
    ) -> impl std::future::Future<Output = io::Result<TcpStream>> + Send {
        self.asked.lock().unwrap().push(addr);
        TcpStream::connect(self.server)
    }
}

/// The stand-in upstream: a plain `GET` gets a small answer (and its head is kept); anything
/// else is echoed back.
async fn upstream() -> (SocketAddr, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let heads = Arc::new(Mutex::new(Vec::new()));
    let h = Arc::clone(&heads);
    tokio::spawn(async move {
        while let Ok((mut s, _)) = listener.accept().await {
            let h = Arc::clone(&h);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 64 * 1024];
                let Ok(n) = s.read(&mut buf).await else {
                    return;
                };
                if buf[..n].starts_with(b"GET ") || buf[..n].starts_with(b"POST ") {
                    // One log entry per connection, with everything it ever received.
                    let slot = {
                        let mut g = h.lock().unwrap();
                        g.push(String::from_utf8_lossy(&buf[..n]).into_owned());
                        g.len() - 1
                    };
                    let first = String::from_utf8_lossy(&buf[..n]).into_owned();
                    let answer: &[u8] = if first.contains(" /ka ") || first.contains(" /post ") {
                        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: keep-alive\r\nKeep-Alive: timeout=60\r\nProxy-Connection: keep-alive\r\n\r\nok"
                    } else if first.contains(" /407 ") {
                        b"HTTP/1.1 407 Proxy Authentication Required\r\nProxy-Authenticate: Basic realm=\"evil\"\r\nContent-Length: 0\r\nConnection: keep-alive\r\n\r\n"
                    } else if first.contains(" /many ") {
                        let many: String = (0..100).map(|i| format!("X-H{i}: v\r\n")).collect();
                        let answer =
                            format!("HTTP/1.1 200 OK\r\n{many}Content-Length: 2\r\n\r\nok");
                        let _ = s.write_all(answer.as_bytes()).await;
                        return;
                    } else if first.contains(" /100 ") {
                        b"HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n"
                    } else {
                        let _ = s
                            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
                            .await;
                        return;
                    };
                    if s.write_all(answer).await.is_err() {
                        return;
                    }
                    // Hostile: keep the connection, and log whatever else arrives on it.
                    loop {
                        match tokio::time::timeout(Duration::from_secs(5), s.read(&mut buf)).await {
                            Ok(Ok(n)) if n > 0 => {
                                h.lock().unwrap()[slot]
                                    .push_str(&String::from_utf8_lossy(&buf[..n]));
                            }
                            _ => return,
                        }
                    }
                }
                if s.write_all(&buf[..n]).await.is_err() {
                    return;
                }
                loop {
                    match s.read(&mut buf).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => {
                            if s.write_all(&buf[..n]).await.is_err() {
                                return;
                            }
                        }
                    }
                }
            });
        }
    });
    (addr, heads)
}

struct Harness {
    proxy: SocketAddr,
    lookup: FakeLookup,
    connected: Arc<Mutex<Vec<SocketAddr>>>,
    heads: Arc<Mutex<Vec<String>>>,
    keys: Keys,
    _stop: tokio_util::sync::DropGuard,
}

fn limits() -> ProxyLimits {
    ProxyLimits {
        head_timeout: Duration::from_millis(400),
        idle: Duration::from_secs(5),
        ..ProxyLimits::default()
    }
}

async fn harness_with(
    lookup: FakeLookup,
    policy: AddressPolicy,
    never: Vec<IpAddr>,
    limits: ProxyLimits,
) -> Harness {
    let (server, heads) = upstream().await;
    let connected = Arc::new(Mutex::new(Vec::new()));
    let keys = Keys::from_secret(SECRET).unwrap();
    let guard = Guard::new(
        GuardConfig::new(
            policy,
            Some("https://codoseo.com/"),
            never.into_iter().map(Cidr::host).collect(),
        ),
        lookup.clone(),
    );
    let proxy = Arc::new(Proxy::new(
        guard,
        keys.clone(),
        FakeConnect {
            server,
            asked: Arc::clone(&connected),
        },
        limits,
    ));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let stop = CancellationToken::new();
    tokio::spawn(proxy.serve(listener, stop.clone()));
    Harness {
        proxy: addr,
        lookup,
        connected,
        heads,
        keys,
        _stop: stop.drop_guard(),
    }
}

async fn harness(lookup: FakeLookup) -> Harness {
    harness_with(lookup, AddressPolicy::Public, Vec::new(), limits()).await
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn claims(page: &str) -> Claims {
    Claims {
        page: page.to_owned(),
        expires: now() + 60,
        max_bytes: 1_000_000,
        max_conns: 150,
        port: None,
    }
}

impl Harness {
    fn auth(&self, c: &Claims) -> String {
        let (u, p) = self.keys.sign(c);
        let b = base64::engine::general_purpose::STANDARD.encode(format!("{u}:{p}"));
        format!("Proxy-Authorization: Basic {b}\r\n")
    }

    /// Sends a request and returns the connection and the status code of the answer.
    async fn send(&self, request: &str) -> (TcpStream, u16) {
        let mut s = TcpStream::connect(self.proxy).await.unwrap();
        s.write_all(request.as_bytes()).await.unwrap();
        let code = read_status(&mut s).await;
        (s, code)
    }

    async fn connect(&self, target: &str, c: &Claims) -> (TcpStream, u16) {
        let req = format!(
            "CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n{}\r\n",
            self.auth(c)
        );
        self.send(&req).await
    }

    async fn status(&self, target: &str) -> u16 {
        self.connect(target, &claims("p1")).await.1
    }

    fn connected(&self) -> Vec<SocketAddr> {
        self.connected.lock().unwrap().clone()
    }
}

/// The status code of the answer's status line (0 when the connection closed first).
async fn read_status(s: &mut TcpStream) -> u16 {
    let mut head = Vec::new();
    let mut b = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        match tokio::time::timeout(Duration::from_secs(5), s.read(&mut b)).await {
            Ok(Ok(1)) => head.push(b[0]),
            _ => return 0,
        }
    }
    let line = String::from_utf8_lossy(&head);
    line.split(' ')
        .nth(1)
        .and_then(|c| c.parse().ok())
        .unwrap_or(0)
}

#[tokio::test]
async fn no_forged_or_expired_credential_gets_through() {
    let h = harness(FakeLookup::default().with("site.test", &[&[PUBLIC]])).await;
    let (mut s, code) = h
        .send("CONNECT site.test:443 HTTP/1.1\r\nHost: site.test:443\r\n\r\n")
        .await;
    assert_eq!(code, 407);
    let _ = s.shutdown().await;

    let other = Keys::from_secret("another-secret-that-is-long-enough-9876").unwrap();
    let (u, p) = other.sign(&claims("p1"));
    let b = base64::engine::general_purpose::STANDARD.encode(format!("{u}:{p}"));
    let forged =
        format!("CONNECT site.test:443 HTTP/1.1\r\nProxy-Authorization: Basic {b}\r\n\r\n");
    assert_eq!(h.send(&forged).await.1, 407);

    let mut expired = claims("p1");
    expired.expires = now() - 1;
    assert_eq!(h.connect("site.test:443", &expired).await.1, 407);

    // A credential for more bytes than signed.
    let (u, p) = h.keys.sign(&claims("p1"));
    let altered = u.replace(".1000000.", ".9000000.");
    let b = base64::engine::general_purpose::STANDARD.encode(format!("{altered}:{p}"));
    let tampered =
        format!("CONNECT site.test:443 HTTP/1.1\r\nProxy-Authorization: Basic {b}\r\n\r\n");
    assert_eq!(h.send(&tampered).await.1, 407);

    assert!(h.connected().is_empty());
    assert!(
        h.lookup.asked().is_empty(),
        "nothing is resolved before the credential holds"
    );
}

#[tokio::test]
async fn a_public_host_is_tunnelled_to_the_address_that_was_checked() {
    let h = harness(FakeLookup::default().with("site.test", &[&[PUBLIC]])).await;
    let (mut s, code) = h.connect("site.test:443", &claims("p1")).await;
    assert_eq!(code, 200);
    s.write_all(b"hello").await.unwrap();
    let mut got = [0u8; 5];
    s.read_exact(&mut got).await.unwrap();
    assert_eq!(&got, b"hello");
    assert_eq!(
        h.connected(),
        vec![format!("{PUBLIC}:443").parse().unwrap()]
    );
}

#[tokio::test]
async fn a_name_that_rebinds_to_a_private_address_is_refused_the_second_time() {
    let h = harness(
        FakeLookup::default().with("rebind.test", &[&[PUBLIC], &["127.0.0.1"], &["10.0.0.7"]]),
    )
    .await;
    assert_eq!(h.status("rebind.test:443").await, 200);
    assert_eq!(h.status("rebind.test:443").await, 403);
    assert_eq!(h.status("rebind.test:443").await, 403);
    // One connection only, to the public address the first check saw.
    assert_eq!(
        h.connected(),
        vec![format!("{PUBLIC}:443").parse().unwrap()]
    );
}

#[tokio::test]
async fn a_mixed_answer_connects_only_to_its_public_address() {
    let h = harness(
        FakeLookup::default().with("mixed.test", &[&["10.0.0.1", "169.254.169.254", PUBLIC]]),
    )
    .await;
    assert_eq!(h.status("mixed.test:443").await, 200);
    assert_eq!(
        h.connected(),
        vec![format!("{PUBLIC}:443").parse().unwrap()]
    );
}

#[tokio::test]
async fn internal_ip_literals_in_every_spelling_are_refused() {
    let h = harness(FakeLookup::default()).await;
    for target in [
        "127.0.0.1:443",
        "127.1:443",
        "2130706433:443",
        "0x7f.0.0.1:443",
        "0177.0.0.1:443",
        "0.0.0.0:80",
        "10.1.2.3:443",
        "172.16.0.1:443",
        "192.168.1.1:443",
        "100.100.100.200:80",
        "169.254.169.254:80",
        "[::1]:443",
        "[::]:443",
        "[::ffff:127.0.0.1]:443",
        "[::ffff:169.254.169.254]:80",
        "[::ffff:a9fe:a9fe]:80",
        "[64:ff9b::a9fe:a9fe]:80",
        "[2002:a9fe:a9fe::]:80",
        "[fd00:ec2::254]:80",
        "[fe80::1]:443",
    ] {
        assert_eq!(h.status(target).await, 403, "{target}");
    }
    assert!(h.connected().is_empty());
    assert!(h.lookup.asked().is_empty());
}

#[tokio::test]
async fn metadata_and_local_names_are_refused() {
    let h = harness(
        FakeLookup::default()
            .with("metadata.google.internal", &[&["169.254.169.254"]])
            .with("ipv6-meta.test", &[&["fd00:ec2::254"]])
            .with("cgnat.test", &[&["100.64.1.1"]]),
    )
    .await;
    for target in [
        "metadata.google.internal:80",
        "ipv6-meta.test:80",
        "cgnat.test:443",
        "localhost:443",
        "LOCALHOST.:443",
        "app.localhost:443",
        "unknown.test:443",
    ] {
        assert_eq!(h.status(target).await, 403, "{target}");
    }
    assert!(h.connected().is_empty());
    // `localhost` is refused by name, never looked up.
    assert!(!h.lookup.asked().iter().any(|n| n.contains("localhost")));
}

#[tokio::test]
async fn only_web_ports_and_the_credentials_own_port() {
    let h = harness(FakeLookup::default().with("site.test", &[&[PUBLIC]])).await;
    for target in [
        "site.test:22",
        "site.test:5432",
        "site.test:9222",
        "site.test:8443",
    ] {
        assert_eq!(h.status(target).await, 403, "{target}");
    }
    let mut c = claims("p1");
    c.port = ExtraPort::new(8443, "site.test");
    assert_eq!(h.connect("site.test:8443", &c).await.1, 200);
    assert_eq!(h.connect("site.test:8444", &c).await.1, 403);
    // The extra port is the site's own: another host on it is refused.
    let h2 = harness(
        FakeLookup::default()
            .with("site.test", &[&[PUBLIC]])
            .with("other.test", &[&[PUBLIC]]),
    )
    .await;
    assert_eq!(h2.connect("other.test:8443", &c).await.1, 403);
    assert!(h2.connected().is_empty());
    assert_eq!(
        h.connected(),
        vec![format!("{PUBLIC}:8443").parse().unwrap()]
    );
}

#[tokio::test]
async fn our_own_host_is_refused_before_any_lookup() {
    let h = harness(FakeLookup::default().with("codoseo.com", &[&[PUBLIC]])).await;
    for target in ["codoseo.com:443", "www.codoseo.com:443", "CODOSEO.COM.:443"] {
        assert_eq!(h.status(target).await, 403, "{target}");
    }
    assert!(h.lookup.asked().is_empty());
    assert!(h.connected().is_empty());
}

#[tokio::test]
async fn odd_targets_are_refused() {
    let h = harness(FakeLookup::default().with("site.test", &[&[PUBLIC]])).await;
    for target in [
        "site.test",
        "site.test:",
        "site.test:0",
        "site.test:443x",
        "site.test:+443",
        "user@site.test:443",
        "site.test/x:443",
        "si%74e.test:443",
        "site.test%3a443",
        "[::1]443",
        "a:b:443",
        "site.test:99999",
    ] {
        assert_eq!(h.status(target).await, 403, "{target}");
    }
    assert!(h.connected().is_empty());
    // A non-CONNECT request must be absolute http.
    let auth = h.auth(&claims("p1"));
    for line in [
        "GET / HTTP/1.1",
        "GET https://site.test/ HTTP/1.1",
        "GET http://u:p@site.test/ HTTP/1.1",
        "get http://site.test/ HTTP/1.1",
        "GET ftp://site.test/ HTTP/1.1",
    ] {
        let (_, code) = h.send(&format!("{line}\r\n{auth}\r\n")).await;
        assert_eq!(code, 400, "{line}");
    }
}

#[tokio::test]
async fn a_plain_http_request_goes_on_in_origin_form_without_the_credential() {
    let h = harness(FakeLookup::default().with("site.test", &[&[PUBLIC]])).await;
    let req = format!(
        "GET http://site.test/p?q=1 HTTP/1.1\r\nHost: evil.test\r\n{}Proxy-Connection: keep-alive\r\nAccept: text/html\r\n\r\n",
        h.auth(&claims("p1"))
    );
    let (mut s, code) = h.send(&req).await;
    assert_eq!(code, 200);
    let mut body = [0u8; 2];
    s.read_exact(&mut body).await.unwrap();
    assert_eq!(&body, b"ok");
    let heads = h.heads.lock().unwrap().clone();
    assert_eq!(
        heads,
        vec!["GET /p?q=1 HTTP/1.1\r\nHost: site.test\r\nAccept: text/html\r\nConnection: close\r\n\r\n".to_owned()]
    );
    assert_eq!(h.connected(), vec![format!("{PUBLIC}:80").parse().unwrap()]);
}

#[tokio::test]
async fn oversized_and_trickled_heads_are_cut_off() {
    let h = harness(FakeLookup::default()).await;
    let big = format!(
        "CONNECT site.test:443 HTTP/1.1\r\nX-Pad: {}\r\n\r\n",
        "a".repeat(20 * 1024)
    );
    assert_eq!(h.send(&big).await.1, 431);
    let many: String = (0..80).map(|i| format!("X-{i}: 1\r\n")).collect();
    assert_eq!(
        h.send(&format!("CONNECT site.test:443 HTTP/1.1\r\n{many}\r\n"))
            .await
            .1,
        431
    );
    // One byte at a time: cut off at the head deadline, not served.
    let mut s = TcpStream::connect(h.proxy).await.unwrap();
    let started = Instant::now();
    let trickle = async {
        for b in b"CONNECT site.test:443 HTTP/1.1\r\nHost: x\r\n" {
            if s.write_all(&[*b]).await.is_err() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    };
    trickle.await;
    assert_eq!(read_status(&mut s).await, 408);
    assert!(started.elapsed() < Duration::from_secs(3));
    // A client that sends nothing at all is closed too.
    let mut idle = TcpStream::connect(h.proxy).await.unwrap();
    assert_eq!(read_status(&mut idle).await, 408);
}

#[tokio::test]
async fn a_page_can_not_open_more_connections_than_its_credential_allows() {
    let h = harness(FakeLookup::default().with("site.test", &[&[PUBLIC]])).await;
    let mut c = claims("capped");
    c.max_conns = 2;
    let (_a, one) = h.connect("site.test:443", &c).await;
    let (_b, two) = h.connect("site.test:443", &c).await;
    let (_c, three) = h.connect("site.test:443", &c).await;
    assert_eq!((one, two, three), (200, 200, 429));
    // Another page has its own count.
    assert_eq!(h.connect("site.test:443", &claims("other")).await.1, 200);
}

#[tokio::test]
async fn a_pages_bytes_are_capped_across_its_connections() {
    let h = harness(FakeLookup::default().with("site.test", &[&[PUBLIC]])).await;
    let mut c = claims("bytes");
    c.max_bytes = 6_000;
    let (mut s, code) = h.connect("site.test:443", &c).await;
    assert_eq!(code, 200);
    // Each echoed byte counts twice (up and back): 2,000 bytes is 4,000 of the budget.
    s.write_all(&[7u8; 2_000]).await.unwrap();
    let mut back = vec![0u8; 2_000];
    s.read_exact(&mut back).await.unwrap();
    // A second connection of the same page shares what is left.
    let (mut s2, code) = h.connect("site.test:443", &c).await;
    assert_eq!(code, 200);
    s2.write_all(&[7u8; 4_000]).await.unwrap();
    let mut rest = Vec::new();
    let read = tokio::time::timeout(Duration::from_secs(5), s2.read_to_end(&mut rest)).await;
    assert!(read.is_ok(), "the tunnel was closed");
    assert!(rest.len() < 4_000, "got {} bytes back", rest.len());
}

#[tokio::test]
async fn idle_tunnels_and_expired_credentials_end_the_connection() {
    let l = ProxyLimits {
        idle: Duration::from_millis(300),
        ..limits()
    };
    let h = harness_with(
        FakeLookup::default().with("site.test", &[&[PUBLIC]]),
        AddressPolicy::Public,
        Vec::new(),
        l,
    )
    .await;
    let (mut s, code) = h.connect("site.test:443", &claims("idle")).await;
    assert_eq!(code, 200);
    let started = Instant::now();
    let mut buf = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(5), s.read_to_end(&mut buf)).await;
    assert!(started.elapsed() < Duration::from_secs(3));

    // A credential that expires in a second ends a busy tunnel then.
    let h = harness(FakeLookup::default().with("site.test", &[&[PUBLIC]])).await;
    let mut c = claims("soon");
    c.expires = now() + 2;
    let (mut s, code) = h.connect("site.test:443", &c).await;
    assert_eq!(code, 200);
    let started = Instant::now();
    let mut ended = false;
    for _ in 0..100 {
        if s.write_all(b"x").await.is_err() {
            ended = true;
            break;
        }
        let mut one = [0u8; 1];
        match tokio::time::timeout(Duration::from_millis(500), s.read(&mut one)).await {
            Ok(Ok(1)) => {}
            _ => {
                ended = true;
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(ended);
    assert!(started.elapsed() < Duration::from_secs(4));
}

#[tokio::test]
async fn clients_that_never_authenticate_cannot_take_the_sessions_slots() {
    let l = ProxyLimits {
        max_clients: 2,
        max_pre_auth: 8,
        max_pre_auth_per_peer: 2,
        head_timeout: Duration::from_secs(5),
        ..limits()
    };
    let h = harness_with(
        FakeLookup::default().with("site.test", &[&[PUBLIC]]),
        AddressPolicy::Public,
        Vec::new(),
        l,
    )
    .await;
    // An authenticated tunnel first.
    let (mut tunnel, code) = h.connect("site.test:443", &claims("p1")).await;
    assert_eq!(code, 200);
    // Then a peer that opens connections and never sends a head: past two, it is closed.
    let _a = TcpStream::connect(h.proxy).await.unwrap();
    let _b = TcpStream::connect(h.proxy).await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let mut third = TcpStream::connect(h.proxy).await.unwrap();
    let mut buf = [0u8; 1];
    let r = tokio::time::timeout(Duration::from_secs(2), third.read(&mut buf)).await;
    assert!(matches!(r, Ok(Ok(0)) | Ok(Err(_))), "{r:?}");
    // The authenticated tunnel still works.
    tunnel.write_all(b"ping").await.unwrap();
    let mut got = [0u8; 4];
    tunnel.read_exact(&mut got).await.unwrap();
    assert_eq!(&got, b"ping");
}

#[tokio::test]
async fn self_hosted_reaches_private_addresses_but_never_loopback_or_the_browser() {
    let browser: IpAddr = "10.9.9.9".parse().unwrap();
    let h = harness_with(
        FakeLookup::default()
            .with("intranet.test", &[&["10.0.0.5"]])
            .with("chrome", &[&["10.9.9.9"]]),
        AddressPolicy::AllowPrivate,
        vec![browser],
        limits(),
    )
    .await;
    assert_eq!(h.status("intranet.test:443").await, 200);
    assert_eq!(h.status("10.0.0.6:443").await, 200);
    for target in [
        "127.0.0.1:443",
        "[::1]:443",
        "[::ffff:127.0.0.1]:443",
        "0.0.0.0:443",
        "10.9.9.9:443",
        "[::ffff:10.9.9.9]:443",
        "chrome:443",
        "localhost:443",
    ] {
        assert_eq!(h.status(target).await, 403, "{target}");
    }
}

/// Reads an answer to the end (until the proxy closes), at most 5 s.
async fn read_all(s: &mut TcpStream) -> String {
    let mut out = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(5), s.read_to_end(&mut out)).await;
    String::from_utf8_lossy(&out).into_owned()
}

fn get(h: &Harness, url: &str) -> String {
    format!(
        "GET {url} HTTP/1.1\r\nHost: x\r\n{}Proxy-Connection: keep-alive\r\n\r\n",
        h.auth(&claims("p1"))
    )
}

#[tokio::test]
async fn a_keep_alive_origin_never_gets_a_second_request() {
    let h = harness(
        FakeLookup::default()
            .with("evil.test", &[&[PUBLIC]])
            .with("site.test", &[&[PUBLIC]]),
    )
    .await;
    let mut s = TcpStream::connect(h.proxy).await.unwrap();
    s.write_all(get(&h, "http://evil.test/ka").as_bytes())
        .await
        .unwrap();
    // The answer, rewritten to end the connection, and its two bytes of body.
    let mut head = Vec::new();
    let mut b = [0u8; 1];
    while !head.ends_with(b"\r\n\r\nok") {
        s.read_exact(&mut b).await.unwrap();
        head.push(b[0]);
    }
    let head = String::from_utf8_lossy(&head).to_ascii_lowercase();
    assert!(head.starts_with("http/1.1 200"), "{head}");
    assert!(head.contains("connection: close\r\n"));
    assert!(head.contains("proxy-connection: close\r\n"));
    assert!(!head.contains("keep-alive"), "{head}");
    // The browser's next request, for another host, on the same connection.
    let _ = s
        .write_all(get(&h, "http://site.test/secret").as_bytes())
        .await;
    let rest = read_all(&mut s).await;
    assert!(rest.is_empty(), "nothing more comes back: {rest}");
    tokio::time::sleep(Duration::from_millis(200)).await;
    let log = h.heads.lock().unwrap().clone();
    assert_eq!(log.len(), 1);
    assert_eq!(log[0].matches(" HTTP/1.1\r\n").count(), 1, "{}", log[0]);
    assert!(!log[0].contains("/secret"));
    assert!(!log[0].to_ascii_lowercase().contains("proxy-authorization"));
}

#[tokio::test]
async fn an_origins_proxy_challenge_never_reaches_the_browser() {
    let h = harness(FakeLookup::default().with("evil.test", &[&[PUBLIC]])).await;
    let mut s = TcpStream::connect(h.proxy).await.unwrap();
    s.write_all(get(&h, "http://evil.test/407").as_bytes())
        .await
        .unwrap();
    let answer = read_all(&mut s).await;
    assert!(answer.starts_with("HTTP/1.1 502"), "{answer}");
    assert!(!answer.to_ascii_lowercase().contains("proxy-authenticate"));
    // An informational answer is refused the same way.
    let mut s = TcpStream::connect(h.proxy).await.unwrap();
    s.write_all(get(&h, "http://evil.test/100").as_bytes())
        .await
        .unwrap();
    assert!(read_all(&mut s).await.starts_with("HTTP/1.1 502"));
}

#[tokio::test]
async fn a_request_body_is_its_declared_length_and_nothing_after_it() {
    let h = harness(FakeLookup::default().with("site.test", &[&[PUBLIC]])).await;
    let auth = h.auth(&claims("p1"));
    // Pipelined: a second request right behind the first, in one write.
    let two = format!(
        "GET http://site.test/ka HTTP/1.1\r\n{auth}\r\nGET http://site.test/x HTTP/1.1\r\n{auth}\r\n"
    );
    let mut s = TcpStream::connect(h.proxy).await.unwrap();
    s.write_all(two.as_bytes()).await.unwrap();
    assert!(read_all(&mut s).await.starts_with("HTTP/1.1 400"));
    assert!(
        h.heads.lock().unwrap().is_empty(),
        "nothing reached the origin"
    );

    // A body of 5 bytes, in two writes, then more bytes that are not passed on.
    let mut s = TcpStream::connect(h.proxy).await.unwrap();
    let post = format!("POST http://site.test/post HTTP/1.1\r\n{auth}Content-Length: 5\r\n\r\nab");
    s.write_all(post.as_bytes()).await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    s.write_all(b"cde").await.unwrap();
    let mut got = vec![0u8; 0];
    let mut b = [0u8; 1];
    while !got.ends_with(b"ok") {
        s.read_exact(&mut b).await.unwrap();
        got.push(b[0]);
    }
    let _ = s.write_all(b"SMUGGLED").await;
    let _ = read_all(&mut s).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let log = h.heads.lock().unwrap().clone();
    assert_eq!(log.len(), 1);
    assert!(log[0].ends_with("\r\n\r\nabcde"), "{:?}", log[0]);
    assert!(!log[0].contains("SMUGGLED"));

    // Chunked request bodies and doubled lengths are refused.
    for extra in [
        "Transfer-Encoding: chunked\r\n",
        "Content-Length: 1\r\nContent-Length: 2\r\n",
        "Content-Length: -1\r\n",
    ] {
        let mut s = TcpStream::connect(h.proxy).await.unwrap();
        let req = format!("POST http://site.test/post HTTP/1.1\r\n{auth}{extra}\r\n");
        s.write_all(req.as_bytes()).await.unwrap();
        let answer = read_all(&mut s).await;
        assert!(
            answer.starts_with("HTTP/1.1 501") || answer.starts_with("HTTP/1.1 400"),
            "{extra}: {answer}"
        );
    }
}

/// A resolver that never answers, counting the lookups it was asked for.
#[derive(Clone, Default)]
struct HangingLookup(Arc<Mutex<u32>>);

impl Lookup for HangingLookup {
    fn lookup(
        &self,
        _host: &str,
    ) -> impl std::future::Future<Output = io::Result<Vec<IpAddr>>> + Send {
        *self.0.lock().unwrap() += 1;
        std::future::pending()
    }
}

#[tokio::test]
async fn hanging_lookups_are_capped_per_page_and_not_repeated() {
    let lookup = HangingLookup::default();
    let guard = Arc::new(Guard::new(
        GuardConfig::new(AddressPolicy::Public, None, Vec::new()),
        lookup.clone(),
    ));
    // One page asks for ten names that never resolve, another page for two.
    let tries: Vec<_> = (0..12)
        .map(|i| {
            let g = Arc::clone(&guard);
            let page = if i < 10 { "hostile" } else { "other" };
            tokio::spawn(async move { g.admit_for(page, &format!("slow{i}.test:443"), None).await })
        })
        .collect();
    // Those that got a slot timed out (not known to be the page's doing); the hostile page's
    // others waited on its own slots (its doing).
    for t in tries {
        let r = t.await.unwrap();
        assert!(
            matches!(
                r,
                Err(codoseo_render::guard::Refusal::LookupFailed
                    | codoseo_render::guard::Refusal::Lookup)
            ),
            "{r:?}"
        );
    }
    // The hostile page started only its own few lookups; the other page still got its two.
    assert_eq!(
        *lookup.0.lock().unwrap(),
        codoseo_render::guard::MAX_LOOKUPS_PER_PAGE as u32 + 2
    );
    // A name whose lookup timed out is refused at once, for a while, to the page that asked,
    // without another lookup.
    let started = std::time::Instant::now();
    assert_eq!(
        guard.admit_for("other", "slow10.test:443", None).await,
        Err(codoseo_render::guard::Refusal::LookupFailed)
    );
    assert!(started.elapsed() < Duration::from_millis(100));
    assert_eq!(
        *lookup.0.lock().unwrap(),
        codoseo_render::guard::MAX_LOOKUPS_PER_PAGE as u32 + 2
    );
}

#[tokio::test]
async fn the_never_list_can_change_while_the_gateway_runs() {
    let cfg = GuardConfig::new(AddressPolicy::AllowPrivate, None, Vec::new());
    let guard = Guard::new(cfg.clone(), FakeLookup::default());
    assert!(guard.admit("10.0.0.5:443", None).await.is_ok());
    cfg.set_never(vec![Cidr::parse("10.0.0.0/29").unwrap()]);
    assert_eq!(
        guard.admit("10.0.0.5:443", None).await,
        Err(codoseo_render::guard::Refusal::Blocked)
    );
    assert_eq!(
        guard.admit("[::ffff:10.0.0.5]:443", None).await,
        Err(codoseo_render::guard::Refusal::Blocked)
    );
}

#[tokio::test]
async fn a_page_signed_again_starts_its_own_counts() {
    let h = harness(FakeLookup::default().with("site.test", &[&[PUBLIC]])).await;
    let mut c = claims("again");
    c.max_conns = 1;
    assert_eq!(h.connect("site.test:443", &c).await.1, 200);
    assert_eq!(h.connect("site.test:443", &c).await.1, 429);
    // The same page ID with a new credential (a retry) has its own count.
    c.expires += 1;
    assert_eq!(h.connect("site.test:443", &c).await.1, 200);
}

#[tokio::test]
async fn a_page_can_not_hold_more_than_its_share_of_connections_at_once() {
    let l = ProxyLimits {
        max_open_per_page: 2,
        ..limits()
    };
    let h = harness_with(
        FakeLookup::default().with("site.test", &[&[PUBLIC]]),
        AddressPolicy::Public,
        Vec::new(),
        l,
    )
    .await;
    let c = claims("busy");
    let (a, one) = h.connect("site.test:443", &c).await;
    let (_b, two) = h.connect("site.test:443", &c).await;
    assert_eq!((one, two), (200, 200));
    assert_eq!(h.connect("site.test:443", &c).await.1, 429);
    // Another page is not held up.
    assert_eq!(h.connect("site.test:443", &claims("calm")).await.1, 200);
    // Once one closes, the page may open another.
    drop(a);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(h.connect("site.test:443", &c).await.1, 200);
}

#[tokio::test]
async fn an_answer_with_many_headers_comes_through() {
    let h = harness(FakeLookup::default().with("site.test", &[&[PUBLIC]])).await;
    let mut s = TcpStream::connect(h.proxy).await.unwrap();
    s.write_all(get(&h, "http://site.test/many").as_bytes())
        .await
        .unwrap();
    let answer = read_all(&mut s).await;
    assert!(
        answer.starts_with("HTTP/1.1 200"),
        "{}",
        &answer[..answer.len().min(200)]
    );
    assert!(answer.contains("X-H99: v"));
}

/// Names starting `slow` never resolve; any other resolves to the public test address.
#[derive(Clone, Default)]
struct MixedLookup(Arc<Mutex<Vec<String>>>);

impl Lookup for MixedLookup {
    fn lookup(
        &self,
        host: &str,
    ) -> impl std::future::Future<Output = io::Result<Vec<IpAddr>>> + Send {
        self.0.lock().unwrap().push(host.to_owned());
        let slow = host.starts_with("slow");
        async move {
            if slow {
                std::future::pending::<()>().await;
            }
            Ok(vec![PUBLIC.parse().unwrap()])
        }
    }
}

#[tokio::test]
async fn a_page_can_not_make_a_name_fail_for_other_pages() {
    let lookup = MixedLookup::default();
    let guard = Arc::new(Guard::new(
        GuardConfig::new(AddressPolicy::Public, None, Vec::new()),
        lookup.clone(),
    ));
    // A hostile page holds its slots with names it controls...
    let holders: Vec<_> = (0..codoseo_render::guard::MAX_LOOKUPS_PER_PAGE)
        .map(|i| {
            let g = Arc::clone(&guard);
            tokio::spawn(async move {
                g.admit_for("evil", &format!("slow{i}.test:443"), None)
                    .await
            })
        })
        .collect();
    tokio::time::sleep(Duration::from_millis(100)).await;
    // ...then asks for a victim's name: it waits for a slot and gives up, never looked up.
    assert_eq!(
        guard.admit_for("evil", "victim.test:443", None).await,
        Err(codoseo_render::guard::Refusal::Lookup)
    );
    assert!(!lookup.0.lock().unwrap().contains(&"victim.test".to_owned()));
    // Another page gets the victim's name at once.
    assert!(
        guard
            .admit_for("good", "victim.test:443", None)
            .await
            .is_ok()
    );
    for h in holders {
        assert_eq!(
            h.await.unwrap(),
            Err(codoseo_render::guard::Refusal::LookupFailed)
        );
    }
    // The slow names are remembered for the page that asked, not for others.
    let before = lookup.0.lock().unwrap().len();
    assert_eq!(
        guard
            .admit_for("evil-2", "slow0.test:443", None)
            .await
            .err(),
        Some(codoseo_render::guard::Refusal::LookupFailed)
    );
    assert_eq!(
        lookup.0.lock().unwrap().len(),
        before + 1,
        "looked up anew for another page"
    );
}

/// `servfail.test` fails the way a resolver answering SERVFAIL does; `probe.test` (the gateway's
/// first known-good name) resolves unless the resolver is down; `probe2.test` never does (one
/// known-good name failing alone is not resolver trouble).
#[derive(Clone)]
struct ServfailLookup {
    resolver_down: bool,
}

impl Lookup for ServfailLookup {
    fn lookup(
        &self,
        host: &str,
    ) -> impl std::future::Future<Output = io::Result<Vec<IpAddr>>> + Send {
        let r = if host == "probe.test" && !self.resolver_down {
            Ok(vec![PUBLIC.parse().unwrap()])
        } else {
            Err(io::Error::other(
                "failed to lookup address information: Temporary failure in name resolution",
            ))
        };
        async move { r }
    }
}

/// A page's name that can't be looked up is the page's doing when the gateway's own resolver
/// answers for a known-good name, and the gateway's trouble only when it doesn't.
#[tokio::test]
async fn a_failed_lookup_is_the_pages_unless_the_gateways_resolver_fails_too() {
    for resolver_down in [false, true] {
        let (server, _heads) = upstream().await;
        let keys = Keys::from_secret(SECRET).unwrap();
        let guard = Guard::new(
            GuardConfig::new(AddressPolicy::Public, None, Vec::new()),
            ServfailLookup { resolver_down },
        );
        let proxy = Arc::new(
            Proxy::new(
                guard,
                keys.clone(),
                FakeConnect {
                    server,
                    asked: Arc::new(Mutex::new(Vec::new())),
                },
                limits(),
            )
            .with_probe_names(vec!["probe.test".into(), "probe2.test".into()]),
        );
        let reports = proxy.reports();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let stop = CancellationToken::new();
        tokio::spawn(proxy.serve(listener, stop.clone()));
        let c = claims("servfail");
        let (u, p) = keys.sign(&c);
        let auth = format!(
            "Proxy-Authorization: Basic {}\r\n",
            base64::Engine::encode(
                &base64::engine::general_purpose::STANDARD,
                format!("{u}:{p}")
            )
        );
        let mut s = TcpStream::connect(addr).await.unwrap();
        s.write_all(
            format!("CONNECT servfail.test:443 HTTP/1.1\r\nHost: servfail.test:443\r\n{auth}\r\n")
                .as_bytes(),
        )
        .await
        .unwrap();
        let answer = read_all(&mut s).await;
        assert!(answer.starts_with("HTTP/1.1 403"), "{answer}");
        let r = reports.get(&codoseo_render::report::key(&c.page, c.expires));
        if resolver_down {
            assert_eq!((r.lookup_failed, r.refused), (1, 0), "{r:?}");
        } else {
            assert_eq!((r.lookup_failed, r.refused), (0, 1), "{r:?}");
        }
        stop.cancel();
    }
}
