//! The structured data of one page, whatever its format, as a small graph of items. The
//! extractor builds it (JSON-LD here in [`super::jsonld`], Microdata and RDFa in the crawler's
//! streaming pass) and [`super::validate`] reads it. Everything in it is bounded: see
//! [`Limits`].

use super::Format;

/// How much of a page's structured data is read. A hostile or huge page stops at these and the
/// rest is skipped; an item cut short is marked [`Node::partial`] so no rule reports something
/// as missing that was only not read.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// Items (nested ones included) per page, all formats together.
    pub nodes: usize,
    /// Properties kept per item.
    pub props: usize,
    /// Values kept per property (array elements).
    pub values: usize,
    /// Nesting depth below a top-level item.
    pub depth: usize,
    /// Bytes kept of a text value.
    pub text: usize,
}

impl Limits {
    pub const DEFAULT: Limits = Limits {
        nodes: 400,
        props: 120,
        values: 50,
        depth: 24,
        text: 80,
    };
}

/// A type or property name, resolved against its vocabulary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Term {
    /// A Schema.org term, by its local name (`Product`, `offers`), as written.
    Schema(Box<str>),
    /// A term of another vocabulary (an IRI or prefixed name not from Schema.org, or a term the
    /// page's own JSON-LD context defines). Never judged.
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    /// A literal: text, a number, a date, an address. Cut at [`Limits::text`] bytes.
    Text(Box<str>),
    /// A nested item, by its index in [`Graph::nodes`].
    Node(u32),
    /// A reference to an item described elsewhere (a JSON-LD `{"@id": ...}`), by its id.
    Ref(Box<str>),
    /// A value that was there but not read because a limit was reached.
    Skipped,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prop {
    pub name: Term,
    pub value: Value,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    pub format: Format,
    /// Its identifier (JSON-LD `@id`, Microdata `itemid`), cut short, for references to it.
    pub id: Option<Box<str>>,
    pub types: Vec<Term>,
    pub props: Vec<Prop>,
    /// Some of the item's properties may not be here: a limit cut it short, or the format lets
    /// it take properties from elsewhere on the page (Microdata `itemref`, RDFa `about` or
    /// `rel`). Rules don't report a missing property on it.
    pub partial: bool,
    /// Its properties are not judged against Schema.org: the item also has a type from another
    /// vocabulary (`additionalType`, or a JSON-LD context that defines its own terms).
    pub other_terms: bool,
}

impl Node {
    pub fn new(format: Format) -> Node {
        Node {
            format,
            id: None,
            types: Vec::new(),
            props: Vec::new(),
            partial: false,
            other_terms: false,
        }
    }

    /// The Schema.org type names, as written.
    pub fn schema_types(&self) -> impl Iterator<Item = &str> {
        self.types.iter().filter_map(|t| match t {
            Term::Schema(n) => Some(&**n),
            Term::Other => None,
        })
    }

    /// The values of the Schema.org property `name`.
    pub fn values<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Value> + 'a {
        self.props.iter().filter_map(move |p| match &p.name {
            Term::Schema(n) if &**n == name => Some(&p.value),
            _ => None,
        })
    }

    /// The item has a value for `name`.
    pub fn has(&self, name: &str) -> bool {
        self.values(name).next().is_some()
    }
}

/// A problem with the markup itself, found while reading it: it can't be read as written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unreadable {
    /// A JSON-LD item with a `@type` but no `@context`, so its terms mean nothing.
    JsonLdNoContext,
    /// `itemscope` with an `itemtype` that is empty or not a full address.
    MicrodataBadType(Box<str>),
    /// `itemtype` on an element without `itemscope`: the type is ignored.
    MicrodataTypeWithoutScope(Box<str>),
    /// `itemprop` outside any `itemscope`: the value belongs to no item.
    MicrodataPropWithoutScope(Box<str>),
    /// RDFa `typeof` with a bare term and no `vocab` to say what it means.
    RdfaNoVocab(Box<str>),
}

/// The structured data of one page.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Graph {
    pub nodes: Vec<Node>,
    /// The top-level items, in page order: JSON-LD objects at the top of a block or in its
    /// `@graph`, Microdata items that are no other item's property, RDFa subjects likewise.
    pub roots: Vec<u32>,
    pub unreadable: Vec<Unreadable>,
    /// A limit stopped the reading somewhere.
    pub truncated: bool,
}

/// Markup problems kept per page.
const MAX_UNREADABLE: usize = 20;

impl Graph {
    /// Adds an item; `None` (and [`Graph::truncated`]) when the page already has as many as
    /// `limits` allow.
    pub fn push(&mut self, node: Node, limits: &Limits) -> Option<u32> {
        if self.nodes.len() >= limits.nodes {
            self.truncated = true;
            return None;
        }
        self.nodes.push(node);
        u32::try_from(self.nodes.len() - 1).ok()
    }

    pub fn node(&self, i: u32) -> &Node {
        &self.nodes[i as usize]
    }

    pub fn node_mut(&mut self, i: u32) -> &mut Node {
        &mut self.nodes[i as usize]
    }

    /// Adds a property value to item `i`, within `limits`. A property over the limit marks the
    /// item partial.
    pub fn add_prop(&mut self, i: u32, name: Term, value: Value, limits: &Limits) {
        let node = self.node_mut(i);
        if node.props.len() >= limits.props {
            node.partial = true;
            return;
        }
        node.props.push(Prop { name, value });
    }

    pub fn note(&mut self, problem: Unreadable) {
        if self.unreadable.len() < MAX_UNREADABLE && !self.unreadable.contains(&problem) {
            self.unreadable.push(problem);
        }
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty() && self.unreadable.is_empty()
    }
}

/// Longest type or property name kept; a longer one is cut (and so never a Schema.org term).
pub const MAX_NAME: usize = 100;

/// A Schema.org type (`is_type`) or property, spelled as the vocabulary spells it when it is
/// there in another letter case (Google reads `product` as Product), else as written (cut to
/// [`MAX_NAME`]).
pub fn schema_term(name: &str, is_type: bool) -> Term {
    match super::vocab::canonical(name, is_type) {
        Some(c) => Term::Schema(c.into()),
        None => Term::Schema(short_text(name, MAX_NAME)),
    }
}

/// `text` cut to at most `max` bytes on a character boundary, with whitespace collapsed and
/// control characters (NUL included) dropped.
pub fn short_text(text: &str, max: usize) -> Box<str> {
    let mut out = String::with_capacity(text.len().min(max));
    for word in text.split_whitespace() {
        if !out.is_empty() {
            if out.len() + 1 > max {
                break;
            }
            out.push(' ');
        }
        for ch in word.chars().filter(|c| !c.is_control()) {
            if out.len() + ch.len_utf8() > max {
                return out.into_boxed_str();
            }
            out.push(ch);
        }
    }
    out.into_boxed_str()
}

/// The Schema.org local name in a type or property written as a full address
/// (`https://schema.org/Product`, `http://www.schema.org/name`) or with the `schema:` prefix.
pub fn schema_local(term: &str) -> Option<&str> {
    let t = term.trim();
    if let Some(rest) = t.strip_prefix("schema:") {
        return (!rest.is_empty() && !rest.starts_with('/')).then_some(rest);
    }
    let rest = t
        .strip_prefix("https://")
        .or_else(|| t.strip_prefix("http://"))?;
    let rest = rest.strip_prefix("www.").unwrap_or(rest);
    let name = rest.strip_prefix("schema.org/")?;
    let name = name.trim_end_matches('/');
    (!name.is_empty() && !name.contains(['/', '#', '?'])).then_some(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema_addresses() {
        assert_eq!(schema_local("https://schema.org/Product"), Some("Product"));
        assert_eq!(schema_local("http://schema.org/Product/"), Some("Product"));
        assert_eq!(schema_local("http://www.schema.org/name"), Some("name"));
        assert_eq!(schema_local("schema:offers"), Some("offers"));
        assert_eq!(schema_local("https://schema.org/"), None);
        assert_eq!(schema_local("https://example.com/Product"), None);
        assert_eq!(schema_local("og:title"), None);
        assert_eq!(schema_local("Product"), None);
    }

    #[test]
    fn text_is_cut_on_a_character_boundary() {
        assert_eq!(&*short_text("  a   b\n c ", 80), "a b c");
        assert_eq!(&*short_text("ééééé", 5), "éé");
        assert_eq!(&*short_text("abc def", 5), "abc d");
        assert_eq!(&*short_text("a\u{0}b", 80), "ab");
    }
}
