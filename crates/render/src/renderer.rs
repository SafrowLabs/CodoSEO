//! Rendering one page in the browser, in a browser context of its own that is disposed of
//! afterwards whatever happens.
//!
//! The browser context is created with the gateway's proxy (`proxyServer`, with
//! `proxyBypassList: <-loopback>` so not even loopback skips it), downloads denied and its own
//! in-memory profile. Every request the page makes pauses (`Fetch`, request stage) and
//! [`RequestPolicy::decide`] says what happens to it:
//!
//! | Request | Decision |
//! |---|---|
//! | past [`RenderOptions::max_requests`] (page and children together), or a URL longer than `MAX_URL_LEN` (or too large to read at all) | failed |
//! | not http or https | passed on untouched |
//! | images, media, fonts, pings, prefetches, CSP reports | failed |
//! | on the page's own host, disallowed by the site's robots.txt, other than the page's own navigation and its redirect hops | failed; counted in `robots_blocked` when it is a script or stylesheet. A later navigation of the main frame there (`location =`, a meta refresh) is stopped: the page is snapshotted as it was, then the navigation fails |
//! | covered by the site's access scope, from the page or from a child target whose own address is in scope | passed on with the site's headers (basic auth, custom headers, user agent) |
//! | anything else | passed on as it was sent |
//!
//! Every request of the page's children gets the same rules: out-of-process iframes and
//! dedicated workers are auto-attached from the page (recursively), service and shared workers
//! from the browser, all paused until their interception is on. A child whose own address is
//! not in the site's access scope (a third-party iframe) never gets the site's headers, nor do
//! its own children. New pages (popups) are closed while still paused, before any request.
//!
//! Proxy challenges are answered with the page's proxy credential (a bounded number of times);
//! server challenges are cancelled. Dialogs are dismissed, and a crash, a flood of events or the
//! deadline ends the page. A render that is dropped half-way still disposes of its context. The snapshot is taken in an isolated world (the page
//! can't patch the DOM functions it uses) and cut to [`RenderOptions::max_html_chars`].

use std::time::{Duration, Instant};

use base64::Engine as _;
use codoseo_core::access::{Access, AccessScope};
use codoseo_crawler::robots::RobotsRules;
use serde_json::{Value, json};
use url::Url;

use crate::cdp::{Cdp, CdpError};
use crate::compare::RenderStats;

/// Resource types the renderer never fetches: they don't change the HTML.
pub const SKIPPED_TYPES: [&str; 6] = [
    "Image",
    "Media",
    "Font",
    "Ping",
    "Prefetch",
    "CSPViolationReport",
];

/// What the site's own requests carry: its access settings (basic auth, custom headers, user
/// agent) for the URLs its scope covers, and its robots.txt for its own host. `Debug` shows
/// header names only.
pub struct SiteRequests {
    scope: Option<AccessScope>,
    headers: Vec<(String, String)>,
    user_agent: Option<String>,
    robots: Option<RobotsRules>,
}

impl std::fmt::Debug for SiteRequests {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SiteRequests")
            .field("scope", &self.scope)
            .field(
                "headers",
                &self.headers.iter().map(|(n, _)| n).collect::<Vec<_>>(),
            )
            .field("user_agent", &self.user_agent.is_some())
            .field("robots", &self.robots.is_some())
            .finish()
    }
}

impl SiteRequests {
    /// Nothing added, no robots.txt.
    pub fn none() -> SiteRequests {
        SiteRequests {
            scope: None,
            headers: Vec::new(),
            user_agent: None,
            robots: None,
        }
    }

    /// The site's access settings, sent where `scope` covers, and its robots.txt rules.
    pub fn new(access: &Access, scope: AccessScope, robots: Option<RobotsRules>) -> SiteRequests {
        let mut headers: Vec<(String, String)> = access
            .credentials
            .headers
            .iter()
            .map(|h| (h.name.clone(), h.value.expose().to_owned()))
            .collect();
        if let Some(auth) = &access.credentials.basic_auth {
            let pair = format!("{}:{}", auth.username, auth.password.expose());
            let encoded = base64::engine::general_purpose::STANDARD.encode(pair);
            headers.push(("Authorization".to_owned(), format!("Basic {encoded}")));
        }
        SiteRequests {
            scope: Some(scope),
            headers,
            user_agent: access.user_agent.clone(),
            robots,
        }
    }
}

/// What happens to one paused request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// Passed on; with these headers in place of the page's own when `Some`.
    Continue(Option<Vec<(String, String)>>),
    /// Failed; `robots` when robots.txt disallowed a script or stylesheet.
    Fail { robots: bool },
    /// A later navigation of the page to an address robots.txt disallows: the page is
    /// snapshotted as it is, then the navigation is failed.
    StopNavigation,
}

/// Where a paused request comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// The page's own navigation: its URL and that request's redirect hops (robots.txt was
    /// checked for the page before rendering).
    Navigation,
    /// A later navigation of the page's main frame (`location =`, a meta refresh, a link).
    LaterNavigation,
    /// Anything else the page itself requests.
    Page,
    /// A request of a child target (an out-of-process iframe, a worker, a service worker).
    /// `credentials` when the child's own address is in the site's access scope; only then may
    /// its requests carry the site's headers (by the same per-URL rule as the page's).
    Child { credentials: bool },
}

/// The per-page request rules of the table in the module doc, and their counts. One policy
/// serves the page and every child target, so the request cap is the page's in all.
#[derive(Debug)]
pub struct RequestPolicy<'a> {
    host: String,
    site: &'a SiteRequests,
    max_requests: u32,
    pub stats: RenderStats,
}

fn host_key(url: &Url) -> String {
    let host = url.host_str().unwrap_or("").to_ascii_lowercase();
    match host.strip_prefix("www.") {
        Some(rest) => rest.to_owned(),
        None => host,
    }
}

impl<'a> RequestPolicy<'a> {
    pub fn new(page: &Url, site: &'a SiteRequests, max_requests: u32) -> RequestPolicy<'a> {
        RequestPolicy {
            host: host_key(page),
            site,
            max_requests,
            stats: RenderStats::default(),
        }
    }

    /// Whether `url` is in the site's access scope (where its headers may go).
    pub fn in_scope(&self, url: &str) -> bool {
        url.len() <= codoseo_core::url::MAX_URL_LEN
            && Url::parse(url)
                .ok()
                .is_some_and(|u| self.site.scope.as_ref().is_some_and(|s| s.applies(&u)))
    }

    /// The decision for one request. `headers` are the ones it was sent with.
    pub fn decide(
        &mut self,
        url: &str,
        resource_type: &str,
        origin: Origin,
        headers: &serde_json::Map<String, Value>,
    ) -> Decision {
        self.stats.requests += 1;
        let fail = |stats: &mut RenderStats, robots: bool| {
            stats.blocked += 1;
            if robots {
                stats.robots_blocked += 1;
            }
            Decision::Fail { robots }
        };
        if self.stats.requests > self.max_requests || url.len() > codoseo_core::url::MAX_URL_LEN {
            return fail(&mut self.stats, false);
        }
        let Ok(url) = Url::parse(url) else {
            return fail(&mut self.stats, false);
        };
        if !matches!(url.scheme(), "http" | "https") {
            return Decision::Continue(None);
        }
        if SKIPPED_TYPES.contains(&resource_type) {
            return fail(&mut self.stats, false);
        }
        let disallowed = host_key(&url) == self.host
            && self
                .site
                .robots
                .as_ref()
                .is_some_and(|r| !r.allowed(url.as_str()));
        if disallowed && origin != Origin::Navigation {
            if origin == Origin::LaterNavigation {
                self.stats.blocked += 1;
                return Decision::StopNavigation;
            }
            let counted = matches!(resource_type, "Script" | "Stylesheet");
            return fail(&mut self.stats, counted);
        }
        let may_carry = !matches!(origin, Origin::Child { credentials: false });
        let covered = may_carry && self.site.scope.as_ref().is_some_and(|s| s.applies(&url));
        if !covered || (self.site.headers.is_empty() && self.site.user_agent.is_none()) {
            return Decision::Continue(None);
        }
        let ours: Vec<(String, String)> = self
            .site
            .headers
            .iter()
            .cloned()
            .chain(
                self.site
                    .user_agent
                    .iter()
                    .map(|ua| ("User-Agent".to_owned(), ua.clone())),
            )
            .collect();
        let mut merged: Vec<(String, String)> = headers
            .iter()
            .filter(|(name, _)| !ours.iter().any(|(n, _)| n.eq_ignore_ascii_case(name)))
            .filter_map(|(n, v)| v.as_str().map(|v| (n.clone(), v.to_owned())))
            .collect();
        merged.extend(ours);
        Decision::Continue(Some(merged))
    }
}

/// How to render one page.
#[derive(Debug)]
pub struct RenderOptions {
    pub url: Url,
    /// The gateway's proxy as the browser reaches it (`http://render-gw:3128`).
    pub proxy_server: String,
    /// The page's proxy credential ([`crate::token::Keys::sign`]).
    pub proxy_user: String,
    pub proxy_pass: String,
    pub user_agent: String,
    pub site: SiteRequests,
    /// The whole page, from creating its context to the snapshot.
    pub deadline: Duration,
    /// From navigation to the snapshot at most, even if the page never settles.
    pub settle: Duration,
    pub max_requests: u32,
    /// Longest snapshot, in UTF-16 code units.
    pub max_html_chars: u32,
}

impl RenderOptions {
    /// The defaults for `url`: 30 s in all, 15 s to settle, 150 requests, 2 million characters.
    pub fn new(url: Url, proxy_server: String, user: String, pass: String) -> RenderOptions {
        RenderOptions {
            url,
            proxy_server,
            proxy_user: user,
            proxy_pass: pass,
            user_agent: default_user_agent(),
            site: SiteRequests::none(),
            deadline: Duration::from_secs(30),
            settle: Duration::from_secs(15),
            max_requests: 150,
            max_html_chars: 2_000_000,
        }
    }
}

/// Chrome's desktop user agent with our bot token.
pub fn default_user_agent() -> String {
    codoseo_core::access::UserAgentChoice::ChromeDesktop.user_agent()
}

/// A rendered page.
#[derive(Debug, Clone)]
pub struct Rendered {
    /// The document's address when the snapshot was taken.
    pub final_url: String,
    pub html: String,
    /// The snapshot was cut to [`RenderOptions::max_html_chars`].
    pub truncated: bool,
    pub stats: RenderStats,
}

/// Why a page was not rendered.
#[derive(Debug, Clone, thiserror::Error)]
pub enum RenderError {
    #[error(transparent)]
    Cdp(#[from] CdpError),
    #[error("the page did not load: {0}")]
    Navigation(String),
    #[error("the page crashed the renderer")]
    Crashed,
    #[error("the page took longer than the time allowed")]
    Timeout,
    #[error("the page sent more events than the renderer reads")]
    Flooded,
    #[error("the rendered page could not be read: {0}")]
    Snapshot(String),
}

impl RenderError {
    /// The reason as stored with the page: at most 200 characters.
    pub fn message(&self) -> String {
        self.to_string().chars().take(200).collect()
    }
}

/// How many times a page may answer a proxy challenge.
const MAX_PROXY_AUTH: u32 = 400;
/// Child targets (iframes, workers) one page may have attached at once.
const MAX_CHILDREN: usize = 64;

/// Target types the browser-wide auto-attach pauses before they run: popups (`page`) and the
/// workers that belong to no page target.
fn browser_filter() -> Value {
    json!([
        { "type": "page", "exclude": false },
        { "type": "service_worker", "exclude": false },
        { "type": "shared_worker", "exclude": false },
        { "exclude": true },
    ])
}

/// Disposes of the browser context if the render is dropped before it could (its caller gave
/// up on it): the command is sent without waiting for its answer.
struct DisposeOnDrop<'a> {
    cdp: &'a Cdp,
    ctx: Option<String>,
}

impl Drop for DisposeOnDrop<'_> {
    fn drop(&mut self) {
        if let Some(ctx) = self.ctx.take() {
            self.cdp.send_nowait(
                None,
                "Target.disposeBrowserContext",
                json!({ "browserContextId": ctx }),
            );
        }
    }
}

/// Renders `opts.url` with `cdp`. A connection renders one page at a time: a second call while
/// one runs fails with [`CdpError::Busy`].
pub async fn render(cdp: &Cdp, opts: &RenderOptions) -> Result<Rendered, RenderError> {
    if !matches!(opts.url.scheme(), "http" | "https") {
        return Err(RenderError::Navigation(
            "only http and https pages are rendered".into(),
        ));
    }
    let Some(_exclusive) = cdp.exclusive() else {
        return Err(CdpError::Busy.into());
    };
    let ctx = cdp
        .call(
            None,
            "Target.createBrowserContext",
            json!({
                "disposeOnDetach": true,
                "proxyServer": opts.proxy_server,
                "proxyBypassList": "<-loopback>",
            }),
        )
        .await?;
    let ctx = ctx["browserContextId"]
        .as_str()
        .ok_or_else(|| RenderError::Snapshot("no browser context".into()))?
        .to_owned();
    let mut guard = DisposeOnDrop {
        cdp,
        ctx: Some(ctx.clone()),
    };
    let result = tokio::time::timeout(opts.deadline, render_in(cdp, &ctx, opts)).await;
    // Whatever happened, the context goes, and every page and connection with it.
    guard.ctx = None;
    let _ = cdp
        .call_within(
            None,
            "Target.disposeBrowserContext",
            json!({ "browserContextId": ctx }),
            Duration::from_secs(5),
        )
        .await;
    cdp.forget(None);
    match result {
        Ok(r) => r,
        Err(_) => Err(RenderError::Timeout),
    }
}

/// A child target attached to the render.
struct Child {
    credentials: bool,
}

/// Sets up a target that was attached paused: the same request interception as the page,
/// auto-attach for its own children when it can have any, then lets it run.
///
/// A dedicated worker (`kind` `worker`) has no `Fetch` domain of its own: its requests go
/// through its page's loader and pause in the page's (or its frame's) interception, which the
/// real-browser test checks. Any other target that can't be intercepted is closed instead.
async fn adopt(cdp: &Cdp, session: &str, target: &str, kind: &str) -> Result<(), CdpError> {
    let s = Some(session);
    let nests = matches!(kind, "iframe" | "worker");
    let fetch = cdp
        .call(
            s,
            "Fetch.enable",
            json!({
                "patterns": [{ "urlPattern": "*", "requestStage": "Request" }],
                "handleAuthRequests": true,
            }),
        )
        .await;
    match fetch {
        Ok(_) => {}
        Err(CdpError::Protocol { .. }) if kind == "worker" => {}
        Err(CdpError::Protocol { .. }) => {
            cdp.send_nowait(None, "Target.closeTarget", json!({ "targetId": target }));
            release(cdp, session);
            return Ok(());
        }
        Err(e) => return Err(e),
    }
    if nests {
        cdp.call(
            s,
            "Target.setAutoAttach",
            json!({ "autoAttach": true, "waitForDebuggerOnStart": true, "flatten": true }),
        )
        .await?;
    }
    // Not waited for: a child's answer can come only once the requests it makes on resuming
    // were decided, and those are read by the loop that called this.
    cdp.send_nowait(s, "Runtime.runIfWaitingForDebugger", json!({}));
    Ok(())
}

/// Lets a target paused by the browser-wide auto-attach run, and lets go of it.
fn release(cdp: &Cdp, session: &str) {
    cdp.send_nowait(Some(session), "Runtime.runIfWaitingForDebugger", json!({}));
    cdp.send_nowait(
        None,
        "Target.detachFromTarget",
        json!({ "sessionId": session }),
    );
}

async fn render_in(cdp: &Cdp, ctx: &str, opts: &RenderOptions) -> Result<Rendered, RenderError> {
    let started = Instant::now();
    cdp.call(
        None,
        "Browser.setDownloadBehavior",
        json!({ "behavior": "deny", "browserContextId": ctx }),
    )
    .await?;
    let mut browser_events = cdp.events(None);
    let mut events = cdp.queue();
    cdp.call(
        None,
        "Target.setDiscoverTargets",
        json!({ "discover": true }),
    )
    .await?;
    // Every new page, service worker and shared worker in the browser is attached paused: a
    // popup is closed before its first request, a worker gets the page's rules before it runs.
    cdp.call(
        None,
        "Target.setAutoAttach",
        json!({
            "autoAttach": true,
            "waitForDebuggerOnStart": true,
            "flatten": true,
            "filter": browser_filter(),
        }),
    )
    .await?;
    let target = cdp
        .call(
            None,
            "Target.createTarget",
            json!({ "url": "about:blank", "browserContextId": ctx }),
        )
        .await?;
    let target = target["targetId"]
        .as_str()
        .ok_or_else(|| RenderError::Snapshot("no target".into()))?
        .to_owned();
    // The page itself arrives through the auto-attach, paused; wait for its session (and let
    // anything else that arrives meanwhile go).
    let wait_until = tokio::time::Instant::now() + Duration::from_secs(5);
    let session = loop {
        let ev = tokio::time::timeout_at(wait_until, browser_events.recv())
            .await
            .map_err(|_| RenderError::Snapshot("the page was never attached".into()))?
            .ok_or(CdpError::Closed)?;
        if ev.method != "Target.attachedToTarget" {
            continue;
        }
        let info = &ev.params["targetInfo"];
        let Some(sid) = ev.params["sessionId"].as_str() else {
            continue;
        };
        if info["targetId"].as_str() == Some(target.as_str()) {
            break sid.to_owned();
        }
        if info["browserContextId"].as_str() == Some(ctx) {
            cdp.send_nowait(
                None,
                "Target.closeTarget",
                json!({ "targetId": info["targetId"] }),
            );
        }
        release(cdp, sid);
    };
    let s = Some(session.as_str());
    cdp.route(s, &events);
    let mut children: std::collections::HashMap<String, Child> = Default::default();
    // Targets already adopted: a service worker can be attached twice (from the browser and
    // from the page); the second session is let go, so each request is decided once.
    let mut adopted: std::collections::HashSet<String> = Default::default();
    let outcome = async {
        cdp.call(
            s,
            "Fetch.enable",
            json!({
                "patterns": [{ "urlPattern": "*", "requestStage": "Request" }],
                "handleAuthRequests": true,
            }),
        )
        .await?;
        cdp.call(s, "Page.enable", json!({})).await?;
        cdp.call(s, "Page.setLifecycleEventsEnabled", json!({ "enabled": true }))
            .await?;
        cdp.call(
            s,
            "Emulation.setUserAgentOverride",
            json!({ "userAgent": opts.user_agent }),
        )
        .await?;
        // Out-of-process iframes and dedicated workers, attached paused, recursively.
        cdp.call(
            s,
            "Target.setAutoAttach",
            json!({ "autoAttach": true, "waitForDebuggerOnStart": true, "flatten": true }),
        )
        .await?;
        let tree = cdp.call(s, "Page.getFrameTree", json!({})).await?;
        let frame = tree["frameTree"]["frame"]["id"]
            .as_str()
            .unwrap_or(&target)
            .to_owned();
        cdp.call(s, "Runtime.runIfWaitingForDebugger", json!({})).await?;

        let mut policy = RequestPolicy::new(&opts.url, &opts.site, opts.max_requests);
        let mut proxy_auths = 0u32;
        // The page's own navigation request and its redirect hops.
        let mut chain: Vec<String> = Vec::new();
        let mut stopped: Option<(String, String, bool)> = None;
        let mut world: Option<i64> = None;
        let navigate = cdp.call_within(
            s,
            "Page.navigate",
            json!({ "url": opts.url.as_str() }),
            opts.settle,
        );
        tokio::pin!(navigate);
        let mut loader: Option<String> = None;
        let mut lifecycle: Vec<(String, String)> = Vec::new();
        let settle_at = tokio::time::Instant::now() + opts.settle;
        let mut navigated = false;
        loop {
            let done = |name: &str| {
                loader
                    .as_ref()
                    .is_some_and(|l| lifecycle.iter().any(|(lid, n)| lid == l && n == name))
            };
            if navigated && done("load") && done("networkIdle") {
                break;
            }
            // Biased: the browser's own events (popups, workers, crashes) first, then the
            // page's, so a target announced before the page settled is always handled.
            tokio::select! {
                biased;
                ev = browser_events.recv() => {
                    let Some(ev) = ev else { return Err(CdpError::Closed.into()) };
                    let info = &ev.params["targetInfo"];
                    let ours = info["browserContextId"].as_str() == Some(ctx);
                    match ev.method.as_str() {
                        "Target.attachedToTarget" => {
                            let Some(sid) = ev.params["sessionId"].as_str() else { continue };
                            match info["type"].as_str() {
                                // A popup: closed while still paused, before any request.
                                Some("page") if ours && info["targetId"].as_str() != Some(target.as_str()) => {
                                    cdp.send_nowait(None, "Target.closeTarget", json!({ "targetId": info["targetId"] }));
                                    release(cdp, sid);
                                }
                                Some("service_worker" | "shared_worker") if ours && adopted.contains(info["targetId"].as_str().unwrap_or("")) => {
                                    release(cdp, sid);
                                }
                                Some("service_worker" | "shared_worker") if ours && children.len() < MAX_CHILDREN => {
                                    adopted.insert(info["targetId"].as_str().unwrap_or("").to_owned());
                                    let credentials = info["url"].as_str().is_some_and(|u| policy.in_scope(u));
                                    cdp.route(Some(sid), &events);
                                    children.insert(sid.to_owned(), Child { credentials });
                                    let kind = info["type"].as_str().unwrap_or("");
                                    adopt(cdp, sid, info["targetId"].as_str().unwrap_or(""), kind).await?;
                                }
                                Some("service_worker" | "shared_worker") if ours => {
                                    // Over the cap: closed rather than let run unwatched.
                                    cdp.send_nowait(None, "Target.closeTarget", json!({ "targetId": info["targetId"] }));
                                    release(cdp, sid);
                                }
                                _ => release(cdp, sid),
                            }
                        }
                        "Target.targetCrashed" if info["targetId"].as_str() == Some(target.as_str()) => {
                            return Err(RenderError::Crashed);
                        }
                        _ => {}
                    }
                    if browser_events.overflowed() {
                        return Err(RenderError::Flooded);
                    }
                }
                r = &mut navigate, if !navigated => {
                    let r = r?;
                    if let Some(err) = r["errorText"].as_str().filter(|e| !e.is_empty()) {
                        return Err(RenderError::Navigation(err.chars().take(100).collect()));
                    }
                    loader = r["loaderId"].as_str().map(str::to_owned);
                    navigated = true;
                    // The committed page's isolated world, kept for a snapshot taken while a later
                    // navigation is paused.
                    world = Some(isolated_world(cdp, s, &frame).await?);
                }
                ev = events.recv() => {
                    let Some(ev) = ev else { return Err(CdpError::Closed.into()) };
                    let from = ev.session.clone();
                    let on = from.as_deref();
                    let child = on.filter(|x| *x != session).map(|x| children.get(x).map(|c| c.credentials));
                    match ev.method.as_str() {
                        "Fetch.requestPaused" => {
                            let p = &ev.params;
                            let id = p["requestId"].as_str().unwrap_or("").to_owned();
                            let rtype = p["resourceType"].as_str().unwrap_or("");
                            let url = p["request"]["url"].as_str().unwrap_or("");
                            let main_frame = child.is_none()
                                && rtype == "Document"
                                && p["frameId"].as_str() == Some(frame.as_str());
                            let origin = match child {
                                Some(c) => Origin::Child { credentials: c.unwrap_or(false) },
                                None if main_frame => {
                                    let hop = p["redirectedRequestId"].as_str();
                                    if chain.is_empty() || chain.iter().any(|c| *c == id || Some(c.as_str()) == hop) {
                                        if chain.len() < 32 {
                                            chain.push(id.clone());
                                        }
                                        Origin::Navigation
                                    } else {
                                        Origin::LaterNavigation
                                    }
                                }
                                None => Origin::Page,
                            };
                            let empty = serde_json::Map::new();
                            let headers = p["request"]["headers"].as_object().unwrap_or(&empty);
                            match policy.decide(url, rtype, origin, headers) {
                                Decision::Continue(None) => {
                                    cdp.call(on, "Fetch.continueRequest", json!({ "requestId": id })).await?;
                                }
                                Decision::Continue(Some(h)) => {
                                    let h: Vec<Value> = h.into_iter().map(|(n, v)| json!({ "name": n, "value": v })).collect();
                                    cdp.call(on, "Fetch.continueRequest", json!({ "requestId": id, "headers": h })).await?;
                                }
                                Decision::Fail { .. } => {
                                    cdp.call(on, "Fetch.failRequest", json!({ "requestId": id, "errorReason": "BlockedByClient" })).await?;
                                }
                                Decision::StopNavigation => {
                                    // Aborted, not blocked: an aborted navigation leaves the
                                    // page as it was (a blocked one would show an error page),
                                    // and a page can't be read while its navigation is paused.
                                    cdp.call(on, "Fetch.failRequest", json!({ "requestId": id, "errorReason": "Aborted" })).await?;
                                    stopped = Some(snapshot(cdp, s, &frame, world, opts.max_html_chars).await?);
                                    break;
                                }
                            }
                        }
                        crate::cdp::OVERSIZED_REQUEST => {
                            policy.stats.requests += 1;
                            policy.stats.blocked += 1;
                            let id = ev.params["requestId"].as_str().unwrap_or("").to_owned();
                            cdp.call(on, "Fetch.failRequest", json!({ "requestId": id, "errorReason": "BlockedByClient" })).await?;
                        }
                        "Fetch.authRequired" | crate::cdp::OVERSIZED_AUTH => {
                            let p = &ev.params;
                            let id = p["requestId"].as_str().unwrap_or("").to_owned();
                            let proxy = ev.method == "Fetch.authRequired"
                                && p["authChallenge"]["source"].as_str() == Some("Proxy");
                            let response = if proxy && proxy_auths < MAX_PROXY_AUTH {
                                proxy_auths += 1;
                                json!({ "response": "ProvideCredentials", "username": opts.proxy_user, "password": opts.proxy_pass })
                            } else {
                                json!({ "response": "CancelAuth" })
                            };
                            cdp.call(on, "Fetch.continueWithAuth", json!({ "requestId": id, "authChallengeResponse": response })).await?;
                        }
                        // A child of the page or of a child (an out-of-process iframe, a worker).
                        "Target.attachedToTarget" => {
                            let Some(sid) = ev.params["sessionId"].as_str() else { continue };
                            let info = &ev.params["targetInfo"];
                            let tid = info["targetId"].as_str().unwrap_or("").to_owned();
                            if !adopted.insert(tid) {
                                // Already adopted through another session.
                                cdp.send_nowait(Some(sid), "Runtime.runIfWaitingForDebugger", json!({}));
                                cdp.send_nowait(on, "Target.detachFromTarget", json!({ "sessionId": sid }));
                                continue;
                            }
                            if children.len() >= MAX_CHILDREN {
                                cdp.send_nowait(None, "Target.closeTarget", json!({ "targetId": info["targetId"] }));
                                release(cdp, sid);
                                continue;
                            }
                            // A child of a child that may not carry the site's headers can't
                            // either; otherwise its own address decides.
                            let parent_ok = child.is_none() || child == Some(Some(true));
                            let credentials = parent_ok
                                && info["url"].as_str().is_some_and(|u| policy.in_scope(u));
                            cdp.route(Some(sid), &events);
                            children.insert(sid.to_owned(), Child { credentials });
                            let kind = info["type"].as_str().unwrap_or("");
                            adopt(cdp, sid, info["targetId"].as_str().unwrap_or(""), kind).await?;
                        }
                        "Target.detachedFromTarget" => {
                            if let Some(sid) = ev.params["sessionId"].as_str()
                                && children.remove(sid).is_some()
                            {
                                cdp.forget(Some(sid));
                            }
                        }
                        "Page.lifecycleEvent" if child.is_none() => {
                            let p = &ev.params;
                            if p["frameId"].as_str() == Some(frame.as_str())
                                && lifecycle.len() < 64
                                && let (Some(l), Some(n)) = (p["loaderId"].as_str(), p["name"].as_str())
                            {
                                lifecycle.push((l.to_owned(), n.to_owned()));
                            }
                        }
                        "Page.javascriptDialogOpening" => {
                            cdp.call(on, "Page.handleJavaScriptDialog", json!({ "accept": false })).await?;
                        }
                        "Inspector.targetCrashed" if child.is_none() => return Err(RenderError::Crashed),
                        _ => {}
                    }
                    if events.overflowed() {
                        return Err(RenderError::Flooded);
                    }
                }
                () = tokio::time::sleep_until(settle_at) => {
                    if !navigated {
                        return Err(RenderError::Timeout);
                    }
                    break;
                }
            }
        }

        let (final_url, html, truncated) = match stopped {
            Some(snap) => snap,
            None => snapshot(cdp, s, &frame, None, opts.max_html_chars).await?,
        };
        let mut stats = policy.stats;
        stats.ms = u32::try_from(started.elapsed().as_millis()).unwrap_or(u32::MAX);
        Ok(Rendered {
            final_url,
            html,
            truncated,
            stats,
        })
    }
    .await;
    for sid in children.keys() {
        cdp.forget(Some(sid));
    }
    cdp.forget(s);
    outcome
}

/// A new isolated world in `frame`: the page's own scripts can't reach or patch it.
async fn isolated_world(cdp: &Cdp, s: Option<&str>, frame: &str) -> Result<i64, RenderError> {
    let world = cdp
        .call(
            s,
            "Page.createIsolatedWorld",
            json!({ "frameId": frame, "worldName": "codoseo-render" }),
        )
        .await?;
    world["executionContextId"]
        .as_i64()
        .ok_or_else(|| RenderError::Snapshot("no isolated world".into()))
}

/// The document as it stands, from an isolated world.
async fn snapshot(
    cdp: &Cdp,
    s: Option<&str>,
    frame: &str,
    world: Option<i64>,
    max_chars: u32,
) -> Result<(String, String, bool), RenderError> {
    // The world made when the page committed, if any: making one while a navigation of the
    // frame is paused would wait for that navigation, which waits for us.
    let context = match world {
        Some(c) => c,
        None => isolated_world(cdp, s, frame).await?,
    };
    let expression = format!(
        "(() => {{ const d = document; const h = d.documentElement ? d.documentElement.outerHTML : ''; \
         const max = {max_chars}; return JSON.stringify({{ url: String(d.URL).slice(0, 4096), \
         html: h.length > max ? h.slice(0, max) : h, cut: h.length > max }}); }})()"
    );
    let evaluate = |context: i64| {
        cdp.call_within(
            s,
            "Runtime.evaluate",
            json!({
                "expression": expression,
                "contextId": context,
                "returnByValue": true,
                "timeout": 5000,
            }),
            Duration::from_secs(6),
        )
    };
    let r = match evaluate(context).await {
        // The kept world went with its document: a fresh one.
        Err(CdpError::Protocol { .. }) if world.is_some() => {
            evaluate(isolated_world(cdp, s, frame).await?).await
        }
        other => other,
    }
    .map_err(|e| match e {
        CdpError::Timeout(_) => RenderError::Snapshot("the page's scripts never yielded".into()),
        other => other.into(),
    })?;
    let text = r["result"]["value"]
        .as_str()
        .ok_or_else(|| RenderError::Snapshot("no document".into()))?;
    let v: Value = serde_json::from_str(text)
        .map_err(|_| RenderError::Snapshot("unreadable snapshot".into()))?;
    Ok((
        v["url"].as_str().unwrap_or("").to_owned(),
        v["html"].as_str().unwrap_or("").to_owned(),
        v["cut"].as_bool().unwrap_or(false),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use codoseo_core::access::{BasicAuth, Credentials, CustomHeader, Secret};

    fn page() -> Url {
        Url::parse("https://shop.com/p").unwrap()
    }

    fn site() -> SiteRequests {
        let access = Access {
            credentials: Credentials {
                basic_auth: Some(BasicAuth {
                    username: "u".into(),
                    password: Secret::new("pw"),
                }),
                headers: vec![CustomHeader {
                    name: "X-Bypass".into(),
                    value: Secret::new("tok"),
                }],
            },
            ignore_robots: false,
            user_agent: None,
        };
        let robots = RobotsRules::parse(b"User-agent: *\nDisallow: /private/\n", "CodoSEObot");
        SiteRequests::new(&access, AccessScope::new(&page(), false), Some(robots))
    }

    fn headers(pairs: &[(&str, &str)]) -> serde_json::Map<String, Value> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), Value::String((*v).to_owned())))
            .collect()
    }

    #[test]
    fn the_sites_headers_go_only_where_its_scope_covers() {
        let s = site();
        let mut p = RequestPolicy::new(&page(), &s, 150);
        let sent = headers(&[("Accept", "*/*"), ("x-bypass", "page-set")]);
        let Decision::Continue(Some(h)) =
            p.decide("https://shop.com/api", "XHR", Origin::Page, &sent)
        else {
            panic!("expected headers");
        };
        assert!(h.contains(&("Accept".into(), "*/*".into())));
        assert!(h.contains(&("X-Bypass".into(), "tok".into())));
        assert!(!h.iter().any(|(_, v)| v == "page-set"));
        assert!(
            h.iter()
                .any(|(n, v)| n == "Authorization" && v.starts_with("Basic "))
        );
        // The www twin is the site's own host too.
        assert!(matches!(
            p.decide("https://www.shop.com/x", "Script", Origin::Page, &sent),
            Decision::Continue(Some(_))
        ));
        // Another host, plain http on an https site, and a URL with its own userinfo: nothing.
        for other in [
            "https://cdn.other.com/app.js",
            "http://shop.com/api",
            "https://a:b@shop.com/api",
            "https://shop.com.evil.com/api",
        ] {
            assert_eq!(
                p.decide(other, "Script", Origin::Page, &sent),
                Decision::Continue(None),
                "{other}"
            );
        }
    }

    #[test]
    fn robots_txt_is_kept_on_the_sites_own_host() {
        let s = site();
        let mut p = RequestPolicy::new(&page(), &s, 150);
        let none = serde_json::Map::new();
        assert_eq!(
            p.decide(
                "https://shop.com/private/app.js",
                "Script",
                Origin::Page,
                &none
            ),
            Decision::Fail { robots: true }
        );
        assert_eq!(
            p.decide(
                "https://shop.com/private/data.json",
                "Fetch",
                Origin::Page,
                &none
            ),
            Decision::Fail { robots: false }
        );
        // The page itself was checked before rendering.
        assert!(matches!(
            p.decide(
                "https://shop.com/private/page",
                "Document",
                Origin::Navigation,
                &none
            ),
            Decision::Continue(_)
        ));
        // Another host's files are not judged by this robots.txt.
        assert!(matches!(
            p.decide(
                "https://cdn.com/private/app.js",
                "Script",
                Origin::Page,
                &none
            ),
            Decision::Continue(None)
        ));
        assert_eq!(p.stats.robots_blocked, 1);
        assert_eq!(p.stats.blocked, 2);
        assert_eq!(p.stats.requests, 4);
    }

    #[test]
    fn skipped_types_and_the_request_cap() {
        let s = SiteRequests::none();
        let mut p = RequestPolicy::new(&page(), &s, 3);
        let none = serde_json::Map::new();
        assert_eq!(
            p.decide("https://shop.com/a.png", "Image", Origin::Page, &none),
            Decision::Fail { robots: false }
        );
        assert_eq!(
            p.decide("https://shop.com/a.woff2", "Font", Origin::Page, &none),
            Decision::Fail { robots: false }
        );
        assert_eq!(
            p.decide("https://shop.com/a.js", "Script", Origin::Page, &none),
            Decision::Continue(None)
        );
        assert_eq!(
            p.decide("https://shop.com/b.js", "Script", Origin::Page, &none),
            Decision::Fail { robots: false }
        );
        assert_eq!(
            p.decide("not a url", "Script", Origin::Page, &none),
            Decision::Fail { robots: false }
        );
    }

    #[test]
    fn children_and_later_navigations() {
        let s = site();
        let mut p = RequestPolicy::new(&page(), &s, 150);
        let none = serde_json::Map::new();
        // A third-party iframe asking for the site's API gets nothing added.
        assert_eq!(
            p.decide(
                "https://shop.com/api",
                "XHR",
                Origin::Child { credentials: false },
                &none
            ),
            Decision::Continue(None)
        );
        // A same-site worker does, by the same per-URL rule.
        assert!(matches!(
            p.decide(
                "https://shop.com/api",
                "XHR",
                Origin::Child { credentials: true },
                &none
            ),
            Decision::Continue(Some(_))
        ));
        assert_eq!(
            p.decide(
                "https://cdn.com/x.js",
                "Script",
                Origin::Child { credentials: true },
                &none
            ),
            Decision::Continue(None)
        );
        // robots.txt holds for children and for later navigations.
        assert_eq!(
            p.decide(
                "https://shop.com/private/a.js",
                "Script",
                Origin::Child { credentials: true },
                &none
            ),
            Decision::Fail { robots: true }
        );
        assert_eq!(
            p.decide(
                "https://shop.com/private/next",
                "Document",
                Origin::LaterNavigation,
                &none
            ),
            Decision::StopNavigation
        );
        assert!(matches!(
            p.decide(
                "https://shop.com/next",
                "Document",
                Origin::LaterNavigation,
                &none
            ),
            Decision::Continue(_)
        ));
        // Too long to be a URL the crawl would keep.
        let long = format!("https://shop.com/{}", "a".repeat(3000));
        assert_eq!(
            p.decide(&long, "XHR", Origin::Page, &none),
            Decision::Fail { robots: false }
        );
        assert!(p.in_scope("https://www.shop.com/x"));
        assert!(!p.in_scope("https://ads.com/frame"));
        assert!(!p.in_scope(&long));
    }

    #[test]
    fn debug_never_shows_a_credential() {
        let shown = format!("{:?}", site());
        assert!(!shown.contains("tok") && !shown.contains("pw"));
        assert!(shown.contains("X-Bypass"));
    }
}
