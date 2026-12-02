use std::collections::HashSet;

use codoseo_core::check::{CheckId, IssueBits};

#[test]
fn check_ids_are_dense_unique_and_fit_issue_bits() {
    let bits: Vec<u8> = CheckId::ALL.iter().map(|c| c.bit()).collect();
    assert_eq!(bits, (0..56).collect::<Vec<u8>>());
    for c in CheckId::ALL {
        assert_eq!(CheckId::from_bit(c.bit()), Some(c));
    }
    assert_eq!(CheckId::from_bit(56), None);
    assert!(
        CheckId::ALL
            .iter()
            .all(|c| usize::from(c.bit()) < IssueBits::BITS)
    );
    const { assert!(IssueBits::BITS >= 256) };
    let slugs: HashSet<_> = CheckId::ALL.iter().map(|c| c.slug()).collect();
    assert_eq!(slugs.len(), 56);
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
const PINNED: [(&str, u8); 56] = [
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
}

#[test]
fn issue_bits_by_check() {
    let mut b = IssueBits::default();
    b.insert(CheckId::Orphan);
    assert!(b.contains(CheckId::Orphan) && !b.contains(CheckId::Noindex));
    assert_eq!(b.words(), [1 << 29, 0, 0, 0]);
}
