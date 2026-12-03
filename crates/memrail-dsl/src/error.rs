//! Errors with the reference implementation's formatting.

use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParseErrorKind {
    /// The expression is not well formed (`DSLSyntaxError`).
    Syntax,
    /// Well formed, but semantically invalid (`DSLValidationError`).
    Validation,
}

impl ParseErrorKind {
    pub fn python_class(&self) -> &'static str {
        match self {
            ParseErrorKind::Syntax => "DSLSyntaxError",
            ParseErrorKind::Validation => "DSLValidationError",
        }
    }
}

/// A parse-time diagnostic. `position` is a character (code point) offset.
#[derive(Clone, Debug, PartialEq)]
pub struct ParseError {
    pub kind: ParseErrorKind,
    pub message: String,
    pub position: usize,
    pub expression: String,
    pub suggestion: String,
}

impl ParseError {
    pub fn syntax(message: impl Into<String>, position: usize, expression: &str) -> Self {
        ParseError {
            kind: ParseErrorKind::Syntax,
            message: message.into(),
            position,
            expression: expression.to_string(),
            suggestion: String::new(),
        }
    }

    pub fn validation(message: impl Into<String>, position: usize, expression: &str) -> Self {
        ParseError {
            kind: ParseErrorKind::Validation,
            message: message.into(),
            position,
            expression: expression.to_string(),
            suggestion: String::new(),
        }
    }

    pub fn with_suggestion(mut self, suggestion: impl Into<String>) -> Self {
        self.suggestion = suggestion.into();
        self
    }

    /// The trigger exceeds the implementation's size/nesting limits
    /// (SPEC.md §5) rather than being malformed. The v2 reference accepts
    /// such triggers, so hosts evaluate them with the reference instead.
    pub fn is_resource_limit(&self) -> bool {
        [crate::limits::TOO_LONG, crate::limits::TOO_DEEP, crate::limits::TOO_MANY].contains(&self.message.as_str())
    }

    /// Character span `[start, end)` suitable for editor diagnostics.
    pub fn span(&self) -> (usize, usize) {
        (self.position, self.position + 1)
    }
}

impl fmt::Display for ParseError {
    /// `DSLError._format_error` from the reference implementation.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let base = if self.expression.is_empty() {
            self.message.clone()
        } else {
            let chars: Vec<char> = self.expression.chars().collect();
            let start = self.position.saturating_sub(15);
            let end = (self.position + 15).min(chars.len());
            let context: String = if start < end { chars[start..end].iter().collect() } else { String::new() };
            let rel = self.position - start;
            let pointer = format!("{}^", " ".repeat(rel));
            format!(
                "{}\n  {}\n  {}\nAt position {}",
                self.message, context, pointer, self.position
            )
        };
        if self.suggestion.is_empty() {
            write!(f, "{}", base)
        } else {
            write!(f, "{}\n\n\u{1F4A1} Suggestion: {}", base, self.suggestion)
        }
    }
}

impl std::error::Error for ParseError {}

/// A runtime evaluation failure. In v2 this mirrors the Python exception the
/// reference evaluator raised; v3 evaluation is total and never fails for
/// well-formed input (only for host/context errors).
#[derive(Clone, Debug, PartialEq)]
pub struct EvalError {
    /// Python exception class (v2) or a stable code (v3), e.g. `ValueError`.
    pub class: String,
    pub message: String,
    /// Events matched before the error (the reference records these in
    /// `checked_event_ids` before raising).
    pub matched_events: Vec<usize>,
}

impl EvalError {
    pub fn new(class: impl Into<String>, message: impl Into<String>) -> Self {
        EvalError { class: class.into(), message: message.into(), matched_events: Vec::new() }
    }
}

impl fmt::Display for EvalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for EvalError {}
