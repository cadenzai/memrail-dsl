//! Event-loader planning for v3 triggers.

use super::ast::{EventQuery, Expr, Lit, WhereValue};

/// One event-store query the host should run before evaluation. Only
/// string and boolean literal filters are pushed down; numeric and template
/// filters are left to the evaluator (the loader may over-fetch, never
/// under-fetch).
#[derive(Clone, Debug, PartialEq)]
pub struct LoaderPattern {
    /// `[project.]subject.verb.object`
    pub event_path: String,
    pub duration: String,
    pub attributes: Vec<(String, Lit)>,
}

pub fn loader_patterns(expr: &Expr) -> Vec<LoaderPattern> {
    let mut out = Vec::new();
    walk(expr, &mut out);
    out
}

fn pattern(q: &EventQuery) -> LoaderPattern {
    let base = format!("{}.{}.{}", q.subject, q.verb, q.object);
    LoaderPattern {
        event_path: match &q.project {
            Some(p) => format!("{}.{}", p, base),
            None => base,
        },
        duration: q.window_text.clone(),
        attributes: q
            .filters
            .iter()
            .filter_map(|(k, v)| match v {
                WhereValue::Lit(l @ (Lit::Str(_) | Lit::Bool(_))) => Some((k.clone(), l.clone())),
                _ => None,
            })
            .collect(),
    }
}

fn walk(e: &Expr, out: &mut Vec<LoaderPattern>) {
    match e {
        Expr::And(l, r) | Expr::Or(l, r) => {
            walk(l, out);
            walk(r, out);
        }
        Expr::Not(x) => walk(x, out),
        Expr::Event(q) | Expr::Count(q, _, _) => out.push(pattern(q)),
        _ => {}
    }
}

/// Projects whose events must be loaded (`current` for unprefixed paths).
pub fn required_projects(expr: &Expr, current: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for p in loader_patterns(expr) {
        let parts: Vec<&str> = p.event_path.split('.').collect();
        let proj = if parts.len() == 4 { parts[0].to_string() } else { current.to_string() };
        if !out.contains(&proj) {
            out.push(proj);
        }
    }
    out
}
