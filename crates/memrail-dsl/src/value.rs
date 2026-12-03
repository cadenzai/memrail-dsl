//! Values supplied by the host (atoms, event attributes) and the Python
//! semantics the v2 dialect applies to them.
//!
//! v2 was specified by the behaviour of a Python evaluator, so equality,
//! ordering, numeric coercion, `str()` rendering, and truthiness follow CPython
//! rules exactly (including `True == 1` and exact int/float comparison).

use std::cmp::Ordering;
use std::fmt::Write as _;

use bigdecimal::{BigDecimal, RoundingMode};
use num_bigint::{BigInt, Sign};
use num_integer::Integer;
use num_traits::{One, Signed, ToPrimitive, Zero};

use crate::pychar;
use crate::time::Timestamp;

/// A dynamically typed host value.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    None,
    Bool(bool),
    Int(BigInt),
    Float(f64),
    Decimal(BigDecimal),
    /// `Decimal('NaN')`, `Decimal('sNaN')`, `Decimal('Infinity')` and their
    /// negatives, which `BigDecimal` cannot represent.
    DecimalSpecial(DecSpecial),
    Str(String),
    Datetime(Timestamp),
    List(Vec<Value>),
    Dict(Vec<(String, Value)>),
}

/// Non-finite `decimal.Decimal` values. A NaN keeps its diagnostic payload
/// (`NaN42`), normalized without leading zeros as CPython stores it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DecSpecial {
    NaN { negative: bool, signaling: bool, payload: String },
    Inf { negative: bool },
}

impl DecSpecial {
    /// Parse CPython `Decimal` spellings of non-finite values.
    pub fn parse(s: &str) -> Option<DecSpecial> {
        let t = pychar::strip(s);
        let (negative, body) = match t.strip_prefix('-') {
            Some(rest) => (true, rest),
            None => (false, t.strip_prefix('+').unwrap_or(t)),
        };
        let lower = body.to_lowercase();
        let nan = |rest: &str, signaling: bool| -> Option<DecSpecial> {
            // Payload digits: Unicode decimals and single underscores between
            // digits, as in a finite coefficient.
            let ascii: String = rest
                .chars()
                .map(|c| pychar::decimal_value(c).map(|d| (b'0' + d) as char).unwrap_or(c))
                .collect();
            if !(ascii.is_empty() || valid_digitpart(&ascii)) {
                return None;
            }
            let payload = ascii.replace('_', "").trim_start_matches('0').to_string();
            Some(DecSpecial::NaN { negative, signaling, payload })
        };
        if lower == "inf" || lower == "infinity" {
            Some(DecSpecial::Inf { negative })
        } else if let Some(rest) = lower.strip_prefix("snan") {
            nan(rest, true)
        } else if let Some(rest) = lower.strip_prefix("nan") {
            nan(rest, false)
        } else {
            None
        }
    }

    pub fn is_nan(&self) -> bool {
        matches!(self, DecSpecial::NaN { .. })
    }

    pub fn is_snan(&self) -> bool {
        matches!(self, DecSpecial::NaN { signaling: true, .. })
    }

    /// `str(Decimal(...))`.
    pub fn py_str(&self) -> String {
        match self {
            DecSpecial::NaN { negative, signaling, payload } => format!(
                "{}{}{}",
                if *negative { "-" } else { "" },
                if *signaling { "sNaN" } else { "NaN" },
                payload
            ),
            DecSpecial::Inf { negative: false } => "Infinity".into(),
            DecSpecial::Inf { negative: true } => "-Infinity".into(),
        }
    }
}

/// CPython's message for a trapped `decimal.InvalidOperation`.
pub const INVALID_OPERATION: &str = "[<class 'decimal.InvalidOperation'>]";

/// Whether `v` is a `Decimal` NaN (quiet or signaling).
pub fn is_decimal_nan(v: &Value) -> bool {
    matches!(v, Value::DecimalSpecial(d) if d.is_nan())
}

impl Value {
    pub fn str(s: impl Into<String>) -> Self {
        Value::Str(s.into())
    }

    pub fn int(i: i64) -> Self {
        Value::Int(BigInt::from(i))
    }

    pub fn is_none(&self) -> bool {
        matches!(self, Value::None)
    }

    /// `type(x).__name__` as CPython reports it.
    pub fn py_type_name(&self) -> &'static str {
        match self {
            Value::None => "NoneType",
            Value::Bool(_) => "bool",
            Value::Int(_) => "int",
            Value::Float(_) => "float",
            Value::Decimal(_) | Value::DecimalSpecial(_) => "Decimal",
            Value::Str(_) => "str",
            Value::Datetime(_) => "datetime",
            Value::List(_) => "list",
            Value::Dict(_) => "dict",
        }
    }

    /// `isinstance(x, (int, float, Decimal))` — note `bool` is an `int`.
    pub fn is_py_numeric(&self) -> bool {
        matches!(
            self,
            Value::Bool(_) | Value::Int(_) | Value::Float(_) | Value::Decimal(_) | Value::DecimalSpecial(_)
        )
    }

    /// Dictionary lookup for `Value::Dict`.
    pub fn get(&self, key: &str) -> Option<&Value> {
        match self {
            Value::Dict(items) => items.iter().rev().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }
}

// ---------------------------------------------------------------------------
// Exact numeric comparison (CPython compares int/float/Decimal exactly).
// ---------------------------------------------------------------------------

/// A finite number as an exact decimal, or an infinity / NaN marker.
enum Exact {
    Finite(BigDecimal),
    PosInf,
    NegInf,
    NaN,
}

/// Exact decimal expansion of an `f64` (every finite binary float has one).
pub fn f64_to_exact_decimal(x: f64) -> BigDecimal {
    if x == 0.0 {
        return BigDecimal::zero();
    }
    let bits = x.to_bits();
    let sign = if bits >> 63 == 1 { -1 } else { 1 };
    let exp_bits = ((bits >> 52) & 0x7ff) as i64;
    let frac = bits & ((1u64 << 52) - 1);
    let (mantissa, exp) = if exp_bits == 0 {
        (frac, -1074i64)
    } else {
        (frac | (1u64 << 52), exp_bits - 1075)
    };
    let mut m = BigInt::from(mantissa) * sign;
    if exp >= 0 {
        m <<= exp as usize;
        BigDecimal::new(m, 0)
    } else {
        // m * 2^exp = m * 5^-exp / 10^-exp
        let k = (-exp) as u32;
        m *= BigInt::from(5u8).pow(k);
        BigDecimal::new(m, k as i64)
    }
}

fn exact(v: &Value) -> Option<Exact> {
    Some(match v {
        Value::Bool(b) => Exact::Finite(BigDecimal::from(*b as i32)),
        Value::Int(i) => Exact::Finite(BigDecimal::new(i.clone(), 0)),
        Value::Float(f) => {
            if f.is_nan() {
                Exact::NaN
            } else if f.is_infinite() {
                if *f > 0.0 {
                    Exact::PosInf
                } else {
                    Exact::NegInf
                }
            } else {
                Exact::Finite(f64_to_exact_decimal(*f))
            }
        }
        Value::Decimal(d) => Exact::Finite(d.clone()),
        Value::DecimalSpecial(DecSpecial::Inf { negative: false }) => Exact::PosInf,
        Value::DecimalSpecial(DecSpecial::Inf { negative: true }) => Exact::NegInf,
        Value::DecimalSpecial(DecSpecial::NaN { .. }) => Exact::NaN,
        _ => return None,
    })
}

/// Exact ordering of two numeric values; `None` if unordered (NaN).
pub fn num_cmp(a: &Value, b: &Value) -> Option<Ordering> {
    let (a, b) = (exact(a)?, exact(b)?);
    match (a, b) {
        (Exact::NaN, _) | (_, Exact::NaN) => None,
        (Exact::PosInf, Exact::PosInf) | (Exact::NegInf, Exact::NegInf) => Some(Ordering::Equal),
        (Exact::PosInf, _) | (_, Exact::NegInf) => Some(Ordering::Greater),
        (Exact::NegInf, _) | (_, Exact::PosInf) => Some(Ordering::Less),
        (Exact::Finite(x), Exact::Finite(y)) => Some(x.cmp(&y)),
    }
}

/// CPython `==`.
pub fn py_eq(a: &Value, b: &Value) -> bool {
    if a.is_py_numeric() && b.is_py_numeric() {
        return num_cmp(a, b) == Some(Ordering::Equal);
    }
    match (a, b) {
        (Value::None, Value::None) => true,
        (Value::Str(x), Value::Str(y)) => x == y,
        (Value::Datetime(x), Value::Datetime(y)) => x.naive == y.naive && x.micros == y.micros,
        (Value::List(x), Value::List(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(p, q)| py_eq(p, q))
        }
        (Value::Dict(x), Value::Dict(y)) => {
            x.len() == y.len()
                && x.iter()
                    .all(|(k, v)| b.get(k).map(|w| py_eq(v, w)).unwrap_or(false))
                && y.iter().all(|(k, _)| a.get(k).is_some())
        }
        _ => false,
    }
}

/// CPython `in` on a list (uses `==` after identity).
pub fn py_contains(list: &[Value], needle: &Value) -> bool {
    list.iter().any(|v| py_eq(v, needle))
}

fn is_snan(v: &Value) -> bool {
    matches!(v, Value::DecimalSpecial(d) if d.is_snan())
}

/// CPython's `decimal.InvalidOperation` (trapped in the default context).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InvalidOperation;

/// CPython `==` under the default decimal context: comparing a signaling
/// NaN with any number (bool included) raises `InvalidOperation`; with a
/// non-number it is simply unequal.
pub fn py_eq_checked(a: &Value, b: &Value) -> Result<bool, InvalidOperation> {
    if (is_snan(a) || is_snan(b)) && a.is_py_numeric() && b.is_py_numeric() {
        return Err(InvalidOperation);
    }
    match (a, b) {
        (Value::List(x), Value::List(y)) if x.len() == y.len() => {
            for (p, q) in x.iter().zip(y) {
                if !py_eq_checked(p, q)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        (Value::Dict(x), Value::Dict(y)) if x.len() == y.len() => {
            for (k, v) in x {
                match b.get(k) {
                    Some(w) if py_eq_checked(v, w)? => {}
                    _ => return Ok(false),
                }
            }
            Ok(true)
        }
        _ => Ok(py_eq(a, b)),
    }
}

/// [`py_contains`] with [`py_eq_checked`], in list order.
pub fn py_contains_checked(list: &[Value], needle: &Value) -> Result<bool, InvalidOperation> {
    for v in list {
        if py_eq_checked(v, needle)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// CPython `bool(x)`.
pub fn py_truthy(v: &Value) -> bool {
    match v {
        Value::None => false,
        Value::Bool(b) => *b,
        Value::Int(i) => !i.is_zero(),
        Value::Float(f) => *f != 0.0,
        Value::Decimal(d) => !d.is_zero(),
        Value::DecimalSpecial(_) => true,
        Value::Str(s) => !s.is_empty(),
        Value::Datetime(_) => true,
        Value::List(l) => !l.is_empty(),
        Value::Dict(d) => !d.is_empty(),
    }
}

// ---------------------------------------------------------------------------
// str() / repr() rendering.
// ---------------------------------------------------------------------------

/// CPython `repr(float)` (equal to `str(float)`).
/// The exact value of a finite double.
fn f64_exact(x: f64) -> BigDecimal {
    let bits = x.abs().to_bits();
    let raw_exp = ((bits >> 52) & 0x7ff) as i64;
    let frac = bits & ((1u64 << 52) - 1);
    let (m, e) = if raw_exp == 0 { (frac, -1074) } else { (frac | (1u64 << 52), raw_exp - 1075) };
    let m = BigInt::from(m);
    if e >= 0 {
        BigDecimal::new(m << e as usize, 0)
    } else {
        BigDecimal::new(m * num_traits::pow(BigInt::from(5u8), (-e) as usize), -e)
    }
}

/// `x`'s shortest digits (as Rust found them: `digits` with decimal
/// exponent `exp`) with the final digit chosen by round-half-even on the
/// exact value, as CPython's `repr` does, whenever that still round-trips.
fn shortest_half_even(x: f64, digits: String, exp: i32) -> (String, i32) {
    let n = std::num::NonZeroU64::new(digits.len() as u64).expect("at least one digit");
    let rounded = f64_exact(x).with_precision_round(n, RoundingMode::HalfEven);
    let (int, scale) = rounded.as_bigint_and_exponent();
    let mut d = int.abs().to_str_radix(10);
    let e = d.len() as i64 - 1 - scale;
    while d.len() > 1 && d.ends_with('0') {
        d.pop();
    }
    let candidate = format!("{}.{}e{}", &d[..1], if d.len() > 1 { &d[1..] } else { "0" }, e);
    match candidate.parse::<f64>() {
        Ok(v) if v == x.abs() && d.len() <= digits.len() => (d, e as i32),
        _ => (digits, exp),
    }
}

pub fn py_float_repr(x: f64) -> String {
    if x.is_nan() {
        return "nan".into();
    }
    if x.is_infinite() {
        return if x > 0.0 { "inf".into() } else { "-inf".into() };
    }
    if x == 0.0 {
        return if x.is_sign_negative() { "-0.0".into() } else { "0.0".into() };
    }
    // Rust's LowerExp prints the shortest round-tripping digits; when two
    // candidates of that length are equally close, CPython takes the
    // half-even one, so redo that last rounding exactly.
    let sci = format!("{:e}", x);
    let (mant, exp) = sci.split_once('e').expect("LowerExp has an exponent");
    let negative = mant.starts_with('-');
    let (digits, exp) = shortest_half_even(x, mant.chars().filter(|c| c.is_ascii_digit()).collect(), exp.parse().expect("integer exponent"));
    let mut out = String::new();
    if negative {
        out.push('-');
    }
    // repr switches to exponent notation when exp < -4 or exp >= 16.
    if (-4..16).contains(&exp) {
        let point = exp + 1; // digits before the decimal point
        if point <= 0 {
            out.push_str("0.");
            for _ in 0..(-point) {
                out.push('0');
            }
            out.push_str(&digits);
        } else if (point as usize) >= digits.len() {
            out.push_str(&digits);
            for _ in 0..(point as usize - digits.len()) {
                out.push('0');
            }
            out.push_str(".0");
        } else {
            out.push_str(&digits[..point as usize]);
            out.push('.');
            out.push_str(&digits[point as usize..]);
        }
    } else {
        out.push_str(&digits[..1]);
        if digits.len() > 1 {
            out.push('.');
            out.push_str(&digits[1..]);
        }
        let _ = write!(out, "e{}{:02}", if exp < 0 { '-' } else { '+' }, exp.abs());
    }
    out
}

/// CPython `str(Decimal)` (to-scientific-string).
pub fn py_decimal_str(d: &BigDecimal) -> String {
    let (int, scale) = d.as_bigint_and_exponent();
    let negative = int.sign() == Sign::Minus;
    let coeff = int.abs().to_string();
    let exponent = -scale;
    let adjusted = exponent + coeff.len() as i64 - 1;
    let mut out = String::new();
    if negative {
        out.push('-');
    }
    if exponent <= 0 && adjusted >= -6 {
        if exponent == 0 {
            out.push_str(&coeff);
        } else {
            let point = coeff.len() as i64 + exponent;
            if point > 0 {
                out.push_str(&coeff[..point as usize]);
                out.push('.');
                out.push_str(&coeff[point as usize..]);
            } else {
                out.push_str("0.");
                for _ in 0..(-point) {
                    out.push('0');
                }
                out.push_str(&coeff);
            }
        }
    } else {
        out.push_str(&coeff[..1]);
        if coeff.len() > 1 {
            out.push('.');
            out.push_str(&coeff[1..]);
        }
        let _ = write!(out, "E{}{}", if adjusted < 0 { '-' } else { '+' }, adjusted.abs());
    }
    out
}

/// CPython `str(x)`.
pub fn py_str(v: &Value) -> String {
    match v {
        Value::None => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::Int(i) => i.to_string(),
        Value::Float(f) => py_float_repr(*f),
        Value::Decimal(d) => py_decimal_str(d),
        Value::DecimalSpecial(d) => d.py_str(),
        Value::Str(s) => s.clone(),
        Value::Datetime(t) => t.py_str(),
        Value::List(items) => {
            let inner: Vec<String> = items.iter().map(py_repr).collect();
            format!("[{}]", inner.join(", "))
        }
        Value::Dict(items) => {
            let inner: Vec<String> = items
                .iter()
                .map(|(k, v)| format!("{}: {}", py_repr(&Value::Str(k.clone())), py_repr(v)))
                .collect();
            format!("{{{}}}", inner.join(", "))
        }
    }
}

fn py_repr(v: &Value) -> String {
    match v {
        Value::Str(s) => {
            let quote = if s.contains('\'') && !s.contains('"') { '"' } else { '\'' };
            let mut out = String::new();
            out.push(quote);
            for c in s.chars() {
                match c {
                    '\\' => out.push_str("\\\\"),
                    '\n' => out.push_str("\\n"),
                    '\r' => out.push_str("\\r"),
                    '\t' => out.push_str("\\t"),
                    c if c == quote => {
                        out.push('\\');
                        out.push(c);
                    }
                    c => out.push(c),
                }
            }
            out.push(quote);
            out
        }
        Value::Decimal(d) => format!("Decimal('{}')", py_decimal_str(d)),
        Value::DecimalSpecial(d) => format!("Decimal('{}')", d.py_str()),
        other => py_str(other),
    }
}

// ---------------------------------------------------------------------------
// Python int()/float()/Decimal() parsing of strings.
// ---------------------------------------------------------------------------

/// Strip whitespace and map Unicode decimal digits to ASCII the way CPython's
/// numeric constructors do; returns `None` if a non-decimal digit-like or
/// otherwise invalid character appears in a position that requires a digit.
///
/// `int()` and `float()` strip `str.isspace()` characters except the ASCII
/// information separators U+001C..U+001F, which they reject; `Decimal()`
/// strips all of them.
fn ascii_numeric(s: &str, separators_are_space: bool) -> String {
    let space = |c: char| pychar::is_space(c) && (separators_are_space || !('\u{1c}'..='\u{1f}').contains(&c));
    let trimmed = s.trim_matches(space);
    trimmed
        .chars()
        .map(|c| match pychar::decimal_value(c) {
            Some(d) => (b'0' + d) as char,
            None => c,
        })
        .collect()
}

/// Validate `digit (_? digit)*`.
fn valid_digitpart(s: &str) -> bool {
    if s.is_empty() || s.starts_with('_') || s.ends_with('_') || s.contains("__") {
        return false;
    }
    s.chars().all(|c| c.is_ascii_digit() || c == '_')
}

/// CPython's default `sys.get_int_max_str_digits()`: `int(s)` raises
/// `ValueError` for more decimal digits than this (leading zeros count,
/// underscores do not).
pub const PY_INT_MAX_STR_DIGITS: usize = 4300;

/// The `ValueError` message for a digit string over the limit.
pub fn py_int_digits_error(digits: usize) -> String {
    format!(
        "Exceeds the limit ({} digits) for integer string conversion: value has {} digits; use sys.set_int_max_str_digits() to increase the limit",
        PY_INT_MAX_STR_DIGITS, digits
    )
}

/// CPython `int(s)` (base 10).
pub fn py_int_parse(s: &str) -> Option<BigInt> {
    let a = ascii_numeric(s, false);
    let (neg, body) = match a.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, a.strip_prefix('+').unwrap_or(&a)),
    };
    if !valid_digitpart(body) {
        return None;
    }
    let digits: String = body.chars().filter(|c| *c != '_').collect();
    if digits.len() > PY_INT_MAX_STR_DIGITS {
        return None;
    }
    let value: BigInt = digits.parse().ok()?;
    Some(if neg { -value } else { value })
}

/// CPython `float(s)`.
pub fn py_float_parse(s: &str) -> Option<f64> {
    let a = ascii_numeric(s, false);
    let (neg, body) = match a.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, a.strip_prefix('+').unwrap_or(&a)),
    };
    let lower = body.to_ascii_lowercase();
    let special = match lower.as_str() {
        "inf" | "infinity" => Some(f64::INFINITY),
        "nan" => Some(f64::NAN),
        _ => None,
    };
    if let Some(v) = special {
        return Some(if neg { -v } else { v });
    }
    let (mantissa, exponent) = match lower.find('e') {
        Some(i) => (&lower[..i], Some(&lower[i + 1..])),
        None => (lower.as_str(), None),
    };
    let (int_part, frac_part) = match mantissa.find('.') {
        Some(i) => (&mantissa[..i], Some(&mantissa[i + 1..])),
        None => (mantissa, None),
    };
    let int_ok = int_part.is_empty() || valid_digitpart(int_part);
    let frac_ok = match frac_part {
        None => true,
        Some(f) => f.is_empty() || valid_digitpart(f),
    };
    let has_digits = !int_part.is_empty() || frac_part.map(|f| !f.is_empty()).unwrap_or(false);
    if !(int_ok && frac_ok && has_digits) {
        return None;
    }
    if let Some(e) = exponent {
        let e = e.strip_prefix(['+', '-']).unwrap_or(e);
        if !valid_digitpart(e) {
            return None;
        }
    }
    let cleaned: String = body.chars().filter(|c| *c != '_').collect();
    let v: f64 = cleaned.parse().ok()?;
    Some(if neg { -v } else { v })
}

/// CPython `Decimal(s)` for finite numeric strings.
pub fn py_decimal_parse(s: &str) -> Option<BigDecimal> {
    let a = ascii_numeric(s, true);
    let mut cleaned: String = a.chars().filter(|c| *c != '_').collect();
    if cleaned.is_empty() {
        return None;
    }
    // CPython accepts "1." and ".5"; normalize for BigDecimal's parser.
    if cleaned.ends_with('.') {
        cleaned.push('0');
    }
    if cleaned.starts_with('.') {
        cleaned.insert(0, '0');
    }
    cleaned.parse::<BigDecimal>().ok()
}

/// `Decimal(str(x))` as used by v2 numeric coercion. `None` mirrors the
/// `InvalidOperation` CPython raises for `str(True)`.
pub fn decimal_from_str_of(v: &Value) -> Option<Value> {
    match v {
        Value::Bool(_) => None,
        Value::Int(i) => Some(Value::Decimal(BigDecimal::new(i.clone(), 0))),
        Value::Float(f) => {
            if f.is_nan() {
                // str(float) never signs a NaN.
                return Some(Value::DecimalSpecial(DecSpecial::NaN { negative: false, signaling: false, payload: String::new() }));
            }
            if f.is_infinite() {
                return Some(Value::DecimalSpecial(DecSpecial::Inf { negative: *f < 0.0 }));
            }
            py_float_repr(*f).parse::<BigDecimal>().ok().map(Value::Decimal)
        }
        Value::Decimal(_) | Value::DecimalSpecial(_) => Some(v.clone()),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Python arithmetic over int/float/Decimal (with bool as int).
// ---------------------------------------------------------------------------

/// Numeric result or a Python exception (type name, message).
pub type PyArith = Result<Value, (&'static str, String)>;

const DECIMAL_PREC: u64 = 28;

pub fn decimal_round(d: BigDecimal) -> BigDecimal {
    let digits = d.digits();
    if digits > DECIMAL_PREC {
        d.with_precision_round(
            std::num::NonZeroU64::new(DECIMAL_PREC).unwrap(),
            RoundingMode::HalfEven,
        )
    } else {
        d
    }
}

fn as_int(v: &Value) -> Option<BigInt> {
    match v {
        Value::Bool(b) => Some(BigInt::from(*b as i32)),
        Value::Int(i) => Some(i.clone()),
        _ => None,
    }
}

fn int_to_f64(i: &BigInt) -> Result<f64, (&'static str, String)> {
    match i.to_f64() {
        Some(f) if f.is_finite() => Ok(f),
        _ => Err(("OverflowError", "int too large to convert to float".into())),
    }
}

fn as_float(v: &Value) -> Result<f64, (&'static str, String)> {
    match v {
        Value::Float(f) => Ok(*f),
        other => int_to_f64(&as_int(other).expect("numeric")),
    }
}

/// CPython `a <op> b` for numeric operands.
pub fn py_arith(op: char, a: &Value, b: &Value) -> PyArith {
    if matches!(a, Value::DecimalSpecial(_)) || matches!(b, Value::DecimalSpecial(_)) {
        return decimal_special_arith(op, a, b);
    }
    // Decimal with a non-Decimal operand: Decimal accepts int/bool, rejects float.
    if matches!(a, Value::Decimal(_)) || matches!(b, Value::Decimal(_)) {
        let to_dec = |v: &Value| -> Option<BigDecimal> {
            match v {
                Value::Decimal(d) => Some(d.clone()),
                other => as_int(other).map(|i| BigDecimal::new(i, 0)),
            }
        };
        let (Some(x), Some(y)) = (to_dec(a), to_dec(b)) else {
            let sym = match op {
                '+' => "+",
                '-' => "-",
                '*' => "*",
                _ => "/",
            };
            return Err((
                "TypeError",
                format!(
                    "unsupported operand type(s) for {}: '{}' and '{}'",
                    sym,
                    py_class_name(a),
                    py_class_name(b)
                ),
            ));
        };
        let r = match op {
            '+' => decimal_round(x + y),
            '-' => decimal_round(x - y),
            '*' => decimal_round(x * y),
            _ => decimal_div(&x, &y),
        };
        return Ok(Value::Decimal(r));
    }
    if matches!(a, Value::Float(_)) || matches!(b, Value::Float(_)) {
        let x = as_float(a)?;
        let y = as_float(b)?;
        let r = match op {
            '+' => x + y,
            '-' => x - y,
            '*' => x * y,
            _ => x / y,
        };
        return Ok(Value::Float(r));
    }
    let x = as_int(a).expect("numeric");
    let y = as_int(b).expect("numeric");
    Ok(match op {
        '+' => Value::Int(x + y),
        '-' => Value::Int(x - y),
        '*' => Value::Int(x * y),
        _ => Value::Float(int_true_div(&x, &y)?),
    })
}

/// Signed infinity/NaN/finite view of a Decimal-compatible operand.
enum DecOperand {
    Finite(BigDecimal),
    Inf(bool),
    NaN(bool),
}

fn dec_operand(v: &Value) -> Option<DecOperand> {
    Some(match v {
        Value::Decimal(d) => DecOperand::Finite(d.clone()),
        Value::DecimalSpecial(DecSpecial::Inf { negative }) => DecOperand::Inf(*negative),
        Value::DecimalSpecial(DecSpecial::NaN { signaling, .. }) => DecOperand::NaN(*signaling),
        other => DecOperand::Finite(BigDecimal::new(as_int(other)?, 0)),
    })
}

/// Decimal arithmetic involving NaN or Infinity, with CPython's default
/// context (InvalidOperation trapped).
fn decimal_special_arith(op: char, a: &Value, b: &Value) -> PyArith {
    let invalid = || ("InvalidOperation", INVALID_OPERATION.to_string());
    let (Some(x), Some(y)) = (dec_operand(a), dec_operand(b)) else {
        let sym = match op {
            '+' => "+",
            '-' => "-",
            '*' => "*",
            _ => "/",
        };
        return Err((
            "TypeError",
            format!("unsupported operand type(s) for {}: '{}' and '{}'", sym, py_class_name(a), py_class_name(b)),
        ));
    };
    let inf = |negative: bool| Value::DecimalSpecial(DecSpecial::Inf { negative });
    match (&x, &y) {
        (DecOperand::NaN(true), _) | (_, DecOperand::NaN(true)) => return Err(invalid()),
        // A quiet NaN operand propagates (the first one, payload and sign kept).
        (DecOperand::NaN(false), _) => return Ok(a.clone()),
        (_, DecOperand::NaN(false)) => return Ok(b.clone()),
        _ => {}
    }
    let sign = |d: &BigDecimal| d.sign() == Sign::Minus;
    Ok(match (op, x, y) {
        ('+', DecOperand::Inf(p), DecOperand::Inf(q)) => {
            if p != q {
                return Err(invalid());
            }
            inf(p)
        }
        ('-', DecOperand::Inf(p), DecOperand::Inf(q)) => {
            if p == q {
                return Err(invalid());
            }
            inf(p)
        }
        ('+', DecOperand::Inf(p), _) | ('+', _, DecOperand::Inf(p)) | ('-', DecOperand::Inf(p), _) => inf(p),
        ('-', _, DecOperand::Inf(q)) => inf(!q),
        ('*', DecOperand::Inf(p), DecOperand::Inf(q)) => inf(p != q),
        ('*', DecOperand::Inf(p), DecOperand::Finite(f)) | ('*', DecOperand::Finite(f), DecOperand::Inf(p)) => {
            if f.is_zero() {
                return Err(invalid());
            }
            inf(p != sign(&f))
        }
        ('/', DecOperand::Inf(_), DecOperand::Inf(_)) => return Err(invalid()),
        ('/', DecOperand::Inf(p), DecOperand::Finite(f)) => inf(p != sign(&f)),
        ('/', DecOperand::Finite(_), DecOperand::Inf(_)) => Value::Decimal(BigDecimal::zero()),
        _ => return Err(invalid()),
    })
}

fn py_class_name(v: &Value) -> &'static str {
    match v {
        Value::Decimal(_) | Value::DecimalSpecial(_) => "decimal.Decimal",
        other => other.py_type_name(),
    }
}

fn decimal_div(x: &BigDecimal, y: &BigDecimal) -> BigDecimal {
    decimal_div_round(x, y, DECIMAL_PREC)
}

fn pow10(n: i64) -> BigInt {
    num_traits::pow(BigInt::from(10u8), n as usize)
}

/// `x / y` rounded once, half-even, to `prec` significant digits (CPython
/// `Decimal` division in a context of that precision). An exact quotient
/// keeps no more trailing zeros than the ideal exponent allows. `y != 0`.
pub fn decimal_div_round(x: &BigDecimal, y: &BigDecimal, prec: u64) -> BigDecimal {
    let (mx, sx) = x.as_bigint_and_exponent();
    let (my, sy) = y.as_bigint_and_exponent();
    if mx.is_zero() {
        return BigDecimal::zero();
    }
    let negative = (mx.sign() == Sign::Minus) != (my.sign() == Sign::Minus);
    let (a, b) = (mx.abs(), my.abs());
    let p = prec as i64;
    let lo = pow10(p - 1);
    let hi = pow10(p);
    let ndigits = |n: &BigInt| n.to_str_radix(10).len() as i64;
    // value = (a / b) * 10^(sy - sx); find k with 10^(p-1) <= a*10^k / b < 10^p.
    let mut k = p - (ndigits(&a) - ndigits(&b));
    let (mut q, r, d) = loop {
        let (n, d) = if k >= 0 { (&a * pow10(k), b.clone()) } else { (a.clone(), &b * pow10(-k)) };
        let (q, r) = n.div_rem(&d);
        if q >= hi {
            k -= 1;
        } else if q < lo {
            k += 1;
        } else {
            break (q, r, d);
        }
    };
    if r.is_zero() {
        // Exact: strip trailing zeros down to the ideal exponent.
        while k > 0 && (&q % 10u8).is_zero() {
            q /= 10u8;
            k -= 1;
        }
    } else {
        let twice: BigInt = &r * 2u8;
        if twice > d || (twice == d && q.is_odd()) {
            q += 1u8;
            if q == hi {
                q = lo;
                k -= 1;
            }
        }
    }
    BigDecimal::new(if negative { -q } else { q }, k + sx - sy)
}

/// CPython `int / int`: the exact quotient correctly rounded (half-even) to
/// a double, subnormals included.
fn int_true_div(x: &BigInt, y: &BigInt) -> Result<f64, (&'static str, String)> {
    const LIMIT: u64 = 1 << 53;
    let small = |i: &BigInt| i.abs() <= BigInt::from(LIMIT);
    if small(x) && small(y) {
        // Both exact as f64; IEEE division is correctly rounded.
        return Ok(x.to_f64().unwrap() / y.to_f64().unwrap());
    }
    let negative = (x.sign() == Sign::Minus) != (y.sign() == Sign::Minus);
    let signed = |f: f64| if negative { -f } else { f };
    let (a, b) = (x.abs(), y.abs());
    if a.is_zero() {
        return Ok(signed(0.0));
    }
    let overflow = || ("OverflowError", "integer division result too large for a float".to_string());
    // q = floor(a * 2^shift / b) has 55 or 56 bits; value = (q + r/b') * 2^-shift.
    let shift: i64 = 55 - (a.bits() as i64 - b.bits() as i64);
    let (n, d) = if shift >= 0 { (&a << shift as usize, b) } else { (a, &b << (-shift) as usize) };
    let (q, r) = n.div_rem(&d);
    let qbits = q.bits() as i64;
    let e = qbits - 1 - shift; // floor(log2(value))
    if e > 1023 {
        return Err(overflow());
    }
    // Significant bits a double holds at this magnitude (fewer when subnormal).
    let keep = if e >= -1022 { 53 } else { 53 - (-1022 - e) };
    if keep <= 0 {
        // Below the smallest subnormal 2^-1074: rounds to it only when above
        // half of it (exactly half ties to zero).
        let exactly_half = keep == 0 && r.is_zero() && q == (BigInt::one() << (qbits - 1) as usize);
        let above_half = keep == 0 && !exactly_half;
        return Ok(signed(if above_half { f64::from_bits(1) } else { 0.0 }));
    }
    let drop = (qbits - keep) as usize;
    let low = &q & ((BigInt::one() << drop) - 1u8);
    let half = BigInt::one() << (drop - 1);
    let mut m = &q >> drop;
    if low > half || (low == half && (!r.is_zero() || m.is_odd())) {
        m += 1u8;
    }
    // value = m * 2^(drop - shift), exactly representable by construction.
    let mut f = m.to_f64().unwrap();
    let mut exp2 = drop as i64 - shift;
    while exp2 > 0 {
        let step = exp2.min(1000);
        f *= 2f64.powi(step as i32);
        exp2 -= step;
    }
    while exp2 < 0 {
        let step = (-exp2).min(1000);
        f *= 2f64.powi(-(step as i32));
        exp2 += step;
    }
    if f.is_infinite() {
        return Err(overflow());
    }
    Ok(signed(f))
}

/// `x == 0` for the division-by-zero guard.
pub fn py_is_zero(v: &Value) -> bool {
    match v {
        Value::Bool(b) => !*b,
        Value::Int(i) => i.is_zero(),
        Value::Float(f) => *f == 0.0,
        Value::Decimal(d) => d.is_zero(),
        _ => false,
    }
}

/// Ordering helper with CPython semantics for numeric values.
pub fn num_order(a: &Value, b: &Value) -> Option<Ordering> {
    num_cmp(a, b)
}
