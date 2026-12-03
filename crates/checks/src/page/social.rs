//! Open Graph, and the Schema checks (JSON-LD and hreflang).

use codoseo_core::page::{JsonLdStatus, PageFlags, PageRecord};

use super::{is_blank, is_indexable};

pub fn og_missing(p: &PageRecord) -> bool {
    p.is_html_ok()
        && is_indexable(p)
        && (is_blank(&p.fields.og.title) || is_blank(&p.fields.og.image))
}

/// Open Graph tags that only matter on pages people can find and share.
fn social(p: &PageRecord, flag: PageFlags) -> bool {
    p.is_html_ok() && is_indexable(p) && p.fields.flags.contains(flag)
}

/// The page has an Open Graph title and image (so `og_missing` passes) but no `og:url`,
/// `og:type` or `og:description`.
pub fn og_incomplete(p: &PageRecord) -> bool {
    social(p, PageFlags::OG_INCOMPLETE) && !og_missing(p)
}

pub fn og_url_mismatch(p: &PageRecord) -> bool {
    social(p, PageFlags::OG_URL_MISMATCH)
}

pub fn og_duplicate(p: &PageRecord) -> bool {
    social(p, PageFlags::OG_DUPLICATE)
}

pub fn twitter_card_missing(p: &PageRecord) -> bool {
    social(p, PageFlags::NO_TWITTER_CARD)
}

pub fn twitter_card_invalid(p: &PageRecord) -> bool {
    social(p, PageFlags::TWITTER_CARD_INVALID)
}

pub fn og_image_insecure(p: &PageRecord) -> bool {
    social(p, PageFlags::OG_IMAGE_INSECURE)
}

pub fn jsonld_invalid(p: &PageRecord) -> bool {
    p.fields.jsonld == JsonLdStatus::Invalid
}

/// Whether `code` is a hreflang value search engines read: `x-default`, or a language
/// (two or three letters), optionally a script (four letters), optionally a region (two letters).
/// Hyphens only, any letter case.
///
/// Beyond the shape, the regions people most often get wrong are refused: `UK` (the code is
/// `GB`), `EU` and `LATAM`-style names, and numeric regions such as `419`, which are valid
/// language tags but not values search engines use for hreflang.
pub fn valid_hreflang_code(code: &str) -> bool {
    let code = code.trim();
    if code.eq_ignore_ascii_case("x-default") {
        return true;
    }
    let alpha = |s: &str, lens: &[usize]| {
        lens.contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphabetic())
    };
    let mut parts = code.split('-');
    let Some(lang) = parts.next() else {
        return false;
    };
    if !alpha(lang, &[2, 3]) {
        return false;
    }
    let rest: Vec<&str> = parts.collect();
    let region_ok =
        |r: &str| alpha(r, &[2]) && !r.eq_ignore_ascii_case("uk") && !r.eq_ignore_ascii_case("eu");
    match rest.as_slice() {
        [] => true,
        [one] => alpha(one, &[4]) || region_ok(one),
        [script, region] => alpha(script, &[4]) && region_ok(region),
        _ => false,
    }
}

pub fn hreflang_invalid_code(p: &PageRecord) -> bool {
    p.is_html_ok()
        && p.fields
            .hreflang
            .iter()
            .any(|(code, _)| !valid_hreflang_code(code))
}

pub fn hreflang_missing_self(p: &PageRecord) -> bool {
    p.is_html_ok()
        && !p.fields.hreflang.is_empty()
        && p.fields.hreflang.iter().all(|(_, url)| *url != p.url)
}

/// A hreflang set without an `x-default` entry for visitors whose language none of the others
/// match.
pub fn hreflang_x_default_missing(p: &PageRecord) -> bool {
    p.is_html_ok()
        && !p.fields.hreflang.is_empty()
        && !p
            .fields
            .hreflang
            .iter()
            .any(|(code, _)| code.trim().eq_ignore_ascii_case("x-default"))
}

/// The same hreflang code (any letter case) names two different addresses.
pub fn hreflang_duplicate(p: &PageRecord) -> bool {
    if !p.is_html_ok() {
        return false;
    }
    let mut seen: std::collections::HashMap<String, &url::Url> = Default::default();
    p.fields.hreflang.iter().any(|(code, url)| {
        let code = code.trim().to_ascii_lowercase();
        match seen.get(&code) {
            Some(first) => *first != url,
            None => {
                seen.insert(code, url);
                false
            }
        }
    })
}

pub fn hreflang_lang_mismatch(p: &PageRecord) -> bool {
    p.is_html_ok() && p.fields.flags.contains(PageFlags::HREFLANG_LANG_MISMATCH)
}

#[cfg(test)]
mod tests {
    use super::valid_hreflang_code;

    #[test]
    fn hreflang_codes_search_engines_read() {
        for ok in [
            "en",
            "EN",
            "en-GB",
            "en-gb",
            "pt-BR",
            "zh-Hans",
            "zh-Hant-TW",
            "fil",
            "x-default",
            "X-Default",
            " de ",
        ] {
            assert!(valid_hreflang_code(ok), "{ok}");
        }
    }

    #[test]
    fn hreflang_codes_they_ignore() {
        for bad in [
            "",
            "en_US",
            "en-UK",
            "en-EU",
            "english",
            "e",
            "en-",
            "-GB",
            "en-usa",
            "es-419",
            "en-GB-x",
            "en GB",
            "en-Latn-GB-oed",
        ] {
            assert!(!valid_hreflang_code(bad), "{bad:?}");
        }
    }
}
