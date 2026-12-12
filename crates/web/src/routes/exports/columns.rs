//! Which columns a check's download has: the page's address and status, what is at fault for
//! that check (the title and its width for a title check, the canonical for a canonical
//! check, the redirect for a redirect check), then where the page sits (indexability, click
//! depth, inlinks).
//!
//! The link checks (`links_to_broken`, `links_to_redirect`) and the checks on other sites'
//! addresses (`links_to_broken_external`, `broken_images`, `broken_resources`) list one row per
//! failing page and link instead; see [`Shape`].

use codoseo_core::check::CheckId;
use codoseo_core::page::Indexability;
use codoseo_core::serp::{description_px, title_px};
use codoseo_core::structured::{Feature, ProblemKind};
use codoseo_store::exports::{IssuePage, LinkProblem};

use super::table::{Cell, Row};

/// How a check's download is laid out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shape {
    /// One row per failing page, with these columns.
    Pages(&'static [Col]),
    /// One row per failing page and link to a broken or redirecting page.
    Links(LinkProblem),
    /// One row per failing page and broken address of these kinds.
    External(&'static [&'static str]),
}

/// A column of a page row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Col {
    Address,
    Status,
    Indexability,
    ContentType,
    Title,
    TitleLength,
    TitleWidth,
    Description,
    DescriptionLength,
    DescriptionWidth,
    H1,
    H1Count,
    H1Length,
    H2,
    H2Count,
    Canonical,
    MetaRobots,
    XRobotsTag,
    RedirectTarget,
    RedirectHops,
    RedirectChain,
    Depth,
    Inlinks,
    OutlinksInternal,
    WordCount,
    ResponseMs,
    SizeBytes,
    InSitemap,
    ImagesMissingAlt,
    MixedContent,
    StructuredData,
    Hreflang,
    /// The page's structured data items, by type.
    StructuredItems,
    /// The rich result features the page has markup for, and those it is eligible for.
    RichResults,
    RichEligible,
    /// What the check found wrong, in plain words, from the page's stored items.
    TypeProblems,
    PropertyProblems,
    RequiredProblems,
    RecommendedProblems,
    UnreadableProblems,
    /// The accessibility problems found on the page, counted: `3 links without text; no page
    /// language`.
    A11yFound,
    /// The elements behind them kept as examples, as short markup.
    A11yElements,
}

use Col::*;

const TITLE: &[Col] = &[
    Address,
    Status,
    Title,
    TitleLength,
    TitleWidth,
    Indexability,
    Depth,
    Inlinks,
];
const DESCRIPTION: &[Col] = &[
    Address,
    Status,
    Description,
    DescriptionLength,
    DescriptionWidth,
    Indexability,
    Depth,
    Inlinks,
];
const H1S: &[Col] = &[
    Address,
    Status,
    H1,
    H1Count,
    H1Length,
    Title,
    Indexability,
    Depth,
    Inlinks,
];
const H2S: &[Col] = &[
    Address,
    Status,
    H2,
    H2Count,
    Title,
    Indexability,
    Depth,
    Inlinks,
];
const REDIRECT: &[Col] = &[
    Address,
    Status,
    RedirectTarget,
    RedirectHops,
    RedirectChain,
    Depth,
    Inlinks,
];
const CANONICAL: &[Col] = &[
    Address,
    Status,
    Canonical,
    Title,
    Indexability,
    Depth,
    Inlinks,
];
const ROBOTS: &[Col] = &[
    Address,
    Status,
    MetaRobots,
    XRobotsTag,
    Title,
    Indexability,
    Depth,
    Inlinks,
];
const ERROR: &[Col] = &[Address, Status, Indexability, InSitemap, Depth, Inlinks];
const LINKING: &[Col] = &[
    Address,
    Status,
    Title,
    Depth,
    Inlinks,
    OutlinksInternal,
    InSitemap,
    Indexability,
];
const SITEMAP: &[Col] = &[
    Address,
    Status,
    Indexability,
    Canonical,
    InSitemap,
    Depth,
    Inlinks,
];
const DEFAULT: &[Col] = &[Address, Status, Title, Indexability, Depth, Inlinks];

/// The layout of `check`'s download.
pub fn shape(check: CheckId) -> Shape {
    use CheckId as C;
    Shape::Pages(match check {
        C::LinksToBroken => return Shape::Links(LinkProblem::Broken),
        C::LinksToRedirect => return Shape::Links(LinkProblem::Redirect),
        C::LinksToBrokenExternal => return Shape::External(&["link"]),
        C::BrokenImages => return Shape::External(&["image"]),
        C::BrokenResources => return Shape::External(&["script", "stylesheet"]),
        C::Http4xx | C::Http5xx | C::FetchFailed | C::BlockedByRobots | C::MustWorkFailed => ERROR,
        C::RedirectLoop | C::Redirected | C::RedirectChain => REDIRECT,
        C::Noindex
        | C::PolicyIndexMismatch
        | C::NofollowPage
        | C::Noarchive
        | C::Nosnippet
        | C::MaxSnippetZero
        | C::UnavailableAfterPast
        | C::RobotsMetaOutsideHead
        | C::RobotsConflict => ROBOTS,
        C::Canonicalised
        | C::CanonicalMissing
        | C::CanonicalToNon200
        | C::PolicyParamCanonical
        | C::CanonicalMultiple
        | C::CanonicalConflicting
        | C::CanonicalRelative
        | C::CanonicalFragment
        | C::CanonicalOutsideHead
        | C::CanonicalHeaderMismatch
        | C::CanonicalChain
        | C::OgUrlMismatch
        | C::PaginationCanonicalToFirst => CANONICAL,
        C::TitleMissing
        | C::TitleTooLong
        | C::TitleTooShort
        | C::TitleMultiple
        | C::TitleDuplicate
        | C::TitleTooWide
        | C::TitleOutsideHead
        | C::OgMissing => TITLE,
        C::TitleSameAsH1 => &[Address, Status, Title, H1, Indexability, Depth, Inlinks],
        C::DescriptionMissing
        | C::DescriptionTooLong
        | C::DescriptionTooShort
        | C::DescriptionDuplicate
        | C::DescriptionTooWide
        | C::DescriptionMultiple
        | C::DescriptionOutsideHead => DESCRIPTION,
        C::H1Missing | C::H1Multiple | C::H1Duplicate | C::H1TooLong => H1S,
        C::H2Missing | C::H2Duplicate | C::H2TooLong => H2S,
        C::HeadingsOutOfOrder => &[
            Address,
            Status,
            H1Count,
            H2Count,
            Title,
            Indexability,
            Depth,
            Inlinks,
        ],
        C::ThinContent => &[
            Address,
            Status,
            WordCount,
            Title,
            Indexability,
            Depth,
            Inlinks,
        ],
        C::ContentDuplicate | C::NearDuplicate => &[
            Address,
            Status,
            Title,
            WordCount,
            Canonical,
            Indexability,
            Depth,
            Inlinks,
        ],
        C::ImagesMissingAlt => &[
            Address,
            Status,
            ImagesMissingAlt,
            Title,
            Indexability,
            Depth,
            Inlinks,
        ],
        C::Orphan | C::NoInternalOutlinks | C::NofollowInternalLinks | C::DeepPage => LINKING,
        C::SitemapNon200 | C::SitemapNoindex | C::SitemapCanonicalised | C::NotInSitemap => SITEMAP,
        C::MixedContent => &[
            Address,
            Status,
            MixedContent,
            Title,
            Indexability,
            Depth,
            Inlinks,
        ],
        C::SlowResponse => &[
            Address,
            Status,
            ResponseMs,
            SizeBytes,
            ContentType,
            Depth,
            Inlinks,
        ],
        C::JsonldInvalid => &[
            Address,
            Status,
            StructuredData,
            Title,
            Indexability,
            Depth,
            Inlinks,
        ],
        C::SchemaTypeUnknown => &[
            Address,
            Status,
            TypeProblems,
            StructuredItems,
            Indexability,
            Depth,
            Inlinks,
        ],
        C::SchemaPropertyUnknown => &[
            Address,
            Status,
            PropertyProblems,
            StructuredItems,
            Indexability,
            Depth,
            Inlinks,
        ],
        C::RichResultMissingRequired => &[
            Address,
            Status,
            RequiredProblems,
            RichResults,
            RichEligible,
            Depth,
            Inlinks,
        ],
        C::RichResultMissingRecommended => &[
            Address,
            Status,
            RecommendedProblems,
            RichResults,
            RichEligible,
            Depth,
            Inlinks,
        ],
        C::StructuredDataUnreadable => &[
            Address,
            Status,
            UnreadableProblems,
            StructuredItems,
            Indexability,
            Depth,
            Inlinks,
        ],
        C::A11yLangMissing
        | C::A11yZoomDisabled
        | C::A11yFieldUnlabelled
        | C::A11yLinkUnnamed
        | C::A11yButtonUnnamed
        | C::A11yIframeUntitled
        | C::A11yDuplicateIdRef
        | C::A11yTabindexPositive
        | C::A11yRoleInvalid => &[
            Address,
            Status,
            A11yFound,
            A11yElements,
            Title,
            Depth,
            Inlinks,
        ],
        C::HreflangMissingSelf
        | C::HreflangInvalidCode
        | C::HreflangToBroken
        | C::HreflangNoReturn
        | C::HreflangXDefaultMissing
        | C::HreflangDuplicate
        | C::HreflangLangMismatch
        | C::HreflangReturnCodeMismatch => &[
            Address,
            Status,
            Hreflang,
            Title,
            Indexability,
            Depth,
            Inlinks,
        ],
        _ => DEFAULT,
    })
}

impl Col {
    pub fn header(self) -> &'static str {
        match self {
            Address => "Address",
            Status => "Status",
            Indexability => "Indexability",
            ContentType => "Content type",
            Title => "Title",
            TitleLength => "Title length (characters)",
            TitleWidth => "Title width (pixels)",
            Description => "Meta description",
            DescriptionLength => "Description length (characters)",
            DescriptionWidth => "Description width (pixels)",
            H1 => "First H1",
            H1Count => "H1 count",
            H1Length => "First H1 length (characters)",
            H2 => "First H2",
            H2Count => "H2 count",
            Canonical => "Canonical",
            MetaRobots => "Meta robots",
            XRobotsTag => "X-Robots-Tag",
            RedirectTarget => "Redirects to",
            RedirectHops => "Redirect hops",
            RedirectChain => "Redirect chain",
            Depth => "Depth (clicks from home)",
            Inlinks => "Inlinks (pages)",
            OutlinksInternal => "Internal outlinks",
            WordCount => "Word count",
            ResponseMs => "Response time (ms)",
            SizeBytes => "Size (bytes)",
            InSitemap => "In sitemap",
            ImagesMissingAlt => "Images missing alt text",
            MixedContent => "Insecure (http) resources",
            StructuredData => "Structured data",
            Hreflang => "Hreflang links",
            StructuredItems => "Structured data items",
            RichResults => "Rich results found",
            RichEligible => "Rich results eligible",
            TypeProblems => "Unknown types",
            PropertyProblems => "Properties not defined",
            RequiredProblems => "Missing required properties",
            RecommendedProblems => "Missing recommended properties",
            UnreadableProblems => "Markup that can't be read",
            A11yFound => "Accessibility problems found",
            A11yElements => "Example elements",
        }
    }

    pub fn cell(self, p: &IssuePage) -> Cell {
        let chars = |s: &Option<String>| Cell::opt_int(s.as_ref().map(|s| count(s)));
        match self {
            Address => Cell::text(&p.url),
            Status => Cell::int(p.status),
            Indexability => Cell::text(indexability_label(p.indexability)),
            ContentType => Cell::opt(p.content_type.as_deref()),
            Title => Cell::opt(p.title.as_deref()),
            TitleLength => chars(&p.title),
            TitleWidth => Cell::opt_int(p.title.as_deref().map(title_px)),
            Description => Cell::opt(p.meta_description.as_deref()),
            DescriptionLength => chars(&p.meta_description),
            DescriptionWidth => Cell::opt_int(p.meta_description.as_deref().map(description_px)),
            H1 => Cell::opt(p.h1.first().map(String::as_str)),
            H1Count => Cell::int(count_of(p.h1.len())),
            H1Length => Cell::opt_int(p.h1.first().map(|h| count(h))),
            H2 => Cell::opt(p.h2.first().map(String::as_str)),
            H2Count => Cell::int(count_of(p.h2.len())),
            Canonical => Cell::opt(p.canonical.as_deref()),
            MetaRobots => Cell::opt(p.meta_robots.as_deref()),
            XRobotsTag => Cell::opt(p.x_robots_tag.as_deref()),
            RedirectTarget => Cell::opt(p.redirect_target.as_deref()),
            RedirectHops => Cell::int(count_of(p.redirect_chain.len())),
            RedirectChain => {
                Cell::text(chain_text(&p.redirect_chain, p.redirect_target.as_deref()))
            }
            Depth => Cell::opt_int(p.depth),
            Inlinks => Cell::int(p.inlinks),
            OutlinksInternal => Cell::int(p.outlinks_internal),
            WordCount => Cell::opt_int(p.word_count),
            ResponseMs => Cell::opt_int(p.response_ms),
            SizeBytes => Cell::opt_int(p.size_bytes.and_then(|n| i64::try_from(n).ok())),
            InSitemap => Cell::yes_no(p.in_sitemap),
            ImagesMissingAlt => Cell::opt_int(p.images_missing_alt),
            MixedContent => Cell::opt_int(p.mixed_content),
            StructuredData => Cell::opt(p.jsonld_status.as_deref()),
            Hreflang => Cell::int(p.hreflang),
            StructuredItems => joined(
                p.structured_items
                    .iter()
                    .filter(|(t, _)| !t.is_empty())
                    .map(|(t, _)| t.clone()),
            ),
            RichResults => {
                joined(Feature::in_mask(p.structured.features).map(|f| f.label().to_owned()))
            }
            RichEligible => {
                joined(Feature::in_mask(p.structured.eligible).map(|f| f.label().to_owned()))
            }
            TypeProblems => problems(p, &[ProblemKind::UnknownType]),
            PropertyProblems => problems(
                p,
                &[
                    ProblemKind::UnknownProperty,
                    ProblemKind::PropertyNotForType,
                ],
            ),
            RequiredProblems => problems(p, &[ProblemKind::RequiredMissing]),
            RecommendedProblems => problems(p, &[ProblemKind::RecommendedMissing]),
            UnreadableProblems => problems(p, &[ProblemKind::Unreadable]),
            A11yFound => joined(a11y_found(&p.a11y).into_iter()),
            A11yElements => joined(p.a11y.examples.iter().map(|e| e.html.clone())),
        }
    }
}

/// Values joined with `; `, or an empty cell.
fn joined(values: impl Iterator<Item = String>) -> Cell {
    let v: Vec<String> = values.collect();
    if v.is_empty() {
        Cell::opt(None)
    } else {
        Cell::text(v.join("; "))
    }
}

/// The page's stored problems of these kinds, each in plain words.
fn problems(p: &IssuePage, kinds: &[ProblemKind]) -> Cell {
    joined(p.structured_items.iter().flat_map(|(types, list)| {
        let shown = types.split(", ").next().unwrap_or("").to_owned();
        list.iter()
            .filter(|pr| kinds.contains(&pr.kind))
            .map(move |pr| pr.message(&shown))
    }))
}

/// The accessibility problems on a page, each counted in plain words.
fn a11y_found(a: &codoseo_core::page::A11yCounts) -> Vec<String> {
    let mut out = Vec::new();
    if a.lang_missing {
        out.push("no page language".to_owned());
    }
    if a.zoom_disabled {
        out.push("zoom blocked".to_owned());
    }
    for (n, one, many) in [
        (
            a.unlabelled_fields,
            "field without a label",
            "fields without a label",
        ),
        (a.unnamed_links, "link without text", "links without text"),
        (
            a.unnamed_buttons,
            "button without text",
            "buttons without text",
        ),
        (
            a.untitled_iframes,
            "iframe without a title",
            "iframes without a title",
        ),
        (
            a.duplicate_id_refs,
            "reference to a repeated id",
            "references to a repeated id",
        ),
        (
            a.positive_tabindex,
            "tabindex above 0",
            "tabindex values above 0",
        ),
        (a.invalid_roles, "invalid role", "invalid roles"),
    ] {
        match n {
            0 => {}
            1 => out.push(format!("1 {one}")),
            n => out.push(format!("{n} {many}")),
        }
    }
    out
}

/// The headers of a page-row layout.
pub fn headers(cols: &[Col]) -> Vec<String> {
    cols.iter().map(|c| c.header().to_owned()).collect()
}

pub fn row(cols: &[Col], p: &IssuePage) -> Row {
    cols.iter().map(|c| c.cell(p)).collect()
}

fn count(s: &str) -> i64 {
    i64::try_from(s.chars().count()).unwrap_or(i64::MAX)
}

fn count_of(n: usize) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

/// `301 https://e.com/a > 302 https://e.com/b > https://e.com/c`; a chain that never lands
/// ends in `(never lands)`.
pub fn chain_text(hops: &[(u16, String)], target: Option<&str>) -> String {
    if hops.is_empty() {
        return String::new();
    }
    let mut parts: Vec<String> = hops.iter().map(|(s, u)| format!("{s} {u}")).collect();
    parts.push(target.unwrap_or("(never lands)").to_owned());
    parts.join(" > ")
}

pub fn indexability_label(i: Indexability) -> &'static str {
    match i {
        Indexability::Indexable => "Indexable",
        Indexability::Noindex => "Noindex",
        Indexability::Canonicalised => "Canonicalised",
        Indexability::Redirected => "Redirected",
        Indexability::ClientError => "Client error",
        Indexability::ServerError => "Server error",
        Indexability::BlockedByRobots => "Blocked by robots.txt",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_check_has_a_layout_that_starts_with_the_address() {
        for id in CheckId::ALL {
            if let Shape::Pages(cols) = shape(id) {
                assert_eq!(cols.first(), Some(&Address), "{}", id.slug());
                assert!(cols.contains(&Status), "{}", id.slug());
                let mut seen = std::collections::HashSet::new();
                assert!(
                    cols.iter().all(|c| seen.insert(*c)),
                    "{} repeats a column",
                    id.slug()
                );
            }
        }
    }

    #[test]
    fn title_checks_show_the_title_and_its_width() {
        let Shape::Pages(cols) = shape(CheckId::TitleTooWide) else {
            panic!("a page layout");
        };
        assert!(cols.contains(&Title) && cols.contains(&TitleWidth));
        assert_eq!(
            shape(CheckId::LinksToBroken),
            Shape::Links(LinkProblem::Broken)
        );
    }

    #[test]
    fn a_chain_reads_hop_by_hop() {
        let hops = vec![
            (301, "https://e.com/a".to_owned()),
            (302, "https://e.com/b".to_owned()),
        ];
        assert_eq!(
            chain_text(&hops, Some("https://e.com/c")),
            "301 https://e.com/a > 302 https://e.com/b > https://e.com/c"
        );
        assert_eq!(
            chain_text(&hops[..1], None),
            "301 https://e.com/a > (never lands)"
        );
        assert_eq!(chain_text(&[], None), "");
    }
}
