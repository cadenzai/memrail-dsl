//! v2 evaluator — a faithful port of `Evaluator` in the reference
//! implementation. Both sides of AND/OR are always evaluated (the reference
//! does not short-circuit), and errors carry the Python exception class.

use std::cmp::Ordering;
use std::collections::HashMap;

use super::ast::{Acc, Arith, Attrs, EventFn, Node};
use crate::binding::{self, BindingContext, Mode};
use crate::context::{Context, Event, Outcome, RegexSearch};
use crate::duration::{self, PyErr};
use crate::error::EvalError;
use crate::pychar;
use crate::time::Timestamp;
use crate::value::{
    decimal_from_str_of, num_cmp, py_arith, py_contains, py_contains_checked, py_eq, py_eq_checked, py_float_parse, py_int_parse, py_str,
    py_truthy, Value,
};

type R<T> = Result<T, EvalError>;

fn err(class: &str, message: impl Into<String>) -> EvalError {
    EvalError::new(class, message)
}

impl From<PyErr> for EvalError {
    fn from(e: PyErr) -> Self {
        EvalError::new(e.class, e.message)
    }
}

/// Intermediate results: predicates are booleans, `count_events()` is an int,
/// `last_event_at()` a timestamp-or-None. Only truthiness reaches the caller.
enum V {
    Bool(bool),
    Count(i64),
    Last(Option<Value>),
}

impl V {
    fn truthy(&self) -> bool {
        match self {
            V::Bool(b) => *b,
            V::Count(n) => *n != 0,
            V::Last(v) => v.as_ref().map(py_truthy).unwrap_or(false),
        }
    }

    fn into_value(self) -> Value {
        match self {
            V::Bool(b) => Value::Bool(b),
            V::Count(n) => Value::int(n),
            V::Last(v) => v.unwrap_or(Value::None),
        }
    }
}

pub struct Evaluator<'a> {
    ctx: &'a Context,
    regex: &'a dyn RegexSearch,
    matched: Vec<usize>,
}

pub fn evaluate(node: &Node, ctx: &Context, regex: &dyn RegexSearch) -> R<Outcome> {
    let mut ev = Evaluator { ctx, regex, matched: Vec::new() };
    let result = ev.eval(node);
    let mut matched = Vec::new();
    for i in ev.matched {
        if !matched.contains(&i) {
            matched.push(i);
        }
    }
    let v = match result {
        Ok(v) => v,
        Err(mut e) => {
            e.matched_events = matched;
            return Err(e);
        }
    };
    let value = v.truthy();
    Ok(Outcome { value, unknown: false, matched_events: matched, raw: v.into_value() })
}

// --- Python dict-ish helpers for host event dicts -------------------------

/// `d.get(key, default)` where `d` must behave like a dict.
fn dict_get<'v>(d: &'v Value, key: &str) -> R<Option<&'v Value>> {
    match d {
        Value::Dict(_) => Ok(d.get(key)),
        other => Err(err(
            "AttributeError",
            format!("'{}' object has no attribute 'get'", other.py_type_name()),
        )),
    }
}

static EMPTY: Value = Value::Dict(Vec::new());

/// `event.get("anchor", {})`
fn invalid_operation() -> EvalError {
    err("InvalidOperation", crate::value::INVALID_OPERATION)
}

fn anchor_of(e: &Event) -> &Value {
    e.anchor.as_ref().unwrap_or(&EMPTY)
}

fn anchor_role_matches(e: &Event, role: &str, want_type: &str, want_id: &str) -> R<bool> {
    let anchor = anchor_of(e);
    let part = dict_get(anchor, role)?.unwrap_or(&EMPTY);
    let ty = dict_get(part, "type")?;
    let id = dict_get(part, "id")?;
    Ok(ty.map(|t| py_eq(t, &Value::str(want_type))).unwrap_or(false)
        && id.map(|i| py_eq(i, &Value::str(want_id))).unwrap_or(false))
}

fn attrs_match(e: &Event, filter: &Attrs) -> R<bool> {
    let attrs = match &e.attributes {
        Some(v) if py_truthy(v) => v,
        _ => &EMPTY,
    };
    for (k, want) in filter {
        let got = dict_get(attrs, k)?;
        let ok = match got {
            Some(g) => py_eq_checked(g, want).map_err(|_| invalid_operation())?,
            None => want.is_none(),
        };
        if !ok {
            return Ok(false);
        }
    }
    Ok(true)
}

/// `event.get("ts")` as a timestamp; `Ok(None)` when absent/None/falsy.
fn event_ts(e: &Event) -> R<Option<Timestamp>> {
    match &e.ts {
        None | Some(Value::None) => Ok(None),
        Some(Value::Datetime(t)) => Ok(Some(*t)),
        Some(v) if !py_truthy(v) => Ok(None),
        Some(v) => Err(err(
            "AttributeError",
            format!("'{}' object has no attribute 'tzinfo'", v.py_type_name()),
        )),
    }
}

fn field(v: &Option<Value>) -> Value {
    v.clone().unwrap_or(Value::None)
}

impl<'a> Evaluator<'a> {
    fn note_match(&mut self, index: usize) {
        if let Some(id) = &self.ctx.events[index].event_id {
            if py_truthy(id) {
                self.matched.push(index);
            }
        }
    }

    fn eval(&mut self, node: &Node) -> R<V> {
        Ok(match node {
            // Python `a and b` / `a or b` return an operand, not a bool.
            Node::And(l, r) => {
                let lv = self.eval(l)?;
                let rv = self.eval(r)?;
                if lv.truthy() {
                    rv
                } else {
                    lv
                }
            }
            Node::Or(l, r) => {
                let lv = self.eval(l)?;
                let rv = self.eval(r)?;
                if lv.truthy() {
                    lv
                } else {
                    rv
                }
            }
            Node::Not(n) => V::Bool(!self.eval(n)?.truthy()),
            Node::StateFn { key, op, value } => {
                let Some(lhs) = self.state(key) else { return Ok(V::Bool(false)) };
                V::Bool(compare_values(lhs, op, value)?)
            }
            Node::TagFn { kind, value } => {
                let Some(tag) = self.ctx.tags.get(&pychar::normalize(kind)).filter(|v| !v.is_none()) else {
                    return Ok(V::Bool(false));
                };
                let rhs = match value {
                    Value::Str(s) => Value::Str(pychar::normalize(s)),
                    other => other.clone(),
                };
                V::Bool(py_eq_checked(tag, &rhs).map_err(|_| invalid_operation())?)
            }
            Node::RecentEvent(f) => V::Bool(self.recent_event(
                &f.subject,
                &f.verb,
                &f.object,
                &f.duration,
                f.binding.as_deref(),
                f.attributes.as_ref(),
                f.project.as_deref(),
            )?),
            Node::CountEvents(f) => V::Count(self.count_events(f)?),
            Node::LastEventAt(f) => V::Last(self.last_event_at(f)?),
            Node::Comparison { acc, path, op, rhs } => V::Bool(self.comparison(*acc, path, op, rhs)?),
            Node::EventAccessor { path, duration, attributes } => {
                let parts: Vec<&str> = path.split('.').collect();
                let (project, s, v, o) = match parts.len() {
                    3 => (None, parts[0], parts[1], parts[2]),
                    4 => (Some(parts[0]), parts[1], parts[2], parts[3]),
                    _ => {
                        return Err(err(
                            "ValueError",
                            format!("Invalid event path: '{}'. Expected 3 or 4 parts.", path),
                        ))
                    }
                };
                let n = pychar::normalize;
                V::Bool(self.recent_event(&n(s), &n(v), &n(o), duration, None, attributes.as_ref(), project)?)
            }
            Node::BoolAccessor { acc, path } => V::Bool(self.bool_accessor(*acc, path)?),
            Node::Exists { acc, path } => {
                let map = match acc {
                    Acc::State => &self.ctx.state,
                    Acc::Tag => &self.ctx.tags,
                };
                V::Bool(map.get(path).map(|v| !v.is_none()).unwrap_or(false))
            }
            Node::InList { acc, path, values } => V::Bool(self.in_list(*acc, path, values)?),
            Node::StringOp { acc, path, op, pattern } => V::Bool(self.string_op(*acc, path, op, pattern)?),
            Node::CountCmp { path, duration, attributes, op, value } => {
                V::Bool(self.count_cmp(path, duration, attributes.as_ref(), op, value)?)
            }
            Node::ArithCmp { left, op, right } => {
                let l = self.resolve_arith(left)?;
                let r = self.resolve_arith(right)?;
                match (l, r) {
                    (Some(l), Some(r)) => V::Bool(compare_values(&l, op, &r)?),
                    _ => V::Bool(false),
                }
            }
        })
    }

    fn state(&self, key: &str) -> Option<&'a Value> {
        self.ctx.state.get(key).filter(|v| !v.is_none())
    }

    fn resolve_ref(&self, acc: Acc, path: &str) -> Option<Value> {
        let map = match acc {
            Acc::State => &self.ctx.state,
            Acc::Tag => &self.ctx.tags,
        };
        map.get(path).filter(|v| !v.is_none()).cloned()
    }

    fn resolve_value(&self, rhs: &Arith) -> R<Option<Value>> {
        match rhs {
            Arith::Ref(acc, path) => Ok(self.resolve_ref(*acc, path)),
            Arith::Lit(v) => Ok(Some(v.clone())),
            Arith::Op(..) => self.resolve_arith(rhs),
        }
    }

    fn comparison(&mut self, acc: Acc, path: &str, op: &str, rhs: &Arith) -> R<bool> {
        match acc {
            Acc::State => {
                let Some(lhs) = self.state(path) else { return Ok(false) };
                let Some(rhs) = self.resolve_value(rhs)? else { return Ok(false) };
                compare_values(lhs, op, &rhs)
            }
            Acc::Tag => {
                let kind = pychar::normalize(path);
                let Some(lhs) = self.ctx.tags.get(&kind).filter(|v| !v.is_none()) else { return Ok(false) };
                let Some(rhs) = self.resolve_value(rhs)? else { return Ok(false) };
                let rhs = match rhs {
                    Value::Str(s) => Value::Str(pychar::normalize(&s)),
                    other => other,
                };
                compare_values(lhs, op, &rhs)
            }
        }
    }

    fn resolve_arith(&self, node: &Arith) -> R<Option<Value>> {
        match node {
            Arith::Op(op, l, r) => {
                let left = self.resolve_arith(l)?;
                let right = self.resolve_arith(r)?;
                let (Some(left), Some(right)) = (left, right) else { return Ok(None) };
                let (left, right) = coerce_numeric_pair(left, right);
                if !left.is_py_numeric() || !right.is_py_numeric() {
                    return Err(err(
                        "DSLValidationError",
                        format!(
                            "Arithmetic operators require numeric operands. Got {} {} {}",
                            left.py_type_name(),
                            op,
                            right.py_type_name()
                        ),
                    ));
                }
                // `if right == 0` (a signaling NaN raises InvalidOperation here,
                // before the division is attempted).
                if *op == '/' && py_eq_checked(&right, &Value::int(0)).map_err(|_| invalid_operation())? {
                    return Ok(None);
                }
                py_arith(*op, &left, &right).map(Some).map_err(|(c, m)| err(c, m))
            }
            Arith::Ref(acc, path) => Ok(self.resolve_ref(*acc, path)),
            Arith::Lit(v) => Ok(Some(v.clone())),
        }
    }

    fn bool_accessor(&self, acc: Acc, path: &str) -> R<bool> {
        let map = match acc {
            Acc::State => &self.ctx.state,
            Acc::Tag => &self.ctx.tags,
        };
        let Some(value) = map.get(path).filter(|v| !v.is_none()) else { return Ok(false) };
        Ok(match value {
            Value::Bool(b) => *b,
            Value::Str(s) => !matches!(pychar::lower(s).as_str(), "false" | "no" | "0" | ""),
            // `value != 0`
            Value::Int(_) | Value::Float(_) | Value::Decimal(_) | Value::DecimalSpecial(_) if acc == Acc::State => {
                !py_eq_checked(value, &Value::int(0)).map_err(|_| invalid_operation())?
            }
            other => py_truthy(other),
        })
    }

    fn in_list(&self, acc: Acc, path: &str, values: &[Value]) -> R<bool> {
        let map = match acc {
            Acc::State => &self.ctx.state,
            Acc::Tag => &self.ctx.tags,
        };
        let Some(value) = map.get(path).filter(|v| !v.is_none()) else { return Ok(false) };
        let normalize_list = || -> Vec<Value> {
            values
                .iter()
                .map(|v| match v {
                    Value::Str(s) => Value::Str(pychar::normalize(s)),
                    other => other.clone(),
                })
                .collect()
        };
        match (acc, value) {
            (_, Value::Str(s)) => Ok(py_contains(&normalize_list(), &Value::Str(pychar::normalize(s)))),
            (Acc::State, other) => py_contains_checked(values, other).map_err(|_| invalid_operation()),
            (Acc::Tag, other) => Err(err(
                "TypeError",
                format!("normalize() argument 2 must be str, not {}", other.py_type_name()),
            )),
        }
    }

    fn string_op(&self, acc: Acc, path: &str, op: &str, pattern: &str) -> R<bool> {
        let map = match acc {
            Acc::State => &self.ctx.state,
            Acc::Tag => &self.ctx.tags,
        };
        let Some(value) = map.get(path).filter(|v| !v.is_none()) else { return Ok(false) };
        let text = py_str(value);
        Ok(match op {
            "STARTS_WITH" => text.starts_with(pattern),
            "ENDS_WITH" => text.ends_with(pattern),
            "CONTAINS" => text.contains(pattern),
            "MATCHES" => self.regex.search(pattern, &text)?,
            other => return Err(err("ValueError", format!("Unknown string operation: {}", other))),
        })
    }

    // --- events -----------------------------------------------------------

    fn modes(
        &self,
        subject: &str,
        verb: &str,
        object: &str,
        project: Option<&str>,
        binding: Option<&[(String, String)]>,
    ) -> (Mode, Mode) {
        let slug = project.filter(|p| !p.is_empty() && *p != "project");
        let map: Option<HashMap<String, String>> = binding.map(|b| b.iter().cloned().collect());
        binding::resolve(subject, verb, object, slug, self.ctx.binding.as_ref(), &self.ctx.rules, map.as_ref())
    }

    /// Strict reachability, then the bound anchors. `None` = predicate false.
    #[allow(clippy::type_complexity)]
    fn anchors(
        &self,
        subject: &str,
        object: &str,
        modes: (Mode, Mode),
    ) -> Option<(Option<(String, String)>, Option<(String, String)>)> {
        let ctx: Option<&BindingContext> = self.ctx.binding.as_ref();
        let has = |role: &str| ctx.map(|c| c.has_role(role)).unwrap_or(false);
        if modes.0 == Mode::Same && !has(subject) {
            return None;
        }
        if modes.1 == Mode::Same && !has(object) {
            return None;
        }
        let anchor = |mode: Mode, role: &str| -> Option<(String, String)> {
            if mode != Mode::Same {
                return None;
            }
            let id = ctx?.role_id(role)?;
            if id.is_empty() {
                None
            } else {
                Some((role.to_string(), id.to_string()))
            }
        };
        Some((anchor(modes.0, subject), anchor(modes.1, object)))
    }

    fn anchors_match(
        &self,
        e: &Event,
        subject_anchor: &Option<(String, String)>,
        object_anchor: &Option<(String, String)>,
    ) -> R<bool> {
        if let Some((ty, id)) = subject_anchor {
            if !anchor_role_matches(e, "subject", ty, id)? {
                return Ok(false);
            }
        }
        if let Some((ty, id)) = object_anchor {
            if !anchor_role_matches(e, "object", ty, id)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn project_ok(&self, e: &Event, project: Option<&str>) -> bool {
        let event_project = field(&e.project_id);
        match project {
            Some(p) => {
                match self.ctx.resolved_project_ids.get(p).filter(|v| !v.is_none()) {
                    Some(resolved) => py_eq(&event_project, resolved),
                    None => {
                        if py_eq(&event_project, &Value::str(p)) {
                            true
                        } else {
                            py_eq(&field(&e.project_slug), &Value::str(p))
                        }
                    }
                }
            }
            None => py_eq(&event_project, &self.ctx.project_id.clone().unwrap_or(Value::None)),
        }
    }

    fn resolve_where(&self, attrs: Option<&Attrs>) -> Option<Attrs> {
        let attrs = attrs?;
        if attrs.is_empty() {
            return Some(Vec::new());
        }
        Some(
            attrs
                .iter()
                .map(|(k, v)| {
                    let v = match v {
                        Value::Str(s) => Value::Str(substitute_templates(s, &self.ctx.state)),
                        other => other.clone(),
                    };
                    (k.clone(), v)
                })
                .collect(),
        )
    }

    fn window(&self, duration: &str, now: Timestamp) -> R<(Timestamp, Timestamp)> {
        let micros = duration::v2_window_micros(duration)?;
        let start = now
            .checked_sub(micros)
            .ok_or_else(|| err("OverflowError", "date value out of range"))?;
        Ok((start, now))
    }

    #[allow(clippy::too_many_arguments)]
    fn recent_event(
        &mut self,
        subject: &str,
        verb: &str,
        object: &str,
        duration: &str,
        binding: Option<&[(String, String)]>,
        attributes: Option<&Attrs>,
        project: Option<&str>,
    ) -> R<bool> {
        let modes = self.modes(subject, verb, object, project, binding);
        let Some((sa, oa)) = self.anchors(subject, object, modes) else { return Ok(false) };
        let filter = self.resolve_where(attributes);
        let micros = duration::v2_window_micros(duration)?;
        let Some(now) = self.ctx.current_time else {
            for &i in self.ctx.events_with_tokens(subject, verb, object) {
                let e = &self.ctx.events[i];
                if !self.project_ok(e, project) {
                    continue;
                }
                if !self.anchors_match(e, &sa, &oa)? {
                    continue;
                }
                if let Some(f) = filter.as_ref().filter(|f| !f.is_empty()) {
                    if !attrs_match(e, f)? {
                        continue;
                    }
                }
                self.note_match(i);
                return Ok(true);
            }
            return Ok(false);
        };
        let start = now
            .checked_sub(micros)
            .ok_or_else(|| err("OverflowError", "date value out of range"))?;
        for &i in self.ctx.events_with_tokens(subject, verb, object) {
            let e = &self.ctx.events[i];
            if !self.project_ok(e, project) {
                continue;
            }
            if !self.anchors_match(e, &sa, &oa)? {
                continue;
            }
            if let Some(f) = filter.as_ref().filter(|f| !f.is_empty()) {
                if !attrs_match(e, f)? {
                    continue;
                }
            }
            if let Some(ts) = event_ts(e)? {
                if start.micros <= ts.micros && ts.micros <= now.micros {
                    self.note_match(i);
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    fn count_events(&mut self, f: &EventFn) -> R<i64> {
        let modes = self.modes(&f.subject, &f.verb, &f.object, f.project.as_deref(), f.binding.as_deref());
        let Some((sa, oa)) = self.anchors(&f.subject, &f.object, modes) else { return Ok(0) };
        let filter = self.resolve_where(f.attributes.as_ref());
        let micros = duration::v2_window_micros(&f.duration)?;
        let window = match self.ctx.current_time {
            Some(now) => Some((
                now.checked_sub(micros).ok_or_else(|| err("OverflowError", "date value out of range"))?,
                now,
            )),
            None => None,
        };
        let mut count = 0;
        for &i in self.ctx.events_with_tokens(&f.subject, &f.verb, &f.object) {
            let e = &self.ctx.events[i];
            if !self.anchors_match(e, &sa, &oa)? {
                continue;
            }
            if let Some(flt) = filter.as_ref().filter(|f| !f.is_empty()) {
                if !attrs_match(e, flt)? {
                    continue;
                }
            }
            match window {
                Some((start, end)) => {
                    if let Some(ts) = event_ts(e)? {
                        if start.micros <= ts.micros && ts.micros <= end.micros {
                            self.note_match(i);
                            count += 1;
                        }
                    }
                }
                None => {
                    self.note_match(i);
                    count += 1;
                }
            }
        }
        Ok(count)
    }

    fn last_event_at(&mut self, f: &EventFn) -> R<Option<Value>> {
        let modes = self.modes(&f.subject, &f.verb, &f.object, f.project.as_deref(), f.binding.as_deref());
        let Some((sa, oa)) = self.anchors(&f.subject, &f.object, modes) else { return Ok(None) };
        let filter = self.resolve_where(f.attributes.as_ref());
        let mut last: Option<Value> = None;
        for &i in self.ctx.events_with_tokens(&f.subject, &f.verb, &f.object) {
            let e = &self.ctx.events[i];
            if !self.anchors_match(e, &sa, &oa)? {
                continue;
            }
            if let Some(flt) = filter.as_ref().filter(|f| !f.is_empty()) {
                if !attrs_match(e, flt)? {
                    continue;
                }
            }
            let ts = field(&e.ts);
            if !py_truthy(&ts) {
                continue;
            }
            let newer = match &last {
                None => true,
                Some(prev) => py_gt(&ts, prev)?,
            };
            if newer {
                self.note_match(i);
                last = Some(ts);
            }
        }
        Ok(last)
    }

    fn count_cmp(&mut self, path: &str, duration: &str, attributes: Option<&Attrs>, op: &str, value: &Value) -> R<bool> {
        let parts: Vec<&str> = path.split('.').collect();
        if parts.len() != 3 {
            return Err(err(
                "ValueError",
                format!("Event path must have exactly 3 parts (subject.verb.object): {}", path),
            ));
        }
        let (s, v, o) = (pychar::normalize(parts[0]), pychar::normalize(parts[1]), pychar::normalize(parts[2]));
        let filter = self.resolve_where(attributes);
        let now = self
            .ctx
            .current_time
            .or(self.ctx.fallback_now)
            .ok_or_else(|| err("RuntimeError", "COUNT needs current_time (or fallback_now)"))?;
        let (cutoff, now) = self.window(duration, now)?;
        let mut count: i64 = 0;
        let project = self.ctx.project_id.clone().unwrap_or(Value::None);
        for &i in self.ctx.events_with_tokens(&s, &v, &o) {
            let e = &self.ctx.events[i];
            if !py_eq(&field(&e.project_id), &project) {
                continue;
            }
            let Some(ts) = event_ts(e)? else { continue };
            if !(cutoff.micros <= ts.micros && ts.micros <= now.micros) {
                continue;
            }
            if let Some(flt) = filter.as_ref().filter(|f| !f.is_empty()) {
                if !attrs_match(e, flt)? {
                    continue;
                }
            }
            self.note_match(i);
            count += 1;
        }
        let c = Value::int(count);
        let ord = num_cmp(&c, value);
        Ok(match op {
            "==" => ord == Some(Ordering::Equal),
            "!=" => ord != Some(Ordering::Equal),
            ">" => ord == Some(Ordering::Greater),
            ">=" => matches!(ord, Some(Ordering::Greater | Ordering::Equal)),
            "<" => ord == Some(Ordering::Less),
            "<=" => matches!(ord, Some(Ordering::Less | Ordering::Equal)),
            other => return Err(err("ValueError", format!("Unknown comparison operator: {}", other))),
        })
    }
}

/// `datetime > datetime` with CPython's naive/aware restriction.
fn py_gt(a: &Value, b: &Value) -> R<bool> {
    match (a, b) {
        (Value::Datetime(x), Value::Datetime(y)) => {
            if x.naive != y.naive {
                return Err(err("TypeError", "can't compare offset-naive and offset-aware datetimes"));
            }
            Ok(x.micros > y.micros)
        }
        _ if a.is_py_numeric() && b.is_py_numeric() => Ok(num_cmp(a, b) == Some(Ordering::Greater)),
        (Value::Str(x), Value::Str(y)) => Ok(x > y),
        _ => Err(err(
            "TypeError",
            format!(
                "'>' not supported between instances of '{}' and '{}'",
                a.py_type_name(),
                b.py_type_name()
            ),
        )),
    }
}

/// `_WHERE_TEMPLATE_RE.sub(...)` with `{{([a-z][a-z0-9_.]*)}}`.
pub fn substitute_templates(s: &str, state: &HashMap<String, Value>) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '{' && i + 1 < chars.len() && chars[i + 1] == '{' {
            let start = i + 2;
            let mut j = start;
            if j < chars.len() && chars[j].is_ascii_lowercase() {
                j += 1;
                while j < chars.len()
                    && (chars[j].is_ascii_lowercase() || chars[j].is_ascii_digit() || chars[j] == '_' || chars[j] == '.')
                {
                    j += 1;
                }
                if j + 1 < chars.len() && chars[j] == '}' && chars[j + 1] == '}' {
                    let placeholder: String = chars[start..j].iter().collect();
                    let replacement = if let Some(v) = state.get(&placeholder) {
                        Some(py_str(v))
                    } else if let Some(bare) = placeholder.strip_prefix("state.") {
                        state.get(bare).map(py_str)
                    } else {
                        None
                    };
                    match replacement {
                        Some(r) => out.push_str(&r),
                        None => out.extend(&chars[i..j + 2]),
                    }
                    i = j + 2;
                    continue;
                }
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// `_coerce_numeric_pair`.
pub fn coerce_numeric_pair(lhs: Value, rhs: Value) -> (Value, Value) {
    if lhs.is_py_numeric() && rhs.is_py_numeric() {
        let is_dec = |v: &Value| matches!(v, Value::Decimal(_) | Value::DecimalSpecial(_));
        if is_dec(&lhs) || is_dec(&rhs) {
            if let (Some(a), Some(b)) = (decimal_from_str_of(&lhs), decimal_from_str_of(&rhs)) {
                return (a, b);
            }
        }
        return (lhs, rhs);
    }
    let try_numeric = |v: Value| -> Value {
        match &v {
            Value::Str(s) => {
                if s.contains('.') {
                    py_float_parse(s).map(Value::Float).unwrap_or(v)
                } else {
                    py_int_parse(s).map(Value::Int).unwrap_or(v)
                }
            }
            _ => v,
        }
    };
    (try_numeric(lhs), try_numeric(rhs))
}

/// `_compare_values`.
pub fn compare_values(lhs: &Value, op: &str, rhs: &Value) -> R<bool> {
    let (l, r) = coerce_numeric_pair(lhs.clone(), rhs.clone());
    let ordering = matches!(op, ">" | ">=" | "<" | "<=");
    if ordering && !(l.is_py_numeric() && r.is_py_numeric()) {
        return Err(err(
            "DSLValidationError",
            format!(
                "Numeric comparison operators require numeric operands. Got {} {} {}",
                l.py_type_name(),
                op,
                r.py_type_name()
            ),
        ));
    }
    // Decimal NaN: ordering raises InvalidOperation; a signaling NaN also
    // raises for equality with a number (CPython's default context).
    if ordering && (crate::value::is_decimal_nan(&l) || crate::value::is_decimal_nan(&r)) {
        return Err(invalid_operation());
    }
    let eq = || py_eq_checked(&l, &r).map_err(|_| invalid_operation());
    let ord = || num_cmp(&l, &r);
    Ok(match op {
        "=" | "==" => eq()?,
        "!=" => !eq()?,
        ">" => ord() == Some(Ordering::Greater),
        ">=" => matches!(ord(), Some(Ordering::Greater | Ordering::Equal)),
        "<" => ord() == Some(Ordering::Less),
        "<=" => matches!(ord(), Some(Ordering::Less | Ordering::Equal)),
        other => return Err(err("ValueError", format!("Unknown operator: {}", other))),
    })
}
