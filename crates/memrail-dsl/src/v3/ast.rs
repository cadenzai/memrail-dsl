//! v3 abstract syntax tree.

use bigdecimal::BigDecimal;
use regex::Regex;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Src {
    State,
    Tag,
}

/// A literal value. Numbers are exact decimals.
#[derive(Clone, Debug, PartialEq)]
pub enum Lit {
    Str(String),
    Num(BigDecimal),
    Bool(bool),
}

impl Lit {
    pub fn type_name(&self) -> &'static str {
        match self {
            Lit::Str(_) => "string",
            Lit::Num(_) => "number",
            Lit::Bool(_) => "boolean",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CmpOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

impl CmpOp {
    pub fn symbol(&self) -> &'static str {
        match self {
            CmpOp::Eq => "==",
            CmpOp::Ne => "!=",
            CmpOp::Lt => "<",
            CmpOp::Le => "<=",
            CmpOp::Gt => ">",
            CmpOp::Ge => ">=",
        }
    }

    pub fn is_ordering(&self) -> bool {
        !matches!(self, CmpOp::Eq | CmpOp::Ne)
    }
}

/// Arithmetic / operand expression.
#[derive(Clone, Debug)]
pub enum Operand {
    Lit(Lit),
    Ref(Src, String),
    Neg(Box<Operand>),
    Bin(char, Box<Operand>, Box<Operand>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StrOp {
    StartsWith,
    EndsWith,
    Contains,
}

/// WHERE value: a literal, or a string template referencing state atoms.
#[derive(Clone, Debug)]
pub enum WhereValue {
    Lit(Lit),
    /// `'{{user.id}}'` — the whole string is one placeholder: typed value.
    Typed(String),
    /// `'u-{{user.id}}'` — string interpolation of the parts.
    Interpolated(Vec<TemplatePart>),
}

#[derive(Clone, Debug)]
pub enum TemplatePart {
    Text(String),
    Key(String),
}

#[derive(Clone, Debug)]
pub struct EventQuery {
    pub project: Option<String>,
    pub subject: String,
    pub verb: String,
    pub object: String,
    /// The path as written after `event.`.
    pub path: String,
    pub window_text: String,
    pub window_micros: i128,
    pub filters: Vec<(String, WhereValue)>,
}

#[derive(Clone, Debug)]
pub enum Expr {
    And(Box<Expr>, Box<Expr>),
    Or(Box<Expr>, Box<Expr>),
    Not(Box<Expr>),
    Cmp(Operand, CmpOp, Operand),
    Truthy(Src, String),
    Exists(Src, String),
    In(Src, String, Vec<Lit>),
    Str(Src, String, StrOp, String),
    Matches(Src, String, Box<Regex>),
    Event(EventQuery),
    Count(EventQuery, CmpOp, BigDecimal),
}
