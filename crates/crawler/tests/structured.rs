//! Structured data read from whole pages: synthetic fixtures that copy the markup patterns of
//! common real-world pages (with invented names, text and addresses), and Microdata and RDFa
//! written the ways sites write them.

use codoseo_core::structured::{Feature, ItemReport, ProblemKind, StructuredFlags};
use codoseo_crawler::extract::{Extracted, extract};
use url::Url;

fn page(html: &str) -> Extracted {
    extract(
        &Url::parse("https://example.com/page").unwrap(),
        Some("text/html; charset=utf-8"),
        html.as_bytes(),
    )
}

fn fixture(name: &str) -> Extracted {
    let path = format!(
        "{}/tests/fixtures/structured/{name}",
        env!("CARGO_MANIFEST_DIR")
    );
    page(&std::fs::read_to_string(path).unwrap())
}

/// Every problem as `Type: kind subject`, for readable assertions.
fn problems(e: &Extracted) -> Vec<String> {
    e.structured
        .iter()
        .flat_map(|i| {
            i.problems.iter().map(move |p| {
                format!(
                    "{}: {} {}",
                    p.on.as_deref().unwrap_or(&i.types),
                    p.kind.slug(),
                    p.subject
                )
            })
        })
        .collect()
}

fn errors(e: &Extracted) -> Vec<String> {
    e.structured
        .iter()
        .flat_map(|i| {
            i.problems
                .iter()
                .filter(|p| p.kind.is_error())
                .map(move |p| {
                    format!(
                        "{}: {} {}",
                        p.on.as_deref().unwrap_or(&i.types),
                        p.kind.slug(),
                        p.subject
                    )
                })
        })
        .collect()
}

fn dump(name: &str, e: &Extracted) {
    eprintln!("== {name}: {:?}", e.fields.structured);
    for i in &e.structured {
        eprintln!(
            "  {} [{}] features={:?} eligible={:?}",
            i.format.label(),
            i.types,
            Feature::in_mask(i.features).collect::<Vec<_>>(),
            Feature::in_mask(i.eligible).collect::<Vec<_>>()
        );
        for p in &i.problems {
            eprintln!("    - {}", p.message(&i.types));
        }
    }
}

fn item<'a>(e: &'a Extracted, types: &str) -> &'a ItemReport {
    e.structured
        .iter()
        .find(|i| i.types == types)
        .unwrap_or_else(|| panic!("no {types} item in {:?}", e.structured))
}

#[test]
fn real_pages_print_their_findings() {
    // `cargo test -p codoseo-crawler --test structured -- --nocapture` shows what each fixture
    // page has, for reading next to Google's documentation.
    for name in [
        "news_article.html",
        "product.html",
        "recipe.html",
        "event.html",
        "job_posting.html",
        "local_business_microdata.html",
        "author_profile.html",
    ] {
        dump(name, &fixture(name));
    }
}

#[test]
fn newspaper_article() {
    // A NewsArticle with headline, image, author and dates, and its WebPage, in one array.
    let e = fixture("news_article.html");
    let a = item(&e, "NewsArticle");
    assert_eq!(a.features, Feature::Article.mask());
    assert_eq!(a.eligible, Feature::Article.mask());
    assert!(problems(&e).is_empty(), "{:?}", problems(&e));
}

#[test]
fn shop_product_group() {
    // A hosted shop writes a ProductGroup with its variants (not judged as a product) and a
    // second block with a rating but no @context or @type (no item).
    let e = fixture("product.html");
    assert_eq!(e.fields.structured.features, 0);
    assert!(errors(&e).is_empty(), "{:?}", errors(&e));
}

#[test]
fn wordpress_recipe() {
    // An SEO plugin's @graph plus a recipe plugin: Article, WebPage, ImageObject,
    // BreadcrumbList, WebSite, Organization, Person and the Recipe.
    let e = fixture("recipe.html");
    assert_eq!(e.fields.structured.items, 8);
    let r = item(&e, "Recipe");
    assert_eq!(r.eligible, Feature::Recipe.mask());
    assert!(errors(&e).is_empty(), "{:?}", errors(&e));
    let s = e.fields.structured;
    for f in [
        Feature::Recipe,
        Feature::Breadcrumb,
        Feature::Article,
        Feature::Organization,
    ] {
        assert!(s.is_eligible(f), "{f:?}");
    }
}

#[test]
fn ticketing_event() {
    // A Festival at a Place with an address, and a breadcrumb of @id items. Its
    // SpeakableSpecification spells `xpath` as `xPath`, which Google reads as `xpath`.
    let e = fixture("event.html");
    assert_eq!(item(&e, "Festival").eligible, Feature::Event.mask());
    assert!(errors(&e).is_empty(), "{:?}", errors(&e));
}

#[test]
fn job_board_posting() {
    let e = fixture("job_posting.html");
    assert_eq!(item(&e, "JobPosting").eligible, Feature::JobPosting.mask());
    assert!(errors(&e).is_empty(), "{:?}", errors(&e));
}

#[test]
fn store_locator_page_in_microdata() {
    // A restaurant location page in Microdata: the restaurant (with itemref, so stray itemprops
    // elsewhere are not reported) with its address, geo and opening hours, offers whose list
    // items leave out </li>, a breadcrumb in a list, and an FAQ (retired as a rich result).
    let e = fixture("local_business_microdata.html");
    assert!(
        e.fields
            .structured
            .flags
            .contains(StructuredFlags::MICRODATA)
    );
    let r = item(&e, "FastFoodRestaurant");
    assert_eq!(r.eligible, Feature::LocalBusiness.mask());
    assert_eq!(
        item(&e, "BreadcrumbList").eligible,
        Feature::Breadcrumb.mask()
    );
    assert!(errors(&e).is_empty(), "{:?}", errors(&e));
    // The FAQ's questions are inside it, not items of their own.
    assert_eq!(e.fields.structured.items, 3);
}

#[test]
fn wordpress_author_archive() {
    // The Person names the ProfilePage as its mainEntityOfPage instead of the page naming it
    // as mainEntity: that counts as the page's main entity.
    let e = fixture("author_profile.html");
    assert_eq!(
        item(&e, "ProfilePage").eligible,
        Feature::ProfilePage.mask()
    );
    assert!(errors(&e).is_empty(), "{:?}", errors(&e));
}

// ---- Microdata ----

#[test]
fn microdata_product_with_nested_offer_and_rating() {
    let e = page(
        r#"<div itemscope itemtype="https://schema.org/Product">
          <h1 itemprop="name">Executive Anvil</h1>
          <img itemprop="image" src="/anvil.jpg" alt="">
          <p itemprop="description">Sleeker than ACME's Classic Anvil.</p>
          <span itemprop="brand" itemscope itemtype="https://schema.org/Brand"><span itemprop="name">ACME</span></span>
          <div itemprop="aggregateRating" itemscope itemtype="https://schema.org/AggregateRating">
            Rated <span itemprop="ratingValue">4.4</span>/5 based on <span itemprop="reviewCount">89</span> reviews
          </div>
          <div itemprop="offers" itemscope itemtype="https://schema.org/Offer">
            <meta itemprop="priceCurrency" content="USD">
            $<span itemprop="price">119.99</span>
            <link itemprop="availability" href="https://schema.org/InStock">In stock
          </div>
        </div>"#,
    );
    assert!(problems(&e).is_empty(), "{:?}", problems(&e));
    let p = item(&e, "Product");
    assert_eq!(
        p.eligible,
        Feature::ProductSnippet.mask() | Feature::MerchantListing.mask()
    );
    assert_eq!(e.fields.structured.items, 1);
}

#[test]
fn microdata_list_items_closed_by_the_next_one() {
    // `</li>` may be left out; the next `<li>` closes the open one, as in a browser.
    let e = page(
        r#"<ol itemscope itemtype="https://schema.org/BreadcrumbList">
          <li itemprop="itemListElement" itemscope itemtype="https://schema.org/ListItem">
            <a itemprop="item" href="/books"><span itemprop="name">Books</span></a>
            <meta itemprop="position" content="1">
          <li itemprop="itemListElement" itemscope itemtype="https://schema.org/ListItem">
            <a itemprop="item" href="/books/sf"><span itemprop="name">SF</span></a>
            <meta itemprop="position" content="2">
        </ol>
        <p>after</p>"#,
    );
    assert!(problems(&e).is_empty(), "{:?}", problems(&e));
    assert_eq!(
        item(&e, "BreadcrumbList").eligible,
        Feature::Breadcrumb.mask()
    );
}

#[test]
fn microdata_paragraphs_close_like_in_a_browser() {
    // A `<div>` can't be inside a `<p>`: the browser ends the paragraph first, so the
    // itemprop in the div belongs to no item there either.
    let e = page(
        r#"<p itemscope itemtype="https://schema.org/Person"><span itemprop="name">Ann</span>
           <div itemprop="jobTitle">Chef</div></p>"#,
    );
    assert_eq!(errors(&e), [": unreadable microdata_prop_without_scope"]);
}

#[test]
fn microdata_markup_that_cant_be_read() {
    let e = page(
        r#"<div itemscope itemtype="Product"><span itemprop="name">A</span></div>
           <div itemtype="https://schema.org/Product"><span itemprop="name">B</span></div>"#,
    );
    let msgs: Vec<String> = e
        .structured
        .iter()
        .flat_map(|i| i.problems.iter().map(|p| p.message("")))
        .collect();
    assert_eq!(
        msgs,
        [
            "Microdata itemtype 'Product' is not a full address like https://schema.org/Product, so the item can't be read.",
            "Microdata itemtype 'https://schema.org/Product' is on an element without itemscope, so it is ignored.",
            "Microdata itemprop 'name' is outside any itemscope, so it belongs to no item.",
        ]
    );
    assert!(
        e.fields
            .structured
            .flags
            .contains(StructuredFlags::UNREADABLE)
    );
}

#[test]
fn itemprop_elsewhere_is_fine_on_a_page_that_uses_itemref() {
    let e = page(
        r#"<div itemscope itemtype="https://schema.org/Person" itemref="extra"><span itemprop="name">Ann</span></div>
           <p id="extra" itemprop="jobTitle">Chef</p>"#,
    );
    assert!(problems(&e).is_empty(), "{:?}", problems(&e));
}

#[test]
fn microdata_vocabulary_problems() {
    let e = page(
        r#"<div itemscope itemtype="http://schema.org/Prodcut"><span itemprop="name">A</span></div>
           <div itemscope itemtype="http://schema.org/Organization"><span itemprop="name">B</span>
             <span itemprop="headline">x</span><a itemprop="url" href="/">home</a><img itemprop="logo" src="/l.png"></div>
           <div itemscope itemtype="http://data-vocabulary.org/Breadcrumb"><span itemprop="title">old</span></div>"#,
    );
    assert_eq!(
        errors(&e),
        [
            "Prodcut: unknown_type Prodcut",
            "Organization: property_not_for_type headline"
        ]
    );
}

#[test]
fn microdata_values_from_attributes_and_text() {
    let e = page(
        r#"<article itemscope itemtype="https://schema.org/Event">
             <h2 itemprop="name">Gig</h2>
             <time itemprop="startDate" datetime="2025-07-21T19:00">July 21</time>
             <div itemprop="location" itemscope itemtype="https://schema.org/Place">
               <span itemprop="name">Hall</span>
               <address itemprop="address">1 Main St</address>
             </div>
           </article>"#,
    );
    assert!(errors(&e).is_empty(), "{:?}", errors(&e));
    assert_eq!(item(&e, "Event").eligible, Feature::Event.mask());
}

#[test]
fn template_content_is_not_read() {
    let e = page(
        r#"<template><div itemscope itemtype="https://schema.org/Product"><span itemprop="name">A</span></div></template>
           <span itemprop="name">loose</span>"#,
    );
    assert_eq!(e.fields.structured.items, 0);
    // The loose itemprop outside the template is still noticed.
    assert_eq!(errors(&e), [": unreadable microdata_prop_without_scope"]);
}

#[test]
fn a_hostile_page_stays_bounded() {
    let mut html = String::new();
    for _ in 0..3000 {
        html.push_str(
            r#"<div itemscope itemtype="https://schema.org/Thing" itemprop="subjectOf">"#,
        );
    }
    html.push_str(&"x".repeat(2_000_000));
    let e = page(&html);
    assert!(
        e.fields
            .structured
            .flags
            .contains(StructuredFlags::TRUNCATED)
    );
    assert!(e.structured.len() <= codoseo_core::structured::MAX_ITEMS_PER_PAGE);

    // A huge text value is kept short.
    let mut html =
        String::from(r#"<div itemscope itemtype="https://schema.org/Recipe"><p itemprop="name">"#);
    html.push_str(&"word ".repeat(400_000));
    html.push_str("</p></div>");
    let e = page(&html);
    assert_eq!(e.fields.structured.items, 1);
}

// ---- RDFa ----

#[test]
fn rdfa_lite_product() {
    let e = page(
        r#"<div vocab="https://schema.org/" typeof="Product">
             <span property="name">Anvil</span>
             <img property="image" src="/a.jpg" alt="">
             <div property="offers" typeof="Offer">
               <meta property="priceCurrency" content="USD">
               <span property="price" content="119.99">$119.99</span>
               <link property="availability" href="https://schema.org/InStock">
             </div>
           </div>"#,
    );
    assert!(e.fields.structured.flags.contains(StructuredFlags::RDFA));
    assert!(errors(&e).is_empty(), "{:?}", errors(&e));
    assert_eq!(
        item(&e, "Product").eligible,
        Feature::ProductSnippet.mask() | Feature::MerchantListing.mask()
    );
}

#[test]
fn rdfa_without_vocab_and_open_graph() {
    // Open Graph tags are RDFa of another vocabulary: never judged.
    let e = page(
        r#"<html prefix="og: https://ogp.me/ns#"><head><meta property="og:title" content="T">
           <meta property="article:published_time" content="2024"></head>
           <body><div typeof="Product"><span property="name">A</span></div>
           <div vocab="https://schema.org/"><span property="name">page name</span></div></body></html>"#,
    );
    assert_eq!(errors(&e), [": unreadable rdfa_no_vocab"]);
    assert_eq!(e.fields.structured.items, 0);
}

// ---- JSON-LD on the page ----

#[test]
fn jsonld_status_is_unchanged() {
    use codoseo_core::page::JsonLdStatus;
    let e = page(
        r#"<script type="application/ld+json">{"@context":"https://schema.org","@type":"Thing"</script>"#,
    );
    assert_eq!(e.fields.jsonld, JsonLdStatus::Invalid);
    assert_eq!(e.fields.structured.items, 0);
    let e = page(
        r#"<script type="application/ld+json">{"@context":"https://schema.org","@type":"Thing","name":"x"}</script>
           <script type="application/ld+json">[]</script>"#,
    );
    assert_eq!(e.fields.jsonld, JsonLdStatus::Valid(2));
    assert_eq!(e.fields.structured.items, 1);
    let e = page("<p>no structured data</p>");
    assert_eq!(e.fields.jsonld, JsonLdStatus::Absent);
    assert!(e.fields.structured.is_empty() && e.structured.is_empty());
}

#[test]
fn microdata_and_json_ld_on_one_page() {
    let e = page(
        r#"<script type="application/ld+json">{"@context":"https://schema.org","@type":"Organization","name":"A","url":"https://a.com","logo":"https://a.com/l.png"}</script>
           <nav itemscope itemtype="https://schema.org/BreadcrumbList">
             <span itemprop="itemListElement" itemscope itemtype="https://schema.org/ListItem">
               <a itemprop="item" href="/"><span itemprop="name">Home</span></a><meta itemprop="position" content="1"></span>
           </nav>"#,
    );
    let s = e.fields.structured;
    assert!(
        s.flags.contains(StructuredFlags::JSON_LD) && s.flags.contains(StructuredFlags::MICRODATA)
    );
    assert_eq!(s.items, 2);
    assert!(s.is_eligible(Feature::Organization) && s.is_eligible(Feature::Breadcrumb));
    assert!(problems(&e).is_empty(), "{:?}", problems(&e));
}

#[test]
fn problem_kinds_are_what_the_checks_read() {
    // Each kind sets its own flag, which is what the page checks read.
    let e = page(
        r#"<script type="application/ld+json">{"@context":"https://schema.org","@type":"Recipe","name":"Soup","colour":"red"}</script>"#,
    );
    let f = e.fields.structured.flags;
    assert!(f.contains(StructuredFlags::REQUIRED_MISSING));
    assert!(f.contains(StructuredFlags::RECOMMENDED_MISSING));
    assert!(f.contains(StructuredFlags::UNKNOWN_PROPERTY));
    assert!(!f.contains(StructuredFlags::UNKNOWN_TYPE));
    assert!(
        e.structured[0]
            .problems
            .iter()
            .any(|p| p.kind == ProblemKind::RequiredMissing)
    );
}
