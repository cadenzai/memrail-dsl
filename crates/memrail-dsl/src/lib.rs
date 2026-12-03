//! # memrail-dsl
//!
//! The reference implementation of the Memrail trigger DSL: one parser,
//! evaluator, and analyzer shared by the Memrail API server and the Python
//! and TypeScript SDKs (via `memrail-dsl` on PyPI and `@memrail/dsl` on npm),
//! so local validation and the server can never disagree.
//!
//! Two dialects are supported, selected per EMU with `dsl_version`:
//!
//! * **v2** — the original language, preserved exactly (including its
//!   quirks) so deployed policies keep their meaning.
//! * **v3** — the same surface syntax with corrected semantics: Kleene
//!   three-valued logic for missing or ill-typed inputs, consistent case
//!   handling, exact decimal numbers, strict durations, half-open windows,
//!   and a linear-time regex dialect compiled at parse time.
//!
//! ```
//! use memrail_dsl::{compile, Version, Context, value::Value};
//!
//! let trigger = compile("state.user.tier IN ['gold', 'platinum']", Version::V3).unwrap();
//! let mut ctx = Context::default();
//! ctx.state.insert("user.tier".into(), Value::str("gold"));
//! assert!(trigger.evaluate(&ctx).unwrap().value);
//! ```

pub mod binding;
#[doc(hidden)]
pub mod conformance;
pub mod context;
pub mod deps;
pub mod duration;
pub mod error;
pub mod json;
pub mod limits;
pub mod pychar;
mod pytables;
pub mod time;
pub mod v2;
pub mod v3;
pub mod value;

pub use context::{Context, DefaultRegex, Event, Outcome, RegexSearch};
pub use deps::Dependencies;
pub use error::{EvalError, ParseError, ParseErrorKind};

/// Unicode version of the CPython tables the v2 dialect uses.
pub const PY_UNICODE_VERSION: &str = pytables::UNICODE_VERSION;

/// Language dialect.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Version {
    V2,
    V3,
}

impl Version {
    pub fn from_number(n: u32) -> Option<Version> {
        match n {
            2 => Some(Version::V2),
            3 => Some(Version::V3),
            _ => None,
        }
    }

    pub fn number(&self) -> u32 {
        match self {
            Version::V2 => 2,
            Version::V3 => 3,
        }
    }
}

#[derive(Clone, Debug)]
enum Program {
    V2(v2::ast::Node),
    V3(v3::ast::Expr),
}

/// A parsed, validated trigger.
#[derive(Clone, Debug)]
pub struct Trigger {
    version: Version,
    source: String,
    program: Program,
    regexes: usize,
}

/// Parse and validate a trigger expression.
pub fn compile(source: &str, version: Version) -> Result<Trigger, ParseError> {
    if limits::too_long(source) {
        return Err(ParseError::validation(limits::TOO_LONG, 0, ""));
    }
    let (program, regexes) = match version {
        Version::V2 => (Program::V2(v2::parser::parse(source)?), 0),
        Version::V3 => {
            let (expr, regexes) = v3::parser::parse_counting_regexes(source)?;
            (Program::V3(expr), regexes)
        }
    };
    Ok(Trigger { version, source: source.to_string(), program, regexes })
}

impl Trigger {
    pub fn version(&self) -> Version {
        self.version
    }

    pub fn source(&self) -> &str {
        &self.source
    }

    /// How many `MATCHES` carry a regex compiled into this trigger (v3; v2
    /// `MATCHES` runs on the host's engine at evaluation). Each holds a
    /// match cache of up to `limits::REGEX_DFA_LIMIT` bytes, and distinct
    /// patterns a program of up to `limits::REGEX_SIZE_LIMIT` — the bound
    /// hosts should use when accounting for cached triggers.
    pub fn compiled_regexes(&self) -> usize {
        self.regexes
    }

    /// Evaluate with the built-in regex engine.
    pub fn evaluate(&self, ctx: &Context) -> Result<Outcome, EvalError> {
        self.evaluate_with(ctx, &DefaultRegex)
    }

    /// Evaluate with a host-supplied v2 `MATCHES` engine (ignored by v3,
    /// whose regexes are compiled into the trigger).
    pub fn evaluate_with(&self, ctx: &Context, regex: &dyn RegexSearch) -> Result<Outcome, EvalError> {
        match &self.program {
            Program::V2(node) => v2::eval::evaluate(node, ctx, regex),
            Program::V3(expr) => v3::eval::evaluate(expr, ctx),
        }
    }

    /// Everything the trigger reads: atoms, events, windows, projects.
    pub fn dependencies(&self) -> Dependencies {
        match &self.program {
            Program::V2(node) => deps::of_v2(node),
            Program::V3(expr) => deps::of_v3(expr),
        }
    }

    /// The v2 AST, for the server's exact-compatibility queries.
    pub fn v2_ast(&self) -> Option<&v2::ast::Node> {
        match &self.program {
            Program::V2(n) => Some(n),
            Program::V3(_) => None,
        }
    }

    pub fn v3_ast(&self) -> Option<&v3::ast::Expr> {
        match &self.program {
            Program::V3(e) => Some(e),
            Program::V2(_) => None,
        }
    }
}
