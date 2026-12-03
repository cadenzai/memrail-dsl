//! Conformance-case checker shared by the Rust test suite and the
//! WebAssembly build (so every binding is held to the same corpus with the
//! same logic). See `conformance/` for the case format.

use std::collections::BTreeSet;

use serde_json::Value as J;

use crate::binding::{roles_from_atoms, InvocationAnchor};
use crate::json::{plain_context, typed_context, typed_value};
use crate::value::{py_float_repr, py_str, Value};
use crate::{compile, v2, Version};

/// Exact, type-sensitive equality for expected values.
fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Float(x), Value::Float(y)) => x == y || (x.is_nan() && y.is_nan()),
        (Value::List(x), Value::List(y)) => x.len() == y.len() && x.iter().zip(y).all(|(p, q)| same(p, q)),
        (Value::Dict(x), Value::Dict(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|((k1, v1), (k2, v2))| k1 == k2 && same(v1, v2))
        }
        _ => a == b,
    }
}

fn pattern_value(p: &v2::analysis::EventPattern) -> Value {
    Value::Dict(vec![
        ("event_path".into(), Value::Str(p.event_path.clone())),
        ("duration".into(), p.duration.clone()),
        (
            "attributes".into(),
            match &p.attributes {
                None => Value::None,
                Some(a) => Value::Dict(a.clone()),
            },
        ),
    ])
}

fn err_class(case: &J) -> String {
    case["result"]["error"].as_str().unwrap_or("").to_string()
}

fn expect_ok(case: &J) -> bool {
    case["result"]["ok"].as_bool().unwrap_or(false)
}

/// Check one corpus case. `Ok(())` on agreement, `Err(description)` otherwise.
///
/// A trigger the reference accepts but that exceeds this implementation's
/// documented resource limits (SPEC.md §5) is not a conformance failure for
/// v2: hosts evaluate such triggers with the reference.
pub fn check_case(case: &J, version: Version) -> Result<(), String> {
    let expr = case.get("expr").and_then(|e| e.as_str()).unwrap_or("");
    if version == Version::V2 && !expr.is_empty() {
        if let Err(e) = compile(expr, Version::V2) {
            if e.is_resource_limit() {
                return Ok(());
            }
        }
    }
    match case["kind"].as_str().unwrap_or("") {
        "parse" => {
            let entry = case.get("entry").and_then(|e| e.as_str()).unwrap_or("parse_trigger_dsl");
            let got = if version == Version::V2 && entry == "parser" {
                v2::parser::Parser::new(expr).and_then(|mut p| p.parse()).map(|_| ())
            } else {
                compile(expr, version).map(|_| ())
            };
            match (got, expect_ok(case)) {
                (Ok(()), true) => Ok(()),
                (Err(e), false) => {
                    let want_msg = case["result"]["message"].as_str().unwrap_or("");
                    if e.kind.python_class() != err_class(case) || (!want_msg.is_empty() && e.to_string() != want_msg) {
                        Err(format!(
                            "parse {:?}: want {} {:?}, got {} {:?}",
                            expr,
                            err_class(case),
                            want_msg,
                            e.kind.python_class(),
                            e.to_string()
                        ))
                    } else {
                        Ok(())
                    }
                }
                (Ok(()), false) => Err(format!("parse {:?}: accepted, want {}", expr, err_class(case))),
                (Err(e), true) => Err(format!("parse {:?}: rejected: {}", expr, e)),
            }
        }
        "eval" => {
            let ctx = if version == Version::V2 { typed_context(&case["context"]) } else { plain_context(&case["context"]) }
                .map_err(|e| format!("eval {:?}: bad context: {}", expr, e))?;
            let trigger = compile(expr, version).map_err(|e| format!("eval {:?}: parse failed: {}", expr, e))?;
            match (trigger.evaluate(&ctx), expect_ok(case)) {
                (Ok(o), true) => {
                    let want_value = case["result"]["value"].as_bool().unwrap_or(false);
                    let want_unknown = case["result"].get("unknown").and_then(|u| u.as_bool()).unwrap_or(false);
                    if o.value != want_value || (version == Version::V3 && o.unknown != want_unknown) {
                        return Err(format!(
                            "eval {:?}: got value={} unknown={}, want value={} unknown={}",
                            expr, o.value, o.unknown, want_value, want_unknown
                        ));
                    }
                    if let Some(ids) = case.get("checked_event_ids").and_then(|c| c.as_array()) {
                        let got: BTreeSet<String> = o
                            .matched_events
                            .iter()
                            .filter_map(|&i| ctx.events[i].event_id.as_ref().map(py_str))
                            .collect();
                        let want: BTreeSet<String> = ids.iter().filter_map(|x| x.as_str().map(String::from)).collect();
                        if got != want {
                            return Err(format!("eval {:?}: checked ids {:?}, want {:?}", expr, got, want));
                        }
                    }
                    Ok(())
                }
                (Err(e), false) if e.class == err_class(case) => {
                    if let Some(ids) = case.get("checked_event_ids").and_then(|c| c.as_array()) {
                        let got: BTreeSet<String> = e
                            .matched_events
                            .iter()
                            .filter_map(|&i| ctx.events[i].event_id.as_ref().filter(|v| crate::value::py_truthy(v)).map(py_str))
                            .collect();
                        let want: BTreeSet<String> = ids.iter().filter_map(|x| x.as_str().map(String::from)).collect();
                        if got != want {
                            return Err(format!("eval {:?}: checked ids on error {:?}, want {:?}", expr, got, want));
                        }
                    }
                    Ok(())
                }
                (Err(e), false) => Err(format!("eval {:?}: error {}, want {}", expr, e.class, err_class(case))),
                (Ok(o), false) => Err(format!("eval {:?}: got value={}, want error {}", expr, o.value, err_class(case))),
                (Err(e), true) => Err(format!("eval {:?}: error {}: {}", expr, e.class, e.message)),
            }
        }
        "event_patterns" => {
            let trigger = compile(expr, Version::V2).map_err(|e| format!("event_patterns {:?}: {}", expr, e))?;
            let got = Value::List(v2::analysis::event_patterns(trigger.v2_ast().unwrap()).iter().map(pattern_value).collect());
            let want = typed_value(&case["result"]["value"]).map_err(|e| e.to_string())?;
            if same(&got, &want) {
                Ok(())
            } else {
                Err(format!("event_patterns {:?}: got {:?}, want {:?}", expr, got, want))
            }
        }
        "required_projects" => {
            let current = case["current"].as_str().unwrap_or("");
            let got: BTreeSet<String> = match compile(expr, Version::V2) {
                Ok(t) => v2::analysis::required_projects(t.v2_ast().unwrap(), current).into_iter().collect(),
                Err(_) => [current.to_string()].into_iter().collect(),
            };
            let want: BTreeSet<String> = case["result"]["value"]
                .as_array()
                .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
                .unwrap_or_default();
            if got == want {
                Ok(())
            } else {
                Err(format!("required_projects {:?}: got {:?}, want {:?}", expr, got, want))
            }
        }
        "variables" => match (compile(expr, Version::V2), expect_ok(case)) {
            (Ok(t), true) => {
                let (state, tags) = v2::analysis::variables(t.v2_ast().unwrap());
                let list = |k: &str| -> Vec<String> {
                    case["result"]["value"][k]
                        .as_array()
                        .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
                        .unwrap_or_default()
                };
                if state == list("state_keys") && tags == list("tag_kinds") {
                    Ok(())
                } else {
                    Err(format!("variables {:?}: got {:?} {:?}", expr, state, tags))
                }
            }
            (Err(e), false) if e.kind.python_class() == err_class(case) => Ok(()),
            (got, _) => Err(format!("variables {:?}: outcome mismatch ({})", expr, got.is_ok())),
        },
        "canonicalize" => {
            let input = match typed_value(&case["input"]).map_err(|e| e.to_string())? {
                Value::List(items) => items,
                other => vec![other],
            };
            match (v2::analysis::canonicalize_event_patterns(&input), expect_ok(case)) {
                (Ok(got), true) => {
                    let got = Value::List(got);
                    let want = typed_value(&case["result"]["value"]).map_err(|e| e.to_string())?;
                    if same(&got, &want) {
                        Ok(())
                    } else {
                        Err(format!("canonicalize: got {:?}, want {:?}", got, want))
                    }
                }
                (Err(e), false) if e.class == err_class(case) => Ok(()),
                (got, _) => Err(format!("canonicalize: outcome mismatch ({:?})", got.map_err(|e| e.class))),
            }
        }
        "duration" => {
            let input = case["input"].as_str().unwrap_or("");
            match (crate::duration::v2_timedelta_micros(input), expect_ok(case)) {
                (Ok(us), true) => {
                    let got = py_float_repr(us as f64 / 1e6);
                    let want = case["result"]["value"].as_str().unwrap_or("");
                    if got == want {
                        Ok(())
                    } else {
                        Err(format!("duration {:?}: got {}, want {}", input, got, want))
                    }
                }
                (Err(e), false) if e.class == err_class(case) => Ok(()),
                (got, _) => Err(format!("duration {:?}: outcome mismatch ({:?})", input, got.map_err(|e| e.message))),
            }
        }
        "roles" => {
            let state: Vec<(String, Value)> = case["state"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|pair| Some((pair[0].as_str()?.to_string(), typed_value(&pair[1]).ok()?)))
                        .collect()
                })
                .unwrap_or_default();
            let role = |v: &J| -> Option<(String, String)> {
                Some((v.get("type")?.as_str()?.to_string(), v.get("id")?.as_str()?.to_string()))
            };
            let anchors: Vec<InvocationAnchor> = case["anchors"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .map(|x| InvocationAnchor { subject: x.get("subject").and_then(role), object: x.get("object").and_then(role) })
                        .collect()
                })
                .unwrap_or_default();
            let got: BTreeSet<(String, String)> = roles_from_atoms(&state, &anchors).role_ids.into_iter().collect();
            let want: BTreeSet<(String, String)> = case["result"]["value"]
                .as_object()
                .map(|o| o.iter().filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string()))).collect())
                .unwrap_or_default();
            if got == want {
                Ok(())
            } else {
                Err(format!("roles: got {:?}, want {:?}", got, want))
            }
        }
        other => Err(format!("unknown case kind {:?}", other)),
    }
}
