//! JSON-LD blocks into the page's [`Graph`]: `@context` (Schema.org as a string, in an array,
//! or as an object's `@vocab`), `@type` (a string or an array), `@graph`, arrays, nested
//! objects, `@value`, `@list` and `@set` and `{"@id": ...}` references. Bounded by [`Limits`].

use serde_json::{Map, Value as Json};

use super::Format;
use super::model::{
    Graph, Limits, Node, Term, Unreadable, Value, schema_local, schema_term, short_text,
};

/// What the active `@context` says about bare terms.
#[derive(Debug, Clone, Default)]
struct Ctx {
    /// A context is in force.
    any: bool,
    /// Bare terms are Schema.org terms.
    schema: bool,
    /// The context also defines terms of its own, or loads one we can't read: properties are not
    /// judged against Schema.org.
    opaque: bool,
    /// Terms an object context defines; they are not Schema.org's.
    own: Vec<String>,
}

/// Whether a context address is Schema.org's: `https://schema.org`, `http://schema.org/`,
/// `https://schema.org/docs/jsonldcontext.json` and the like (any case, `www.` or not).
pub fn is_schema_context(s: &str) -> bool {
    let s = s.trim().to_ascii_lowercase();
    let rest = s
        .strip_prefix("https://")
        .or_else(|| s.strip_prefix("http://"))
        .unwrap_or(&s);
    let rest = rest.strip_prefix("www.").unwrap_or(rest);
    let Some(path) = rest.strip_prefix("schema.org") else {
        return false;
    };
    matches!(
        path.trim_end_matches('/'),
        "" | "/docs/jsonldcontext.json" | "/docs/jsonldcontext.jsonld"
    )
}

fn resolve(value: &Json, parent: &Ctx) -> Ctx {
    match value {
        Json::Null => Ctx::default(),
        Json::String(s) => {
            let mut c = parent.clone();
            c.any = true;
            if is_schema_context(s) {
                c.schema = true;
            } else {
                // A remote context we don't load: its terms are unknown.
                c.opaque = true;
            }
            c
        }
        Json::Array(items) => items.iter().fold(parent.clone(), |c, v| resolve(v, &c)),
        Json::Object(map) => {
            let mut c = parent.clone();
            c.any = true;
            for (k, v) in map {
                if k == "@vocab" {
                    c.schema = v.as_str().is_some_and(is_schema_context);
                    if !c.schema {
                        c.opaque = true;
                    }
                } else if !k.starts_with('@') {
                    // A prefix that names Schema.org (`"schema": "https://schema.org/"`) adds
                    // nothing: `schema:` names are read as Schema.org's anyway.
                    if v.as_str().is_some_and(is_schema_context) {
                        continue;
                    }
                    if c.own.len() < 64 {
                        c.own.push(k.clone());
                    }
                    c.opaque = true;
                }
            }
            c
        }
        _ => parent.clone(),
    }
}

/// Longest `@id` kept.
const MAX_ID: usize = 200;

/// A type (`is_type`) or property name under the context `ctx`.
fn term(s: &str, ctx: &Ctx, is_type: bool) -> Term {
    if let Some(local) = schema_local(s) {
        return schema_term(local, is_type);
    }
    if s.contains(':') || s.starts_with('@') || ctx.own.iter().any(|t| t == s) {
        return Term::Other;
    }
    if ctx.schema {
        schema_term(s, is_type)
    } else {
        Term::Other
    }
}

struct Reader<'g> {
    graph: &'g mut Graph,
    limits: Limits,
}

/// Adds the items of one parsed JSON-LD block to `graph`.
pub fn read_block(graph: &mut Graph, block: &Json, limits: &Limits) {
    let mut r = Reader {
        graph,
        limits: *limits,
    };
    r.top(block, &Ctx::default());
}

impl Reader<'_> {
    fn top(&mut self, v: &Json, ctx: &Ctx) {
        match v {
            Json::Array(items) => {
                for item in items {
                    self.top(item, ctx);
                }
            }
            Json::Object(map) => {
                let ctx = match map.get("@context") {
                    Some(c) => resolve(c, ctx),
                    None => ctx.clone(),
                };
                if let Some(graph) = map.get("@graph") {
                    let items: &[Json] = match graph {
                        Json::Array(items) => items,
                        other => std::slice::from_ref(other),
                    };
                    for item in items {
                        if let Json::Object(m) = item {
                            self.root(m, &ctx);
                        }
                    }
                }
                if map.contains_key("@type") || map.keys().any(|k| !k.starts_with('@')) {
                    self.root(map, &ctx);
                }
            }
            _ => {}
        }
    }

    fn root(&mut self, map: &Map<String, Json>, ctx: &Ctx) {
        let own = map.get("@context").map(|c| resolve(c, ctx));
        let in_force = own.as_ref().unwrap_or(ctx);
        // Still listed, so the page shows what it has, but nothing in it is judged.
        if !in_force.any && map.contains_key("@type") {
            self.graph.note(Unreadable::JsonLdNoContext);
        }
        if let Value::Node(i) = self.object(map, ctx, 0) {
            self.graph.roots.push(i);
        }
    }

    fn object(&mut self, map: &Map<String, Json>, parent: &Ctx, depth: usize) -> Value {
        let ctx_owned;
        let ctx = match map.get("@context") {
            Some(c) => {
                ctx_owned = resolve(c, parent);
                &ctx_owned
            }
            None => parent,
        };
        if let Some(v) = map.get("@value") {
            return match v {
                Json::String(s) => Value::Text(short_text(s, self.limits.text)),
                Json::Null => Value::Skipped,
                other => Value::Text(short_text(&other.to_string(), self.limits.text)),
            };
        }
        let keys = map.keys().filter(|k| *k != "@context");
        let mut only_id = false;
        let mut n = 0;
        for k in keys {
            n += 1;
            only_id = k == "@id";
        }
        let id = map
            .get("@id")
            .and_then(Json::as_str)
            .map(|s| short_text(s, MAX_ID));
        if n == 1 && only_id {
            return Value::Ref(id.unwrap_or_default());
        }
        if depth > self.limits.depth {
            self.graph.truncated = true;
            return Value::Skipped;
        }
        let mut node = Node::new(Format::JsonLd);
        node.id = id;
        node.other_terms = ctx.opaque;
        if !ctx.any {
            node.other_terms = true;
        }
        match map.get("@type") {
            Some(Json::String(s)) => node.types.push(term(s, ctx, true)),
            Some(Json::Array(a)) => {
                for t in a.iter().filter_map(Json::as_str).take(8) {
                    node.types.push(term(t, ctx, true));
                }
            }
            _ => {}
        }
        let Some(i) = self.graph.push(node, &self.limits) else {
            return Value::Skipped;
        };
        for (k, v) in map {
            if k.starts_with('@') {
                continue;
            }
            let name = term(k, ctx, false);
            let mut values = Vec::new();
            flatten(v, &mut values);
            for (n, item) in values.into_iter().enumerate() {
                if n >= self.limits.values {
                    self.graph.node_mut(i).partial = true;
                    break;
                }
                let value = match item {
                    Json::Null => continue,
                    Json::String(s) => Value::Text(short_text(s, self.limits.text)),
                    Json::Bool(b) => Value::Text(if *b { "true".into() } else { "false".into() }),
                    Json::Number(num) => Value::Text(num.to_string().into()),
                    Json::Object(m) => self.object(m, ctx, depth + 1),
                    Json::Array(_) => continue,
                };
                self.graph.add_prop(i, name.clone(), value, &self.limits);
            }
        }
        Value::Node(i)
    }
}

/// The values of a property: the elements of an array, `@list` or `@set` (nested ones too), or
/// the value itself. An empty array gives none.
fn flatten<'a>(v: &'a Json, out: &mut Vec<&'a Json>) {
    match v {
        Json::Array(items) => {
            for item in items {
                if out.len() > 1000 {
                    return;
                }
                flatten(item, out);
            }
        }
        Json::Object(m) if m.contains_key("@list") || m.contains_key("@set") => {
            if let Some(inner) = m.get("@list").or_else(|| m.get("@set")) {
                flatten(inner, out);
            }
        }
        other => out.push(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(json: &str) -> Graph {
        let mut g = Graph::default();
        read_block(
            &mut g,
            &serde_json::from_str(json).unwrap(),
            &Limits::DEFAULT,
        );
        g
    }

    fn types(g: &Graph, i: u32) -> Vec<&str> {
        g.node(i).schema_types().collect()
    }

    #[test]
    fn contexts_that_mean_schema_org() {
        for c in [
            "https://schema.org",
            "http://schema.org",
            "https://schema.org/",
            "http://schema.org/",
            "HTTPS://Schema.org",
            "https://www.schema.org",
            "https://schema.org/docs/jsonldcontext.json",
            "schema.org",
        ] {
            assert!(is_schema_context(c), "{c}");
        }
        for c in [
            "https://example.com",
            "https://schema.org.evil.com",
            "https://schema.org/Product",
        ] {
            assert!(!is_schema_context(c), "{c}");
        }
    }

    #[test]
    fn a_graph_of_items_with_nesting_and_references() {
        let g = read(
            r##"{"@context":"https://schema.org","@graph":[
                {"@type":"Organization","@id":"#org","name":"Acme"},
                {"@type":["Article","NewsArticle"],"headline":"H","publisher":{"@id":"#org"},
                 "author":[{"@type":"Person","name":"A"},{"@type":"Person","name":"B"}]}]}"##,
        );
        assert_eq!(g.roots.len(), 2);
        assert_eq!(types(&g, g.roots[0]), ["Organization"]);
        assert_eq!(types(&g, g.roots[1]), ["Article", "NewsArticle"]);
        let article = g.node(g.roots[1]);
        assert_eq!(
            article.values("publisher").collect::<Vec<_>>(),
            [&Value::Ref("#org".into())]
        );
        assert_eq!(g.node(g.roots[0]).id.as_deref(), Some("#org"));
        assert_eq!(article.values("author").count(), 2);
        assert!(g.unreadable.is_empty());
    }

    #[test]
    fn object_contexts_and_prefixed_terms() {
        let g = read(
            r#"{"@context":{"@vocab":"http://schema.org/"},"@type":"Product","name":"P",
                "offers":{"@type":"schema:Offer","schema:price":"1"}}"#,
        );
        let p = g.node(g.roots[0]);
        assert_eq!(p.schema_types().collect::<Vec<_>>(), ["Product"]);
        assert!(!p.other_terms);
        let Some(Value::Node(o)) = p.values("offers").next() else {
            panic!("offers is a node")
        };
        assert_eq!(types(&g, *o), ["Offer"]);
        assert!(g.node(*o).has("price"));

        // A context of another vocabulary: nothing is a Schema.org term.
        let g = read(r#"{"@context":"https://example.com/ctx","@type":"Product","name":"P"}"#);
        assert_eq!(g.node(g.roots[0]).schema_types().count(), 0);
    }

    #[test]
    fn a_missing_context_is_noted() {
        let g = read(r#"{"@type":"Product","name":"P"}"#);
        assert_eq!(g.unreadable, [Unreadable::JsonLdNoContext]);
        assert_eq!(g.node(g.roots[0]).schema_types().count(), 0);
        // Full addresses still mean Schema.org.
        let g = read(r#"{"@type":"https://schema.org/Product"}"#);
        assert_eq!(types(&g, g.roots[0]), ["Product"]);
    }

    #[test]
    fn values_lists_and_empty_arrays() {
        let g = read(
            r#"{"@context":"https://schema.org","@type":"Recipe","recipeIngredient":{"@list":["a","b"]},
                "image":[],"name":{"@value":"Soup"},"description":null}"#,
        );
        let r = g.node(g.roots[0]);
        assert_eq!(r.values("recipeIngredient").count(), 2);
        assert!(!r.has("image"), "an empty array is no value");
        assert!(!r.has("description"), "null is no value");
        assert_eq!(r.values("name").next(), Some(&Value::Text("Soup".into())));
    }

    #[test]
    fn limits_stop_a_hostile_block() {
        let limits = Limits {
            nodes: 5,
            ..Limits::DEFAULT
        };
        let mut items = String::from(r#"{"@context":"https://schema.org","@graph":["#);
        for i in 0..50 {
            if i > 0 {
                items.push(',');
            }
            items.push_str(r#"{"@type":"Thing","name":"x"}"#);
        }
        items.push_str("]}");
        let mut g = Graph::default();
        read_block(&mut g, &serde_json::from_str(&items).unwrap(), &limits);
        assert_eq!(g.nodes.len(), 5);
        assert!(g.truncated);

        // Deep nesting stops at the depth limit.
        let mut deep =
            String::from(r#"{"@context":"https://schema.org","@type":"Thing","subjectOf":"#);
        for _ in 0..60 {
            deep.push_str(r#"{"@type":"Thing","subjectOf":"#);
        }
        deep.push_str("\"x\"");
        for _ in 0..61 {
            deep.push('}');
        }
        let g = read(&deep);
        assert!(g.nodes.len() <= Limits::DEFAULT.depth + 2);
        assert!(g.truncated);
    }
}
