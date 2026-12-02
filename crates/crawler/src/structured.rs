//! Structured data in the streaming pass: JSON-LD blocks (parsed when their `<script>` ends),
//! Microdata (`itemscope`, `itemtype`, `itemprop`) and RDFa Lite (`vocab`, `typeof`,
//! `property`, `resource`), read into one [`Graph`] that [`codoseo_core::structured::validate`]
//! checks at the end of the page.
//!
//! Microdata and RDFa nest by the element tree, which a streaming parser doesn't build, so this
//! keeps its own stack of open elements from the first element that carries one of those
//! attributes on (pages without them pay only the attribute lookups). lol_html calls no end-tag
//! handler for an element the HTML parser closes implicitly (an `<li>` closed by the next
//! `<li>`, a `<p>` closed by a `<div>`), so the stack applies those rules itself, as the HTML
//! parser does for the elements that can be left open.
//!
//! Left out on purpose: Microdata `itemref` (an item using it is marked partial, so nothing is
//! said to be missing from it, and an `itemprop` outside every item is not reported on a page
//! that uses `itemref`); RDFa beyond Lite (`about`, `rel` and `rev` mark the item partial and
//! prefixes other than `schema:` are another vocabulary); values are read for presence and kept
//! short, never in full.

use codoseo_core::structured::model::{
    Graph, Limits, Node, Term, Unreadable, Value, schema_local, schema_term, short_text,
};
use codoseo_core::structured::{Format, PageStructured, jsonld, validate};
use lol_html::html_content::Element;

/// JSON-LD read into the graph per page, all blocks together, and per block. A block is parsed
/// into a JSON tree first, which can take several times its size in memory, so the per-block
/// limit bounds that. Blocks past either are still checked for valid JSON (`jsonld_invalid`)
/// but not read, and the page notes that only part of its structured data was checked.
const MAX_JSONLD_READ: usize = 1024 * 1024;
const MAX_JSONLD_BLOCK: usize = 256 * 1024;
/// Open elements tracked at once.
const MAX_OPEN: usize = 512;
/// `itemprop` names kept per element.
const MAX_NAMES: usize = 4;
/// Bytes of text kept while an element's text value streams in.
const MAX_CAPTURE: usize = 256;

/// The elements whose implied end tags matter for nesting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tag {
    Li,
    List,
    P,
    Dt,
    Dd,
    Dl,
    Tr,
    Cell,
    Table,
    Section,
    Option,
    Optgroup,
    Select,
    Button,
    Heading,
    Other,
}

fn tag_of(name: &str) -> Tag {
    match name {
        "li" => Tag::Li,
        "ul" | "ol" | "menu" => Tag::List,
        "p" => Tag::P,
        "dt" => Tag::Dt,
        "dd" => Tag::Dd,
        "dl" => Tag::Dl,
        "tr" => Tag::Tr,
        "td" | "th" => Tag::Cell,
        "table" => Tag::Table,
        "tbody" | "thead" | "tfoot" => Tag::Section,
        "option" => Tag::Option,
        "optgroup" => Tag::Optgroup,
        "select" => Tag::Select,
        "button" => Tag::Button,
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => Tag::Heading,
        _ => Tag::Other,
    }
}

/// Starting one of these closes an open `<p>`, as the HTML parser does.
fn closes_p(name: &str) -> bool {
    matches!(
        name,
        "address"
            | "article"
            | "aside"
            | "blockquote"
            | "center"
            | "details"
            | "dialog"
            | "dir"
            | "div"
            | "dl"
            | "fieldset"
            | "figcaption"
            | "figure"
            | "footer"
            | "form"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "header"
            | "hgroup"
            | "hr"
            | "li"
            | "dd"
            | "dt"
            | "main"
            | "menu"
            | "nav"
            | "ol"
            | "p"
            | "pre"
            | "section"
            | "summary"
            | "table"
            | "ul"
            | "xmp"
            | "listing"
            | "plaintext"
    )
}

/// A text value streaming in: the element's text becomes the value of `names` on `node`.
struct Capture {
    node: u32,
    names: Vec<Term>,
    buf: String,
}

struct Open {
    seq: u32,
    tag: Tag,
    /// The Microdata item this element starts.
    item: Option<u32>,
    /// The RDFa subject this element starts.
    subject: Option<u32>,
    /// `vocab` on this element: `Some(true)` for Schema.org.
    vocab: Option<bool>,
    capture: Option<Capture>,
}

impl Open {
    fn plain(seq: u32, tag: Tag) -> Open {
        Open {
            seq,
            tag,
            item: None,
            subject: None,
            vocab: None,
            capture: None,
        }
    }
}

pub(crate) struct StructuredReader {
    graph: Graph,
    limits: Limits,
    jsonld_read: usize,
    /// Tracking open elements: an element with a Microdata or RDFa attribute has been seen.
    active: bool,
    stack: Vec<Open>,
    seq: u32,
    /// `itemprop` names found outside every item, reported unless the page uses `itemref`.
    orphans: Vec<Box<str>>,
    itemref: bool,
    /// Elements seen, and the stack position of the one pushed for the current element.
    element_no: u64,
    pushed: Option<(u64, usize)>,
}

impl StructuredReader {
    pub(crate) fn new() -> StructuredReader {
        StructuredReader {
            graph: Graph::default(),
            limits: Limits::DEFAULT,
            jsonld_read: 0,
            active: false,
            stack: Vec::new(),
            seq: 0,
            orphans: Vec::new(),
            itemref: false,
            element_no: 0,
            pushed: None,
        }
    }

    /// A JSON-LD block that parsed, `len` bytes of it.
    pub(crate) fn json_ld(&mut self, value: &serde_json::Value, len: usize) {
        if self.jsonld_read + len > MAX_JSONLD_READ {
            self.graph.truncated = true;
            return;
        }
        self.jsonld_read += len;
        jsonld::read_block(&mut self.graph, value, &self.limits);
    }

    /// Whether a block of `len` bytes would still be read into the graph. One that wouldn't
    /// marks the page's structured data as only partly checked.
    pub(crate) fn wants_json_ld(&mut self, len: usize) -> bool {
        let ok = len <= MAX_JSONLD_BLOCK && self.jsonld_read + len <= MAX_JSONLD_READ;
        if !ok {
            self.graph.truncated = true;
        }
        ok
    }

    /// Any element starts (the document-wide handler). `tag` is its lower-cased name. Once a
    /// Microdata or RDFa attribute has been seen, every element that can have content is
    /// tracked; returns the sequence number to pass to [`StructuredReader::end`] when it ends.
    pub(crate) fn element(&mut self, el: &Element<'_, '_>, tag: &str) -> Option<u32> {
        self.element_no = self.element_no.wrapping_add(1);
        self.pushed = None;
        if !self.active {
            return None;
        }
        let t = tag_of(tag);
        self.implied_close(t, tag);
        self.push(el, t)
    }

    /// An element with a Microdata or RDFa attribute starts, after [`StructuredReader::element`]
    /// saw it (lol_html runs the handlers in that order). `in_template` is true inside
    /// `<template>`, whose content is not part of the page. Returns a sequence number to pass to
    /// [`StructuredReader::end`] when this element starts the tracking.
    pub(crate) fn attributes(
        &mut self,
        el: &Element<'_, '_>,
        tag: &str,
        in_template: bool,
    ) -> Option<u32> {
        let mut seq = None;
        if !self.active {
            // A lone `property` is Open Graph's and other prefixed vocabularies' (`og:title`)
            // or a property of the page itself: nothing to read until an item starts.
            let starts = ["itemscope", "itemtype", "itemprop", "typeof", "vocab"]
                .iter()
                .any(|a| el.has_attribute(a));
            if !starts || in_template {
                return None;
            }
            self.active = true;
            let t = tag_of(tag);
            self.implied_close(t, tag);
            seq = self.push(el, t);
        }
        if in_template {
            return seq;
        }
        // This element's own entry, taken off the stack while it is read so the items around it
        // are its parents; a void element has none.
        let at = self
            .pushed
            .filter(|(no, _)| *no == self.element_no)
            .map(|(_, at)| at);
        let mut open = match at {
            Some(at) => std::mem::replace(&mut self.stack[at], Open::plain(0, Tag::Other)),
            None => Open::plain(0, tag_of(tag)),
        };
        self.microdata(el, tag, &mut open);
        self.rdfa(el, tag, &mut open);
        match at {
            Some(at) => self.stack[at] = open,
            None => {
                // Nothing inside: a text value is empty.
                if let Some(c) = open.capture.take() {
                    self.finish_capture(c);
                }
            }
        }
        seq
    }

    /// Tracks an element that can have content.
    fn push(&mut self, el: &Element<'_, '_>, tag: Tag) -> Option<u32> {
        if !el.can_have_content() || el.is_self_closing() || self.stack.len() >= MAX_OPEN {
            return None;
        }
        self.seq = self.seq.wrapping_add(1);
        self.pushed = Some((self.element_no, self.stack.len()));
        self.stack.push(Open::plain(self.seq, tag));
        Some(self.seq)
    }

    /// The element `seq` ended: it and everything opened inside it are closed.
    pub(crate) fn end(&mut self, seq: u32) {
        if let Some(at) = self.stack.iter().rposition(|o| o.seq == seq) {
            self.close_from(at);
        }
    }

    /// Text inside the page body (not script or style).
    pub(crate) fn text(&mut self, raw: &str) {
        for open in &mut self.stack {
            if let Some(c) = &mut open.capture
                && c.buf.len() < MAX_CAPTURE
            {
                let room = MAX_CAPTURE - c.buf.len();
                let mut cut = raw.len().min(room);
                while !raw.is_char_boundary(cut) {
                    cut -= 1;
                }
                c.buf.push_str(&raw[..cut]);
            }
        }
    }

    /// The page ended: closes what is open and checks everything read.
    pub(crate) fn finish(mut self) -> PageStructured {
        self.close_from(0);
        if !self.itemref {
            for name in std::mem::take(&mut self.orphans) {
                self.graph.note(Unreadable::MicrodataPropWithoutScope(name));
            }
        }
        validate(&self.graph)
    }

    /// Pops the open elements the start of `tag` closes implicitly.
    fn implied_close(&mut self, t: Tag, name: &str) {
        let target = |stack: &[Open], wanted: &[Tag], stop: &[Tag]| -> Option<usize> {
            for (i, o) in stack.iter().enumerate().rev() {
                if wanted.contains(&o.tag) {
                    return Some(i);
                }
                if stop.contains(&o.tag) {
                    return None;
                }
            }
            None
        };
        let mut close = None;
        if closes_p(name) {
            close = target(
                &self.stack,
                &[Tag::P],
                &[Tag::Button, Tag::Table, Tag::Cell, Tag::Select],
            );
        }
        let more = match t {
            Tag::Li => target(&self.stack, &[Tag::Li], &[Tag::List, Tag::Table, Tag::Cell]),
            Tag::Dt | Tag::Dd => target(
                &self.stack,
                &[Tag::Dt, Tag::Dd],
                &[Tag::Dl, Tag::Table, Tag::Cell],
            ),
            Tag::Tr => target(&self.stack, &[Tag::Tr], &[Tag::Table]),
            Tag::Cell => target(&self.stack, &[Tag::Cell], &[Tag::Tr, Tag::Table]),
            Tag::Section => target(&self.stack, &[Tag::Section], &[Tag::Table]),
            Tag::Option => target(&self.stack, &[Tag::Option], &[Tag::Select, Tag::Optgroup]),
            Tag::Optgroup => target(&self.stack, &[Tag::Option, Tag::Optgroup], &[Tag::Select]),
            // A heading directly inside a heading closes it.
            Tag::Heading => match self.stack.last() {
                Some(o) if o.tag == Tag::Heading => Some(self.stack.len() - 1),
                _ => None,
            },
            _ => None,
        };
        // A new row or table section also ends the open cells and rows below it.
        let more = match (t, more) {
            (Tag::Tr | Tag::Section, None) => target(&self.stack, &[Tag::Cell], &[Tag::Table]),
            (Tag::Section, Some(i)) => Some(i),
            (_, m) => m,
        };
        let at = match (close, more) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        if let Some(at) = at {
            self.close_from(at);
        }
    }

    fn close_from(&mut self, at: usize) {
        while self.stack.len() > at {
            let open = self.stack.pop().expect("length checked");
            if let Some(c) = open.capture {
                self.finish_capture(c);
            }
        }
    }

    fn finish_capture(&mut self, c: Capture) {
        let text = htmlize::unescape(&c.buf);
        let value = short_text(&text, self.limits.text);
        for name in c.names {
            self.graph
                .add_prop(c.node, name, Value::Text(value.clone()), &self.limits);
        }
    }

    fn nearest_item(&self) -> Option<u32> {
        self.stack.iter().rev().find_map(|o| o.item)
    }

    fn nearest_subject(&self) -> Option<u32> {
        self.stack.iter().rev().find_map(|o| o.subject)
    }

    fn schema_vocab(&self, own: Option<bool>) -> Option<bool> {
        own.or_else(|| self.stack.iter().rev().find_map(|o| o.vocab))
    }

    fn microdata(&mut self, el: &Element<'_, '_>, tag: &str, open: &mut Open) {
        let scope = el.has_attribute("itemscope");
        let itemtype = el.get_attribute("itemtype");
        let itemprop = el.get_attribute("itemprop");
        if el.has_attribute("itemref") {
            self.itemref = true;
        }
        let names: Vec<Term> = itemprop
            .as_deref()
            .map(|p| {
                p.split_ascii_whitespace()
                    .take(MAX_NAMES)
                    .map(|n| match schema_local(n) {
                        Some(local) => schema_term(local, false),
                        None if n.contains(':') => Term::Other,
                        None => schema_term(n, false),
                    })
                    .collect()
            })
            .unwrap_or_default();
        let parent = self.nearest_item();
        if itemprop.is_some() && parent.is_none() && self.orphans.len() < 10 {
            let shown = short_text(itemprop.as_deref().unwrap_or(""), 60);
            if !self.orphans.contains(&shown) {
                self.orphans.push(shown);
            }
        }
        if scope {
            let mut node = Node::new(Format::Microdata);
            node.partial = el.has_attribute("itemref");
            node.id = el.get_attribute("itemid").map(|v| short_text(&v, 200));
            if let Some(types) = itemtype.as_deref() {
                if types.trim().is_empty() {
                    self.graph.note(Unreadable::MicrodataBadType("".into()));
                }
                for t in types.split_ascii_whitespace().take(8) {
                    if !t.contains(':') {
                        // `Product` or `/Product`: not an absolute address, so no type at all.
                        self.graph
                            .note(Unreadable::MicrodataBadType(short_text(t, 60)));
                        node.types.push(Term::Other);
                    } else if let (true, Some(local)) = (t.contains("://"), schema_local(t)) {
                        node.types.push(schema_term(local, true));
                    } else {
                        node.types.push(Term::Other);
                    }
                }
            }
            let Some(i) = self.graph.push(node, &self.limits) else {
                if let Some(p) = parent {
                    self.graph.node_mut(p).partial = true;
                }
                return;
            };
            match parent {
                Some(p) if !names.is_empty() => {
                    for name in names {
                        self.graph.add_prop(p, name, Value::Node(i), &self.limits);
                    }
                }
                _ => self.graph.roots.push(i),
            }
            open.item = Some(i);
            return;
        }
        if let Some(t) = itemtype {
            self.graph
                .note(Unreadable::MicrodataTypeWithoutScope(short_text(&t, 60)));
        }
        let (Some(p), false) = (parent, names.is_empty()) else {
            return;
        };
        let attr = |a: &str| el.get_attribute(a);
        let value = match tag {
            "meta" => Some(attr("content").unwrap_or_default()),
            "a" | "area" | "link" => attr("href"),
            "audio" | "embed" | "iframe" | "img" | "source" | "track" | "video" => attr("src"),
            "object" => attr("data"),
            "data" | "meter" => attr("value"),
            "time" => attr("datetime"),
            _ => None,
        };
        match value {
            Some(v) => {
                let v = short_text(&v, self.limits.text);
                for name in names {
                    self.graph
                        .add_prop(p, name, Value::Text(v.clone()), &self.limits);
                }
            }
            None => {
                open.capture = Some(Capture {
                    node: p,
                    names,
                    buf: String::new(),
                })
            }
        }
    }

    fn rdfa(&mut self, el: &Element<'_, '_>, tag: &str, open: &mut Open) {
        if let Some(v) = el.get_attribute("vocab") {
            open.vocab = Some(codoseo_core::structured::jsonld::is_schema_context(&v));
        }
        let typeof_ = el.get_attribute("typeof");
        let property = el.get_attribute("property");
        if typeof_.is_none() && property.is_none() {
            return;
        }
        let vocab = self.schema_vocab(open.vocab);
        let resolve = |t: &str, is_type: bool| match schema_local(t) {
            Some(local) => Some(schema_term(local, is_type)),
            None if t.contains(':') => Some(Term::Other),
            None if vocab == Some(true) => Some(schema_term(t, is_type)),
            None => None,
        };
        let names: Vec<Term> = property
            .as_deref()
            .map(|p| {
                p.split_ascii_whitespace()
                    .take(MAX_NAMES)
                    .filter_map(|t| resolve(t, false))
                    .filter(|t| matches!(t, Term::Schema(_)))
                    .collect()
            })
            .unwrap_or_default();
        let parent = self.nearest_subject();
        if let Some(types) = typeof_.as_deref() {
            let mut node = Node::new(Format::Rdfa);
            for t in types.split_ascii_whitespace().take(8) {
                match resolve(t, true) {
                    Some(term) => node.types.push(term),
                    None => {
                        if vocab.is_none() {
                            self.graph.note(Unreadable::RdfaNoVocab(short_text(t, 60)));
                        }
                        node.types.push(Term::Other);
                    }
                }
            }
            // Beyond RDFa Lite the subject or its properties can come from elsewhere.
            node.partial = ["about", "rel", "rev"].iter().any(|a| el.has_attribute(a));
            let Some(i) = self.graph.push(node, &self.limits) else {
                return;
            };
            match parent {
                Some(p) if !names.is_empty() => {
                    for name in names {
                        self.graph.add_prop(p, name, Value::Node(i), &self.limits);
                    }
                }
                _ => self.graph.roots.push(i),
            }
            open.subject = Some(i);
            return;
        }
        // A property of the page itself (no typeof around it), or of another vocabulary.
        let Some(p) = parent else { return };
        if names.is_empty() {
            return;
        }
        if ["rel", "rev"].iter().any(|a| el.has_attribute(a)) {
            self.graph.node_mut(p).partial = true;
            return;
        }
        let attr = |a: &str| el.get_attribute(a);
        let value = attr("content")
            .or_else(|| attr("resource"))
            .or_else(|| attr("href"))
            .or_else(|| attr("src"))
            .or_else(|| {
                if tag == "time" {
                    attr("datetime")
                } else {
                    None
                }
            });
        match value {
            Some(v) => {
                let v = short_text(&v, self.limits.text);
                for name in names {
                    self.graph
                        .add_prop(p, name, Value::Text(v.clone()), &self.limits);
                }
            }
            None => {
                // Microdata may already be reading this element's text.
                match &mut open.capture {
                    Some(c) if c.node == p => c.names.extend(names),
                    Some(_) => {}
                    None => {
                        open.capture = Some(Capture {
                            node: p,
                            names,
                            buf: String::new(),
                        })
                    }
                }
            }
        }
    }
}
