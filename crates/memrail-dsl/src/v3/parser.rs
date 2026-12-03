//! v3 lexer and parser.

use bigdecimal::BigDecimal;
use std::collections::HashMap;

use regex::RegexBuilder;

use super::ast::{CmpOp, EventQuery, Expr, Lit, Operand, Src, StrOp, TemplatePart, WhereValue};
use crate::duration;
use crate::error::ParseError;
use crate::pychar;

type PResult<T> = Result<T, ParseError>;


#[derive(Clone, Debug, PartialEq)]
enum T {
    Name(String),
    Str(String),
    Num(String),
    Kw(&'static str),
    Op(&'static str),
    LParen,
    RParen,
    LBracket,
    RBracket,
    Comma,
    Eof,
}

impl T {
    fn describe(&self) -> String {
        match self {
            T::Name(n) => format!("'{}'", n),
            T::Str(_) => "a string".into(),
            T::Num(n) => format!("number {}", n),
            T::Kw(k) => format!("'{}'", k),
            T::Op(o) => format!("'{}'", o),
            T::LParen => "'('".into(),
            T::RParen => "')'".into(),
            T::LBracket => "'['".into(),
            T::RBracket => "']'".into(),
            T::Comma => "','".into(),
            T::Eof => "end of expression".into(),
        }
    }
}

#[derive(Clone, Debug)]
struct Tok {
    t: T,
    pos: usize,
}

const KEYWORDS: [&str; 11] = [
    "AND", "OR", "NOT", "IN", "EXISTS", "COUNT", "WHERE", "STARTS_WITH", "ENDS_WITH", "CONTAINS", "MATCHES",
];

fn lex(src: &str) -> PResult<Vec<Tok>> {
    let chars: Vec<char> = src.chars().collect();
    let mut toks = Vec::new();
    let mut i = 0;
    let err = |msg: String, pos: usize| ParseError::syntax(msg, pos, src);
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        let start = i;
        if c == '\'' {
            i += 1;
            let mut s = String::new();
            loop {
                match chars.get(i) {
                    None => return Err(err("Unterminated string literal".into(), start)),
                    Some('\'') => {
                        i += 1;
                        break;
                    }
                    Some('\\') => {
                        match chars.get(i + 1) {
                            None => return Err(err("Unterminated string literal".into(), start)),
                            Some('\'') => s.push('\''),
                            Some('\\') => s.push('\\'),
                            Some(other) => {
                                s.push('\\');
                                s.push(*other);
                            }
                        }
                        i += 2;
                    }
                    Some(ch) => {
                        s.push(*ch);
                        i += 1;
                    }
                }
            }
            toks.push(Tok { t: T::Str(s), pos: start });
            continue;
        }
        if c.is_ascii_digit() {
            while i < chars.len() && chars[i].is_ascii_digit() {
                i += 1;
            }
            if i < chars.len() && chars[i] == '.' {
                i += 1;
                if !(i < chars.len() && chars[i].is_ascii_digit()) {
                    return Err(err("Expected digits after the decimal point".into(), i).with_suggestion("Write 5.0 or 5, not 5."));
                }
                while i < chars.len() && chars[i].is_ascii_digit() {
                    i += 1;
                }
            }
            if i < chars.len() && (chars[i].is_ascii_alphabetic() || chars[i] == '_') {
                return Err(err("Numbers cannot be followed directly by letters".into(), i));
            }
            toks.push(Tok { t: T::Num(chars[start..i].iter().collect()), pos: start });
            continue;
        }
        if c.is_ascii_alphabetic() || c == '_' {
            // Dotted name. Hyphens are allowed in event paths (project slugs).
            let mut segments: Vec<String> = Vec::new();
            loop {
                let seg_start = i;
                let allow_hyphen = segments.first().map(|s| s == "event").unwrap_or(false);
                if allow_hyphen && chars.get(i) == Some(&'-') {
                    return Err(err("Name segments cannot start with '-'".into(), i));
                }
                while i < chars.len()
                    && (chars[i].is_ascii_alphanumeric() || chars[i] == '_' || (allow_hyphen && chars[i] == '-'))
                {
                    i += 1;
                }
                if i == seg_start {
                    return Err(err("Expected a name segment after '.'".into(), i));
                }
                segments.push(chars[seg_start..i].iter().collect());
                if i < chars.len() && chars[i] == '.' {
                    i += 1;
                    continue;
                }
                break;
            }
            let name = segments.join(".");
            if segments.len() == 1 {
                if let Some(k) = KEYWORDS.iter().find(|k| **k == name) {
                    toks.push(Tok { t: T::Kw(k), pos: start });
                    continue;
                }
                if let Some(k) = KEYWORDS.iter().find(|k| k.eq_ignore_ascii_case(&name)) {
                    return Err(err(format!("Keywords are uppercase: use '{}', not '{}'", k, name), start));
                }
                // Legacy function syntax: name '('
                let mut j = i;
                while j < chars.len() && chars[j].is_whitespace() {
                    j += 1;
                }
                if j < chars.len() && chars[j] == '(' {
                    let hint = match name.as_str() {
                        "state" => "Use accessor syntax: state.user.tier == 'gold'",
                        "tag" => "Use accessor syntax: tag.intent == 'billing'",
                        "recent_event" => "Use: event.user.clicked.button IN 'PT1H'",
                        "count_events" => "Use: COUNT event.user.clicked.button IN 'PT1H' >= 3",
                        "last_event_at" => "Use an event predicate with a window: event.user.clicked.button IN 'P30D'",
                        _ => "Functions are not part of the v3 language",
                    };
                    return Err(ParseError::validation(
                        format!("Function syntax '{}(...)' is not supported in dsl_version 3", name),
                        start,
                        src,
                    )
                    .with_suggestion(hint));
                }
            }
            toks.push(Tok { t: T::Name(name), pos: start });
            continue;
        }
        let next = chars.get(i + 1).copied();
        let two = |a: char, b: char| c == a && next == Some(b);
        let (t, len) = if two('=', '=') {
            (T::Op("=="), 2)
        } else if two('!', '=') {
            (T::Op("!="), 2)
        } else if two('<', '=') {
            (T::Op("<="), 2)
        } else if two('>', '=') {
            (T::Op(">="), 2)
        } else if two('&', '&') {
            return Err(err("Unexpected '&&'".into(), start).with_suggestion("Use AND"));
        } else if two('|', '|') {
            return Err(err("Unexpected '||'".into(), start).with_suggestion("Use OR"));
        } else {
            match c {
                '<' => (T::Op("<"), 1),
                '>' => (T::Op(">"), 1),
                '+' => (T::Op("+"), 1),
                '-' => (T::Op("-"), 1),
                '*' => (T::Op("*"), 1),
                '/' => (T::Op("/"), 1),
                '(' => (T::LParen, 1),
                ')' => (T::RParen, 1),
                '[' => (T::LBracket, 1),
                ']' => (T::RBracket, 1),
                ',' => (T::Comma, 1),
                '=' => return Err(err("Unexpected '='".into(), start).with_suggestion("Use '==' for equality")),
                '!' => return Err(err("Unexpected '!'".into(), start).with_suggestion("Use NOT, or '!=' for inequality")),
                '"' => {
                    return Err(err("Strings use single quotes".into(), start).with_suggestion("Write 'gold', not \"gold\""))
                }
                other => return Err(err(format!("Unexpected character {:?}", other), start)),
            }
        };
        toks.push(Tok { t, pos: start });
        i += len;
    }
    toks.push(Tok { t: T::Eof, pos: chars.len() });
    Ok(toks)
}

/// `^[a-z][a-z0-9_]*(\.[a-z][a-z0-9_]*){1,6}$` — the StateAtom key pattern.
fn state_key_ok(k: &str) -> bool {
    let segs: Vec<&str> = k.split('.').collect();
    (2..=7).contains(&segs.len())
        && segs.iter().all(|s| {
            let mut cs = s.chars();
            matches!(cs.next(), Some(c) if c.is_ascii_lowercase())
                && cs.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        })
}

pub fn parse(source: &str) -> PResult<Expr> {
    parse_counting_regexes(source).map(|(e, _)| e)
}

/// Parse, also returning how many `MATCHES` the trigger contains.
pub fn parse_counting_regexes(source: &str) -> PResult<(Expr, usize)> {
    if source.trim().is_empty() {
        return Err(ParseError::syntax("Empty expression", 0, source));
    }
    let toks = lex(source)?;
    let mut p = Parser { src: source, toks, i: 0, nesting: 0, operators: 0, regexes: 0, compiled: HashMap::new() };
    let e = p.or()?;
    if p.peek() != &T::Eof {
        return Err(p.err(format!("Unexpected {} after a complete expression", p.peek().describe())));
    }
    Ok((e, p.regexes))
}

struct Parser<'a> {
    src: &'a str,
    toks: Vec<Tok>,
    i: usize,
    nesting: usize,
    operators: usize,
    regexes: usize,
    /// Identical patterns share one compiled program.
    compiled: HashMap<String, regex::Regex>,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> &T {
        &self.toks[self.i].t
    }

    fn peek_at(&self, k: usize) -> &T {
        &self.toks[(self.i + k).min(self.toks.len() - 1)].t
    }

    fn pos(&self) -> usize {
        self.toks[self.i].pos
    }

    fn bump(&mut self) -> T {
        let t = self.toks[self.i].t.clone();
        if self.i < self.toks.len() - 1 {
            self.i += 1;
        }
        t
    }

    fn operator(&mut self) -> PResult<()> {
        self.operators += 1;
        if self.operators > crate::limits::MAX_OPERATORS {
            return Err(self.verr(crate::limits::TOO_MANY, self.pos()));
        }
        Ok(())
    }

    fn enter(&mut self) -> PResult<()> {
        self.nesting += 1;
        if self.nesting > crate::limits::MAX_NESTING {
            return Err(self.verr(crate::limits::TOO_DEEP, self.pos()));
        }
        Ok(())
    }

    fn err(&self, msg: impl Into<String>) -> ParseError {
        ParseError::syntax(msg, self.pos(), self.src)
    }

    fn verr(&self, msg: impl Into<String>, pos: usize) -> ParseError {
        ParseError::validation(msg, pos, self.src)
    }

    fn expect(&mut self, t: T, what: &str) -> PResult<()> {
        if *self.peek() == t {
            self.bump();
            Ok(())
        } else {
            Err(self.err(format!("Expected {}, found {}", what, self.peek().describe())))
        }
    }

    fn or(&mut self) -> PResult<Expr> {
        let mut e = self.and()?;
        while self.peek() == &T::Kw("OR") {
            self.operator()?;
            self.bump();
            let r = self.and()?;
            e = Expr::Or(Box::new(e), Box::new(r));
        }
        Ok(e)
    }

    fn and(&mut self) -> PResult<Expr> {
        let mut e = self.not()?;
        while self.peek() == &T::Kw("AND") {
            self.operator()?;
            self.bump();
            let r = self.not()?;
            e = Expr::And(Box::new(e), Box::new(r));
        }
        Ok(e)
    }

    fn not(&mut self) -> PResult<Expr> {
        if self.peek() == &T::Kw("NOT") {
            self.operator()?;
            self.enter()?;
            self.bump();
            let inner = self.not()?;
            self.nesting -= 1;
            return Ok(Expr::Not(Box::new(inner)));
        }
        self.atom()
    }

    fn atom(&mut self) -> PResult<Expr> {
        match self.peek().clone() {
            T::Kw("COUNT") => self.count(),
            T::Name(n) if n.starts_with("event.") => {
                let q = self.event_query()?;
                Ok(Expr::Event(q))
            }
            T::Name(n) if n == "event" => Err(self.err("Event predicates need a path: event.subject.verb.object")),
            T::LParen => {
                // Either a parenthesized boolean expression or an arithmetic
                // operand that starts a comparison; try the comparison first.
                let save = (self.i, self.nesting, self.operators);
                match self.comparison() {
                    Ok(e) => Ok(e),
                    Err(cmp_err) => {
                        if cmp_err.message == crate::limits::TOO_DEEP || cmp_err.message == crate::limits::TOO_MANY {
                            return Err(cmp_err);
                        }
                        (self.i, self.nesting, self.operators) = save;
                        self.enter()?;
                        self.bump();
                        match self.or() {
                            Ok(e) => {
                                self.expect(T::RParen, "')'")?;
                                self.nesting -= 1;
                                Ok(e)
                            }
                            Err(group_err) => Err(if group_err.position >= cmp_err.position { group_err } else { cmp_err }),
                        }
                    }
                }
            }
            _ => self.predicate(),
        }
    }

    fn reference(&mut self) -> PResult<Option<(Src, String)>> {
        let pos = self.pos();
        let T::Name(n) = self.peek().clone() else { return Ok(None) };
        if let Some(key) = n.strip_prefix("state.") {
            if !state_key_ok(key) {
                return Err(self
                    .verr(format!("Invalid state key '{}'", key), pos)
                    .with_suggestion("State keys are 2-7 lowercase segments of [a-z0-9_], e.g. state.user.tier"));
            }
            self.bump();
            return Ok(Some((Src::State, key.to_string())));
        }
        if let Some(kind) = n.strip_prefix("tag.") {
            self.bump();
            return Ok(Some((Src::Tag, pychar::normalize(kind))));
        }
        Ok(None)
    }

    fn predicate(&mut self) -> PResult<Expr> {
        let save = self.i;
        if let Some((src, key)) = self.reference()? {
            match self.peek().clone() {
                T::Kw("EXISTS") => {
                    self.bump();
                    return Ok(Expr::Exists(src, key));
                }
                T::Kw("IN") => {
                    self.bump();
                    let list = self.list()?;
                    return Ok(Expr::In(src, key, list));
                }
                T::Kw(op @ ("STARTS_WITH" | "ENDS_WITH" | "CONTAINS")) => {
                    self.bump();
                    let T::Str(pat) = self.bump() else {
                        return Err(self.err(format!("Expected a string after {}", op)));
                    };
                    let op = match op {
                        "STARTS_WITH" => StrOp::StartsWith,
                        "ENDS_WITH" => StrOp::EndsWith,
                        _ => StrOp::Contains,
                    };
                    return Ok(Expr::Str(src, key, op, pat));
                }
                T::Kw("MATCHES") => {
                    self.bump();
                    let pos = self.pos();
                    let T::Str(pat) = self.bump() else {
                        return Err(self.err("Expected a regex string after MATCHES"));
                    };
                    self.regexes += 1;
                    if self.regexes > crate::limits::MAX_REGEXES {
                        return Err(self.verr(crate::limits::TOO_MANY_REGEXES, pos));
                    }
                    let re = match self.compiled.get(&pat) {
                        Some(re) => re.clone(),
                        None => {
                            let re = RegexBuilder::new(&pat)
                                .size_limit(crate::limits::REGEX_SIZE_LIMIT)
                                .dfa_size_limit(crate::limits::REGEX_DFA_LIMIT)
                                .build()
                                .map_err(|e| self.verr(format!("Invalid MATCHES pattern: {}", e), pos))?;
                            self.compiled.insert(pat.clone(), re.clone());
                            re
                        }
                    };
                    return Ok(Expr::Matches(src, key, Box::new(re)));
                }
                T::Kw("AND") | T::Kw("OR") | T::RParen | T::Eof => return Ok(Expr::Truthy(src, key)),
                _ => {}
            }
            self.i = save;
        }
        self.comparison()
    }

    fn comparison(&mut self) -> PResult<Expr> {
        let left = self.operand()?;
        let pos = self.pos();
        let op = self.cmp_op().ok_or_else(|| {
            self.err(format!("Expected a comparison operator (==, !=, <, <=, >, >=), found {}", self.peek().describe()))
        })?;
        let right = self.operand()?;
        if op.is_ordering() {
            for side in [&left, &right] {
                if let Operand::Lit(l @ (Lit::Str(_) | Lit::Bool(_))) = side {
                    return Err(self.verr(
                        format!("'{}' compares numbers; {} is a {}", op.symbol(), lit_text(l), l.type_name()),
                        pos,
                    ));
                }
            }
        }
        if let (Operand::Lit(a), Operand::Lit(b)) = (&left, &right) {
            if a.type_name() != b.type_name() {
                return Err(self.verr(
                    format!("Comparing a {} with a {} is never true", a.type_name(), b.type_name()),
                    pos,
                ));
            }
        }
        Ok(Expr::Cmp(left, op, right))
    }

    fn cmp_op(&mut self) -> Option<CmpOp> {
        let op = match self.peek() {
            T::Op("==") => CmpOp::Eq,
            T::Op("!=") => CmpOp::Ne,
            T::Op("<") => CmpOp::Lt,
            T::Op("<=") => CmpOp::Le,
            T::Op(">") => CmpOp::Gt,
            T::Op(">=") => CmpOp::Ge,
            _ => return None,
        };
        self.bump();
        Some(op)
    }

    fn operand(&mut self) -> PResult<Operand> {
        let mut e = self.term()?;
        loop {
            let op = match self.peek() {
                T::Op("+") => '+',
                T::Op("-") => '-',
                _ => return Ok(e),
            };
            self.operator()?;
            self.bump();
            let r = self.term()?;
            e = Operand::Bin(op, Box::new(e), Box::new(r));
        }
    }

    fn term(&mut self) -> PResult<Operand> {
        let mut e = self.unary()?;
        loop {
            let op = match self.peek() {
                T::Op("*") => '*',
                T::Op("/") => '/',
                _ => return Ok(e),
            };
            self.operator()?;
            self.bump();
            let r = self.unary()?;
            e = Operand::Bin(op, Box::new(e), Box::new(r));
        }
    }

    fn unary(&mut self) -> PResult<Operand> {
        if self.peek() == &T::Op("-") {
            self.operator()?;
            self.enter()?;
            self.bump();
            let inner = self.unary()?;
            self.nesting -= 1;
            return Ok(match inner {
                Operand::Lit(Lit::Num(n)) => Operand::Lit(Lit::Num(-n)),
                other => Operand::Neg(Box::new(other)),
            });
        }
        self.primary()
    }

    fn primary(&mut self) -> PResult<Operand> {
        if let Some((src, key)) = self.reference()? {
            return Ok(Operand::Ref(src, key));
        }
        match self.peek().clone() {
            T::Num(n) => {
                self.bump();
                Ok(Operand::Lit(Lit::Num(n.parse::<BigDecimal>().expect("lexed number"))))
            }
            T::Str(s) => {
                self.bump();
                Ok(Operand::Lit(Lit::Str(s)))
            }
            T::Name(n) if n == "true" || n == "false" => {
                self.bump();
                Ok(Operand::Lit(Lit::Bool(n == "true")))
            }
            T::LParen => {
                self.enter()?;
                self.bump();
                let e = self.operand()?;
                self.expect(T::RParen, "')'")?;
                self.nesting -= 1;
                Ok(e)
            }
            T::Name(n) => Err(self
                .err(format!("Unknown name '{}'", n))
                .with_suggestion("References start with state. or tag.; events with event.")),
            other => Err(self.err(format!("Expected a value, found {}", other.describe()))),
        }
    }

    fn literal(&mut self) -> PResult<Lit> {
        match self.unary()? {
            Operand::Lit(l) => Ok(l),
            _ => Err(self.err("Expected a literal (string, number, true or false)")),
        }
    }

    fn list(&mut self) -> PResult<Vec<Lit>> {
        let pos = self.pos();
        self.expect(T::LBracket, "'[' to start a list")?;
        let mut items = Vec::new();
        if self.peek() != &T::RBracket {
            loop {
                items.push(self.literal()?);
                if self.peek() == &T::Comma {
                    self.bump();
                    continue;
                }
                break;
            }
        }
        self.expect(T::RBracket, "',' or ']'")?;
        if let Some(first) = items.first() {
            if let Some(odd) = items.iter().find(|l| l.type_name() != first.type_name()) {
                return Err(self.verr(
                    format!(
                        "IN lists must have one type; found a {} and a {}",
                        first.type_name(),
                        odd.type_name()
                    ),
                    pos,
                ));
            }
        }
        Ok(items)
    }

    fn event_query(&mut self) -> PResult<EventQuery> {
        let pos = self.pos();
        let T::Name(name) = self.bump() else { unreachable!() };
        let path = name["event.".len()..].to_string();
        let parts: Vec<&str> = path.split('.').collect();
        let (project, s, v, o) = match parts.len() {
            3 => (None, parts[0], parts[1], parts[2]),
            4 => (Some(parts[0].to_string()), parts[1], parts[2], parts[3]),
            n => {
                return Err(self
                    .verr(format!("Event paths have 3 or 4 parts, '{}' has {}", path, n), pos)
                    .with_suggestion("event.subject.verb.object or event.project.subject.verb.object"))
            }
        };
        let mut filters: Vec<(String, WhereValue)> = Vec::new();
        if self.peek() == &T::Kw("WHERE") {
            self.bump();
            loop {
                let apos = self.pos();
                let T::Name(attr) = self.bump() else {
                    return Err(self.err("Expected an attribute name in WHERE"));
                };
                if self.peek() != &T::Op("==") {
                    return Err(self.err("WHERE conditions use ==").with_suggestion("WHERE user_id == '{{user.id}}'"));
                }
                self.bump();
                let value = match self.peek().clone() {
                    T::Str(s) if s.contains("{{") => {
                        let tpos = self.pos();
                        self.bump();
                        template(&s).map_err(|m| self.verr(m, tpos))?
                    }
                    _ => WhereValue::Lit(self.literal()?),
                };
                if filters.iter().any(|(k, _)| *k == attr) {
                    return Err(self.verr(format!("Attribute '{}' is filtered twice", attr), apos));
                }
                filters.push((attr, value));
                if self.peek() == &T::Kw("AND") && matches!(self.peek_at(1), T::Name(_)) && self.peek_at(2) == &T::Op("==") {
                    self.bump();
                    continue;
                }
                break;
            }
        }
        if self.peek() != &T::Kw("IN") {
            return Err(self
                .err(format!("Expected IN and a window after the event path, found {}", self.peek().describe()))
                .with_suggestion("event.user.clicked.button IN 'PT1H'"));
        }
        self.bump();
        let wpos = self.pos();
        let T::Str(window) = self.bump() else {
            return Err(self.err("Expected a duration string after IN, e.g. 'PT1H'"));
        };
        let micros = duration::parse_v3(&window).map_err(|m| self.verr(m, wpos))?;
        Ok(EventQuery {
            project,
            subject: pychar::normalize(s),
            verb: pychar::normalize(v),
            object: pychar::normalize(o),
            path,
            window_text: window,
            window_micros: micros,
            filters,
        })
    }

    fn count(&mut self) -> PResult<Expr> {
        self.bump();
        let parens = self.peek() == &T::LParen;
        if parens {
            self.bump();
        }
        let T::Name(n) = self.peek().clone() else {
            return Err(self.err("COUNT needs an event: COUNT event.user.clicked.button IN 'PT1H' >= 3"));
        };
        if !n.starts_with("event.") {
            return Err(self.err("COUNT needs an event: COUNT event.user.clicked.button IN 'PT1H' >= 3"));
        }
        let q = self.event_query()?;
        if parens {
            self.expect(T::RParen, "')'")?;
        }
        let op = self
            .cmp_op()
            .ok_or_else(|| self.err("COUNT must be compared with a number, e.g. COUNT event.a.b.c IN 'PT1H' >= 3"))?;
        let npos = self.pos();
        match self.literal()? {
            Lit::Num(n) => Ok(Expr::Count(q, op, n)),
            other => Err(self.verr(format!("COUNT is compared with a number, not a {}", other.type_name()), npos)),
        }
    }
}

fn lit_text(l: &Lit) -> String {
    match l {
        Lit::Str(s) => format!("'{}'", s),
        Lit::Num(n) => n.to_string(),
        Lit::Bool(b) => b.to_string(),
    }
}

fn template_key_ok(k: &str) -> bool {
    let k = k.strip_prefix("state.").unwrap_or(k);
    state_key_ok(k)
}

fn template(s: &str) -> Result<WhereValue, String> {
    let mut parts = Vec::new();
    let mut rest = s;
    while let Some(i) = rest.find("{{") {
        if i > 0 {
            parts.push(TemplatePart::Text(rest[..i].to_string()));
        }
        let after = &rest[i + 2..];
        let j = after.find("}}").ok_or_else(|| format!("Unterminated template in '{}'", s))?;
        let key = after[..j].trim();
        if !template_key_ok(key) {
            return Err(format!("Invalid template key '{}' (expected a state key like user.id)", key));
        }
        parts.push(TemplatePart::Key(key.strip_prefix("state.").unwrap_or(key).to_string()));
        rest = &after[j + 2..];
    }
    if !rest.is_empty() {
        parts.push(TemplatePart::Text(rest.to_string()));
    }
    if let [TemplatePart::Key(k)] = parts.as_slice() {
        return Ok(WhereValue::Typed(k.clone()));
    }
    Ok(WhereValue::Interpolated(parts))
}
