//! v2 lexer — a faithful port of `Lexer` in the reference implementation.
//! Tokens are produced on demand so that error precedence matches exactly.

use crate::error::ParseError;
use crate::pychar;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tk {
    Identifier,
    Str,
    Number,
    Operator,
    Logical,
    LParen,
    RParen,
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    Comma,
    Colon,
    Arithmetic,
    Eof,
}

impl Tk {
    /// The reference token type constant (`"IDENTIFIER"`, ...).
    pub fn type_name(&self) -> &'static str {
        match self {
            Tk::Identifier => "IDENTIFIER",
            Tk::Str => "STRING",
            Tk::Number => "NUMBER",
            Tk::Operator => "OPERATOR",
            Tk::Logical => "LOGICAL",
            Tk::LParen => "LPAREN",
            Tk::RParen => "RPAREN",
            Tk::LBrace => "LBRACE",
            Tk::RBrace => "RBRACE",
            Tk::LBracket => "LBRACKET",
            Tk::RBracket => "RBRACKET",
            Tk::Comma => "COMMA",
            Tk::Colon => "COLON",
            Tk::Arithmetic => "ARITHMETIC",
            Tk::Eof => "EOF",
        }
    }

    /// `Parser._friendly_token_name`.
    pub fn friendly(&self) -> String {
        match self {
            Tk::LParen => "opening parenthesis '('".into(),
            Tk::RParen => "closing parenthesis ')'".into(),
            Tk::Comma => "comma ','".into(),
            Tk::Identifier => "identifier".into(),
            Tk::Str => "string literal".into(),
            Tk::Number => "number".into(),
            Tk::Operator => "operator".into(),
            Tk::Logical => "logical operator".into(),
            Tk::Eof => "end of expression".into(),
            other => other.type_name().to_lowercase(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Token {
    pub kind: Tk,
    pub value: String,
    pub position: usize,
}

pub const STRING_OPS: [&str; 4] = ["STARTS_WITH", "ENDS_WITH", "CONTAINS", "MATCHES"];
const LOGICAL_OPS: [&str; 4] = ["AND", "OR", "NOT", "IN"];
const KEYWORDS: [&str; 3] = ["EXISTS", "COUNT", "WHERE"];

pub struct Lexer<'a> {
    pub expression: &'a str,
    chars: Vec<char>,
    pub position: usize,
}

impl<'a> Lexer<'a> {
    pub fn new(expression: &'a str) -> Self {
        Lexer { expression, chars: expression.chars().collect(), position: 0 }
    }

    fn current(&self) -> Option<char> {
        self.chars.get(self.position).copied()
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.position + 1).copied()
    }

    fn advance(&mut self) {
        self.position += 1;
    }

    fn read_string(&mut self) -> Result<String, ParseError> {
        self.advance();
        let start_pos = self.position - 1;
        let mut value = String::new();
        while let Some(c) = self.current() {
            if c == '\'' {
                break;
            }
            if c == '\\' {
                self.advance();
                match self.current() {
                    None => {
                        return Err(ParseError::syntax("Unterminated string escape", start_pos, self.expression))
                    }
                    Some('\'') => value.push('\''),
                    Some('\\') => value.push('\\'),
                    Some(other) => {
                        value.push('\\');
                        value.push(other);
                    }
                }
            } else {
                value.push(c);
            }
            self.advance();
        }
        if self.current() != Some('\'') {
            return Err(ParseError::syntax("Unterminated string literal", start_pos, self.expression));
        }
        self.advance();
        Ok(value)
    }

    fn read_number(&mut self) -> Result<String, ParseError> {
        let start_pos = self.position;
        let mut num = String::new();
        let mut has_dot = false;
        while let Some(c) = self.current() {
            if !(pychar::is_digit(c) || c == '.') {
                break;
            }
            if c == '.' {
                if has_dot {
                    break;
                }
                has_dot = true;
            }
            num.push(c);
            self.advance();
        }
        if num.is_empty() || num == "." {
            return Err(ParseError::syntax("Invalid number", start_pos, self.expression));
        }
        Ok(num)
    }

    fn read_identifier(&mut self) -> String {
        let mut ident = String::new();
        while let Some(c) = self.current() {
            if pychar::is_alnum(c) || c == '_' || c == '.' || c == '-' {
                ident.push(c);
                self.advance();
            } else {
                break;
            }
        }
        ident
    }

    pub fn next_token(&mut self) -> Result<Token, ParseError> {
        while let Some(c) = self.current() {
            if pychar::is_space(c) {
                while let Some(c) = self.current() {
                    if pychar::is_space(c) {
                        self.advance();
                    } else {
                        break;
                    }
                }
                continue;
            }
            let pos = self.position;
            let tok = |kind: Tk, value: &str| Token { kind, value: value.to_string(), position: pos };
            if c == '\'' {
                let value = self.read_string()?;
                return Ok(Token { kind: Tk::Str, value, position: pos });
            }
            if pychar::is_digit(c) {
                let value = self.read_number()?;
                return Ok(Token { kind: Tk::Number, value, position: pos });
            }
            let single = match c {
                '(' => Some(Tk::LParen),
                ')' => Some(Tk::RParen),
                '{' => Some(Tk::LBrace),
                '}' => Some(Tk::RBrace),
                '[' => Some(Tk::LBracket),
                ']' => Some(Tk::RBracket),
                ',' => Some(Tk::Comma),
                ':' => Some(Tk::Colon),
                _ => None,
            };
            if let Some(kind) = single {
                self.advance();
                return Ok(tok(kind, &c.to_string()));
            }
            let next = self.peek();
            let two = match (c, next) {
                ('=', Some('=')) => Some("=="),
                ('>', Some('=')) => Some(">="),
                ('<', Some('=')) => Some("<="),
                ('!', Some('=')) => Some("!="),
                _ => None,
            };
            if let Some(op) = two {
                self.advance();
                self.advance();
                return Ok(tok(Tk::Operator, op));
            }
            if matches!(c, '<' | '>' | '=') {
                self.advance();
                return Ok(tok(Tk::Operator, &c.to_string()));
            }
            if pychar::is_alpha(c) || c == '_' {
                let ident = self.read_identifier();
                let kind = if LOGICAL_OPS.contains(&ident.as_str())
                    || STRING_OPS.contains(&ident.as_str())
                    || KEYWORDS.contains(&ident.as_str())
                {
                    Tk::Logical
                } else {
                    Tk::Identifier
                };
                return Ok(Token { kind, value: ident, position: pos });
            }
            if matches!(c, '+' | '-' | '*' | '/') {
                self.advance();
                return Ok(tok(Tk::Arithmetic, &c.to_string()));
            }
            return Err(ParseError::syntax(
                format!("Unexpected character: {}", py_char_repr(c)),
                pos,
                self.expression,
            ));
        }
        Ok(Token { kind: Tk::Eof, value: String::new(), position: self.position })
    }
}

/// `repr()` of a one-character Python string.
pub fn py_char_repr(c: char) -> String {
    match c {
        '\'' => "\"'\"".into(),
        '\\' => "'\\\\'".into(),
        '\n' => "'\\n'".into(),
        '\r' => "'\\r'".into(),
        '\t' => "'\\t'".into(),
        c if (c as u32) < 0x20 || c as u32 == 0x7f => format!("'\\x{:02x}'", c as u32),
        c if is_py_printable(c) => format!("'{}'", c),
        c if (c as u32) <= 0xff => format!("'\\x{:02x}'", c as u32),
        c if (c as u32) <= 0xffff => format!("'\\u{:04x}'", c as u32),
        c => format!("'\\U{:08x}'", c as u32),
    }
}

/// `str.isprintable()` for a single character.
fn is_py_printable(c: char) -> bool {
    pychar::is_printable(c)
}
