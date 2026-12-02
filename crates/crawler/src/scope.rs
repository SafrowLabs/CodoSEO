//! The internal/external rule: same host and port as the start address, and, when the site's
//! crawl settings ask for it, the hosts below it.

use codoseo_core::crawl_settings::QueryParams;
use url::Url;

/// Decides which URLs belong to the site being crawled.
///
/// A URL is internal when its host (lower-cased, one leading `www.` removed) and its port
/// match the start address. The scheme is ignored, so `http://` and `https://` versions of
/// a page are the same site. `Url::port` is `None` for a scheme's default port, so `:80` on
/// `http` and `:443` on `https` both read as "no explicit port"; any other port is part of
/// the site's identity.
/// Subdomains other than `www.` are external, unless the scope was made
/// [`with_subdomains`](SiteScope::with_subdomains): then every host ending in `.` plus the site's
/// host is internal too (`blog.example.com` for `www.example.com`). That is the start host and
/// what is below it, not the registrable domain: starting from `shop.example.com` keeps
/// `example.com` external, and a site on a shared host (`me.github.io`) never takes in its
/// neighbours. IP addresses have no subdomains.
///
/// The scope also says which form of a URL the crawl keeps ([`SiteScope::clean`]): the crawl
/// settings may drop query parameters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SiteScope {
    host: String,
    port: Option<u16>,
    /// `.example.com` when subdomains are in scope.
    below: Option<String>,
    params: QueryParams,
}

impl SiteScope {
    pub fn new(origin: &Url) -> SiteScope {
        SiteScope {
            host: host_key(origin),
            port: origin.port(),
            below: None,
            params: QueryParams::Keep,
        }
    }

    /// Takes in the hosts below the site's own as well (see the type's docs).
    pub fn with_subdomains(mut self, on: bool) -> SiteScope {
        let named = matches!(url::Host::parse(&self.host), Ok(url::Host::Domain(_)));
        // Never below a shared hosting suffix (www.github.io would take in every github.io site).
        let shared = codoseo_core::url::is_shared_host(&self.host);
        self.below =
            (on && named && !shared && !self.host.is_empty()).then(|| format!(".{}", self.host));
        self
    }

    /// Drops the query parameters `params` names from every URL [`SiteScope::clean`] is given.
    pub fn with_params(mut self, params: QueryParams) -> SiteScope {
        self.params = params;
        self
    }

    pub fn is_internal(&self, url: &Url) -> bool {
        if url.port() != self.port {
            return false;
        }
        let key = host_key(url);
        key == self.host || self.below.as_deref().is_some_and(|b| key.ends_with(b))
    }

    /// True for an internal URL on another host than the site's own (a subdomain).
    pub fn is_other_host(&self, url: &Url) -> bool {
        host_key(url) != self.host
    }

    /// True when [`SiteScope::clean`] can change a URL.
    pub fn drops_params(&self) -> bool {
        self.params != QueryParams::Keep
    }

    /// The form of `url` the crawl keeps: query parameters the settings drop are removed.
    pub fn clean(&self, url: Url) -> Url {
        codoseo_core::url::strip_params(url, &self.params)
    }
}

fn host_key(url: &Url) -> String {
    let host = url.host_str().unwrap_or("").to_ascii_lowercase();
    match host.strip_prefix("www.") {
        Some(rest) => rest.to_owned(),
        None => host,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn ignores_scheme_and_leading_www() {
        let s = SiteScope::new(&u("https://www.e.com/"));
        assert!(s.is_internal(&u("https://e.com/a")));
        assert!(s.is_internal(&u("http://www.e.com/b")));
        assert!(s.is_internal(&u("HTTPS://WWW.E.COM/c")));
    }

    #[test]
    fn subdomains_never_widen_past_a_shared_hosting_suffix() {
        let s = SiteScope::new(&u("https://www.github.io/")).with_subdomains(true);
        assert!(!s.is_internal(&u("https://someone.github.io/")));
        let s = SiteScope::new(&u("https://me.github.io/")).with_subdomains(true);
        assert!(!s.is_internal(&u("https://you.github.io/")));
        assert!(!s.is_internal(&u("https://x.me.github.io/")));
        // An ordinary domain still takes in its subdomains.
        let s = SiteScope::new(&u("https://www.example.com/")).with_subdomains(true);
        assert!(s.is_internal(&u("https://blog.example.com/")));
    }

    #[test]
    fn subdomains_and_other_ports_are_external() {
        let s = SiteScope::new(&u("https://www.e.com/"));
        assert!(!s.is_internal(&u("https://blog.e.com/")));
        assert!(!s.is_internal(&u("https://e.com:8443/")));
        assert!(!s.is_internal(&u("https://other.org/")));
        assert!(!s.is_internal(&u("https://www.www.e.com/")));
    }

    #[test]
    fn explicit_ports_must_match_and_default_ports_are_equal() {
        let s = SiteScope::new(&u("http://e.com/"));
        assert!(s.is_internal(&u("https://e.com/")));
        assert!(s.is_internal(&u("http://e.com:80/")));
        assert!(s.is_internal(&u("https://e.com:443/")));
        let s = SiteScope::new(&u("http://127.0.0.1:8080/"));
        assert!(s.is_internal(&u("https://127.0.0.1:8080/x")));
        assert!(!s.is_internal(&u("http://127.0.0.1:9090/x")));
        assert!(!s.is_internal(&u("http://127.0.0.1/x")));
    }

    #[test]
    fn subdomains_are_the_hosts_below_the_start_host() {
        let s = SiteScope::new(&u("https://www.e.com/")).with_subdomains(true);
        assert!(s.is_internal(&u("https://e.com/")));
        assert!(s.is_internal(&u("https://blog.e.com/a")));
        assert!(s.is_internal(&u("https://eu.shop.e.com/a")));
        assert!(s.is_internal(&u("https://www.blog.e.com/a")));
        assert!(!s.is_internal(&u("https://e.com.evil.org/")));
        assert!(!s.is_internal(&u("https://notE.com/")));
        assert!(!s.is_internal(&u("https://blog.e.com:8443/")));
        assert!(s.is_other_host(&u("https://blog.e.com/")));
        assert!(!s.is_other_host(&u("https://www.e.com/x")));

        // Starting below the main domain keeps the main domain and its siblings out.
        let s = SiteScope::new(&u("https://shop.e.com/")).with_subdomains(true);
        assert!(s.is_internal(&u("https://eu.shop.e.com/")));
        assert!(!s.is_internal(&u("https://e.com/")));
        assert!(!s.is_internal(&u("https://blog.e.com/")));

        // A shared host never takes in its neighbours.
        let s = SiteScope::new(&u("https://me.github.io/")).with_subdomains(true);
        assert!(!s.is_internal(&u("https://you.github.io/")));

        // Off, and for IP addresses, nothing changes.
        let s = SiteScope::new(&u("https://www.e.com/")).with_subdomains(false);
        assert!(!s.is_internal(&u("https://blog.e.com/")));
        let s = SiteScope::new(&u("http://127.0.0.1:8080/")).with_subdomains(true);
        assert!(s.is_internal(&u("http://127.0.0.1:8080/x")));
        assert_eq!(s.below, None);
    }

    #[test]
    fn clean_drops_the_parameters_the_settings_name() {
        let s = SiteScope::new(&u("https://e.com/"));
        assert_eq!(
            s.clean(u("https://e.com/a?utm_source=x")).as_str(),
            "https://e.com/a?utm_source=x"
        );
        let s = s.with_params(QueryParams::Strip(vec!["utm_*".into()]));
        assert_eq!(
            s.clean(u("https://e.com/a?utm_source=x&p=2")).as_str(),
            "https://e.com/a?p=2"
        );
    }
}
