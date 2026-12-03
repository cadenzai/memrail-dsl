//! Python bindings: `memrail_dsl._native`.

use std::collections::HashMap;

use bigdecimal::BigDecimal;
use memrail_dsl::binding::{BindingContext, BindingRule, Glob, Mode};
use memrail_dsl::time::Timestamp;
use memrail_dsl::value::{py_decimal_str, Value};
use memrail_dsl::{v2, Context, EvalError, Event, ParseError, ParseErrorKind, RegexSearch, Trigger, Version};
use num_bigint::BigInt;
use pyo3::create_exception;
use pyo3::exceptions::{PyException, PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyBool, PyDict, PyFloat, PyInt, PyList, PySet, PyString, PyTuple};

create_exception!(memrail_dsl, DslError, PyException, "Base class for memrail_dsl errors.");
create_exception!(memrail_dsl, DslParseError, DslError, "The trigger could not be compiled.");
create_exception!(memrail_dsl, DslSyntaxError, DslParseError, "The trigger is not well formed.");
create_exception!(memrail_dsl, DslValidationError, DslParseError, "The trigger is well formed but invalid.");
create_exception!(memrail_dsl, DslEvalError, DslError, "Evaluation failed (v2 runtime error).");

fn parse_error(py: Python<'_>, e: ParseError) -> PyErr {
    let err = match e.kind {
        ParseErrorKind::Syntax => DslSyntaxError::new_err(e.to_string()),
        ParseErrorKind::Validation => DslValidationError::new_err(e.to_string()),
    };
    let value = err.value(py);
    let _ = value.setattr("message", e.message.clone());
    let _ = value.setattr("position", e.position);
    let _ = value.setattr("expression", e.expression.clone());
    let _ = value.setattr("suggestion", e.suggestion.clone());
    let _ = value.setattr("python_class", e.kind.python_class());
    let _ = value.setattr("resource_limit", e.is_resource_limit());
    err
}

fn eval_error(py: Python<'_>, e: EvalError) -> PyErr {
    let err = DslEvalError::new_err(e.message.clone());
    let value = err.value(py);
    let _ = value.setattr("message", e.message.clone());
    let _ = value.setattr("python_class", e.class.clone());
    let _ = value.setattr("matched_events", e.matched_events.clone());
    err
}

// --- conversions -------------------------------------------------------------

fn type_name(obj: &Bound<'_, PyAny>) -> PyResult<String> {
    obj.get_type().name()?.extract::<String>()
}

fn to_value(obj: &Bound<'_, PyAny>) -> PyResult<Value> {
    if obj.is_none() {
        return Ok(Value::None);
    }
    if obj.is_instance_of::<PyBool>() {
        return Ok(Value::Bool(obj.extract::<bool>()?));
    }
    if obj.is_instance_of::<PyInt>() {
        return Ok(Value::Int(obj.extract::<BigInt>()?));
    }
    if obj.is_instance_of::<PyFloat>() {
        return Ok(Value::Float(obj.extract::<f64>()?));
    }
    if obj.is_instance_of::<PyString>() {
        return Ok(Value::Str(obj.extract::<String>()?));
    }
    if let Ok(dict) = obj.cast::<PyDict>() {
        let mut items = Vec::with_capacity(dict.len());
        for (k, v) in dict.iter() {
            if k.is_instance_of::<PyString>() {
                items.push((k.extract::<String>()?, to_value(&v)?));
            }
        }
        return Ok(Value::Dict(items));
    }
    if let Ok(list) = obj.cast::<PyList>() {
        return Ok(Value::List(list.iter().map(|x| to_value(&x)).collect::<PyResult<_>>()?));
    }
    if let Ok(tuple) = obj.cast::<PyTuple>() {
        return Ok(Value::List(tuple.iter().map(|x| to_value(&x)).collect::<PyResult<_>>()?));
    }
    let py = obj.py();
    let decimal_type = py.import("decimal")?.getattr("Decimal")?;
    if obj.is_instance(&decimal_type)? {
        let text: String = obj.str()?.extract()?;
        if let Some(special) = memrail_dsl::value::DecSpecial::parse(&text) {
            return Ok(Value::DecimalSpecial(special));
        }
        return text
            .parse::<BigDecimal>()
            .map(Value::Decimal)
            .map_err(|_| PyValueError::new_err(format!("unsupported Decimal value: {}", text)));
    }
    let datetime_type = py.import("datetime")?.getattr("datetime")?;
    if obj.is_instance(&datetime_type)? {
        return Ok(Value::Datetime(to_timestamp(obj)?));
    }
    Err(PyTypeError::new_err(format!("unsupported value type for the DSL: {}", type_name(obj)?)))
}

fn to_timestamp(obj: &Bound<'_, PyAny>) -> PyResult<Timestamp> {
    let iso: String = obj.call_method0("isoformat")?.extract()?;
    Timestamp::parse_iso(&iso).ok_or_else(|| PyValueError::new_err(format!("unparseable datetime: {}", iso)))
}

fn opt_timestamp(obj: Option<&Bound<'_, PyAny>>) -> PyResult<Option<Timestamp>> {
    match obj {
        None => Ok(None),
        Some(o) if o.is_none() => Ok(None),
        Some(o) => to_timestamp(o).map(Some),
    }
}

fn to_py(py: Python<'_>, v: &Value) -> PyResult<Py<PyAny>> {
    Ok(match v {
        Value::None => py.None(),
        Value::Bool(b) => PyBool::new(py, *b).to_owned().into_any().unbind(),
        Value::Int(i) => i.clone().into_pyobject(py)?.into_any().unbind(),
        Value::Float(f) => PyFloat::new(py, *f).into_any().unbind(),
        Value::Decimal(d) => py
            .import("decimal")?
            .getattr("Decimal")?
            .call1((py_decimal_str(d),))?
            .unbind(),
        Value::DecimalSpecial(d) => py.import("decimal")?.getattr("Decimal")?.call1((d.py_str(),))?.unbind(),
        Value::Str(s) => PyString::new(py, s).into_any().unbind(),
        Value::Datetime(t) => {
            let dt = py.import("datetime")?;
            let epoch = if t.naive {
                dt.getattr("datetime")?.call1((1970, 1, 1))?
            } else {
                let utc = dt.getattr("timezone")?.getattr("utc")?;
                dt.getattr("datetime")?.call1((1970, 1, 1, 0, 0, 0, 0, utc))?
            };
            let delta = dt.getattr("timedelta")?.call1((0, 0, t.micros))?;
            epoch.call_method1("__add__", (delta,))?.unbind()
        }
        Value::List(items) => {
            let list = PyList::empty(py);
            for x in items {
                list.append(to_py(py, x)?)?;
            }
            list.into_any().unbind()
        }
        Value::Dict(items) => {
            let dict = PyDict::new(py);
            for (k, x) in items {
                dict.set_item(k, to_py(py, x)?)?;
            }
            dict.into_any().unbind()
        }
    })
}

/// `mapping.get(key)` distinguishing "absent" from "present but None".
fn field(obj: &Bound<'_, PyAny>, key: &str) -> PyResult<Option<Value>> {
    if let Ok(d) = obj.cast::<PyDict>() {
        return match d.get_item(key)? {
            None => Ok(None),
            Some(v) => to_value(&v).map(Some),
        };
    }
    match obj.getattr(key) {
        Ok(v) => to_value(&v).map(Some),
        Err(_) => Ok(None),
    }
}

fn str_field(obj: &Bound<'_, PyAny>, key: &str) -> PyResult<Option<String>> {
    let raw = if let Ok(d) = obj.cast::<PyDict>() {
        d.get_item(key)?
    } else {
        obj.getattr(key).ok()
    };
    match raw {
        None => Ok(None),
        Some(v) if v.is_none() => Ok(None),
        Some(v) => {
            if let Ok(value) = v.getattr("value") {
                if value.is_instance_of::<PyString>() {
                    return Ok(Some(value.extract()?));
                }
            }
            Ok(Some(v.str()?.extract()?))
        }
    }
}

fn to_event(obj: &Bound<'_, PyAny>) -> PyResult<Event> {
    Ok(Event {
        subject: field(obj, "subject")?,
        verb: field(obj, "verb")?,
        object: field(obj, "object")?,
        ts: field(obj, "ts")?,
        attributes: field(obj, "attributes")?,
        project_id: field(obj, "project_id")?,
        project_slug: field(obj, "project_slug")?,
        event_id: field(obj, "event_id")?,
        anchor: field(obj, "anchor")?,
    })
}

fn to_rule(obj: &Bound<'_, PyAny>) -> PyResult<BindingRule> {
    let glob = |k: &str| -> PyResult<Option<Glob>> { Ok(str_field(obj, k)?.map(|s| Glob::new(&s))) };
    let mode = |k: &str| -> PyResult<Mode> {
        let s = str_field(obj, k)?.unwrap_or_else(|| "auto".into());
        Mode::parse(&s).ok_or_else(|| PyValueError::new_err(format!("invalid binding mode {:?}", s)))
    };
    let priority = if let Ok(d) = obj.cast::<PyDict>() {
        d.get_item("priority")?.map(|p| p.extract::<i64>()).transpose()?
    } else {
        obj.getattr("priority").ok().map(|p| p.extract::<i64>()).transpose()?
    };
    Ok(BindingRule {
        project: glob("project")?,
        subject: glob("subject")?,
        verb: glob("verb")?,
        object: glob("object")?,
        defaults_subject: mode("defaults_subject")?,
        defaults_object: mode("defaults_object")?,
        priority: priority.unwrap_or(100),
    })
}

fn to_map(obj: Option<&Bound<'_, PyAny>>) -> PyResult<HashMap<String, Value>> {
    let mut out = HashMap::new();
    if let Some(o) = obj {
        if o.is_none() {
            return Ok(out);
        }
        let d = o.cast::<PyDict>().map_err(|_| PyTypeError::new_err("expected a dict"))?;
        for (k, v) in d.iter() {
            out.insert(k.extract::<String>()?, to_value(&v)?);
        }
    }
    Ok(out)
}

// --- classes -----------------------------------------------------------------

/// Evaluation input: atoms, events, time, and binding configuration.
#[pyclass(name = "Context", module = "memrail_dsl", frozen)]
struct PyContext {
    inner: Context,
}

#[pymethods]
impl PyContext {
    /// `roles` maps role type to id (`{"user": "u-1"}`); a
    /// `BindingContext.to_dict()` mapping (`{"user": {"id": "u-1"}}`) is also
    /// accepted. `None` means "no binding context" (strict roles fail).
    #[new]
    #[pyo3(signature = (*, state=None, tags=None, events=None, current_time=None, fallback_now=None,
                        project_id=None, resolved_project_ids=None, roles=None, binding_rules=None))]
    #[allow(clippy::too_many_arguments)]
    fn new(
        state: Option<&Bound<'_, PyAny>>,
        tags: Option<&Bound<'_, PyAny>>,
        events: Option<&Bound<'_, PyAny>>,
        current_time: Option<&Bound<'_, PyAny>>,
        fallback_now: Option<&Bound<'_, PyAny>>,
        project_id: Option<&Bound<'_, PyAny>>,
        resolved_project_ids: Option<&Bound<'_, PyAny>>,
        roles: Option<&Bound<'_, PyAny>>,
        binding_rules: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        let mut ev = Vec::new();
        if let Some(events) = events.filter(|e| !e.is_none()) {
            for e in events.try_iter()? {
                ev.push(to_event(&e?)?);
            }
        }
        let binding = match roles.filter(|r| !r.is_none()) {
            None => None,
            Some(r) => {
                let d = r.cast::<PyDict>().map_err(|_| PyTypeError::new_err("roles must be a dict"))?;
                let mut role_ids = HashMap::new();
                for (k, v) in d.iter() {
                    let role: String = k.extract()?;
                    let id = if let Ok(props) = v.cast::<PyDict>() {
                        props.get_item("id")?
                    } else {
                        Some(v)
                    };
                    if let Some(id) = id {
                        let text: String = if id.is_instance_of::<PyString>() { id.extract()? } else { id.str()?.extract()? };
                        role_ids.insert(role, text);
                    }
                }
                Some(BindingContext { role_ids })
            }
        };
        let mut rules = Vec::new();
        if let Some(rs) = binding_rules.filter(|r| !r.is_none()) {
            for r in rs.try_iter()? {
                rules.push(to_rule(&r?)?);
            }
        }
        Ok(PyContext {
            inner: Context {
                state: to_map(state)?,
                tags: to_map(tags)?,
                events: ev,
                current_time: opt_timestamp(current_time)?,
                fallback_now: opt_timestamp(fallback_now)?,
                project_id: match project_id {
                    Some(p) if !p.is_none() => Some(to_value(p)?),
                    _ => None,
                },
                resolved_project_ids: to_map(resolved_project_ids)?,
                binding,
                rules,
                token_index: Default::default(),
            },
        })
    }

    #[getter]
    fn event_count(&self) -> usize {
        self.inner.events.len()
    }
}

/// Result of evaluating a trigger.
#[pyclass(name = "Outcome", module = "memrail_dsl", frozen)]
struct PyOutcome {
    /// Whether the trigger fires.
    #[pyo3(get)]
    value: bool,
    /// v3: evaluated to UNKNOWN (missing or ill-typed input).
    #[pyo3(get)]
    unknown: bool,
    /// Indexes of matched events (the reference's `checked_event_ids`).
    #[pyo3(get)]
    matched_events: Vec<usize>,
    raw: Value,
}

#[pymethods]
impl PyOutcome {
    fn __bool__(&self) -> bool {
        self.value
    }

    /// The expression's Python-level value (v2: int/datetime/None from the
    /// legacy count_events()/last_event_at(), passed through AND/OR).
    #[getter]
    fn raw(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        to_py(py, &self.raw)
    }

    fn __repr__(&self) -> String {
        let b = |x: bool| if x { "True" } else { "False" };
        format!("Outcome(value={}, unknown={}, matched_events={:?})", b(self.value), b(self.unknown), self.matched_events)
    }
}

struct PyRegex<'py> {
    func: Bound<'py, PyAny>,
}

impl RegexSearch for PyRegex<'_> {
    fn search(&self, pattern: &str, text: &str) -> Result<bool, EvalError> {
        let py = self.func.py();
        match self.func.call1((pattern, text)) {
            Ok(r) => r.is_truthy().map_err(|e| EvalError::new("TypeError", e.to_string())),
            Err(e) => {
                let class = e
                    .get_type(py)
                    .name()
                    .and_then(|n| n.extract::<String>())
                    .unwrap_or_else(|_| "Exception".into());
                let message = e.value(py).str().and_then(|s| s.extract::<String>()).unwrap_or_default();
                Err(EvalError::new(class, message))
            }
        }
    }
}

/// A compiled trigger.
#[pyclass(name = "Trigger", module = "memrail_dsl", frozen)]
struct PyTrigger {
    inner: Trigger,
}

fn deps_to_py(py: Python<'_>, d: &memrail_dsl::Dependencies) -> PyResult<Py<PyAny>> {
    let out = PyDict::new(py);
    out.set_item("state_keys", d.state_keys.clone())?;
    out.set_item("tag_kinds", d.tag_kinds.clone())?;
    out.set_item("regexes", d.regexes.clone())?;
    let events = PyList::empty(py);
    for e in &d.events {
        let item = PyDict::new(py);
        item.set_item("path", &e.path)?;
        item.set_item("project", &e.project)?;
        item.set_item("window", &e.window)?;
        item.set_item("attribute_keys", e.attribute_keys.clone())?;
        item.set_item("template_keys", e.template_keys.clone())?;
        item.set_item("counted", e.counted)?;
        events.append(item)?;
    }
    out.set_item("events", events)?;
    let comparisons = PyList::empty(py);
    for c in &d.comparisons {
        let item = PyDict::new(py);
        item.set_item("source", &c.source)?;
        item.set_item("key", &c.key)?;
        item.set_item("operator", &c.operator)?;
        comparisons.append(item)?;
    }
    out.set_item("comparisons", comparisons)?;
    Ok(out.into_any().unbind())
}

impl PyTrigger {
    fn v2(&self) -> PyResult<&v2::ast::Node> {
        self.inner
            .v2_ast()
            .ok_or_else(|| PyValueError::new_err("this query is only defined for dsl_version 2"))
    }
}

#[pymethods]
impl PyTrigger {
    #[getter]
    fn version(&self) -> u32 {
        self.inner.version().number()
    }

    #[getter]
    fn source(&self) -> &str {
        self.inner.source()
    }

    /// Evaluate against `ctx`. For v2, `regex` may be a callable
    /// `(pattern, text) -> bool` implementing MATCHES; exceptions it raises
    /// surface as `DslEvalError` with `python_class` set to their type.
    #[pyo3(signature = (ctx, regex=None))]
    fn evaluate(&self, py: Python<'_>, ctx: &PyContext, regex: Option<Bound<'_, PyAny>>) -> PyResult<PyOutcome> {
        let result = match regex.filter(|r| !r.is_none()) {
            Some(func) => self.inner.evaluate_with(&ctx.inner, &PyRegex { func }),
            None => self.inner.evaluate(&ctx.inner),
        };
        match result {
            Ok(o) => Ok(PyOutcome { value: o.value, unknown: o.unknown, matched_events: o.matched_events, raw: o.raw }),
            Err(e) => Err(eval_error(py, e)),
        }
    }

    /// Number of `MATCHES` with a regex compiled into the trigger (v3), for
    /// memory accounting by hosts that cache compiled triggers.
    #[getter]
    fn compiled_regexes(&self) -> usize {
        self.inner.compiled_regexes()
    }

    /// Complete dependency set (state keys, tag kinds, events, regexes).
    fn dependencies(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        deps_to_py(py, &self.inner.dependencies())
    }

    /// v2: `extract_event_patterns_from_ast` (exact reference behaviour).
    fn event_patterns(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let list = PyList::empty(py);
        for p in v2::analysis::event_patterns(self.v2()?) {
            let d = PyDict::new(py);
            d.set_item("event_path", p.event_path)?;
            d.set_item("duration", to_py(py, &p.duration)?)?;
            match p.attributes {
                None => d.set_item("attributes", py.None())?,
                Some(attrs) => {
                    let a = PyDict::new(py);
                    for (k, v) in attrs {
                        a.set_item(k, to_py(py, &v)?)?;
                    }
                    d.set_item("attributes", a)?;
                }
            }
            list.append(d)?;
        }
        Ok(list.into_any().unbind())
    }

    /// v2: `extract_required_projects_from_trigger` (exact reference behaviour).
    fn required_projects<'py>(&self, py: Python<'py>, current_project_id: &str) -> PyResult<Bound<'py, PySet>> {
        PySet::new(py, v2::analysis::required_projects(self.v2()?, current_project_id))
    }

    /// Event-store queries to run before evaluation: v2 returns the exact
    /// reference `event_patterns()`; v3 returns patterns with only string and
    /// boolean literal filters pushed down (the evaluator re-checks).
    fn loader_patterns(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let Some(expr) = self.inner.v3_ast() else { return self.event_patterns(py) };
        let list = PyList::empty(py);
        for p in memrail_dsl::v3::plan::loader_patterns(expr) {
            let d = PyDict::new(py);
            d.set_item("event_path", p.event_path)?;
            d.set_item("duration", p.duration)?;
            let a = PyDict::new(py);
            for (k, v) in p.attributes {
                match v {
                    memrail_dsl::v3::ast::Lit::Str(s) => a.set_item(k, s)?,
                    memrail_dsl::v3::ast::Lit::Bool(b) => a.set_item(k, b)?,
                    memrail_dsl::v3::ast::Lit::Num(_) => {}
                }
            }
            d.set_item("attributes", if a.is_empty() { py.None() } else { a.into_any().unbind() })?;
            list.append(d)?;
        }
        Ok(list.into_any().unbind())
    }

    /// Projects whose events must be loaded (both dialects).
    fn loader_projects<'py>(&self, py: Python<'py>, current_project_id: &str) -> PyResult<Bound<'py, PySet>> {
        match self.inner.v3_ast() {
            Some(expr) => PySet::new(py, memrail_dsl::v3::plan::required_projects(expr, current_project_id)),
            None => self.required_projects(py, current_project_id),
        }
    }

    /// v2: `extract_variables_from_trigger` (exact reference behaviour).
    fn variables(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let (state, tags) = v2::analysis::variables(self.v2()?);
        let d = PyDict::new(py);
        d.set_item("state_keys", state)?;
        d.set_item("tag_kinds", tags)?;
        Ok(d.into_any().unbind())
    }

    fn __repr__(&self) -> String {
        format!("Trigger(version={}, source={:?})", self.inner.version().number(), self.inner.source())
    }
}

/// Compile a trigger. Raises `DslSyntaxError` / `DslValidationError`.
#[pyfunction]
#[pyo3(signature = (source, version=2))]
fn compile(py: Python<'_>, source: &str, version: u32) -> PyResult<PyTrigger> {
    let v = Version::from_number(version)
        .ok_or_else(|| PyValueError::new_err(format!("unsupported dsl_version {} (expected 2 or 3)", version)))?;
    memrail_dsl::compile(source, v)
        .map(|inner| PyTrigger { inner })
        .map_err(|e| parse_error(py, e))
}

/// v2 `parse_iso8601_duration(s).total_seconds()`.
#[pyfunction]
fn v2_duration_seconds(py: Python<'_>, s: &str) -> PyResult<f64> {
    memrail_dsl::duration::v2_timedelta_micros(s)
        .map(|us| us as f64 / 1e6)
        .map_err(|e| eval_error(py, EvalError::new(e.class, e.message)))
}

/// v2 `canonicalize_event_patterns` (exact reference behaviour).
#[pyfunction]
fn canonicalize_event_patterns(py: Python<'_>, patterns: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let mut values = Vec::new();
    for p in patterns.try_iter()? {
        values.push(to_value(&p?)?);
    }
    let out = PyList::empty(py);
    let canonical = memrail_dsl::v2::analysis::canonicalize_event_patterns(&values)
        .map_err(|e| eval_error(py, EvalError::new(e.class, e.message)))?;
    for v in canonical {
        out.append(to_py(py, &v)?)?;
    }
    Ok(out.into_any().unbind())
}

/// `build_invocation_binding_context`: role ids from invocation atoms.
/// `state` is an ordered mapping or sequence of `(key, value)`; `anchors` a
/// sequence of `{"subject": {"type", "id"}, "object": {...}}` (invocation
/// events only). Returns `{role: id}`.
#[pyfunction]
fn roles_from_atoms(py: Python<'_>, state: &Bound<'_, PyAny>, anchors: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let mut pairs = Vec::new();
    if let Ok(d) = state.cast::<PyDict>() {
        for (k, v) in d.iter() {
            pairs.push((k.extract::<String>()?, to_value(&v)?));
        }
    } else {
        for item in state.try_iter()? {
            let (k, v): (String, Bound<'_, PyAny>) = item?.extract()?;
            pairs.push((k, to_value(&v)?));
        }
    }
    let role = |a: Option<Value>| -> Option<(String, String)> {
        let a = a?;
        match (a.get("type")?, a.get("id")?) {
            (Value::Str(t), Value::Str(i)) => Some((t.clone(), i.clone())),
            _ => None,
        }
    };
    let mut parsed = Vec::new();
    for a in anchors.try_iter()? {
        let a = to_value(&a?)?;
        parsed.push(memrail_dsl::binding::InvocationAnchor {
            subject: role(a.get("subject").cloned()),
            object: role(a.get("object").cloned()),
        });
    }
    let ctx = memrail_dsl::binding::roles_from_atoms(&pairs, &parsed);
    let out = PyDict::new(py);
    for (k, v) in ctx.role_ids {
        out.set_item(k, v)?;
    }
    Ok(out.into_any().unbind())
}

/// `fnmatch.fnmatchcase(token, pattern)` as used by team binding rules
/// (exposed for conformance testing).
#[pyfunction]
fn _fnmatch(token: &str, pattern: &str) -> bool {
    Glob::new(pattern).matches(token)
}

/// The v2 identity normalization: NFKC, casefold, strip.
#[pyfunction]
fn normalize(s: &str) -> String {
    memrail_dsl::pychar::normalize(s)
}

/// Length of a v3 duration in seconds (strict parser).
#[pyfunction]
fn duration_seconds(s: &str) -> PyResult<f64> {
    memrail_dsl::duration::parse_v3(s)
        .map(|us| us as f64 / 1e6)
        .map_err(PyValueError::new_err)
}

#[pymodule]
fn _native(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    m.add_class::<PyContext>()?;
    m.add_class::<PyTrigger>()?;
    m.add_class::<PyOutcome>()?;
    m.add_function(wrap_pyfunction!(compile, m)?)?;
    m.add_function(wrap_pyfunction!(normalize, m)?)?;
    m.add_function(wrap_pyfunction!(duration_seconds, m)?)?;
    m.add_function(wrap_pyfunction!(v2_duration_seconds, m)?)?;
    m.add_function(wrap_pyfunction!(canonicalize_event_patterns, m)?)?;
    m.add_function(wrap_pyfunction!(roles_from_atoms, m)?)?;
    m.add_function(wrap_pyfunction!(_fnmatch, m)?)?;
    m.add("DslError", py.get_type::<DslError>())?;
    m.add("DslParseError", py.get_type::<DslParseError>())?;
    m.add("DslSyntaxError", py.get_type::<DslSyntaxError>())?;
    m.add("DslValidationError", py.get_type::<DslValidationError>())?;
    m.add("DslEvalError", py.get_type::<DslEvalError>())?;
    m.add("__version__", env!("CARGO_PKG_VERSION"))?;
    m.add("PY_UNICODE_VERSION", memrail_dsl::PY_UNICODE_VERSION)?;
    Ok(())
}
