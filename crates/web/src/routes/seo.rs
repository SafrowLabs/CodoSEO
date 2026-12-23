//! `/robots.txt` and `/llms.txt` for the cloud domain. The static landing page used to serve
//! them; now that the app owns `/`, it does. Self-hosted instances serve neither.

use axum::extract::State;
use axum::http::header;
use axum::response::{IntoResponse, Response};

use super::quick::require_cloud;
use crate::error::AppError;
use crate::state::AppState;

const LLMS_TXT: &str = include_str!("../../assets/llms.txt");

/// Crawlers that get their own group in robots.txt (the AI crawlers are welcome, as on the
/// static page this replaces). A crawler with its own group ignores the `*` group, so the
/// private paths are repeated in every group.
const AGENTS: [&str; 6] = [
    "*",
    "GPTBot",
    "ClaudeBot",
    "PerplexityBot",
    "GoogleOther",
    "Googlebot",
];

/// Paths that are for one visitor or one account, not for search engines. `/login` is not one:
/// every page links to it, and blocking it only left a blocked page in every crawl.
const PRIVATE: [&str; 5] = ["/audit/", "/s/", "/auth/", "/admin", "/go/"];

/// How the content may be used, declared per <https://contentsignals.org/>. The AI crawlers,
/// training ones included, are welcome (see [`AGENTS`]), so every signal is yes.
const CONTENT_SIGNAL: &str = "search=yes, ai-input=yes, ai-train=yes";

pub fn robots_body(origin: &str) -> String {
    let mut out = String::new();
    for agent in AGENTS {
        out.push_str(&format!(
            "User-agent: {agent}\nContent-Signal: {CONTENT_SIGNAL}\nAllow: /\n"
        ));
        for path in PRIVATE {
            out.push_str(&format!("Disallow: {path}\n"));
        }
        out.push('\n');
    }
    out.push_str(&format!("Sitemap: {origin}/sitemap.xml\n"));
    // The blog is served apart from the app and keeps its own sitemap of the posts.
    out.push_str(&format!("Sitemap: {origin}/blog/sitemap.xml\n"));
    out
}

pub async fn robots(State(state): State<AppState>) -> Result<Response, AppError> {
    require_cloud(&state)?;
    Ok((
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        robots_body(&state.config.origin()),
    )
        .into_response())
}

pub async fn llms(State(state): State<AppState>) -> Result<Response, AppError> {
    require_cloud(&state)?;
    Ok((
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        LLMS_TXT,
    )
        .into_response())
}

/// The public pages: the landing page, the link checker, the blog, the bot page, the licensing pages, the AI bot
/// registry and the legal pages.
/// Audits and accounts are private.
pub async fn sitemap(State(state): State<AppState>) -> Result<Response, AppError> {
    require_cloud(&state)?;
    let origin = state.config.origin();
    let body = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <urlset xmlns=\"http://www.sitemaps.org/schemas/sitemap/0.9\">\n\
         \x20 <url><loc>{origin}/</loc></url>\n\
         \x20 <url><loc>{origin}/demo</loc></url>\n\
         \x20 <url><loc>{origin}/Seo</loc></url>\n\
         \x20 <url><loc>{origin}/dofollow-link-checker</loc></url>\n\
         \x20 <url><loc>{origin}/blog</loc></url>\n\
         \x20 <url><loc>{origin}/bot</loc></url>\n\
         \x20 <url><loc>{origin}/svss</loc></url>\n\
         \x20 <url><loc>{origin}/license</loc></url>\n\
         \x20 <url><loc>{origin}/license/faq</loc></url>\n\
         \x20 <url><loc>{origin}/ai-bots</loc></url>\n\
         \x20 <url><loc>{origin}/connect</loc></url>\n\
         \x20 <url><loc>{origin}/support</loc></url>\n\
         \x20 <url><loc>{origin}/terms</loc></url>\n\
         \x20 <url><loc>{origin}/privacy</loc></url>\n\
         \x20 <url><loc>{origin}/refunds</loc></url>\n\
         </urlset>\n"
    );
    Ok((
        [(header::CONTENT_TYPE, "application/xml; charset=utf-8")],
        body,
    )
        .into_response())
}

#[cfg(test)]
mod tests {
    use super::LLMS_TXT;

    /// llms.txt checkers (Lighthouse's included) want one H1 first and Markdown links, not bare URLs.
    #[test]
    fn llms_txt_has_h1_and_markdown_links() {
        assert!(LLMS_TXT.starts_with("# CodoSEO\n"));
        assert!(LLMS_TXT.matches("](https://").count() >= 10);
        let bare = LLMS_TXT
            .lines()
            .filter(|l| !l.starts_with("    "))
            .flat_map(|l| l.match_indices("https://").map(move |(i, _)| &l[..i]))
            .filter(|before| !before.ends_with("]("))
            .count();
        assert_eq!(bare, 0, "every URL in llms.txt should be a Markdown link");
    }
}
