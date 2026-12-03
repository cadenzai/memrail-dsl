//! v2 abstract syntax tree (mirrors the reference dataclasses).

use crate::value::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Acc {
    State,
    Tag,
}

impl Acc {
    pub fn as_str(&self) -> &'static str {
        match self {
            Acc::State => "state",
            Acc::Tag => "tag",
        }
    }
}

/// Ordered attribute filters (Python dict insertion order, last write wins).
pub type Attrs = Vec<(String, Value)>;

pub fn attrs_insert(attrs: &mut Attrs, key: String, value: Value) {
    if let Some(slot) = attrs.iter_mut().find(|(k, _)| *k == key) {
        slot.1 = value;
    } else {
        attrs.push((key, value));
    }
}

/// Arithmetic operand / comparison RHS.
#[derive(Clone, Debug)]
pub enum Arith {
    Op(char, Box<Arith>, Box<Arith>),
    Ref(Acc, String),
    Lit(Value),
}

/// Legacy event function payload.
#[derive(Clone, Debug)]
pub struct EventFn {
    pub subject: String,
    pub verb: String,
    pub object: String,
    pub duration: String,
    pub binding: Option<Vec<(String, String)>>,
    pub attributes: Option<Attrs>,
    pub project: Option<String>,
}

#[derive(Clone, Debug)]
pub enum Node {
    And(Box<Node>, Box<Node>),
    Or(Box<Node>, Box<Node>),
    Not(Box<Node>),
    /// `state(nskey, op, literal)`
    StateFn { key: String, op: String, value: Value },
    /// `tag(kind, 'value')`
    TagFn { kind: String, value: Value },
    RecentEvent(EventFn),
    CountEvents(EventFn),
    /// `last_event_at(topic, ...)` — `duration` is unused.
    LastEventAt(EventFn),
    Comparison { acc: Acc, path: String, op: String, rhs: Arith },
    EventAccessor { path: String, duration: String, attributes: Option<Attrs> },
    BoolAccessor { acc: Acc, path: String },
    Exists { acc: Acc, path: String },
    InList { acc: Acc, path: String, values: Vec<Value> },
    StringOp { acc: Acc, path: String, op: String, pattern: String },
    CountCmp { path: String, duration: String, attributes: Option<Attrs>, op: String, value: Value },
    ArithCmp { left: Arith, op: String, right: Arith },
}
