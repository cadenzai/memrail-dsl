//! Resource limits shared by both dialects.
//!
//! Parsing and evaluation are recursive; these caps keep stack use bounded so
//! hostile input cannot crash the host process. They sit below the point at
//! which the v2 reference implementation itself fails (Python raises
//! `RecursionError` near 240 levels of parentheses and near 950 chained
//! operators), so every trigger accepted here is also accepted by the
//! reference.

/// Maximum source length in characters.
pub const MAX_SOURCE_CHARS: usize = 65_536;
/// Maximum parenthesis nesting depth.
pub const MAX_NESTING: usize = 100;
/// Maximum number of operator nodes (AND/OR/NOT/arithmetic) in one trigger.
pub const MAX_OPERATORS: usize = 500;

/// Maximum `MATCHES` operators in one (v3) trigger.
pub const MAX_REGEXES: usize = 8;
/// Compiled-program limit per `MATCHES` pattern, in bytes.
pub const REGEX_SIZE_LIMIT: usize = 128 * 1024;
/// Lazy-DFA cache limit per `MATCHES` pattern, in bytes.
pub const REGEX_DFA_LIMIT: usize = 64 * 1024;

pub fn too_long(source: &str) -> bool {
    source.chars().count() > MAX_SOURCE_CHARS
}

pub const TOO_LONG: &str = "Trigger is too long (limit 65536 characters)";
pub const TOO_DEEP: &str = "Trigger is nested too deeply (limit 100 levels of parentheses)";
pub const TOO_MANY: &str = "Trigger has too many operators (limit 500)";
pub const TOO_MANY_REGEXES: &str = "Trigger has too many MATCHES operators (limit 8)";
