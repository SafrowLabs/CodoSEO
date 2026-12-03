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
//! | past [`RenderOptions::max_requests`] | failed |
//! | not http or https | passed on untouched |
//! | images, media, fonts, pings, prefetches, CSP reports | failed |
//! | on the page's own host, disallowed by the site's robots.txt (not the page itself) | failed; counted in `robots_blocked` when it is a script or stylesheet |
//! | covered by the site's access scope | passed on with the site's headers (basic auth, custom headers, user agent) |
//! | anything else | passed on as the page sent it |
//!
//! Proxy challenges are answered with the page's proxy credential (a bounded number of times);
//! server challenges are cancelled. Dialogs are dismissed, popups closed, and a crash, a flood
//! of events or the deadline ends the page. The snapshot is taken in an isolated world (the page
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
}

/// The per-page request rules of the table in the module doc, and their counts.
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

    /// The decision for one request. `main_document` is the page's own navigation (its URL
    /// and redirect hops), which robots.txt was checked for before rendering. `headers` are
    /// the ones the page sent.
    pub fn decide(
        &mut self,
        url: &str,
        resource_type: &str,
        main_document: bool,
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
        if self.stats.requests > self.max_requests {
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
        if !main_document
            && host_key(&url) == self.host
            && self
                .site
                .robots
                .as_ref()
                .is_some_and(|r| !r.allowed(url.as_str()))
        {
            let counted = matches!(resource_type, "Script" | "Stylesheet");
            return fail(&mut self.stats, counted);
        }
        let covered = self.site.scope.as_ref().is_some_and(|s| s.applies(&url));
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

/// Renders `opts.url` with `cdp`, one page at a time per connection.
pub async fn render(cdp: &Cdp, opts: &RenderOptions) -> Result<Rendered, RenderError> {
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
    let result = tokio::time::timeout(opts.deadline, render_in(cdp, &ctx, opts)).await;
    // Whatever happened, the context goes, and every page and connection with it.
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

async fn render_in(cdp: &Cdp, ctx: &str, opts: &RenderOptions) -> Result<Rendered, RenderError> {
    let started = Instant::now();
    cdp.call(
        None,
        "Browser.setDownloadBehavior",
        json!({ "behavior": "deny", "browserContextId": ctx }),
    )
    .await?;
    let mut browser_events = cdp.events(None);
    cdp.call(
        None,
        "Target.setDiscoverTargets",
        json!({ "discover": true }),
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
    let attached = cdp
        .call(
            None,
            "Target.attachToTarget",
            json!({ "targetId": target, "flatten": true }),
        )
        .await?;
    let session = attached["sessionId"]
        .as_str()
        .ok_or_else(|| RenderError::Snapshot("no session".into()))?
        .to_owned();
    let s = Some(session.as_str());
    let mut events = cdp.events(s);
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
        let tree = cdp.call(s, "Page.getFrameTree", json!({})).await?;
        let frame = tree["frameTree"]["frame"]["id"]
            .as_str()
            .unwrap_or(&target)
            .to_owned();

        let mut policy = RequestPolicy::new(&opts.url, &opts.site, opts.max_requests);
        let mut proxy_auths = 0u32;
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
            // Biased: the browser's own events (popups, crashes) first, then the page's, so a
            // popup announced before the page settled is always closed.
            tokio::select! {
                biased;
                ev = browser_events.rx.recv() => {
                    let Some(ev) = ev else { return Err(CdpError::Closed.into()) };
                    let info = &ev.params["targetInfo"];
                    // Popups only: an out-of-process iframe is a target of its own too, and
                    // closing one closes the page around it.
                    if ev.method == "Target.targetCreated"
                        && info["type"] == "page"
                        && info["browserContextId"].as_str() == Some(ctx)
                        && info["targetId"].as_str() != Some(target.as_str())
                        && let Some(popup) = info["targetId"].as_str()
                    {
                        let _ = cdp.call(None, "Target.closeTarget", json!({ "targetId": popup })).await;
                    }
                    if ev.method == "Target.targetCrashed" && info["targetId"].as_str() == Some(target.as_str()) {
                        return Err(RenderError::Crashed);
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
                }
                ev = events.rx.recv() => {
                    let Some(ev) = ev else { return Err(CdpError::Closed.into()) };
                    match ev.method.as_str() {
                        "Fetch.requestPaused" => {
                            let p = &ev.params;
                            let id = p["requestId"].as_str().unwrap_or("").to_owned();
                            let rtype = p["resourceType"].as_str().unwrap_or("");
                            let main = rtype == "Document" && p["frameId"].as_str() == Some(frame.as_str());
                            let empty = serde_json::Map::new();
                            let headers = p["request"]["headers"].as_object().unwrap_or(&empty);
                            let url = p["request"]["url"].as_str().unwrap_or("");
                            match policy.decide(url, rtype, main, headers) {
                                Decision::Continue(None) => {
                                    cdp.call(s, "Fetch.continueRequest", json!({ "requestId": id })).await?;
                                }
                                Decision::Continue(Some(h)) => {
                                    let h: Vec<Value> = h.into_iter().map(|(n, v)| json!({ "name": n, "value": v })).collect();
                                    cdp.call(s, "Fetch.continueRequest", json!({ "requestId": id, "headers": h })).await?;
                                }
                                Decision::Fail { .. } => {
                                    cdp.call(s, "Fetch.failRequest", json!({ "requestId": id, "errorReason": "BlockedByClient" })).await?;
                                }
                            }
                        }
                        "Fetch.authRequired" => {
                            let p = &ev.params;
                            let id = p["requestId"].as_str().unwrap_or("").to_owned();
                            let proxy = p["authChallenge"]["source"].as_str() == Some("Proxy");
                            let response = if proxy && proxy_auths < MAX_PROXY_AUTH {
                                proxy_auths += 1;
                                json!({ "response": "ProvideCredentials", "username": opts.proxy_user, "password": opts.proxy_pass })
                            } else {
                                json!({ "response": "CancelAuth" })
                            };
                            cdp.call(s, "Fetch.continueWithAuth", json!({ "requestId": id, "authChallengeResponse": response })).await?;
                        }
                        "Page.lifecycleEvent" => {
                            let p = &ev.params;
                            if p["frameId"].as_str() == Some(frame.as_str())
                                && lifecycle.len() < 64
                                && let (Some(l), Some(n)) = (p["loaderId"].as_str(), p["name"].as_str())
                            {
                                lifecycle.push((l.to_owned(), n.to_owned()));
                            }
                        }
                        "Page.javascriptDialogOpening" => {
                            cdp.call(s, "Page.handleJavaScriptDialog", json!({ "accept": false })).await?;
                        }
                        "Inspector.targetCrashed" => return Err(RenderError::Crashed),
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

        let (final_url, html, truncated) = snapshot(cdp, s, &frame, opts.max_html_chars).await?;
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
    cdp.forget(s);
    outcome
}

/// The document as it stands, from an isolated world.
async fn snapshot(
    cdp: &Cdp,
    s: Option<&str>,
    frame: &str,
    max_chars: u32,
) -> Result<(String, String, bool), RenderError> {
    let world = cdp
        .call(
            s,
            "Page.createIsolatedWorld",
            json!({ "frameId": frame, "worldName": "codoseo-render" }),
        )
        .await?;
    let context = world["executionContextId"]
        .as_i64()
        .ok_or_else(|| RenderError::Snapshot("no isolated world".into()))?;
    let expression = format!(
        "(() => {{ const d = document; const h = d.documentElement ? d.documentElement.outerHTML : ''; \
         const max = {max_chars}; return JSON.stringify({{ url: String(d.URL).slice(0, 4096), \
         html: h.length > max ? h.slice(0, max) : h, cut: h.length > max }}); }})()"
    );
    let r = cdp
        .call_within(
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
        .await
        .map_err(|e| match e {
            CdpError::Timeout(_) => {
                RenderError::Snapshot("the page's scripts never yielded".into())
            }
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
        let Decision::Continue(Some(h)) = p.decide("https://shop.com/api", "XHR", false, &sent)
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
            p.decide("https://www.shop.com/x", "Script", false, &sent),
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
                p.decide(other, "Script", false, &sent),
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
            p.decide("https://shop.com/private/app.js", "Script", false, &none),
            Decision::Fail { robots: true }
        );
        assert_eq!(
            p.decide("https://shop.com/private/data.json", "Fetch", false, &none),
            Decision::Fail { robots: false }
        );
        // The page itself was checked before rendering.
        assert!(matches!(
            p.decide("https://shop.com/private/page", "Document", true, &none),
            Decision::Continue(_)
        ));
        // Another host's files are not judged by this robots.txt.
        assert!(matches!(
            p.decide("https://cdn.com/private/app.js", "Script", false, &none),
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
            p.decide("https://shop.com/a.png", "Image", false, &none),
            Decision::Fail { robots: false }
        );
        assert_eq!(
            p.decide("https://shop.com/a.woff2", "Font", false, &none),
            Decision::Fail { robots: false }
        );
        assert_eq!(
            p.decide("https://shop.com/a.js", "Script", false, &none),
            Decision::Continue(None)
        );
        assert_eq!(
            p.decide("https://shop.com/b.js", "Script", false, &none),
            Decision::Fail { robots: false }
        );
        assert_eq!(
            p.decide("not a url", "Script", false, &none),
            Decision::Fail { robots: false }
        );
    }

    #[test]
    fn debug_never_shows_a_credential() {
        let shown = format!("{:?}", site());
        assert!(!shown.contains("tok") && !shown.contains("pw"));
        assert!(shown.contains("X-Bypass"));
    }
}
