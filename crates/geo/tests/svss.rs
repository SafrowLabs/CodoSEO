//! Every check's SVSS score, and the published table in `docs/svss-scores.md`.

use std::path::Path;

use codoseo_checks::def;
use codoseo_core::check::CheckId;
use codoseo_core::svss::Band;
use codoseo_geo::score::GeoCheck;

/// Each check's score in tenths, as the reviewed SVSS 1.0 ratings give it. A change here is a
/// change to the published scores: update `docs/svss-scores.md` with it.
const SEO: &[(CheckId, u8)] = &[
    (CheckId::Http4xx, 68),
    (CheckId::Http5xx, 98),
    (CheckId::FetchFailed, 88),
    (CheckId::RedirectLoop, 98),
    (CheckId::Redirected, 7),
    (CheckId::RedirectChain, 32),
    (CheckId::Noindex, 30),
    (CheckId::Canonicalised, 13),
    (CheckId::CanonicalMissing, 14),
    (CheckId::BlockedByRobots, 64),
    (CheckId::CanonicalToNon200, 45),
    (CheckId::RobotsBlocksSite, 97),
    (CheckId::TitleMissing, 70),
    (CheckId::TitleTooLong, 7),
    (CheckId::TitleTooShort, 11),
    (CheckId::TitleMultiple, 14),
    (CheckId::TitleDuplicate, 51),
    (CheckId::DescriptionMissing, 24),
    (CheckId::DescriptionTooLong, 7),
    (CheckId::DescriptionTooShort, 7),
    (CheckId::DescriptionDuplicate, 10),
    (CheckId::H1Missing, 25),
    (CheckId::H1Multiple, 4),
    (CheckId::H1Duplicate, 11),
    (CheckId::ThinContent, 14),
    (CheckId::ContentDuplicate, 58),
    (CheckId::ImagesMissingAlt, 35),
    (CheckId::LinksToBroken, 38),
    (CheckId::LinksToRedirect, 9),
    (CheckId::Orphan, 54),
    (CheckId::NoInternalOutlinks, 14),
    (CheckId::NofollowInternalLinks, 22),
    (CheckId::DeepPage, 15),
    (CheckId::SitemapNon200, 35),
    (CheckId::SitemapNoindex, 42),
    (CheckId::SitemapCanonicalised, 30),
    (CheckId::NotInSitemap, 7),
    (CheckId::SitemapMissing, 24),
    (CheckId::MixedContent, 35),
    (CheckId::NotHttps, 45),
    (CheckId::SlowResponse, 32),
    (CheckId::OgMissing, 10),
    (CheckId::JsonldInvalid, 35),
    (CheckId::HreflangMissingSelf, 35),
    (CheckId::PolicyAddress, 41),
    (CheckId::PolicyIndexMismatch, 72),
    (CheckId::PolicyKeepOutPartial, 15),
    (CheckId::PolicyParamCanonical, 38),
    (CheckId::MustWorkFailed, 97),
    (CheckId::LinksToBrokenExternal, 7),
    (CheckId::BrokenImages, 45),
    (CheckId::BrokenResources, 45),
    (CheckId::HomeVariantBroken, 62),
    (CheckId::HreflangInvalidCode, 35),
    (CheckId::HreflangToBroken, 42),
    (CheckId::HreflangNoReturn, 35),
    (CheckId::UrlUppercase, 7),
    (CheckId::UrlUnderscores, 15),
    (CheckId::UrlSpaces, 18),
    (CheckId::UrlNonAscii, 7),
    (CheckId::UrlRepeatedSlashes, 7),
    (CheckId::UrlRepeatedPath, 32),
    (CheckId::UrlTooLong, 7),
    (CheckId::UrlParameters, 27),
    (CheckId::UrlInternalSearch, 58),
    (CheckId::UrlTrackingParameters, 38),
    (CheckId::HstsMissing, 0),
    (CheckId::CspMissing, 0),
    (CheckId::ContentTypeOptionsMissing, 0),
    (CheckId::FrameOptionsMissing, 0),
    (CheckId::ReferrerPolicyMissing, 0),
    (CheckId::InsecureForm, 35),
    (CheckId::UnsafeCrossOriginLinks, 0),
    (CheckId::ProtocolRelativeUrls, 7),
    (CheckId::TitleTooWide, 9),
    (CheckId::DescriptionTooWide, 9),
    (CheckId::TitleSameAsH1, 4),
    (CheckId::DescriptionMultiple, 9),
    (CheckId::TitleOutsideHead, 51),
    (CheckId::DescriptionOutsideHead, 10),
    (CheckId::H1TooLong, 7),
    (CheckId::H2Missing, 8),
    (CheckId::H2Duplicate, 11),
    (CheckId::H2TooLong, 7),
    (CheckId::HeadingsOutOfOrder, 7),
    (CheckId::SchemaTypeUnknown, 9),
    (CheckId::SchemaPropertyUnknown, 7),
    (CheckId::RichResultMissingRequired, 35),
    (CheckId::RichResultMissingRecommended, 10),
    (CheckId::StructuredDataUnreadable, 22),
    (CheckId::CanonicalMultiple, 35),
    (CheckId::CanonicalConflicting, 35),
    (CheckId::CanonicalRelative, 10),
    (CheckId::CanonicalFragment, 32),
    (CheckId::CanonicalOutsideHead, 35),
    (CheckId::CanonicalHeaderMismatch, 35),
    (CheckId::CanonicalChain, 38),
    (CheckId::HreflangXDefaultMissing, 7),
    (CheckId::HreflangDuplicate, 35),
    (CheckId::HreflangLangMismatch, 8),
    (CheckId::HreflangReturnCodeMismatch, 32),
    (CheckId::PaginationMultiple, 7),
    (CheckId::PaginationToBroken, 7),
    (CheckId::PaginationCanonicalToFirst, 58),
    (CheckId::OgIncomplete, 7),
    (CheckId::OgUrlMismatch, 7),
    (CheckId::OgDuplicate, 7),
    (CheckId::TwitterCardMissing, 5),
    (CheckId::TwitterCardInvalid, 9),
    (CheckId::OgImageInsecure, 9),
    (CheckId::NofollowPage, 9),
    (CheckId::Noarchive, 11),
    (CheckId::Nosnippet, 57),
    (CheckId::MaxSnippetZero, 57),
    (CheckId::UnavailableAfterPast, 56),
    (CheckId::MetaRefresh, 23),
    (CheckId::MetaRefreshRedirect, 32),
    (CheckId::RobotsMetaOutsideHead, 35),
    (CheckId::RobotsConflict, 35),
    (CheckId::RenderTitleChanged, 10),
    (CheckId::RenderH1Changed, 8),
    (CheckId::RenderCanonicalChanged, 35),
    (CheckId::RenderRobotsChanged, 56),
    (CheckId::RenderContentJsOnly, 45),
    (CheckId::RenderLinksJsOnly, 45),
    (CheckId::RenderEmptyShell, 73),
    (CheckId::RenderResourcesBlocked, 45),
    (CheckId::NearDuplicate, 25),
    (CheckId::A11yLangMissing, 7),
    (CheckId::A11yZoomDisabled, 9),
    (CheckId::A11yFieldUnlabelled, 7),
    (CheckId::A11yLinkUnnamed, 24),
    (CheckId::A11yButtonUnnamed, 7),
    (CheckId::A11yIframeUntitled, 7),
    (CheckId::A11yDuplicateIdRef, 7),
    (CheckId::A11yTabindexPositive, 7),
    (CheckId::A11yRoleInvalid, 7),
];

const GEO: &[(&str, u8)] = &[
    ("robots_unavailable", 97),
    ("bots_blocked", 70),
    ("bots_not_blocked", 14),
    ("answers_restricted", 52),
    ("fetch_blocked", 79),
    ("content_missing", 68),
    ("jsonld_invalid", 35),
    ("title_missing", 70),
    ("description_missing", 24),
    ("sitemap", 35),
    ("llms_txt", 8),
    ("content_signals", 8),
    ("markdown_negotiation", 8),
];

#[test]
fn every_check_scores_as_rated() {
    assert_eq!(SEO.len(), CheckId::ALL.len(), "every check is rated");
    for &(id, want) in SEO {
        assert_eq!(def(id).svss.score().tenths(), want, "{}", id.slug());
    }
    assert_eq!(GEO.len(), GeoCheck::ALL.len());
    for c in GeoCheck::ALL {
        let want = GEO.iter().find(|g| g.0 == c.slug()).expect("rated").1;
        assert_eq!(c.svss().score().tenths(), want, "{}", c.slug());
    }
}

#[test]
fn only_issues_that_keep_pages_out_are_critical() {
    let critical: Vec<&str> = CheckId::ALL
        .iter()
        .filter(|&&id| def(id).svss.score().band() == Band::Critical)
        .map(|id| id.slug())
        .collect();
    assert_eq!(
        critical,
        [
            "http_5xx",
            "redirect_loop",
            "robots_blocks_site",
            "must_work_failed"
        ]
    );
}

/// What a GEO check is about, for the table.
fn geo_title(c: GeoCheck) -> &'static str {
    match c {
        GeoCheck::RobotsUnavailable => "robots.txt cannot be read",
        GeoCheck::BotsBlocked => "AI search bots the owner wants are blocked",
        GeoCheck::BotsNotBlocked => "Bots the owner wants kept out still get in",
        GeoCheck::AnswersRestricted => "Page markup takes pages out of AI answers",
        GeoCheck::FetchBlocked => "A fetch as an AI bot is blocked, challenged or diverted",
        GeoCheck::ContentMissing => "Important pages are empty without JavaScript",
        GeoCheck::JsonldInvalid => "JSON-LD does not parse (as the SEO check)",
        GeoCheck::TitleMissing => "Title is missing (as the SEO check)",
        GeoCheck::DescriptionMissing => "Meta description is missing (as the SEO check)",
        GeoCheck::Sitemap => "No sitemap, or sitemap URLs that don't answer 200",
        GeoCheck::LlmsTxt => "No llms.txt",
        GeoCheck::ContentSignals => "No Content-Signal line in robots.txt",
        GeoCheck::MarkdownNegotiation => "Home page has no Markdown version",
    }
}

fn table() -> String {
    let mut rows: Vec<(u8, &str, String, String, String)> = CheckId::ALL
        .iter()
        .map(|&id| {
            let d = def(id);
            let area = if id.is_accessibility() { "A11y" } else { "SEO" };
            (
                d.svss.score().tenths(),
                area,
                d.title.to_owned(),
                id.slug().to_owned(),
                d.svss.to_string(),
            )
        })
        .chain(GeoCheck::ALL.iter().map(|&c| {
            let v = c.svss();
            (
                v.score().tenths(),
                "GEO",
                geo_title(c).to_owned(),
                c.slug().to_owned(),
                v.to_string(),
            )
        }))
        .collect();
    rows.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(b.1)).then(a.3.cmp(&b.3)));
    let mut out = String::from(
        "# SVSS 1.0 scores\n\n\
         Every CodoSEO check with its SVSS base score, most severe first. The spec is \
         [svss.md](svss.md). This file is generated: run \
         `SVSS_BLESS=1 cargo test -p codoseo-geo --test svss` after changing a vector.\n\n\
         | Score | Band | Area | Check | ID | Vector |\n\
         |---|---|---|---|---|---|\n",
    );
    for (t, area, title, slug, vector) in rows {
        let s = codoseo_core::svss::Vector::of(vector.trim_start_matches("SVSS:1.0/")).score();
        debug_assert_eq!(s.tenths(), t);
        out.push_str(&format!(
            "| {s} | {} | {area} | {} | `{slug}` | `{vector}` |\n",
            s.band().label(),
            title.replace('|', "\\|"),
        ));
    }
    out
}

#[test]
fn the_published_table_matches_the_registry() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/svss-scores.md");
    let want = table();
    if std::env::var_os("SVSS_BLESS").is_some() {
        std::fs::write(&path, &want).unwrap();
    }
    let have = std::fs::read_to_string(&path).unwrap_or_default();
    assert!(
        have == want,
        "docs/svss-scores.md is out of date: run SVSS_BLESS=1 cargo test -p codoseo-geo --test svss"
    );
}
