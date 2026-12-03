//! The v2 dialect: the trigger language as implemented by the original
//! Python evaluator, preserved bit-for-bit (quirks included) so deployed
//! policies keep their meaning. See `SPEC.md` § v2.

pub mod analysis;
pub mod ast;
pub mod eval;
pub mod lexer;
pub mod parser;
