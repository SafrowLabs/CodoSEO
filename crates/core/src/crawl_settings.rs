//! A site's crawl settings: which URLs a crawl of it fetches, and how fast.
//!
//! The owner sets them per site (stored as JSON in `sites.crawl_settings`) and every crawl of the
//! site obeys them: manual, scheduled and deploy-hook crawls alike. The CLI builds the same struct
//! from its flags. Every field is optional, and the default value crawls exactly as a crawl
//! without settings does.
//!
//! - `exclude`: path patterns ([`PathPattern`]) never fetched and not counted against the page
//!   cap.
//! - `include`: when not empty, only URLs matching one of these are fetched. The start address is
//!   always fetched so the crawl can find links.
//! - `max_depth`: links are followed at most this many clicks from the start page. Pages listed
//!   only in the sitemap are still fetched (their links are never followed).
//! - `query_params`: keep every query parameter, drop them all, or drop the named ones, so URLs
//!   that differ only by them are one page.
//! - `subdomains`: also crawl the hosts below the site's own (see [`CrawlSettings::subdomains`]).
//! - `requests_per_sec`: a slower pace than the default; never a faster one.
//!
//! The rules apply to every page URL a crawl finds (links, sitemap entries, must-work and starred
//! pages, redirect targets) except the start address. Settings a later version adds become new
//! fields with serde defaults, so a stored value keeps reading.

use serde::{Deserialize, Serialize};
use url::Url;

use crate::crawl::Politeness;
use crate::pattern::{PathPattern, glob_ci};

/// Most patterns in each of the include and exclude lists.
pub const MAX_PATTERNS: usize = 50;
/// Most parameter names in a strip list.
pub const MAX_PARAMS: usize = 50;
/// Longest parameter name.
pub const MAX_PARAM_LEN: usize = 100;
/// The deepest click depth that can be set.
pub const MAX_DEPTH: u16 = 100;
/// The slowest pace that can be set, in requests per second.
pub const MIN_RPS: u8 = 1;
/// The fastest pace that can be set: today's default. Settings only ever slow a crawl down.
pub const MAX_RPS: u8 = 5;

/// One site's crawl settings (see the module docs).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CrawlSettings {
    /// URLs matching any of these are never fetched.
    pub exclude: Vec<PathPattern>,
    /// When not empty, only URLs matching one of these are fetched (the start address always is).
    pub include: Vec<PathPattern>,
    /// Follow links at most this many clicks from the start page; `None` has no limit beyond the
    /// page cap.
    pub max_depth: Option<u16>,
    pub query_params: QueryParams,
    /// Treat other hosts below the site's own as part of it. The site's own host is the start
    /// address's host without a leading `www.`: starting from `www.example.com` this takes in
    /// `blog.example.com` and `shop.example.com`; starting from `shop.example.com` it takes in
    /// `eu.shop.example.com` but not `example.com`. Each host's robots.txt is read before its
    /// pages are fetched.
    pub subdomains: bool,
    /// Requests per second, [`MIN_RPS`] to [`MAX_RPS`]; `None` is the default pace.
    pub requests_per_sec: Option<u8>,
}

/// What happens to query parameters before URLs are compared.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueryParams {
    /// Every query string is kept as written.
    #[default]
    Keep,
    /// Every query string is dropped.
    StripAll,
    /// Parameters with these names are dropped (ignoring case; `*` matches any run, as in
    /// `utm_*`); the others are kept in their order.
    Strip(Vec<String>),
}

/// One reason settings can't be saved: the field (`exclude`) and a sentence for the owner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettingsError {
    pub field: &'static str,
    pub message: String,
}

impl SettingsError {
    fn new(field: &'static str, message: impl Into<String>) -> SettingsError {
        SettingsError {
            field,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for SettingsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.field, self.message)
    }
}

impl CrawlSettings {
    pub fn is_default(&self) -> bool {
        *self == CrawlSettings::default()
    }

    /// Checks the sizes, the pattern syntax, the depth and the pace. Every problem is listed.
    pub fn validate(&self) -> Result<(), Vec<SettingsError>> {
        let mut errors = Vec::new();
        for (field, list) in [("exclude", &self.exclude), ("include", &self.include)] {
            if list.len() > MAX_PATTERNS {
                errors.push(SettingsError::new(
                    field,
                    format!("At most {MAX_PATTERNS} paths can be listed."),
                ));
            }
            for p in list {
                if let Some(why) = PathPattern::problem(p.as_str()) {
                    errors.push(SettingsError::new(field, format!("{why}.")));
                }
            }
        }
        if let QueryParams::Strip(names) = &self.query_params {
            if names.is_empty() {
                errors.push(SettingsError::new(
                    "query_params",
                    "Name at least one parameter to remove, or keep them all.",
                ));
            }
            if names.len() > MAX_PARAMS {
                errors.push(SettingsError::new(
                    "query_params",
                    format!("At most {MAX_PARAMS} parameters can be listed."),
                ));
            }
            for n in names {
                if let Some(why) = param_problem(n) {
                    errors.push(SettingsError::new("query_params", why));
                }
            }
        }
        if let Some(d) = self.max_depth
            && !(1..=MAX_DEPTH).contains(&d)
        {
            errors.push(SettingsError::new(
                "max_depth",
                format!("The click depth must be between 1 and {MAX_DEPTH}."),
            ));
        }
        if let Some(r) = self.requests_per_sec
            && !(MIN_RPS..=MAX_RPS).contains(&r)
        {
            errors.push(SettingsError::new(
                "requests_per_sec",
                format!("The speed must be between {MIN_RPS} and {MAX_RPS} pages a second."),
            ));
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }

    /// Whether the include and exclude lists let a crawl fetch `url`. The exclude list wins.
    pub fn allows(&self, url: &Url) -> bool {
        if self.exclude.is_empty() && self.include.is_empty() {
            return true;
        }
        let pq = path_and_query(url);
        if self.exclude.iter().any(|p| p.matches(&pq)) {
            return false;
        }
        self.include.is_empty() || self.include.iter().any(|p| p.matches(&pq))
    }

    /// Whether the exclude list names `url` (the include list aside): for the images, scripts
    /// and stylesheets a crawl checks, which the include list is not about.
    pub fn excludes(&self, url: &Url) -> bool {
        if self.exclude.is_empty() {
            return false;
        }
        let pq = path_and_query(url);
        self.exclude.iter().any(|p| p.matches(&pq))
    }

    /// Whether a link found on a page at `from_depth` may be followed.
    pub fn follows_from(&self, from_depth: u16) -> bool {
        self.max_depth
            .is_none_or(|max| from_depth.saturating_add(1) <= max)
    }

    /// `url` with the query parameters [`CrawlSettings::query_params`] drops removed. Unchanged
    /// when it keeps them all.
    pub fn clean(&self, url: Url) -> Url {
        crate::url::strip_params(url, &self.query_params)
    }

    /// `base` slowed to the requested pace. A pace above `base` (or above [`MAX_RPS`]) is never
    /// used, so stored settings can't make a crawl faster than the default.
    pub fn politeness(&self, base: Politeness) -> Politeness {
        match self.requests_per_sec {
            Some(r) => {
                let r = f32::from(r.clamp(MIN_RPS, MAX_RPS));
                Politeness {
                    requests_per_sec: base.requests_per_sec.min(r),
                    ..base
                }
            }
            None => base,
        }
    }
}

/// Why `name` is not a parameter name to strip.
fn param_problem(name: &str) -> Option<String> {
    if name.is_empty() {
        Some("A parameter name can't be empty.".to_owned())
    } else if name.len() > MAX_PARAM_LEN {
        Some(format!(
            "A parameter name can be at most {MAX_PARAM_LEN} characters."
        ))
    } else if name
        .chars()
        .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '&' | '=' | '?' | '#' | '/'))
    {
        Some(format!("\"{name}\" is not a parameter name."))
    } else {
        None
    }
}

/// Whether `name` (as written in a URL, percent-escapes undone) is one `rule` drops.
pub(crate) fn drops_param(rule: &QueryParams, name: &str) -> bool {
    match rule {
        QueryParams::Keep => false,
        QueryParams::StripAll => true,
        QueryParams::Strip(names) => names.iter().any(|n| glob_ci(n, name)),
    }
}

fn path_and_query(url: &Url) -> String {
    match url.query() {
        Some(q) => format!("{}?{q}", url.path()),
        None => url.path().to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    fn pats(list: &[&str]) -> Vec<PathPattern> {
        list.iter().map(|p| PathPattern((*p).to_owned())).collect()
    }

    #[test]
    fn the_default_allows_everything_and_reads_from_an_empty_object() {
        let s: CrawlSettings = serde_json::from_str("{}").unwrap();
        assert!(s.is_default());
        assert!(s.allows(&u("https://e.com/anything?x=1")));
        assert!(s.follows_from(5000));
        assert_eq!(s.politeness(Politeness::default()), Politeness::default());
        assert_eq!(
            s.clean(u("https://e.com/a?b=1")).as_str(),
            "https://e.com/a?b=1"
        );
        assert!(s.validate().is_ok());
    }

    #[test]
    fn unknown_keys_are_ignored_so_later_fields_and_old_keys_keep_reading() {
        let s: CrawlSettings = serde_json::from_value(serde_json::json!({
            "max_pages": 50,
            "test_panic_before_crawl": false,
            "user_agent": "later",
            "exclude": ["/cart/*"],
            "query_params": {"strip": ["utm_*"]},
        }))
        .unwrap();
        assert_eq!(s.exclude, pats(&["/cart/*"]));
        assert_eq!(s.query_params, QueryParams::Strip(vec!["utm_*".to_owned()]));
        let back = serde_json::to_value(&s).unwrap();
        assert_eq!(
            back["query_params"],
            serde_json::json!({"strip": ["utm_*"]})
        );
        let all: CrawlSettings =
            serde_json::from_value(serde_json::json!({"query_params": "strip_all"})).unwrap();
        assert_eq!(all.query_params, QueryParams::StripAll);
    }

    #[test]
    fn exclude_wins_over_include_and_include_limits_the_rest() {
        let s = CrawlSettings {
            exclude: pats(&["/search", "/cart/*"]),
            ..CrawlSettings::default()
        };
        assert!(!s.allows(&u("https://e.com/search?q=x")));
        assert!(!s.allows(&u("https://e.com/cart/1")));
        assert!(s.allows(&u("https://e.com/cart")));
        assert!(s.allows(&u("https://e.com/shop")));

        let s = CrawlSettings {
            include: pats(&["/blog/*", "/"]),
            exclude: pats(&["/blog/drafts/*"]),
            ..CrawlSettings::default()
        };
        assert!(s.allows(&u("https://e.com/blog/post")));
        assert!(s.allows(&u("https://e.com/")));
        assert!(!s.allows(&u("https://e.com/shop")));
        assert!(!s.allows(&u("https://e.com/blog/drafts/x")));
        assert!(s.excludes(&u("https://e.com/blog/drafts/img.png")));
        assert!(!s.excludes(&u("https://e.com/shop/img.png")));
    }

    #[test]
    fn depth_limits_which_links_are_followed() {
        let s = CrawlSettings {
            max_depth: Some(2),
            ..CrawlSettings::default()
        };
        assert!(s.follows_from(0));
        assert!(s.follows_from(1));
        assert!(!s.follows_from(2));
        assert!(!s.follows_from(u16::MAX));
    }

    #[test]
    fn the_pace_only_ever_goes_down() {
        let base = Politeness::default();
        let at = |r| {
            CrawlSettings {
                requests_per_sec: Some(r),
                ..CrawlSettings::default()
            }
            .politeness(base.clone())
            .requests_per_sec
        };
        assert_eq!(at(1), 1.0);
        assert_eq!(at(2), 2.0);
        assert_eq!(at(5), 5.0);
        // A stored value past the range is clamped, never faster than the default.
        assert_eq!(at(50), 5.0);
        assert_eq!(at(0), 1.0);
        // A slower base stays slower.
        let slow = Politeness {
            requests_per_sec: 0.5,
            ..Politeness::default()
        };
        let s = CrawlSettings {
            requests_per_sec: Some(3),
            ..CrawlSettings::default()
        };
        assert_eq!(s.politeness(slow).requests_per_sec, 0.5);
        // Only the pace changes.
        assert_eq!(
            s.politeness(base.clone()).per_site_connections,
            base.per_site_connections
        );
    }

    #[test]
    fn validation_lists_every_problem() {
        let bad = CrawlSettings {
            exclude: pats(&["cart", "/ok", "/a b"]),
            include: (0..=MAX_PATTERNS)
                .map(|i| PathPattern(format!("/p{i}")))
                .collect(),
            max_depth: Some(0),
            query_params: QueryParams::Strip(vec!["utm_*".into(), "a=b".into(), String::new()]),
            subdomains: true,
            requests_per_sec: Some(6),
        };
        let errors = bad.validate().unwrap_err();
        let fields: Vec<&str> = errors.iter().map(|e| e.field).collect();
        assert_eq!(
            fields,
            [
                "exclude",
                "exclude",
                "include",
                "query_params",
                "query_params",
                "max_depth",
                "requests_per_sec"
            ]
        );
        assert!(errors[0].message.contains("start with /"), "{}", errors[0]);
        assert!(
            CrawlSettings {
                query_params: QueryParams::Strip(Vec::new()),
                ..CrawlSettings::default()
            }
            .validate()
            .is_err()
        );
        assert!(
            CrawlSettings {
                max_depth: Some(MAX_DEPTH + 1),
                ..CrawlSettings::default()
            }
            .validate()
            .is_err()
        );
        let good = CrawlSettings {
            exclude: pats(&["/search", "/cart/*", "/*?*sort=*"]),
            include: pats(&["/blog/*"]),
            max_depth: Some(3),
            query_params: QueryParams::Strip(vec!["utm_*".into(), "sort".into()]),
            subdomains: true,
            requests_per_sec: Some(1),
        };
        assert_eq!(good.validate(), Ok(()));
    }
}
