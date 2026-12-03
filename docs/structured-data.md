# Structured data and rich results

CodoSEO reads the structured data on every HTML page it crawls, checks it against the Schema.org vocabulary, and checks the items that can earn a Google rich result (stars, prices, breadcrumbs, recipes, events, jobs) against what Google's documentation requires and recommends. It answers two questions: is my schema markup correct, and can it earn rich results?

## What is read

All three formats, from the HTML as served (before any JavaScript runs), in the same streaming pass that reads the rest of the page.

- **JSON-LD**: every `<script type="application/ld+json">` block that parses. `@context` counts as Schema.org when it is `https://schema.org` or `http://schema.org` (with or without a trailing slash or `www.`, or the `docs/jsonldcontext.json` address), in an array, or as an object's `@vocab`. `@type` can be a string or an array; `schema:Product` and `https://schema.org/Product` work too. `@graph`, arrays, nested objects, `@value`, `@list` and `@set` are followed, and `{"@id": ...}` references are recognised (a reference counts as a value; what it points to is not looked up, except that a Person naming a ProfilePage as its `mainEntityOfPage` counts as the page's main entity). Terms an object `@context` defines for itself, and other vocabularies, are not judged.
- **Microdata**: `itemscope`, `itemtype` and `itemprop`, nested by the element tree. Values come from where the Microdata spec says: `content` on `<meta>`, `href` on `<a>`, `<link>` and `<area>`, `src` on media elements, `data` on `<object>`, `value` on `<data>` and `<meter>`, `datetime` on `<time>`, and the text otherwise. Elements the HTML parser closes implicitly (an `<li>` closed by the next `<li>`, a `<p>` closed by a `<div>`) are closed as a browser would. `itemref` is not followed: an item using it is never said to miss a property, and a stray `itemprop` is not reported on a page that uses `itemref`.
- **RDFa Lite**: `vocab`, `typeof`, `property` and `resource` with the Schema.org vocabulary (or the `schema:` prefix). Values come from `content`, `resource`, `href`, `src` or `datetime`, else the text. Open Graph tags and other prefixed vocabularies are left alone. RDFa beyond Lite (`about`, `rel`, `rev`) marks the item as partly read, so nothing is said to be missing from it.

Letter case is read the way Google's parser reads it (the [Schema.org validator](https://validator.schema.org/) shows it): `product` is the type Product and `URL` is the property `url`, so neither is reported.

### Limits

A hostile page can't make a crawl slow or large. Per page: at most 400 items (nested ones included), 120 properties per item, 50 values per property and 24 levels of nesting; text values are kept to 80 bytes (only their presence matters); JSON-LD is read up to 256 KB per block and 1 MB per page (bigger blocks are still checked for valid JSON by `jsonld_invalid`). Microdata and RDFa are tracked through at most 512 open elements. A page that reaches a limit says so on its Structured data tab, and an item cut short is never said to miss anything.

## The checks

All five are Notices, so they never fail a CI gate set to `--fail-on warning`. Only HTML pages that answered 200 are judged, and the two rich result checks only indexable pages, the only ones that can show a rich result.

| Check | What it flags |
|---|---|
| `schema_type_unknown` | A type Schema.org doesn't have (with a "did you mean" for a near miss such as `Prodcut`). |
| `schema_property_unknown` | A property Schema.org doesn't have, or doesn't define for the item's type or any of its parent types (`author` on an Organization). Properties of items that also have a type from another vocabulary, an `additionalType`, or a Role are not judged; action annotations such as `query-input` are fine. |
| `rich_result_missing_required` | An item for a rich result misses a property Google requires, so the page can't get that rich result. |
| `rich_result_missing_recommended` | An item for a rich result misses a property Google recommends. The page can still get the result; it would show more. |
| `structured_data_unreadable` | Markup that can't be read as written: JSON-LD with a `@type` but no `@context`; Microdata with an `itemtype` that is empty or not a full address, an `itemtype` without `itemscope`, or an `itemprop` outside any `itemscope`; RDFa `typeof` with a bare term and no `vocab`. |

`jsonld_invalid` is unchanged: it still flags a JSON-LD block that doesn't parse as JSON, and it is still the structured data check the [GEO score](scores.md) reads.

## Rich result features

Each top-level item (and a page's main entity, such as a WebPage's `mainEntity` Recipe) is checked against the feature its type is for. The rules come from Google Search Central's documentation, read on 2026-12-02; the source of each is in `crates/core/src/structured/rich.rs` next to its rules. A rule Google states as "one of" is checked as such, and a conditional one only where the condition can be read from the markup; where it can't, the rule is left out rather than risk a wrong error.

| Feature | Types | Required | Recommended (asked for) |
|---|---|---|---|
| [Article](https://developers.google.com/search/docs/appearance/structured-data/article) | Article and subtypes (NewsArticle, BlogPosting...) | none | headline, image, author |
| [Breadcrumb](https://developers.google.com/search/docs/appearance/structured-data/breadcrumb) | BreadcrumbList | itemListElement; each ListItem: position, item (not on the last crumb), name (unless item is a named Thing) | |
| [Product snippet](https://developers.google.com/search/docs/appearance/structured-data/product-snippet) | Product (not ProductGroup) | name; one of offers, review or aggregateRating; Offer price (or priceSpecification.price); AggregateOffer lowPrice and priceCurrency; nested ratings and reviews as for review snippets | offers.availability, offers.priceCurrency |
| [Merchant listing](https://developers.google.com/search/docs/appearance/structured-data/merchant-listing) | Product with an Offer | name, image, offers.price, offers.priceCurrency | description, brand |
| [Review snippet](https://developers.google.com/search/docs/appearance/structured-data/review-snippet) | Review, AggregateRating on their own | Review: author, itemReviewed (with a name), reviewRating.ratingValue. AggregateRating: itemReviewed (with a name), ratingValue, ratingCount or reviewCount | Review: datePublished |
| [Organization](https://developers.google.com/search/docs/appearance/structured-data/organization) | Organization and subtypes (not local businesses) | none | name, url, logo |
| [Local business](https://developers.google.com/search/docs/appearance/structured-data/local-business) | LocalBusiness and subtypes | name, address | telephone, url, geo, openingHoursSpecification (or openingHours) |
| [Event](https://developers.google.com/search/docs/appearance/structured-data/event) | Event and subtypes | name, startDate, location, location.address (for a Place written out, not a VirtualLocation) | description, endDate, image, offers, organizer, performer |
| [Recipe](https://developers.google.com/search/docs/appearance/structured-data/recipe) | Recipe | name, image | description, recipeIngredient, recipeInstructions, author, aggregateRating, recipeCategory, recipeCuisine, keywords |
| [Video](https://developers.google.com/search/docs/appearance/structured-data/video) | VideoObject | name, thumbnailUrl, uploadDate | description, duration, contentUrl or embedUrl |
| [Job posting](https://developers.google.com/search/docs/appearance/structured-data/job-posting) | JobPosting | title, description, datePosted, hiringOrganization, jobLocation (unless the job is remote: applicantLocationRequirements or jobLocationType) | baseSalary, employmentType, validThrough |
| [Software app](https://developers.google.com/search/docs/appearance/structured-data/software-app) | SoftwareApplication and subtypes (a VideoGame only with another app type) | name, offers.price, aggregateRating or review | applicationCategory, operatingSystem |
| [Course list](https://developers.google.com/search/docs/appearance/structured-data/course) | Course | name, description | provider |
| [Discussion forum](https://developers.google.com/search/docs/appearance/structured-data/discussion-forum) | DiscussionForumPosting, SocialMediaPosting | author (with a name), datePublished, text or image or video (unless the post is on another page, given by url) | |
| [Q&A](https://developers.google.com/search/docs/appearance/structured-data/qapage) | QAPage | mainEntity; the Question's name, answerCount, acceptedAnswer or suggestedAnswer; each answer's text | the question's author and datePublished |
| [Profile page](https://developers.google.com/search/docs/appearance/structured-data/profile-page) | ProfilePage | mainEntity with a name | |
| [Employer aggregate rating](https://developers.google.com/search/docs/appearance/structured-data/employer-rating) | EmployerAggregateRating | itemReviewed, ratingValue, ratingCount or reviewCount | |

Google's recommended properties that only apply "if applicable" are not asked for, nor are the two article dates the Rich Results Test doesn't ask for either.

Not checked:

- **Retired by Google**: FAQ (no longer shown since May 2026), How-to, sitelinks search box, practice problems, and course info, estimated salary, learning video, special announcement and vehicle listing. Their markup is still checked against the vocabulary.
- **Being phased out or not on Google Search**: fact check (ClaimReview), and Dataset (used by Dataset Search only).
- **Fed through a partner program, not page markup alone**: book actions, vacation rentals, the restaurant carousel.
- **Not judged from one page**: the carousel and movie features (a list page paired with detail pages), image metadata (any ImageObject would be judged, which would flag the logos and thumbnails other markup nests), speakable (beta), paywalled content (not a rich result).

## The Schema.org vocabulary

The vocabulary is built into CodoSEO; nothing is fetched while crawling. It is Schema.org version 30.1 (published 2026-09-16), with its core, pending and hosted extension (health-lifesci, auto, bib, meta) terms: 939 types and 1,538 properties. Pending and superseded terms count as known, as the Schema.org validator treats them; retired (attic) terms don't. `scripts/schemaorg_vocab.py` downloads the current release and writes `crates/core/src/structured/vocab_data.rs`; run it again to move to a newer release.

## Where you see it

- **URL explorer, Structured data tab**: each item on the page with its format and types, the rich results it is for (eligible or not, linked to Google's requirements) and each problem in plain words, for example "Product: missing 'offers' or 'review' or 'aggregateRating', so this page can't show the price, stock or star rating in Google results."
- **URL explorer, Rich results filters**: the pages with each feature.
- **Site audit, Rich results card**: per feature, how many pages have it and how many are eligible.
- **Downloads**: each check's CSV and Excel file lists, per page, what is wrong in the same words.

## Storage

Each page keeps three integers (`pages.structured`, `pages.rich_found`, `pages.rich_eligible`): the format and problem flags with the item count, and the rich result features found and eligible. The item detail goes to the `structured_items` table: at most 20 items per page and 50,000 per crawl, each with at most 16 problems (the rest counted). Like the other per-page tables, it is kept for a site's latest two crawls. A crawl finished before this version read no structured data: its pages show "No structured data was recorded for this crawl", never "none found", and the weekly digest and the audit's new marks treat these checks as new to it, not as new issues.
