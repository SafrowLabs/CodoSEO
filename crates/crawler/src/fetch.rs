//! HTTP fetching with hand-followed redirects, body caps and timeouts.

use std::collections::HashSet;
use std::error::Error as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant, SystemTime};

use base64::Engine as _;
use bytes::Bytes;
use codoseo_core::access::{Access, AccessScope};
use codoseo_core::crawl::{AddressPolicy, CrawlLimits, USER_AGENT};
use reqwest::header::{
    AUTHORIZATION, CONTENT_LENGTH, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue, LOCATION,
    USER_AGENT as USER_AGENT_HEADER,
};
use reqwest::redirect::Policy;
use url::Url;

use crate::botauth::{self, BotAuth};
use crate::guard::{GuardError, GuardedResolver, SystemLookup, check_url};

#[derive(Debug, Clone)]
pub struct FetcherConfig {
    pub user_agent: String,
    pub address_policy: AddressPolicy,
    pub request_timeout: Duration,
    pub connect_timeout: Duration,
    pub max_redirects: u8,
    pub max_body_bytes: usize,
    /// The site's access settings, sent on every request (each redirect hop judged on its own)
    /// to a URL their scope covers, and on no other.
    pub access: Option<Arc<FetchAccess>>,
    /// The longest address a redirect may lead to, in bytes; a longer one ends the chain with
    /// [`FetchError::RedirectTooLong`]. `None` (crawls, the default) follows any length.
    pub max_url_len: Option<usize>,
    /// Signs every request that goes out as CodoSEObot (see [`botauth::signs_user_agent`]), each
    /// redirect hop for its own host. [`FetcherConfig::new`] takes the signer the process
    /// installed at startup ([`botauth::install`]), so no caller has to remember it; `None`
    /// (no key configured, or a caller that must not sign) sends requests exactly as before.
    pub bot_auth: Option<Arc<BotAuth>>,
}

/// A site's access settings ready to send: the basic auth and custom headers, and the user agent
/// for the site's own hosts. [`AccessScope`] decides which requests carry them. `Debug` shows
/// the scope and the header names only.
pub struct FetchAccess {
    scope: AccessScope,
    headers: HeaderMap,
    user_agent: Option<HeaderValue>,
    basic_auth: bool,
    /// Basic auth or a custom header is set (not only a user agent).
    credentials: bool,
}

impl std::fmt::Debug for FetchAccess {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FetchAccess")
            .field("scope", &self.scope)
            .field("headers", &self.headers.keys().collect::<Vec<_>>())
            .field("user_agent", &self.user_agent.is_some())
            .finish()
    }
}

impl FetchAccess {
    /// `None` when `access` sends nothing (no credentials, no user agent). Values that can't be
    /// sent as headers (the settings were validated, so only a hand-edited value) are an error
    /// that names the header, never its value.
    pub fn new(access: &Access, scope: AccessScope) -> Result<Option<FetchAccess>, String> {
        let creds = &access.credentials;
        if creds.is_empty() && access.user_agent.is_none() {
            return Ok(None);
        }
        let mut headers = HeaderMap::new();
        for h in &creds.headers {
            let name = HeaderName::from_bytes(h.name.as_bytes())
                .map_err(|_| format!("{} is not a header name", h.name))?;
            let mut value = HeaderValue::from_str(h.value.expose())
                .map_err(|_| format!("the value of {} can't be sent", h.name))?;
            value.set_sensitive(true);
            headers.insert(name, value);
        }
        if let Some(auth) = &creds.basic_auth {
            let pair = format!("{}:{}", auth.username, auth.password.expose());
            let encoded = base64::engine::general_purpose::STANDARD.encode(pair);
            let mut value = HeaderValue::from_str(&format!("Basic {encoded}"))
                .map_err(|_| "the username or password can't be sent".to_owned())?;
            value.set_sensitive(true);
            headers.insert(AUTHORIZATION, value);
        }
        let user_agent = access
            .user_agent
            .as_deref()
            .map(|ua| HeaderValue::from_str(ua).map_err(|_| "the user agent can't be sent"))
            .transpose()?;
        Ok(Some(FetchAccess {
            scope,
            headers,
            user_agent,
            basic_auth: creds.basic_auth.is_some(),
            credentials: !creds.is_empty(),
        }))
    }

    /// Whether a request to `url` carries the access settings.
    pub fn applies(&self, url: &Url) -> bool {
        self.scope.applies(url)
    }
}

impl FetcherConfig {
    pub fn new(address_policy: AddressPolicy) -> Self {
        let limits = CrawlLimits::default();
        FetcherConfig {
            user_agent: USER_AGENT.to_owned(),
            address_policy,
            request_timeout: limits.request_timeout,
            connect_timeout: Duration::from_secs(10),
            max_redirects: limits.max_redirects,
            max_body_bytes: limits.max_page_bytes,
            access: None,
            max_url_len: None,
            bot_auth: botauth::installed(),
        }
    }
}

/// One redirect hop: the status returned and the URL that returned it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hop {
    pub status: u16,
    pub url: Url,
}

#[derive(Debug, Clone)]
pub struct FetchResult {
    pub final_url: Url,
    pub status: u16,
    pub chain: Vec<Hop>,
    pub headers: HeaderMap,
    pub content_type: Option<String>,
    pub x_robots_tag: Option<String>,
    /// Time from sending the final request to receiving its headers.
    pub response_ms: u32,
    pub size_bytes: u64,
    /// `None` when the body wasn't read (not HTML for `fetch`).
    pub body: Option<Bytes>,
    pub truncated: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum FetchError {
    #[error("blocked: {0}")]
    Blocked(String),
    #[error("request timed out")]
    Timeout,
    #[error("connection failed: {0}")]
    Connect(String),
    #[error("more than the allowed number of redirects")]
    TooManyRedirects { chain: Vec<Hop> },
    #[error("redirect loop")]
    RedirectLoop { chain: Vec<Hop> },
    #[error("invalid redirect target: {location}")]
    InvalidRedirect { location: String },
    /// A redirect led to an address longer than [`FetcherConfig::max_url_len`]; `chain` ends
    /// with the hop that gave it.
    #[error("a redirect leads to an address longer than allowed")]
    RedirectTooLong { chain: Vec<Hop> },
    #[error("request failed: {0}")]
    Http(String),
    #[error("could not build HTTP client: {0}")]
    Client(String),
}

impl From<GuardError> for FetchError {
    fn from(e: GuardError) -> Self {
        FetchError::Blocked(e.to_string())
    }
}

pub struct Fetcher {
    client: reqwest::Client,
    cfg: FetcherConfig,
    /// Requests sent so far, every redirect hop counted.
    sent: AtomicU32,
}

enum BodyMode {
    HtmlOnly,
    Any(usize),
}

impl Fetcher {
    pub fn new(cfg: FetcherConfig) -> Result<Self, FetchError> {
        let mut builder = reqwest::Client::builder()
            .redirect(Policy::none())
            .user_agent(cfg.user_agent.clone())
            .timeout(cfg.request_timeout)
            .connect_timeout(cfg.connect_timeout)
            .no_proxy();
        if cfg.address_policy == AddressPolicy::Public {
            builder = builder.dns_resolver(GuardedResolver::new(SystemLookup));
        }
        let client = builder
            .build()
            .map_err(|e| FetchError::Client(e.to_string()))?;
        Ok(Fetcher {
            client,
            cfg,
            sent: AtomicU32::new(0),
        })
    }

    /// A fetcher whose client resolves names without the address guard, while every hop's
    /// address check ([`check_url`]) still follows `cfg.address_policy`: lets a unit test start a
    /// chain at a local name and see the guard refuse a private address further down it.
    #[cfg(test)]
    pub(crate) fn without_dns_guard(cfg: FetcherConfig) -> Result<Self, FetchError> {
        let client = reqwest::Client::builder()
            .redirect(Policy::none())
            .user_agent(cfg.user_agent.clone())
            .timeout(cfg.request_timeout)
            .no_proxy()
            .build()
            .map_err(|e| FetchError::Client(e.to_string()))?;
        Ok(Fetcher {
            client,
            cfg,
            sent: AtomicU32::new(0),
        })
    }

    /// Requests this fetcher has sent, every redirect hop counted.
    pub fn requests(&self) -> u32 {
        self.sent.load(Ordering::Relaxed)
    }

    /// Whether the site's access settings hold credentials (basic auth or a custom header): the
    /// site is behind a password or a protection, so an address that gets none of them (another
    /// scheme, say) may answer 401 or 403 for that reason alone.
    pub fn has_credentials(&self) -> bool {
        self.cfg.access.as_ref().is_some_and(|a| a.credentials)
    }

    /// Whether a request to `url` would carry the credentials.
    pub fn sends_credentials_to(&self, url: &Url) -> bool {
        self.cfg
            .access
            .as_ref()
            .is_some_and(|a| a.credentials && a.applies(url))
    }

    /// Whether a request to `url` would carry basic auth: a 401 from it then means the username
    /// or password was refused, not that the site wants one.
    pub fn sends_basic_auth_to(&self, url: &Url) -> bool {
        self.cfg
            .access
            .as_ref()
            .is_some_and(|a| a.basic_auth && a.applies(url))
    }

    /// Fetches a page. Only HTML bodies are read, up to the configured cap.
    pub async fn fetch(&self, url: &Url) -> Result<FetchResult, FetchError> {
        self.run(url, BodyMode::HtmlOnly, None, true).await
    }

    /// Fetches any resource (robots.txt, sitemaps) and reads up to `max_bytes` of its body.
    pub async fn fetch_raw(&self, url: &Url, max_bytes: usize) -> Result<FetchResult, FetchError> {
        self.run(url, BodyMode::Any(max_bytes), None, true).await
    }

    /// Like [`Fetcher::fetch_raw`], without following redirects: a 3xx comes back as it is, its
    /// `Location` in `headers`, so the caller can decide (by robots.txt, say) whether to go on.
    pub async fn fetch_raw_once(
        &self,
        url: &Url,
        max_bytes: usize,
    ) -> Result<FetchResult, FetchError> {
        self.run(url, BodyMode::Any(max_bytes), None, false).await
    }

    /// Like [`Fetcher::fetch_raw`], sending `headers` on every request of the redirect chain.
    /// They take precedence over the client's defaults, so a `User-Agent` here replaces the
    /// configured one. The address check still runs on every hop.
    pub async fn fetch_with(
        &self,
        url: &Url,
        headers: &HeaderMap,
        max_bytes: usize,
    ) -> Result<FetchResult, FetchError> {
        self.run(url, BodyMode::Any(max_bytes), Some(headers), true)
            .await
    }

    async fn run(
        &self,
        start: &Url,
        mode: BodyMode,
        headers: Option<&HeaderMap>,
        follow: bool,
    ) -> Result<FetchResult, FetchError> {
        let mut current = start.clone();
        let mut chain: Vec<Hop> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        loop {
            check_url(&current, self.cfg.address_policy)?;
            seen.insert(current.as_str().to_owned());

            let sent = Instant::now();
            let mut req = self.client.get(current.clone());
            // The user agent this hop goes out with, last setting wins as on the wire.
            let mut user_agent = self.cfg.user_agent.as_bytes();
            // Signature headers someone else already set on this request.
            let mut preset_signature = false;
            // Judged on every hop, so a redirect to another host, or down to plain http, never
            // carries them.
            if let Some(access) = &self.cfg.access
                && access.applies(&current)
            {
                req = req.headers(access.headers.clone());
                preset_signature |= has_signature_headers(&access.headers);
                if let Some(ua) = &access.user_agent {
                    req = req.header(USER_AGENT_HEADER, ua.clone());
                    user_agent = ua.as_bytes();
                }
            }
            if let Some(headers) = headers {
                req = req.headers(headers.clone());
                preset_signature |= has_signature_headers(headers);
                if let Some(ua) = headers.get(USER_AGENT_HEADER) {
                    user_agent = ua.as_bytes();
                }
            }
            // Signed for this hop's own host, made just before it is sent.
            if let Some(auth) = &self.cfg.bot_auth
                && !preset_signature
                && botauth::signs_user_agent(user_agent)
                && let Some(signed) = auth.sign_request(&current, SystemTime::now())
            {
                req = req
                    .header(SIGNATURE_AGENT, signed.signature_agent)
                    .header(SIGNATURE_INPUT, signed.signature_input)
                    .header(SIGNATURE, signed.signature);
            }
            self.sent.fetch_add(1, Ordering::Relaxed);
            let resp = req.send().await.map_err(map_err)?;
            let response_ms = sent.elapsed().as_millis().min(u32::MAX as u128) as u32;
            let status = resp.status().as_u16();

            if follow
                && resp.status().is_redirection()
                && let Some(location) = resp.headers().get(LOCATION)
            {
                if let Some(max) = self.cfg.max_url_len
                    && location.len() > max
                {
                    chain.push(Hop {
                        status,
                        url: current,
                    });
                    return Err(FetchError::RedirectTooLong { chain });
                }
                let location = String::from_utf8_lossy(location.as_bytes()).into_owned();
                let next = current
                    .join(&location)
                    .ok()
                    .filter(|u| matches!(u.scheme(), "http" | "https"))
                    .ok_or(FetchError::InvalidRedirect { location })?;
                chain.push(Hop {
                    status,
                    url: current,
                });
                // Resolved and percent-encoded, it can be longer than the header was.
                if self
                    .cfg
                    .max_url_len
                    .is_some_and(|max| next.as_str().len() > max)
                {
                    return Err(FetchError::RedirectTooLong { chain });
                }
                if seen.contains(next.as_str()) {
                    return Err(FetchError::RedirectLoop { chain });
                }
                if chain.len() > usize::from(self.cfg.max_redirects) {
                    return Err(FetchError::TooManyRedirects { chain });
                }
                current = next;
                continue;
            }

            return self.finish(current, chain, resp, response_ms, mode).await;
        }
    }

    async fn finish(
        &self,
        final_url: Url,
        chain: Vec<Hop>,
        mut resp: reqwest::Response,
        response_ms: u32,
        mode: BodyMode,
    ) -> Result<FetchResult, FetchError> {
        let headers = resp.headers().clone();
        let content_type = header_str(&headers, CONTENT_TYPE.as_str());
        let x_robots_tag = joined(&headers, "x-robots-tag");
        let declared_len = headers
            .get(CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<u64>().ok());

        let cap = match mode {
            BodyMode::Any(max) => Some(max),
            BodyMode::HtmlOnly if is_html(content_type.as_deref()) => Some(self.cfg.max_body_bytes),
            BodyMode::HtmlOnly => None,
        };

        let (body, truncated, read) = match cap {
            None => (None, false, 0),
            Some(cap) => {
                // Size the buffer from Content-Length and never let it grow past
                // the cap, so a capped body holds `cap` bytes, not the next power of two.
                let initial = declared_len.map_or(64 * 1024, |len| len as usize).min(cap);
                let mut buf: Vec<u8> = Vec::with_capacity(initial);
                let mut truncated = false;
                while let Some(chunk) = resp.chunk().await.map_err(map_err)? {
                    let take = chunk.len().min(cap - buf.len());
                    let needed = buf.len() + take;
                    if needed > buf.capacity() {
                        let target = (buf.capacity() * 2).max(needed).min(cap);
                        buf.reserve_exact(target - buf.len());
                    }
                    buf.extend_from_slice(&chunk[..take]);
                    if take < chunk.len() {
                        truncated = true;
                        break;
                    }
                }
                let read = buf.len() as u64;
                (Some(Bytes::from(buf)), truncated, read)
            }
        };

        Ok(FetchResult {
            final_url,
            status: resp.status().as_u16(),
            chain,
            headers,
            content_type,
            x_robots_tag,
            response_ms,
            size_bytes: declared_len.unwrap_or(read),
            body,
            truncated,
        })
    }
}

/// The request headers of a Web Bot Auth signature.
pub const SIGNATURE_AGENT: &str = "signature-agent";
pub const SIGNATURE_INPUT: &str = "signature-input";
pub const SIGNATURE: &str = "signature";

/// Whether `headers` already hold any of the signature headers (a site's custom header, say):
/// the request is then sent as configured, unsigned by us, rather than with two signatures.
fn has_signature_headers(headers: &HeaderMap) -> bool {
    [SIGNATURE_AGENT, SIGNATURE_INPUT, SIGNATURE]
        .iter()
        .any(|name| headers.contains_key(*name))
}

pub(crate) fn is_html(content_type: Option<&str>) -> bool {
    match content_type {
        None => true,
        Some(ct) => {
            let mime = ct
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            mime == "text/html" || mime == "application/xhtml+xml"
        }
    }
}

/// The longest header value kept (`Content-Type`, `X-Robots-Tag`, all its values joined), in
/// bytes, as a page's title and description are capped.
pub const MAX_HEADER_TEXT: usize = 1000;

fn header_str(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(|v| clip(v, MAX_HEADER_TEXT).to_owned())
}

fn joined(headers: &HeaderMap, name: &str) -> Option<String> {
    let values: Vec<&str> = headers
        .get_all(name)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .collect();
    (!values.is_empty()).then(|| clip(&values.join(", "), MAX_HEADER_TEXT).to_owned())
}

/// `s` cut to at most `max` bytes, at a character boundary.
pub(crate) fn clip(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn map_err(e: reqwest::Error) -> FetchError {
    let mut source = e.source();
    while let Some(s) = source {
        if let Some(guard) = s.downcast_ref::<GuardError>() {
            return FetchError::Blocked(guard.to_string());
        }
        source = s.source();
    }
    if e.is_timeout() {
        FetchError::Timeout
    } else if e.is_connect() {
        FetchError::Connect(error_chain(&e))
    } else {
        FetchError::Http(error_chain(&e))
    }
}

fn error_chain(e: &reqwest::Error) -> String {
    let mut msg = e.to_string();
    let mut source = e.source();
    while let Some(s) = source {
        msg.push_str(": ");
        msg.push_str(&s.to_string());
        source = s.source();
    }
    msg
}
