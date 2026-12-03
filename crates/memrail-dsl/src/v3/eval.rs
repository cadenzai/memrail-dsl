//! v3 evaluator: total, three-valued (Kleene) evaluation.

use std::cmp::Ordering;
use std::collections::HashMap;

use bigdecimal::BigDecimal;
use num_traits::Zero;

use super::ast::{CmpOp, EventQuery, Expr, Lit, Operand, Src, StrOp, TemplatePart, WhereValue};
use crate::binding::{self, Mode};
use crate::context::{Context, Event, Outcome};
use crate::error::EvalError;
use crate::pychar;
use crate::value::{py_float_repr, Value};

/// Significant digits kept by v3 division.
const DIV_PRECISION: u64 = 34;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum K {
    True,
    False,
    Unknown,
}

impl K {
    fn from(b: bool) -> K {
        if b {
            K::True
        } else {
            K::False
        }
    }

    fn not(self) -> K {
        match self {
            K::True => K::False,
            K::False => K::True,
            K::Unknown => K::Unknown,
        }
    }

    fn and(self, o: K) -> K {
        match (self, o) {
            (K::False, _) | (_, K::False) => K::False,
            (K::True, K::True) => K::True,
            _ => K::Unknown,
        }
    }

    fn or(self, o: K) -> K {
        match (self, o) {
            (K::True, _) | (_, K::True) => K::True,
            (K::False, K::False) => K::False,
            _ => K::Unknown,
        }
    }
}

/// Convert a host value into the v3 type system (`None` = missing).
pub fn lit_of(v: &Value) -> Option<Lit> {
    match v {
        Value::Str(s) => Some(Lit::Str(s.clone())),
        Value::Bool(b) => Some(Lit::Bool(*b)),
        Value::Int(i) => Some(Lit::Num(BigDecimal::new(i.clone(), 0))),
        Value::Float(f) if f.is_finite() => py_float_repr(*f).parse::<BigDecimal>().ok().map(Lit::Num),
        Value::Decimal(d) => Some(Lit::Num(d.clone())),
        _ => None,
    }
}

/// Canonical text for template interpolation.
fn render(l: &Lit) -> String {
    match l {
        Lit::Str(s) => s.clone(),
        Lit::Bool(b) => b.to_string(),
        Lit::Num(n) => {
            let n = n.normalized();
            if n.is_zero() {
                return "0".into();
            }
            let (int, scale) = n.as_bigint_and_exponent();
            if scale <= 0 {
                let mut s = int.to_string();
                for _ in 0..(-scale) {
                    s.push('0');
                }
                s
            } else {
                let neg = int < num_bigint::BigInt::zero();
                let digits = if neg { (-int).to_string() } else { int.to_string() };
                let scale = scale as usize;
                let padded = if digits.len() <= scale {
                    format!("{}{}", "0".repeat(scale - digits.len() + 1), digits)
                } else {
                    digits
                };
                let (a, b) = padded.split_at(padded.len() - scale);
                format!("{}{}.{}", if neg { "-" } else { "" }, a, b)
            }
        }
    }
}

struct Ev<'a> {
    ctx: &'a Context,
    tags: HashMap<String, Value>,
    matched: Vec<usize>,
}

pub fn evaluate(expr: &Expr, ctx: &Context) -> Result<Outcome, EvalError> {
    let mut tags = HashMap::with_capacity(ctx.tags.len());
    for (k, v) in &ctx.tags {
        let v = match v {
            Value::Str(s) => Value::Str(pychar::normalize(s)),
            other => other.clone(),
        };
        tags.insert(pychar::normalize(k), v);
    }
    let mut ev = Ev { ctx, tags, matched: Vec::new() };
    let k = ev.eval(expr)?;
    let mut matched = Vec::new();
    for i in ev.matched {
        if !matched.contains(&i) {
            matched.push(i);
        }
    }
    Ok(Outcome {
        value: k == K::True,
        unknown: k == K::Unknown,
        matched_events: matched,
        raw: Value::Bool(k == K::True),
    })
}

fn normalize_lit(l: Lit) -> Lit {
    match l {
        Lit::Str(s) => Lit::Str(pychar::normalize(&s)),
        other => other,
    }
}

fn compare(a: &Lit, op: CmpOp, b: &Lit) -> K {
    match (a, b) {
        (Lit::Num(x), Lit::Num(y)) => {
            let o = x.cmp(y);
            K::from(match op {
                CmpOp::Eq => o == Ordering::Equal,
                CmpOp::Ne => o != Ordering::Equal,
                CmpOp::Lt => o == Ordering::Less,
                CmpOp::Le => o != Ordering::Greater,
                CmpOp::Gt => o == Ordering::Greater,
                CmpOp::Ge => o != Ordering::Less,
            })
        }
        (Lit::Str(x), Lit::Str(y)) => match op {
            CmpOp::Eq => K::from(x == y),
            CmpOp::Ne => K::from(x != y),
            _ => K::Unknown,
        },
        (Lit::Bool(x), Lit::Bool(y)) => match op {
            CmpOp::Eq => K::from(x == y),
            CmpOp::Ne => K::from(x != y),
            _ => K::Unknown,
        },
        _ => K::Unknown,
    }
}

impl<'a> Ev<'a> {
    fn lookup(&self, src: Src, key: &str) -> Option<&Value> {
        let v = match src {
            Src::State => self.ctx.state.get(key),
            Src::Tag => self.tags.get(key),
        };
        v.filter(|v| !v.is_none())
    }

    fn atom(&self, src: Src, key: &str) -> Option<Lit> {
        self.lookup(src, key).and_then(lit_of)
    }

    fn operand(&self, o: &Operand) -> Option<Lit> {
        match o {
            Operand::Lit(l) => Some(l.clone()),
            Operand::Ref(src, key) => self.atom(*src, key),
            Operand::Neg(inner) => match self.operand(inner)? {
                Lit::Num(n) => Some(Lit::Num(-n)),
                _ => None,
            },
            Operand::Bin(op, l, r) => {
                let (Lit::Num(a), Lit::Num(b)) = (self.operand(l)?, self.operand(r)?) else { return None };
                Some(Lit::Num(match op {
                    '+' => a + b,
                    '-' => a - b,
                    '*' => a * b,
                    _ => {
                        if b.is_zero() {
                            return None;
                        }
                        crate::value::decimal_div_round(&a, &b, DIV_PRECISION)
                    }
                }))
            }
        }
    }

    fn eval(&mut self, e: &Expr) -> Result<K, EvalError> {
        Ok(match e {
            Expr::And(l, r) => {
                let a = self.eval(l)?;
                let b = self.eval(r)?;
                a.and(b)
            }
            Expr::Or(l, r) => {
                let a = self.eval(l)?;
                let b = self.eval(r)?;
                a.or(b)
            }
            Expr::Not(x) => self.eval(x)?.not(),
            Expr::Cmp(l, op, r) => {
                let (Some(mut a), Some(mut b)) = (self.operand(l), self.operand(r)) else { return Ok(K::Unknown) };
                if matches!(l, Operand::Ref(Src::Tag, _)) || matches!(r, Operand::Ref(Src::Tag, _)) {
                    a = normalize_lit(a);
                    b = normalize_lit(b);
                }
                compare(&a, *op, &b)
            }
            Expr::Truthy(src, key) => match self.atom(*src, key) {
                Some(Lit::Bool(b)) => K::from(b),
                _ => K::Unknown,
            },
            Expr::Exists(src, key) => K::from(self.lookup(*src, key).is_some()),
            Expr::In(src, key, list) => {
                let Some(mut v) = self.atom(*src, key) else { return Ok(K::Unknown) };
                let Some(first) = list.first() else { return Ok(K::False) };
                if v.type_name() != first.type_name() {
                    return Ok(K::Unknown);
                }
                if *src == Src::Tag {
                    v = normalize_lit(v);
                }
                K::from(list.iter().any(|item| {
                    let item = if *src == Src::Tag { normalize_lit(item.clone()) } else { item.clone() };
                    compare(&v, CmpOp::Eq, &item) == K::True
                }))
            }
            Expr::Str(src, key, op, pat) => {
                let Some(Lit::Str(v)) = self.atom(*src, key) else { return Ok(K::Unknown) };
                let pat = if *src == Src::Tag { pychar::normalize(pat) } else { pat.clone() };
                K::from(match op {
                    StrOp::StartsWith => v.starts_with(&pat),
                    StrOp::EndsWith => v.ends_with(&pat),
                    StrOp::Contains => v.contains(&pat),
                })
            }
            Expr::Matches(src, key, re) => {
                let Some(Lit::Str(v)) = self.atom(*src, key) else { return Ok(K::Unknown) };
                K::from(re.is_match(&v))
            }
            Expr::Event(q) => match self.events(q, true)? {
                None => K::Unknown,
                Some(n) => K::from(n > 0),
            },
            Expr::Count(q, op, n) => match self.events(q, false)? {
                None => K::Unknown,
                Some(c) => compare(&Lit::Num(BigDecimal::from(c as i64)), *op, &Lit::Num(n.clone())),
            },
        })
    }

    /// Resolve WHERE filters; `None` if a referenced state atom is missing.
    fn filters(&self, q: &EventQuery) -> Option<Vec<(String, Lit)>> {
        let mut out = Vec::with_capacity(q.filters.len());
        for (k, v) in &q.filters {
            let lit = match v {
                WhereValue::Lit(l) => l.clone(),
                WhereValue::Typed(key) => self.atom(Src::State, key)?,
                WhereValue::Interpolated(parts) => {
                    let mut s = String::new();
                    for p in parts {
                        match p {
                            TemplatePart::Text(t) => s.push_str(t),
                            TemplatePart::Key(key) => s.push_str(&render(&self.atom(Src::State, key)?)),
                        }
                    }
                    Lit::Str(s)
                }
            };
            out.push((k.clone(), lit));
        }
        Some(out)
    }

    /// Count matching events (`first_only` stops at the first match).
    /// `None` means UNKNOWN (missing template input or binding identity).
    fn events(&mut self, q: &EventQuery, first_only: bool) -> Result<Option<usize>, EvalError> {
        let Some(filters) = self.filters(q) else { return Ok(None) };
        let slug = q.project.as_deref().filter(|p| *p != "project");
        let (sm, om) = binding::resolve(
            &q.subject,
            &q.verb,
            &q.object,
            slug,
            self.ctx.binding.as_ref(),
            &self.ctx.rules,
            None,
        );
        let ctx = self.ctx.binding.as_ref();
        let role = |mode: Mode, r: &str| -> Result<Option<String>, ()> {
            if mode != Mode::Same {
                return Ok(None);
            }
            match ctx.and_then(|c| c.role_id(r)) {
                Some(id) if !id.is_empty() => Ok(Some(id.to_string())),
                _ => Err(()),
            }
        };
        let (Ok(subject_id), Ok(object_id)) = (role(sm, &q.subject), role(om, &q.object)) else {
            return Ok(None);
        };
        let now = self.ctx.current_time.ok_or_else(|| {
            EvalError::new("ContextError", "dsl_version 3 event predicates require current_time")
        })?;
        let start = now.micros as i128 - q.window_micros;
        let mut count = 0;
        for &i in self.ctx.events_with_tokens(&q.subject, &q.verb, &q.object) {
            let e = &self.ctx.events[i];
            if !self.event_matches(e, q, &filters, subject_id.as_deref(), object_id.as_deref()) {
                continue;
            }
            let Some(Value::Datetime(ts)) = &e.ts else { continue };
            let t = ts.micros as i128;
            if !(start < t && t <= now.micros as i128) {
                continue;
            }
            self.matched.push(i);
            count += 1;
            if first_only {
                break;
            }
        }
        Ok(Some(count))
    }

    fn event_matches(
        &self,
        e: &Event,
        q: &EventQuery,
        filters: &[(String, Lit)],
        subject_id: Option<&str>,
        object_id: Option<&str>,
    ) -> bool {
        let str_of = |v: &Option<Value>| match v {
            Some(Value::Str(s)) => Some(s.clone()),
            _ => None,
        };
        let event_project = str_of(&e.project_id);
        match &q.project {
            None => {
                let ctx_project = match &self.ctx.project_id {
                    Some(Value::Str(s)) => Some(s.clone()),
                    _ => None,
                };
                if event_project != ctx_project {
                    return false;
                }
            }
            Some(p) => match self.ctx.resolved_project_ids.get(p) {
                Some(Value::Str(resolved)) => {
                    if event_project.as_deref() != Some(resolved.as_str()) {
                        return false;
                    }
                }
                _ => {
                    if event_project.as_deref() != Some(p.as_str()) && str_of(&e.project_slug).as_deref() != Some(p.as_str()) {
                        return false;
                    }
                }
            },
        }
        let anchor_ok = |role: &str, ty: &str, id: &str| -> bool {
            let Some(anchor) = &e.anchor else { return false };
            let Some(part) = anchor.get(role) else { return false };
            matches!(part.get("type"), Some(Value::Str(t)) if t == ty) && matches!(part.get("id"), Some(Value::Str(x)) if x == id)
        };
        if let Some(id) = subject_id {
            if !anchor_ok("subject", &q.subject, id) {
                return false;
            }
        }
        if let Some(id) = object_id {
            if !anchor_ok("object", &q.object, id) {
                return false;
            }
        }
        for (k, want) in filters {
            let got = e.attributes.as_ref().and_then(|a| a.get(k)).and_then(lit_of);
            match got {
                Some(g) if compare(&g, CmpOp::Eq, want) == K::True => {}
                _ => return false,
            }
        }
        true
    }
}
