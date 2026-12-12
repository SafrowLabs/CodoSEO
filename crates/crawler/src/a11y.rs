//! The accessibility checks' reading of a page's raw HTML as it streams in ([`A11yCounts`]).
//!
//! Only what the markup as served shows reliably, with no styles or scripts run: the page
//! language, a viewport that stops zooming, form fields without a label, links and buttons with
//! nothing for a screen reader to say, iframes without a title, `aria-labelledby`,
//! `aria-describedby` and `<label for>` pointing at an `id` several elements share, positive
//! `tabindex` values and `role` values that name no WAI-ARIA role.
//!
//! Elements a visitor can't reach are left alone: inside `<template>`, `<script>` and
//! `<noscript>` (the extractor's skipped elements), and inside an element with `hidden`,
//! `aria-hidden="true"` or an inline `display:none` or `visibility:hidden`. Styles from a
//! stylesheet can hide more, which only a browser knows: a check here can miss a problem, and is
//! written so that it rarely reports one that isn't there.
//!
//! Memory is bounded: counts stop at [`MAX_A11Y_COUNT`], at most [`MAX_IDS`] ids, [`MAX_REFS`]
//! references and [`MAX_PENDING_FIELDS`] fields waiting for a `<label for>` are kept, and the
//! examples are capped in number and length.

use std::collections::{HashMap, HashSet};

use codoseo_core::check::CheckId;
use codoseo_core::page::{
    A11yCounts, A11yExample, MAX_A11Y_COUNT, MAX_A11Y_EXAMPLE_CHARS, MAX_A11Y_EXAMPLES,
};
use lol_html::html_content::Element;
use xxhash_rust::xxh3::xxh3_64;

/// Distinct `id` values remembered per page, to find the duplicated ones.
pub const MAX_IDS: usize = 10_000;
/// `<label for>`, `aria-labelledby` and `aria-describedby` references remembered per page.
pub const MAX_REFS: usize = 500;
/// `<label for>` targets remembered per page.
pub const MAX_LABEL_FOR: usize = 2_000;
/// Fields with an `id` and no other label, waiting for the end of the page to see whether a
/// `<label for>` names them.
pub const MAX_PENDING_FIELDS: usize = 500;
/// Examples kept per check.
const EXAMPLES_PER_CHECK: usize = 2;
/// The longest attribute value written into an example, in characters.
const MAX_EXAMPLE_VALUE: usize = 60;
/// Attributes written into an example, in this order, when the element has them.
const EXAMPLE_ATTRS: [&str; 12] = [
    "id",
    "name",
    "type",
    "href",
    "src",
    "role",
    "tabindex",
    "class",
    "aria-labelledby",
    "aria-describedby",
    "for",
    "content",
];

/// Input types that are not fields a visitor types or picks into: they need no label (the
/// button types are judged as buttons).
const NOT_FIELDS: [&str; 5] = ["hidden", "submit", "button", "image", "reset"];

/// Every WAI-ARIA 1.2 role that may be used in markup, with the DPUB-ARIA and Graphics ARIA
/// roles and the three ARIA 1.3 adds (`comment`, `mark`, `suggestion`), which browsers know.
/// The abstract roles (`widget`, `landmark`, ...) are left out: they must not be used.
const ROLES: [&str; 129] = [
    "alert",
    "alertdialog",
    "application",
    "article",
    "banner",
    "blockquote",
    "button",
    "caption",
    "cell",
    "checkbox",
    "code",
    "columnheader",
    "combobox",
    "comment",
    "complementary",
    "contentinfo",
    "definition",
    "deletion",
    "dialog",
    "directory",
    "document",
    "emphasis",
    "feed",
    "figure",
    "form",
    "generic",
    "grid",
    "gridcell",
    "group",
    "heading",
    "img",
    "insertion",
    "link",
    "list",
    "listbox",
    "listitem",
    "log",
    "main",
    "mark",
    "marquee",
    "math",
    "menu",
    "menubar",
    "menuitem",
    "menuitemcheckbox",
    "menuitemradio",
    "meter",
    "navigation",
    "none",
    "note",
    "option",
    "paragraph",
    "presentation",
    "progressbar",
    "radio",
    "radiogroup",
    "region",
    "row",
    "rowgroup",
    "rowheader",
    "scrollbar",
    "search",
    "searchbox",
    "separator",
    "slider",
    "spinbutton",
    "status",
    "strong",
    "subscript",
    "suggestion",
    "superscript",
    "switch",
    "tab",
    "table",
    "tablist",
    "tabpanel",
    "term",
    "textbox",
    "time",
    "timer",
    "toolbar",
    "tooltip",
    "tree",
    "treegrid",
    "treeitem",
    // Graphics ARIA.
    "graphics-document",
    "graphics-object",
    "graphics-symbol",
    // DPUB-ARIA.
    "doc-abstract",
    "doc-acknowledgments",
    "doc-afterword",
    "doc-appendix",
    "doc-backlink",
    "doc-biblioentry",
    "doc-bibliography",
    "doc-biblioref",
    "doc-chapter",
    "doc-colophon",
    "doc-conclusion",
    "doc-cover",
    "doc-credit",
    "doc-credits",
    "doc-dedication",
    "doc-endnote",
    "doc-endnotes",
    "doc-epigraph",
    "doc-epilogue",
    "doc-errata",
    "doc-example",
    "doc-footnote",
    "doc-foreword",
    "doc-glossary",
    "doc-glossref",
    "doc-index",
    "doc-introduction",
    "doc-noteref",
    "doc-notice",
    "doc-pagebreak",
    "doc-pagefooter",
    "doc-pageheader",
    "doc-pagelist",
    "doc-part",
    "doc-preface",
    "doc-prologue",
    "doc-pullquote",
    "doc-qna",
    "doc-subtitle",
    "doc-tip",
    "doc-toc",
];

/// An open link or button, waiting for something that names it.
struct Unnamed {
    named: bool,
    example: String,
}

#[derive(Default)]
pub(crate) struct A11yScan {
    /// An `<html>` element with a language was seen.
    lang: bool,
    zoom_disabled: bool,
    /// Open elements that hide what they hold.
    hidden_depth: u32,
    /// Open `<label>` elements.
    label_depth: u32,
    label_for: HashSet<u64>,
    /// Fields with an `id` and nothing else naming them, with their example.
    pending_fields: Vec<(u64, String)>,
    link: Option<Unnamed>,
    button: Option<Unnamed>,
    ids: HashMap<u64, u8>,
    refs: Vec<(u64, String)>,
    counts: A11yCounts,
}

impl A11yScan {
    /// Every element start, before the handlers for particular tags. `skipped` is true inside
    /// `<template>`, `<script>` and `<noscript>`. Returns whether the element hides its content
    /// (the caller must call [`A11yScan::end_hidden`] at its end tag).
    pub(crate) fn element(&mut self, el: &Element<'_, '_>, tag: &str, skipped: bool) -> bool {
        if tag == "html" {
            let has = |name: &str| el.get_attribute(name).is_some_and(|v| !blank_attr(&v));
            self.lang |= has("lang") || has("xml:lang");
        }
        if skipped {
            return false;
        }
        if let Some(id) = el.get_attribute("id") {
            let id = id.trim();
            if !id.is_empty() {
                let h = xxh3_64(id.as_bytes());
                if let Some(n) = self.ids.get_mut(&h) {
                    *n = n.saturating_add(1);
                } else if self.ids.len() < MAX_IDS {
                    self.ids.insert(h, 1);
                }
            }
        }
        for attr in ["aria-labelledby", "aria-describedby"] {
            if let Some(v) = el.get_attribute(attr) {
                for token in v.split_ascii_whitespace() {
                    self.add_ref(token, el, tag);
                }
            }
        }
        let hides = hides(el);
        if self.hidden_depth > 0 || hides {
            if hides {
                self.hidden_depth += 1;
            }
            return hides;
        }
        if let Some(t) = el.get_attribute("tabindex")
            && t.trim().parse::<i64>().is_ok_and(|n| n > 0)
        {
            self.count(CheckId::A11yTabindexPositive, el, tag);
        }
        if let Some(role) = el.get_attribute("role") {
            let role = role.to_ascii_lowercase();
            let mut tokens = role.split_ascii_whitespace().peekable();
            if tokens.peek().is_some() && !tokens.any(|r| ROLES.contains(&r)) {
                self.count(CheckId::A11yRoleInvalid, el, tag);
            }
        }
        // Something inside an open link or button that names it.
        if self.link.is_some() || self.button.is_some() {
            let names = has_name_attr(el)
                || (tag == "img" && el.get_attribute("alt").is_some_and(|a| !blank_attr(&a)));
            if names {
                self.name_open();
            }
        }
        false
    }

    /// The end of an element [`A11yScan::element`] said hides its content.
    pub(crate) fn end_hidden(&mut self) {
        self.hidden_depth = self.hidden_depth.saturating_sub(1);
    }

    fn reachable(&self, skipped: bool) -> bool {
        !skipped && self.hidden_depth == 0
    }

    /// `<label>`: opens a wrapping label. Returns whether the caller must call
    /// [`A11yScan::end_label`] at its end.
    pub(crate) fn label(&mut self, el: &Element<'_, '_>, skipped: bool) -> bool {
        if skipped {
            return false;
        }
        if let Some(target) = el.get_attribute("for") {
            let target = target.trim();
            if !target.is_empty() {
                if self.label_for.len() < MAX_LABEL_FOR {
                    self.label_for.insert(xxh3_64(target.as_bytes()));
                }
                self.add_ref(target, el, "label");
            }
        }
        self.label_depth += 1;
        true
    }

    pub(crate) fn end_label(&mut self) {
        self.label_depth = self.label_depth.saturating_sub(1);
    }

    /// `<input>`, `<select>` and `<textarea>`.
    pub(crate) fn field(&mut self, el: &Element<'_, '_>, tag: &str, skipped: bool) {
        if !self.reachable(skipped) || hides(el) {
            return;
        }
        if tag == "input" {
            let kind = el
                .get_attribute("type")
                .map(|t| t.trim().to_ascii_lowercase())
                .unwrap_or_default();
            match kind.as_str() {
                "button" => {
                    let named = has_name_attr(el)
                        || el.get_attribute("value").is_some_and(|v| !blank_attr(&v));
                    if !named {
                        self.count(CheckId::A11yButtonUnnamed, el, tag);
                    }
                    return;
                }
                "image" => {
                    let named = has_name_attr(el)
                        || el.get_attribute("alt").is_some_and(|v| !blank_attr(&v));
                    if !named {
                        self.count(CheckId::A11yButtonUnnamed, el, tag);
                    }
                    return;
                }
                k if NOT_FIELDS.contains(&k) => return,
                _ => {}
            }
        }
        if has_name_attr(el) || self.label_depth > 0 {
            return;
        }
        let id = el
            .get_attribute("id")
            .map(|i| i.trim().to_owned())
            .unwrap_or_default();
        if id.is_empty() {
            self.count(CheckId::A11yFieldUnlabelled, el, tag);
        } else if self.pending_fields.len() < MAX_PENDING_FIELDS {
            self.pending_fields
                .push((xxh3_64(id.as_bytes()), example(el, tag)));
        }
    }

    /// `<a href>` and `<button>`: starts waiting for a name. Returns whether the caller must
    /// call [`A11yScan::end_named`] at its end tag.
    pub(crate) fn named(&mut self, el: &Element<'_, '_>, tag: &str, skipped: bool) -> bool {
        if !self.reachable(skipped) || hides(el) {
            return false;
        }
        let link = tag == "a";
        // An unclosed one ends where the next one starts.
        self.end_named(link);
        let open = Unnamed {
            named: has_name_attr(el),
            example: example(el, tag),
        };
        if link {
            self.link = Some(open);
        } else {
            self.button = Some(open);
        }
        true
    }

    /// The end of the open link (`link`) or button.
    pub(crate) fn end_named(&mut self, link: bool) {
        let slot = if link {
            &mut self.link
        } else {
            &mut self.button
        };
        let Some(open) = slot.take() else { return };
        if !open.named {
            let check = if link {
                CheckId::A11yLinkUnnamed
            } else {
                CheckId::A11yButtonUnnamed
            };
            self.bump(check, open.example);
        }
    }

    /// `<iframe>`.
    pub(crate) fn iframe(&mut self, el: &Element<'_, '_>, skipped: bool) {
        if !self.reachable(skipped) || hides(el) || has_name_attr(el) || tiny(el) {
            return;
        }
        self.count(CheckId::A11yIframeUntitled, el, "iframe");
    }

    /// `<meta name="viewport">`'s content.
    pub(crate) fn viewport(&mut self, el: &Element<'_, '_>, content: &str) {
        if self.zoom_disabled || !blocks_zoom(content) {
            return;
        }
        self.zoom_disabled = true;
        self.push_example(CheckId::A11yZoomDisabled, example(el, "meta"));
    }

    /// Visible text, outside skipped elements.
    pub(crate) fn text(&mut self, raw: &str) {
        if (self.link.is_some() || self.button.is_some())
            && self.hidden_depth == 0
            && !blank_text(raw)
        {
            self.name_open();
        }
    }

    fn name_open(&mut self) {
        for open in [&mut self.link, &mut self.button].into_iter().flatten() {
            open.named = true;
        }
    }

    fn add_ref(&mut self, target: &str, el: &Element<'_, '_>, tag: &str) {
        if self.refs.len() < MAX_REFS {
            self.refs
                .push((xxh3_64(target.as_bytes()), example(el, tag)));
        }
    }

    fn count(&mut self, check: CheckId, el: &Element<'_, '_>, tag: &str) {
        let n = self.slot(check);
        if *n >= MAX_A11Y_COUNT {
            return;
        }
        *n += 1;
        self.push_example(check, example(el, tag));
    }

    fn bump(&mut self, check: CheckId, example: String) {
        let n = self.slot(check);
        if *n >= MAX_A11Y_COUNT {
            return;
        }
        *n += 1;
        self.push_example(check, example);
    }

    fn slot(&mut self, check: CheckId) -> &mut u16 {
        let c = &mut self.counts;
        match check {
            CheckId::A11yFieldUnlabelled => &mut c.unlabelled_fields,
            CheckId::A11yLinkUnnamed => &mut c.unnamed_links,
            CheckId::A11yButtonUnnamed => &mut c.unnamed_buttons,
            CheckId::A11yIframeUntitled => &mut c.untitled_iframes,
            CheckId::A11yDuplicateIdRef => &mut c.duplicate_id_refs,
            CheckId::A11yTabindexPositive => &mut c.positive_tabindex,
            _ => &mut c.invalid_roles,
        }
    }

    fn push_example(&mut self, check: CheckId, html: String) {
        let ex = &mut self.counts.examples;
        let same = ex.iter().filter(|e| e.check == check.slug()).count();
        if same < EXAMPLES_PER_CHECK && ex.len() < MAX_A11Y_EXAMPLES {
            ex.push(A11yExample {
                check: check.slug().to_owned(),
                html,
            });
        }
    }

    /// The counts for the whole page, once it has ended.
    pub(crate) fn finish(&mut self) -> A11yCounts {
        self.end_named(true);
        self.end_named(false);
        for (id, ex) in std::mem::take(&mut self.pending_fields) {
            if !self.label_for.contains(&id) {
                self.bump(CheckId::A11yFieldUnlabelled, ex);
            }
        }
        for (id, ex) in std::mem::take(&mut self.refs) {
            if self.ids.get(&id).is_some_and(|n| *n > 1) {
                self.bump(CheckId::A11yDuplicateIdRef, ex);
            }
        }
        let mut out = std::mem::take(&mut self.counts);
        out.lang_missing = !self.lang;
        out.zoom_disabled = self.zoom_disabled;
        // Examples in check order, so a page reads the same whatever order it found them in.
        out.examples
            .sort_by_key(|e| CheckId::from_slug(&e.check).map(CheckId::bit));
        out
    }
}

/// `aria-label`, `aria-labelledby` or `title` with a value: a name of its own.
fn has_name_attr(el: &Element<'_, '_>) -> bool {
    ["aria-label", "aria-labelledby", "title"]
        .iter()
        .any(|a| el.get_attribute(a).is_some_and(|v| !blank_attr(&v)))
}

/// The element hides itself and what it holds from every visitor.
fn hides(el: &Element<'_, '_>) -> bool {
    if el.has_attribute("hidden") {
        return true;
    }
    if el
        .get_attribute("aria-hidden")
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("true"))
    {
        return true;
    }
    el.get_attribute("style").is_some_and(|s| {
        let s: String = s
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect::<String>()
            .to_ascii_lowercase();
        s.contains("display:none") || s.contains("visibility:hidden")
    })
}

/// An iframe sized to nothing (a tracking pixel), which no visitor sees.
fn tiny(el: &Element<'_, '_>) -> bool {
    ["width", "height"].iter().any(|a| {
        el.get_attribute(a).is_some_and(|v| {
            let v = v.trim().trim_end_matches("px").trim();
            v.parse::<f64>().is_ok_and(|n| n <= 1.0)
        })
    })
}

/// A viewport content that stops pinch zoom: `user-scalable=no` (or `0`, or `false`), or a
/// `maximum-scale` under 2.
pub(crate) fn blocks_zoom(content: &str) -> bool {
    content.split([',', ';']).any(|part| {
        let Some((key, value)) = part.split_once('=') else {
            return false;
        };
        let key = key.trim().to_ascii_lowercase();
        let value = value.trim().trim_matches(['"', '\'']).to_ascii_lowercase();
        match key.as_str() {
            "user-scalable" => matches!(value.as_str(), "no" | "0" | "false"),
            "maximum-scale" => value.parse::<f64>().is_ok_and(|n| n < 2.0),
            _ => false,
        }
    })
}

/// An attribute value with nothing in it once entities are decoded and whitespace dropped.
fn blank_attr(raw: &str) -> bool {
    blank_text(raw)
}

/// Text with nothing in it but whitespace (`&nbsp;` included).
fn blank_text(raw: &str) -> bool {
    if raw.contains('&') {
        htmlize::unescape(raw).chars().all(char::is_whitespace)
    } else {
        raw.chars().all(char::is_whitespace)
    }
}

/// The element's start tag, short: its name and the attributes that help find it.
fn example(el: &Element<'_, '_>, tag: &str) -> String {
    let mut out = format!("<{tag}");
    for name in EXAMPLE_ATTRS {
        if name == "content" && tag != "meta" {
            continue;
        }
        if let Some(v) = el.get_attribute(name) {
            let v = htmlize::unescape_attribute(&v);
            let v: String = v.chars().filter(|c| !c.is_control()).collect();
            let v = v.split_whitespace().collect::<Vec<_>>().join(" ");
            let short: String = v.chars().take(MAX_EXAMPLE_VALUE).collect();
            let cut = if short.len() < v.len() { "…" } else { "" };
            out.push_str(&format!(" {name}=\"{short}{cut}\""));
        }
        if out.chars().count() >= MAX_A11Y_EXAMPLE_CHARS {
            break;
        }
    }
    let mut out: String = out.chars().take(MAX_A11Y_EXAMPLE_CHARS - 1).collect();
    out.push('>');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zoom() {
        assert!(blocks_zoom("width=device-width, user-scalable=no"));
        assert!(blocks_zoom("width=device-width,user-scalable=0"));
        assert!(blocks_zoom("width=device-width, maximum-scale=1"));
        assert!(blocks_zoom("width=device-width, maximum-scale=1.5"));
        assert!(!blocks_zoom("width=device-width, initial-scale=1"));
        assert!(!blocks_zoom("width=device-width, maximum-scale=2"));
        assert!(!blocks_zoom(
            "width=device-width, maximum-scale=5, user-scalable=yes"
        ));
        assert!(!blocks_zoom(""));
    }

    #[test]
    fn roles_are_unique_and_lower_case() {
        let set: HashSet<&str> = ROLES.iter().copied().collect();
        assert_eq!(set.len(), ROLES.len());
        assert!(ROLES.iter().all(|r| *r == r.to_ascii_lowercase()));
        for abstract_role in ["widget", "landmark", "command", "roletype", "structure"] {
            assert!(!set.contains(abstract_role));
        }
    }
}
