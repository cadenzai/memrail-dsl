//! Dependency extraction: what a trigger reads.

use serde::Serialize;

use crate::v2::ast::{Acc, Arith, Node};
use crate::v3::ast::{EventQuery, Expr, Operand, Src, TemplatePart, WhereValue};

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct EventDependency {
    /// `subject.verb.object` (normalized for v2 legacy functions).
    pub path: String,
    /// Explicit project prefix, if any.
    pub project: Option<String>,
    /// Window as written (`PT1H`); `None` for unbounded legacy forms.
    pub window: Option<String>,
    /// WHERE / attribute filter keys.
    pub attribute_keys: Vec<String>,
    /// State keys referenced through `{{...}}` templates in filters.
    pub template_keys: Vec<String>,
    /// Whether the dependency is counted (`COUNT`, `count_events`).
    pub counted: bool,
}

/// Every input a trigger can observe. Unlike the reference server's helper
/// queries this is complete: EXISTS, IN, string operations, right-hand-side
/// references and COUNT are all included.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Dependencies {
    pub state_keys: Vec<String>,
    pub tag_kinds: Vec<String>,
    pub events: Vec<EventDependency>,
    pub regexes: Vec<String>,
    /// Comparison operators applied to each atom (for schema checks).
    pub comparisons: Vec<ComparisonDependency>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct ComparisonDependency {
    /// `state` or `tag`.
    pub source: String,
    pub key: String,
    pub operator: String,
}

fn push_cmp(d: &mut Dependencies, source: &str, key: &str, operator: &str) {
    let c = ComparisonDependency { source: source.into(), key: key.into(), operator: operator.into() };
    if !d.comparisons.contains(&c) {
        d.comparisons.push(c);
    }
}

fn push(v: &mut Vec<String>, s: &str) {
    if !v.iter().any(|x| x == s) {
        v.push(s.to_string());
    }
}

fn templates(value: &crate::value::Value, out: &mut Vec<String>) {
    if let crate::value::Value::Str(s) = value {
        let mut rest = s.as_str();
        while let Some(i) = rest.find("{{") {
            let after = &rest[i + 2..];
            if let Some(j) = after.find("}}") {
                let key = after[..j].trim();
                let key = key.strip_prefix("state.").unwrap_or(key);
                push(out, key);
                rest = &after[j + 2..];
            } else {
                break;
            }
        }
    }
}

pub fn of_v2(node: &Node) -> Dependencies {
    let mut d = Dependencies::default();
    walk_v2(node, &mut d);
    d
}

fn acc_push(d: &mut Dependencies, acc: Acc, path: &str) {
    match acc {
        Acc::State => push(&mut d.state_keys, path),
        Acc::Tag => push(&mut d.tag_kinds, path),
    }
}

fn arith_v2(a: &Arith, d: &mut Dependencies) {
    match a {
        Arith::Op(_, l, r) => {
            arith_v2(l, d);
            arith_v2(r, d);
        }
        Arith::Ref(acc, p) => acc_push(d, *acc, p),
        Arith::Lit(_) => {}
    }
}

fn arith_refs_v2(a: &Arith, out: &mut Vec<(Acc, String)>) {
    match a {
        Arith::Op(_, l, r) => {
            arith_refs_v2(l, out);
            arith_refs_v2(r, out);
        }
        Arith::Ref(acc, p) => out.push((*acc, p.clone())),
        Arith::Lit(_) => {}
    }
}

fn walk_v2(node: &Node, d: &mut Dependencies) {
    use crate::v2::ast::Attrs;
    let event = |path: String, project: Option<String>, window: Option<String>, attrs: Option<&Attrs>, counted: bool| {
        let mut e = EventDependency { path, project, window, counted, ..Default::default() };
        if let Some(a) = attrs {
            for (k, v) in a {
                push(&mut e.attribute_keys, k);
                templates(v, &mut e.template_keys);
            }
        }
        e
    };
    match node {
        Node::And(l, r) | Node::Or(l, r) => {
            walk_v2(l, d);
            walk_v2(r, d);
        }
        Node::Not(n) => walk_v2(n, d),
        Node::StateFn { key, .. } => push(&mut d.state_keys, key),
        Node::TagFn { kind, .. } => push(&mut d.tag_kinds, kind),
        Node::Comparison { acc, path, rhs, op } => {
            acc_push(d, *acc, path);
            push_cmp(d, acc.as_str(), path, op);
            arith_v2(rhs, d);
        }
        Node::ArithCmp { left, right, op } => {
            arith_v2(left, d);
            arith_v2(right, d);
            let mut refs = Vec::new();
            arith_refs_v2(left, &mut refs);
            arith_refs_v2(right, &mut refs);
            for (acc, key) in refs {
                push_cmp(d, acc.as_str(), &key, op);
            }
        }
        Node::BoolAccessor { acc, path } | Node::Exists { acc, path } | Node::InList { acc, path, .. } => {
            acc_push(d, *acc, path)
        }
        Node::StringOp { acc, path, op, pattern } => {
            acc_push(d, *acc, path);
            if op == "MATCHES" {
                push(&mut d.regexes, pattern);
            }
        }
        Node::EventAccessor { path, duration, attributes } => {
            let parts: Vec<&str> = path.split('.').collect();
            let (project, p) = if parts.len() == 4 {
                (Some(parts[0].to_string()), parts[1..].join("."))
            } else {
                (None, path.clone())
            };
            let e = event(p, project, Some(duration.clone()), attributes.as_ref(), false);
            d.events.push(e);
        }
        Node::CountCmp { path, duration, attributes, .. } => {
            let e = event(path.clone(), None, Some(duration.clone()), attributes.as_ref(), true);
            d.events.push(e);
        }
        Node::RecentEvent(f) | Node::CountEvents(f) => {
            let counted = matches!(node, Node::CountEvents(_));
            let e = event(
                format!("{}.{}.{}", f.subject, f.verb, f.object),
                f.project.clone(),
                Some(f.duration.clone()),
                f.attributes.as_ref(),
                counted,
            );
            d.events.push(e);
        }
        Node::LastEventAt(f) => {
            let e = event(
                format!("{}.{}.{}", f.subject, f.verb, f.object),
                f.project.clone(),
                None,
                f.attributes.as_ref(),
                false,
            );
            d.events.push(e);
        }
    }
}

pub fn of_v3(expr: &Expr) -> Dependencies {
    let mut d = Dependencies::default();
    walk_v3(expr, &mut d);
    d
}

fn src_push(d: &mut Dependencies, src: Src, key: &str) {
    match src {
        Src::State => push(&mut d.state_keys, key),
        Src::Tag => push(&mut d.tag_kinds, key),
    }
}

fn operand_v3(o: &Operand, d: &mut Dependencies) {
    match o {
        Operand::Lit(_) => {}
        Operand::Ref(src, key) => src_push(d, *src, key),
        Operand::Neg(x) => operand_v3(x, d),
        Operand::Bin(_, l, r) => {
            operand_v3(l, d);
            operand_v3(r, d);
        }
    }
}

fn refs_v3(o: &Operand, out: &mut Vec<(Src, String)>) {
    match o {
        Operand::Lit(_) => {}
        Operand::Ref(src, key) => out.push((*src, key.clone())),
        Operand::Neg(x) => refs_v3(x, out),
        Operand::Bin(_, l, r) => {
            refs_v3(l, out);
            refs_v3(r, out);
        }
    }
}

fn event_v3(q: &EventQuery, counted: bool, d: &mut Dependencies) {
    let mut e = EventDependency {
        path: format!("{}.{}.{}", q.subject, q.verb, q.object),
        project: q.project.clone(),
        window: Some(q.window_text.clone()),
        counted,
        ..Default::default()
    };
    for (k, v) in &q.filters {
        push(&mut e.attribute_keys, k);
        match v {
            WhereValue::Lit(_) => {}
            WhereValue::Typed(key) => {
                push(&mut e.template_keys, key);
                push(&mut d.state_keys, key);
            }
            WhereValue::Interpolated(parts) => {
                for p in parts {
                    if let TemplatePart::Key(key) = p {
                        push(&mut e.template_keys, key);
                        push(&mut d.state_keys, key);
                    }
                }
            }
        }
    }
    d.events.push(e);
}

fn walk_v3(e: &Expr, d: &mut Dependencies) {
    match e {
        Expr::And(l, r) | Expr::Or(l, r) => {
            walk_v3(l, d);
            walk_v3(r, d);
        }
        Expr::Not(x) => walk_v3(x, d),
        Expr::Cmp(l, op, r) => {
            operand_v3(l, d);
            operand_v3(r, d);
            let mut refs = Vec::new();
            refs_v3(l, &mut refs);
            refs_v3(r, &mut refs);
            for (src, key) in refs {
                push_cmp(d, if src == Src::State { "state" } else { "tag" }, &key, op.symbol());
            }
        }
        Expr::Truthy(src, key) | Expr::Exists(src, key) | Expr::In(src, key, _) | Expr::Str(src, key, _, _) => {
            src_push(d, *src, key)
        }
        Expr::Matches(src, key, re) => {
            src_push(d, *src, key);
            push(&mut d.regexes, re.as_str());
        }
        Expr::Event(q) => event_v3(q, false, d),
        Expr::Count(q, _, _) => event_v3(q, true, d),
    }
}
