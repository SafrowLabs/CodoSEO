//! The Schema.org vocabulary: which types exist, their parent types, and which types each
//! property is defined for. The table is generated from the official definitions by
//! `scripts/schemaorg_vocab.py` (see [`VERSION`] and [`PUBLISHED`]); nothing is fetched at
//! runtime and no lookup allocates.

use super::vocab_data::{
    PROP_DOMAIN_START, PROP_DOMAINS, PROP_ENDS, PROP_NAMES, TYPE_ENDS, TYPE_NAMES,
    TYPE_PARENT_START, TYPE_PARENTS,
};
pub use super::vocab_data::{PUBLISHED, VERSION};

use std::collections::HashMap;
use std::sync::OnceLock;

/// A Schema.org type, by its index in the table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TypeId(u16);

/// A Schema.org property, by its index in the table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PropId(u16);

/// The deepest type hierarchy is under 10 levels; this bounds the ancestor walk.
const MAX_ANCESTORS: usize = 64;

fn name_at(blob: &'static str, ends: &[u16], i: usize) -> &'static str {
    let start = if i == 0 { 0 } else { usize::from(ends[i - 1]) };
    &blob[start..usize::from(ends[i])]
}

fn search(blob: &'static str, ends: &[u16], name: &str) -> Option<u16> {
    let (mut lo, mut hi) = (0usize, ends.len());
    while lo < hi {
        let mid = (lo + hi) / 2;
        match name_at(blob, ends, mid).cmp(name) {
            std::cmp::Ordering::Less => lo = mid + 1,
            std::cmp::Ordering::Greater => hi = mid,
            std::cmp::Ordering::Equal => return u16::try_from(mid).ok(),
        }
    }
    None
}

impl TypeId {
    /// The type with this exact (case-sensitive) name, as Schema.org spells it.
    pub fn named(name: &str) -> Option<TypeId> {
        search(TYPE_NAMES, &TYPE_ENDS, name).map(TypeId)
    }

    pub fn name(self) -> &'static str {
        name_at(TYPE_NAMES, &TYPE_ENDS, usize::from(self.0))
    }

    fn parents(self) -> &'static [u16] {
        let i = usize::from(self.0);
        &TYPE_PARENTS[usize::from(TYPE_PARENT_START[i])..usize::from(TYPE_PARENT_START[i + 1])]
    }

    /// This type is `other` or one of its subtypes.
    pub fn is_a(self, other: TypeId) -> bool {
        let mut stack = [0u16; MAX_ANCESTORS];
        let mut len = 1;
        stack[0] = self.0;
        let mut seen = 0;
        while len > 0 {
            len -= 1;
            let t = stack[len];
            if t == other.0 {
                return true;
            }
            seen += 1;
            if seen > 4 * MAX_ANCESTORS {
                return false;
            }
            for &p in TypeId(t).parents() {
                if len < MAX_ANCESTORS {
                    stack[len] = p;
                    len += 1;
                }
            }
        }
        false
    }
}

impl PropId {
    /// The property with this exact (case-sensitive) name.
    pub fn named(name: &str) -> Option<PropId> {
        search(PROP_NAMES, &PROP_ENDS, name).map(PropId)
    }

    pub fn name(self) -> &'static str {
        name_at(PROP_NAMES, &PROP_ENDS, usize::from(self.0))
    }

    fn domains(self) -> &'static [u16] {
        let i = usize::from(self.0);
        &PROP_DOMAINS[usize::from(PROP_DOMAIN_START[i])..usize::from(PROP_DOMAIN_START[i + 1])]
    }

    /// Whether Schema.org defines this property for `t`: `t` or one of its parent types is in
    /// the property's domain.
    pub fn defined_for(self, t: TypeId) -> bool {
        self.domains().iter().any(|&d| t.is_a(TypeId(d)))
    }
}

/// The name Schema.org spells `name` with: `name` itself when it is a type (or, with `is_type`
/// false, a property), else the one that differs from it only in letter case. Google's
/// structured data parser (the Schema.org validator shows it) reads terms without regard to
/// case, so `product` is the type Product there, and here too.
pub fn canonical(name: &str, is_type: bool) -> Option<&'static str> {
    let exact = if is_type {
        TypeId::named(name).map(TypeId::name)
    } else {
        PropId::named(name).map(PropId::name)
    };
    exact.or_else(|| {
        let index = if is_type { &LOWER_TYPES } else { &LOWER_PROPS };
        let index = index.get_or_init(|| {
            let (blob, ends): (&'static str, &[u16]) = if is_type {
                (TYPE_NAMES, &TYPE_ENDS)
            } else {
                (PROP_NAMES, &PROP_ENDS)
            };
            (0..ends.len())
                .map(|i| name_at(blob, ends, i))
                .map(|n| (n.to_ascii_lowercase(), n))
                .collect()
        });
        index.get(&name.to_ascii_lowercase()).copied()
    })
}

/// The names by their lower-case form, built on the first miss of an exact lookup.
static LOWER_TYPES: OnceLock<HashMap<String, &'static str>> = OnceLock::new();
static LOWER_PROPS: OnceLock<HashMap<String, &'static str>> = OnceLock::new();

/// The Schema.org type (or, with `is_type` false, property) whose name differs from `name` only
/// in letter case, for a "did you mean" hint. `None` when there is none or it is `name` itself.
pub fn suggest(name: &str, is_type: bool) -> Option<&'static str> {
    let (blob, ends): (&'static str, &[u16]) = if is_type {
        (TYPE_NAMES, &TYPE_ENDS)
    } else {
        (PROP_NAMES, &PROP_ENDS)
    };
    (0..ends.len())
        .map(|i| name_at(blob, ends, i))
        .find(|n| n.eq_ignore_ascii_case(name) && *n != name)
}

/// The closest Schema.org type (or property) to a name it doesn't have, within two typing
/// mistakes (`Prodcut` for Product), for a "did you mean" hint. Only for names of five letters
/// or more, where two mistakes still leave a recognisable word.
pub fn closest(name: &str, is_type: bool) -> Option<&'static str> {
    if name.len() < 5 || name.len() > 60 || !name.is_ascii() {
        return None;
    }
    let (blob, ends): (&'static str, &[u16]) = if is_type {
        (TYPE_NAMES, &TYPE_ENDS)
    } else {
        (PROP_NAMES, &PROP_ENDS)
    };
    let lower = name.to_ascii_lowercase();
    (0..ends.len())
        .map(|i| name_at(blob, ends, i))
        .filter(|n| n.len().abs_diff(name.len()) <= 2)
        .map(|n| (edit_distance(&lower, &n.to_ascii_lowercase()), n))
        .filter(|(d, _)| *d <= 2)
        .min_by_key(|(d, _)| *d)
        .map(|(_, n)| n)
}

/// Levenshtein distance, with a swap of two neighbouring letters counted as one edit.
fn edit_distance(a: &str, b: &str) -> usize {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    let mut prev2 = vec![0usize; b.len() + 1];
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0usize; b.len() + 1];
    for i in 1..=a.len() {
        cur[0] = i;
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            cur[j] = (prev[j] + 1).min(cur[j - 1] + 1).min(prev[j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                cur[j] = cur[j].min(prev2[j - 2] + 1);
            }
        }
        std::mem::swap(&mut prev2, &mut prev);
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

/// The number of types and properties in the table.
pub fn sizes() -> (usize, usize) {
    (TYPE_ENDS.len(), PROP_ENDS.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(name: &str) -> TypeId {
        TypeId::named(name).unwrap_or_else(|| panic!("{name} is a type"))
    }

    fn p(name: &str) -> PropId {
        PropId::named(name).unwrap_or_else(|| panic!("{name} is a property"))
    }

    #[test]
    fn every_name_round_trips() {
        let (types, props) = sizes();
        assert!(
            types > 800 && props > 1400,
            "{types} types, {props} properties"
        );
        for i in 0..types {
            let name = name_at(TYPE_NAMES, &TYPE_ENDS, i);
            assert_eq!(TypeId::named(name).map(TypeId::name), Some(name));
        }
        for i in 0..props {
            let name = name_at(PROP_NAMES, &PROP_ENDS, i);
            assert_eq!(PropId::named(name).map(PropId::name), Some(name));
        }
    }

    #[test]
    fn types_and_their_parents() {
        assert!(t("NewsArticle").is_a(t("Article")));
        assert!(t("NewsArticle").is_a(t("CreativeWork")));
        assert!(t("NewsArticle").is_a(t("Thing")));
        assert!(t("Restaurant").is_a(t("LocalBusiness")));
        // LocalBusiness has two parents.
        assert!(t("Restaurant").is_a(t("Organization")) && t("Restaurant").is_a(t("Place")));
        assert!(t("BlogPosting").is_a(t("SocialMediaPosting")));
        assert!(!t("Product").is_a(t("CreativeWork")));
        assert!(
            TypeId::named("product").is_none(),
            "names are case-sensitive"
        );
        assert!(TypeId::named("Prodcut").is_none());
    }

    #[test]
    fn properties_by_type() {
        assert!(p("name").defined_for(t("Product")));
        assert!(p("offers").defined_for(t("Product")));
        assert!(p("offers").defined_for(t("Book")), "through CreativeWork");
        assert!(p("headline").defined_for(t("BlogPosting")));
        assert!(!p("headline").defined_for(t("Organization")));
        assert!(!p("author").defined_for(t("Organization")));
        assert!(p("address").defined_for(t("Dentist")));
        assert!(p("recipeIngredient").defined_for(t("Recipe")));
        assert!(!p("recipeIngredient").defined_for(t("Product")));
        assert!(PropId::named("colour").is_none());
    }

    #[test]
    fn did_you_mean() {
        assert_eq!(suggest("product", true), Some("Product"));
        assert_eq!(suggest("DatePublished", false), Some("datePublished"));
        assert_eq!(suggest("Prodcut", true), None);
        // A property name used as a type gets no type suggestion.
        assert_eq!(suggest("abstract", true), None);
        assert_eq!(suggest("Product", true), None);
        assert_eq!(canonical("product", true), Some("Product"));
        assert_eq!(canonical("xPath", false), Some("xpath"));
        assert_eq!(canonical("URL", false), Some("url"));
        assert_eq!(canonical("Colour", false), None);
        assert_eq!(closest("Prodcut", true), Some("Product"));
        assert_eq!(closest("datePublised", false), Some("datePublished"));
        assert_eq!(closest("colour", false), Some("color"));
        assert_eq!(closest("nmae", false), None, "too short to guess");
        assert_eq!(closest("Zebracorn", true), None);
    }
}
