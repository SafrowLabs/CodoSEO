//! How a crawl gets into a site that isn't open to everyone yet: a staging address behind a
//! password, a preview protected by a bypass header, a robots.txt that blocks every robot.
//!
//! - [`BasicAuth`]: a username and password sent as HTTP basic auth.
//! - [`CustomHeader`]: up to [`MAX_HEADERS`] request headers, such as a Cloudflare Access or
//!   Vercel protection bypass token.
//! - `ignore_robots`: fetch the pages robots.txt disallows. robots.txt is still read and
//!   reported, so the audit keeps saying what it would block once the site is live.
//! - `user_agent`: what the crawler calls itself on the site's own hosts. The hosted app offers
//!   only [`UserAgentChoice`] presets, each of which keeps a `CodoSEObot` token so the requests
//!   stay traceable; the CLI may set any string.
//!
//! Every one of them reaches only the site's own hosts ([`AccessScope`]): the start host, its
//! `www.` twin and, when the crawl settings take them in, the hosts below it. A redirect to any
//! other host, a link check on another site and a sitemap elsewhere get none of it. Over `https`,
//! nothing is ever sent on a plain `http` request.
//!
//! The password and the header values are credentials: [`Secret`] keeps them out of `Debug`, and
//! no type here implements `Serialize`, so they can't end up in a report, an export or an API
//! answer by accident. The store seals them with [`Credentials::to_sealed_json`].

use std::fmt;

use url::{Host, Url};

use crate::crawl::USER_AGENT;
use crate::crawl_settings::SettingsError;

/// Most custom headers.
pub const MAX_HEADERS: usize = 5;
/// Longest header name.
pub const MAX_HEADER_NAME: usize = 64;
/// Longest header value.
pub const MAX_HEADER_VALUE: usize = 2048;
/// Longest basic auth username, and longest password.
pub const MAX_AUTH_LEN: usize = 256;
/// Longest user agent the CLI accepts.
pub const MAX_USER_AGENT: usize = 512;

/// What every preset user agent ends with, so a request can be traced back to us: the product
/// token and the bot page, without a second `(compatible; …)` clause after the one a search
/// engine preset already has.
pub const BOT_TOKEN: &str = "CodoSEObot/1.0 (+https://codoseo.com/bot)";

/// A credential: never printed by `Debug`, never serialized.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    pub fn new(value: impl Into<String>) -> Secret {
        Secret(value.into())
    }

    /// The value itself, for the one place that sends it.
    pub fn expose(&self) -> &str {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(..)")
    }
}

/// HTTP basic auth (RFC 7617).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BasicAuth {
    pub username: String,
    pub password: Secret,
}

/// One request header the owner asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomHeader {
    pub name: String,
    pub value: Secret,
}

/// The credentials of a site: what is sealed at rest.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Credentials {
    pub basic_auth: Option<BasicAuth>,
    pub headers: Vec<CustomHeader>,
}

impl Credentials {
    pub fn is_empty(&self) -> bool {
        self.basic_auth.is_none() && self.headers.is_empty()
    }

    /// Checks the username, the password and every header. Every problem is listed; no message
    /// repeats a value that could be secret.
    pub fn validate(&self) -> Result<(), Vec<SettingsError>> {
        let mut errors = Vec::new();
        if let Some(auth) = &self.basic_auth {
            if let Some(why) = username_problem(&auth.username) {
                errors.push(SettingsError {
                    field: "basic_auth",
                    message: why,
                });
            }
            if let Some(why) = password_problem(auth.password.expose()) {
                errors.push(SettingsError {
                    field: "basic_auth",
                    message: why,
                });
            }
        }
        if self.headers.len() > MAX_HEADERS {
            errors.push(SettingsError {
                field: "headers",
                message: format!("At most {MAX_HEADERS} headers can be added."),
            });
        }
        let mut seen: Vec<String> = Vec::new();
        for h in &self.headers {
            if let Some(why) = header_name_problem(&h.name) {
                errors.push(SettingsError {
                    field: "headers",
                    message: why,
                });
            } else {
                let lower = h.name.to_ascii_lowercase();
                if seen.contains(&lower) {
                    errors.push(SettingsError {
                        field: "headers",
                        message: format!("{} is listed twice.", h.name),
                    });
                }
                seen.push(lower);
            }
            if let Some(why) = header_value_problem(h.value.expose()) {
                errors.push(SettingsError {
                    field: "headers",
                    message: format!("The value of {}: {why}", printable_name(&h.name)),
                });
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }

    /// The JSON the store seals. Only this and [`Credentials::from_sealed_json`] see the
    /// secrets as JSON; nothing serializes these types otherwise.
    pub fn to_sealed_json(&self) -> Vec<u8> {
        let auth = self.basic_auth.as_ref().map(
            |a| serde_json::json!({ "username": a.username, "password": a.password.expose() }),
        );
        let headers: Vec<serde_json::Value> = self
            .headers
            .iter()
            .map(|h| serde_json::json!({ "name": h.name, "value": h.value.expose() }))
            .collect();
        serde_json::json!({ "v": 1, "basic_auth": auth, "headers": headers })
            .to_string()
            .into_bytes()
    }

    /// Reads what [`Credentials::to_sealed_json`] wrote. `None` for anything else.
    pub fn from_sealed_json(bytes: &[u8]) -> Option<Credentials> {
        let v: serde_json::Value = serde_json::from_slice(bytes).ok()?;
        let basic_auth = match v.get("basic_auth") {
            None | Some(serde_json::Value::Null) => None,
            Some(a) => Some(BasicAuth {
                username: a.get("username")?.as_str()?.to_owned(),
                password: Secret::new(a.get("password")?.as_str()?),
            }),
        };
        let headers = v
            .get("headers")?
            .as_array()?
            .iter()
            .map(|h| {
                Some(CustomHeader {
                    name: h.get("name")?.as_str()?.to_owned(),
                    value: Secret::new(h.get("value")?.as_str()?),
                })
            })
            .collect::<Option<Vec<_>>>()?;
        Some(Credentials {
            basic_auth,
            headers,
        })
    }
}

/// Everything a crawl may do differently on the site's own hosts. Carried on
/// [`crate::crawl::CrawlConfig::access`], which is never serialized. The default changes nothing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Access {
    pub credentials: Credentials,
    /// Fetch pages robots.txt disallows (robots.txt is still read and reported).
    pub ignore_robots: bool,
    /// The user agent on the site's own hosts; `None` keeps the crawl's own.
    pub user_agent: Option<String>,
}

impl Access {
    pub fn is_default(&self) -> bool {
        *self == Access::default()
    }

    /// Whether basic auth is configured: a 401 then means it was refused.
    pub fn has_basic_auth(&self) -> bool {
        self.credentials.basic_auth.is_some()
    }
}

/// The user agents the hosted app offers. Each preset other than the default ends in
/// [`BOT_TOKEN`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum UserAgentChoice {
    #[default]
    Codoseobot,
    ChromeDesktop,
    ChromeMobile,
    Googlebot,
    GooglebotSmartphone,
    Bingbot,
}

impl UserAgentChoice {
    pub const ALL: [UserAgentChoice; 6] = [
        UserAgentChoice::Codoseobot,
        UserAgentChoice::ChromeDesktop,
        UserAgentChoice::ChromeMobile,
        UserAgentChoice::Googlebot,
        UserAgentChoice::GooglebotSmartphone,
        UserAgentChoice::Bingbot,
    ];

    /// The stored name.
    pub fn slug(self) -> &'static str {
        match self {
            UserAgentChoice::Codoseobot => "codoseobot",
            UserAgentChoice::ChromeDesktop => "chrome_desktop",
            UserAgentChoice::ChromeMobile => "chrome_mobile",
            UserAgentChoice::Googlebot => "googlebot",
            UserAgentChoice::GooglebotSmartphone => "googlebot_smartphone",
            UserAgentChoice::Bingbot => "bingbot",
        }
    }

    pub fn from_slug(s: &str) -> Option<UserAgentChoice> {
        UserAgentChoice::ALL.into_iter().find(|c| c.slug() == s)
    }

    /// What the owner picks from.
    pub fn label(self) -> &'static str {
        match self {
            UserAgentChoice::Codoseobot => "CodoSEObot (default)",
            UserAgentChoice::ChromeDesktop => "Like Chrome on a computer",
            UserAgentChoice::ChromeMobile => "Like Chrome on a phone",
            UserAgentChoice::Googlebot => "Like Googlebot",
            UserAgentChoice::GooglebotSmartphone => "Like Googlebot on a phone",
            UserAgentChoice::Bingbot => "Like Bingbot",
        }
    }

    /// The `User-Agent` sent.
    pub fn user_agent(self) -> String {
        let base = match self {
            UserAgentChoice::Codoseobot => return USER_AGENT.to_owned(),
            UserAgentChoice::ChromeDesktop => {
                "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) \
                 Chrome/131.0.0.0 Safari/537.36"
            }
            UserAgentChoice::ChromeMobile => {
                "Mozilla/5.0 (Linux; Android 10; K) AppleWebKit/537.36 (KHTML, like Gecko) \
                 Chrome/131.0.0.0 Mobile Safari/537.36"
            }
            UserAgentChoice::Googlebot => {
                "Mozilla/5.0 (compatible; Googlebot/2.1; +http://www.google.com/bot.html)"
            }
            UserAgentChoice::GooglebotSmartphone => {
                "Mozilla/5.0 (Linux; Android 6.0.1; Nexus 5X Build/MMB29P) AppleWebKit/537.36 \
                 (KHTML, like Gecko) Chrome/131.0.0.0 Mobile Safari/537.36 (compatible; \
                 Googlebot/2.1; +http://www.google.com/bot.html)"
            }
            UserAgentChoice::Bingbot => {
                "Mozilla/5.0 (compatible; bingbot/2.0; +http://www.bing.com/bingbot.htm)"
            }
        };
        format!("{base} {BOT_TOKEN}")
    }

    /// Whether requests with this user agent go out as CodoSEObot, and so carry its signature
    /// when one is configured: CodoSEObot itself and the browser-like presets. The presets that
    /// borrow a search engine's bot name are sent unsigned, so a signed request never claims to
    /// be another operator's bot.
    pub fn goes_out_as_codoseobot(self) -> bool {
        match self {
            UserAgentChoice::Codoseobot
            | UserAgentChoice::ChromeDesktop
            | UserAgentChoice::ChromeMobile => true,
            UserAgentChoice::Googlebot
            | UserAgentChoice::GooglebotSmartphone
            | UserAgentChoice::Bingbot => false,
        }
    }

    /// `None` for the default, which needs no override.
    pub fn override_string(self) -> Option<String> {
        (self != UserAgentChoice::Codoseobot).then(|| self.user_agent())
    }
}

/// Which URLs a site's access settings are sent to: the site's own hosts, as the crawl's
/// internal rule sees them (host without a leading `www.`, same explicit port, the hosts below
/// it when subdomains are in scope), and never over plain `http` when the start address is
/// `https`. A URL carrying a username or password of its own gets nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccessScope {
    host: String,
    port: Option<u16>,
    below: Option<String>,
    https_only: bool,
    /// On a shared hosting suffix ([`crate::url::is_shared_host`]): the literal start host only,
    /// without its `www.` twin or anything below it, since those may belong to someone else.
    exact: Option<String>,
}

impl AccessScope {
    pub fn new(start: &Url, subdomains: bool) -> AccessScope {
        let host = host_key(start);
        let named = matches!(start.host(), Some(Host::Domain(_)));
        let shared = named && crate::url::is_shared_host(&host);
        AccessScope {
            below: (subdomains && named && !shared && !host.is_empty()).then(|| format!(".{host}")),
            exact: shared.then(|| start.host_str().unwrap_or("").to_ascii_lowercase()),
            host,
            port: start.port(),
            https_only: start.scheme() == "https",
        }
    }

    /// Whether a request to `url` may carry the access settings.
    pub fn applies(&self, url: &Url) -> bool {
        match url.scheme() {
            "https" => {}
            "http" if !self.https_only => {}
            _ => return false,
        }
        if self.host.is_empty()
            || url.port() != self.port
            || !url.username().is_empty()
            || url.password().is_some()
        {
            return false;
        }
        if let Some(exact) = &self.exact {
            return url
                .host_str()
                .is_some_and(|h| h.eq_ignore_ascii_case(exact));
        }
        let key = host_key(url);
        key == self.host || self.below.as_deref().is_some_and(|b| key.ends_with(b))
    }
}

fn host_key(url: &Url) -> String {
    let host = url.host_str().unwrap_or("").to_ascii_lowercase();
    match host.strip_prefix("www.") {
        Some(rest) => rest.to_owned(),
        None => host,
    }
}

/// Header names an owner may not set: framing and connection headers, the ones the crawler
/// manages itself, and the proxy and browser-only families. `Authorization` comes only from the
/// basic auth fields and `User-Agent` only from the user agent choice.
const REFUSED_HEADERS: [&str; 30] = [
    "host",
    "content-length",
    "transfer-encoding",
    "connection",
    "keep-alive",
    "upgrade",
    "te",
    "trailer",
    "expect",
    "authorization",
    "user-agent",
    "from",
    "accept-encoding",
    "range",
    "if-range",
    "forwarded",
    "via",
    // Headers proxies and frameworks trust for the client's address, the URL or the method.
    "x-real-ip",
    "true-client-ip",
    "cf-connecting-ip",
    "x-client-ip",
    "client-ip",
    "x-originating-ip",
    "x-cluster-client-ip",
    "x-original-url",
    "x-rewrite-url",
    "x-http-method-override",
    "x-http-method",
    "x-method-override",
    "max-forwards",
];

/// Why `name` can't be a custom header's name.
pub fn header_name_problem(name: &str) -> Option<String> {
    if name.is_empty() {
        return Some("A header needs a name.".to_owned());
    }
    if name.len() > MAX_HEADER_NAME {
        return Some(format!(
            "A header name can be at most {MAX_HEADER_NAME} characters."
        ));
    }
    if !name.bytes().all(is_token_byte) {
        return Some(format!(
            "\"{}\" is not a header name: use letters, digits and dashes.",
            printable_name(name)
        ));
    }
    let lower = name.to_ascii_lowercase();
    if lower == "authorization" {
        return Some("Use the username and password fields for Authorization.".to_owned());
    }
    if lower == "user-agent" {
        return Some("Choose the user agent in its own field.".to_owned());
    }
    if REFUSED_HEADERS.contains(&lower.as_str())
        || lower.starts_with("proxy-")
        || lower.starts_with("sec-")
        || lower.starts_with("x-forwarded-")
    {
        return Some(format!("{name} can't be set here."));
    }
    None
}

/// Why `value` can't be a custom header's value. Never quotes the value.
pub fn header_value_problem(value: &str) -> Option<String> {
    if value.is_empty() {
        return Some("it can't be empty.".to_owned());
    }
    if value.len() > MAX_HEADER_VALUE {
        return Some(format!("it can be at most {MAX_HEADER_VALUE} characters."));
    }
    if value != value.trim() {
        return Some("it can't start or end with a space.".to_owned());
    }
    if !value
        .bytes()
        .all(|b| b == b'\t' || (0x20..0x7f).contains(&b))
    {
        return Some("use plain characters only: no line breaks or accented letters.".to_owned());
    }
    None
}

fn username_problem(username: &str) -> Option<String> {
    if username.is_empty() {
        Some("Enter the username.".to_owned())
    } else if username.len() > MAX_AUTH_LEN {
        Some(format!(
            "The username can be at most {MAX_AUTH_LEN} characters."
        ))
    } else if username.contains(':') {
        Some("The username can't contain a colon.".to_owned())
    } else if username.chars().any(char::is_control) {
        Some("The username can't contain line breaks or tabs.".to_owned())
    } else {
        None
    }
}

fn password_problem(password: &str) -> Option<String> {
    if password.is_empty() {
        Some("Enter the password.".to_owned())
    } else if password.len() > MAX_AUTH_LEN {
        Some(format!(
            "The password can be at most {MAX_AUTH_LEN} characters."
        ))
    } else if password.chars().any(char::is_control) {
        Some("The password can't contain line breaks or tabs.".to_owned())
    } else {
        None
    }
}

/// Why `ua` can't be the CLI's user agent.
pub fn user_agent_problem(ua: &str) -> Option<String> {
    if ua.trim().is_empty() {
        Some("The user agent can't be empty.".to_owned())
    } else if ua.len() > MAX_USER_AGENT {
        Some(format!(
            "The user agent can be at most {MAX_USER_AGENT} characters."
        ))
    } else if !ua.bytes().all(|b| b == b'\t' || (0x20..0x7f).contains(&b)) {
        Some("The user agent can only hold plain characters.".to_owned())
    } else {
        None
    }
}

/// RFC 9110 token characters.
fn is_token_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b)
}

/// A name safe to show in a message: printable ASCII, cut short.
fn printable_name(name: &str) -> String {
    name.chars()
        .filter(|c| c.is_ascii_graphic())
        .take(MAX_HEADER_NAME)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    fn header(name: &str, value: &str) -> CustomHeader {
        CustomHeader {
            name: name.to_owned(),
            value: Secret::new(value),
        }
    }

    #[test]
    fn the_scope_is_the_start_host_and_its_www_twin_only() {
        let s = AccessScope::new(&u("https://staging.example.com/"), false);
        assert!(s.applies(&u("https://staging.example.com/a")));
        assert!(s.applies(&u("https://www.staging.example.com/a")));
        assert!(s.applies(&u("https://STAGING.example.com:443/a")));
        // Other hosts, even close ones.
        assert!(!s.applies(&u("https://example.com/")));
        assert!(!s.applies(&u("https://blog.staging.example.com/")));
        assert!(!s.applies(&u("https://staging.example.com.evil.net/")));
        assert!(!s.applies(&u("https://evilstaging.example.com/")));
        assert!(!s.applies(&u("https://other.org/")));
        // Another port, plain http after https, or a URL with its own userinfo.
        assert!(!s.applies(&u("https://staging.example.com:8443/")));
        assert!(!s.applies(&u("http://staging.example.com/")));
        assert!(!s.applies(&u("https://u:p@staging.example.com/")));
        assert!(!s.applies(&u("ftp://staging.example.com/")));
    }

    #[test]
    fn subdomains_widen_the_scope_only_below_the_start_host() {
        let s = AccessScope::new(&u("https://www.example.com/"), true);
        assert!(s.applies(&u("https://blog.example.com/")));
        assert!(s.applies(&u("https://a.b.example.com/")));
        assert!(!s.applies(&u("https://example.com.other.org/")));
        assert!(!s.applies(&u("https://notexample.com/")));
        let ip = AccessScope::new(&u("http://127.0.0.1:8080/"), true);
        assert!(ip.applies(&u("http://127.0.0.1:8080/x")));
        assert!(!ip.applies(&u("http://localhost:8080/x")));
        assert!(!ip.applies(&u("http://127.0.0.1:9090/x")));
    }

    #[test]
    fn a_shared_hosting_suffix_keeps_to_the_exact_host() {
        // www.github.io must not reach every github.io site, nor github.io itself.
        let s = AccessScope::new(&u("https://www.github.io/"), true);
        assert!(s.applies(&u("https://www.github.io/x")));
        assert!(!s.applies(&u("https://github.io/")));
        assert!(!s.applies(&u("https://someone.github.io/")));
        // A tenant gets its own host only: not its twin, not below it.
        let s = AccessScope::new(&u("https://me.github.io/"), true);
        assert!(s.applies(&u("https://me.github.io/a")));
        assert!(!s.applies(&u("https://www.me.github.io/")));
        assert!(!s.applies(&u("https://x.me.github.io/")));
        assert!(!s.applies(&u("https://you.github.io/")));
        for start in [
            "https://www.vercel.app/",
            "https://app.netlify.app/",
            "https://bucket.s3.amazonaws.com/",
        ] {
            let s = AccessScope::new(&u(start), true);
            assert!(
                !s.applies(&u(&start.replace("https://", "https://other."))),
                "{start}"
            );
        }
    }

    #[test]
    fn an_http_start_may_go_to_https_but_not_the_other_way() {
        let s = AccessScope::new(&u("http://staging.example.com/"), false);
        assert!(s.applies(&u("http://staging.example.com/")));
        assert!(s.applies(&u("https://staging.example.com/")));
    }

    #[test]
    fn dangerous_and_reserved_header_names_are_refused() {
        for bad in [
            "Host",
            "content-length",
            "Transfer-Encoding",
            "Connection",
            "Authorization",
            "Proxy-Authorization",
            "proxy-anything",
            "Sec-Fetch-Mode",
            "User-Agent",
            "X-Forwarded-For",
            "Bad Name",
            "Bad:Name",
            "",
            "Ünicode",
        ] {
            assert!(header_name_problem(bad).is_some(), "{bad:?}");
        }
        for bad in [
            "True-Client-IP",
            "CF-Connecting-IP",
            "X-Client-IP",
            "Client-IP",
            "X-Originating-IP",
            "X-Cluster-Client-IP",
            "X-Original-URL",
            "X-Rewrite-URL",
            "X-HTTP-Method-Override",
            "X-HTTP-Method",
            "X-Method-Override",
            "Max-Forwards",
            "x-real-ip",
        ] {
            assert!(header_name_problem(bad).is_some(), "{bad:?}");
        }
        for good in [
            "Cookie",
            "X-Vercel-Protection-Bypass",
            "CF-Access-Client-Id",
            "CF-Access-Client-Secret",
            "x_custom",
        ] {
            assert_eq!(header_name_problem(good), None, "{good:?}");
        }
        assert!(header_name_problem(&"a".repeat(MAX_HEADER_NAME + 1)).is_some());
    }

    #[test]
    fn header_values_refuse_line_breaks_and_never_quote_the_value() {
        for bad in ["", "a\r\nX-Evil: 1", "a\nb", " padded", "nul\0", "é"] {
            let why = header_value_problem(bad).expect(bad);
            if !bad.is_empty() {
                assert!(!why.contains(bad), "{why}");
            }
        }
        assert!(header_value_problem(&"a".repeat(MAX_HEADER_VALUE + 1)).is_some());
        assert_eq!(header_value_problem("token=abc; other=1"), None);
    }

    #[test]
    fn validation_lists_every_problem_without_the_secrets() {
        let creds = Credentials {
            basic_auth: Some(BasicAuth {
                username: "a:b".into(),
                password: Secret::new("line\nbreak-hunter2"),
            }),
            headers: vec![
                header("X-Token", "hunter2\r\nX: y"),
                header("x-token", "fine"),
                header("Host", "evil"),
                header("A", "1"),
                header("B", "1"),
                header("C", "1"),
            ],
        };
        let errors = creds.validate().unwrap_err();
        let text = format!("{errors:?}");
        assert!(!text.contains("hunter2"), "{text}");
        let fields: Vec<&str> = errors.iter().map(|e| e.field).collect();
        assert_eq!(
            fields,
            [
                "basic_auth",
                "basic_auth",
                "headers",
                "headers",
                "headers",
                "headers"
            ]
        );
        let ok = Credentials {
            basic_auth: Some(BasicAuth {
                username: "preview".into(),
                password: Secret::new("s3cret pass"),
            }),
            headers: vec![header("X-Vercel-Protection-Bypass", "abc123")],
        };
        assert_eq!(ok.validate(), Ok(()));
    }

    #[test]
    fn sealed_json_round_trips_and_debug_hides_the_secrets() {
        let creds = Credentials {
            basic_auth: Some(BasicAuth {
                username: "preview".into(),
                password: Secret::new("hunter2"),
            }),
            headers: vec![header("Cookie", "session=topsecret")],
        };
        let json = creds.to_sealed_json();
        assert_eq!(Credentials::from_sealed_json(&json), Some(creds.clone()));
        assert_eq!(Credentials::from_sealed_json(b"{}"), None);
        assert_eq!(Credentials::from_sealed_json(b"nope"), None);
        let debug = format!(
            "{:?}",
            Access {
                credentials: creds,
                ignore_robots: true,
                user_agent: None
            }
        );
        assert!(!debug.contains("hunter2"), "{debug}");
        assert!(!debug.contains("topsecret"), "{debug}");
        assert!(debug.contains("preview"));
    }

    #[test]
    fn presets_keep_the_bot_token_and_round_trip_by_slug() {
        for c in UserAgentChoice::ALL {
            assert_eq!(UserAgentChoice::from_slug(c.slug()), Some(c));
            let ua = c.user_agent();
            assert!(ua.contains("CodoSEObot/1.0"), "{ua}");
            assert!(user_agent_problem(&ua).is_none(), "{ua}");
        }
        assert_eq!(UserAgentChoice::Codoseobot.override_string(), None);
        assert!(
            UserAgentChoice::Googlebot
                .user_agent()
                .ends_with(" CodoSEObot/1.0 (+https://codoseo.com/bot)")
        );
        assert_eq!(UserAgentChoice::from_slug("anything"), None);
    }
}
