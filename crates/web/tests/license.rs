//! `/license` and `/license/faq`: the white-label licence in plain language and its questions,
//! served on the cloud only, indexable, with structured data, in the sitemap, `llms.txt` and the
//! public footers.

mod support;

use axum::http::StatusCode;
use support::{TestApp, cloud_config};

async fn cloud() -> TestApp {
    TestApp::with_config(cloud_config()).await
}

/// The JSON-LD on a page, parsed.
fn json_ld(body: &str) -> serde_json::Value {
    let start = body
        .find(r#"<script type="application/ld+json">"#)
        .expect("the page has structured data");
    let rest = &body[start..];
    let open = rest.find('>').unwrap() + 1;
    let close = rest.find("</script>").unwrap();
    serde_json::from_str(&rest[open..close]).expect("valid JSON-LD")
}

#[tokio::test]
async fn the_licence_page_shows_the_tiers_and_how_to_buy() {
    let res = cloud().await.get("/license", None).await;
    assert_eq!(res.status, StatusCode::OK);
    for needle in [
        r#"<h1 class="q-title">CodoSEO white-label licence</h1>"#,
        r#"<link rel="canonical" href="https://codoseo.com/license">"#,
        r#"<meta name="robots" content="index, follow"#,
        "<th scope=\"row\">Starter</th><td>up to USD 50,000</td><td><strong>USD 1,500</strong></td>",
        "<th scope=\"row\">Growth</th><td>up to USD 500,000</td><td><strong>USD 5,000</strong></td>",
        "<th scope=\"row\">Unlimited</th><td>No cap</td><td><strong>USD 10,000</strong></td>",
        "AGPL-3.0 (free)",
        "mailto:contact@codoseo.com?subject=CodoSEO%20commercial%20licence",
        r#"href="/license/faq""#,
        "https://github.com/SafrowLabs/CodoSEO/blob/main/COMMERCIAL-LICENSE.md",
        "Copyright © 2026 CodoSEO.",
    ] {
        assert!(res.body.contains(needle), "{needle}: {}", res.body);
    }
    let data = json_ld(&res.body);
    assert_eq!(data["@type"], "Product");
    let prices: Vec<_> = data["offers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["price"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(prices, ["1500", "5000", "10000"]);
}

#[tokio::test]
async fn the_faq_page_and_its_structured_data_ask_the_same_questions() {
    let res = cloud().await.get("/license/faq", None).await;
    assert_eq!(res.status, StatusCode::OK);
    assert!(
        res.body
            .contains(r#"<link rel="canonical" href="https://codoseo.com/license/faq">"#)
    );
    let data = json_ld(&res.body);
    assert_eq!(data["@type"], "FAQPage");
    let questions = data["mainEntity"].as_array().unwrap();
    assert!(questions.len() >= 10);
    for q in questions {
        let name = q["name"].as_str().unwrap();
        assert!(
            res.body
                .contains(&format!("<h2>{}</h2>", name.replace('\'', "&#39;"))),
            "{name} is on the page"
        );
    }
    assert!(
        res.body
            .contains("How much does a CodoSEO commercial licence cost?")
    );
}

#[tokio::test]
async fn both_pages_are_in_the_sitemap_llms_txt_and_the_footers() {
    let app = cloud().await;
    let sitemap = app.get("/sitemap.xml", None).await.body;
    let llms = app.get("/llms.txt", None).await.body;
    let landing = app.get("/", None).await.body;
    let legal = app.get("/privacy", None).await.body;
    for path in ["/license", "/license/faq"] {
        let loc = format!("<loc>https://codoseo.com{path}</loc>");
        assert!(sitemap.contains(&loc), "{loc}: {sitemap}");
        assert!(
            llms.contains(&format!("(https://codoseo.com{path})")),
            "llms.txt links {path}"
        );
        assert!(
            landing.contains(&format!(r#"href="{path}""#)),
            "the landing page links {path}"
        );
    }
    assert!(
        legal.contains(r#"href="/license""#),
        "the small footer links it"
    );
}

#[tokio::test]
async fn a_self_hosted_install_serves_neither() {
    let app = TestApp::new().await;
    for path in ["/license", "/license/faq"] {
        assert_eq!(
            app.get(path, None).await.status,
            StatusCode::NOT_FOUND,
            "{path}"
        );
    }
}

#[tokio::test]
async fn the_licensing_pages_name_codoseo_only() {
    let app = cloud().await;
    for path in ["/license", "/license/faq"] {
        let body = app.get(path, None).await.body;
        // The footer's own links aside, the page names neither company.
        // The repository's address (github.com/SafrowLabs/CodoSEO) is not a mention.
        let main = body[body.find("<main").unwrap()..body.find("</main>").unwrap()]
            .replace("github.com/SafrowLabs/CodoSEO", "");
        for name in ["SafrowLabs", "RankOrg", "safrow.com", "rankorg.com"] {
            assert!(!main.contains(name), "{path} mentions {name}");
        }
    }
}
