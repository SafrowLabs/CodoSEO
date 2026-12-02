//! Google rich result features: which items they apply to, the properties Google requires
//! (without them the page is not eligible) and the ones it recommends.
//!
//! Every table below was written from Google Search Central's structured data documentation,
//! read on 2026-12-02; the page and its "last updated" date are next to each feature. Rules
//! Google states as "one of A or B" are modelled as such; conditional rules are modelled where
//! the condition can be read from the markup, and left out where it can't. A property counts as
//! present when it has any value (an empty array has none). Items cut short by a reading limit
//! or able to take properties from elsewhere (Microdata `itemref`) are never reported as
//! missing anything.
//!
//! Features Google has retired are not checked: FAQ (FAQPage, no longer shown since May 2026,
//! documentation removed June 2026), How-to (HowTo, documentation removed), sitelinks search box
//! (removed November 2024), practice problems (removed January 2026), and course info,
//! estimated salary, learning video, special announcement and vehicle listing (removed
//! 2025). Also left out: fact check (ClaimReview, being phased out of Search), Dataset (used by
//! Dataset Search only), book actions, vacation rentals and the restaurant carousel (partner
//! programs fed through Google, not page markup alone), speakable (beta), paywalled content
//! (not a rich result), image metadata (any ImageObject would be judged, which would flag the
//! logos and thumbnails other markup nests), and the carousel and movie features (they need a
//! list page paired with detail pages, which one page can't show). Product variants
//! (ProductGroup) are not judged as products.

use super::model::{Graph, Node, Value};
use super::vocab::TypeId;
use super::{Problem, ProblemKind};

macro_rules! features {
    ($($variant:ident = $bit:literal => $slug:literal, $label:literal, $shows:literal;)+) => {
        /// A Google rich result feature. The bit is stored per page and never reused.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub enum Feature {
            $($variant = $bit,)+
        }

        impl Feature {
            pub const ALL: [Feature; { [$($bit),+].len() }] = [$(Feature::$variant),+];

            pub fn slug(self) -> &'static str {
                match self { $(Feature::$variant => $slug,)+ }
            }

            /// The feature's name, as Google's documentation calls it.
            pub fn label(self) -> &'static str {
                match self { $(Feature::$variant => $label,)+ }
            }

            /// What the page can't show in results when a required property is missing.
            pub fn shows(self) -> &'static str {
                match self { $(Feature::$variant => $shows,)+ }
            }
        }
    };
}

features! {
    Article = 0 => "article", "Article", "the article's headline image and date";
    Breadcrumb = 1 => "breadcrumb", "Breadcrumb", "breadcrumbs";
    ProductSnippet = 2 => "product_snippet", "Product snippet", "the price, stock or star rating";
    MerchantListing = 3 => "merchant_listing", "Merchant listing", "the product in shopping results with its price";
    ReviewSnippet = 4 => "review_snippet", "Review snippet", "review stars";
    Organization = 5 => "organization", "Organization", "your organization's details";
    LocalBusiness = 6 => "local_business", "Local business", "the business details (address, hours)";
    Event = 7 => "event", "Event", "the event in event listings";
    Recipe = 8 => "recipe", "Recipe", "the recipe with its picture";
    Video = 9 => "video", "Video", "the video";
    JobPosting = 10 => "job_posting", "Job posting", "the job in job search";
    SoftwareApp = 11 => "software_app", "Software app", "the app's price and rating";
    Course = 12 => "course", "Course list", "the course in course lists";
    DiscussionForum = 13 => "discussion_forum", "Discussion forum", "the post in forum results";
    QaPage = 14 => "qa_page", "Q&A", "the question and its answers";
    ProfilePage = 15 => "profile_page", "Profile page", "the profile";
    EmployerRating = 16 => "employer_rating", "Employer aggregate rating", "the employer's rating in job search";
}

impl Feature {
    pub fn bit(self) -> u8 {
        self as u8
    }

    pub fn mask(self) -> u32 {
        1 << self.bit()
    }

    pub fn from_slug(s: &str) -> Option<Feature> {
        Feature::ALL.into_iter().find(|f| f.slug() == s)
    }

    /// The features in a mask, in order.
    pub fn in_mask(mask: u32) -> impl Iterator<Item = Feature> {
        Feature::ALL
            .into_iter()
            .filter(move |f| mask & f.mask() != 0)
    }

    /// Google's documentation for the feature.
    pub fn doc_url(self) -> &'static str {
        match self {
            Feature::Article => {
                "https://developers.google.com/search/docs/appearance/structured-data/article"
            }
            Feature::Breadcrumb => {
                "https://developers.google.com/search/docs/appearance/structured-data/breadcrumb"
            }
            Feature::ProductSnippet => {
                "https://developers.google.com/search/docs/appearance/structured-data/product-snippet"
            }
            Feature::MerchantListing => {
                "https://developers.google.com/search/docs/appearance/structured-data/merchant-listing"
            }
            Feature::ReviewSnippet => {
                "https://developers.google.com/search/docs/appearance/structured-data/review-snippet"
            }
            Feature::Organization => {
                "https://developers.google.com/search/docs/appearance/structured-data/organization"
            }
            Feature::LocalBusiness => {
                "https://developers.google.com/search/docs/appearance/structured-data/local-business"
            }
            Feature::Event => {
                "https://developers.google.com/search/docs/appearance/structured-data/event"
            }
            Feature::Recipe => {
                "https://developers.google.com/search/docs/appearance/structured-data/recipe"
            }
            Feature::Video => {
                "https://developers.google.com/search/docs/appearance/structured-data/video"
            }
            Feature::JobPosting => {
                "https://developers.google.com/search/docs/appearance/structured-data/job-posting"
            }
            Feature::SoftwareApp => {
                "https://developers.google.com/search/docs/appearance/structured-data/software-app"
            }
            Feature::Course => {
                "https://developers.google.com/search/docs/appearance/structured-data/course"
            }
            Feature::DiscussionForum => {
                "https://developers.google.com/search/docs/appearance/structured-data/discussion-forum"
            }
            Feature::QaPage => {
                "https://developers.google.com/search/docs/appearance/structured-data/qapage"
            }
            Feature::ProfilePage => {
                "https://developers.google.com/search/docs/appearance/structured-data/profile-page"
            }
            Feature::EmployerRating => {
                "https://developers.google.com/search/docs/appearance/structured-data/employer-rating"
            }
        }
    }
}

/// Whether any of the item's Schema.org types is `ancestor` or one of its subtypes.
fn is(n: &Node, ancestor: &str) -> bool {
    let Some(a) = TypeId::named(ancestor) else {
        return false;
    };
    n.schema_types()
        .filter_map(TypeId::named)
        .any(|t| t.is_a(a))
}

/// Whether one of the item's types is exactly `name`.
fn is_exactly(n: &Node, name: &str) -> bool {
    n.schema_types().any(|t| t == name)
}

/// The features a top-level item (or a page's main entity) is for, as a mask.
pub(super) fn features_of(g: &Graph, n: &Node) -> u32 {
    let mut m = 0;
    let mut add = |f: Feature| m |= f.mask();
    if is(n, "EmployerAggregateRating") {
        add(Feature::EmployerRating);
    } else if is(n, "AggregateRating") {
        add(Feature::ReviewSnippet);
    }
    // Fact checks (ClaimReview) and media reviews are not review snippets.
    if is(n, "Review") && !is(n, "ClaimReview") && !is(n, "MediaReview") {
        add(Feature::ReviewSnippet);
    }
    if is(n, "BreadcrumbList") {
        add(Feature::Breadcrumb);
    }
    // ProductGroup (variants) is a Product subtype in Schema.org, but Google reads it as the
    // group of the variants it lists, not as a product with its own price.
    if is(n, "Product") && !is(n, "ProductGroup") {
        add(Feature::ProductSnippet);
        let sells = n.values("offers").any(|v| match v {
            Value::Node(i) => !is(g.node(*i), "AggregateOffer"),
            _ => false,
        });
        if sells {
            add(Feature::MerchantListing);
        }
    }
    if is(n, "LocalBusiness") {
        add(Feature::LocalBusiness);
    } else if is(n, "Organization") {
        add(Feature::Organization);
    }
    if is(n, "Event") {
        add(Feature::Event);
    }
    if is(n, "Recipe") {
        add(Feature::Recipe);
    }
    if is(n, "VideoObject") {
        add(Feature::Video);
    }
    if is(n, "JobPosting") {
        add(Feature::JobPosting);
    }
    // A VideoGame alone gets no app result; co-typed with another app type it does.
    let (sa, vg) = (
        TypeId::named("SoftwareApplication"),
        TypeId::named("VideoGame"),
    );
    let app = n
        .schema_types()
        .filter_map(TypeId::named)
        .any(|t| sa.is_some_and(|s| t.is_a(s)) && vg.is_none_or(|v| !t.is_a(v)));
    if app {
        add(Feature::SoftwareApp);
    }
    if is(n, "Course") {
        add(Feature::Course);
    }
    // BlogPosting is a SocialMediaPosting in Schema.org; Google reads it as an article.
    let forum = is(n, "DiscussionForumPosting") || is_exactly(n, "SocialMediaPosting");
    if forum {
        add(Feature::DiscussionForum);
    } else if is(n, "Article") {
        add(Feature::Article);
    }
    if is(n, "QAPage") {
        add(Feature::QaPage);
    }
    if is(n, "ProfilePage") {
        add(Feature::ProfilePage);
    }
    m
}

/// Where the problems of one feature's rules go.
struct Out<'a> {
    feature: Feature,
    problems: &'a mut Vec<Problem>,
}

impl Out<'_> {
    fn push(&mut self, kind: ProblemKind, n: &Node, path: String) {
        // An item that may have properties we didn't read is never said to miss one.
        if n.partial {
            return;
        }
        let p = Problem {
            kind,
            feature: Some(self.feature),
            subject: path,
            extra: None,
            on: None,
        };
        if !self.problems.contains(&p) {
            self.problems.push(p);
        }
    }

    /// `n` must have `name` (any of the `|`-separated names).
    fn required(&mut self, n: &Node, prefix: &str, name: &str) -> bool {
        let ok = name.split('|').any(|p| n.has(p));
        if !ok {
            self.push(ProblemKind::RequiredMissing, n, format!("{prefix}{name}"));
        }
        ok
    }

    fn recommended(&mut self, n: &Node, prefix: &str, name: &str) {
        if !name.split('|').any(|p| n.has(p)) {
            self.push(
                ProblemKind::RecommendedMissing,
                n,
                format!("{prefix}{name}"),
            );
        }
    }
}

/// The nested items of `n`'s property `name` (references and text values left out).
fn inline<'a>(g: &'a Graph, n: &'a Node, name: &'a str) -> impl Iterator<Item = &'a Node> + 'a {
    n.values(name).filter_map(move |v| match v {
        Value::Node(i) => Some(g.node(*i)),
        _ => None,
    })
}

/// Runs `feature`'s rules on `n`, adding what is missing to `problems`. True when nothing
/// required is missing: the item is eligible.
pub(super) fn check(feature: Feature, g: &Graph, n: &Node, problems: &mut Vec<Problem>) -> bool {
    let before = problems.len();
    let mut out = Out { feature, problems };
    match feature {
        Feature::Article => article(n, &mut out),
        Feature::Breadcrumb => breadcrumb(g, n, &mut out),
        Feature::ProductSnippet => product_snippet(g, n, &mut out),
        Feature::MerchantListing => merchant_listing(g, n, &mut out),
        Feature::ReviewSnippet => review_snippet(g, n, &mut out),
        Feature::Organization => organization(n, &mut out),
        Feature::LocalBusiness => local_business(g, n, &mut out),
        Feature::Event => event(g, n, &mut out),
        Feature::Recipe => recipe(g, n, &mut out),
        Feature::Video => video(n, &mut out),
        Feature::JobPosting => job_posting(n, &mut out),
        Feature::SoftwareApp => software_app(g, n, &mut out),
        Feature::Course => course(n, &mut out),
        Feature::DiscussionForum => discussion_forum(g, n, &mut out),
        Feature::QaPage => qa_page(g, n, &mut out),
        Feature::ProfilePage => profile_page(g, n, &mut out),
        Feature::EmployerRating => employer_rating(n, &mut out),
    }
    !problems[before..]
        .iter()
        .any(|p| p.kind == ProblemKind::RequiredMissing)
}

// Article: https://developers.google.com/search/docs/appearance/structured-data/article
// (last updated 2026-09-08, read 2026-12-02). Article, NewsArticle, BlogPosting (and the other
// Article subtypes). No required properties. Recommended: author, dateModified, datePublished,
// headline, image; the Rich Results Test doesn't warn about the two dates ("only recommended if
// you decide that it's applicable"), so neither do we.
fn article(n: &Node, out: &mut Out) {
    for p in ["headline", "image", "author"] {
        out.recommended(n, "", p);
    }
}

// Breadcrumb: https://developers.google.com/search/docs/appearance/structured-data/breadcrumb
// (last updated 2026-09-08, read 2026-12-02). BreadcrumbList requires itemListElement. Each
// ListItem requires position; item, except on the last breadcrumb (Google then uses the page's
// own URL); name, unless item is a Thing with a name. Google also says "at least two
// ListItems", which is not modelled: a one-crumb list is not reported.
fn breadcrumb(g: &Graph, n: &Node, out: &mut Out) {
    if !out.required(n, "", "itemListElement") {
        return;
    }
    let crumbs: Vec<&Node> = inline(g, n, "itemListElement").collect();
    let position = |c: &Node| {
        c.values("position").find_map(|v| match v {
            Value::Text(t) => t.trim().parse::<f64>().ok(),
            _ => None,
        })
    };
    let last_position = crumbs
        .iter()
        .filter_map(|c| position(c))
        .fold(None, |m: Option<f64>, p| Some(m.map_or(p, |m| m.max(p))));
    for (i, c) in crumbs.iter().enumerate() {
        out.required(c, "itemListElement.", "position");
        let is_last =
            i + 1 == crumbs.len() || (position(c).is_some() && position(c) == last_position);
        let item_named = c.values("item").any(|v| match v {
            Value::Node(j) => g.node(*j).has("name"),
            // A reference names its item elsewhere on the page.
            Value::Ref(_) | Value::Skipped => true,
            Value::Text(_) => false,
        });
        if !is_last {
            out.required(c, "itemListElement.", "item");
        }
        if !item_named {
            out.required(c, "itemListElement.", "name");
        }
    }
}

/// An Offer's active price: `price`, or one inside `priceSpecification`.
fn offer_price(g: &Graph, o: &Node, prefix: &str, out: &mut Out) {
    if o.has("price") {
        return;
    }
    let mut specs = inline(g, o, "priceSpecification").peekable();
    if specs.peek().is_none() {
        // A priceSpecification given as a reference may hold the price.
        if !o.has("priceSpecification") {
            out.required(o, prefix, "price");
        }
        return;
    }
    if !specs.any(|s| s.has("price")) {
        out.required(o, prefix, "price");
    }
}

/// A nested AggregateRating, as the review snippet documentation requires it (the parent item
/// is the item reviewed, so `itemReviewed` is not needed).
fn nested_rating(g: &Graph, n: &Node, out: &mut Out) {
    for r in inline(g, n, "aggregateRating") {
        out.required(r, "aggregateRating.", "ratingValue");
        out.required(r, "aggregateRating.", "ratingCount|reviewCount");
    }
    for r in inline(g, n, "review") {
        out.required(r, "review.", "author");
        if out.required(r, "review.", "reviewRating") {
            for rating in inline(g, r, "reviewRating") {
                out.required(rating, "review.reviewRating.", "ratingValue");
            }
        }
    }
}

// Product snippet: https://developers.google.com/search/docs/appearance/structured-data/product-snippet
// (last updated 2026-09-08, read 2026-12-02). Product requires name and one of review,
// aggregateRating or offers. Offer requires price (or priceSpecification.price); availability
// and priceCurrency are recommended. AggregateOffer requires lowPrice and priceCurrency.
// Nested ratings and reviews follow the review snippet rules.
fn product_snippet(g: &Graph, n: &Node, out: &mut Out) {
    out.required(n, "", "name");
    out.required(n, "", "offers|review|aggregateRating");
    for o in inline(g, n, "offers") {
        if is(o, "AggregateOffer") {
            out.required(o, "offers.", "lowPrice");
            out.required(o, "offers.", "priceCurrency");
        } else {
            offer_price(g, o, "offers.", out);
            out.recommended(o, "offers.", "availability");
            if !o.has("priceSpecification") {
                out.recommended(o, "offers.", "priceCurrency");
            }
        }
    }
    nested_rating(g, n, out);
}

// Merchant listing: https://developers.google.com/search/docs/appearance/structured-data/merchant-listing
// (last updated 2026-09-08, read 2026-12-02). Checked when the Product has an Offer (merchant
// listings need the merchant to sell it; an AggregateOffer is product snippet only). Product
// requires name, image and offers; Offer requires price (or priceSpecification.price) and
// priceCurrency (or priceSpecification.priceCurrency). Recommended here: description and
// brand; the shipping and return policies are left out because Google recommends giving them
// once for the whole organization instead.
fn merchant_listing(g: &Graph, n: &Node, out: &mut Out) {
    out.required(n, "", "name");
    out.required(n, "", "image");
    for o in inline(g, n, "offers").filter(|o| !is(o, "AggregateOffer")) {
        offer_price(g, o, "offers.", out);
        // A currency in the priceSpecification (or one given by reference) counts.
        let spec_currency = o.values("priceSpecification").any(|v| match v {
            Value::Node(i) => g.node(*i).has("priceCurrency"),
            _ => true,
        });
        if !spec_currency {
            out.required(o, "offers.", "priceCurrency");
        }
    }
    out.recommended(n, "", "description");
    out.recommended(n, "", "brand");
}

// Review snippet: https://developers.google.com/search/docs/appearance/structured-data/review-snippet
// (last updated 2026-09-08, read 2026-12-02). A Review on its own requires author, itemReviewed
// (with a name), reviewRating and reviewRating.ratingValue; datePublished is recommended. An
// AggregateRating on its own requires itemReviewed (with a name), ratingValue and one of
// ratingCount or reviewCount. bestRating and worstRating default to 5 and 1, so they are not
// asked for.
fn review_snippet(g: &Graph, n: &Node, out: &mut Out) {
    let reviewed_named = |out: &mut Out| {
        if out.required(n, "", "itemReviewed") {
            for item in inline(g, n, "itemReviewed") {
                out.required(item, "itemReviewed.", "name");
            }
        }
    };
    if is(n, "AggregateRating") {
        reviewed_named(out);
        out.required(n, "", "ratingValue");
        out.required(n, "", "ratingCount|reviewCount");
    } else {
        out.required(n, "", "author");
        reviewed_named(out);
        if out.required(n, "", "reviewRating") {
            for r in inline(g, n, "reviewRating") {
                out.required(r, "reviewRating.", "ratingValue");
            }
        }
        out.recommended(n, "", "datePublished");
    }
}

// Organization: https://developers.google.com/search/docs/appearance/structured-data/organization
// (last updated 2026-09-08, read 2026-12-02). No required properties. Of the recommended ones,
// most apply "if applicable"; name, url and logo apply to every organization.
fn organization(n: &Node, out: &mut Out) {
    for p in ["name", "url", "logo"] {
        out.recommended(n, "", p);
    }
}

// Local business: https://developers.google.com/search/docs/appearance/structured-data/local-business
// (last updated 2026-09-08, read 2026-12-02). LocalBusiness (and its subtypes) requires name and
// address. Recommended here: telephone, url, geo and openingHoursSpecification (openingHours
// counts too). aggregateRating and review are recommended only for sites that review other
// businesses, so they are not asked for, but when present they must follow the review snippet
// rules.
fn local_business(g: &Graph, n: &Node, out: &mut Out) {
    out.required(n, "", "name");
    out.required(n, "", "address");
    for p in [
        "telephone",
        "url",
        "geo",
        "openingHoursSpecification|openingHours",
    ] {
        out.recommended(n, "", p);
    }
    nested_rating(g, n, out);
}

// Event: https://developers.google.com/search/docs/appearance/structured-data/event
// (last updated 2026-09-08, read 2026-12-02). Required: name, startDate, location and
// location.address. location.address is only asked of a location written out as an item that
// is not a VirtualLocation; a text location or a reference is not judged. Recommended:
// description, endDate, image, offers, organizer, performer. eventStatus defaults to
// scheduled, so it is not asked for.
fn event(g: &Graph, n: &Node, out: &mut Out) {
    out.required(n, "", "name");
    out.required(n, "", "startDate");
    if out.required(n, "", "location") {
        for l in inline(g, n, "location").filter(|l| !is(l, "VirtualLocation")) {
            out.required(l, "location.", "address");
        }
    }
    for p in [
        "description",
        "endDate",
        "image",
        "offers",
        "organizer",
        "performer",
    ] {
        out.recommended(n, "", p);
    }
}

// Recipe: https://developers.google.com/search/docs/appearance/structured-data/recipe
// (last updated 2026-09-08, read 2026-12-02). Required: name and image. Recommended (those that
// are not "if applicable"): aggregateRating, author, description, keywords, recipeCategory,
// recipeCuisine, recipeIngredient, recipeInstructions. Nested ratings follow the review snippet
// rules.
fn recipe(g: &Graph, n: &Node, out: &mut Out) {
    out.required(n, "", "name");
    out.required(n, "", "image");
    for p in [
        "description",
        "recipeIngredient",
        "recipeInstructions",
        "author",
        "aggregateRating",
        "recipeCategory",
        "recipeCuisine",
        "keywords",
    ] {
        out.recommended(n, "", p);
    }
    nested_rating(g, n, out);
}

// Video: https://developers.google.com/search/docs/appearance/structured-data/video
// (last updated 2026-09-24, read 2026-12-02). VideoObject requires name, thumbnailUrl and
// uploadDate. Recommended here: description, duration, and contentUrl or embedUrl.
fn video(n: &Node, out: &mut Out) {
    for p in ["name", "thumbnailUrl", "uploadDate"] {
        out.required(n, "", p);
    }
    for p in ["description", "duration", "contentUrl|embedUrl"] {
        out.recommended(n, "", p);
    }
}

// Job posting: https://developers.google.com/search/docs/appearance/structured-data/job-posting
// (last updated 2026-09-08, read 2026-12-02). Required: datePosted, description,
// hiringOrganization, title and jobLocation; jobLocation isn't required when
// applicantLocationRequirements is present (a fully remote job, which also sets jobLocationType,
// so either one excuses it here). Recommended: baseSalary, employmentType, validThrough.
fn job_posting(n: &Node, out: &mut Out) {
    for p in ["title", "description", "datePosted", "hiringOrganization"] {
        out.required(n, "", p);
    }
    if !n.has("applicantLocationRequirements") && !n.has("jobLocationType") {
        out.required(n, "", "jobLocation");
    }
    for p in ["baseSalary", "employmentType", "validThrough"] {
        out.recommended(n, "", p);
    }
}

// Software app: https://developers.google.com/search/docs/appearance/structured-data/software-app
// (last updated 2026-09-08, read 2026-12-02). Required: name, offers.price (0 for a free app)
// and one of aggregateRating or review. Recommended: applicationCategory, operatingSystem.
// Nested ratings follow the review snippet rules.
fn software_app(g: &Graph, n: &Node, out: &mut Out) {
    out.required(n, "", "name");
    if out.required(n, "", "offers") {
        for o in inline(g, n, "offers") {
            if is(o, "AggregateOffer") {
                out.required(o, "offers.", "lowPrice|price");
            } else {
                offer_price(g, o, "offers.", out);
            }
        }
    }
    out.required(n, "", "aggregateRating|review");
    out.recommended(n, "", "applicationCategory");
    out.recommended(n, "", "operatingSystem");
    nested_rating(g, n, out);
}

// Course list: https://developers.google.com/search/docs/appearance/structured-data/course
// (last updated 2026-09-08, read 2026-12-02). Course requires name and description; provider is
// recommended. The feature also needs a list page (ItemList) naming the course pages, which one
// page can't confirm, so only the course's own properties are checked.
fn course(n: &Node, out: &mut Out) {
    out.required(n, "", "name");
    out.required(n, "", "description");
    out.recommended(n, "", "provider");
}

// Discussion forum: https://developers.google.com/search/docs/appearance/structured-data/discussion-forum
// (last updated 2026-09-08, read 2026-12-02). DiscussionForumPosting or SocialMediaPosting
// requires author (with author.name), datePublished, and one of text, image or video; the
// content is not required for a post that lives on another page (given by url), so a post with
// a url is not asked for it. The recommended properties all apply "if applicable".
fn discussion_forum(g: &Graph, n: &Node, out: &mut Out) {
    if out.required(n, "", "author") {
        for a in inline(g, n, "author") {
            out.required(a, "author.", "name");
        }
    }
    out.required(n, "", "datePublished");
    if !n.has("url") {
        out.required(n, "", "text|image|video");
    }
}

// Q&A: https://developers.google.com/search/docs/appearance/structured-data/qapage
// (last updated 2026-09-08, read 2026-12-02). QAPage requires mainEntity, a Question. The
// Question requires name, answerCount and one of acceptedAnswer or suggestedAnswer; each Answer
// requires text. Recommended here: the question's author and datePublished.
fn qa_page(g: &Graph, n: &Node, out: &mut Out) {
    if !out.required(n, "", "mainEntity") {
        return;
    }
    for q in inline(g, n, "mainEntity") {
        out.required(q, "mainEntity.", "name");
        out.required(q, "mainEntity.", "answerCount");
        out.required(q, "mainEntity.", "acceptedAnswer|suggestedAnswer");
        for kind in ["acceptedAnswer", "suggestedAnswer"] {
            for a in inline(g, q, kind) {
                out.required(a, &format!("mainEntity.{kind}."), "text");
            }
        }
        out.recommended(q, "mainEntity.", "author");
        out.recommended(q, "mainEntity.", "datePublished");
    }
}

// Profile page: https://developers.google.com/search/docs/appearance/structured-data/profile-page
// (last updated 2026-09-08, read 2026-12-02). ProfilePage requires mainEntity (a Person or
// Organization) with a name. The recommended properties all apply "if applicable".
//
// Schema.org defines mainEntityOfPage as the inverse of mainEntity, and some plugins (Yoast)
// link the two that way: the Person names the profile page as its mainEntityOfPage. That
// counts as the page's main entity.
fn profile_page(g: &Graph, n: &Node, out: &mut Out) {
    if let Some(e) = inverse_main_entity(g, n) {
        out.required(e, "mainEntity.", "name");
        return;
    }
    if out.required(n, "", "mainEntity") {
        for e in inline(g, n, "mainEntity") {
            out.required(e, "mainEntity.", "name");
        }
    }
}

/// An item on the page that names `page` as its mainEntityOfPage (by reference to its id).
fn inverse_main_entity<'a>(g: &'a Graph, page: &Node) -> Option<&'a Node> {
    let id = page.id.as_deref().filter(|id| !id.is_empty())?;
    g.nodes.iter().find(|m| {
        m.values("mainEntityOfPage").any(|v| match v {
            Value::Ref(r) | Value::Text(r) => &**r == id,
            Value::Node(_) | Value::Skipped => false,
        })
    })
}

// Employer aggregate rating: https://developers.google.com/search/docs/appearance/structured-data/employer-rating
// (last updated 2026-09-08, read 2026-12-02). Required: itemReviewed, ratingValue and one of
// ratingCount or reviewCount. bestRating and worstRating have defaults.
fn employer_rating(n: &Node, out: &mut Out) {
    out.required(n, "", "itemReviewed");
    out.required(n, "", "ratingValue");
    out.required(n, "", "ratingCount|reviewCount");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn feature_bits_are_unique_and_fit() {
        let mut seen = 0u32;
        for f in Feature::ALL {
            assert!(f.bit() < 32);
            assert_eq!(seen & f.mask(), 0, "{f:?}");
            seen |= f.mask();
            assert_eq!(Feature::from_slug(f.slug()), Some(f));
            for text in [f.label(), f.shows(), f.slug()] {
                assert!(!text.contains('\u{2014}'));
            }
            assert!(
                f.doc_url()
                    .starts_with("https://developers.google.com/search/docs/")
            );
        }
    }
}
