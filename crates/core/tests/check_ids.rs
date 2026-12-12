use std::collections::HashSet;

use codoseo_core::check::{CheckId, IssueBits};

#[test]
fn check_ids_are_dense_unique_and_fit_issue_bits() {
    let bits: Vec<u8> = CheckId::ALL.iter().map(|c| c.bit()).collect();
    assert_eq!(bits, (0..137).collect::<Vec<u8>>());
    for c in CheckId::ALL {
        assert_eq!(CheckId::from_bit(c.bit()), Some(c));
    }
    assert_eq!(CheckId::from_bit(137), None);
    assert!(
        CheckId::ALL
            .iter()
            .all(|c| usize::from(c.bit()) < IssueBits::BITS)
    );
    const { assert!(IssueBits::BITS >= 256) };
    let slugs: HashSet<_> = CheckId::ALL.iter().map(|c| c.slug()).collect();
    assert_eq!(slugs.len(), 137);
    assert_eq!(
        serde_json::to_string(&CheckId::TitleMissing).unwrap(),
        "\"title_missing\""
    );
    assert_eq!(CheckId::TitleMissing.slug(), "title_missing");
}

#[test]
fn slug_matches_serde_name_for_every_check() {
    for c in CheckId::ALL {
        let json = serde_json::to_string(&c).unwrap();
        assert_eq!(json, format!("\"{}\"", c.slug()));
        assert_eq!(serde_json::from_str::<CheckId>(&json).unwrap(), c);
    }
}

/// The persisted bit of every check. Never edit an existing row; new checks are appended.
const PINNED: [(&str, u8); 137] = [
    ("http_4xx", 0),
    ("http_5xx", 1),
    ("fetch_failed", 2),
    ("redirect_loop", 3),
    ("redirected", 4),
    ("redirect_chain", 5),
    ("noindex", 6),
    ("canonicalised", 7),
    ("canonical_missing", 8),
    ("blocked_by_robots", 9),
    ("canonical_to_non_200", 10),
    ("robots_blocks_site", 11),
    ("title_missing", 12),
    ("title_too_long", 13),
    ("title_too_short", 14),
    ("title_multiple", 15),
    ("title_duplicate", 16),
    ("description_missing", 17),
    ("description_too_long", 18),
    ("description_too_short", 19),
    ("description_duplicate", 20),
    ("h1_missing", 21),
    ("h1_multiple", 22),
    ("h1_duplicate", 23),
    ("thin_content", 24),
    ("content_duplicate", 25),
    ("images_missing_alt", 26),
    ("links_to_broken", 27),
    ("links_to_redirect", 28),
    ("orphan", 29),
    ("no_internal_outlinks", 30),
    ("nofollow_internal_links", 31),
    ("deep_page", 32),
    ("sitemap_non_200", 33),
    ("sitemap_noindex", 34),
    ("sitemap_canonicalised", 35),
    ("not_in_sitemap", 36),
    ("sitemap_missing", 37),
    ("mixed_content", 38),
    ("not_https", 39),
    ("slow_response", 40),
    ("og_missing", 41),
    ("jsonld_invalid", 42),
    ("hreflang_missing_self", 43),
    ("policy_address", 44),
    ("policy_index_mismatch", 45),
    ("policy_keep_out_partial", 46),
    ("policy_param_canonical", 47),
    ("must_work_failed", 48),
    ("links_to_broken_external", 49),
    ("broken_images", 50),
    ("broken_resources", 51),
    ("home_variant_broken", 52),
    ("hreflang_invalid_code", 53),
    ("hreflang_to_broken", 54),
    ("hreflang_no_return", 55),
    ("url_uppercase", 56),
    ("url_underscores", 57),
    ("url_spaces", 58),
    ("url_non_ascii", 59),
    ("url_repeated_slashes", 60),
    ("url_repeated_path", 61),
    ("url_too_long", 62),
    ("url_parameters", 63),
    ("url_internal_search", 64),
    ("url_tracking_parameters", 65),
    ("hsts_missing", 66),
    ("csp_missing", 67),
    ("content_type_options_missing", 68),
    ("frame_options_missing", 69),
    ("referrer_policy_missing", 70),
    ("insecure_form", 71),
    ("unsafe_cross_origin_links", 72),
    ("protocol_relative_urls", 73),
    ("title_too_wide", 74),
    ("description_too_wide", 75),
    ("title_same_as_h1", 76),
    ("description_multiple", 77),
    ("title_outside_head", 78),
    ("description_outside_head", 79),
    ("h1_too_long", 80),
    ("h2_missing", 81),
    ("h2_duplicate", 82),
    ("h2_too_long", 83),
    ("headings_out_of_order", 84),
    ("schema_type_unknown", 85),
    ("schema_property_unknown", 86),
    ("rich_result_missing_required", 87),
    ("rich_result_missing_recommended", 88),
    ("structured_data_unreadable", 89),
    ("canonical_multiple", 90),
    ("canonical_conflicting", 91),
    ("canonical_relative", 92),
    ("canonical_fragment", 93),
    ("canonical_outside_head", 94),
    ("canonical_header_mismatch", 95),
    ("canonical_chain", 96),
    ("hreflang_x_default_missing", 97),
    ("hreflang_duplicate", 98),
    ("hreflang_lang_mismatch", 99),
    ("hreflang_return_code_mismatch", 100),
    ("pagination_multiple", 101),
    ("pagination_to_broken", 102),
    ("pagination_canonical_to_first", 103),
    ("og_incomplete", 104),
    ("og_url_mismatch", 105),
    ("og_duplicate", 106),
    ("twitter_card_missing", 107),
    ("twitter_card_invalid", 108),
    ("og_image_insecure", 109),
    ("nofollow_page", 110),
    ("noarchive", 111),
    ("nosnippet", 112),
    ("max_snippet_zero", 113),
    ("unavailable_after_past", 114),
    ("meta_refresh", 115),
    ("meta_refresh_redirect", 116),
    ("robots_meta_outside_head", 117),
    ("robots_conflict", 118),
    ("render_title_changed", 119),
    ("render_h1_changed", 120),
    ("render_canonical_changed", 121),
    ("render_robots_changed", 122),
    ("render_content_js_only", 123),
    ("render_links_js_only", 124),
    ("render_empty_shell", 125),
    ("render_resources_blocked", 126),
    ("near_duplicate", 127),
    ("a11y_lang_missing", 128),
    ("a11y_zoom_disabled", 129),
    ("a11y_field_unlabelled", 130),
    ("a11y_link_unnamed", 131),
    ("a11y_button_unnamed", 132),
    ("a11y_iframe_untitled", 133),
    ("a11y_duplicate_id_ref", 134),
    ("a11y_tabindex_positive", 135),
    ("a11y_role_invalid", 136),
];

#[test]
fn every_slug_keeps_its_persisted_bit() {
    let actual: Vec<(&str, u8)> = CheckId::ALL.iter().map(|c| (c.slug(), c.bit())).collect();
    assert_eq!(actual, PINNED);
}

#[test]
fn stable_values_never_move() {
    assert_eq!(CheckId::Http4xx as u8, 0);
    assert_eq!(CheckId::RobotsBlocksSite as u8, 11);
    assert_eq!(CheckId::LinksToBroken as u8, 27);
    assert_eq!(CheckId::HreflangMissingSelf as u8, 43);
    assert_eq!(CheckId::PolicyAddress as u8, 44);
    assert_eq!(CheckId::MustWorkFailed as u8, 48);
    assert_eq!(CheckId::BrokenResources as u8, 51);
    assert_eq!(CheckId::HomeVariantBroken as u8, 52);
    // The first check past the first 64-bit word of `IssueBits`.
    assert_eq!(CheckId::UrlInternalSearch as u8, 64);
    assert_eq!(CheckId::HeadingsOutOfOrder as u8, 84);
    assert_eq!(CheckId::StructuredDataUnreadable as u8, 89);
    assert_eq!(CheckId::CanonicalMultiple as u8, 90);
    assert_eq!(CheckId::OgIncomplete as u8, 104);
    assert_eq!(CheckId::RobotsConflict as u8, 118);
    assert_eq!(CheckId::RenderTitleChanged as u8, 119);
    assert_eq!(CheckId::RenderResourcesBlocked as u8, 126);
    assert_eq!(CheckId::NearDuplicate as u8, 127);
    // The first check past the second 64-bit word.
    assert_eq!(CheckId::A11yLangMissing as u8, 128);
    assert_eq!(CheckId::A11yRoleInvalid as u8, 136);
}

#[test]
fn a_crawl_ran_the_checks_up_to_the_one_it_recorded() {
    assert_eq!(CheckId::LAST, CheckId::A11yRoleInvalid);
    // Crawls stored before the ID was recorded ran the checks up to `hreflang_no_return`.
    assert!(CheckId::HreflangNoReturn.ran_by(None));
    assert!(!CheckId::UrlUppercase.ran_by(None));
    assert!(CheckId::UrlUppercase.ran_by(Some(CheckId::LAST.bit())));
    assert!(!CheckId::HeadingsOutOfOrder.ran_by(Some(CheckId::UrlUppercase.bit())));
    assert!(CheckId::Http4xx.ran_by(Some(0)));
    // A crawl from before the structured data checks did not run them: they are new to it.
    let before = Some(CheckId::HeadingsOutOfOrder.bit());
    for id in [
        CheckId::SchemaTypeUnknown,
        CheckId::SchemaPropertyUnknown,
        CheckId::RichResultMissingRequired,
        CheckId::RichResultMissingRecommended,
        CheckId::StructuredDataUnreadable,
    ] {
        assert!(!id.ran_by(before) && !id.ran_by(None), "{id:?}");
        assert!(id.ran_by(Some(CheckId::LAST.bit())));
    }
    assert!(CheckId::JsonldInvalid.ran_by(before));
    // Nor did one from before the canonical, hreflang, pagination, social and directive checks.
    let before = Some(CheckId::StructuredDataUnreadable.bit());
    for id in CheckId::ALL
        .into_iter()
        .filter(|c| c.bit() >= 90 && !c.is_render())
    {
        assert!(!id.ran_by(before) && !id.ran_by(None), "{id:?}");
        assert!(id.ran_by(Some(CheckId::LAST.bit())));
    }
    // A crawl that recorded `robots_conflict` (before near duplicates) did not look for them.
    assert!(!CheckId::NearDuplicate.ran_by(Some(CheckId::RobotsConflict.bit())));
    assert!(CheckId::NearDuplicate.ran_by(Some(CheckId::LAST.bit())));
    // Nor did one that recorded `near_duplicate` run the accessibility checks.
    for id in CheckId::ACCESSIBILITY {
        assert!(!id.ran_by(Some(CheckId::NearDuplicate.bit())), "{id:?}");
        assert!(id.ran_by(Some(CheckId::LAST.bit())));
    }
}

#[test]
fn the_accessibility_checks_are_a_group_outside_seo() {
    let bits: Vec<u8> = CheckId::ACCESSIBILITY.iter().map(|c| c.bit()).collect();
    assert_eq!(bits, (128..137).collect::<Vec<u8>>());
    for id in CheckId::ALL {
        assert_eq!(
            id.is_accessibility(),
            id.slug().starts_with("a11y_"),
            "{id:?}"
        );
        assert_eq!(id.is_seo(), !id.is_accessibility() && !id.is_render());
    }
    assert!(CheckId::ImagesMissingAlt.is_seo());
}

#[test]
fn issue_bits_by_check() {
    let mut b = IssueBits::default();
    b.insert(CheckId::Orphan);
    assert!(b.contains(CheckId::Orphan) && !b.contains(CheckId::Noindex));
    assert_eq!(b.words(), [1 << 29, 0, 0, 0]);
}

#[test]
fn the_render_checks_are_a_group_a_crawl_never_runs() {
    let render: Vec<u8> = CheckId::RENDER.iter().map(|c| c.bit()).collect();
    assert_eq!(render, (119..127).collect::<Vec<u8>>());
    assert!(
        CheckId::RENDER
            .iter()
            .all(|c| c.is_render() && !c.is_policy())
    );
    assert!(!CheckId::RobotsConflict.is_render());
    // A crawl records the same highest check as before the render checks existed.
    assert!(!CheckId::LAST.is_render());
}
