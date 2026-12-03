//! WebAssembly bindings (`@memrail/dsl`).
//!
//! Contexts use the plain JSON encoding documented in `memrail_dsl::json`.

use memrail_dsl::{json, ParseError, Trigger as CoreTrigger, Version};
use serde::Serialize;
use wasm_bindgen::prelude::*;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ErrorInfo {
    kind: &'static str,
    message: String,
    position: usize,
    suggestion: String,
    formatted: String,
    /// Beyond the size/nesting limits (SPEC.md §5): for v2, the server
    /// accepts such triggers and evaluates them with its reference.
    resource_limit: bool,
}

impl From<&ParseError> for ErrorInfo {
    fn from(e: &ParseError) -> Self {
        ErrorInfo {
            kind: match e.kind {
                memrail_dsl::ParseErrorKind::Syntax => "syntax",
                memrail_dsl::ParseErrorKind::Validation => "validation",
            },
            message: e.message.clone(),
            position: e.position,
            suggestion: e.suggestion.clone(),
            formatted: e.to_string(),
            resource_limit: e.is_resource_limit(),
        }
    }
}

fn to_js<T: Serialize>(v: &T) -> Result<JsValue, JsValue> {
    v.serialize(&serde_wasm_bindgen::Serializer::json_compatible())
        .map_err(|e| JsValue::from_str(&e.to_string()))
}

fn version(n: u32) -> Result<Version, JsValue> {
    Version::from_number(n).ok_or_else(|| JsValue::from_str(&format!("unsupported dslVersion {} (expected 2 or 3)", n)))
}

fn parse_error(e: &ParseError) -> JsValue {
    let err = js_sys_error(&e.to_string());
    let info = to_js(&ErrorInfo::from(e)).unwrap_or(JsValue::NULL);
    js_set(&err, "name", &JsValue::from_str("DslParseError"));
    js_set(&err, "detail", &info);
    err
}

// Plain js-sys calls: no generated JS snippet, so the CommonJS (Node) build
// stays loadable on every supported Node version.
fn js_sys_error(message: &str) -> JsValue {
    js_sys::Error::new(message).into()
}

fn js_set(target: &JsValue, key: &str, value: &JsValue) {
    let _ = js_sys::Reflect::set(target, &JsValue::from_str(key), value);
}

/// A compiled trigger.
#[wasm_bindgen]
pub struct Trigger {
    inner: CoreTrigger,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct OutcomeJs {
    value: bool,
    unknown: bool,
    matched_events: Vec<usize>,
}

#[wasm_bindgen]
impl Trigger {
    #[wasm_bindgen(getter)]
    pub fn version(&self) -> u32 {
        self.inner.version().number()
    }

    #[wasm_bindgen(getter)]
    pub fn source(&self) -> String {
        self.inner.source().to_string()
    }

    /// Evaluate against a plain-JSON context.
    pub fn evaluate(&self, context: JsValue) -> Result<JsValue, JsValue> {
        let j: serde_json::Value = serde_wasm_bindgen::from_value(context).map_err(|e| JsValue::from_str(&e.to_string()))?;
        let ctx = json::plain_context(&j).map_err(|e| JsValue::from_str(&e))?;
        let out = self.inner.evaluate(&ctx).map_err(|e| {
            let err = js_sys_error(&e.message);
            js_set(&err, "name", &JsValue::from_str("DslEvalError"));
            js_set(&err, "pythonClass", &JsValue::from_str(&e.class));
            // Events matched before the failure (the reference records them
            // as checked even though evaluation raised).
            js_set(&err, "matchedEvents", &to_js(&e.matched_events).unwrap_or(JsValue::NULL));
            err
        })?;
        to_js(&OutcomeJs { value: out.value, unknown: out.unknown, matched_events: out.matched_events })
    }

    /// Everything the trigger reads.
    pub fn dependencies(&self) -> Result<JsValue, JsValue> {
        to_js(&self.inner.dependencies())
    }
}

/// Compile a trigger; throws an `Error` named `DslParseError` whose `detail`
/// carries `{kind, message, position, suggestion, formatted}`.
#[wasm_bindgen]
pub fn compile(source: &str, dsl_version: u32) -> Result<Trigger, JsValue> {
    memrail_dsl::compile(source, version(dsl_version)?)
        .map(|inner| Trigger { inner })
        .map_err(|e| parse_error(&e))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Validation {
    ok: bool,
    error: Option<ErrorInfo>,
    dependencies: Option<memrail_dsl::Dependencies>,
}

/// Validate without throwing: `{ok, error?, dependencies?}` — for editors and CLIs.
#[wasm_bindgen]
pub fn validate(source: &str, dsl_version: u32) -> Result<JsValue, JsValue> {
    let v = match memrail_dsl::compile(source, version(dsl_version)?) {
        Ok(t) => Validation { ok: true, error: None, dependencies: Some(t.dependencies()) },
        Err(e) => Validation { ok: false, error: Some(ErrorInfo::from(&e)), dependencies: None },
    };
    to_js(&v)
}

/// Strict (v3) duration length in seconds; throws on invalid input.
#[wasm_bindgen(js_name = durationSeconds)]
pub fn duration_seconds(duration: &str) -> Result<f64, JsValue> {
    memrail_dsl::duration::parse_v3(duration)
        .map(|us| us as f64 / 1e6)
        .map_err(|e| JsValue::from_str(&e))
}

/// The library version.
#[wasm_bindgen]
pub fn version_string() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}

/// Conformance hook: evaluate with a corpus-encoded (typed) context given as
/// a JSON string. Returns `{ok, value?, unknown?, error?}`. Not a stable API.
#[wasm_bindgen(js_name = "__evaluateTyped")]
pub fn evaluate_typed(source: &str, dsl_version: u32, context_json: &str) -> Result<JsValue, JsValue> {
    #[derive(Serialize)]
    struct R {
        ok: bool,
        value: Option<bool>,
        unknown: Option<bool>,
        error: Option<String>,
    }
    let j: serde_json::Value = serde_json::from_str(context_json).map_err(|e| JsValue::from_str(&e.to_string()))?;
    let ctx = json::typed_context(&j).map_err(|e| JsValue::from_str(&e))?;
    let t = memrail_dsl::compile(source, version(dsl_version)?).map_err(|e| parse_error(&e))?;
    let r = match t.evaluate(&ctx) {
        Ok(o) => R { ok: true, value: Some(o.value), unknown: Some(o.unknown), error: None },
        Err(e) => R { ok: false, value: None, unknown: None, error: Some(e.class) },
    };
    to_js(&r)
}

/// Role ids the server would bind for an invocation: from `role.id` state
/// atoms and the anchors of the invocation's own events. Returns `{role: id}`.
#[wasm_bindgen(js_name = rolesFromAtoms)]
pub fn roles_from_atoms(state: JsValue, invocation_events: JsValue) -> Result<JsValue, JsValue> {
    let s: serde_json::Value = serde_wasm_bindgen::from_value(state).map_err(|e| JsValue::from_str(&e.to_string()))?;
    let e: serde_json::Value = if invocation_events.is_undefined() || invocation_events.is_null() {
        serde_json::Value::Null
    } else {
        serde_wasm_bindgen::from_value(invocation_events).map_err(|e| JsValue::from_str(&e.to_string()))?
    };
    let ctx = json::plain_roles(Some(&s), Some(&e));
    let map: std::collections::BTreeMap<String, String> = ctx.role_ids.into_iter().collect();
    to_js(&map)
}

/// Conformance hook: check one corpus case (JSON text) with the shared Rust
/// checker. Returns `null` on agreement or a description. Not a stable API.
#[wasm_bindgen(js_name = "__checkCase")]
pub fn check_case(case_json: &str, dsl_version: u32) -> Result<JsValue, JsValue> {
    let case: serde_json::Value = serde_json::from_str(case_json).map_err(|e| JsValue::from_str(&e.to_string()))?;
    Ok(match memrail_dsl::conformance::check_case(&case, version(dsl_version)?) {
        Ok(()) => JsValue::NULL,
        Err(msg) => JsValue::from_str(&msg),
    })
}
