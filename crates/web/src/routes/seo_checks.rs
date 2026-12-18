//! `/seo`: every SEO check CodoSEO runs, grouped by what it looks at, with why it matters and its
//! SVSS score. Read from the check registry and the fix list's texts, so it lists exactly the
//! checks an audit runs. It lives at `/Seo`, the address an old link from outside already uses;
//! `/seo` and `/SEO` redirect there.

use askama::Template;
use axum::extract::State;
use axum::response::{IntoResponse, Redirect, Response};
use codoseo_checks::Category;
use codoseo_checks::def;
use codoseo_core::check::CheckId;
use codoseo_core::svss::Band;

use crate::config::UmamiConfig;
use crate::error::AppError;
use crate::render::html;
use crate::routes::audit_fix::seo_hint;
use crate::state::AppState;

/// Where the page lives.
pub const PATH: &str = "/Seo";

/// One check on the page.
pub struct CheckView {
    pub title: &'static str,
    pub why: &'static str,
    pub score: String,
    pub band: Band,
    /// The check's row on `/svss`.
    pub svss_anchor: String,
}

/// The checks of one category.
pub struct GroupView {
    pub id: &'static str,
    pub name: &'static str,
    pub what: &'static str,
    pub checks: Vec<CheckView>,
}

#[derive(Template)]
#[template(path = "seo_checks/index.html")]
pub struct SeoChecksPage {
    pub groups: Vec<GroupView>,
    pub total: usize,
    pub base: String,
    pub cloud: bool,
    pub umami: Option<UmamiConfig>,
}

/// The categories in page order, with a heading and a line on what they cover.
const GROUPS: [(Category, &str, &str, &str); 11] = [
    (
        Category::Response,
        "response",
        "Status codes and redirects",
        "Does every page answer, and in one hop?",
    ),
    (
        Category::Indexability,
        "indexability",
        "Indexing and canonicals",
        "Can search engines index each page, as the URL you meant?",
    ),
    (
        Category::OnPage,
        "on-page",
        "Titles, descriptions and headings",
        "What search results and AI answers show for the page.",
    ),
    (
        Category::Content,
        "content",
        "Content",
        "Thin, duplicate or hard-to-read pages.",
    ),
    (
        Category::Links,
        "links",
        "Links",
        "Broken, orphaned and redirecting links, inside the site and out.",
    ),
    (
        Category::Technical,
        "technical",
        "Technical",
        "HTTPS, speed signals, mobile and security headers.",
    ),
    (
        Category::Sitemap,
        "sitemap",
        "Sitemaps",
        "Does the sitemap list the pages that should be found, and only those?",
    ),
    (
        Category::Schema,
        "structured-data",
        "Structured data",
        "Schema.org markup and Google's rich result rules.",
    ),
    (
        Category::Social,
        "social",
        "Social previews",
        "How the page looks when someone shares it.",
    ),
    (
        Category::Rendering,
        "rendering",
        "JavaScript rendering",
        "What changes once a sample of pages is rendered in a browser.",
    ),
    (
        Category::Policy,
        "policy",
        "Your own rules",
        "Checks you switch on in a site's policy, such as a title pattern.",
    ),
];

pub fn groups() -> Vec<GroupView> {
    GROUPS
        .iter()
        .map(|&(cat, id, name, what)| {
            let mut checks: Vec<CheckView> = CheckId::ALL
                .iter()
                .filter(|c| !c.is_accessibility())
                .map(|&c| (c, def(c)))
                .filter(|(_, d)| d.category == cat)
                .map(|(c, d)| {
                    let s = d.svss.score();
                    CheckView {
                        title: d.title,
                        why: seo_hint(c).0,
                        score: s.to_string(),
                        band: s.band(),
                        svss_anchor: format!("seo-{}", c.slug().replace('_', "-")),
                    }
                })
                .collect();
            checks.sort_by(|a, b| {
                b.score
                    .parse::<f64>()
                    .unwrap_or(0.0)
                    .total_cmp(&a.score.parse::<f64>().unwrap_or(0.0))
                    .then(a.title.cmp(b.title))
            });
            GroupView {
                id,
                name,
                what,
                checks,
            }
        })
        .filter(|g| !g.checks.is_empty())
        .collect()
}

pub async fn page(State(state): State<AppState>) -> Result<Response, AppError> {
    let groups = groups();
    let total = groups.iter().map(|g| g.checks.len()).sum();
    Ok(html(&SeoChecksPage {
        groups,
        total,
        base: state.config.origin(),
        cloud: state.config.mode == crate::config::Mode::Cloud,
        umami: state.config.umami.clone(),
    })?
    .into_response())
}

/// Paths an earlier site on this domain used that pages elsewhere still link to (cited on
/// Persian Wikipedia), each sent to the closest page here, or the home page if none is close.
pub const LEGACY: [(&str, &str); 3] = [
    ("/what-is-seo", PATH),
    ("/Order_Content", "/"),
    ("/Wordpress_webdesign", "/"),
];

/// Paths are case-sensitive, so `/seo` and `/SEO` are other URLs: send them to the one page.
pub async fn other_case() -> Redirect {
    Redirect::permanent(PATH)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_seo_check_is_on_the_page_once() {
        let listed: usize = groups().iter().map(|g| g.checks.len()).sum();
        let seo = CheckId::ALL
            .iter()
            .filter(|c| !c.is_accessibility())
            .count();
        assert_eq!(listed, seo, "a category is missing from GROUPS");
        for g in groups() {
            assert!(!g.checks.is_empty());
            for c in &g.checks {
                assert!(!c.why.is_empty(), "{}", c.title);
            }
        }
    }
}
