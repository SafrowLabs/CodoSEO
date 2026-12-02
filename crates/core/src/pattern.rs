//! Path patterns, the one syntax site owners use for URL rules: the site policy's index rules and
//! exceptions, and the crawl settings' include and exclude lists.
//!
//! `*` matches any run of characters, `/` included; everything else matches itself. A pattern is
//! matched against the whole path, so `/cart` is only `/cart` and `/cart/*` is everything below
//! it. Without a `?` the query is ignored; with one, the pattern is matched against the path and
//! the query: `/collections/*?page=*`.

use serde::{Deserialize, Serialize};

/// Longest path pattern.
pub const MAX_PATTERN_LEN: usize = 200;

/// A path pattern (see the module docs).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PathPattern(pub String);

impl PathPattern {
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether `path_and_query` (`/a/b?x=1`) matches.
    pub fn matches(&self, path_and_query: &str) -> bool {
        let subject = if self.0.contains('?') {
            path_and_query
        } else {
            path_and_query.split('?').next().unwrap_or_default()
        };
        glob(self.0.as_bytes(), subject.as_bytes())
    }

    /// Why `pattern` is not a path pattern, in words for the person who typed it; `None` when it
    /// is one.
    pub fn problem(pattern: &str) -> Option<String> {
        if !pattern.starts_with('/') {
            Some(format!("\"{pattern}\" must start with /"))
        } else if pattern.len() > MAX_PATTERN_LEN {
            Some(format!(
                "\"{}...\" is longer than {MAX_PATTERN_LEN} characters",
                pattern.chars().take(40).collect::<String>()
            ))
        } else if pattern.chars().any(|c| c.is_whitespace() || c.is_control()) {
            Some(format!("\"{pattern}\" can't contain spaces"))
        } else {
            None
        }
    }
}

/// [`glob`] ignoring ASCII case: a parameter name against a parameter rule (`utm_*`).
pub fn glob_ci(pattern: &str, text: &str) -> bool {
    glob(
        pattern.to_ascii_lowercase().as_bytes(),
        text.to_ascii_lowercase().as_bytes(),
    )
}

/// `*`-only glob matching, iterative with one backtrack point.
pub fn glob(pattern: &[u8], text: &[u8]) -> bool {
    let (mut p, mut t) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while t < text.len() {
        if p < pattern.len() && pattern[p] == b'*' {
            star = Some((p, t));
            p += 1;
        } else if p < pattern.len() && pattern[p] == text[t] {
            p += 1;
            t += 1;
        } else if let Some((sp, st)) = star {
            p = sp + 1;
            t = st + 1;
            star = Some((sp, st + 1));
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|&c| c == b'*')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn globs_match_any_run_including_slashes() {
        let p = PathPattern("/checkout/*".into());
        assert!(p.matches("/checkout/cart"));
        assert!(p.matches("/checkout/a/b?x=1"));
        assert!(!p.matches("/checkout"));
        assert!(PathPattern("/search*".into()).matches("/search"));
        assert!(PathPattern("/search*".into()).matches("/search/x"));
        let q = PathPattern("/collections/*?page=*".into());
        assert!(q.matches("/collections/winter?page=2"));
        assert!(!q.matches("/collections/winter"));
        assert!(PathPattern("/a*b*c".into()).matches("/aXbYbZc"));
    }

    #[test]
    fn a_pattern_without_a_query_ignores_the_query() {
        let p = PathPattern("/search".into());
        assert!(p.matches("/search"));
        assert!(p.matches("/search?q=shoes"));
        assert!(!p.matches("/search/shoes"));
        assert!(!p.matches("/Search"));
        let any_filter = PathPattern("/*?*color=*".into());
        assert!(any_filter.matches("/shop?size=4&color=red"));
        assert!(!any_filter.matches("/shop?size=4"));
    }

    #[test]
    fn parameter_names_ignore_case() {
        assert!(glob_ci("utm_*", "UTM_Source"));
        assert!(glob_ci("Sort", "sort"));
        assert!(!glob_ci("sort", "sorting"));
    }

    #[test]
    fn problems_are_explained() {
        assert_eq!(PathPattern::problem("/cart/*"), None);
        assert_eq!(PathPattern::problem("/*?sort=*"), None);
        assert!(
            PathPattern::problem("cart")
                .unwrap()
                .contains("start with /")
        );
        assert!(PathPattern::problem("/a b").unwrap().contains("spaces"));
        assert!(PathPattern::problem(&format!("/{}", "a".repeat(300))).is_some());
    }
}
