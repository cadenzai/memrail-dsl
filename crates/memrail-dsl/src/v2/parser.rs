//! v2 recursive-descent parser — a faithful port of `Parser` in the
//! reference implementation, including its error messages and precedence.

use bigdecimal::BigDecimal;
use num_traits::Zero;

use super::ast::{attrs_insert, Acc, Arith, Attrs, EventFn, Node};
use super::lexer::{Lexer, Tk, Token, STRING_OPS};
use crate::duration::{validate_v2, V2Invalid};
use crate::error::ParseError;
use crate::pychar;
use crate::value::{py_decimal_parse, py_float_parse, py_int_parse, Value};

type PResult<T> = Result<T, ParseError>;

/// A legacy `bind(...)` argument: role -> mode, in source order.
type Binding = Vec<(String, String)>;

/// `NSKEY_PATTERN = ^[a-z][a-z0-9_-]*(\.[a-z][a-z0-9_-]*){1,6}$`
pub fn nskey_ok(s: &str) -> bool {
    let segments: Vec<&str> = s.split('.').collect();
    if !(2..=7).contains(&segments.len()) {
        return false;
    }
    segments.iter().all(|seg| {
        let mut chars = seg.chars();
        match chars.next() {
            Some(c) if c.is_ascii_lowercase() => {}
            _ => return false,
        }
        chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
    })
}

/// Parse a v2 trigger (`parse_trigger_dsl`).
pub fn parse(expression: &str) -> PResult<Node> {
    if expression.is_empty() || pychar::strip(expression).is_empty() {
        return Err(ParseError::syntax("Empty expression", 0, expression));
    }
    let stripped = pychar::strip(expression);
    let mut parser = Parser::new(stripped)?;
    parser.parse()
}

pub struct Parser<'a> {
    expression: &'a str,
    lexer: Lexer<'a>,
    cur: Token,
    nesting: usize,
    operators: usize,
}

impl<'a> Parser<'a> {
    pub fn new(expression: &'a str) -> PResult<Self> {
        let mut lexer = Lexer::new(expression);
        let cur = lexer.next_token()?;
        Ok(Parser { expression, lexer, cur, nesting: 0, operators: 0 })
    }

    fn operator(&mut self) -> PResult<()> {
        self.operators += 1;
        if self.operators > crate::limits::MAX_OPERATORS {
            return Err(ParseError::validation(crate::limits::TOO_MANY, self.cur.position, self.expression));
        }
        Ok(())
    }

    fn enter(&mut self) -> PResult<()> {
        self.nesting += 1;
        if self.nesting > crate::limits::MAX_NESTING {
            return Err(ParseError::validation(crate::limits::TOO_DEEP, self.cur.position, self.expression));
        }
        Ok(())
    }

    fn error(&self, message: impl Into<String>) -> ParseError {
        ParseError::syntax(message, self.cur.position, self.expression)
    }

    fn syntax(&self, message: impl Into<String>, suggestion: &str) -> ParseError {
        ParseError::syntax(message, self.cur.position, self.expression).with_suggestion(suggestion)
    }

    fn validation(&self, message: impl Into<String>, suggestion: &str) -> ParseError {
        ParseError::validation(message, self.cur.position, self.expression).with_suggestion(suggestion)
    }

    fn is(&self, kind: Tk) -> bool {
        self.cur.kind == kind
    }

    fn is_logical(&self, value: &str) -> bool {
        self.cur.kind == Tk::Logical && self.cur.value == value
    }

    fn eat(&mut self, kind: Tk) -> PResult<Token> {
        if self.cur.kind == kind {
            let next = self.lexer.next_token()?;
            Ok(std::mem::replace(&mut self.cur, next))
        } else {
            Err(self.error(format!(
                "Expected {}, got {}",
                kind.friendly(),
                self.cur.kind.friendly()
            )))
        }
    }

    pub fn parse(&mut self) -> PResult<Node> {
        let node = self.or_expr()?;
        if !self.is(Tk::Eof) {
            return Err(self.error("Unexpected token after complete expression"));
        }
        Ok(node)
    }

    fn or_expr(&mut self) -> PResult<Node> {
        let mut node = self.and_expr()?;
        while self.is_logical("OR") {
            self.operator()?;
            self.eat(Tk::Logical)?;
            let right = self.and_expr()?;
            node = Node::Or(Box::new(node), Box::new(right));
        }
        Ok(node)
    }

    fn and_expr(&mut self) -> PResult<Node> {
        let mut node = self.not_expr()?;
        while self.is_logical("AND") {
            self.operator()?;
            self.eat(Tk::Logical)?;
            let right = self.not_expr()?;
            node = Node::And(Box::new(node), Box::new(right));
        }
        Ok(node)
    }

    fn not_expr(&mut self) -> PResult<Node> {
        if self.is_logical("NOT") {
            self.operator()?;
            self.eat(Tk::Logical)?;
            let operand = self.primary()?;
            return Ok(Node::Not(Box::new(operand)));
        }
        self.primary()
    }

    fn primary(&mut self) -> PResult<Node> {
        if self.is(Tk::LParen) {
            self.enter()?;
            self.eat(Tk::LParen)?;
            let node = self.or_expr()?;
            self.eat(Tk::RParen)?;
            self.nesting -= 1;
            return Ok(node);
        }
        if self.is_logical("COUNT") {
            let (path, duration, attributes) = self.parse_count_expression()?;
            if !self.is(Tk::Operator) {
                return Err(self.syntax(
                    "COUNT expression must be followed by a comparison operator",
                    "Use: COUNT event.x.y.z IN 'PT1H' >= 5",
                ));
            }
            let op = self.cur.value.clone();
            self.eat(Tk::Operator)?;
            if !self.is(Tk::Number) {
                return Err(self.syntax(
                    "COUNT comparison value must be a number",
                    "Use: COUNT event.x.y.z IN 'PT1H' >= 5",
                ));
            }
            let value = self.parse_literal()?;
            return Ok(Node::CountCmp { path, duration, attributes, op, value });
        }
        if self.is(Tk::Identifier) {
            let ident = self.cur.value.clone();
            if ident.starts_with("state.") {
                return self.parse_state_accessor_or_operation();
            } else if ident.starts_with("tag.") {
                return self.parse_tag_accessor_or_operation();
            } else if ident.starts_with("event.") {
                return self.parse_event_accessor();
            } else if ident.contains('.') {
                return Err(self.syntax(
                    format!("Invalid accessor '{}': must start with 'state.', 'tag.', or 'event.'", ident),
                    "Use: state.user.tier, tag.priority, or event.user.logged.in",
                ));
            }
            return self.function();
        }
        Err(self.error("Expected function or accessor"))
    }

    fn function(&mut self) -> PResult<Node> {
        if !self.is(Tk::Identifier) {
            return Err(self.error("Expected function name"));
        }
        let name = self.cur.value.clone();
        self.eat(Tk::Identifier)?;
        self.eat(Tk::LParen)?;
        match name.as_str() {
            "state" => self.parse_state_function(),
            "tag" => self.parse_tag_function(),
            "recent_event" => Ok(Node::RecentEvent(self.parse_windowed_event_function(true)?)),
            "count_events" => Ok(Node::CountEvents(self.parse_windowed_event_function(false)?)),
            "last_event_at" => self.parse_last_event_at_function(),
            _ => Err(self.syntax(
                format!("Unknown function: {}", name),
                "Available functions: state(key, op, value), tag(kind, value), recent_event(topic, window, bind?, scope?), count_events(topic, window, bind?, scope?), last_event_at(topic, bind?, scope?)",
            )),
        }
    }

    fn suggest_namespace_key_fix(&self) -> String {
        match self.cur.kind {
            Tk::Str => format!(
                "Remove quotes from namespace key. Use: {} instead of '{}'",
                self.cur.value, self.cur.value
            ),
            Tk::LParen => "State function syntax: state(namespace.key, operator, 'value'). Make sure to include the namespace key after the opening parenthesis.".into(),
            _ => "Namespace keys should be unquoted dot-notation identifiers like 'user.tier' or 'support.case.status'".into(),
        }
    }

    fn parse_state_function(&mut self) -> PResult<Node> {
        if !self.is(Tk::Identifier) {
            let s = self.suggest_namespace_key_fix();
            return Err(self.syntax("Expected namespace key", &s));
        }
        let key = self.cur.value.clone();
        if !nskey_ok(&key) {
            return Err(self.validation(
                format!(
                    "Invalid namespace key format: {}. Must match pattern: ^[a-z][a-z0-9_]*(\\.[a-z][a-z0-9_]*)+$",
                    key
                ),
                "",
            ));
        }
        self.eat(Tk::Identifier)?;
        self.eat(Tk::Comma)?;
        if !self.is(Tk::Operator) {
            return Err(self.syntax(
                "Expected comparison operator",
                "Use DSL comparison operators: =, !=, <, <=, >, >=. Note: use '=' not '=='",
            ));
        }
        let op = self.cur.value.clone();
        self.eat(Tk::Operator)?;
        self.eat(Tk::Comma)?;
        let value = self.parse_literal()?;
        self.eat(Tk::RParen)?;
        Ok(Node::StateFn { key, op, value })
    }

    fn parse_tag_function(&mut self) -> PResult<Node> {
        if !self.is(Tk::Identifier) {
            return Err(self.error("Expected tag kind identifier"));
        }
        let kind = self.cur.value.clone();
        self.eat(Tk::Identifier)?;
        self.eat(Tk::Comma)?;
        if !self.is(Tk::Str) {
            return Err(self.syntax(
                "Expected string literal for tag value",
                "Tag values must be string literals in single quotes, like 'premium' or 'high'",
            ));
        }
        let value = Value::Str(self.cur.value.clone());
        self.eat(Tk::Str)?;
        self.eat(Tk::RParen)?;
        Ok(Node::TagFn { kind, value })
    }

    fn parse_event_identifier(&mut self) -> PResult<(String, String, String, Option<String>)> {
        if !self.is(Tk::Identifier) {
            return Err(self.syntax(
                "Expected event identifier in dot notation",
                "Use format: subject.verb.object or project.subject.verb.object\nExamples: user.clicked.button, billing.invoice.sent.email",
            ));
        }
        let parts: Vec<String> = self.cur.value.split('.').map(|s| s.to_string()).collect();
        let (subject, verb, object, project) = match parts.len() {
            3 => (parts[0].clone(), parts[1].clone(), parts[2].clone(), None),
            4 => (parts[1].clone(), parts[2].clone(), parts[3].clone(), Some(parts[0].clone())),
            _ => {
                return Err(self.validation(
                    format!("Invalid event identifier: '{}'", self.cur.value),
                    "Expected format: subject.verb.object or project.subject.verb.object\nExamples:\n  - user.clicked.button\n  - billing.invoice.sent.email\n  - project_a.user.login.app",
                ))
            }
        };
        let n = pychar::normalize;
        let out = (n(&subject), n(&verb), n(&object), project);
        self.eat(Tk::Identifier)?;
        Ok(out)
    }

    fn parse_attributes_dict(&mut self) -> PResult<Attrs> {
        self.eat(Tk::LBrace)?;
        let mut attrs = Attrs::new();
        if self.is(Tk::RBrace) {
            return Err(self.validation(
                "Attribute dictionary cannot be empty",
                "If providing attributes, include at least one key-value pair: {user_id: 123}",
            ));
        }
        loop {
            if !self.is(Tk::Identifier) {
                return Err(self.syntax(
                    "Expected attribute key",
                    "Attribute keys must be identifiers, like: user_id, session_id, etc.",
                ));
            }
            let key = self.cur.value.clone();
            self.eat(Tk::Identifier)?;
            self.eat(Tk::Colon)?;
            let value = self.parse_literal()?;
            attrs_insert(&mut attrs, key, value);
            if self.is(Tk::Comma) {
                self.eat(Tk::Comma)?;
            } else if self.is(Tk::RBrace) {
                break;
            } else {
                return Err(self.syntax("Expected comma or closing brace in attribute dictionary", ""));
            }
        }
        self.eat(Tk::RBrace)?;
        Ok(attrs)
    }

    fn parse_bind_parameter(&mut self) -> PResult<Option<Vec<(String, String)>>> {
        if !(self.is(Tk::Identifier) && self.cur.value == "bind") {
            return Ok(None);
        }
        self.eat(Tk::Identifier)?;
        self.eat(Tk::LParen)?;
        let mut binding: Vec<(String, String)> = Vec::new();
        loop {
            if !self.is(Tk::Identifier) {
                return Err(self.syntax(
                    "Expected role name in bind() parameter",
                    "Use: bind(subject='same', object='any')",
                ));
            }
            let role = self.cur.value.clone();
            if role != "subject" && role != "object" {
                return Err(self.validation(
                    format!("Invalid role name in bind(): '{}'", role),
                    "Only 'subject' and 'object' are valid role names",
                ));
            }
            self.eat(Tk::Identifier)?;
            if !(self.is(Tk::Operator) && self.cur.value == "=") {
                return Err(self.syntax("Expected '=' in bind() parameter", ""));
            }
            self.eat(Tk::Operator)?;
            if !self.is(Tk::Str) {
                return Err(self.syntax(
                    "Expected binding mode string in bind() parameter",
                    "Use: bind(subject='same', object='any')",
                ));
            }
            let mode = self.cur.value.clone();
            if mode != "same" && mode != "any" {
                return Err(self.validation(
                    format!("Invalid binding mode: '{}'", mode),
                    "Binding mode must be 'same' or 'any'",
                ));
            }
            if let Some(slot) = binding.iter_mut().find(|(r, _)| *r == role) {
                slot.1 = mode;
            } else {
                binding.push((role, mode));
            }
            self.eat(Tk::Str)?;
            if self.is(Tk::Comma) {
                self.eat(Tk::Comma)?;
            } else if self.is(Tk::RParen) {
                break;
            } else {
                return Err(self.syntax("Expected comma or closing parenthesis in bind()", ""));
            }
        }
        self.eat(Tk::RParen)?;
        Ok(Some(binding))
    }

    fn parse_scope_parameter(&mut self) -> PResult<Option<String>> {
        if !(self.is(Tk::Identifier) && self.cur.value == "scope") {
            return Ok(None);
        }
        self.eat(Tk::Identifier)?;
        if !(self.is(Tk::Operator) && self.cur.value == "=") {
            return Err(self.syntax("Expected '=' after scope", ""));
        }
        self.eat(Tk::Operator)?;
        if !self.is(Tk::Str) {
            return Err(self.syntax("Expected scope value string", "Use: scope='workspace'"));
        }
        let scope = self.cur.value.clone();
        if scope == "team" {
            return Err(self.validation(
                "Team scope is not supported for event predicates",
                "Use: scope='workspace' or omit the scope parameter",
            ));
        }
        if scope != "workspace" {
            return Err(self.validation(
                format!("Invalid scope value: '{}'", scope),
                "Scope must be 'workspace'",
            ));
        }
        self.eat(Tk::Str)?;
        Ok(Some(scope))
    }

    /// `recent_event(...)` and `count_events(...)`.
    fn parse_windowed_event_function(&mut self, recent: bool) -> PResult<EventFn> {
        let (subject, verb, object, project) = self.parse_event_identifier()?;
        self.eat(Tk::Comma)?;
        let mut attributes = None;
        if self.is(Tk::LBrace) {
            attributes = Some(self.parse_attributes_dict()?);
            self.eat(Tk::Comma)?;
        }
        if !self.is(Tk::Str) {
            return Err(self.syntax(
                "Expected duration string in ISO 8601 format",
                "Duration must be an ISO 8601 string like 'PT1H', 'P7D', 'PT30M'",
            ));
        }
        let duration = self.cur.value.clone();
        self.validate_duration(&duration)?;
        self.eat(Tk::Str)?;
        let (binding, _scope) = self.parse_bind_scope_tail(
            if recent {
                "Use: recent_event(topic, window, bind(subject='same'), scope='workspace')"
            } else {
                ""
            },
        )?;
        self.eat(Tk::RParen)?;
        Ok(EventFn { subject, verb, object, duration, binding, attributes, project })
    }

    fn parse_bind_scope_tail(
        &mut self,
        suggestion: &str,
    ) -> PResult<(Option<Binding>, Option<String>)> {
        let mut binding = None;
        let mut scope = None;
        while self.is(Tk::Comma) {
            self.eat(Tk::Comma)?;
            if let Some(b) = self.parse_bind_parameter()? {
                if binding.is_some() {
                    return Err(self.validation("Duplicate bind() parameter", ""));
                }
                binding = Some(b);
                continue;
            }
            if let Some(s) = self.parse_scope_parameter()? {
                if scope.is_some() {
                    return Err(self.validation("Duplicate scope parameter", ""));
                }
                scope = Some(s);
                continue;
            }
            return Err(self.syntax("Expected bind() or scope= parameter", suggestion));
        }
        Ok((binding, scope))
    }

    fn parse_last_event_at_function(&mut self) -> PResult<Node> {
        let (subject, verb, object, project) = self.parse_event_identifier()?;
        let mut binding = None;
        let mut scope: Option<String> = None;
        let mut attributes = None;
        while self.is(Tk::Comma) {
            self.eat(Tk::Comma)?;
            if self.is(Tk::LBrace) && attributes.is_none() {
                attributes = Some(self.parse_attributes_dict()?);
                continue;
            }
            if let Some(b) = self.parse_bind_parameter()? {
                if binding.is_some() {
                    return Err(self.validation("Duplicate bind() parameter", ""));
                }
                binding = Some(b);
                continue;
            }
            if let Some(s) = self.parse_scope_parameter()? {
                if scope.is_some() {
                    return Err(self.validation("Duplicate scope parameter", ""));
                }
                scope = Some(s);
                continue;
            }
            return Err(self.syntax("Expected bind(), scope=, or attributes dictionary", ""));
        }
        self.eat(Tk::RParen)?;
        Ok(Node::LastEventAt(EventFn {
            subject,
            verb,
            object,
            duration: String::new(),
            binding,
            attributes,
            project,
        }))
    }

    fn parse_literal(&mut self) -> PResult<Value> {
        match self.cur.kind {
            Tk::Str => {
                let v = Value::Str(self.cur.value.clone());
                self.eat(Tk::Str)?;
                Ok(v)
            }
            Tk::Number => {
                let text = self.cur.value.clone();
                let position = self.cur.position;
                let value = convert_number(&text)
                    .map_err(|msg| ParseError::validation(msg, position, self.expression))?;
                self.eat(Tk::Number)?;
                Ok(value)
            }
            Tk::Identifier => {
                if self.cur.value == "true" || self.cur.value == "false" {
                    let v = Value::Bool(self.cur.value == "true");
                    self.eat(Tk::Identifier)?;
                    Ok(v)
                } else {
                    Err(self.error(format!(
                        "Unexpected identifier in literal context: {}",
                        self.cur.value
                    )))
                }
            }
            _ => Err(self.error("Expected literal value (string, number, or boolean)")),
        }
    }

    fn validate_duration(&self, duration: &str) -> PResult<()> {
        match validate_v2(duration) {
            Ok(()) => Ok(()),
            Err(V2Invalid::Format) => Err(ParseError::validation(
                format!(
                    "Invalid ISO 8601 duration format: {}. Expected format: P[n]Y[n]M[n]W[n]DT[n]H[n]M[n]S (e.g., 'P7D', 'PT2H30M', 'P1M', 'PT168H')",
                    duration
                ),
                self.cur.position,
                self.expression,
            )),
            Err(V2Invalid::Empty) => Err(ParseError::validation(
                format!(
                    "Invalid ISO 8601 duration: {}. At least one time component must be specified.",
                    duration
                ),
                self.cur.position,
                self.expression,
            )),
        }
    }

    // --- arithmetic -------------------------------------------------------

    fn parse_arith_expr(&mut self) -> PResult<Arith> {
        let mut node = self.parse_arith_term()?;
        while self.is(Tk::Arithmetic) && (self.cur.value == "+" || self.cur.value == "-") {
            let op = self.cur.value.chars().next().unwrap();
            self.operator()?;
            self.eat(Tk::Arithmetic)?;
            let right = self.parse_arith_term()?;
            node = Arith::Op(op, Box::new(node), Box::new(right));
        }
        Ok(node)
    }

    fn parse_arith_term(&mut self) -> PResult<Arith> {
        let mut node = self.parse_arith_factor()?;
        while self.is(Tk::Arithmetic) && (self.cur.value == "*" || self.cur.value == "/") {
            let op = self.cur.value.chars().next().unwrap();
            self.operator()?;
            self.eat(Tk::Arithmetic)?;
            let right = self.parse_arith_factor()?;
            node = Arith::Op(op, Box::new(node), Box::new(right));
        }
        Ok(node)
    }

    fn parse_arith_factor(&mut self) -> PResult<Arith> {
        if self.is(Tk::LParen) {
            self.enter()?;
            self.eat(Tk::LParen)?;
            let node = self.parse_arith_expr()?;
            self.eat(Tk::RParen)?;
            self.nesting -= 1;
            return Ok(node);
        }
        if self.is(Tk::Identifier) {
            let ident = self.cur.value.clone();
            if let Some(path) = ident.strip_prefix("state.") {
                let path = path.to_string();
                self.eat(Tk::Identifier)?;
                return Ok(Arith::Ref(Acc::State, path));
            }
            if let Some(path) = ident.strip_prefix("tag.") {
                let path = path.to_string();
                self.eat(Tk::Identifier)?;
                return Ok(Arith::Ref(Acc::Tag, path));
            }
        }
        if self.is(Tk::Number) {
            return Ok(Arith::Lit(self.parse_literal()?));
        }
        if self.is(Tk::Identifier) && (self.cur.value == "true" || self.cur.value == "false") {
            let v = Value::Bool(self.cur.value == "true");
            self.eat(Tk::Identifier)?;
            return Ok(Arith::Lit(v));
        }
        if self.is(Tk::Str) {
            let v = Value::Str(self.cur.value.clone());
            self.eat(Tk::Str)?;
            return Ok(Arith::Lit(v));
        }
        Err(self.error(format!(
            "Expected number, accessor, or '(' in arithmetic expression, got {}",
            self.cur.kind.type_name()
        )))
    }

    fn parse_arith_from_accessor(&mut self, mut lhs: Arith) -> PResult<Arith> {
        while self.is(Tk::Arithmetic) && (self.cur.value == "*" || self.cur.value == "/") {
            let op = self.cur.value.chars().next().unwrap();
            self.operator()?;
            self.eat(Tk::Arithmetic)?;
            let right = self.parse_arith_factor()?;
            lhs = Arith::Op(op, Box::new(lhs), Box::new(right));
        }
        while self.is(Tk::Arithmetic) && (self.cur.value == "+" || self.cur.value == "-") {
            let op = self.cur.value.chars().next().unwrap();
            self.operator()?;
            self.eat(Tk::Arithmetic)?;
            let right = self.parse_arith_term()?;
            lhs = Arith::Op(op, Box::new(lhs), Box::new(right));
        }
        Ok(lhs)
    }

    // --- accessors --------------------------------------------------------

    fn parse_state_accessor_or_operation(&mut self) -> PResult<Node> {
        let ident = self.cur.value.clone();
        let nskey = ident["state.".len()..].to_string();
        if !nskey_ok(&nskey) {
            return Err(self.validation(
                format!(
                    "Invalid namespace key format: {}. Must match pattern: ^[a-z][a-z0-9_-]*(\\.[a-z][a-z0-9_-]*)+$",
                    nskey
                ),
                "Use dot notation like: state.user.tier or state.customer.status",
            ));
        }
        self.eat(Tk::Identifier)?;

        if self.is(Tk::Arithmetic) {
            let lhs = self.parse_arith_from_accessor(Arith::Ref(Acc::State, nskey))?;
            if !self.is(Tk::Operator) {
                return Err(self.error("Expected comparison operator after arithmetic expression"));
            }
            let op = normalize_op(&self.cur.value);
            self.eat(Tk::Operator)?;
            let rhs = self.parse_arith_expr()?;
            return Ok(Node::ArithCmp { left: lhs, op, right: rhs });
        }
        if self.is(Tk::Operator) {
            let op = normalize_op(&self.cur.value);
            self.eat(Tk::Operator)?;
            let rhs = self.parse_arith_expr()?;
            if matches!(rhs, Arith::Op(..)) {
                return Ok(Node::ArithCmp { left: Arith::Ref(Acc::State, nskey), op, right: rhs });
            }
            return Ok(Node::Comparison { acc: Acc::State, path: nskey, op, rhs });
        }
        if self.is_logical("EXISTS") {
            self.eat(Tk::Logical)?;
            return Ok(Node::Exists { acc: Acc::State, path: nskey });
        }
        if self.is_logical("IN") {
            self.eat(Tk::Logical)?;
            if !self.is(Tk::LBracket) {
                return Err(self.syntax(
                    "Expected '[' after IN keyword",
                    "Use: state.field IN ['value1', 'value2']",
                ));
            }
            let values = self.parse_list_literal()?;
            return Ok(Node::InList { acc: Acc::State, path: nskey, values });
        }
        if self.cur.kind == Tk::Logical && STRING_OPS.contains(&self.cur.value.as_str()) {
            let op = self.cur.value.clone();
            self.eat(Tk::Logical)?;
            if !self.is(Tk::Str) {
                return Err(self.syntax(
                    format!("Expected string literal after {}", op),
                    &format!("Use: state.field {} 'pattern'", op),
                ));
            }
            let pattern = self.cur.value.clone();
            self.eat(Tk::Str)?;
            return Ok(Node::StringOp { acc: Acc::State, path: nskey, op, pattern });
        }
        if matches!(self.cur.kind, Tk::Logical | Tk::RParen | Tk::Eof) {
            return Ok(Node::BoolAccessor { acc: Acc::State, path: nskey });
        }
        Err(self.syntax(
            "Expected operator, EXISTS, IN, string operation, or end of expression after state accessor",
            "Use: ==, !=, <, <=, >, >=, EXISTS, IN, STARTS_WITH, ENDS_WITH, CONTAINS, MATCHES",
        ))
    }

    fn parse_tag_accessor_or_operation(&mut self) -> PResult<Node> {
        let ident = self.cur.value.clone();
        let kind = ident["tag.".len()..].to_string();
        if kind.is_empty() {
            return Err(self.validation("Tag accessor requires a kind", "Use: tag.priority, tag.channel, etc."));
        }
        self.eat(Tk::Identifier)?;

        if self.is(Tk::Operator) {
            let op = normalize_op(&self.cur.value);
            self.eat(Tk::Operator)?;
            if self.is(Tk::Identifier) {
                let rhs = self.cur.value.clone();
                if let Some(path) = rhs.strip_prefix("state.") {
                    if nskey_ok(path) {
                        let path = path.to_string();
                        self.eat(Tk::Identifier)?;
                        return Ok(Node::Comparison { acc: Acc::Tag, path: kind, op, rhs: Arith::Ref(Acc::State, path) });
                    }
                } else if let Some(path) = rhs.strip_prefix("tag.") {
                    let path = path.to_string();
                    self.eat(Tk::Identifier)?;
                    return Ok(Node::Comparison { acc: Acc::Tag, path: kind, op, rhs: Arith::Ref(Acc::Tag, path) });
                }
            }
            let value = self.parse_literal()?;
            return Ok(Node::Comparison { acc: Acc::Tag, path: kind, op, rhs: Arith::Lit(value) });
        }
        if self.is_logical("EXISTS") {
            self.eat(Tk::Logical)?;
            return Ok(Node::Exists { acc: Acc::Tag, path: kind });
        }
        if self.is_logical("IN") {
            self.eat(Tk::Logical)?;
            if !self.is(Tk::LBracket) {
                return Err(self.syntax(
                    "Expected '[' after IN keyword",
                    "Use: tag.field IN ['value1', 'value2']",
                ));
            }
            let values = self.parse_list_literal()?;
            return Ok(Node::InList { acc: Acc::Tag, path: kind, values });
        }
        if matches!(self.cur.kind, Tk::Logical | Tk::RParen | Tk::Eof) {
            return Ok(Node::BoolAccessor { acc: Acc::Tag, path: kind });
        }
        Err(self.syntax(
            "Expected operator, EXISTS, IN, or end of expression after tag accessor",
            "Use: ==, !=, EXISTS, IN",
        ))
    }

    fn parse_list_literal(&mut self) -> PResult<Vec<Value>> {
        self.eat(Tk::LBracket)?;
        let mut values = Vec::new();
        if self.is(Tk::RBracket) {
            self.eat(Tk::RBracket)?;
            return Ok(values);
        }
        values.push(self.parse_literal()?);
        while self.is(Tk::Comma) {
            self.eat(Tk::Comma)?;
            values.push(self.parse_literal()?);
        }
        self.eat(Tk::RBracket)?;
        Ok(values)
    }

    fn parse_count_expression(&mut self) -> PResult<(String, String, Option<Attrs>)> {
        self.eat(Tk::Logical)?;
        let has_parens = self.is(Tk::LParen);
        if has_parens {
            self.eat(Tk::LParen)?;
        }
        if !(self.is(Tk::Identifier) && self.cur.value.starts_with("event.")) {
            return Err(self.syntax(
                "COUNT requires an event accessor",
                "Use: COUNT event.user.clicked.button IN 'PT1H' (or with parens: COUNT(...))",
            ));
        }
        let path = self.cur.value["event.".len()..].to_string();
        if path.is_empty() {
            return Err(self.validation("Event accessor requires a path", "Use: COUNT event.user.logged.in IN 'PT1H'"));
        }
        if path.split('.').count() != 3 {
            return Err(self.validation(
                format!("COUNT event path requires exactly 3 parts (subject.verb.object): '{}'", path),
                "Use: COUNT event.user.clicked.button IN 'PT1H'",
            ));
        }
        self.eat(Tk::Identifier)?;
        let mut attributes = None;
        if self.is_logical("WHERE") {
            self.eat(Tk::Logical)?;
            attributes = Some(self.parse_where_conditions()?);
        }
        if !self.is_logical("IN") {
            return Err(self.syntax(
                "Expected 'IN' keyword after event accessor in COUNT",
                "Use: COUNT event.user.clicked.button WHERE user_id == '123' IN 'PT1H'",
            ));
        }
        self.eat(Tk::Logical)?;
        if !self.is(Tk::Str) {
            return Err(self.syntax(
                "Expected duration string after 'IN'",
                "Use: COUNT event.user.clicked.button IN 'PT1H'",
            ));
        }
        let duration = self.cur.value.clone();
        self.validate_duration(&duration)?;
        self.eat(Tk::Str)?;
        if has_parens {
            self.eat(Tk::RParen)?;
        }
        Ok((path, duration, attributes))
    }

    fn parse_where_conditions(&mut self) -> PResult<Attrs> {
        let mut attrs = Attrs::new();
        self.parse_where_condition(&mut attrs)?;
        while self.is_logical("AND") {
            self.operator()?;
            self.eat(Tk::Logical)?;
            self.parse_where_condition(&mut attrs)?;
        }
        Ok(attrs)
    }

    fn parse_where_condition(&mut self, attrs: &mut Attrs) -> PResult<()> {
        if !self.is(Tk::Identifier) {
            return Err(self.syntax("Expected attribute name in WHERE condition", "Use: WHERE user_id == '12345'"));
        }
        let name = self.cur.value.clone();
        self.eat(Tk::Identifier)?;
        if !(self.is(Tk::Operator) && (self.cur.value == "==" || self.cur.value == "=")) {
            return Err(self.syntax("WHERE conditions only support == operator", "Use: WHERE user_id == '12345'"));
        }
        self.eat(Tk::Operator)?;
        if !(self.is(Tk::Str) || self.is(Tk::Number)) {
            return Err(self.syntax(
                "Expected string or number literal in WHERE condition",
                "Use: WHERE user_id == '12345' or WHERE count == 5",
            ));
        }
        let value = self.parse_literal()?;
        attrs_insert(attrs, name, value);
        Ok(())
    }

    fn parse_event_accessor(&mut self) -> PResult<Node> {
        let path = self.cur.value["event.".len()..].to_string();
        if path.is_empty() {
            return Err(self.validation(
                "Event accessor requires a path",
                "Use: event.user.logged.in, event.agent.sent.email, etc.",
            ));
        }
        if path.split('.').count() < 3 {
            return Err(self.validation(
                format!("Event path requires at least 3 parts (subject.verb.object): '{}'", path),
                "Use format: event.user.clicked.button or event.agent.sent.email",
            ));
        }
        self.eat(Tk::Identifier)?;
        let mut attributes = None;
        if self.is_logical("WHERE") {
            self.eat(Tk::Logical)?;
            attributes = Some(self.parse_where_conditions()?);
        }
        if !self.is_logical("IN") {
            return Err(self.syntax(
                "Expected 'IN' keyword after event accessor",
                "Use: event.user.logged.in IN 'P24H' or event.user.clicked WHERE user_id == '123' IN 'PT1H'",
            ));
        }
        self.eat(Tk::Logical)?;
        if !self.is(Tk::Str) {
            return Err(self.syntax(
                "Expected duration string after 'IN'",
                "Use ISO 8601 duration: event.user.logged.in IN 'P24H'",
            ));
        }
        let duration = self.cur.value.clone();
        self.validate_duration(&duration)?;
        self.eat(Tk::Str)?;
        Ok(Node::EventAccessor { path, duration, attributes })
    }
}

fn normalize_op(op: &str) -> String {
    if op == "==" {
        "=".into()
    } else {
        op.to_string()
    }
}

/// `Parser.parse_literal` numeric conversion.
fn convert_number(text: &str) -> Result<Value, String> {
    let invalid = || format!("Invalid numeric literal: {}", text);
    if text.contains('.') {
        let f = py_float_parse(text).ok_or_else(invalid)?;
        if !f.is_finite() {
            return Err("Numeric literal is out of range".into());
        }
        let significant = text
            .replace(['.', '-'], "")
            .trim_start_matches('0')
            .chars()
            .count();
        let underflow = f == 0.0 && py_decimal_parse(text).map(|d| !d.is_zero()).unwrap_or(false);
        if significant > 15 || underflow {
            let d: BigDecimal = py_decimal_parse(text).ok_or_else(invalid)?;
            return Ok(Value::Decimal(d));
        }
        Ok(Value::Float(f))
    } else {
        Ok(Value::Int(py_int_parse(text).ok_or_else(invalid)?))
    }
}
