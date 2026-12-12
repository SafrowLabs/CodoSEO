use std::collections::HashSet;

use codoseo_checks::{CHECKS, Scope, def, page_issues};
use codoseo_core::check::{CheckId, IssueBits, Severity};
use codoseo_core::page::{
    FetchFailure, Indexability, JsonLdStatus, OgTags, PageFields, PageFlags, PageRecord,
};
use codoseo_core::structured::StructuredFlags;
use url::Url;

type Case = (CheckId, fn(&mut PageRecord));

fn u(s: &str) -> Url {
    Url::parse(s).unwrap()
}

/// A healthy page: nothing fires on it.
fn clean() -> PageRecord {
    let url = u("https://e.com/a");
    let mut p = PageRecord {
        url: url.clone(),
        url_hash: 1,
        status: 200,
        redirect_chain: vec![],
        response_ms: 120,
        size_bytes: 10_000,
        content_type: Some("text/html; charset=utf-8".into()),
        depth: Some(1),
        in_sitemap: true,
        indexability: Indexability::Indexable,
        fields: PageFields {
            title: Some("t".repeat(45)),
            title_count: 1,
            meta_description: Some("d".repeat(120)),
            canonical: Some(url.clone()),
            hreflang: vec![("en".into(), url.clone()), ("x-default".into(), url)],
            h1: vec!["Heading".into()],
            h2: vec!["Section".into()],
            word_count: 400,
            og: OgTags {
                title: Some("Title".into()),
                description: None,
                image: Some("https://e.com/i.png".into()),
            },
            jsonld: JsonLdStatus::Valid(1),
            ..PageFields::default()
        },
        inlinks: 2,
        outlinks_internal: 3,
        outlinks_external: 0,
        issues: IssueBits::EMPTY,
        key_hash: 0,
        redirect_target: None,
        outlinks_nofollow: 0,
        error: None,
    };
    p.key_hash = p.compute_key_hash();
    p
}

fn has(p: &PageRecord, id: CheckId) -> bool {
    page_issues(p).contains(id)
}

#[test]
fn registry_lists_every_check_once_in_order() {
    assert_eq!(CHECKS.len(), CheckId::ALL.len());
    for (i, d) in CHECKS.iter().enumerate() {
        assert_eq!(d.id as usize, i);
        assert!(!d.title.is_empty());
    }
    assert_eq!(def(CheckId::Http4xx).severity, Severity::Critical);
    assert_eq!(def(CheckId::TitleDuplicate).scope, Scope::Site);
    assert_eq!(def(CheckId::SitemapMissing).scope, Scope::SiteWide);
}

#[test]
fn clean_page_has_no_issues() {
    assert_eq!(page_issues(&clean()), IssueBits::EMPTY);
}

#[test]
fn each_page_check_triggers_on_its_fixture() {
    let cases: Vec<Case> = vec![
        (CheckId::Http4xx, |p| {
            p.status = 404;
            p.indexability = Indexability::ClientError
        }),
        (CheckId::Http5xx, |p| {
            p.status = 502;
            p.indexability = Indexability::ServerError
        }),
        (CheckId::FetchFailed, |p| {
            p.status = 0;
            p.error = Some(FetchFailure::Timeout)
        }),
        (CheckId::RedirectLoop, |p| {
            p.status = 301;
            p.error = Some(FetchFailure::RedirectLoop)
        }),
        (CheckId::Redirected, |p| {
            p.status = 301;
            p.indexability = Indexability::Redirected
        }),
        (CheckId::RedirectChain, |p| {
            p.status = 301;
            p.indexability = Indexability::Redirected;
            p.redirect_chain = vec![(301, u("https://e.com/a")), (302, u("https://e.com/b"))]
        }),
        (CheckId::Noindex, |p| p.indexability = Indexability::Noindex),
        (CheckId::Canonicalised, |p| {
            p.indexability = Indexability::Canonicalised
        }),
        (CheckId::CanonicalMissing, |p| p.fields.canonical = None),
        (CheckId::BlockedByRobots, |p| {
            p.status = 0;
            p.indexability = Indexability::BlockedByRobots
        }),
        (CheckId::TitleMissing, |p| p.fields.title = None),
        (CheckId::TitleTooLong, |p| {
            p.fields.title = Some("x".repeat(61))
        }),
        (CheckId::TitleTooShort, |p| {
            p.fields.title = Some("Short".into())
        }),
        (CheckId::TitleMultiple, |p| p.fields.title_count = 2),
        (CheckId::DescriptionMissing, |p| {
            p.fields.meta_description = Some("  ".into())
        }),
        (CheckId::DescriptionTooLong, |p| {
            p.fields.meta_description = Some("x".repeat(161))
        }),
        (CheckId::DescriptionTooShort, |p| {
            p.fields.meta_description = Some("Short".into())
        }),
        (CheckId::H1Missing, |p| p.fields.h1 = vec!["  ".into()]),
        (CheckId::H1Multiple, |p| {
            p.fields.h1 = vec!["One".into(), "Two".into()]
        }),
        (CheckId::ThinContent, |p| p.fields.word_count = 50),
        (CheckId::ImagesMissingAlt, |p| {
            p.fields.images_missing_alt = 1
        }),
        (CheckId::NoInternalOutlinks, |p| p.outlinks_internal = 0),
        (CheckId::NofollowInternalLinks, |p| p.outlinks_nofollow = 1),
        (CheckId::DeepPage, |p| p.depth = Some(4)),
        (CheckId::MixedContent, |p| p.fields.mixed_content = 2),
        (CheckId::NotHttps, |p| p.url = u("http://e.com/a")),
        (CheckId::SlowResponse, |p| p.response_ms = 1_001),
        (CheckId::OgMissing, |p| p.fields.og.image = None),
        (CheckId::JsonldInvalid, |p| {
            p.fields.jsonld = JsonLdStatus::Invalid
        }),
        (CheckId::HreflangMissingSelf, |p| {
            p.fields.hreflang = vec![("de".into(), u("https://e.com/de"))]
        }),
        (CheckId::HreflangInvalidCode, |p| {
            let own = p.url.clone();
            p.fields.hreflang = vec![("en-UK".into(), own)]
        }),
        (CheckId::UrlUppercase, |p| p.url = u("https://e.com/About")),
        (CheckId::UrlUnderscores, |p| {
            p.url = u("https://e.com/blue_shoes")
        }),
        (CheckId::UrlSpaces, |p| {
            p.url = u("https://e.com/blue shoes")
        }),
        (CheckId::UrlNonAscii, |p| p.url = u("https://e.com/café")),
        (CheckId::UrlRepeatedSlashes, |p| {
            p.url = u("https://e.com/a//b")
        }),
        (CheckId::UrlRepeatedPath, |p| {
            p.url = u("https://e.com/page/page/")
        }),
        (CheckId::UrlTooLong, |p| {
            p.url = u(&format!("https://e.com/{}", "a".repeat(110)))
        }),
        (CheckId::UrlParameters, |p| {
            p.url = u("https://e.com/a?color=red")
        }),
        (CheckId::UrlInternalSearch, |p| {
            p.url = u("https://e.com/?s=shoes")
        }),
        (CheckId::UrlTrackingParameters, |p| {
            p.url = u("https://e.com/a?utm_source=footer")
        }),
        (CheckId::HstsMissing, |p| {
            p.fields.flags = PageFlags::NO_HSTS
        }),
        (CheckId::CspMissing, |p| p.fields.flags = PageFlags::NO_CSP),
        (CheckId::ContentTypeOptionsMissing, |p| {
            p.fields.flags = PageFlags::NO_NOSNIFF
        }),
        (CheckId::FrameOptionsMissing, |p| {
            p.fields.flags = PageFlags::NO_FRAME_PROTECTION
        }),
        (CheckId::ReferrerPolicyMissing, |p| {
            p.fields.flags = PageFlags::NO_REFERRER_POLICY
        }),
        (CheckId::InsecureForm, |p| {
            p.fields.flags = PageFlags::INSECURE_FORM
        }),
        (CheckId::UnsafeCrossOriginLinks, |p| {
            p.fields.flags = PageFlags::UNSAFE_BLANK_LINK
        }),
        (CheckId::ProtocolRelativeUrls, |p| {
            p.fields.flags = PageFlags::PROTOCOL_RELATIVE
        }),
        (CheckId::TitleTooWide, |p| {
            p.fields.title = Some("WWWWW MMMMM ".repeat(4))
        }),
        (CheckId::DescriptionTooWide, |p| {
            p.fields.meta_description = Some("WWWWWWWW MMMMMMMM ".repeat(5))
        }),
        (CheckId::TitleSameAsH1, |p| {
            p.fields.title = Some("Blue running shoes for flat feet".into());
            p.fields.h1 = vec!["Blue  Running Shoes for flat feet".into()]
        }),
        (CheckId::DescriptionMultiple, |p| {
            p.fields.flags = PageFlags::MULTIPLE_DESCRIPTIONS
        }),
        (CheckId::TitleOutsideHead, |p| {
            p.fields.flags = PageFlags::TITLE_OUTSIDE_HEAD
        }),
        (CheckId::DescriptionOutsideHead, |p| {
            p.fields.flags = PageFlags::DESCRIPTION_OUTSIDE_HEAD
        }),
        (CheckId::H1TooLong, |p| p.fields.h1 = vec!["x".repeat(71)]),
        (CheckId::H2Missing, |p| p.fields.h2.clear()),
        (CheckId::H2TooLong, |p| {
            p.fields.h2 = vec!["Short".into(), "x".repeat(71)]
        }),
        (CheckId::HeadingsOutOfOrder, |p| {
            p.fields.flags = PageFlags::HEADINGS_OUT_OF_ORDER
        }),
        (CheckId::SchemaTypeUnknown, |p| {
            p.fields.structured.flags = StructuredFlags::UNKNOWN_TYPE
        }),
        (CheckId::SchemaPropertyUnknown, |p| {
            p.fields.structured.flags = StructuredFlags::UNKNOWN_PROPERTY
        }),
        (CheckId::RichResultMissingRequired, |p| {
            p.fields.structured.flags = StructuredFlags::REQUIRED_MISSING
        }),
        (CheckId::RichResultMissingRecommended, |p| {
            p.fields.structured.flags = StructuredFlags::RECOMMENDED_MISSING
        }),
        (CheckId::StructuredDataUnreadable, |p| {
            p.fields.structured.flags = StructuredFlags::UNREADABLE
        }),
        (CheckId::CanonicalMultiple, |p| {
            p.fields.flags = PageFlags::CANONICAL_MULTIPLE
        }),
        (CheckId::CanonicalConflicting, |p| {
            p.fields.flags = PageFlags::CANONICAL_CONFLICTING
        }),
        (CheckId::CanonicalRelative, |p| {
            p.fields.flags = PageFlags::CANONICAL_RELATIVE
        }),
        (CheckId::CanonicalFragment, |p| {
            p.fields.flags = PageFlags::CANONICAL_FRAGMENT
        }),
        (CheckId::CanonicalOutsideHead, |p| {
            p.fields.flags = PageFlags::CANONICAL_OUTSIDE_HEAD
        }),
        (CheckId::CanonicalHeaderMismatch, |p| {
            p.fields.flags = PageFlags::CANONICAL_HEADER_MISMATCH
        }),
        (CheckId::HreflangXDefaultMissing, |p| {
            p.fields.hreflang.retain(|(c, _)| c != "x-default")
        }),
        (CheckId::HreflangDuplicate, |p| {
            p.fields
                .hreflang
                .push(("EN".into(), u("https://e.com/en/a")))
        }),
        (CheckId::HreflangLangMismatch, |p| {
            p.fields.flags = PageFlags::HREFLANG_LANG_MISMATCH
        }),
        (CheckId::PaginationMultiple, |p| {
            p.fields.flags = PageFlags::PAGINATION_MULTIPLE
        }),
        (CheckId::OgIncomplete, |p| {
            p.fields.flags = PageFlags::OG_INCOMPLETE
        }),
        (CheckId::OgUrlMismatch, |p| {
            p.fields.flags = PageFlags::OG_URL_MISMATCH
        }),
        (CheckId::OgDuplicate, |p| {
            p.fields.flags = PageFlags::OG_DUPLICATE
        }),
        (CheckId::TwitterCardMissing, |p| {
            p.fields.flags = PageFlags::NO_TWITTER_CARD
        }),
        (CheckId::TwitterCardInvalid, |p| {
            p.fields.flags = PageFlags::TWITTER_CARD_INVALID
        }),
        (CheckId::OgImageInsecure, |p| {
            p.fields.flags = PageFlags::OG_IMAGE_INSECURE
        }),
        (CheckId::NofollowPage, |p| {
            p.fields.meta_robots = Some("index, nofollow".into())
        }),
        (CheckId::Noarchive, |p| {
            p.fields.x_robots_tag = Some("noarchive".into())
        }),
        (CheckId::Nosnippet, |p| {
            p.fields.meta_robots = Some("googlebot: nosnippet".into())
        }),
        (CheckId::MaxSnippetZero, |p| {
            p.fields.meta_robots = Some("max-snippet: 0".into())
        }),
        (CheckId::UnavailableAfterPast, |p| {
            p.fields.flags = PageFlags::UNAVAILABLE_AFTER_PAST
        }),
        (CheckId::MetaRefresh, |p| {
            p.fields.flags = PageFlags::META_REFRESH
        }),
        (CheckId::MetaRefreshRedirect, |p| {
            p.fields.flags = PageFlags::META_REFRESH_REDIRECT
        }),
        (CheckId::RobotsMetaOutsideHead, |p| {
            p.fields.flags = PageFlags::ROBOTS_META_OUTSIDE_HEAD
        }),
        (CheckId::RobotsConflict, |p| {
            p.fields.meta_robots = Some("index, follow".into());
            p.fields.x_robots_tag = Some("nofollow".into())
        }),
        (CheckId::A11yLangMissing, |p| {
            p.fields.a11y.lang_missing = true
        }),
        (CheckId::A11yZoomDisabled, |p| {
            p.fields.a11y.zoom_disabled = true
        }),
        (CheckId::A11yFieldUnlabelled, |p| {
            p.fields.a11y.unlabelled_fields = 2
        }),
        (CheckId::A11yLinkUnnamed, |p| {
            p.fields.a11y.unnamed_links = 1
        }),
        (CheckId::A11yButtonUnnamed, |p| {
            p.fields.a11y.unnamed_buttons = 1
        }),
        (CheckId::A11yIframeUntitled, |p| {
            p.fields.a11y.untitled_iframes = 1
        }),
        (CheckId::A11yDuplicateIdRef, |p| {
            p.fields.a11y.duplicate_id_refs = 1
        }),
        (CheckId::A11yTabindexPositive, |p| {
            p.fields.a11y.positive_tabindex = 3
        }),
        (CheckId::A11yRoleInvalid, |p| {
            p.fields.a11y.invalid_roles = 1
        }),
    ];
    for (id, mutate) in &cases {
        let mut p = clean();
        mutate(&mut p);
        assert!(has(&p, *id), "{id:?} should trigger");
    }
    let tested: HashSet<CheckId> = cases.iter().map(|c| c.0).collect();
    // The policy checks are set by the policy pass (codoseo-policy), and the render checks by the
    // rendered sample (codoseo-render), not `page_issues`.
    let page_scope: HashSet<CheckId> = CHECKS
        .iter()
        .filter(|d| d.scope == Scope::Page && !d.id.is_policy() && !d.id.is_render())
        .map(|d| d.id)
        .collect();
    assert_eq!(
        tested, page_scope,
        "every page check needs a trigger fixture"
    );
}

#[test]
fn accessibility_checks_judge_only_html_pages_that_answered() {
    let mut p = clean();
    p.fields.a11y.lang_missing = true;
    p.fields.a11y.unnamed_links = 4;
    assert!(has(&p, CheckId::A11yLangMissing) && has(&p, CheckId::A11yLinkUnnamed));
    let mut pdf = p.clone();
    pdf.content_type = Some("application/pdf".into());
    assert!(!has(&pdf, CheckId::A11yLangMissing) && !has(&pdf, CheckId::A11yLinkUnnamed));
    let mut gone = p;
    gone.status = 404;
    gone.indexability = Indexability::ClientError;
    assert!(!has(&gone, CheckId::A11yLangMissing));
}

#[test]
fn page_issues_never_sets_site_scope_checks() {
    let mut p = clean();
    p.status = 404;
    p.indexability = Indexability::ClientError;
    p.fields = PageFields::default();
    let bits = page_issues(&p);
    for d in CHECKS.iter().filter(|d| d.scope != Scope::Page) {
        assert!(!bits.contains(d.id), "{:?} is not a page check", d.id);
    }
}

#[test]
fn boundaries() {
    let title = |n: usize| {
        let mut p = clean();
        p.fields.title = Some("x".repeat(n));
        p
    };
    for n in [30, 60] {
        let b = page_issues(&title(n));
        assert!(!b.contains(CheckId::TitleTooLong) && !b.contains(CheckId::TitleTooShort));
    }
    assert!(has(&title(29), CheckId::TitleTooShort));
    assert!(has(&title(61), CheckId::TitleTooLong));

    let desc = |n: usize| {
        let mut p = clean();
        p.fields.meta_description = Some("x".repeat(n));
        p
    };
    for n in [70, 160] {
        let b = page_issues(&desc(n));
        assert!(
            !b.contains(CheckId::DescriptionTooLong) && !b.contains(CheckId::DescriptionTooShort)
        );
    }
    assert!(has(&desc(161), CheckId::DescriptionTooLong));
    assert!(has(&desc(69), CheckId::DescriptionTooShort));

    let mut p = clean();
    p.depth = Some(3);
    assert!(!has(&p, CheckId::DeepPage));
    p.depth = Some(4);
    assert!(has(&p, CheckId::DeepPage));

    let mut p = clean();
    p.response_ms = 1_000;
    assert!(!has(&p, CheckId::SlowResponse));
    p.response_ms = 1_001;
    assert!(has(&p, CheckId::SlowResponse));

    let mut p = clean();
    p.status = 404;
    p.indexability = Indexability::ClientError;
    p.fields.title = None;
    p.fields.h1.clear();
    p.fields.meta_description = None;
    let b = page_issues(&p);
    assert!(b.contains(CheckId::Http4xx));
    for id in [
        CheckId::TitleMissing,
        CheckId::DescriptionMissing,
        CheckId::H1Missing,
        CheckId::ThinContent,
        CheckId::NoInternalOutlinks,
    ] {
        assert!(!b.contains(id), "{id:?} must not fire on a 404");
    }
}

#[test]
fn multibyte_titles_count_chars() {
    let mut p = clean();
    p.fields.title = Some("日本語".repeat(20)); // 60 chars, 180 bytes
    assert!(!has(&p, CheckId::TitleTooLong));
}

#[test]
fn redirect_failure_kinds_are_separated() {
    let mut p = clean();
    p.status = 0;
    p.error = Some(FetchFailure::TooManyRedirects);
    assert!(has(&p, CheckId::RedirectLoop) && !has(&p, CheckId::FetchFailed));
    p.error = Some(FetchFailure::RedirectLoop);
    assert!(has(&p, CheckId::RedirectLoop) && !has(&p, CheckId::FetchFailed));
    p.error = Some(FetchFailure::Blocked);
    assert!(has(&p, CheckId::FetchFailed) && !has(&p, CheckId::RedirectLoop));

    let mut p = clean();
    p.status = 301;
    p.indexability = Indexability::Redirected;
    p.redirect_chain = vec![(301, u("https://e.com/a"))];
    assert!(has(&p, CheckId::Redirected) && !has(&p, CheckId::RedirectChain));
}

#[test]
fn indexability_gates_apply() {
    // Noindex pages are not asked for a canonical, og tags or content depth.
    let mut p = clean();
    p.indexability = Indexability::Noindex;
    p.fields.canonical = None;
    p.fields.og = OgTags::default();
    p.fields.word_count = 10;
    let b = page_issues(&p);
    assert!(b.contains(CheckId::Noindex));
    for id in [
        CheckId::CanonicalMissing,
        CheckId::OgMissing,
        CheckId::ThinContent,
    ] {
        assert!(!b.contains(id), "{id:?} only applies to indexable pages");
    }
}

#[test]
fn hreflang_absent_is_not_an_issue_and_https_rules() {
    let mut p = clean();
    p.fields.hreflang.clear();
    assert!(!has(&p, CheckId::HreflangMissingSelf));

    let mut p = clean();
    p.url = u("http://e.com/a");
    p.fields.mixed_content = 3;
    assert!(has(&p, CheckId::NotHttps) && !has(&p, CheckId::MixedContent));

    let mut p = clean();
    p.url = u("http://e.com/a");
    p.status = 301;
    p.indexability = Indexability::Redirected;
    assert!(!has(&p, CheckId::NotHttps));
}

#[test]
fn slow_response_ignores_pages_with_no_response() {
    let mut p = clean();
    p.status = 0;
    p.response_ms = 30_000;
    p.error = Some(FetchFailure::Timeout);
    assert!(!has(&p, CheckId::SlowResponse));
}

#[test]
fn url_checks_read_the_path_not_the_query_or_the_escapes() {
    let at = |url: &str| {
        let mut p = clean();
        p.url = u(url);
        page_issues(&p)
    };
    // Upper case and underscores in the query are the site's business.
    let b = at("https://e.com/shoes?Sort=Name&page_size=20");
    assert!(!b.contains(CheckId::UrlUppercase) && !b.contains(CheckId::UrlUnderscores));
    // The hex digits of a percent escape are not letters of the path.
    assert!(!at("https://e.com/a%2Fb").contains(CheckId::UrlUppercase));
    // %20 in the query is not a space in the path.
    assert!(!at("https://e.com/a?q2=a%20b").contains(CheckId::UrlSpaces));
    // A date is not a repeated path, and neither is a folder that comes back later.
    assert!(!at("https://e.com/blog/2024/12/12/post").contains(CheckId::UrlRepeatedPath));
    assert!(!at("https://e.com/docs/api/docs").contains(CheckId::UrlRepeatedPath));
    assert!(at("https://e.com/a/b/a/b/").contains(CheckId::UrlRepeatedPath));
    // An internationalised host is the site's name, not the path.
    assert!(!at("https://bücher.example/a").contains(CheckId::UrlNonAscii));
}

#[test]
fn url_length_boundary() {
    let len = |n: usize| {
        let base = "https://e.com/";
        let mut p = clean();
        p.url = u(&format!("{base}{}", "a".repeat(n - base.len())));
        assert_eq!(p.url.as_str().len(), n);
        page_issues(&p).contains(CheckId::UrlTooLong)
    };
    assert!(!len(115));
    assert!(len(116));
}

#[test]
fn url_parameters_leave_the_handled_cases_alone() {
    let at = |url: &str, ix: Indexability| {
        let mut p = clean();
        p.url = u(url);
        p.indexability = ix;
        page_issues(&p)
    };
    use Indexability::{Canonicalised, Indexable, Noindex};
    // The home page without a query, and pagination, are fine.
    assert!(!at("https://e.com/", Indexable).contains(CheckId::UrlParameters));
    assert!(!at("https://e.com/blog?page=2", Indexable).contains(CheckId::UrlParameters));
    // A filter canonicalised to the clean page, or kept out of search, is handled.
    for ix in [Canonicalised, Noindex] {
        assert!(!at("https://e.com/a?color=red", ix).contains(CheckId::UrlParameters));
    }
    assert!(at("https://e.com/a?color=red&page=2", Indexable).contains(CheckId::UrlParameters));
    // Search and tracking parameters are their own checks, not this one too.
    let b = at("https://e.com/?q=shoes", Indexable);
    assert!(b.contains(CheckId::UrlInternalSearch) && !b.contains(CheckId::UrlParameters));
    let b = at("https://e.com/a?utm_source=x&gclid=1", Indexable);
    assert!(b.contains(CheckId::UrlTrackingParameters) && !b.contains(CheckId::UrlParameters));
}

#[test]
fn internal_search_only_counts_when_it_can_be_indexed() {
    let at = |url: &str, ix: Indexability| {
        let mut p = clean();
        p.url = u(url);
        p.indexability = ix;
        page_issues(&p).contains(CheckId::UrlInternalSearch)
    };
    assert!(at("https://e.com/search/shoes", Indexability::Indexable));
    assert!(at("https://e.com/search?type=all", Indexability::Indexable));
    // A search page set to noindex is what Google asks for.
    assert!(!at("https://e.com/?s=shoes", Indexability::Noindex));
    // The search form page itself, and a page about research, are not results.
    assert!(!at("https://e.com/search", Indexability::Indexable));
    assert!(!at("https://e.com/research/shoes", Indexability::Indexable));
}

#[test]
fn tracking_parameters_leave_the_start_address_alone() {
    let mut p = clean();
    p.url = u("https://e.com/?utm_source=newsletter");
    p.depth = Some(0);
    assert!(!has(&p, CheckId::UrlTrackingParameters));
    p.depth = Some(2);
    assert!(has(&p, CheckId::UrlTrackingParameters));
    p.depth = None; // only in the sitemap
    assert!(has(&p, CheckId::UrlTrackingParameters));
}

#[test]
fn security_and_markup_flags_only_count_on_answered_html_pages() {
    let all = PageFlags::from_bits(u32::MAX);
    let mut p = clean();
    p.fields.flags = all;
    p.status = 404;
    p.indexability = Indexability::ClientError;
    let b = page_issues(&p);
    for id in [
        CheckId::HstsMissing,
        CheckId::CspMissing,
        CheckId::InsecureForm,
        CheckId::TitleOutsideHead,
        CheckId::HeadingsOutOfOrder,
    ] {
        assert!(!b.contains(id), "{id:?} must not fire on a 404");
    }

    // A PDF has no markup to judge.
    let mut p = clean();
    p.fields.flags = all;
    p.content_type = Some("application/pdf".into());
    assert!(!has(&p, CheckId::CspMissing));

    // Browsers ignore HSTS over plain HTTP; `not_https` covers that page.
    let mut p = clean();
    p.url = u("http://e.com/a");
    p.fields.flags = PageFlags::NO_HSTS;
    assert!(!has(&p, CheckId::HstsMissing) && has(&p, CheckId::NotHttps));
}

#[test]
fn pixel_widths_follow_the_serp_preview() {
    use codoseo_core::serp::{DESCRIPTION_LIMIT_PX, TITLE_LIMIT_PX, description_px, title_px};
    // A normal title of healthy length fits.
    let mut p = clean();
    p.fields.title = Some("Blue running shoes for flat feet | Shoe Shop".into());
    assert!(title_px(p.fields.title.as_deref().unwrap()) <= TITLE_LIMIT_PX);
    assert!(!has(&p, CheckId::TitleTooWide));
    // 60 characters of capitals is wider than 60 characters of lower case: width, not length.
    p.fields.title = Some("THE COMPLETE GUIDE TO RUNNING SHOES FOR FLAT FEET IN WINTER!".into());
    assert_eq!(p.fields.title.as_deref().unwrap().chars().count(), 60);
    let b = page_issues(&p);
    assert!(b.contains(CheckId::TitleTooWide) && !b.contains(CheckId::TitleTooLong));

    let mut p = clean();
    let d = "A description of a sensible length that tells the reader what the page offers.";
    p.fields.meta_description = Some(d.into());
    assert!(description_px(d) <= DESCRIPTION_LIMIT_PX);
    assert!(!has(&p, CheckId::DescriptionTooWide));
    // No title or description: the missing checks say so, not the width ones.
    p.fields.title = None;
    p.fields.meta_description = None;
    let b = page_issues(&p);
    assert!(!b.contains(CheckId::TitleTooWide) && !b.contains(CheckId::DescriptionTooWide));
}

#[test]
fn heading_checks_leave_healthy_and_kept_out_pages_alone() {
    // A title that differs from the H1 is the common, good case.
    let mut p = clean();
    p.fields.title = Some("Blue running shoes | Shoe Shop".into());
    p.fields.h1 = vec!["Blue running shoes".into()];
    assert!(!has(&p, CheckId::TitleSameAsH1));
    // An empty H1 is `h1_missing`'s, not a match with the title.
    p.fields.h1 = vec![" ".into()];
    assert!(!has(&p, CheckId::TitleSameAsH1));

    let mut p = clean();
    p.fields.h1 = vec!["x".repeat(70)];
    p.fields.h2 = vec!["y".repeat(70)];
    let b = page_issues(&p);
    assert!(!b.contains(CheckId::H1TooLong) && !b.contains(CheckId::H2TooLong));

    // A page kept out of search is not asked for subheadings.
    let mut p = clean();
    p.fields.h2.clear();
    p.indexability = Indexability::Noindex;
    assert!(!has(&p, CheckId::H2Missing));
}

#[test]
fn every_new_check_is_a_notice() {
    for d in CHECKS
        .iter()
        .filter(|d| d.id.bit() >= CheckId::UrlUppercase.bit())
    {
        assert_eq!(d.severity, Severity::Notice, "{:?}", d.id);
    }
}

#[test]
fn rich_result_checks_judge_only_indexable_html_pages() {
    let flagged = |f: fn(&mut PageRecord)| {
        let mut p = clean();
        p.fields.structured.flags = StructuredFlags::from_bits(
            StructuredFlags::REQUIRED_MISSING.bits()
                | StructuredFlags::RECOMMENDED_MISSING.bits()
                | StructuredFlags::UNKNOWN_TYPE.bits(),
        );
        f(&mut p);
        (
            has(&p, CheckId::RichResultMissingRequired),
            has(&p, CheckId::RichResultMissingRecommended),
            has(&p, CheckId::SchemaTypeUnknown),
        )
    };
    assert_eq!(flagged(|_| {}), (true, true, true));
    // A noindex page can't show a rich result, but its markup is still wrong.
    assert_eq!(
        flagged(|p| p.indexability = Indexability::Noindex),
        (false, false, true)
    );
    // A page that didn't answer 200 with HTML is not judged at all.
    assert_eq!(
        flagged(|p| {
            p.status = 404;
            p.indexability = Indexability::ClientError;
        }),
        (false, false, false)
    );
    // No flags, nothing fires: a page recorded before structured data was read.
    let p = clean();
    for id in [
        CheckId::SchemaTypeUnknown,
        CheckId::SchemaPropertyUnknown,
        CheckId::RichResultMissingRequired,
        CheckId::RichResultMissingRecommended,
        CheckId::StructuredDataUnreadable,
    ] {
        assert!(!has(&p, id), "{id:?}");
    }
}

#[test]
fn wave_three_checks_hold_back_where_they_should() {
    // Snippet directives mean nothing on a page that is noindex anyway.
    let mut p = clean();
    p.fields.meta_robots = Some("noindex, nosnippet, noarchive, max-snippet:0".into());
    p.fields.flags = PageFlags::UNAVAILABLE_AFTER_PAST;
    p.indexability = Indexability::Noindex;
    for id in [
        CheckId::Nosnippet,
        CheckId::Noarchive,
        CheckId::MaxSnippetZero,
        CheckId::UnavailableAfterPast,
    ] {
        assert!(!has(&p, id), "{id:?}");
    }
    // A snippet limit that isn't 0, and directives for another bot, are fine.
    let mut p = clean();
    p.fields.meta_robots = Some("max-snippet:50, bingbot: noarchive, nofollow".into());
    assert!(!has(&p, CheckId::MaxSnippetZero) && !has(&p, CheckId::Noarchive));
    assert!(
        !has(&p, CheckId::NofollowPage),
        "the nofollow is scoped to bingbot"
    );
    // `none` is noindex and nofollow; the page is reported as nofollow (noindex is its own check).
    let mut p = clean();
    p.fields.meta_robots = Some("none".into());
    assert!(has(&p, CheckId::NofollowPage));
    // The same word twice, or a header that only adds, is no conflict.
    let mut p = clean();
    p.fields.meta_robots = Some("noindex".into());
    p.fields.x_robots_tag = Some("noindex, noarchive".into());
    assert!(!has(&p, CheckId::RobotsConflict));
    p.fields.x_robots_tag = Some("all".into());
    assert!(has(&p, CheckId::RobotsConflict));

    // The same code for the same URL twice is not a duplicate; x-default is enough once.
    let mut p = clean();
    p.fields.hreflang.push(("en".into(), p.url.clone()));
    assert!(!has(&p, CheckId::HreflangDuplicate));
    p.fields.hreflang = vec![
        ("en".into(), p.url.clone()),
        ("X-Default".into(), p.url.clone()),
    ];
    assert!(!has(&p, CheckId::HreflangXDefaultMissing));
    // No hreflang at all asks for no x-default.
    p.fields.hreflang.clear();
    assert!(!has(&p, CheckId::HreflangXDefaultMissing));

    // Social checks: indexable pages only, and og_incomplete leaves pages without a title or
    // image to og_missing.
    let mut p = clean();
    p.fields.flags = PageFlags::OG_INCOMPLETE.union(PageFlags::NO_TWITTER_CARD);
    p.indexability = Indexability::Canonicalised;
    assert!(!has(&p, CheckId::OgIncomplete) && !has(&p, CheckId::TwitterCardMissing));
    let mut p = clean();
    p.fields.flags = PageFlags::OG_INCOMPLETE;
    p.fields.og.image = None;
    assert!(has(&p, CheckId::OgMissing) && !has(&p, CheckId::OgIncomplete));
}
