//! The RankOrg link (spec sections 8 and 14): RankOrg is a sibling product, and CodoSEO only
//! links to it. A link carries the domain the user audits and UTM tags, nothing from the crawl:
//! CodoSEObot's data stays with CodoSEO (see the /bot page).

use url::Url;

/// Shown to RankOrg as `utm_campaign`.
pub const CAMPAIGN: &str = "codoseo_audit";

/// RankOrg's address with the domain and the UTM tags.
/// `medium` says where the click came from: `audit_preview`, `explorer` or `digest`.
pub fn link(base: &Url, domain: &str, medium: &str) -> Url {
    let mut url = base.clone();
    url.query_pairs_mut()
        .append_pair("domain", domain)
        .append_pair("utm_source", "codoseo")
        .append_pair("utm_medium", medium)
        .append_pair("utm_campaign", CAMPAIGN);
    url
}

/// Shown to RankOrg as `utm_campaign` for clicks from the landing page.
pub const LANDING_CAMPAIGN: &str = "codoseo_landing";

/// RankOrg's address for a link on the landing page: UTM tags only (the page is the same for
/// every visitor, so there is no domain). `content` names the spot: `banner` or `footer`.
pub fn landing_link(base: &Url, content: &str) -> Url {
    let mut url = base.clone();
    url.query_pairs_mut()
        .append_pair("utm_source", "codoseo")
        .append_pair("utm_medium", "landing")
        .append_pair("utm_campaign", LANDING_CAMPAIGN)
        .append_pair("utm_content", content);
    url
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_landing_link_carries_utm_tags_and_no_domain() {
        let base = Url::parse("https://rankorg.com").unwrap();
        assert_eq!(
            landing_link(&base, "banner").as_str(),
            "https://rankorg.com/?utm_source=codoseo&utm_medium=landing&utm_campaign=codoseo_landing&utm_content=banner"
        );
    }

    #[test]
    fn carries_the_domain_and_utm_tags_only_and_keeps_the_base_query() {
        let base = Url::parse("https://rankorg.example/start?ref=abc").unwrap();
        let url = link(&base, "example.com", "explorer");
        let q: Vec<(String, String)> = url
            .query_pairs()
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        assert_eq!(
            q,
            [
                ("ref".into(), "abc".into()),
                ("domain".into(), "example.com".into()),
                ("utm_source".into(), "codoseo".into()),
                ("utm_medium".into(), "explorer".into()),
                ("utm_campaign".into(), "codoseo_audit".into()),
            ]
        );
    }
}
