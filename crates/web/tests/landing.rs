//! The cloud landing page: written for the person responsible for rankings, with every number
//! (plan lines, prices, the size of the free audit) rendered from the code, and only on the cloud.

mod support;

use axum::http::StatusCode;
use codoseo_core::plan::{Plan, PlanLimits};
use codoseo_web::routes::landing::{monthly_price, plan_features};
use support::{TestApp, cloud_config, cloud_config_with};

#[tokio::test]
async fn the_cloud_landing_renders_the_plans_from_the_code() {
    let app = TestApp::with_config(cloud_config()).await;
    let res = app.get("/", None).await;
    assert_eq!(res.status, StatusCode::OK);
    let body = res.body;

    // The hero, the free audit box and its size.
    assert!(
        body.contains(
            r#"<h1>Open-source Cloud <span class="ai">SEO and GEO</span> monitoring.</h1>"#
        ),
        "{body}"
    );
    // The total of SEO and AI visibility checks comes from the registries.
    let total = codoseo_checks::BASE_CHECKS + codoseo_geo::score::GeoCheck::ALL.len();
    assert!(
        body.contains(&format!("<b>{total}</b><span>SEO &amp; GEO checks</span>")),
        "{body}"
    );
    // The blog is in the header and the footer, and in the sitemap.
    assert!(body.contains(r#"<a href="/blog">Blog</a>"#), "{body}");
    let sitemap = app.get("/sitemap.xml", None).await.body;
    assert!(sitemap.contains("/blog</loc>"), "{sitemap}");
    assert!(
        body.contains(r#"<form class="audit-form" method="post" action="/audit">"#),
        "{body}"
    );
    let free = PlanLimits::for_plan(Plan::Free).max_pages.unwrap_or(0);
    assert!(
        body.contains(&format!("Free · up to {free} pages.")),
        "{body}"
    );

    // Prices and every plan line come from the plan limits, so the page can't drift.
    let lite = monthly_price(Plan::Lite).unwrap();
    let pro = monthly_price(Plan::Pro).unwrap();
    assert!(
        body.contains(&format!("<b>${lite}</b><span>a month</span>")),
        "{body}"
    );
    assert!(
        body.contains(&format!("<b>${pro}</b><span>a month</span>")),
        "{body}"
    );
    assert!(body.contains(&format!(
        "Free for your first site. Watch every site you manage from ${lite}."
    )));
    // The comparison leads with the free plan, not the Lite price.
    assert!(body.contains(&format!(
        r#"<td class="us"><span class="y">Free</span><small>1 site; 5 sites for ${lite}</small></td>"#
    )));
    for plan in [Plan::Free, Plan::Lite, Plan::Pro] {
        for line in plan_features(plan) {
            assert!(body.contains(&format!("<span>{line}</span>")), "{line}");
        }
    }
    assert!(body.contains(">Self-host guide</a>"));
    // The old hosted-vs-self-hosted price table is gone from the page.
    assert!(!body.contains(r#"id="self-host""#), "{body}");
    // The FAQ JSON-LD carries the visible prices.
    assert!(body.contains(&format!(
        "Lite at ${lite} a month and Pro at ${pro} a month"
    )));
    // Every check category and its highlights render from the route's table.
    assert!(
        body.contains(r#"<div class="cat"><b>Response</b>"#),
        "{body}"
    );
    assert!(
        body.contains(r#"<li class="r">4xx and 5xx errors</li>"#),
        "{body}"
    );
    // The comparison and the developer block are present.
    // The accessibility card lists the score's checks from the code, with their WCAG criteria.
    let a11y = codoseo_checks::accessibility::SCORE_CHECKS.len();
    assert!(
        body.contains(&format!(
            "{a11y} automated checks of your HTML, each tied to a WCAG 2.2 AA success criterion."
        )),
        "{body}"
    );
    assert!(body.contains(
        "<li><span>Images have alt text</span><small class=\"mono\">WCAG 1.1.1</small></li>"
    ));
    assert!(body.contains("Does CodoSEO check accessibility?"));
    assert!(body.contains("still need a manual review"));
    // Never a promise the checks can't keep.
    let lower = body.to_lowercase();
    for claim in [
        "wcag compliant",
        "makes your site accessible",
        "fully accessible",
    ] {
        assert!(!lower.contains(claim), "{claim}");
    }
    assert!(body.contains("Screaming Frog audits. CodoSEO watches."));
    assert!(body.contains("For developers and AI agents"));
    // Comparisons stay factual: credit other tools' trademarks and make no absolute claims about them.
    assert!(body.contains("are trademarks of their owners; CodoSEO is not affiliated"));
    assert!(!body.contains("does none of that"));
    assert!(!body.contains("fetches your pages as"));
}

#[tokio::test]
async fn self_hosted_installs_have_no_landing_comparison() {
    let app = TestApp::new().await;
    // Signed out, `/` is the sign-in page there, never the landing.
    let res = app.get("/", None).await;
    assert_eq!(res.status, StatusCode::SEE_OTHER);
    let login = app.get("/login", None).await.body;
    assert!(!login.contains("self-host"), "{login}");
}

#[tokio::test]
async fn a_signed_in_visitor_gets_the_same_landing_and_sign_in_takes_them_to_the_app() {
    let app = TestApp::with_config(cloud_config()).await;
    let (_, cookie) = app.login("ana@example.com").await;
    // One page for everyone, so it can be cached whole.
    let signed_out = app.get("/", None).await;
    let signed_in = app.get("/", Some(&cookie)).await;
    assert_eq!(signed_in.status, StatusCode::OK);
    assert_eq!(signed_in.body, signed_out.body);
    assert!(
        signed_in
            .body
            .contains(r#"<a class="ghost" href="/login">Sign in</a>"#)
    );
    assert!(!signed_in.body.contains("Open app"));

    // "Sign in" while signed in goes straight on to the app.
    let res = app.get("/login", Some(&cookie)).await;
    assert_eq!(res.status, StatusCode::SEE_OTHER);
    assert_eq!(res.location(), Some("/app"));

    // The app's home moved to `/app`: no site yet, so onboarding.
    let res = app.get("/app", Some(&cookie)).await;
    assert_eq!(res.status, StatusCode::SEE_OTHER);
    assert_eq!(res.location(), Some("/sites"));
}

#[tokio::test]
async fn the_audit_forms_carry_no_turnstile_widget_even_with_keys() {
    let app = TestApp::with_config(cloud_config_with(&[
        ("TURNSTILE_SITE_KEY", "site-key-123"),
        ("TURNSTILE_SECRET", "shh-secret"),
    ]))
    .await;
    let body = app.get("/", None).await.body;
    assert_eq!(
        body.matches(r#"<form class="audit-form"#).count(),
        2,
        "{body}"
    );
    assert!(!body.contains("cf-turnstile"), "{body}");
    assert!(!body.contains("challenges.cloudflare.com"), "{body}");
}
