//! The CDP relay: nothing reaches the browser without the token, only the two DevTools paths
//! pass, and what passes reaches the browser as `localhost` without the token.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use codoseo_render::cdp::Cdp;
use codoseo_render::relay::{Relay, RelayLimits};
use codoseo_render::token::Keys;
use codoseo_testkit::cdp::{FakeChrome, FakePage};
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_util::sync::CancellationToken;
use url::Url;

const SECRET: &str = "a-test-secret-that-is-long-enough-1234";

async fn relay(chrome: &FakeChrome) -> (SocketAddr, Keys, tokio_util::sync::DropGuard) {
    let keys = Keys::from_secret(SECRET).unwrap();
    let limits = RelayLimits {
        head_timeout: Duration::from_millis(500),
        ..RelayLimits::default()
    };
    assert_eq!(RelayLimits::default().head_timeout, Duration::from_secs(2));
    let r = Arc::new(Relay::new(keys.clone(), chrome.addr.to_string(), limits));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let stop = CancellationToken::new();
    tokio::spawn(r.serve(listener, stop.clone()));
    (addr, keys, stop.drop_guard())
}

async fn ask(addr: SocketAddr, request: &str) -> String {
    let mut s = TcpStream::connect(addr).await.unwrap();
    s.write_all(request.as_bytes()).await.unwrap();
    let mut out = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(5), s.read_to_end(&mut out)).await;
    String::from_utf8_lossy(&out).into_owned()
}

#[tokio::test]
async fn nothing_passes_without_the_token() {
    let chrome = FakeChrome::start(FakePage::default()).await;
    let (addr, keys, _stop) = relay(&chrome).await;
    let good = keys.relay_token();
    for auth in [
        String::new(),
        "Authorization: Bearer \r\n".to_owned(),
        "Authorization: Bearer wrong\r\n".to_owned(),
        format!("Authorization: Basic {good}\r\n"),
        format!("Authorization: Bearer {}\r\n", &good[..63]),
        format!("Authorization: Bearer {SECRET}\r\n"),
    ] {
        let answer = ask(
            addr,
            &format!("GET /json/version HTTP/1.1\r\nHost: x\r\n{auth}\r\n"),
        )
        .await;
        assert!(answer.starts_with("HTTP/1.1 401"), "{auth:?}: {answer}");
    }
    assert!(chrome.heads().is_empty(), "the browser saw nothing");
}

#[tokio::test]
async fn only_the_devtools_paths_pass() {
    let chrome = FakeChrome::start(FakePage::default()).await;
    let (addr, keys, _stop) = relay(&chrome).await;
    let auth = format!("Authorization: Bearer {}\r\n", keys.relay_token());
    for line in [
        "GET /json/new?http://x HTTP/1.1",
        "GET /json/list HTTP/1.1",
        "PUT /json/version HTTP/1.1",
        "GET /devtools/page/ABC HTTP/1.1",
        "GET /devtools/browser/ HTTP/1.1",
        "GET /devtools/browser/a/../../json/new HTTP/1.1",
        "GET /devtools/browser/a%2f HTTP/1.1",
    ] {
        let answer = ask(addr, &format!("{line}\r\nHost: x\r\n{auth}\r\n")).await;
        assert!(answer.starts_with("HTTP/1.1 404"), "{line}: {answer}");
    }
    assert!(chrome.heads().is_empty());
    let answer = ask(
        addr,
        &format!(
            "GET /json/version HTTP/1.1\r\nHost: evil.test\r\n{auth}Connection: close\r\n\r\n"
        ),
    )
    .await;
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    let heads = chrome.heads();
    assert_eq!(heads.len(), 1);
    assert!(heads[0].contains("Host: localhost\r\n"), "{}", heads[0]);
    assert!(!heads[0].contains("evil.test"));
    assert!(!heads[0].to_ascii_lowercase().contains("authorization"));
}

#[tokio::test]
async fn an_oversized_or_slow_head_is_refused() {
    let chrome = FakeChrome::start(FakePage::default()).await;
    let (addr, keys, _stop) = relay(&chrome).await;
    let big = format!(
        "GET /json/version HTTP/1.1\r\nAuthorization: Bearer {}\r\nX: {}\r\n\r\n",
        keys.relay_token(),
        "a".repeat(10_000)
    );
    assert!(ask(addr, &big).await.starts_with("HTTP/1.1 400"));
    let mut s = TcpStream::connect(addr).await.unwrap();
    s.write_all(b"GET /json/ver").await.unwrap();
    let mut out = Vec::new();
    let r = tokio::time::timeout(Duration::from_secs(3), s.read_to_end(&mut out)).await;
    assert!(r.is_ok(), "closed after the head deadline");
    assert!(chrome.heads().is_empty());
}

#[tokio::test]
async fn the_cdp_client_reaches_the_browser_through_the_relay() {
    let chrome = FakeChrome::start(FakePage::default()).await;
    let (addr, keys, _stop) = relay(&chrome).await;
    let base = Url::parse(&format!("ws://{addr}")).unwrap();
    let cdp = Cdp::connect(&base, &keys.relay_token(), Duration::from_secs(5))
        .await
        .unwrap();
    let r = cdp
        .call(None, "Target.createBrowserContext", json!({}))
        .await
        .unwrap();
    assert_eq!(r["browserContextId"], "CONTEXT");
    assert_eq!(chrome.calls_to("Target.createBrowserContext").len(), 1);
    // The handshake reached the browser as localhost, without the token.
    let ws = chrome
        .heads()
        .into_iter()
        .find(|h| h.starts_with("GET /devtools/browser/"))
        .unwrap();
    assert!(ws.contains("Host: localhost\r\n"));
    assert!(!ws.to_ascii_lowercase().contains("authorization"));
    // Without the token the client can't connect.
    assert!(
        Cdp::connect(&base, "nope", Duration::from_secs(5))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn clients_that_never_send_a_head_cannot_lock_the_worker_out() {
    let chrome = FakeChrome::start(FakePage::default()).await;
    let (addr, keys, _stop) = relay(&chrome).await;
    // Four silent connections from one peer take its pre-auth slots; a fifth is closed.
    let mut silent = Vec::new();
    for _ in 0..4 {
        silent.push(TcpStream::connect(addr).await.unwrap());
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    let mut fifth = TcpStream::connect(addr).await.unwrap();
    let mut b = [0u8; 1];
    let r = tokio::time::timeout(Duration::from_secs(1), fifth.read(&mut b)).await;
    assert!(matches!(r, Ok(Ok(0)) | Ok(Err(_))), "{r:?}");
    // They are cut off at the short head deadline, and the worker gets in.
    tokio::time::sleep(Duration::from_millis(800)).await;
    let base = Url::parse(&format!("ws://{addr}")).unwrap();
    let cdp = Cdp::connect(&base, &keys.relay_token(), Duration::from_secs(5))
        .await
        .unwrap();
    assert!(
        cdp.call(None, "Target.createBrowserContext", json!({}))
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn a_new_session_replaces_a_silent_stale_one() {
    let chrome = FakeChrome::start(FakePage::default()).await;
    let (addr, keys, _stop) = relay(&chrome).await;
    let base = Url::parse(&format!("ws://{addr}")).unwrap();
    // The first session goes silent (as a worker that died without closing its socket).
    let stale = Cdp::connect(&base, &keys.relay_token(), Duration::from_secs(5))
        .await
        .unwrap();
    let started = std::time::Instant::now();
    let fresh = Cdp::connect(&base, &keys.relay_token(), Duration::from_secs(5))
        .await
        .expect("the newest session wins");
    assert!(started.elapsed() < Duration::from_secs(3));
    assert!(
        fresh
            .call(None, "Target.createBrowserContext", json!({}))
            .await
            .is_ok()
    );
    // The stale one was cut.
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        stale
            .call(None, "Target.createBrowserContext", json!({}))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn past_several_sessions_a_new_one_is_refused() {
    let chrome = FakeChrome::start(FakePage::default()).await;
    let keys = Keys::from_secret(SECRET).unwrap();
    let r = Arc::new(Relay::new(
        keys.clone(),
        chrome.addr.to_string(),
        RelayLimits {
            max_cdp_sessions: 2,
            ..RelayLimits::default()
        },
    ));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let stop = CancellationToken::new();
    tokio::spawn(r.serve(listener, stop.clone()));
    let _guard = stop.drop_guard();
    let base = Url::parse(&format!("ws://{addr}")).unwrap();
    let _a = Cdp::connect(&base, &keys.relay_token(), Duration::from_secs(5))
        .await
        .unwrap();
    let _b = Cdp::connect(&base, &keys.relay_token(), Duration::from_secs(5))
        .await
        .unwrap();
    assert!(
        Cdp::connect(&base, &keys.relay_token(), Duration::from_secs(5))
            .await
            .is_err()
    );
}

/// `POST /render/recycle` asks the watchdog's control port for a fresh browser and answers 200
/// only once the watchdog says "ok"; without the token, or without a control port, nothing.
#[tokio::test]
async fn a_recycle_goes_to_the_watchdog_and_waits_for_it() {
    let chrome = Arc::new(FakeChrome::start(FakePage::default()).await);
    let keys = Keys::from_secret(SECRET).unwrap();
    // The watchdog: reads one line, takes a moment, answers ok.
    let control = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let control_addr = control.local_addr().unwrap();
    let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
    let log = Arc::clone(&asked);
    // Whether the watchdog really restarts the browser (or only says it did).
    let honest = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let is_honest = Arc::clone(&honest);
    let browser = Arc::clone(&chrome);
    tokio::spawn(async move {
        while let Ok((mut s, _)) = control.accept().await {
            let mut buf = [0u8; 64];
            let n = s.read(&mut buf).await.unwrap_or(0);
            log.lock()
                .unwrap()
                .push(String::from_utf8_lossy(&buf[..n]).into_owned());
            tokio::time::sleep(Duration::from_millis(300)).await;
            if is_honest.load(std::sync::atomic::Ordering::SeqCst) {
                browser.restart();
            }
            let _ = s.write_all(b"ok\n").await;
        }
    });
    let r = Arc::new(
        Relay::new(
            keys.clone(),
            chrome.addr.to_string(),
            RelayLimits::default(),
        )
        .with_control(control_addr.to_string()),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let stop = CancellationToken::new();
    tokio::spawn(r.serve(listener, stop.clone()));
    let _stop = stop.drop_guard();

    let unauthorized = ask(
        addr,
        "POST /render/recycle HTTP/1.1\r\nHost: x\r\nContent-Length: 0\r\n\r\n",
    )
    .await;
    assert!(unauthorized.starts_with("HTTP/1.1 401"), "{unauthorized}");
    assert!(asked.lock().unwrap().is_empty());
    let base = Url::parse(&format!("ws://{addr}")).unwrap();
    let started = std::time::Instant::now();
    codoseo_render::cdp::recycle(&base, &keys.relay_token(), Duration::from_secs(5))
        .await
        .expect("recycled");
    assert!(
        started.elapsed() >= Duration::from_millis(300),
        "waited for the watchdog"
    );
    assert_eq!(asked.lock().unwrap().as_slice(), ["recycle\n"]);
    // A watchdog that says ok while the same browser still answers is not believed.
    honest.store(false, std::sync::atomic::Ordering::SeqCst);
    assert!(
        codoseo_render::cdp::recycle(&base, &keys.relay_token(), Duration::from_secs(5))
            .await
            .is_err()
    );
    honest.store(true, std::sync::atomic::Ordering::SeqCst);
    // A GET is not a recycle.
    let get = ask(
        addr,
        &format!(
            "GET /render/recycle HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer {}\r\n\r\n",
            keys.relay_token()
        ),
    )
    .await;
    assert!(get.starts_with("HTTP/1.1 404"), "{get}");

    // A relay with no control port refuses.
    let (plain, _, _stop2) = relay(&chrome).await;
    let base = Url::parse(&format!("ws://{plain}")).unwrap();
    assert!(
        codoseo_render::cdp::recycle(&base, &keys.relay_token(), Duration::from_secs(5))
            .await
            .is_err()
    );
}
