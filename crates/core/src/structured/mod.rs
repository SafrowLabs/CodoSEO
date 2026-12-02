//! Structured data: what a page marks up with Schema.org (JSON-LD, Microdata, RDFa), whether
//! the types and properties exist in the vocabulary, and which Google rich results it can
//! earn.
//!
//! The crawler reads the markup into a [`Graph`] (JSON-LD with [`jsonld::read_block`],
//! Microdata and RDFa in its streaming pass) and [`validate`] turns it into a few bytes per
//! page ([`StructuredSummary`], kept on the page record) plus a short report per item
//! ([`ItemReport`], kept outside the page record, capped, and stored in its own table).

pub mod jsonld;
pub mod model;
pub mod rich;
mod validate;
pub mod vocab;
mod vocab_data;

use serde::{Deserialize, Serialize};

pub use model::{Graph, Limits, Node, Term, Unreadable, Value};
pub use rich::Feature;
pub use validate::validate;

/// How the markup is written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Format {
    JsonLd,
    Microdata,
    Rdfa,
}

impl Format {
    pub fn slug(self) -> &'static str {
        match self {
            Format::JsonLd => "json_ld",
            Format::Microdata => "microdata",
            Format::Rdfa => "rdfa",
        }
    }

    pub fn from_slug(s: &str) -> Option<Format> {
        match s {
            "json_ld" => Some(Format::JsonLd),
            "microdata" => Some(Format::Microdata),
            "rdfa" => Some(Format::Rdfa),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Format::JsonLd => "JSON-LD",
            Format::Microdata => "Microdata",
            Format::Rdfa => "RDFa",
        }
    }

    fn flag(self) -> StructuredFlags {
        match self {
            Format::JsonLd => StructuredFlags::JSON_LD,
            Format::Microdata => StructuredFlags::MICRODATA,
            Format::Rdfa => StructuredFlags::RDFA,
        }
    }
}

/// What a page's structured data has and what is wrong with it, one bit each. Stored as the low
/// 16 bits of `pages.structured`; the bit numbers never change. A page recorded before
/// structured data was read has none set.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct StructuredFlags(u16);

impl StructuredFlags {
    /// The page has JSON-LD that names a type.
    pub const JSON_LD: StructuredFlags = StructuredFlags(1 << 0);
    pub const MICRODATA: StructuredFlags = StructuredFlags(1 << 1);
    pub const RDFA: StructuredFlags = StructuredFlags(1 << 2);
    /// A type that is not in the Schema.org vocabulary.
    pub const UNKNOWN_TYPE: StructuredFlags = StructuredFlags(1 << 3);
    /// A property that Schema.org doesn't have, or doesn't define for the item's type.
    pub const UNKNOWN_PROPERTY: StructuredFlags = StructuredFlags(1 << 4);
    /// A rich result feature misses a property Google requires.
    pub const REQUIRED_MISSING: StructuredFlags = StructuredFlags(1 << 5);
    /// A rich result feature misses a property Google recommends.
    pub const RECOMMENDED_MISSING: StructuredFlags = StructuredFlags(1 << 6);
    /// Markup that can't be read as written.
    pub const UNREADABLE: StructuredFlags = StructuredFlags(1 << 7);
    /// A limit stopped the reading: only part of the structured data was checked.
    pub const TRUNCATED: StructuredFlags = StructuredFlags(1 << 8);

    pub const EMPTY: StructuredFlags = StructuredFlags(0);

    pub const fn bits(self) -> u16 {
        self.0
    }

    pub const fn from_bits(bits: u16) -> StructuredFlags {
        StructuredFlags(bits)
    }

    pub const fn contains(self, flag: StructuredFlags) -> bool {
        self.0 & flag.0 == flag.0
    }

    pub fn insert(&mut self, flag: StructuredFlags) {
        self.0 |= flag.0;
    }

    pub const fn is_empty(&self) -> bool {
        self.0 == 0
    }
}

/// The few bytes a page record keeps about its structured data.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct StructuredSummary {
    #[serde(default)]
    pub flags: StructuredFlags,
    /// Top-level items found (all formats), capped at `u16::MAX`.
    #[serde(default)]
    pub items: u16,
    /// The rich result features found, one bit per [`Feature::bit`].
    #[serde(default)]
    pub features: u32,
    /// The features with every required property: the page is eligible for them.
    #[serde(default)]
    pub eligible: u32,
}

impl StructuredSummary {
    pub fn is_empty(&self) -> bool {
        *self == StructuredSummary::default()
    }

    /// Stored as one integer: the flags in the low 16 bits, the item count in the high 16.
    pub fn packed(&self) -> i32 {
        ((u32::from(self.items) << 16) | u32::from(self.flags.bits())) as i32
    }

    pub fn from_packed(packed: i32, features: i32, eligible: i32) -> StructuredSummary {
        let p = packed as u32;
        StructuredSummary {
            flags: StructuredFlags::from_bits((p & 0xffff) as u16),
            items: (p >> 16) as u16,
            features: features as u32,
            eligible: eligible as u32,
        }
    }

    /// The formats the page uses.
    pub fn formats(&self) -> impl Iterator<Item = Format> + '_ {
        [Format::JsonLd, Format::Microdata, Format::Rdfa]
            .into_iter()
            .filter(|f| self.flags.contains(f.flag()))
    }

    pub fn has_feature(&self, f: Feature) -> bool {
        self.features & f.mask() != 0
    }

    pub fn is_eligible(&self, f: Feature) -> bool {
        self.eligible & f.mask() != 0
    }
}

/// What is wrong.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProblemKind {
    /// `subject` is a type Schema.org doesn't have.
    UnknownType,
    /// `subject` is a property Schema.org doesn't have.
    UnknownProperty,
    /// `subject` is a Schema.org property, not one of the item's types.
    PropertyNotForType,
    /// The feature needs `subject` (a property path like `offers.price`).
    RequiredMissing,
    /// Google recommends `subject` for the feature.
    RecommendedMissing,
    /// The markup can't be read; `subject` names what (see [`Problem::message`]).
    Unreadable,
}

impl ProblemKind {
    pub fn slug(self) -> &'static str {
        match self {
            ProblemKind::UnknownType => "unknown_type",
            ProblemKind::UnknownProperty => "unknown_property",
            ProblemKind::PropertyNotForType => "property_not_for_type",
            ProblemKind::RequiredMissing => "required",
            ProblemKind::RecommendedMissing => "recommended",
            ProblemKind::Unreadable => "unreadable",
        }
    }

    pub fn from_slug(s: &str) -> Option<ProblemKind> {
        [
            ProblemKind::UnknownType,
            ProblemKind::UnknownProperty,
            ProblemKind::PropertyNotForType,
            ProblemKind::RequiredMissing,
            ProblemKind::RecommendedMissing,
            ProblemKind::Unreadable,
        ]
        .into_iter()
        .find(|k| k.slug() == s)
    }

    /// An error stops the markup from working; the rest are things to improve.
    pub fn is_error(self) -> bool {
        !matches!(self, ProblemKind::RecommendedMissing)
    }
}

/// One problem with an item, stored compactly; [`Problem::message`] says it in plain words.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Problem {
    #[serde(rename = "k", with = "kind_slug")]
    pub kind: ProblemKind,
    /// The rich result feature the rule belongs to.
    #[serde(
        rename = "f",
        default,
        skip_serializing_if = "Option::is_none",
        with = "feature_slug"
    )]
    pub feature: Option<Feature>,
    /// The type, property or property path concerned, or the unreadable markup's code.
    #[serde(rename = "s")]
    pub subject: String,
    /// A "did you mean" name, or the value that can't be read.
    #[serde(rename = "x", default, skip_serializing_if = "Option::is_none")]
    pub extra: Option<String>,
    /// The type of the nested item the problem is in, when it is not the reported item itself
    /// (`Offer` inside a `Product`).
    #[serde(rename = "t", default, skip_serializing_if = "Option::is_none")]
    pub on: Option<String>,
}

mod kind_slug {
    use super::ProblemKind;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(k: &ProblemKind, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(k.slug())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<ProblemKind, D::Error> {
        let s = String::deserialize(d)?;
        ProblemKind::from_slug(&s).ok_or_else(|| serde::de::Error::custom("unknown problem kind"))
    }
}

mod feature_slug {
    use super::Feature;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(f: &Option<Feature>, s: S) -> Result<S::Ok, S::Error> {
        match f {
            Some(f) => s.serialize_str(f.slug()),
            None => s.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Feature>, D::Error> {
        let s = Option::<String>::deserialize(d)?;
        // A feature a later version added reads as none, not as an error.
        Ok(s.and_then(|s| Feature::from_slug(&s)))
    }
}

/// Unreadable markup codes, the `subject` of a [`ProblemKind::Unreadable`] problem.
pub mod unreadable {
    pub const JSONLD_NO_CONTEXT: &str = "jsonld_no_context";
    pub const MICRODATA_BAD_TYPE: &str = "microdata_bad_type";
    pub const MICRODATA_TYPE_WITHOUT_SCOPE: &str = "microdata_type_without_scope";
    pub const MICRODATA_PROP_WITHOUT_SCOPE: &str = "microdata_prop_without_scope";
    pub const RDFA_NO_VOCAB: &str = "rdfa_no_vocab";
}

impl Problem {
    /// The problem in plain words. `item` is the item's type as shown (`Product`).
    pub fn message(&self, item: &str) -> String {
        let extra = self.extra.as_deref().unwrap_or("");
        let item = self.on.as_deref().filter(|t| !t.is_empty()).unwrap_or(item);
        match self.kind {
            ProblemKind::UnknownType => {
                let hint = if extra.is_empty() {
                    String::new()
                } else {
                    format!(" Did you mean '{extra}'?")
                };
                format!(
                    "'{}' is not a Schema.org type, so search engines don't know what this item is.{hint}",
                    self.subject
                )
            }
            ProblemKind::UnknownProperty => {
                let hint = if extra.is_empty() {
                    String::new()
                } else {
                    format!(" Did you mean '{extra}'?")
                };
                format!(
                    "{item}: '{}' is not a Schema.org property, so search engines ignore it.{hint}",
                    self.subject
                )
            }
            ProblemKind::PropertyNotForType => format!(
                "{item}: Schema.org doesn't define '{}' for this type, so search engines may ignore it.",
                self.subject
            ),
            ProblemKind::RequiredMissing => {
                let what = self.feature.map_or("a rich result", Feature::shows);
                format!(
                    "{item}: missing '{}', so this page can't show {what} in Google results.",
                    self.subject.replace('|', "' or '")
                )
            }
            ProblemKind::RecommendedMissing => {
                let label = self.feature.map_or("rich results", Feature::label);
                format!(
                    "{item}: no '{}'. Google recommends it for {label}; adding it can make the result richer.",
                    self.subject.replace('|', "' or '")
                )
            }
            ProblemKind::Unreadable => match self.subject.as_str() {
                unreadable::JSONLD_NO_CONTEXT => {
                    "JSON-LD with a @type but no @context, so search engines can't tell it is Schema.org. Add \"@context\": \"https://schema.org\".".to_owned()
                }
                unreadable::MICRODATA_BAD_TYPE => format!(
                    "Microdata itemtype '{extra}' is not a full address like https://schema.org/Product, so the item can't be read."
                ),
                unreadable::MICRODATA_TYPE_WITHOUT_SCOPE => format!(
                    "Microdata itemtype '{extra}' is on an element without itemscope, so it is ignored."
                ),
                unreadable::MICRODATA_PROP_WITHOUT_SCOPE => format!(
                    "Microdata itemprop '{extra}' is outside any itemscope, so it belongs to no item."
                ),
                unreadable::RDFA_NO_VOCAB => format!(
                    "RDFa typeof '{extra}' has no vocab=\"https://schema.org/\" around it, so the type can't be read."
                ),
                other => format!("Markup that can't be read ({other})."),
            },
        }
    }
}

/// One top-level item as the page detail shows it: its format, types, the rich result features
/// it is for and the problems found in it (its nested items' included).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ItemReport {
    pub format: Format,
    /// Its Schema.org types as written, comma-separated; empty for the page's markup problems
    /// that belong to no item.
    pub types: String,
    /// Rich result features this item is for, one bit per [`Feature::bit`].
    pub features: u32,
    /// The features it has every required property for.
    pub eligible: u32,
    pub problems: Vec<Problem>,
    /// Problems past [`MAX_PROBLEMS_PER_ITEM`], counted only.
    #[serde(default)]
    pub more: u16,
}

impl ItemReport {
    /// The bytes this report keeps: its own size plus its strings and problems (by capacity).
    pub fn retained_bytes(&self) -> usize {
        let opt = |s: &Option<String>| s.as_ref().map_or(0, String::capacity);
        std::mem::size_of::<ItemReport>()
            + self.types.capacity()
            + self.problems.capacity() * std::mem::size_of::<Problem>()
            + self
                .problems
                .iter()
                .map(|p| p.subject.capacity() + opt(&p.extra) + opt(&p.on))
                .sum::<usize>()
    }
}

/// Items reported per page; the rest are counted in [`StructuredSummary::items`] only.
pub const MAX_ITEMS_PER_PAGE: usize = 20;
/// Problems kept per item.
pub const MAX_PROBLEMS_PER_ITEM: usize = 16;

/// What [`validate`] finds on one page.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PageStructured {
    pub summary: StructuredSummary,
    pub items: Vec<ItemReport>,
}

/// The rich result features a site's pages use: for each, the pages that have it and the pages
/// eligible for it. For the audit's summary; computed when a crawl finishes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SiteStructured {
    /// HTML pages with any structured data.
    pub pages: u32,
    /// `(feature slug, pages with it, pages eligible)`, in feature order, features found only.
    pub features: Vec<(String, u32, u32)>,
    /// Pages per format: JSON-LD, Microdata, RDFa.
    #[serde(default)]
    pub formats: [u32; 3],
}

impl SiteStructured {
    pub fn from_summaries<'a>(
        pages: impl Iterator<Item = &'a StructuredSummary>,
    ) -> SiteStructured {
        let mut out = SiteStructured::default();
        let mut found = [0u32; Feature::ALL.len()];
        let mut eligible = [0u32; Feature::ALL.len()];
        for s in pages {
            if s.items == 0 && s.flags.is_empty() {
                continue;
            }
            if s.items > 0 {
                out.pages += 1;
            }
            for (i, f) in [Format::JsonLd, Format::Microdata, Format::Rdfa]
                .iter()
                .enumerate()
            {
                if s.flags.contains(f.flag()) {
                    out.formats[i] += 1;
                }
            }
            for (i, f) in Feature::ALL.iter().enumerate() {
                if s.has_feature(*f) {
                    found[i] += 1;
                    if s.is_eligible(*f) {
                        eligible[i] += 1;
                    }
                }
            }
        }
        for (i, f) in Feature::ALL.iter().enumerate() {
            if found[i] > 0 {
                out.features
                    .push((f.slug().to_owned(), found[i], eligible[i]));
            }
        }
        out
    }

    pub fn is_empty(&self) -> bool {
        self.pages == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_summary_packs_into_one_integer_and_back() {
        let mut s = StructuredSummary {
            items: 7,
            features: Feature::ProductSnippet.mask() | Feature::Breadcrumb.mask(),
            eligible: Feature::Breadcrumb.mask(),
            ..Default::default()
        };
        s.flags.insert(StructuredFlags::JSON_LD);
        s.flags.insert(StructuredFlags::REQUIRED_MISSING);
        let back = StructuredSummary::from_packed(s.packed(), s.features as i32, s.eligible as i32);
        assert_eq!(back, s);
        let full = StructuredSummary {
            items: u16::MAX,
            flags: StructuredFlags::from_bits(u16::MAX),
            features: u32::MAX,
            eligible: u32::MAX,
        };
        assert_eq!(StructuredSummary::from_packed(full.packed(), -1, -1), full);
    }

    #[test]
    fn problems_store_compactly_and_read_back() {
        let p = Problem {
            kind: ProblemKind::RequiredMissing,
            feature: Some(Feature::ProductSnippet),
            subject: "offers.price".into(),
            extra: None,
            on: None,
        };
        let json = serde_json::to_string(&p).unwrap();
        assert_eq!(
            json,
            r#"{"k":"required","f":"product_snippet","s":"offers.price"}"#
        );
        assert_eq!(serde_json::from_str::<Problem>(&json).unwrap(), p);
        // A feature this version doesn't know reads as none.
        let later: Problem =
            serde_json::from_str(r#"{"k":"required","f":"hologram","s":"x"}"#).unwrap();
        assert_eq!(later.feature, None);
    }

    #[test]
    fn messages_are_plain_and_have_no_em_dash() {
        let p = Problem {
            kind: ProblemKind::RequiredMissing,
            feature: Some(Feature::ProductSnippet),
            subject: "offers|review|aggregateRating".into(),
            extra: None,
            on: None,
        };
        let m = p.message("Product");
        assert!(
            m.starts_with("Product: missing 'offers' or 'review' or 'aggregateRating'"),
            "{m}"
        );
        for kind in [
            ProblemKind::UnknownType,
            ProblemKind::UnknownProperty,
            ProblemKind::PropertyNotForType,
            ProblemKind::RequiredMissing,
            ProblemKind::RecommendedMissing,
            ProblemKind::Unreadable,
        ] {
            for f in Feature::ALL {
                let p = Problem {
                    kind,
                    feature: Some(f),
                    subject: "x".into(),
                    extra: Some("Y".into()),
                    on: Some("Z".into()),
                };
                assert!(!p.message("T").contains('\u{2014}'));
            }
        }
    }
}
