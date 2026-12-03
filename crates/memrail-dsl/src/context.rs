//! Evaluation context supplied by the host.

use std::collections::HashMap;

use crate::binding::{BindingContext, BindingRule};
use crate::error::EvalError;
use crate::time::Timestamp;
use crate::value::Value;

/// One event observation. Fields mirror the dicts the reference engine builds;
/// they stay dynamically typed because v2 behaviour depends on the exact host
/// values (for example, a non-string `subject` never matches).
#[derive(Clone, Debug, Default)]
pub struct Event {
    pub subject: Option<Value>,
    pub verb: Option<Value>,
    pub object: Option<Value>,
    /// `None` when the key is absent; `Some(Value::None)` when present but null.
    pub ts: Option<Value>,
    pub attributes: Option<Value>,
    pub project_id: Option<Value>,
    pub project_slug: Option<Value>,
    pub event_id: Option<Value>,
    pub anchor: Option<Value>,
}

impl Event {
    pub fn simple(subject: &str, verb: &str, object: &str, ts: Timestamp) -> Event {
        Event {
            subject: Some(Value::str(subject)),
            verb: Some(Value::str(verb)),
            object: Some(Value::str(object)),
            ts: Some(Value::Datetime(ts)),
            ..Default::default()
        }
    }
}

/// Pluggable `MATCHES` implementation for v2.
///
/// The reference server uses Python's third-party `regex` module with a 20 ms
/// timeout. A host that needs exact parity (the API server) supplies that
/// engine; others get [`DefaultRegex`], a backtracking engine with a step limit
/// that agrees on ordinary patterns.
pub trait RegexSearch {
    fn search(&self, pattern: &str, text: &str) -> Result<bool, EvalError>;
}

/// Default v2 `MATCHES` engine (`fancy-regex`, Python-like syntax).
#[derive(Default, Clone, Copy)]
pub struct DefaultRegex;

/// Translate the Python `re`/`regex` anchors whose meaning differs in Rust
/// engines: outside character classes, `$` also matches before a final
/// newline (unless the pattern enables multi-line mode) and `\Z` is the
/// absolute end of input.
fn python_anchors(pattern: &str) -> String {
    let multiline = pattern.contains("(?m") || pattern.contains("(?im") || pattern.contains("(?sm")
        || pattern.contains("(?ms") || pattern.contains("(?mi");
    let mut out = String::with_capacity(pattern.len() + 8);
    let mut chars = pattern.chars().peekable();
    let mut in_class = false;
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                match chars.next() {
                    Some('Z') if !in_class => out.push_str("\\z"),
                    Some(n) => {
                        out.push('\\');
                        out.push(n);
                    }
                    None => out.push('\\'),
                }
            }
            '[' if !in_class => {
                in_class = true;
                out.push(c);
                // A leading ']' (or '^]') is literal inside a class.
                if chars.peek() == Some(&'^') {
                    out.push(chars.next().unwrap());
                }
                if chars.peek() == Some(&']') {
                    out.push(chars.next().unwrap());
                }
            }
            ']' if in_class => {
                in_class = false;
                out.push(c);
            }
            '$' if !in_class && !multiline => out.push_str("(?=\\n?\\z)"),
            other => out.push(other),
        }
    }
    out
}

impl RegexSearch for DefaultRegex {
    fn search(&self, pattern: &str, text: &str) -> Result<bool, EvalError> {
        let translated = python_anchors(pattern);
        let re = fancy_regex::RegexBuilder::new(&translated)
            .backtrack_limit(1_000_000)
            .delegate_size_limit(crate::limits::REGEX_SIZE_LIMIT)
            .delegate_dfa_size_limit(crate::limits::REGEX_DFA_LIMIT)
            .build()
            .map_err(|e| EvalError::new("ValueError", format!("Invalid regex pattern: {}: {}", pattern, e)))?;
        re.is_match(text).map_err(|e| match e {
            fancy_regex::Error::RuntimeError(_) => {
                EvalError::new("ValueError", "MATCHES regex exceeded the 20 ms limit")
            }
            other => EvalError::new("ValueError", format!("Invalid regex pattern: {}: {}", pattern, other)),
        })
    }
}

/// Everything a trigger can observe.
#[derive(Clone, Debug, Default)]
pub struct Context {
    pub state: HashMap<String, Value>,
    pub tags: HashMap<String, Value>,
    pub events: Vec<Event>,
    /// Evaluation instant (`context_ts`).
    pub current_time: Option<Timestamp>,
    /// v2 only: the instant `COUNT` uses when `current_time` is absent (the
    /// reference falls back to the wall clock). Hosts pass "now".
    pub fallback_now: Option<Timestamp>,
    pub project_id: Option<Value>,
    pub resolved_project_ids: HashMap<String, Value>,
    pub binding: Option<BindingContext>,
    pub rules: Vec<BindingRule>,
    /// Lazily built index: normalized (subject, verb, object) -> event
    /// indexes in input order. Event predicates scan only their bucket.
    #[doc(hidden)]
    pub token_index: std::sync::OnceLock<HashMap<(String, String, String), Vec<usize>>>,
}

impl Context {
    /// Indexes of events whose string subject/verb/object normalize to the
    /// given tokens (which are normalized here too), in input order.
    pub fn events_with_tokens(&self, subject: &str, verb: &str, object: &str) -> &[usize] {
        let index = self.token_index.get_or_init(|| {
            let mut map: HashMap<(String, String, String), Vec<usize>> = HashMap::new();
            for (i, e) in self.events.iter().enumerate() {
                if let (Some(Value::Str(s)), Some(Value::Str(v)), Some(Value::Str(o))) = (&e.subject, &e.verb, &e.object) {
                    let key = (crate::pychar::normalize(s), crate::pychar::normalize(v), crate::pychar::normalize(o));
                    map.entry(key).or_default().push(i);
                }
            }
            map
        });
        let key = (crate::pychar::normalize(subject), crate::pychar::normalize(verb), crate::pychar::normalize(object));
        index.get(&key).map(|v| v.as_slice()).unwrap_or(&[])
    }
}

/// Outcome of evaluating a trigger.
#[derive(Clone, Debug, PartialEq)]
pub struct Outcome {
    /// Whether the trigger fires.
    pub value: bool,
    /// v3 only: the expression evaluated to UNKNOWN (missing or ill-typed
    /// input); `value` is then `false`.
    pub unknown: bool,
    /// Indexes into `Context::events` of events the evaluation inspected and
    /// matched (the reference's `checked_event_ids`), in first-match order.
    pub matched_events: Vec<usize>,
    /// The value the expression produced. Always a boolean in v3; in v2 the
    /// legacy `count_events()` / `last_event_at()` yield an int / datetime /
    /// None, which `AND` and `OR` pass through like Python's `and` / `or`.
    pub raw: crate::value::Value,
}
