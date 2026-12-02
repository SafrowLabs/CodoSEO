//! A page's [`Graph`] into its summary and item reports: every type and property checked
//! against the Schema.org vocabulary, and every top-level item (and the page's main entity) run
//! through the rules of the rich result features it is for.

use super::model::{Graph, Node, Term, Unreadable, Value};
use super::rich::{self, Feature};
use super::vocab::{self, PropId, TypeId};
use super::{
    Format, ItemReport, MAX_ITEMS_PER_PAGE, MAX_PROBLEMS_PER_ITEM, PageStructured, Problem,
    ProblemKind, StructuredFlags, StructuredSummary, unreadable,
};

/// Items looked at below one reported item (nested ones), so a wide item can't take long.
const MAX_WALK: usize = 400;
/// Vocabulary problems collected per reported item; past this the item is not looked at
/// further (only [`MAX_PROBLEMS_PER_ITEM`] are kept anyway).
const MAX_VOCAB_PROBLEMS: usize = 64;

/// Checks a page's structured data.
pub fn validate(g: &Graph) -> PageStructured {
    let mut summary = StructuredSummary::default();
    if g.truncated {
        summary.flags.insert(StructuredFlags::TRUNCATED);
    }

    // The top-level items, then each one's main entity when it is for a rich result: Google
    // reads it as the page's subject (a WebPage whose mainEntity is a Recipe). The questions of
    // an FAQ page, also its mainEntity, stay inside it.
    let mut reported: Vec<u32> = Vec::new();
    for &r in &g.roots {
        if !reported.contains(&r) {
            reported.push(r);
        }
        for v in g.node(r).values("mainEntity") {
            if let Value::Node(m) = v
                && !reported.contains(m)
                && rich::features_of(g, g.node(*m)) != 0
            {
                reported.push(*m);
            }
        }
    }

    let mut items = Vec::new();
    let mut count = 0usize;
    for &i in &reported {
        let n = g.node(i);
        if n.schema_types().next().is_none() {
            continue;
        }
        count += 1;
        summary.flags.insert(match n.format {
            Format::JsonLd => StructuredFlags::JSON_LD,
            Format::Microdata => StructuredFlags::MICRODATA,
            Format::Rdfa => StructuredFlags::RDFA,
        });
        let mut problems = Vec::new();
        walk_vocab(g, i, &reported, &mut problems);
        let features = rich::features_of(g, n);
        let mut eligible = 0;
        for f in Feature::in_mask(features) {
            if rich::check(f, g, n, &mut problems) {
                eligible |= f.mask();
            }
        }
        summary.features |= features;
        summary.eligible |= eligible;
        for p in &problems {
            summary.flags.insert(flag_of(p.kind));
        }
        if items.len() < MAX_ITEMS_PER_PAGE {
            items.push(report(n.format, types_of(n), features, eligible, problems));
        }
    }

    if !g.unreadable.is_empty() {
        summary.flags.insert(StructuredFlags::UNREADABLE);
        let mut by_format: Vec<(Format, Vec<Problem>)> = Vec::new();
        for u in &g.unreadable {
            let (format, p) = unreadable_problem(u);
            match by_format.iter_mut().find(|(f, _)| *f == format) {
                Some((_, list)) => list.push(p),
                None => by_format.push((format, vec![p])),
            }
        }
        for (format, problems) in by_format {
            if items.len() < MAX_ITEMS_PER_PAGE {
                items.push(report(format, String::new(), 0, 0, problems));
            }
        }
    }
    summary.items = u16::try_from(count).unwrap_or(u16::MAX);
    PageStructured { summary, items }
}

fn flag_of(kind: ProblemKind) -> StructuredFlags {
    match kind {
        ProblemKind::UnknownType => StructuredFlags::UNKNOWN_TYPE,
        ProblemKind::UnknownProperty | ProblemKind::PropertyNotForType => {
            StructuredFlags::UNKNOWN_PROPERTY
        }
        ProblemKind::RequiredMissing => StructuredFlags::REQUIRED_MISSING,
        ProblemKind::RecommendedMissing => StructuredFlags::RECOMMENDED_MISSING,
        ProblemKind::Unreadable => StructuredFlags::UNREADABLE,
    }
}

/// The order problems are listed in: what breaks the markup first.
fn rank(kind: ProblemKind) -> u8 {
    match kind {
        ProblemKind::Unreadable => 0,
        ProblemKind::RequiredMissing => 1,
        ProblemKind::UnknownType => 2,
        ProblemKind::UnknownProperty => 3,
        ProblemKind::PropertyNotForType => 4,
        ProblemKind::RecommendedMissing => 5,
    }
}

fn report(
    format: Format,
    types: String,
    features: u32,
    eligible: u32,
    mut problems: Vec<Problem>,
) -> ItemReport {
    problems.sort_by_key(|p| rank(p.kind));
    let more = problems.len().saturating_sub(MAX_PROBLEMS_PER_ITEM);
    problems.truncate(MAX_PROBLEMS_PER_ITEM);
    ItemReport {
        format,
        types,
        features,
        eligible,
        problems,
        more: u16::try_from(more).unwrap_or(u16::MAX),
    }
}

/// The item's Schema.org types as written, comma-separated, cut short.
fn types_of(n: &Node) -> String {
    let mut out = String::new();
    for t in n.schema_types().take(4) {
        if out.len() + t.len() > 120 {
            break;
        }
        if !out.is_empty() {
            out.push_str(", ");
        }
        out.push_str(t);
    }
    out
}

fn unreadable_problem(u: &Unreadable) -> (Format, Problem) {
    let (format, code, extra) = match u {
        Unreadable::JsonLdNoContext => (Format::JsonLd, unreadable::JSONLD_NO_CONTEXT, None),
        Unreadable::MicrodataBadType(t) => {
            (Format::Microdata, unreadable::MICRODATA_BAD_TYPE, Some(t))
        }
        Unreadable::MicrodataTypeWithoutScope(t) => (
            Format::Microdata,
            unreadable::MICRODATA_TYPE_WITHOUT_SCOPE,
            Some(t),
        ),
        Unreadable::MicrodataPropWithoutScope(p) => (
            Format::Microdata,
            unreadable::MICRODATA_PROP_WITHOUT_SCOPE,
            Some(p),
        ),
        Unreadable::RdfaNoVocab(t) => (Format::Rdfa, unreadable::RDFA_NO_VOCAB, Some(t)),
    };
    (
        format,
        Problem {
            kind: ProblemKind::Unreadable,
            feature: None,
            subject: code.to_owned(),
            extra: extra.map(|e| e.to_string()),
            on: None,
        },
    )
}

/// Checks item `start` and the items nested in it (not those reported on their own) against
/// the vocabulary.
fn walk_vocab(g: &Graph, start: u32, reported: &[u32], problems: &mut Vec<Problem>) {
    let mut stack = vec![start];
    let mut seen = 0;
    while let Some(i) = stack.pop() {
        seen += 1;
        if seen > MAX_WALK || problems.len() >= MAX_VOCAB_PROBLEMS {
            return;
        }
        let n = g.node(i);
        check_node(n, problems);
        for p in &n.props {
            if let Value::Node(c) = p.value
                && !reported.contains(&c)
            {
                stack.push(c);
            }
        }
    }
}

/// A "did you mean" for an unknown name, worked out only for the first problems of an item
/// (the ones shown), so a page full of unknown names stays quick.
fn hint(problems: &[Problem], name: &str, is_type: bool) -> Option<String> {
    (problems.len() < MAX_PROBLEMS_PER_ITEM)
        .then(|| vocab::closest(name, is_type).map(str::to_owned))
        .flatten()
}

fn push(problems: &mut Vec<Problem>, p: Problem) {
    if !problems.contains(&p) {
        problems.push(p);
    }
}

/// One item's types and properties against the vocabulary.
fn check_node(n: &Node, problems: &mut Vec<Problem>) {
    let mut known: Vec<TypeId> = Vec::new();
    let mut judge_props = !n.other_terms;
    for t in &n.types {
        match t {
            Term::Schema(name) => match TypeId::named(name) {
                Some(id) => known.push(id),
                None => {
                    judge_props = false;
                    push(
                        problems,
                        Problem {
                            kind: ProblemKind::UnknownType,
                            feature: None,
                            subject: name.to_string(),
                            extra: hint(problems, name, true),
                            on: None,
                        },
                    );
                }
            },
            // Another vocabulary's type may bring properties we don't know.
            Term::Other => judge_props = false,
        }
    }
    // Without a type the properties have nothing to be judged against. A Role (a property's
    // value with the role played) carries the property it qualifies, so anything goes on it.
    // additionalType can add the properties of another type.
    let role = TypeId::named("Role");
    if known.is_empty()
        || n.has("additionalType")
        || known.iter().any(|t| role.is_some_and(|r| t.is_a(r)))
    {
        judge_props = false;
    }
    if !judge_props {
        return;
    }
    let on = || Some(n.schema_types().collect::<Vec<_>>().join(", "));
    for p in &n.props {
        if problems.len() >= MAX_VOCAB_PROBLEMS {
            return;
        }
        let Term::Schema(name) = &p.name else {
            continue;
        };
        // Action annotations (`query-input`, `startOffset-input`) are Schema.org's own syntax
        // for an action's inputs and outputs, not properties.
        if name.ends_with("-input") || name.ends_with("-output") {
            continue;
        }
        match PropId::named(name) {
            None => push(
                problems,
                Problem {
                    kind: ProblemKind::UnknownProperty,
                    feature: None,
                    subject: name.to_string(),
                    extra: hint(problems, name, false),
                    on: on(),
                },
            ),
            Some(id) if !known.iter().any(|t| id.defined_for(*t)) => push(
                problems,
                Problem {
                    kind: ProblemKind::PropertyNotForType,
                    feature: None,
                    subject: name.to_string(),
                    extra: None,
                    on: on(),
                },
            ),
            Some(_) => {}
        }
    }
}
