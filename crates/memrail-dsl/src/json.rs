//! JSON encodings of values and contexts.
//!
//! * **Plain** — what most hosts send: JSON scalars map to strings, numbers
//!   (integers stay integers, others become floats unless given as
//!   `{"$decimal": "1.10"}`), booleans and null; timestamps are ISO 8601
//!   strings in the fields that hold them.
//! * **Typed** — the conformance corpus encoding, which preserves exact
//!   Python types: `{"int": "5"}`, `{"float": "1.5"}`, `{"decimal": "1.10"}`,
//!   `{"str": "x"}`, `{"bool": true}`, `{"none": null}`,
//!   `{"datetime": "2026-01-01T00:00:00+00:00"}`, `{"list": [...]}`,
//!   `{"dict": [[k, v], ...]}`.

use std::collections::HashMap;

use bigdecimal::BigDecimal;
use num_bigint::BigInt;
use serde_json::Value as J;

use crate::binding::{BindingContext, BindingRule, Glob, Mode};
use crate::context::{Context, Event};
use crate::time::Timestamp;
use crate::value::{py_str, Value};

pub type JResult<T> = Result<T, String>;

// --- typed -----------------------------------------------------------------

pub fn typed_value(j: &J) -> JResult<Value> {
    let obj = j.as_object().ok_or_else(|| format!("typed value must be an object: {}", j))?;
    let (tag, body) = obj.iter().next().ok_or("empty typed value")?;
    Ok(match tag.as_str() {
        "none" => Value::None,
        "bool" => Value::Bool(body.as_bool().ok_or("bool")?),
        "int" => Value::Int(body.as_str().ok_or("int")?.parse::<BigInt>().map_err(|e| e.to_string())?),
        "float" => {
            let s = body.as_str().ok_or("float")?;
            Value::Float(match s {
                "inf" => f64::INFINITY,
                "-inf" => f64::NEG_INFINITY,
                "nan" => f64::NAN,
                other => other.parse().map_err(|e| format!("float {}: {}", other, e))?,
            })
        }
        "decimal" => {
            let text = body.as_str().ok_or("decimal")?;
            match crate::value::DecSpecial::parse(text) {
                Some(special) => Value::DecimalSpecial(special),
                None => Value::Decimal(text.parse::<BigDecimal>().map_err(|e| e.to_string())?),
            }
        }
        "str" => Value::Str(body.as_str().ok_or("str")?.to_string()),
        "datetime" => Value::Datetime(
            Timestamp::parse_iso(body.as_str().ok_or("datetime")?).ok_or_else(|| format!("bad datetime {}", body))?,
        ),
        "list" => Value::List(body.as_array().ok_or("list")?.iter().map(typed_value).collect::<JResult<_>>()?),
        "dict" => Value::Dict(
            body.as_array()
                .ok_or("dict")?
                .iter()
                .map(|pair| {
                    let k = pair[0].as_str().ok_or("dict key")?.to_string();
                    Ok((k, typed_value(&pair[1])?))
                })
                .collect::<JResult<_>>()?,
        ),
        other => return Err(format!("unknown typed value tag {}", other)),
    })
}

fn typed_opt(j: Option<&J>) -> JResult<Option<Value>> {
    match j {
        None | Some(J::Null) => Ok(None),
        Some(v) => typed_value(v).map(Some),
    }
}

fn event_from_value(v: &Value) -> JResult<Event> {
    let Value::Dict(_) = v else { return Err("event must be a dict".into()) };
    Ok(Event {
        subject: v.get("subject").cloned(),
        verb: v.get("verb").cloned(),
        object: v.get("object").cloned(),
        ts: v.get("ts").cloned(),
        attributes: v.get("attributes").cloned(),
        project_id: v.get("project_id").cloned(),
        project_slug: v.get("project_slug").cloned(),
        event_id: v.get("event_id").cloned(),
        anchor: v.get("anchor").cloned(),
    })
}

fn rules_from(j: Option<&J>) -> JResult<Vec<BindingRule>> {
    let mut out = Vec::new();
    for r in j.and_then(|x| x.as_array()).cloned().unwrap_or_default() {
        let glob = |k: &str| r.get(k).and_then(|v| v.as_str()).map(Glob::new);
        let mode = |k: &str| -> JResult<Mode> {
            let s = r.get(k).and_then(|v| v.as_str()).unwrap_or("auto");
            Mode::parse(s).ok_or_else(|| format!("bad binding mode {}", s))
        };
        out.push(BindingRule {
            project: glob("project"),
            subject: glob("subject"),
            verb: glob("verb"),
            object: glob("object"),
            defaults_subject: mode("defaults_subject")?,
            defaults_object: mode("defaults_object")?,
            priority: r.get("priority").and_then(|v| v.as_i64()).unwrap_or(100),
        });
    }
    Ok(out)
}

/// Decode a corpus context.
pub fn typed_context(j: &J) -> JResult<Context> {
    let map = |k: &str| -> JResult<HashMap<String, Value>> {
        let mut m = HashMap::new();
        if let Some(obj) = j.get(k).and_then(|v| v.as_object()) {
            for (key, val) in obj {
                m.insert(key.clone(), typed_value(val)?);
            }
        }
        Ok(m)
    };
    let ts = |k: &str| -> JResult<Option<Timestamp>> {
        match typed_opt(j.get(k))? {
            Some(Value::Datetime(t)) => Ok(Some(t)),
            _ => Ok(None),
        }
    };
    let events = j
        .get("events")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|e| event_from_value(&typed_value(e)?))
        .collect::<JResult<Vec<_>>>()?;
    let binding = match j.get("binding_context") {
        None | Some(J::Null) => None,
        Some(b) => {
            let mut role_ids = HashMap::new();
            for (role, props) in b.as_object().ok_or("binding_context")? {
                if let Some(id) = props.get("id") {
                    role_ids.insert(role.clone(), py_str(&typed_value(id)?));
                }
            }
            Some(BindingContext { role_ids })
        }
    };
    Ok(Context {
        state: map("state")?,
        tags: map("tags")?,
        events,
        current_time: ts("current_time")?,
        fallback_now: ts("now_hint")?,
        project_id: typed_opt(j.get("project_id"))?.filter(|v| !v.is_none()),
        resolved_project_ids: map("resolved_project_ids")?,
        binding,
        rules: rules_from(j.get("team_binding_rules"))?,
        token_index: Default::default(),
    })
}

// --- plain -----------------------------------------------------------------

pub fn plain_value(j: &J) -> Value {
    match j {
        J::Null => Value::None,
        J::Bool(b) => Value::Bool(*b),
        J::Number(n) => {
            if let Some(i) = n.as_i64() {
                Value::Int(BigInt::from(i))
            } else if let Some(u) = n.as_u64() {
                Value::Int(BigInt::from(u))
            } else {
                Value::Float(n.as_f64().unwrap_or(f64::NAN))
            }
        }
        J::String(s) => Value::Str(s.clone()),
        J::Array(a) => Value::List(a.iter().map(plain_value).collect()),
        J::Object(o) => {
            if let Some(J::String(d)) = o.get("$decimal") {
                if let Ok(dec) = d.parse::<BigDecimal>() {
                    return Value::Decimal(dec);
                }
            }
            Value::Dict(o.iter().map(|(k, v)| (k.clone(), plain_value(v))).collect())
        }
    }
}

fn plain_ts(j: Option<&J>) -> JResult<Option<Timestamp>> {
    match j {
        None | Some(J::Null) => Ok(None),
        Some(J::String(s)) => Timestamp::parse_iso(s).map(Some).ok_or_else(|| format!("bad timestamp {}", s)),
        Some(J::Number(n)) => Ok(Some(Timestamp::utc((n.as_f64().unwrap_or(0.0) * 1e6) as i64))),
        Some(other) => Err(format!("bad timestamp {}", other)),
    }
}

/// Decode a plain-JSON context:
///
/// ```json
/// {"state": {"user.tier": "gold"}, "tags": {"intent": "billing"},
///  "events": [{"subject": "user", "verb": "clicked", "object": "button",
///              "ts": "2026-10-05T12:00:00Z", "attributes": {"k": "v"},
///              "project_id": "p1", "event_id": "e1",
///              "anchor": {"subject": {"type": "user", "id": "u1"}}}],
///  "now": "2026-10-05T12:30:00Z", "project_id": "p1",
///  "resolved_project_ids": {"billing": "p2"},
///  "roles": {"user": "u1"}, "binding_rules": [...]}
/// ```
pub fn plain_context(j: &J) -> JResult<Context> {
    let map = |k: &str| -> HashMap<String, Value> {
        j.get(k)
            .and_then(|v| v.as_object())
            .map(|o| o.iter().map(|(k, v)| (k.clone(), plain_value(v))).collect())
            .unwrap_or_default()
    };
    let mut events = Vec::new();
    for e in j.get("events").and_then(|v| v.as_array()).cloned().unwrap_or_default() {
        let get = |k: &str| e.get(k).map(plain_value);
        events.push(Event {
            subject: get("subject"),
            verb: get("verb"),
            object: get("object"),
            ts: plain_ts(e.get("ts"))?.map(Value::Datetime),
            attributes: get("attributes"),
            project_id: get("project_id"),
            project_slug: get("project_slug"),
            event_id: get("event_id"),
            anchor: get("anchor"),
        });
    }
    let binding = match j.get("roles").and_then(|v| v.as_object()) {
        Some(o) => Some(BindingContext {
            role_ids: o
                .iter()
                .map(|(k, v)| (k.clone(), match v {
                    J::String(s) => s.clone(),
                    other => py_str(&plain_value(other)),
                }))
                .collect(),
        }),
        // Without explicit roles, derive them the way the server does: from
        // `role.id` state atoms and the anchors of `invocation_events`.
        None => Some(plain_roles(j.get("state"), j.get("invocation_events"))),
    };
    let now = plain_ts(j.get("now").or_else(|| j.get("current_time")))?;
    Ok(Context {
        state: map("state"),
        tags: map("tags"),
        events,
        current_time: now,
        fallback_now: now,
        project_id: j.get("project_id").map(plain_value).filter(|v| !v.is_none()),
        resolved_project_ids: map("resolved_project_ids"),
        binding,
        rules: rules_from(j.get("binding_rules"))?,
        token_index: Default::default(),
    })
}

fn anchor_role(a: Option<&J>) -> Option<(String, String)> {
    let a = a?;
    Some((a.get("type")?.as_str()?.to_string(), a.get("id")?.as_str()?.to_string()))
}

/// Role ids from plain JSON state atoms and invocation events (see
/// [`crate::binding::roles_from_atoms`]).
pub fn plain_roles(state: Option<&J>, invocation_events: Option<&J>) -> BindingContext {
    let state: Vec<(String, Value)> = state
        .and_then(|s| s.as_object())
        .map(|o| o.iter().map(|(k, v)| (k.clone(), plain_value(v))).collect())
        .unwrap_or_default();
    let anchors: Vec<crate::binding::InvocationAnchor> = invocation_events
        .and_then(|e| e.as_array())
        .map(|events| {
            events
                .iter()
                .map(|e| {
                    let anchor = e.get("anchor").unwrap_or(e);
                    crate::binding::InvocationAnchor {
                        subject: anchor_role(anchor.get("subject")),
                        object: anchor_role(anchor.get("object")),
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    crate::binding::roles_from_atoms(&state, &anchors)
}
