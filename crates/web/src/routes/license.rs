//! `/license` and `/license/faq`: the commercial (white-label) licence in plain language, with
//! its price tiers, and the questions people ask about it (cloud only). The binding terms are
//! COMMERCIAL-LICENSE.md in the repository; these pages and docs/licensing.md say the same
//! things, so change them together.

use askama::Template;
use axum::Router;
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use serde_json::{Value, json};

use super::quick::require_cloud;
use crate::config::UmamiConfig;
use crate::error::AppError;
use crate::render::html;
use crate::state::AppState;

/// Where the binding terms live.
pub const TERMS_URL: &str = "https://github.com/SafrowLabs/CodoSEO/blob/main/COMMERCIAL-LICENSE.md";

/// One white-label tier: what it is called, how much Service Revenue a year it covers, and its
/// one-time price in US dollars.
pub struct Tier {
    pub name: &'static str,
    pub cap: &'static str,
    pub price_usd: u32,
}

impl Tier {
    /// The price as shown: "USD 1,500".
    pub fn price(&self) -> String {
        format!("USD {}", crate::fmt::thousands(i64::from(self.price_usd)))
    }
}

/// The tiers, cheapest first, as in COMMERCIAL-LICENSE.md.
pub const TIERS: [Tier; 3] = [
    Tier {
        name: "Starter",
        cap: "up to USD 50,000",
        price_usd: 1_500,
    },
    Tier {
        name: "Growth",
        cap: "up to USD 500,000",
        price_usd: 5_000,
    },
    Tier {
        name: "Unlimited",
        cap: "No cap",
        price_usd: 10_000,
    },
];

/// The licensing questions, answered in plain text: shown on `/license/faq` and repeated in its
/// FAQPage structured data, so the two never drift apart.
pub const FAQ: [(&str, &str); 16] = [
    (
        "What licence is CodoSEO released under?",
        "The GNU Affero General Public License v3.0 (AGPL-3.0). CodoSEO is also available under the CodoSEO Commercial Licence, for people who want to run it as a closed-source SaaS.",
    ),
    (
        "Can I use CodoSEO for free?",
        "Yes. Under the AGPL-3.0 you can use, study, modify and self-host CodoSEO at no cost: for personal use, learning and research, inside your company, and to audit your clients' sites when only your team uses the software. You can also run it as a public service for free, as long as you publish any changes you make under the AGPL-3.0.",
    ),
    (
        "When do I need a commercial licence?",
        "When you run a modified version of CodoSEO as a SaaS or web app and want to keep your changes private, or when you white-label CodoSEO under your own brand without publishing your source code. The AGPL-3.0 requires you to offer your source code to the users of a modified network service; the commercial licence replaces that requirement.",
    ),
    (
        "Can I white-label CodoSEO and sell it as my own SaaS?",
        "Yes, with a commercial licence. You may run CodoSEO, and your modified versions of it, as a hosted service under your one brand, charge your customers for access, and keep your modifications private.",
    ),
    (
        "How much does a CodoSEO commercial licence cost?",
        "USD 1,500 for up to USD 50,000 of Service Revenue a year, USD 5,000 for up to USD 500,000, and USD 10,000 with no cap. Each is a one-time payment, not a subscription. Prices exclude VAT and other taxes.",
    ),
    (
        "Is the commercial licence a subscription?",
        "No. You pay once and the licence lasts indefinitely for the versions released during your 12 months of updates.",
    ),
    (
        "What counts as Service Revenue?",
        "Everything you receive from customers for access to or use of your service built on CodoSEO: subscriptions, one-time and lifetime payments, usage fees and add-ons, less VAT or sales tax and refunds.",
    ),
    (
        "What happens if my revenue goes over my tier's cap?",
        "Tell us within 30 days, then pay the difference to the next tier within 30 days of that. You can keep serving your customers while this happens. The Unlimited tier has no cap.",
    ),
    (
        "What updates are included?",
        "Every version of CodoSEO released in the 12 months after you buy. You can keep using those versions for as long as your licence lasts.",
    ),
    (
        "Can I remove the CodoSEO name and logo?",
        "Yes. Your service runs under your own brand, and you must not use the name CodoSEO or its logo for it. Copyright and licence notices stay in the source code, but they need not appear in your user interface.",
    ),
    (
        "Can I resell or sublicense the CodoSEO source code?",
        "No. The licence covers your own hosted service. You may not sell, share or sublicense the source code, or let another business run its own copy under your licence. Each further brand or product needs its own licence.",
    ),
    (
        "Is support included?",
        "Support is not included. You can report bugs and ask questions through the GitHub issue tracker free of charge, and we respond on a best-effort basis. Paid support is available on request.",
    ),
    (
        "Can an individual or a sole trader buy a licence?",
        "Yes. The licence can be bought by a company, by an individual for their business, or by an individual for personal use. Buyers in the EU, EEA or UK who buy as consumers have a 14-day right of withdrawal until the licence starts.",
    ),
    (
        "How do I buy a commercial licence?",
        "Email contact@codoseo.com with your use case and the brand you plan to use. We send an Order Form and a secure payment link, and the licence starts when payment is received.",
    ),
    (
        "Is it cheaper to buy a licence than to build my own SEO crawler?",
        "For most teams, yes. A licence gives you a working crawler written in Rust, 115 SEO checks across 9 categories, accessibility checks, change detection between crawls, scheduled crawls with alerts, AI crawler access checks, a web app, a REST API, an MCP server for AI assistants and a command-line tool, for a one-time price from USD 1,500.",
    ),
    (
        "Who is behind CodoSEO?",
        "CodoSEO is built by the team behind SafrowLabs and RankOrg.",
    ),
];

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/license", get(overview))
        .route("/license/faq", get(faq))
}

#[derive(Template)]
#[template(path = "license/index.html")]
pub struct LicensePage {
    pub base: String,
    pub umami: Option<UmamiConfig>,
    pub tiers: &'static [Tier],
    pub terms_url: &'static str,
    /// Product and offer structured data, ready for a `<script>` element.
    pub json_ld: String,
}

#[derive(Template)]
#[template(path = "license/faq.html")]
pub struct LicenseFaqPage {
    pub base: String,
    pub umami: Option<UmamiConfig>,
    pub faq: &'static [(&'static str, &'static str)],
    pub terms_url: &'static str,
    /// FAQPage structured data, ready for a `<script>` element.
    pub json_ld: String,
}

async fn overview(State(state): State<AppState>) -> Result<Response, AppError> {
    require_cloud(&state)?;
    let base = state.config.origin();
    Ok(html(&LicensePage {
        json_ld: script_json(&product_json_ld(&base)),
        base,
        umami: state.config.umami.clone(),
        tiers: &TIERS,
        terms_url: TERMS_URL,
    })?
    .into_response())
}

async fn faq(State(state): State<AppState>) -> Result<Response, AppError> {
    require_cloud(&state)?;
    Ok(html(&LicenseFaqPage {
        base: state.config.origin(),
        umami: state.config.umami.clone(),
        faq: &FAQ,
        terms_url: TERMS_URL,
        json_ld: script_json(&faq_json_ld()),
    })?
    .into_response())
}

/// The licence as a product with one offer per tier.
pub fn product_json_ld(base: &str) -> Value {
    json!({
        "@context": "https://schema.org",
        "@type": "Product",
        "name": "CodoSEO Commercial Licence",
        "description": "A white-label licence to run CodoSEO, the open-source SEO crawler and monitoring app, as your own branded SaaS and keep your changes private. One-time payment, one brand, 12 months of updates.",
        "url": format!("{base}/license"),
        "brand": {"@type": "Brand", "name": "CodoSEO"},
        "offers": TIERS.iter().map(|t| json!({
            "@type": "Offer",
            "name": format!("{} ({} Service Revenue a year)", t.name, t.cap),
            "price": t.price_usd.to_string(),
            "priceCurrency": "USD",
            "url": format!("{base}/license"),
        })).collect::<Vec<_>>(),
    })
}

/// The questions on `/license/faq` as FAQPage structured data.
pub fn faq_json_ld() -> Value {
    json!({
        "@context": "https://schema.org",
        "@type": "FAQPage",
        "mainEntity": FAQ.iter().map(|(q, a)| json!({
            "@type": "Question",
            "name": q,
            "acceptedAnswer": {"@type": "Answer", "text": a},
        })).collect::<Vec<_>>(),
    })
}

/// JSON safe inside a `<script>` element: `<` is escaped, so no text can close the element.
fn script_json(value: &Value) -> String {
    value.to_string().replace('<', "\\u003c")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn structured_data_matches_the_tiers_and_questions() {
        let product = product_json_ld("https://codoseo.com");
        let offers = product["offers"].as_array().unwrap();
        assert_eq!(offers.len(), TIERS.len());
        assert_eq!(offers[0]["price"], "1500");
        assert_eq!(offers[2]["price"], "10000");
        let faq = faq_json_ld();
        assert_eq!(faq["mainEntity"].as_array().unwrap().len(), FAQ.len());
        assert_eq!(TIERS[0].price(), "USD 1,500");
    }

    #[test]
    fn script_json_cannot_close_the_script_element() {
        let out = script_json(&json!({"text": "</script><b>"}));
        assert!(!out.contains('<'), "{out}");
    }

    #[test]
    fn no_em_dashes_in_the_copy() {
        for (q, a) in FAQ {
            assert!(!q.contains('\u{2014}') && !a.contains('\u{2014}'), "{q}");
        }
    }
}
