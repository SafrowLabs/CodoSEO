//! The structured data validator on realistic JSON-LD: for every rule a case where it fires
//! and one where correct markup leaves it quiet. The markup follows the examples in Google's
//! structured data documentation (read 2026-12-02) and what CMS plugins write.

use codoseo_core::structured::jsonld::read_block;
use codoseo_core::structured::{
    Feature, Graph, Limits, PageStructured, ProblemKind, StructuredFlags, validate,
};

fn check(json: &str) -> PageStructured {
    let mut g = Graph::default();
    let value: serde_json::Value = serde_json::from_str(json).expect("test JSON parses");
    read_block(&mut g, &value, &Limits::DEFAULT);
    validate(&g)
}

/// The problems of one kind, as `subject` (or `feature:subject` for rich result rules).
fn of(ps: &PageStructured, kind: ProblemKind) -> Vec<String> {
    ps.items
        .iter()
        .flat_map(|i| i.problems.iter())
        .filter(|p| p.kind == kind)
        .map(|p| match p.feature {
            Some(f) => format!("{}:{}", f.slug(), p.subject),
            None => p.subject.clone(),
        })
        .collect()
}

fn required(ps: &PageStructured) -> Vec<String> {
    of(ps, ProblemKind::RequiredMissing)
}

fn recommended(ps: &PageStructured) -> Vec<String> {
    of(ps, ProblemKind::RecommendedMissing)
}

/// Every problem that is an error (not a recommendation).
fn errors(ps: &PageStructured) -> Vec<String> {
    ps.items
        .iter()
        .flat_map(|i| i.problems.iter())
        .filter(|p| p.kind.is_error())
        .map(|p| format!("{} {}", p.kind.slug(), p.subject))
        .collect()
}

fn eligible(ps: &PageStructured, f: Feature) -> bool {
    ps.summary.has_feature(f) && ps.summary.is_eligible(f)
}

fn found_not_eligible(ps: &PageStructured, f: Feature) -> bool {
    ps.summary.has_feature(f) && !ps.summary.is_eligible(f)
}

// ---- Article ----

#[test]
fn article_complete_has_nothing_to_say() {
    let ps = check(
        r#"{"@context":"https://schema.org","@type":"NewsArticle",
            "headline":"Title of a News Article",
            "image":["https://example.com/photos/1x1/photo.jpg","https://example.com/photos/16x9/photo.jpg"],
            "datePublished":"2024-01-05T08:00:00+08:00","dateModified":"2024-02-05T09:20:00+08:00",
            "author":[{"@type":"Person","name":"Jane Doe","url":"https://example.com/profile/janedoe123"}]}"#,
    );
    assert!(eligible(&ps, Feature::Article));
    assert!(
        errors(&ps).is_empty() && recommended(&ps).is_empty(),
        "{:?}",
        ps.items
    );
    assert_eq!(ps.summary.items, 1);
    assert!(ps.summary.flags.contains(StructuredFlags::JSON_LD));
}

#[test]
fn article_without_image_or_author_is_still_eligible_with_recommendations() {
    let ps = check(r#"{"@context":"https://schema.org","@type":"BlogPosting","headline":"H"}"#);
    // Google has no required Article properties.
    assert!(eligible(&ps, Feature::Article));
    assert!(required(&ps).is_empty());
    assert_eq!(recommended(&ps), ["article:image", "article:author"]);
    // A BlogPosting is an article, not a forum post.
    assert!(!ps.summary.has_feature(Feature::DiscussionForum));
    // The dates the Rich Results Test doesn't ask for aren't asked for.
    assert!(!recommended(&ps).iter().any(|r| r.contains("date")));
}

// ---- Breadcrumb ----

#[test]
fn breadcrumb_last_item_may_skip_item() {
    let ps = check(
        r#"{"@context":"https://schema.org","@type":"BreadcrumbList","itemListElement":[
            {"@type":"ListItem","position":1,"name":"Books","item":"https://example.com/books"},
            {"@type":"ListItem","position":2,"name":"Science Fiction","item":"https://example.com/books/sciencefiction"},
            {"@type":"ListItem","position":3,"name":"Award Winners"}]}"#,
    );
    assert!(eligible(&ps, Feature::Breadcrumb));
    assert!(errors(&ps).is_empty(), "{:?}", errors(&ps));
}

#[test]
fn breadcrumb_missing_position_or_middle_item_fires() {
    let ps = check(
        r#"{"@context":"https://schema.org","@type":"BreadcrumbList","itemListElement":[
            {"@type":"ListItem","name":"Books","item":"https://example.com/books"},
            {"@type":"ListItem","position":2,"name":"Science Fiction"},
            {"@type":"ListItem","position":3,"name":"Award Winners"}]}"#,
    );
    assert!(found_not_eligible(&ps, Feature::Breadcrumb));
    assert_eq!(
        required(&ps),
        [
            "breadcrumb:itemListElement.position",
            "breadcrumb:itemListElement.item"
        ]
    );
}

#[test]
fn breadcrumb_item_as_a_named_thing_needs_no_name() {
    let ps = check(
        r#"{"@context":"https://schema.org","@type":"BreadcrumbList","itemListElement":[
            {"@type":"ListItem","position":1,"item":{"@id":"https://example.com/books","name":"Books"}},
            {"@type":"ListItem","position":2,"item":{"@id":"https://example.com/books/sf"}}]}"#,
    );
    assert!(eligible(&ps, Feature::Breadcrumb), "{:?}", required(&ps));
    // A crumb whose item is a bare URL needs its own name.
    let ps = check(
        r#"{"@context":"https://schema.org","@type":"BreadcrumbList","itemListElement":[
            {"@type":"ListItem","position":1,"item":"https://example.com/books"},
            {"@type":"ListItem","position":2,"name":"SF"}]}"#,
    );
    assert_eq!(required(&ps), ["breadcrumb:itemListElement.name"]);
}

#[test]
fn breadcrumb_without_items_fires() {
    let ps = check(r#"{"@context":"https://schema.org","@type":"BreadcrumbList"}"#);
    assert_eq!(required(&ps), ["breadcrumb:itemListElement"]);
}

// ---- Product snippet and merchant listing ----

const PRODUCT: &str = r#"{"@context":"https://schema.org/","@type":"Product",
    "name":"Executive Anvil","image":["https://example.com/photos/1x1/photo.jpg"],
    "description":"Sleeker than ACME's Classic Anvil.","sku":"0446310786","mpn":"925872",
    "brand":{"@type":"Brand","name":"ACME"},
    "review":{"@type":"Review","reviewRating":{"@type":"Rating","ratingValue":4,"bestRating":5},
              "author":{"@type":"Person","name":"Fred Benson"}},
    "aggregateRating":{"@type":"AggregateRating","ratingValue":4.4,"reviewCount":89},
    "offers":{"@type":"Offer","url":"https://example.com/anvil","priceCurrency":"USD","price":119.99,
              "priceValidUntil":"2020-11-20","itemCondition":"https://schema.org/UsedCondition",
              "availability":"https://schema.org/InStock"}}"#;

#[test]
fn product_complete_is_eligible_for_snippets_and_merchant_listings() {
    let ps = check(PRODUCT);
    assert!(eligible(&ps, Feature::ProductSnippet));
    assert!(eligible(&ps, Feature::MerchantListing));
    assert!(errors(&ps).is_empty(), "{:?}", errors(&ps));
    assert!(recommended(&ps).is_empty(), "{:?}", recommended(&ps));
}

#[test]
fn product_without_offer_rating_or_review_is_not_eligible() {
    let ps = check(r#"{"@context":"https://schema.org","@type":"Product","name":"Anvil"}"#);
    assert!(found_not_eligible(&ps, Feature::ProductSnippet));
    assert_eq!(
        required(&ps),
        ["product_snippet:offers|review|aggregateRating"]
    );
    // No offer, so no merchant listing to judge.
    assert!(!ps.summary.has_feature(Feature::MerchantListing));
    let p = &ps.items[0].problems[0];
    assert_eq!(
        p.message("Product"),
        "Product: missing 'offers' or 'review' or 'aggregateRating', so this page can't show the price, stock or star rating in Google results."
    );
}

#[test]
fn offer_without_price_fires_and_price_specification_counts() {
    let ps = check(
        r#"{"@context":"https://schema.org","@type":"Product","name":"Anvil","image":"a.jpg",
            "offers":{"@type":"Offer","priceCurrency":"USD","availability":"https://schema.org/InStock"}}"#,
    );
    assert_eq!(
        required(&ps),
        [
            "product_snippet:offers.price",
            "merchant_listing:offers.price"
        ]
    );
    let ps = check(
        r#"{"@context":"https://schema.org","@type":"Product","name":"Anvil","image":"a.jpg",
            "description":"d","brand":{"@type":"Brand","name":"B"},
            "offers":{"@type":"Offer","availability":"https://schema.org/InStock",
              "priceSpecification":{"@type":"UnitPriceSpecification","price":10,"priceCurrency":"EUR"}}}"#,
    );
    assert!(errors(&ps).is_empty(), "{:?}", errors(&ps));
    assert!(eligible(&ps, Feature::MerchantListing));
}

#[test]
fn merchant_listing_needs_image_and_currency() {
    let ps = check(
        r#"{"@context":"https://schema.org","@type":"Product","name":"Anvil",
            "offers":{"@type":"Offer","price":"10.00","availability":"https://schema.org/InStock"}}"#,
    );
    // The snippet is fine without them; the merchant listing is not.
    assert!(eligible(&ps, Feature::ProductSnippet));
    assert!(found_not_eligible(&ps, Feature::MerchantListing));
    assert_eq!(
        required(&ps),
        [
            "merchant_listing:image",
            "merchant_listing:offers.priceCurrency"
        ]
    );
}

#[test]
fn aggregate_offer_is_a_snippet_only() {
    let ps = check(
        r#"{"@context":"https://schema.org","@type":"Product","name":"Anvil",
            "offers":{"@type":"AggregateOffer","lowPrice":"9","highPrice":"20","priceCurrency":"USD","offerCount":3}}"#,
    );
    assert!(eligible(&ps, Feature::ProductSnippet));
    assert!(!ps.summary.has_feature(Feature::MerchantListing));
    let ps = check(
        r#"{"@context":"https://schema.org","@type":"Product","name":"Anvil",
            "offers":{"@type":"AggregateOffer","highPrice":"20"}}"#,
    );
    assert_eq!(
        required(&ps),
        [
            "product_snippet:offers.lowPrice",
            "product_snippet:offers.priceCurrency"
        ]
    );
}

#[test]
fn a_rating_without_a_count_fires() {
    let ps = check(
        r#"{"@context":"https://schema.org","@type":"Product","name":"Anvil",
            "aggregateRating":{"@type":"AggregateRating","ratingValue":"4.4"}}"#,
    );
    assert!(found_not_eligible(&ps, Feature::ProductSnippet));
    assert_eq!(
        required(&ps),
        ["product_snippet:aggregateRating.ratingCount|reviewCount"]
    );
}

#[test]
fn a_nested_review_needs_an_author_and_a_rating_but_not_item_reviewed() {
    let ps = check(
        r#"{"@context":"https://schema.org","@type":"Product","name":"Anvil",
            "review":[{"@type":"Review","reviewBody":"Great"}]}"#,
    );
    assert_eq!(
        required(&ps),
        [
            "product_snippet:review.author",
            "product_snippet:review.reviewRating"
        ]
    );
    assert!(!required(&ps).iter().any(|r| r.contains("itemReviewed")));
}

#[test]
fn product_groups_are_not_judged_as_products() {
    let ps = check(
        r#"{"@context":"https://schema.org","@type":"ProductGroup","name":"Slipper","productGroupID":"1",
            "hasVariant":[{"@type":"Product","name":"Slipper 9","offers":{"@type":"Offer","price":"95","priceCurrency":"USD"}}]}"#,
    );
    assert_eq!(ps.summary.features, 0);
    assert!(errors(&ps).is_empty(), "{:?}", errors(&ps));
}

// ---- Review snippet ----

#[test]
fn a_review_on_its_own_needs_what_it_reviews() {
    let ps = check(
        r#"{"@context":"https://schema.org/","@type":"Review",
            "itemReviewed":{"@type":"Restaurant","name":"Legal Seafood"},
            "reviewRating":{"@type":"Rating","ratingValue":4},
            "author":{"@type":"Person","name":"Bob Smith"},
            "publisher":{"@type":"Organization","name":"Washington Times"},
            "datePublished":"2024-01-01"}"#,
    );
    assert!(eligible(&ps, Feature::ReviewSnippet));
    assert!(errors(&ps).is_empty(), "{:?}", errors(&ps));
    let ps = check(
        r#"{"@context":"https://schema.org/","@type":"Review",
            "reviewRating":{"@type":"Rating"},"author":{"@type":"Person","name":"Bob"}}"#,
    );
    assert_eq!(
        required(&ps),
        [
            "review_snippet:itemReviewed",
            "review_snippet:reviewRating.ratingValue"
        ]
    );
}

#[test]
fn an_aggregate_rating_on_its_own() {
    let ps = check(
        r#"{"@context":"https://schema.org/","@type":"AggregateRating",
            "itemReviewed":{"@type":"Book","name":"The Catcher in the Rye"},
            "ratingValue":"88","bestRating":"100","ratingCount":"20"}"#,
    );
    assert!(eligible(&ps, Feature::ReviewSnippet), "{:?}", required(&ps));
    let ps = check(
        r#"{"@context":"https://schema.org/","@type":"AggregateRating",
            "itemReviewed":{"@type":"Book"},"ratingValue":"88"}"#,
    );
    assert_eq!(
        required(&ps),
        [
            "review_snippet:itemReviewed.name",
            "review_snippet:ratingCount|reviewCount"
        ]
    );
}

#[test]
fn fact_checks_are_not_review_snippets() {
    let ps =
        check(r#"{"@context":"https://schema.org","@type":"ClaimReview","url":"https://e.com"}"#);
    assert_eq!(ps.summary.features, 0);
}

// ---- Organization and local business ----

#[test]
fn organization_has_recommendations_only() {
    let ps = check(r#"{"@context":"https://schema.org","@type":"Organization","name":"Acme"}"#);
    assert!(eligible(&ps, Feature::Organization));
    assert!(required(&ps).is_empty());
    assert_eq!(recommended(&ps), ["organization:url", "organization:logo"]);
    let ps = check(
        r#"{"@context":"https://schema.org","@type":"Organization","name":"Acme","url":"https://acme.com",
            "logo":"https://acme.com/logo.png","sameAs":["https://x.com/acme"]}"#,
    );
    assert!(errors(&ps).is_empty() && recommended(&ps).is_empty());
}

#[test]
fn local_business_needs_name_and_address() {
    let ps = check(
        r#"{"@context":"https://schema.org","@type":"Restaurant","name":"Dave's Steak House",
            "address":{"@type":"PostalAddress","streetAddress":"148 W 51st St","addressLocality":"New York",
                       "addressRegion":"NY","postalCode":"10019","addressCountry":"US"},
            "geo":{"@type":"GeoCoordinates","latitude":40.761293,"longitude":-73.982294},
            "url":"https://www.example.com/restaurant-locations/manhattan","telephone":"+12122459600",
            "servesCuisine":"American","priceRange":"$$$",
            "openingHoursSpecification":[{"@type":"OpeningHoursSpecification","dayOfWeek":["Monday","Tuesday"],
                "opens":"11:30","closes":"22:00"}]}"#,
    );
    assert!(eligible(&ps, Feature::LocalBusiness));
    // A local business is not also judged as an organization.
    assert!(!ps.summary.has_feature(Feature::Organization));
    assert!(
        errors(&ps).is_empty() && recommended(&ps).is_empty(),
        "{:?}",
        ps.items
    );
    let ps = check(
        r#"{"@context":"https://schema.org","@type":"Dentist","name":"Smile","telephone":"1",
            "url":"https://e.com","geo":{"@type":"GeoCoordinates","latitude":1,"longitude":2},
            "openingHours":"Mo-Fr 09:00-17:00"}"#,
    );
    assert_eq!(required(&ps), ["local_business:address"]);
    assert!(
        recommended(&ps).is_empty(),
        "openingHours counts: {:?}",
        recommended(&ps)
    );
}

// ---- Event ----

#[test]
fn event_needs_a_place_with_an_address() {
    let full = r#"{"@context":"https://schema.org","@type":"Event","name":"The Adventures of Kira and Morrison",
        "startDate":"2025-07-21T19:00-05:00","endDate":"2025-07-21T23:00-05:00",
        "eventStatus":"https://schema.org/EventScheduled",
        "location":{"@type":"Place","name":"Snickerpark Stadium","address":{"@type":"PostalAddress",
            "streetAddress":"100 West Snickerpark Dr","addressLocality":"Snickertown","postalCode":"19019",
            "addressRegion":"PA","addressCountry":"US"}},
        "image":["https://example.com/photos/1x1/photo.jpg"],"description":"The Adventures of Kira and Morrison is coming to Snickertown in a can't miss performance.",
        "offers":{"@type":"Offer","url":"https://www.example.com/event_offer/12345_202403180430","price":30,
            "priceCurrency":"USD","availability":"https://schema.org/InStock","validFrom":"2024-05-21T12:00"},
        "performer":{"@type":"PerformingGroup","name":"Kira and Morrison"},
        "organizer":{"@type":"Organization","name":"Kira and Morrison Music","url":"https://kiraandmorrisonmusic.com"}}"#;
    let ps = check(full);
    assert!(eligible(&ps, Feature::Event));
    assert!(
        errors(&ps).is_empty() && recommended(&ps).is_empty(),
        "{:?}",
        ps.items
    );

    let ps = check(
        r#"{"@context":"https://schema.org","@type":"MusicEvent","name":"Gig",
            "location":{"@type":"Place","name":"The Hall"}}"#,
    );
    assert_eq!(required(&ps), ["event:startDate", "event:location.address"]);
}

#[test]
fn event_locations_that_are_not_judged() {
    // An online event, a text location and a reference are not asked for an address.
    for location in [
        r#"{"@type":"VirtualLocation","url":"https://stream.example.com"}"#,
        r#""The Hall, Main Street""#,
        r##"{"@id":"#venue"}"##,
    ] {
        let ps = check(&format!(
            r#"{{"@context":"https://schema.org","@type":"Event","name":"E","startDate":"2025-01-01","location":{location}}}"#
        ));
        assert!(
            eligible(&ps, Feature::Event),
            "{location}: {:?}",
            required(&ps)
        );
    }
}

// ---- Recipe ----

#[test]
fn recipe_needs_a_name_and_an_image() {
    let ps = check(
        r#"{"@context":"https://schema.org/","@type":"Recipe","name":"Non-Alcoholic Piña Colada",
            "image":["https://example.com/photos/1x1/photo.jpg"],
            "author":{"@type":"Person","name":"Mary Stone"},"datePublished":"2024-03-10",
            "description":"This non-alcoholic pina colada is everyone's favorite!",
            "recipeCuisine":"American","prepTime":"PT1M","cookTime":"PT2M","totalTime":"PT3M",
            "keywords":"non-alcoholic","recipeYield":"4 servings","recipeCategory":"Drink",
            "nutrition":{"@type":"NutritionInformation","calories":"120 calories"},
            "aggregateRating":{"@type":"AggregateRating","ratingValue":5,"ratingCount":18},
            "recipeIngredient":["400ml of pineapple juice","100ml cream of coconut","ice"],
            "recipeInstructions":[{"@type":"HowToStep","name":"Blend","text":"Blend 400ml of pineapple juice and 100ml cream of coconut until smooth.","url":"https://example.com/non-alcoholic-pina-colada#step1","image":"https://example.com/photos/non-alcoholic-pina-colada/step1.jpg"}],
            "video":{"@type":"VideoObject","name":"How to Make a Non-Alcoholic Piña Colada","description":"This is how you make a non-alcoholic piña colada.",
                "thumbnailUrl":["https://example.com/photos/1x1/photo.jpg"],"contentUrl":"https://www.example.com/video123.mp4",
                "embedUrl":"https://www.example.com/videoplayer?video=123","uploadDate":"2024-02-05T08:00:00+08:00","duration":"PT1M33S",
                "interactionStatistic":{"@type":"InteractionCounter","interactionType":{"@type":"WatchAction"},"userInteractionCount":2347},
                "expires":"2024-02-05T08:00:00+08:00"}}"#,
    );
    assert!(eligible(&ps, Feature::Recipe));
    assert!(
        errors(&ps).is_empty() && recommended(&ps).is_empty(),
        "{:?}",
        ps.items
    );
    let ps = check(r#"{"@context":"https://schema.org/","@type":"Recipe","name":"Soup"}"#);
    assert_eq!(required(&ps), ["recipe:image"]);
    assert!(recommended(&ps).contains(&"recipe:recipeIngredient".to_owned()));
}

// ---- Video ----

#[test]
fn video_needs_a_thumbnail_and_an_upload_date() {
    let ps = check(
        r#"{"@context":"https://schema.org","@type":"VideoObject","name":"Introducing the self-driving bicycle in the Netherlands",
            "description":"This spring, Google is introducing the self-driving bicycle in Amsterdam.",
            "thumbnailUrl":["https://example.com/photos/1x1/photo.jpg"],"uploadDate":"2024-03-31T08:00:00+08:00",
            "duration":"PT1M54S","contentUrl":"https://www.example.com/video/123/file.mp4"}"#,
    );
    assert!(eligible(&ps, Feature::Video));
    assert!(errors(&ps).is_empty() && recommended(&ps).is_empty());
    let ps = check(
        r#"{"@context":"https://schema.org","@type":"VideoObject","name":"V","embedUrl":"https://youtube.com/embed/x"}"#,
    );
    assert_eq!(required(&ps), ["video:thumbnailUrl", "video:uploadDate"]);
    // embedUrl stands in for contentUrl.
    assert!(!recommended(&ps).iter().any(|r| r.contains("contentUrl")));
}

// ---- Job posting ----

const JOB: &str = r#"{"@context":"https://schema.org/","@type":"JobPosting","title":"Software Engineer",
    "description":"<p>Google aspires to be an organization that reflects the globally diverse audience.</p>",
    "identifier":{"@type":"PropertyValue","name":"Google","value":"1234567"},
    "datePosted":"2024-01-18","validThrough":"2024-03-18T00:00",
    "hiringOrganization":{"@type":"Organization","name":"Google","sameAs":"https://www.google.com","logo":"https://www.example.com/images/logo.png"},
    "jobLocation":{"@type":"Place","address":{"@type":"PostalAddress","streetAddress":"1600 Amphitheatre Pkwy",
        "addressLocality":"Mountain View","addressRegion":"CA","postalCode":"94043","addressCountry":"US"}},
    "employmentType":"FULL_TIME",
    "baseSalary":{"@type":"MonetaryAmount","currency":"USD","value":{"@type":"QuantitativeValue","value":40.00,"unitText":"HOUR"}}}"#;

#[test]
fn job_posting_complete() {
    let ps = check(JOB);
    assert!(eligible(&ps, Feature::JobPosting));
    assert!(
        errors(&ps).is_empty() && recommended(&ps).is_empty(),
        "{:?}",
        ps.items
    );
}

#[test]
fn job_posting_location_unless_remote() {
    let ps = check(
        r#"{"@context":"https://schema.org/","@type":"JobPosting","title":"T","description":"D",
            "datePosted":"2024-01-01","hiringOrganization":{"@type":"Organization","name":"G"}}"#,
    );
    assert_eq!(required(&ps), ["job_posting:jobLocation"]);
    let ps = check(
        r#"{"@context":"https://schema.org/","@type":"JobPosting","title":"T","description":"D",
            "datePosted":"2024-01-01","hiringOrganization":{"@type":"Organization","name":"G"},
            "jobLocationType":"TELECOMMUTE","applicantLocationRequirements":{"@type":"Country","name":"USA"}}"#,
    );
    assert!(required(&ps).is_empty());
}

// ---- Software app ----

#[test]
fn software_app_needs_a_price_and_a_rating() {
    let ps = check(
        r#"{"@context":"https://schema.org","@type":"SoftwareApplication","name":"Angry Birds",
            "operatingSystem":"ANDROID","applicationCategory":"GameApplication",
            "aggregateRating":{"@type":"AggregateRating","ratingValue":"4.6","ratingCount":"8864"},
            "offers":{"@type":"Offer","price":"1.00","priceCurrency":"USD"}}"#,
    );
    assert!(eligible(&ps, Feature::SoftwareApp));
    assert!(errors(&ps).is_empty() && recommended(&ps).is_empty());
    let ps = check(
        r#"{"@context":"https://schema.org","@type":"WebApplication","name":"CodoSEO",
            "applicationCategory":"BusinessApplication","operatingSystem":"Any"}"#,
    );
    assert_eq!(
        required(&ps),
        ["software_app:offers", "software_app:aggregateRating|review"]
    );
}

#[test]
fn a_video_game_alone_gets_no_app_result() {
    let ps = check(r#"{"@context":"https://schema.org","@type":"VideoGame","name":"G"}"#);
    assert!(!ps.summary.has_feature(Feature::SoftwareApp));
    let ps = check(
        r#"{"@context":"https://schema.org","@type":["VideoGame","MobileApplication"],"name":"G"}"#,
    );
    assert!(ps.summary.has_feature(Feature::SoftwareApp));
}

// ---- Course, forum, Q&A, profile, employer rating ----

#[test]
fn course_needs_a_description() {
    let ps = check(
        r#"{"@context":"https://schema.org","@type":"Course","name":"Introduction to Computer Science and Programming",
            "description":"Introductory CS course laying out the basics.",
            "provider":{"@type":"Organization","name":"University of Technology - Eureka","sameAs":"https://www.example.com"}}"#,
    );
    assert!(eligible(&ps, Feature::Course) && errors(&ps).is_empty());
    let ps = check(r#"{"@context":"https://schema.org","@type":"Course","name":"CS"}"#);
    assert_eq!(required(&ps), ["course:description"]);
}

#[test]
fn forum_post_needs_content_unless_it_points_elsewhere() {
    let ps = check(
        r#"{"@context":"https://schema.org","@type":"DiscussionForumPosting","headline":"I went to the concert!",
            "text":"Look at how cool this concert was!","author":{"@type":"Person","name":"Katie Pope","url":"https://example.com/user/katie-pope"},
            "datePublished":"2024-03-01T08:34:34+02:00"}"#,
    );
    assert!(eligible(&ps, Feature::DiscussionForum) && errors(&ps).is_empty());
    let ps = check(
        r#"{"@context":"https://schema.org","@type":"DiscussionForumPosting","headline":"H",
            "author":{"@type":"Person"},"datePublished":"2024-03-01"}"#,
    );
    assert_eq!(
        required(&ps),
        [
            "discussion_forum:author.name",
            "discussion_forum:text|image|video"
        ]
    );
    let ps = check(
        r#"{"@context":"https://schema.org","@type":"DiscussionForumPosting","headline":"H","url":"https://e.com/t/1",
            "author":{"@type":"Person","name":"K"},"datePublished":"2024-03-01"}"#,
    );
    assert!(required(&ps).is_empty());
}

#[test]
fn qa_page_needs_an_answered_question() {
    let ps = check(
        r#"{"@context":"https://schema.org","@type":"QAPage","mainEntity":{"@type":"Question",
            "name":"How many ounces are there in a pound?","text":"I have taken up a new interest in baking.",
            "answerCount":1,"upvoteCount":26,"datePublished":"2024-02-14T15:34-05:00",
            "author":{"@type":"Person","name":"Mary Stone","url":"https://example.com/profiles/mary-stone"},
            "acceptedAnswer":{"@type":"Answer","text":"1 pound (lb) is equal to 16 ounces (oz).","upvoteCount":1337}}}"#,
    );
    assert!(eligible(&ps, Feature::QaPage));
    assert!(
        errors(&ps).is_empty() && recommended(&ps).is_empty(),
        "{:?}",
        ps.items
    );
    let ps = check(
        r#"{"@context":"https://schema.org","@type":"QAPage","mainEntity":{"@type":"Question","name":"Q",
            "author":{"@type":"Person","name":"M"},"datePublished":"2024-01-01",
            "suggestedAnswer":{"@type":"Answer","upvoteCount":1}}}"#,
    );
    assert_eq!(
        required(&ps),
        [
            "qa_page:mainEntity.answerCount",
            "qa_page:mainEntity.suggestedAnswer.text"
        ]
    );
}

#[test]
fn profile_page_needs_a_named_main_entity() {
    let ps = check(
        r#"{"@context":"https://schema.org","@type":"ProfilePage","dateCreated":"2024-12-23T12:34:00-05:00",
            "mainEntity":{"@type":"Person","name":"Angelo Huff","alternateName":"ahuff23","identifier":"123475623"}}"#,
    );
    assert!(eligible(&ps, Feature::ProfilePage) && errors(&ps).is_empty());
    let ps = check(
        r#"{"@context":"https://schema.org","@type":"ProfilePage","mainEntity":{"@type":"Person","identifier":"1"}}"#,
    );
    assert_eq!(required(&ps), ["profile_page:mainEntity.name"]);
}

#[test]
fn a_profile_page_named_by_its_person_counts() {
    // Yoast's author archive: the Person names the page as its mainEntityOfPage.
    let ps = check(
        r#"{"@context":"https://schema.org","@graph":[
            {"@type":"ProfilePage","@id":"https://e.com/author/jess/","url":"https://e.com/author/jess/","name":"Jess"},
            {"@type":"Person","@id":"https://e.com/#/schema/person/1","name":"Jess",
             "mainEntityOfPage":{"@id":"https://e.com/author/jess/"}}]}"#,
    );
    assert!(eligible(&ps, Feature::ProfilePage), "{:?}", required(&ps));
    // Without that link, the page names no one.
    let ps = check(
        r#"{"@context":"https://schema.org","@graph":[
            {"@type":"ProfilePage","@id":"https://e.com/author/jess/","name":"Jess"},
            {"@type":"Person","name":"Jess"}]}"#,
    );
    assert_eq!(required(&ps), ["profile_page:mainEntity"]);
}

#[test]
fn employer_rating_needs_a_count() {
    let ps = check(
        r#"{"@context":"https://schema.org/","@type":"EmployerAggregateRating",
            "itemReviewed":{"@type":"Organization","name":"World's Best Coffee Shop","sameAs":"https://www.worlds-best-coffee-shop.example.com"},
            "ratingValue":"91","bestRating":"100","worstRating":"1","ratingCount":"10561"}"#,
    );
    assert!(eligible(&ps, Feature::EmployerRating));
    assert!(!ps.summary.has_feature(Feature::ReviewSnippet));
    let ps = check(
        r#"{"@context":"https://schema.org/","@type":"EmployerAggregateRating","itemReviewed":{"@type":"Organization","name":"W"},"ratingValue":"91"}"#,
    );
    assert_eq!(required(&ps), ["employer_rating:ratingCount|reviewCount"]);
}

// ---- Retired features ----

#[test]
fn retired_features_are_not_checked() {
    for t in [
        "FAQPage",
        "HowTo",
        "SpecialAnnouncement",
        "Dataset",
        "Movie",
        "Book",
    ] {
        let ps = check(&format!(
            r#"{{"@context":"https://schema.org","@type":"{t}","name":"x"}}"#
        ));
        assert_eq!(ps.summary.features, 0, "{t}");
        assert!(errors(&ps).is_empty(), "{t}: {:?}", errors(&ps));
    }
}

// ---- The page's main entity ----

#[test]
fn the_main_entity_of_a_web_page_is_judged_on_its_own() {
    let ps = check(
        r#"{"@context":"https://schema.org","@type":"WebPage","name":"Soup",
            "mainEntity":{"@type":"Recipe","name":"Soup"}}"#,
    );
    assert_eq!(ps.items.len(), 2);
    assert_eq!(ps.items[1].types, "Recipe");
    assert_eq!(required(&ps), ["recipe:image"]);
    // The questions of an FAQ page stay inside it.
    let ps = check(
        r#"{"@context":"https://schema.org","@type":"FAQPage","mainEntity":[
            {"@type":"Question","name":"Q?","acceptedAnswer":{"@type":"Answer","text":"A."}}]}"#,
    );
    assert_eq!(ps.items.len(), 1);
    assert!(errors(&ps).is_empty());
}

// ---- Vocabulary ----

#[test]
fn a_type_schema_org_does_not_have() {
    let ps = check(r#"{"@context":"https://schema.org","@type":"Prodcut","name":"Anvil"}"#);
    assert_eq!(of(&ps, ProblemKind::UnknownType), ["Prodcut"]);
    assert_eq!(
        ps.items[0].problems[0].message("Prodcut"),
        "'Prodcut' is not a Schema.org type, so search engines don't know what this item is. Did you mean 'Product'?"
    );
    assert!(ps.summary.flags.contains(StructuredFlags::UNKNOWN_TYPE));
    // An unknown type's properties aren't judged, and it is for no rich result.
    assert!(of(&ps, ProblemKind::PropertyNotForType).is_empty());
    assert_eq!(ps.summary.features, 0);
    let ps = check(
        r#"{"@context":"https://schema.org","@type":"Product","name":"Anvil","offers":{"@type":"Offer","price":1}}"#,
    );
    assert!(of(&ps, ProblemKind::UnknownType).is_empty());
}

#[test]
fn letter_case_is_read_as_google_reads_it() {
    // Google's parser (the Schema.org validator shows it) reads `product` as Product and
    // `URL` as url, so they are neither unknown nor missing.
    let ps = check(
        r#"{"@context":"https://schema.org","@type":"product","Name":"Anvil","URL":"https://e.com/a",
            "offers":{"@type":"offer","Price":"1","priceCurrency":"USD"},"image":"a.jpg"}"#,
    );
    assert!(errors(&ps).is_empty(), "{:?}", errors(&ps));
    assert!(eligible(&ps, Feature::ProductSnippet));
    assert_eq!(ps.items[0].types, "Product");
}

#[test]
fn properties_not_defined_for_the_type() {
    let ps = check(
        r#"{"@context":"https://schema.org","@type":"Organization","name":"Acme","url":"https://a.com","logo":"l.png",
            "author":"Bob","openingHours":"Mo-Fr","colour":"red",
            "address":{"@type":"PostalAddress","streetAddress":"1 Main","headline":"x"}}"#,
    );
    assert_eq!(
        of(&ps, ProblemKind::PropertyNotForType),
        ["author", "openingHours", "headline"]
    );
    assert_eq!(of(&ps, ProblemKind::UnknownProperty), ["colour"]);
    let p = ps.items[0]
        .problems
        .iter()
        .find(|p| p.subject == "headline")
        .unwrap();
    assert_eq!(p.on.as_deref(), Some("PostalAddress"));
    assert!(ps.summary.flags.contains(StructuredFlags::UNKNOWN_PROPERTY));
}

#[test]
fn properties_inherited_from_parent_types_are_fine() {
    let ps = check(
        r#"{"@context":"https://schema.org","@type":"Dentist","name":"Smile","address":"1 Main St",
            "image":"a.jpg","sameAs":["https://x.com/s"],"priceRange":"$$","founder":{"@type":"Person","name":"S"},
            "potentialAction":{"@type":"ReserveAction","target":"https://e.com/book"},"mainEntityOfPage":"https://e.com/"}"#,
    );
    assert!(of(&ps, ProblemKind::PropertyNotForType).is_empty());
    assert!(of(&ps, ProblemKind::UnknownProperty).is_empty());
}

#[test]
fn markup_conventions_that_are_not_mistakes() {
    // Action annotations, a Role carrying its property, additionalType and multiple types.
    let ps = check(
        r#"{"@context":"https://schema.org","@graph":[
            {"@type":"WebSite","url":"https://e.com/","potentialAction":{"@type":"SearchAction",
                "target":{"@type":"EntryPoint","urlTemplate":"https://e.com/?s={search_term_string}"},
                "query-input":"required name=search_term_string"}},
            {"@type":"SportsTeam","name":"T","member":{"@type":"OrganizationRole","member":{"@type":"Person","name":"P"},"startDate":"2020"}},
            {"@type":"Product","additionalType":"http://www.productontology.org/id/Hammer","name":"H","color":"red","hammerWeight":"2kg"},
            {"@type":["Book","Product"],"name":"B","isbn":"1","offers":{"@type":"Offer","price":1}}]}"#,
    );
    assert!(
        of(&ps, ProblemKind::PropertyNotForType).is_empty(),
        "{:?}",
        ps.items
    );
    assert!(
        of(&ps, ProblemKind::UnknownProperty).is_empty(),
        "{:?}",
        ps.items
    );
}

#[test]
fn other_vocabularies_are_not_judged() {
    let ps = check(
        r#"{"@context":{"@vocab":"http://schema.org/","dc":"http://purl.org/dc/terms/","custom":"https://e.com/ns#"},
            "@type":"Article","headline":"H","dc:creator":"X","custom":"y"}"#,
    );
    assert!(errors(&ps).is_empty(), "{:?}", errors(&ps));
    let ps = check(
        r#"{"@context":"https://w3id.org/openbadges/v2","@type":"Assertion","recipient":"x"}"#,
    );
    assert!(errors(&ps).is_empty());
    assert_eq!(ps.summary.items, 0);
}

#[test]
fn json_ld_without_context_cant_be_read() {
    let ps = check(r#"{"@type":"Product","name":"Anvil"}"#);
    assert_eq!(of(&ps, ProblemKind::Unreadable), ["jsonld_no_context"]);
    assert!(ps.summary.flags.contains(StructuredFlags::UNREADABLE));
    // Nothing else is said about it: its terms mean nothing without a context.
    assert_eq!(ps.summary.features, 0);
    assert!(required(&ps).is_empty());
    // A context on the enclosing graph covers its items.
    let ps = check(r#"{"@context":"http://schema.org/","@graph":[{"@type":"Thing","name":"x"}]}"#);
    assert!(of(&ps, ProblemKind::Unreadable).is_empty());
}

// ---- Limits ----

#[test]
fn an_item_cut_short_is_never_said_to_miss_anything() {
    let limits = Limits {
        props: 1,
        ..Limits::DEFAULT
    };
    let mut g = Graph::default();
    let value: serde_json::Value = serde_json::from_str(
        r#"{"@context":"https://schema.org","@type":"Recipe","description":"d","name":"Soup","image":"i.jpg"}"#,
    )
    .unwrap();
    read_block(&mut g, &value, &limits);
    let ps = validate(&g);
    assert!(
        required(&ps).is_empty() && recommended(&ps).is_empty(),
        "{:?}",
        ps.items
    );
}

#[test]
fn every_message_is_plain_text() {
    let ps = check(PRODUCT);
    for i in &ps.items {
        for p in &i.problems {
            assert!(!p.message(&i.types).contains('\u{2014}'));
        }
    }
}
