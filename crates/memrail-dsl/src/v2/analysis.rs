//! v2 AST queries the reference server relies on, reproduced exactly
//! (`extract_event_patterns_from_ast`, `extract_required_projects_from_trigger`,
//! `extract_variables_from_trigger`). Their known blind spots are kept so the
//! server can switch engines without changing behaviour; [`crate::deps`]
//! provides the complete, corrected dependency set.

use super::ast::{Acc, Arith, Attrs, Node};
use crate::value::Value;

/// An event-loader pattern: `{event_path, duration, attributes}`.
#[derive(Clone, Debug, PartialEq)]
pub struct EventPattern {
    pub event_path: String,
    /// Usually a duration string; for legacy `last_event_at` the reference
    /// reads the `bind()` argument here (a dict or None).
    pub duration: Value,
    pub attributes: Option<Attrs>,
}

fn binding_value(b: &Option<Vec<(String, String)>>) -> Value {
    match b {
        None => Value::None,
        Some(items) => Value::Dict(items.iter().map(|(k, v)| (k.clone(), Value::Str(v.clone()))).collect()),
    }
}

pub fn event_patterns(node: &Node) -> Vec<EventPattern> {
    let mut out = Vec::new();
    walk_patterns(node, &mut out);
    out
}

fn walk_patterns(node: &Node, out: &mut Vec<EventPattern>) {
    match node {
        Node::EventAccessor { path, duration, attributes } => out.push(EventPattern {
            event_path: path.clone(),
            duration: Value::Str(duration.clone()),
            attributes: attributes.clone(),
        }),
        Node::CountCmp { path, duration, attributes, .. } => out.push(EventPattern {
            event_path: path.clone(),
            duration: Value::Str(duration.clone()),
            attributes: attributes.clone(),
        }),
        Node::And(l, r) | Node::Or(l, r) => {
            walk_patterns(l, out);
            walk_patterns(r, out);
        }
        Node::Not(n) => walk_patterns(n, out),
        Node::RecentEvent(f) | Node::CountEvents(f) => out.push(EventPattern {
            event_path: format!("{}.{}.{}", f.subject, f.verb, f.object),
            duration: Value::Str(f.duration.clone()),
            attributes: None,
        }),
        Node::LastEventAt(f) => out.push(EventPattern {
            event_path: format!("{}.{}.{}", f.subject, f.verb, f.object),
            duration: binding_value(&f.binding),
            attributes: None,
        }),
        _ => {}
    }
}

/// Projects whose events must be loaded (`current` stands for the caller).
pub fn required_projects(node: &Node, current: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut add = |p: String| {
        if !out.contains(&p) {
            out.push(p);
        }
    };
    fn walk(node: &Node, current: &str, add: &mut dyn FnMut(String)) {
        match node {
            Node::EventAccessor { path, .. } => {
                let parts: Vec<&str> = path.split('.').collect();
                add(if parts.len() == 4 { parts[0].to_string() } else { current.to_string() });
            }
            Node::RecentEvent(f) => add(f.project.clone().unwrap_or_else(|| current.to_string())),
            Node::And(l, r) | Node::Or(l, r) => {
                walk(l, current, add);
                walk(r, current, add);
            }
            Node::Not(n) => walk(n, current, add),
            _ => {}
        }
    }
    walk(node, current, &mut add);
    out
}

/// `{state_keys, tag_kinds}` used for idempotency scope generation.
pub fn variables(node: &Node) -> (Vec<String>, Vec<String>) {
    let mut state = Vec::new();
    let mut tags = Vec::new();
    fn push(v: &mut Vec<String>, s: &str) {
        if !v.iter().any(|x| x == s) {
            v.push(s.to_string());
        }
    }
    fn arith(a: &Arith, state: &mut Vec<String>, tags: &mut Vec<String>) {
        match a {
            Arith::Op(_, l, r) => {
                arith(l, state, tags);
                arith(r, state, tags);
            }
            Arith::Ref(Acc::State, p) => push(state, p),
            Arith::Ref(Acc::Tag, p) => push(tags, p),
            Arith::Lit(_) => {}
        }
    }
    fn walk(n: &Node, state: &mut Vec<String>, tags: &mut Vec<String>) {
        match n {
            Node::StateFn { key, .. } => push(state, key),
            Node::TagFn { kind, .. } => push(tags, kind),
            Node::Comparison { acc, path, rhs, .. } => {
                match acc {
                    Acc::State => push(state, path),
                    Acc::Tag => push(tags, path),
                }
                if let Arith::Ref(..) = rhs {
                    arith(rhs, state, tags);
                }
            }
            Node::ArithCmp { left, right, .. } => {
                arith(left, state, tags);
                arith(right, state, tags);
            }
            Node::BoolAccessor { acc, path } => match acc {
                Acc::State => push(state, path),
                Acc::Tag => push(tags, path),
            },
            Node::And(l, r) | Node::Or(l, r) => {
                walk(l, state, tags);
                walk(r, state, tags);
            }
            Node::Not(x) => walk(x, state, tags),
            _ => {}
        }
    }
    walk(node, &mut state, &mut tags);
    (state, tags)
}

/// Exact-type identity used by `_freeze_event_pattern_value` (1, 1.0 and
/// True are distinct; dict keys are order-independent).
fn frozen_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::None, Value::None) => true,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::Int(x), Value::Int(y)) => x == y,
        (Value::Float(x), Value::Float(y)) => x == y || (x.is_nan() && y.is_nan()),
        (Value::Decimal(x), Value::Decimal(y)) => x == y,
        (Value::Str(x), Value::Str(y)) => x == y,
        (Value::Datetime(x), Value::Datetime(y)) => x == y,
        (Value::List(x), Value::List(y)) => x.len() == y.len() && x.iter().zip(y).all(|(p, q)| frozen_eq(p, q)),
        (Value::Dict(x), Value::Dict(y)) => {
            x.len() == y.len() && x.iter().all(|(k, v)| y.iter().any(|(k2, v2)| k == k2 && frozen_eq(v, v2)))
        }
        _ => false,
    }
}

/// `_event_pattern_identity`: every field but `duration`, with a missing,
/// null, or empty `attributes` all meaning "no filter".
fn pattern_identity(p: &Value) -> Vec<(String, Value)> {
    let mut items: Vec<(String, Value)> = match p {
        Value::Dict(d) => d.iter().filter(|(k, _)| k != "duration").cloned().collect(),
        _ => Vec::new(),
    };
    let attrs = p.get("attributes").filter(|a| crate::value::py_truthy(a)).cloned().unwrap_or(Value::Dict(Vec::new()));
    items.retain(|(k, _)| k != "attributes");
    items.push(("attributes".into(), attrs));
    items
}

/// `_event_pattern_window`: `None` when the query is unbounded.
/// `_event_pattern_window`: unparseable durations (`TypeError`/`ValueError`)
/// mean an unbounded query; an `OverflowError` propagates, as in the reference.
fn pattern_window(duration: Option<&Value>) -> Result<Option<i128>, crate::duration::PyErr> {
    match duration {
        Some(Value::Str(s)) if !s.is_empty() => match crate::duration::v2_timedelta_micros(s) {
            Ok(us) => Ok(Some(us)),
            Err(e) if e.class == "ValueError" => Ok(None),
            Err(e) => Err(e),
        },
        _ => Ok(None),
    }
}

/// `canonicalize_event_patterns`: collapse patterns that differ only in
/// duration to the widest window (an unbounded window subsumes all).
pub fn canonicalize_event_patterns(patterns: &[Value]) -> Result<Vec<Value>, crate::duration::PyErr> {
    let mut out: Vec<Value> = Vec::new();
    let mut identities: Vec<Vec<(String, Value)>> = Vec::new();
    let mut windows: Vec<Option<i128>> = Vec::new();
    for p in patterns {
        let identity = pattern_identity(p);
        let window = pattern_window(p.get("duration"))?;
        let found = identities.iter().position(|id| frozen_eq(&Value::Dict(id.clone()), &Value::Dict(identity.clone())));
        match found {
            None => {
                identities.push(identity);
                windows.push(window);
                out.push(p.clone());
            }
            Some(i) => {
                let Some(existing) = windows[i] else { continue };
                let wider = match window {
                    None => true,
                    Some(w) => w > existing,
                };
                if wider {
                    if let Value::Dict(items) = &mut out[i] {
                        match p.get("duration") {
                            Some(d) => {
                                if let Some(slot) = items.iter_mut().find(|(k, _)| k == "duration") {
                                    slot.1 = d.clone();
                                } else {
                                    items.push(("duration".into(), d.clone()));
                                }
                            }
                            None => items.retain(|(k, _)| k != "duration"),
                        }
                    }
                    windows[i] = window;
                }
            }
        }
    }
    Ok(out)
}
