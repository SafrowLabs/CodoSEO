//! Check IDs, severity and the per-page issue bitmask. The check metadata (title, severity,
//! category) lives in the checks crate.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Critical,
    Warning,
    Notice,
}

impl Severity {
    /// The severity named by its lowercase slug (`critical`, `warning`, `notice`), as it is
    /// written in URLs, filters and the API.
    pub fn from_slug(slug: &str) -> Option<Severity> {
        match slug {
            "critical" => Some(Severity::Critical),
            "warning" => Some(Severity::Warning),
            "notice" => Some(Severity::Notice),
            _ => None,
        }
    }
}

/// The checks a page fails: one bit per check, numbered by [`CheckId::bit`]. Bit numbers are
/// never reused. A fixed set of [`IssueBits::WORDS`] 64-bit words, so it holds
/// [`IssueBits::BITS`] checks (every `u8` bit number) without allocating.
///
/// Stored as one `BIGINT` column per word (`pages.issues` is word 0, bits 0 to 63). In JSON it
/// is the plain number of word 0 while no higher bit is set, exactly as it was written when the
/// set was a single `u64`; with a higher bit set it is an array of words, low word first. Both
/// forms read back.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct IssueBits([u64; IssueBits::WORDS]);

macro_rules! check_ids {
    ($($variant:ident = $id:literal => $slug:literal,)+) => {
        /// Every check, with its stable ID. The value is the bit in `IssueBits` and is never
        /// reused; new checks are appended with the next number. The slug is the serde name.
        #[repr(u8)]
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        pub enum CheckId {
            $(
                #[serde(rename = $slug)]
                $variant = $id,
            )+
        }

        impl CheckId {
            /// All checks in ID order.
            pub const ALL: [CheckId; { [$($slug),+].len() }] = [$(CheckId::$variant),+];

            /// Stable name, the same as the serde name.
            pub fn slug(self) -> &'static str {
                match self {
                    $(CheckId::$variant => $slug,)+
                }
            }
        }
    };
}

check_ids! {
    Http4xx = 0 => "http_4xx",
    Http5xx = 1 => "http_5xx",
    FetchFailed = 2 => "fetch_failed",
    RedirectLoop = 3 => "redirect_loop",
    Redirected = 4 => "redirected",
    RedirectChain = 5 => "redirect_chain",
    Noindex = 6 => "noindex",
    Canonicalised = 7 => "canonicalised",
    CanonicalMissing = 8 => "canonical_missing",
    BlockedByRobots = 9 => "blocked_by_robots",
    CanonicalToNon200 = 10 => "canonical_to_non_200",
    RobotsBlocksSite = 11 => "robots_blocks_site",
    TitleMissing = 12 => "title_missing",
    TitleTooLong = 13 => "title_too_long",
    TitleTooShort = 14 => "title_too_short",
    TitleMultiple = 15 => "title_multiple",
    TitleDuplicate = 16 => "title_duplicate",
    DescriptionMissing = 17 => "description_missing",
    DescriptionTooLong = 18 => "description_too_long",
    DescriptionTooShort = 19 => "description_too_short",
    DescriptionDuplicate = 20 => "description_duplicate",
    H1Missing = 21 => "h1_missing",
    H1Multiple = 22 => "h1_multiple",
    H1Duplicate = 23 => "h1_duplicate",
    ThinContent = 24 => "thin_content",
    ContentDuplicate = 25 => "content_duplicate",
    ImagesMissingAlt = 26 => "images_missing_alt",
    LinksToBroken = 27 => "links_to_broken",
    LinksToRedirect = 28 => "links_to_redirect",
    Orphan = 29 => "orphan",
    NoInternalOutlinks = 30 => "no_internal_outlinks",
    NofollowInternalLinks = 31 => "nofollow_internal_links",
    DeepPage = 32 => "deep_page",
    SitemapNon200 = 33 => "sitemap_non_200",
    SitemapNoindex = 34 => "sitemap_noindex",
    SitemapCanonicalised = 35 => "sitemap_canonicalised",
    NotInSitemap = 36 => "not_in_sitemap",
    SitemapMissing = 37 => "sitemap_missing",
    MixedContent = 38 => "mixed_content",
    NotHttps = 39 => "not_https",
    SlowResponse = 40 => "slow_response",
    OgMissing = 41 => "og_missing",
    JsonldInvalid = 42 => "jsonld_invalid",
    HreflangMissingSelf = 43 => "hreflang_missing_self",
    PolicyAddress = 44 => "policy_address",
    PolicyIndexMismatch = 45 => "policy_index_mismatch",
    PolicyKeepOutPartial = 46 => "policy_keep_out_partial",
    PolicyParamCanonical = 47 => "policy_param_canonical",
    MustWorkFailed = 48 => "must_work_failed",
    LinksToBrokenExternal = 49 => "links_to_broken_external",
    BrokenImages = 50 => "broken_images",
    BrokenResources = 51 => "broken_resources",
    HomeVariantBroken = 52 => "home_variant_broken",
    HreflangInvalidCode = 53 => "hreflang_invalid_code",
    HreflangToBroken = 54 => "hreflang_to_broken",
    HreflangNoReturn = 55 => "hreflang_no_return",
    UrlUppercase = 56 => "url_uppercase",
    UrlUnderscores = 57 => "url_underscores",
    UrlSpaces = 58 => "url_spaces",
    UrlNonAscii = 59 => "url_non_ascii",
    UrlRepeatedSlashes = 60 => "url_repeated_slashes",
    UrlRepeatedPath = 61 => "url_repeated_path",
    UrlTooLong = 62 => "url_too_long",
    UrlParameters = 63 => "url_parameters",
    UrlInternalSearch = 64 => "url_internal_search",
    UrlTrackingParameters = 65 => "url_tracking_parameters",
    HstsMissing = 66 => "hsts_missing",
    CspMissing = 67 => "csp_missing",
    ContentTypeOptionsMissing = 68 => "content_type_options_missing",
    FrameOptionsMissing = 69 => "frame_options_missing",
    ReferrerPolicyMissing = 70 => "referrer_policy_missing",
    InsecureForm = 71 => "insecure_form",
    UnsafeCrossOriginLinks = 72 => "unsafe_cross_origin_links",
    ProtocolRelativeUrls = 73 => "protocol_relative_urls",
    TitleTooWide = 74 => "title_too_wide",
    DescriptionTooWide = 75 => "description_too_wide",
    TitleSameAsH1 = 76 => "title_same_as_h1",
    DescriptionMultiple = 77 => "description_multiple",
    TitleOutsideHead = 78 => "title_outside_head",
    DescriptionOutsideHead = 79 => "description_outside_head",
    H1TooLong = 80 => "h1_too_long",
    H2Missing = 81 => "h2_missing",
    H2Duplicate = 82 => "h2_duplicate",
    H2TooLong = 83 => "h2_too_long",
    HeadingsOutOfOrder = 84 => "headings_out_of_order",
    SchemaTypeUnknown = 85 => "schema_type_unknown",
    SchemaPropertyUnknown = 86 => "schema_property_unknown",
    RichResultMissingRequired = 87 => "rich_result_missing_required",
    RichResultMissingRecommended = 88 => "rich_result_missing_recommended",
    StructuredDataUnreadable = 89 => "structured_data_unreadable",
    CanonicalMultiple = 90 => "canonical_multiple",
    CanonicalConflicting = 91 => "canonical_conflicting",
    CanonicalRelative = 92 => "canonical_relative",
    CanonicalFragment = 93 => "canonical_fragment",
    CanonicalOutsideHead = 94 => "canonical_outside_head",
    CanonicalHeaderMismatch = 95 => "canonical_header_mismatch",
    CanonicalChain = 96 => "canonical_chain",
    HreflangXDefaultMissing = 97 => "hreflang_x_default_missing",
    HreflangDuplicate = 98 => "hreflang_duplicate",
    HreflangLangMismatch = 99 => "hreflang_lang_mismatch",
    HreflangReturnCodeMismatch = 100 => "hreflang_return_code_mismatch",
    PaginationMultiple = 101 => "pagination_multiple",
    PaginationToBroken = 102 => "pagination_to_broken",
    PaginationCanonicalToFirst = 103 => "pagination_canonical_to_first",
    OgIncomplete = 104 => "og_incomplete",
    OgUrlMismatch = 105 => "og_url_mismatch",
    OgDuplicate = 106 => "og_duplicate",
    TwitterCardMissing = 107 => "twitter_card_missing",
    TwitterCardInvalid = 108 => "twitter_card_invalid",
    OgImageInsecure = 109 => "og_image_insecure",
    NofollowPage = 110 => "nofollow_page",
    Noarchive = 111 => "noarchive",
    Nosnippet = 112 => "nosnippet",
    MaxSnippetZero = 113 => "max_snippet_zero",
    UnavailableAfterPast = 114 => "unavailable_after_past",
    MetaRefresh = 115 => "meta_refresh",
    MetaRefreshRedirect = 116 => "meta_refresh_redirect",
    RobotsMetaOutsideHead = 117 => "robots_meta_outside_head",
    RobotsConflict = 118 => "robots_conflict",
    RenderTitleChanged = 119 => "render_title_changed",
    RenderH1Changed = 120 => "render_h1_changed",
    RenderCanonicalChanged = 121 => "render_canonical_changed",
    RenderRobotsChanged = 122 => "render_robots_changed",
    RenderContentJsOnly = 123 => "render_content_js_only",
    RenderLinksJsOnly = 124 => "render_links_js_only",
    RenderEmptyShell = 125 => "render_empty_shell",
    RenderResourcesBlocked = 126 => "render_resources_blocked",
    NearDuplicate = 127 => "near_duplicate",
    A11yLangMissing = 128 => "a11y_lang_missing",
    A11yZoomDisabled = 129 => "a11y_zoom_disabled",
    A11yFieldUnlabelled = 130 => "a11y_field_unlabelled",
    A11yLinkUnnamed = 131 => "a11y_link_unnamed",
    A11yButtonUnnamed = 132 => "a11y_button_unnamed",
    A11yIframeUntitled = 133 => "a11y_iframe_untitled",
    A11yDuplicateIdRef = 134 => "a11y_duplicate_id_ref",
    A11yTabindexPositive = 135 => "a11y_tabindex_positive",
    A11yRoleInvalid = 136 => "a11y_role_invalid",
}

// IDs are unique, below `IssueBits::BITS` (256: every `u8`, the most `#[repr(u8)]` allows), and
// `ALL` lists them in ascending order. Each ID is written out in the table above, so moving or
// renumbering a variant is a visible edit that the pinned table in tests/check_ids.rs catches.
const _: () = {
    let mut i = 0;
    while i < CheckId::ALL.len() {
        assert!(
            (CheckId::ALL[i] as usize) < IssueBits::BITS,
            "check ID does not fit in IssueBits"
        );
        if i > 0 {
            assert!(
                (CheckId::ALL[i - 1] as u8) < (CheckId::ALL[i] as u8),
                "check IDs must be unique and in ascending order"
            );
        }
        i += 1;
    }
};

impl CheckId {
    /// The checks a site policy declares (`Category::Policy` in the registry): set by the policy
    /// pass after the other checks, and counted only when the policy has the rule behind them.
    pub const POLICY: [CheckId; 5] = [
        CheckId::PolicyAddress,
        CheckId::PolicyIndexMismatch,
        CheckId::PolicyKeepOutPartial,
        CheckId::PolicyParamCanonical,
        CheckId::MustWorkFailed,
    ];

    /// One of [`CheckId::POLICY`].
    pub fn is_policy(self) -> bool {
        CheckId::POLICY.contains(&self)
    }

    /// The checks of the rendered JavaScript sample (`codoseo_render`): drawn after the crawl,
    /// from a few key pages rendered in headless Chrome. They are kept with the sample, never set
    /// on a page's issue bits, and never counted in the health score or a crawl's check totals.
    pub const RENDER: [CheckId; 8] = [
        CheckId::RenderTitleChanged,
        CheckId::RenderH1Changed,
        CheckId::RenderCanonicalChanged,
        CheckId::RenderRobotsChanged,
        CheckId::RenderContentJsOnly,
        CheckId::RenderLinksJsOnly,
        CheckId::RenderEmptyShell,
        CheckId::RenderResourcesBlocked,
    ];

    /// One of [`CheckId::RENDER`].
    pub fn is_render(self) -> bool {
        CheckId::RENDER.contains(&self)
    }

    /// The accessibility checks: automated checks of the raw HTML for some common problems
    /// (`Category::Accessibility` in the registry). Set on pages like any page check, but kept
    /// out of the health score and the SEO check totals: they make up the accessibility score
    /// with [`CheckId::ImagesMissingAlt`], which counts in both.
    pub const ACCESSIBILITY: [CheckId; 9] = [
        CheckId::A11yLangMissing,
        CheckId::A11yZoomDisabled,
        CheckId::A11yFieldUnlabelled,
        CheckId::A11yLinkUnnamed,
        CheckId::A11yButtonUnnamed,
        CheckId::A11yIframeUntitled,
        CheckId::A11yDuplicateIdRef,
        CheckId::A11yTabindexPositive,
        CheckId::A11yRoleInvalid,
    ];

    /// One of [`CheckId::ACCESSIBILITY`].
    pub fn is_accessibility(self) -> bool {
        CheckId::ACCESSIBILITY.contains(&self)
    }

    /// Counts in the health score and the SEO check totals: not an accessibility check and not
    /// a render check.
    pub fn is_seo(self) -> bool {
        !self.is_accessibility() && !self.is_render()
    }

    /// The highest check ID this version runs. A finished crawl records it (`checks_through` in
    /// its stored summary), so a later comparison can tell a check the crawl ran and passed from
    /// one added after it. The [`CheckId::RENDER`] checks are not run by a crawl, so they are
    /// skipped: a crawl records the same number as before they existed.
    pub const LAST: CheckId = {
        let mut i = CheckId::ALL.len() - 1;
        loop {
            let id = CheckId::ALL[i];
            let mut render = false;
            let mut j = 0;
            while j < CheckId::RENDER.len() {
                render |= CheckId::RENDER[j] as u8 == id as u8;
                j += 1;
            }
            if !render {
                break id;
            }
            i -= 1;
        }
    };

    /// The highest check ID of the crawls stored before they recorded [`CheckId::LAST`]:
    /// `hreflang_no_return`. Every check above it was added later.
    pub const LAST_UNRECORDED: CheckId = CheckId::HreflangNoReturn;

    /// Whether a crawl that ran the checks up to `checks_through` (its recorded
    /// [`CheckId::LAST`]; `None` for a crawl stored before that was recorded) ran this check.
    /// A check it did not run is new to it, not newly failing.
    pub fn ran_by(self, checks_through: Option<u8>) -> bool {
        self.bit() <= checks_through.unwrap_or(CheckId::LAST_UNRECORDED.bit())
    }

    /// The bit number in `IssueBits`.
    pub const fn bit(self) -> u8 {
        self as u8
    }

    pub fn from_bit(bit: u8) -> Option<CheckId> {
        CheckId::ALL.into_iter().find(|c| c.bit() == bit)
    }

    /// The check with this slug, if this version knows it.
    pub fn from_slug(slug: &str) -> Option<CheckId> {
        CheckId::ALL.into_iter().find(|c| c.slug() == slug)
    }
}

impl IssueBits {
    /// How many 64-bit words the set has. Each is one `BIGINT` column in storage.
    pub const WORDS: usize = 4;
    /// How many bit numbers the set holds: 0 to 255, every value of [`CheckId::bit`].
    pub const BITS: usize = IssueBits::WORDS * 64;
    /// The empty set: a page that fails no check.
    pub const EMPTY: IssueBits = IssueBits([0; IssueBits::WORDS]);

    /// The set of `checks`.
    pub const fn from_checks(checks: &[CheckId]) -> IssueBits {
        let mut b = IssueBits::EMPTY;
        let mut i = 0;
        while i < checks.len() {
            let bit = checks[i].bit();
            b.0[(bit / 64) as usize] |= 1 << (bit % 64);
            i += 1;
        }
        b
    }

    /// The set from its words, low word (bits 0 to 63) first, as storage keeps it.
    pub const fn from_words(words: [u64; IssueBits::WORDS]) -> IssueBits {
        IssueBits(words)
    }

    /// The set's words, low word (bits 0 to 63) first, as storage keeps it.
    pub const fn words(self) -> [u64; IssueBits::WORDS] {
        self.0
    }

    pub fn insert(&mut self, id: CheckId) {
        self.insert_bit(id.bit());
    }

    pub fn remove(&mut self, id: CheckId) {
        self.0[usize::from(id.bit() / 64)] &= !(1 << (id.bit() % 64));
    }

    pub fn contains(self, id: CheckId) -> bool {
        self.contains_bit(id.bit())
    }

    /// Sets a bit by number, whether or not this version has a check for it.
    pub fn insert_bit(&mut self, bit: u8) {
        self.0[usize::from(bit / 64)] |= 1 << (bit % 64);
    }

    /// Whether a bit is set, by number, whether or not this version has a check for it.
    pub fn contains_bit(self, bit: u8) -> bool {
        self.0[usize::from(bit / 64)] & (1 << (bit % 64)) != 0
    }

    /// How many bits are set.
    pub fn len(self) -> usize {
        self.0.iter().map(|w| w.count_ones() as usize).sum()
    }

    pub fn is_empty(self) -> bool {
        self.0.iter().all(|w| *w == 0)
    }

    /// The bits set in either.
    pub fn union(self, other: IssueBits) -> IssueBits {
        IssueBits(std::array::from_fn(|i| self.0[i] | other.0[i]))
    }

    /// The bits set in both.
    pub fn intersection(self, other: IssueBits) -> IssueBits {
        IssueBits(std::array::from_fn(|i| self.0[i] & other.0[i]))
    }

    /// The bits set in `self` and not in `other`.
    pub fn difference(self, other: IssueBits) -> IssueBits {
        IssueBits(std::array::from_fn(|i| self.0[i] & !other.0[i]))
    }

    /// Whether any bit is set in both.
    pub fn intersects(self, other: IssueBits) -> bool {
        !self.intersection(other).is_empty()
    }

    /// The set bit numbers in ascending order, including any this version has no check for.
    pub fn bits(self) -> impl Iterator<Item = u8> {
        let words = self.0;
        (0..IssueBits::WORDS).flat_map(move |w| {
            let mut word = words[w];
            std::iter::from_fn(move || {
                if word == 0 {
                    return None;
                }
                let bit = word.trailing_zeros() as usize;
                word &= word - 1;
                // At most 4 * 64 - 1 = 255.
                Some((w * 64 + bit) as u8)
            })
        })
    }

    /// The checks in the set, in ID order. Bits with no check in this version (set by a newer
    /// one) are skipped.
    pub fn checks(self) -> impl Iterator<Item = CheckId> {
        self.bits().filter_map(CheckId::from_bit)
    }
}

impl Serialize for IssueBits {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        // The words up to the highest one in use. Word 0 alone is written as a plain number,
        // the form every version before the wider set wrote.
        let used = self.0.iter().rposition(|w| *w != 0).map_or(1, |i| i + 1);
        if used == 1 {
            s.serialize_u64(self.0[0])
        } else {
            s.collect_seq(&self.0[..used])
        }
    }
}

impl<'de> Deserialize<'de> for IssueBits {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<IssueBits, D::Error> {
        struct Visitor;

        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = IssueBits;

            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                write!(
                    f,
                    "an issue bitmask: a number, or an array of at most {} numbers",
                    IssueBits::WORDS
                )
            }

            fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<IssueBits, E> {
                let mut b = IssueBits::EMPTY;
                b.0[0] = v;
                Ok(b)
            }

            fn visit_i64<E: serde::de::Error>(self, v: i64) -> Result<IssueBits, E> {
                let v = u64::try_from(v)
                    .map_err(|_| E::invalid_value(serde::de::Unexpected::Signed(v), &self))?;
                self.visit_u64(v)
            }

            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<IssueBits, A::Error> {
                let mut b = IssueBits::EMPTY;
                let mut n = 0;
                while let Some(word) = seq.next_element::<u64>()? {
                    if n == IssueBits::WORDS {
                        return Err(serde::de::Error::invalid_length(n + 1, &self));
                    }
                    b.0[n] = word;
                    n += 1;
                }
                Ok(b)
            }
        }

        d.deserialize_any(Visitor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn issue_bits_set_and_test() {
        let mut b = IssueBits::default();
        b.insert_bit(0);
        b.insert_bit(63);
        b.insert_bit(64);
        b.insert_bit(200);
        b.insert_bit(255);
        for bit in [0, 63, 64, 200, 255] {
            assert!(b.contains_bit(bit), "bit {bit}");
        }
        assert!(!b.contains_bit(1) && !b.contains_bit(65) && !b.contains_bit(254));
        assert_eq!(b.bits().collect::<Vec<_>>(), vec![0, 63, 64, 200, 255]);
        assert_eq!(b.len(), 5);
        assert_eq!(b.words(), [1 | (1 << 63), 1, 0, (1 << 8) | (1 << 63)]);
        assert_eq!(IssueBits::from_words(b.words()), b);
    }

    #[test]
    fn every_u8_bit_fits() {
        let mut b = IssueBits::EMPTY;
        for bit in 0..=u8::MAX {
            b.insert_bit(bit);
        }
        assert_eq!(b.bits().count(), IssueBits::BITS);
        assert_eq!(b.words(), [u64::MAX; IssueBits::WORDS]);
    }

    #[test]
    fn checks_insert_remove_and_set_ops() {
        let mut b = IssueBits::EMPTY;
        assert!(b.is_empty());
        b.insert(CheckId::Orphan);
        b.insert(CheckId::HreflangNoReturn);
        assert!(b.contains(CheckId::Orphan) && !b.contains(CheckId::Noindex));
        assert_eq!(
            b.checks().collect::<Vec<_>>(),
            vec![CheckId::Orphan, CheckId::HreflangNoReturn]
        );
        b.remove(CheckId::Orphan);
        assert!(!b.contains(CheckId::Orphan) && !b.is_empty());

        let mut high = IssueBits::EMPTY;
        high.insert_bit(230);
        let both = b.union(high);
        assert_eq!(both.bits().collect::<Vec<_>>(), vec![55, 230]);
        assert!(both.intersects(high) && !b.intersects(high));
        assert_eq!(both.intersection(high), high);
        assert_eq!(both.difference(high), b);
        // A bit with no check in this version is kept but not listed as a check.
        assert_eq!(
            both.checks().collect::<Vec<_>>(),
            vec![CheckId::HreflangNoReturn]
        );
        assert_eq!(
            IssueBits::from_checks(&[CheckId::Orphan, CheckId::Http4xx])
                .bits()
                .collect::<Vec<_>>(),
            vec![0, 29]
        );
    }

    #[test]
    fn json_keeps_the_single_number_form_while_it_fits() {
        let mut b = IssueBits::EMPTY;
        assert_eq!(serde_json::to_string(&b).unwrap(), "0");
        b.insert_bit(12);
        b.insert_bit(63);
        let n = (1u64 << 12) | (1 << 63);
        assert_eq!(serde_json::to_string(&b).unwrap(), n.to_string());
        assert_eq!(
            serde_json::from_str::<IssueBits>(&n.to_string()).unwrap(),
            b
        );
    }

    #[test]
    fn json_with_high_bits_is_an_array_of_words() {
        let mut b = IssueBits::EMPTY;
        b.insert_bit(3);
        b.insert_bit(64 + 5);
        assert_eq!(serde_json::to_string(&b).unwrap(), "[8,32]");
        assert_eq!(serde_json::from_str::<IssueBits>("[8,32]").unwrap(), b);
        // Trailing zero words, and a short array, read back the same.
        assert_eq!(serde_json::from_str::<IssueBits>("[8,32,0,0]").unwrap(), b);
        assert_eq!(
            serde_json::from_str::<IssueBits>("[8]")
                .unwrap()
                .bits()
                .collect::<Vec<_>>(),
            vec![3]
        );

        let mut top = IssueBits::EMPTY;
        top.insert_bit(255);
        let json = serde_json::to_string(&top).unwrap();
        assert_eq!(json, format!("[0,0,0,{}]", 1u64 << 63));
        assert_eq!(serde_json::from_str::<IssueBits>(&json).unwrap(), top);
    }

    #[test]
    fn json_rejects_what_no_version_writes() {
        assert!(serde_json::from_str::<IssueBits>("-1").is_err());
        assert!(serde_json::from_str::<IssueBits>("[1,2,3,4,5]").is_err());
        assert!(serde_json::from_str::<IssueBits>("\"7\"").is_err());
    }
}
