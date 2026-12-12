//! Metadata for every check, indexed by `CheckId`.

use codoseo_core::check::{CheckId, Severity};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Category {
    Response,
    Indexability,
    Links,
    OnPage,
    Content,
    Technical,
    Sitemap,
    Social,
    Schema,
    /// The site policy's SEO rules: set by the policy pass, and only when the policy has the
    /// rule behind them.
    Policy,
    /// The rendered JavaScript sample's comparisons ([`CheckId::RENDER`]): kept with the sample,
    /// never set on a page by a crawl and never counted in the health score.
    Rendering,
    /// The accessibility checks of the raw HTML ([`CheckId::ACCESSIBILITY`]): set on pages by
    /// every crawl, never counted in the health score or the SEO check totals. They make up the
    /// accessibility score ([`crate::accessibility`]).
    Accessibility,
}

/// What a check needs in order to run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Scope {
    /// Looks at one page on its own and sets a bit on that page.
    Page,
    /// Needs the whole crawl but still sets a bit on each affected page.
    Site,
    /// A fact about the whole site; no page bit is set.
    SiteWide,
}

#[derive(Debug, Clone, Copy)]
pub struct CheckDef {
    pub id: CheckId,
    pub severity: Severity,
    pub category: Category,
    pub scope: Scope,
    pub title: &'static str,
}

const fn d(
    id: CheckId,
    severity: Severity,
    category: Category,
    scope: Scope,
    title: &'static str,
) -> CheckDef {
    CheckDef {
        id,
        severity,
        category,
        scope,
        title,
    }
}

use Category::{
    Accessibility, Content, Indexability, Links, OnPage, Policy, Rendering, Response, Schema,
    Sitemap, Social, Technical,
};
use Scope::{Page, Site, SiteWide};
use Severity::{Critical as C, Notice as N, Warning as W};

/// Every check, in `CheckId` order.
pub static CHECKS: [CheckDef; 137] = [
    d(
        CheckId::Http4xx,
        C,
        Response,
        Page,
        "Page returns a 4xx error",
    ),
    d(
        CheckId::Http5xx,
        C,
        Response,
        Page,
        "Page returns a 5xx error",
    ),
    d(
        CheckId::FetchFailed,
        C,
        Response,
        Page,
        "Page could not be fetched",
    ),
    d(
        CheckId::RedirectLoop,
        C,
        Response,
        Page,
        "Redirect loop or too many redirects",
    ),
    d(
        CheckId::Redirected,
        N,
        Response,
        Page,
        "URL redirects to another URL",
    ),
    d(
        CheckId::RedirectChain,
        W,
        Response,
        Page,
        "Redirect chain has 2 or more hops",
    ),
    d(
        CheckId::Noindex,
        N,
        Indexability,
        Page,
        "Page is set to noindex",
    ),
    d(
        CheckId::Canonicalised,
        N,
        Indexability,
        Page,
        "Page points to a different canonical URL",
    ),
    d(
        CheckId::CanonicalMissing,
        N,
        Indexability,
        Page,
        "Canonical URL is missing",
    ),
    d(
        CheckId::BlockedByRobots,
        W,
        Indexability,
        Page,
        "Page is blocked by robots.txt",
    ),
    d(
        CheckId::CanonicalToNon200,
        W,
        Indexability,
        Site,
        "Canonical URL does not return 200",
    ),
    d(
        CheckId::RobotsBlocksSite,
        C,
        Indexability,
        SiteWide,
        "robots.txt blocks the whole site",
    ),
    d(CheckId::TitleMissing, W, OnPage, Page, "Title is missing"),
    d(
        CheckId::TitleTooLong,
        N,
        OnPage,
        Page,
        "Title is over 60 characters",
    ),
    d(
        CheckId::TitleTooShort,
        N,
        OnPage,
        Page,
        "Title is under 30 characters",
    ),
    d(
        CheckId::TitleMultiple,
        W,
        OnPage,
        Page,
        "Page has more than one title",
    ),
    d(
        CheckId::TitleDuplicate,
        W,
        OnPage,
        Site,
        "Title is used on other pages",
    ),
    d(
        CheckId::DescriptionMissing,
        W,
        OnPage,
        Page,
        "Meta description is missing",
    ),
    d(
        CheckId::DescriptionTooLong,
        N,
        OnPage,
        Page,
        "Meta description is over 160 characters",
    ),
    d(
        CheckId::DescriptionTooShort,
        N,
        OnPage,
        Page,
        "Meta description is under 70 characters",
    ),
    d(
        CheckId::DescriptionDuplicate,
        W,
        OnPage,
        Site,
        "Meta description is used on other pages",
    ),
    d(CheckId::H1Missing, W, OnPage, Page, "H1 heading is missing"),
    d(
        CheckId::H1Multiple,
        N,
        OnPage,
        Page,
        "Page has more than one H1",
    ),
    d(
        CheckId::H1Duplicate,
        N,
        OnPage,
        Site,
        "H1 is used on other pages",
    ),
    d(
        CheckId::ThinContent,
        N,
        Content,
        Page,
        "Page has under 200 words",
    ),
    d(
        CheckId::ContentDuplicate,
        W,
        Content,
        Site,
        "Page content duplicates another page",
    ),
    d(
        CheckId::ImagesMissingAlt,
        N,
        Content,
        Page,
        "Images are missing alt text",
    ),
    d(
        CheckId::LinksToBroken,
        W,
        Links,
        Site,
        "Page links to a broken URL",
    ),
    d(
        CheckId::LinksToRedirect,
        N,
        Links,
        Site,
        "Page links to a redirecting URL",
    ),
    d(
        CheckId::Orphan,
        W,
        Links,
        Site,
        "Page has no internal links pointing to it",
    ),
    d(
        CheckId::NoInternalOutlinks,
        N,
        Links,
        Page,
        "Page has no internal links out",
    ),
    d(
        CheckId::NofollowInternalLinks,
        N,
        Links,
        Page,
        "Page has nofollow internal links",
    ),
    d(
        CheckId::DeepPage,
        N,
        Links,
        Page,
        "Page is more than 3 clicks from the homepage",
    ),
    d(
        CheckId::SitemapNon200,
        W,
        Sitemap,
        Site,
        "Page is in the sitemap but not 200",
    ),
    d(
        CheckId::SitemapNoindex,
        W,
        Sitemap,
        Site,
        "Page is in the sitemap but noindex",
    ),
    d(
        CheckId::SitemapCanonicalised,
        N,
        Sitemap,
        Site,
        "Page is in the sitemap but canonicalised",
    ),
    d(
        CheckId::NotInSitemap,
        N,
        Sitemap,
        Site,
        "Indexable page is not in the sitemap",
    ),
    d(
        CheckId::SitemapMissing,
        N,
        Sitemap,
        SiteWide,
        "Site has no sitemap",
    ),
    d(
        CheckId::MixedContent,
        W,
        Technical,
        Page,
        "HTTPS page loads HTTP resources",
    ),
    d(
        CheckId::NotHttps,
        W,
        Technical,
        Page,
        "Page is served over HTTP",
    ),
    d(
        CheckId::SlowResponse,
        N,
        Technical,
        Page,
        "Response took over 1 second",
    ),
    d(
        CheckId::OgMissing,
        N,
        Social,
        Page,
        "Open Graph title or image is missing",
    ),
    d(
        CheckId::JsonldInvalid,
        W,
        Schema,
        Page,
        "JSON-LD does not parse",
    ),
    d(
        CheckId::HreflangMissingSelf,
        N,
        Schema,
        Page,
        "Hreflang has no entry for the page itself",
    ),
    d(
        CheckId::PolicyAddress,
        W,
        Policy,
        Page,
        "Page doesn't use the policy's preferred address",
    ),
    d(
        CheckId::PolicyIndexMismatch,
        W,
        Policy,
        Page,
        "Page is indexed differently from the policy",
    ),
    d(
        CheckId::PolicyKeepOutPartial,
        N,
        Policy,
        Page,
        "Kept out by robots.txt only, so search engines can still index it",
    ),
    d(
        CheckId::PolicyParamCanonical,
        N,
        Policy,
        Page,
        "URL with an ignored parameter doesn't canonicalise to the clean URL",
    ),
    d(
        CheckId::MustWorkFailed,
        C,
        Policy,
        Page,
        "Must-work page doesn't answer 200 or isn't indexable",
    ),
    d(
        CheckId::LinksToBrokenExternal,
        N,
        Links,
        Site,
        "Page links to a broken page on another site",
    ),
    d(
        CheckId::BrokenImages,
        W,
        Content,
        Site,
        "Page has a broken image",
    ),
    d(
        CheckId::BrokenResources,
        W,
        Technical,
        Site,
        "Page loads a broken script or stylesheet",
    ),
    d(
        CheckId::HomeVariantBroken,
        W,
        Technical,
        SiteWide,
        "An address of the home page doesn't lead to the site",
    ),
    d(
        CheckId::HreflangInvalidCode,
        W,
        Schema,
        Page,
        "Hreflang has an invalid language or region code",
    ),
    d(
        CheckId::HreflangToBroken,
        W,
        Schema,
        Site,
        "Hreflang points to a page that is broken, redirected or not indexable",
    ),
    d(
        CheckId::HreflangNoReturn,
        W,
        Schema,
        Site,
        "Hreflang target doesn't link back",
    ),
    d(
        CheckId::UrlUppercase,
        N,
        Technical,
        Page,
        "URL has uppercase letters",
    ),
    d(
        CheckId::UrlUnderscores,
        N,
        Technical,
        Page,
        "URL has underscores",
    ),
    d(CheckId::UrlSpaces, N, Technical, Page, "URL has spaces"),
    d(
        CheckId::UrlNonAscii,
        N,
        Technical,
        Page,
        "URL has non-ASCII characters",
    ),
    d(
        CheckId::UrlRepeatedSlashes,
        N,
        Technical,
        Page,
        "URL has repeated slashes",
    ),
    d(
        CheckId::UrlRepeatedPath,
        N,
        Technical,
        Page,
        "URL repeats part of its path",
    ),
    d(
        CheckId::UrlTooLong,
        N,
        Technical,
        Page,
        "URL is over 115 characters",
    ),
    d(
        CheckId::UrlParameters,
        N,
        Technical,
        Page,
        "Indexable URL has query parameters",
    ),
    d(
        CheckId::UrlInternalSearch,
        N,
        Technical,
        Page,
        "Internal search results page can be indexed",
    ),
    d(
        CheckId::UrlTrackingParameters,
        N,
        Technical,
        Page,
        "Internal URL has tracking parameters",
    ),
    d(
        CheckId::HstsMissing,
        N,
        Technical,
        Page,
        "HTTPS page has no Strict-Transport-Security header",
    ),
    d(
        CheckId::CspMissing,
        N,
        Technical,
        Page,
        "Page has no Content-Security-Policy",
    ),
    d(
        CheckId::ContentTypeOptionsMissing,
        N,
        Technical,
        Page,
        "Page has no X-Content-Type-Options: nosniff header",
    ),
    d(
        CheckId::FrameOptionsMissing,
        N,
        Technical,
        Page,
        "Page has no X-Frame-Options header",
    ),
    d(
        CheckId::ReferrerPolicyMissing,
        N,
        Technical,
        Page,
        "Page has no Referrer-Policy",
    ),
    d(
        CheckId::InsecureForm,
        N,
        Technical,
        Page,
        "Form sends what is typed into it over plain HTTP",
    ),
    d(
        CheckId::UnsafeCrossOriginLinks,
        N,
        Technical,
        Page,
        "Link opens another site in a new tab without noopener",
    ),
    d(
        CheckId::ProtocolRelativeUrls,
        N,
        Technical,
        Page,
        "Page uses protocol-relative addresses (//)",
    ),
    d(
        CheckId::TitleTooWide,
        N,
        OnPage,
        Page,
        "Title is over 561 pixels wide",
    ),
    d(
        CheckId::DescriptionTooWide,
        N,
        OnPage,
        Page,
        "Meta description is over 985 pixels wide",
    ),
    d(
        CheckId::TitleSameAsH1,
        N,
        OnPage,
        Page,
        "Title is the same as the H1",
    ),
    d(
        CheckId::DescriptionMultiple,
        N,
        OnPage,
        Page,
        "Page has more than one meta description",
    ),
    d(
        CheckId::TitleOutsideHead,
        N,
        OnPage,
        Page,
        "Title is outside the page head",
    ),
    d(
        CheckId::DescriptionOutsideHead,
        N,
        OnPage,
        Page,
        "Meta description is outside the page head",
    ),
    d(
        CheckId::H1TooLong,
        N,
        OnPage,
        Page,
        "H1 is over 70 characters",
    ),
    d(CheckId::H2Missing, N, OnPage, Page, "H2 heading is missing"),
    d(
        CheckId::H2Duplicate,
        N,
        OnPage,
        Site,
        "Page has the same H2 headings as another page",
    ),
    d(
        CheckId::H2TooLong,
        N,
        OnPage,
        Page,
        "H2 is over 70 characters",
    ),
    d(
        CheckId::HeadingsOutOfOrder,
        N,
        OnPage,
        Page,
        "Headings skip a level or come before the H1",
    ),
    d(
        CheckId::SchemaTypeUnknown,
        N,
        Schema,
        Page,
        "Structured data uses a type Schema.org doesn't have",
    ),
    d(
        CheckId::SchemaPropertyUnknown,
        N,
        Schema,
        Page,
        "Structured data uses a property its type doesn't have",
    ),
    d(
        CheckId::RichResultMissingRequired,
        N,
        Schema,
        Page,
        "Rich result markup is missing a required property",
    ),
    d(
        CheckId::RichResultMissingRecommended,
        N,
        Schema,
        Page,
        "Rich result markup is missing a recommended property",
    ),
    d(
        CheckId::StructuredDataUnreadable,
        N,
        Schema,
        Page,
        "Structured data can't be read as written",
    ),
    d(
        CheckId::CanonicalMultiple,
        N,
        Indexability,
        Page,
        "Page has more than one canonical tag",
    ),
    d(
        CheckId::CanonicalConflicting,
        N,
        Indexability,
        Page,
        "Page has canonical tags that point to different URLs",
    ),
    d(
        CheckId::CanonicalRelative,
        N,
        Indexability,
        Page,
        "Canonical URL is relative",
    ),
    d(
        CheckId::CanonicalFragment,
        N,
        Indexability,
        Page,
        "Canonical URL has a # fragment",
    ),
    d(
        CheckId::CanonicalOutsideHead,
        N,
        Indexability,
        Page,
        "Canonical tag is outside the page head",
    ),
    d(
        CheckId::CanonicalHeaderMismatch,
        N,
        Indexability,
        Page,
        "HTTP header and HTML name different canonicals",
    ),
    d(
        CheckId::CanonicalChain,
        N,
        Indexability,
        Site,
        "Canonical points to a page with its own canonical elsewhere",
    ),
    d(
        CheckId::HreflangXDefaultMissing,
        N,
        Schema,
        Page,
        "Hreflang has no x-default entry",
    ),
    d(
        CheckId::HreflangDuplicate,
        N,
        Schema,
        Page,
        "Hreflang lists one language for two URLs",
    ),
    d(
        CheckId::HreflangLangMismatch,
        N,
        Schema,
        Page,
        "Hreflang language differs from the page's html lang",
    ),
    d(
        CheckId::HreflangReturnCodeMismatch,
        N,
        Schema,
        Site,
        "Hreflang target uses a different language for itself",
    ),
    d(
        CheckId::PaginationMultiple,
        N,
        Indexability,
        Page,
        "Page has more than one rel next or rel prev",
    ),
    d(
        CheckId::PaginationToBroken,
        N,
        Indexability,
        Site,
        "Rel next or prev points to a broken or noindex page",
    ),
    d(
        CheckId::PaginationCanonicalToFirst,
        N,
        Indexability,
        Site,
        "Paginated page is canonicalised to the first page",
    ),
    d(
        CheckId::OgIncomplete,
        N,
        Social,
        Page,
        "Open Graph url, type or description is missing",
    ),
    d(
        CheckId::OgUrlMismatch,
        N,
        Social,
        Page,
        "Open Graph URL differs from the canonical",
    ),
    d(
        CheckId::OgDuplicate,
        N,
        Social,
        Page,
        "Page repeats an Open Graph tag",
    ),
    d(
        CheckId::TwitterCardMissing,
        N,
        Social,
        Page,
        "X (Twitter) card tag is missing",
    ),
    d(
        CheckId::TwitterCardInvalid,
        N,
        Social,
        Page,
        "X (Twitter) card type is not valid",
    ),
    d(
        CheckId::OgImageInsecure,
        N,
        Social,
        Page,
        "Open Graph image is relative or not HTTPS",
    ),
    d(
        CheckId::NofollowPage,
        N,
        Indexability,
        Page,
        "Page is set to nofollow",
    ),
    d(
        CheckId::Noarchive,
        N,
        Indexability,
        Page,
        "Page is set to noarchive",
    ),
    d(
        CheckId::Nosnippet,
        N,
        Indexability,
        Page,
        "Page is set to nosnippet",
    ),
    d(
        CheckId::MaxSnippetZero,
        N,
        Indexability,
        Page,
        "Page is set to max-snippet:0",
    ),
    d(
        CheckId::UnavailableAfterPast,
        N,
        Indexability,
        Page,
        "Page's unavailable_after date has passed",
    ),
    d(
        CheckId::MetaRefresh,
        N,
        Indexability,
        Page,
        "Page reloads itself with a meta refresh",
    ),
    d(
        CheckId::MetaRefreshRedirect,
        N,
        Indexability,
        Page,
        "Page redirects with a meta refresh",
    ),
    d(
        CheckId::RobotsMetaOutsideHead,
        N,
        Indexability,
        Page,
        "Robots meta tag is outside the page head",
    ),
    d(
        CheckId::RobotsConflict,
        N,
        Indexability,
        Page,
        "Robots meta tag and X-Robots-Tag header disagree",
    ),
    d(
        CheckId::RenderTitleChanged,
        N,
        Rendering,
        Page,
        "Title changes once JavaScript runs",
    ),
    d(
        CheckId::RenderH1Changed,
        N,
        Rendering,
        Page,
        "H1 changes once JavaScript runs",
    ),
    d(
        CheckId::RenderCanonicalChanged,
        N,
        Rendering,
        Page,
        "Canonical changes once JavaScript runs",
    ),
    d(
        CheckId::RenderRobotsChanged,
        N,
        Rendering,
        Page,
        "Robots meta tag changes once JavaScript runs",
    ),
    d(
        CheckId::RenderContentJsOnly,
        N,
        Rendering,
        Page,
        "Most of the text appears only after JavaScript runs",
    ),
    d(
        CheckId::RenderLinksJsOnly,
        N,
        Rendering,
        Page,
        "Internal links appear only after JavaScript runs",
    ),
    d(
        CheckId::RenderEmptyShell,
        N,
        Rendering,
        Page,
        "Page is an empty app shell until JavaScript runs",
    ),
    d(
        CheckId::RenderResourcesBlocked,
        N,
        Rendering,
        Page,
        "robots.txt blocks scripts or styles the page needs",
    ),
    d(
        CheckId::NearDuplicate,
        N,
        Content,
        Site,
        "Page content is nearly the same as another page",
    ),
    d(
        CheckId::A11yLangMissing,
        N,
        Accessibility,
        Page,
        "Page language is not set",
    ),
    d(
        CheckId::A11yZoomDisabled,
        N,
        Accessibility,
        Page,
        "Viewport stops visitors from zooming",
    ),
    d(
        CheckId::A11yFieldUnlabelled,
        N,
        Accessibility,
        Page,
        "Form field has no label",
    ),
    d(
        CheckId::A11yLinkUnnamed,
        N,
        Accessibility,
        Page,
        "Link has no text a screen reader can read",
    ),
    d(
        CheckId::A11yButtonUnnamed,
        N,
        Accessibility,
        Page,
        "Button has no text a screen reader can read",
    ),
    d(
        CheckId::A11yIframeUntitled,
        N,
        Accessibility,
        Page,
        "Iframe has no title",
    ),
    d(
        CheckId::A11yDuplicateIdRef,
        N,
        Accessibility,
        Page,
        "Label or ARIA reference points at a repeated id",
    ),
    d(
        CheckId::A11yTabindexPositive,
        N,
        Accessibility,
        Page,
        "Element has a tabindex above 0",
    ),
    d(
        CheckId::A11yRoleInvalid,
        N,
        Accessibility,
        Page,
        "ARIA role is not a valid role",
    ),
];

/// The SEO checks every crawl runs: all but the [`Category::Policy`] ones, which count only when
/// the site policy declares their rule, the [`Category::Rendering`] ones, which only the
/// rendered sample draws and which never count, and the [`Category::Accessibility`] ones, which
/// every crawl runs but which count in the accessibility score instead.
pub const BASE_CHECKS: usize =
    CHECKS.len() - CheckId::POLICY.len() - CheckId::RENDER.len() - CheckId::ACCESSIBILITY.len();

/// The metadata for one check.
pub fn def(id: CheckId) -> &'static CheckDef {
    &CHECKS[id as usize]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The health score reads only check counts, so a check named for AI access would be a way
    /// for those findings to move it. They live in `ai_incidents` and change rows instead.
    #[test]
    fn the_render_checks_are_notices_in_their_own_category() {
        for d in CHECKS {
            assert_eq!(
                d.category == Category::Rendering,
                d.id.is_render(),
                "{:?}",
                d.id
            );
        }
        for id in CheckId::RENDER {
            assert_eq!(def(id).severity, Severity::Notice, "{id:?}");
            assert_eq!(def(id).scope, Scope::Page, "{id:?}");
        }
        // The count every page states (115 SEO checks) leaves them out.
        assert_eq!(BASE_CHECKS, 115);
    }

    #[test]
    fn the_accessibility_checks_are_page_notices_in_their_own_category() {
        for d in CHECKS {
            assert_eq!(
                d.category == Category::Accessibility,
                d.id.is_accessibility(),
                "{:?}",
                d.id
            );
        }
        for id in CheckId::ACCESSIBILITY {
            assert_eq!(def(id).severity, Severity::Notice, "{id:?}");
            assert_eq!(def(id).scope, Scope::Page, "{id:?}");
        }
    }

    #[test]
    fn no_check_is_an_ai_access_or_llms_check() {
        for id in CheckId::ALL {
            let slug = id.slug();
            assert!(
                !slug.starts_with("ai_") && !slug.starts_with("llms"),
                "{slug} would feed AI access findings into the health score"
            );
        }
    }
}
