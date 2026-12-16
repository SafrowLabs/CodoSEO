//! Crawl configuration and the small per-crawl records stored alongside pages.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use url::Url;

use crate::access::Access;
use crate::crawl_settings::CrawlSettings;

/// The robots.txt product token: what `User-agent:` lines and site rules match on. It never
/// changes; the version and the rest of [`USER_AGENT`] may.
pub const BOT_NAME: &str = "CodoSEObot";

/// What CodoSEObot sends as `User-Agent`, in the conventional crawler form. Before December 2026
/// it was `CodoSEObot/0.1 (+https://codoseo.com/bot)`; anything matching on [`BOT_NAME`] sees
/// no difference.
pub const USER_AGENT: &str = "Mozilla/5.0 (compatible; CodoSEObot/1.0; +https://codoseo.com/bot)";

/// CodoSEObot for an owner who asked for the mobile view of their site: a phone browser's user
/// agent with the CodoSEObot token, signed like [`USER_AGENT`].
pub const USER_AGENT_MOBILE: &str = "Mozilla/5.0 (Linux; Android 10; K) AppleWebKit/537.36 \
     (KHTML, like Gecko) Chrome/131.0.0.0 Mobile Safari/537.36 (compatible; CodoSEObot/1.0; \
     +https://codoseo.com/bot)";

/// The command line tool and the local MCP server: someone running CodoSEO on their own machine.
/// Never signed, and not CodoSEObot, so a site can tell it from the hosted service.
pub const CLI_USER_AGENT: &str =
    "Mozilla/5.0 (compatible; CodoSEO-CLI/1.0; +https://codoseo.com/bot#other-agents)";

/// A self-hosted CodoSEO server: someone else's copy of the app, on their own machines. Never
/// signed with CodoSEO's keys, and not CodoSEObot.
pub const SELF_HOSTED_USER_AGENT: &str =
    "Mozilla/5.0 (compatible; CodoSEO-SelfHosted/1.0; +https://codoseo.com/bot#other-agents)";

/// The headless browser that renders a sample page: a desktop browser's user agent, because pages
/// are drawn for browsers, with its own token. Its requests can't be signed, so it is never
/// CodoSEObot.
pub const RENDER_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) \
     AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36 CodoSEO-Render/1.0 \
     (+https://codoseo.com/bot#other-agents)";

/// What a server process sends as itself: CodoSEObot from the hosted service (the only one that
/// refuses private addresses and holds CodoSEO's signing keys), [`SELF_HOSTED_USER_AGENT`] from
/// anyone else's copy.
pub fn server_user_agent(policy: AddressPolicy) -> &'static str {
    match policy {
        AddressPolicy::Public => USER_AGENT,
        AddressPolicy::AllowPrivate => SELF_HOSTED_USER_AGENT,
    }
}

/// The setting that gives a deployment's crawler a name of its own, such as a licensee's brand:
/// it replaces [`server_user_agent`] in every server role, in either mode, and is never signed.
pub const CRAWLER_USER_AGENT_VAR: &str = "CRAWLER_USER_AGENT";

/// Why `ua` can't be a deployment's own crawler name: anything the CLI's `--user-agent` refuses,
/// or a name that claims to be CodoSEObot, which only the hosted service may send.
pub fn own_user_agent_problem(ua: &str) -> Option<String> {
    if let Some(problem) = crate::access::user_agent_problem(ua) {
        return Some(problem);
    }
    ua.to_ascii_lowercase()
        .contains(&BOT_NAME.to_ascii_lowercase())
        .then(|| {
            format!(
                "it names {BOT_NAME}, which only the hosted service at codoseo.com may send; \
                 use your own crawler name and contact URL"
            )
        })
}

/// The `From` header (RFC 9110 §10.1.2) on every synthetic AI fetch probe and its baseline, so a
/// site owner who sees a bot's user agent from our address can reach us.
pub const PROBE_FROM: &str = "hello@codoseo.com";

/// Whether the crawler may connect to private and internal addresses.
/// The cloud uses `Public`; self-hosted, the CLI and local MCP use `AllowPrivate`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AddressPolicy {
    Public,
    AllowPrivate,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CrawlLimits {
    pub max_pages: u32,
    pub max_duration: Duration,
    pub max_page_bytes: usize,
    pub request_timeout: Duration,
    pub max_redirects: u8,
    pub max_sitemap_urls: u32,
    /// How many links from `llms.txt` get a status check; the rest count as unchecked.
    #[serde(default = "default_llms_link_checks")]
    pub llms_link_checks: u16,
    /// How many links to other sites, images, scripts and stylesheets get a status check after
    /// the pages are crawled; the rest count as unchecked. 0 switches the checks off.
    #[serde(default = "default_outbound_checks")]
    pub outbound_checks: u32,
    /// The most a crawl may keep in memory, in bytes (its pages, link graph, link targets and
    /// sitemap entries, as [`CrawlLimits::byte_allowance`] counts them): past it the crawl stops
    /// with [`crate::output::StopReason::SizeLimit`] and keeps what it has. `None` is
    /// [`BYTES_PER_PAGE`] for every page of `max_pages`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<u64>,
}

/// What a crawl may keep per page of its page cap, unless [`CrawlLimits::max_bytes`] says
/// otherwise. Measured (crates/crawler/tests/crawl_budget.rs): a typical page keeps about
/// 4 KB, a large shop's page with a few hundred links and 40 hreflang alternates about 15 KB, a
/// hostile page that maxes every cap about 500 KB. 64 KB is four times the large page.
pub const BYTES_PER_PAGE: u64 = 64 * 1024;
/// The smallest allowance, for crawls with a very low page cap.
pub const MIN_CRAWL_BYTES: u64 = 16 * 1024 * 1024;

impl CrawlLimits {
    /// The bytes this crawl may keep: [`CrawlLimits::max_bytes`], or [`BYTES_PER_PAGE`] per page
    /// of the page cap; never under [`MIN_CRAWL_BYTES`].
    pub fn byte_allowance(&self) -> u64 {
        self.max_bytes
            .unwrap_or(u64::from(self.max_pages) * BYTES_PER_PAGE)
            .max(MIN_CRAWL_BYTES)
    }
}

fn default_outbound_checks() -> u32 {
    2000
}

fn default_llms_link_checks() -> u16 {
    20
}

impl Default for CrawlLimits {
    fn default() -> Self {
        CrawlLimits {
            max_pages: 500,
            max_duration: Duration::from_secs(600),
            max_page_bytes: 5 * 1024 * 1024,
            request_timeout: Duration::from_secs(30),
            max_redirects: 10,
            max_sitemap_urls: 50_000,
            llms_link_checks: default_llms_link_checks(),
            outbound_checks: default_outbound_checks(),
            max_bytes: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Politeness {
    pub requests_per_sec: f32,
    pub per_site_connections: u32,
    /// The longest `Crawl-delay` a crawl keeps to. The delay is always kept in full; a site
    /// asking for more stops the crawl instead.
    pub max_crawl_delay: Duration,
    pub max_in_flight: u32,
    /// Errors in a row (no response, or a 5xx) that stop a crawl as unreachable.
    pub max_consecutive_failures: u32,
    /// 429 responses in a row that stop a crawl as blocked. A single 401 or 403 stops it at once.
    #[serde(default = "default_max_blocked_responses")]
    pub max_blocked_responses: u32,
}

fn default_max_blocked_responses() -> u32 {
    10
}

impl Default for Politeness {
    fn default() -> Self {
        Politeness {
            requests_per_sec: 5.0,
            per_site_connections: 2,
            max_crawl_delay: Duration::from_secs(60),
            max_in_flight: 64,
            max_consecutive_failures: 20,
            max_blocked_responses: default_max_blocked_responses(),
        }
    }
}

impl Politeness {
    /// The pace for a site nobody has proved they run: a no-signup audit, which anyone can start
    /// for any domain, and, on the cloud, an account's site that isn't verified. It fetches more
    /// gently than a verified site's crawl (2 requests a second over one connection: about a
    /// minute for a free audit's 100 pages) and gives up sooner on a site that is down or
    /// turning us away (5 errors or 4 answers of 429 in a row; a 401 or 403 stops any crawl at once). A robots.txt `Crawl-delay` still
    /// slows it further.
    pub fn unproven() -> Politeness {
        Politeness {
            requests_per_sec: 2.0,
            per_site_connections: 1,
            max_consecutive_failures: 5,
            max_blocked_responses: 4,
            ..Politeness::default()
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CrawlConfig {
    pub start_url: Url,
    pub limits: CrawlLimits,
    pub politeness: Politeness,
    pub address_policy: AddressPolicy,
    pub user_agent: String,
    /// Also fetch what the site declares about AI use outside robots.txt and its pages
    /// (`/.well-known/tdmrep.json`). Off for no-signup audits, which keep no AI access report.
    #[serde(default = "yes")]
    pub site_signals: bool,
    /// Pages fetched on every crawl even when no link or sitemap leads to them: the site
    /// policy's must-work pages and the starred pages. Internal URLs only (others are ignored);
    /// they count toward `max_pages` and keep their place under the cap.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_seeds: Vec<Url>,
    /// The site's crawl settings: which URLs are fetched (include, exclude, depth, query
    /// parameters, subdomains). The pace is applied by whoever builds `politeness`
    /// ([`CrawlSettings::politeness`]). The default changes nothing.
    #[serde(default, skip_serializing_if = "CrawlSettings::is_default")]
    pub settings: CrawlSettings,
    /// How the crawl gets into a protected site: basic auth, custom headers, robots.txt ignored
    /// for crawling, a user agent ([`Access`]). Sent to the site's own hosts only. Never
    /// serialized: it holds credentials. The default changes nothing.
    #[serde(skip)]
    pub access: Access,
}

fn yes() -> bool {
    true
}

/// robots.txt as fetched at the start of a crawl (kept for change detection).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RobotsFile {
    pub status: u16,
    pub body: String,
    pub hash: u64,
}

/// What we keep about a site's sitemaps (the URL list itself is not stored).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SitemapSummary {
    pub files: Vec<Url>,
    pub url_count: u32,
    pub hash: u64,
    /// The URL cap was reached.
    pub truncated: bool,
    /// Sitemap files that could not be fetched or parsed.
    pub failed_files: u32,
    /// False when discovery stopped early (file cap or deadline), so the URL
    /// list may be partial and must not be read as the site shrinking.
    pub complete: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_deployment_names_itself_but_never_as_codoseobot() {
        assert_eq!(
            own_user_agent_problem(
                "Mozilla/5.0 (compatible; ExampleBot/1.0; +https://example.com/bot)"
            ),
            None
        );
        for claim in [
            USER_AGENT,
            USER_AGENT_MOBILE,
            "codoseobot",
            "MyCODOSEOBOT/2",
        ] {
            assert!(own_user_agent_problem(claim).is_some(), "{claim}");
        }
        // The CLI's own rules still apply.
        assert!(own_user_agent_problem("  ").is_some());
        assert!(own_user_agent_problem("Bad\nBot").is_some());
        // The other CodoSEO names are not CodoSEObot, so a deployment may keep one.
        assert_eq!(own_user_agent_problem(SELF_HOSTED_USER_AGENT), None);
    }
}
