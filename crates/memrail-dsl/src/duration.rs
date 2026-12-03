//! ISO 8601 durations (`P[n]Y[n]M[n]W[n]DT[n]H[n]M[n]S`).
//!
//! Years are 365 days and months 30 days in both dialects. v2 reproduces the
//! reference regex (`\d` is any Unicode decimal digit, `$` tolerates one
//! trailing newline, zero-length windows are accepted). v3 is strict: ASCII
//! digits only, at least one non-zero component, fractions only on seconds
//! with at most microsecond precision.

use crate::pychar;
use crate::time::{round_half_even, MICROS};

/// Parsed components; `None` means the group did not participate.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Components {
    pub years: Option<String>,
    pub months: Option<String>,
    pub weeks: Option<String>,
    pub days: Option<String>,
    pub hours: Option<String>,
    pub minutes: Option<String>,
    pub seconds: Option<String>,
}

impl Components {
    fn any(&self) -> bool {
        [
            &self.years,
            &self.months,
            &self.weeks,
            &self.days,
            &self.hours,
            &self.minutes,
            &self.seconds,
        ]
        .iter()
        .any(|g| g.as_ref().map(|s| !s.is_empty()).unwrap_or(false))
    }
}

struct Cursor<'a> {
    chars: Vec<char>,
    pos: usize,
    digit: &'a dyn Fn(char) -> bool,
}

impl<'a> Cursor<'a> {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn digits(&mut self) -> String {
        let start = self.pos;
        while let Some(c) = self.peek() {
            if (self.digit)(c) {
                self.pos += 1;
            } else {
                break;
            }
        }
        self.chars[start..self.pos].iter().collect()
    }

    /// Try `digits unit`; backtrack if the unit does not follow.
    fn group(&mut self, unit: char) -> Option<String> {
        let save = self.pos;
        let d = self.digits();
        if !d.is_empty() && self.peek() == Some(unit) {
            self.pos += 1;
            Some(d)
        } else {
            self.pos = save;
            None
        }
    }

    fn seconds_group(&mut self, allow_fraction: bool) -> Option<String> {
        let save = self.pos;
        let mut d = self.digits();
        if d.is_empty() {
            self.pos = save;
            return None;
        }
        if allow_fraction && self.peek() == Some('.') {
            let dot = self.pos;
            self.pos += 1;
            let frac = self.digits();
            if frac.is_empty() {
                self.pos = dot;
            } else {
                d.push('.');
                d.push_str(&frac);
            }
        }
        if self.peek() == Some('S') {
            self.pos += 1;
            Some(d)
        } else {
            self.pos = save;
            None
        }
    }
}

/// Match the v2 pattern
/// `^P(?:(\d+)Y)?(?:(\d+)M)?(?:(\d+)W)?(?:(\d+)D)?(?:T(?:(\d+)H)?(?:(\d+)M)?(?:(\d+(?:\.\d+)?)S)?)?$`
/// with Python `re` semantics (`$` also matches before a final `\n`).
pub fn match_v2(s: &str) -> Option<Components> {
    let is_digit = |c: char| pychar::is_decimal(c);
    let mut cur = Cursor { chars: s.chars().collect(), pos: 0, digit: &is_digit };
    match_pattern(&mut cur, true)
}

fn match_pattern(cur: &mut Cursor, python_dollar: bool) -> Option<Components> {
    if cur.peek() != Some('P') {
        return None;
    }
    cur.pos += 1;
    let mut c = Components {
        years: cur.group('Y'),
        months: cur.group('M'),
        weeks: cur.group('W'),
        days: cur.group('D'),
        ..Default::default()
    };
    if cur.peek() == Some('T') {
        let save = cur.pos;
        cur.pos += 1;
        c.hours = cur.group('H');
        c.minutes = cur.group('M');
        c.seconds = cur.seconds_group(true);
        // `(?:T...)?` with all-optional members always matches `T` itself.
        let _ = save;
    }
    let rest = &cur.chars[cur.pos..];
    let at_end = rest.is_empty() || (python_dollar && rest == ['\n']);
    if at_end {
        Some(c)
    } else {
        None
    }
}

/// v2 validation as performed by the parser (`validate_duration`).
pub enum V2Invalid {
    Format,
    Empty,
}

pub fn validate_v2(s: &str) -> Result<(), V2Invalid> {
    match match_v2(s) {
        None => Err(V2Invalid::Format),
        Some(c) if !c.any() => Err(V2Invalid::Empty),
        Some(_) => Ok(()),
    }
}

/// Python exception raised while converting a duration at evaluation time.
#[derive(Debug, Clone)]
pub struct PyErr {
    pub class: &'static str,
    pub message: String,
}

/// A component as an integer; `None` when it does not fit (CPython would
/// overflow converting it to a C int).
fn py_int(s: &Option<String>) -> Option<i128> {
    match s {
        None => Some(0),
        Some(d) if d.is_empty() => Some(0),
        Some(d) => pychar::to_ascii_decimal(d).and_then(|a| a.parse::<i128>().ok()),
    }
}

fn py_float(s: &Option<String>) -> f64 {
    match s {
        None => 0.0,
        Some(d) => pychar::to_ascii_decimal(d)
            .and_then(|a| a.parse::<f64>().ok())
            .unwrap_or(f64::INFINITY),
    }
}

const MAX_TIMEDELTA_DAYS: i128 = 999_999_999;
const C_INT_MAX: i128 = i32::MAX as i128;

fn c_int_overflow() -> PyErr {
    PyErr { class: "OverflowError", message: "Python int too large to convert to C int".into() }
}

/// CPython `timedelta` range check on a microsecond total.
fn check_days(micros: i128) -> Result<i128, PyErr> {
    let days = micros.div_euclid(86_400 * MICROS as i128);
    if days.abs() > C_INT_MAX {
        return Err(c_int_overflow());
    }
    if days.abs() > MAX_TIMEDELTA_DAYS {
        return Err(PyErr {
            class: "OverflowError",
            message: format!("days={}; must have magnitude <= 999999999", days),
        });
    }
    Ok(micros)
}

/// `parse_iso8601_duration(s)` as a `timedelta` in microseconds.
pub fn v2_timedelta_micros(s: &str) -> Result<i128, PyErr> {
    let c = match_v2(s).ok_or_else(|| PyErr {
        class: "ValueError",
        message: format!("Invalid ISO 8601 duration format: {}", s),
    })?;
    // `int()` runs on each integer component, in this order, before any
    // arithmetic can overflow; over-long digit strings raise ValueError.
    for g in [&c.years, &c.months, &c.weeks, &c.days, &c.hours, &c.minutes].into_iter().flatten() {
        let digits = g.chars().count();
        if digits > crate::value::PY_INT_MAX_STR_DIGITS {
            return Err(PyErr { class: "ValueError", message: crate::value::py_int_digits_error(digits) });
        }
    }
    let overflow = c_int_overflow;
    let comp = |g: &Option<String>| py_int(g).ok_or_else(overflow);
    let mul = |a: i128, b: i128| a.checked_mul(b).ok_or_else(overflow);
    let add = |a: i128, b: i128| a.checked_add(b).ok_or_else(overflow);
    let days = add(
        add(add(mul(comp(&c.years)?, 365)?, mul(comp(&c.months)?, 30)?)?, mul(comp(&c.weeks)?, 7)?)?,
        comp(&c.days)?,
    )?;
    let seconds = py_float(&c.seconds);
    // Beyond ~1e27 seconds the total cannot be a valid timedelta anyway.
    if !seconds.is_finite() || seconds > 1e27 {
        return Err(overflow());
    }
    let whole = seconds.trunc();
    let frac_us = round_half_even((seconds - whole) * 1e6) as i128;
    let hm = add(mul(add(mul(days, 24)?, comp(&c.hours)?)?, 60)?, comp(&c.minutes)?)?;
    let micros = add(add(mul(mul(hm, 60)?, MICROS as i128)?, mul(whole as i128, MICROS as i128)?)?, frac_us)?;
    check_days(micros)
}

/// The window length in microseconds that v2 evaluation uses:
/// `timedelta(seconds=parse_iso8601_duration(s).total_seconds())`.
pub fn v2_window_micros(s: &str) -> Result<i128, PyErr> {
    let micros = v2_timedelta_micros(s)?;
    // total_seconds() then timedelta(seconds=...) again.
    let total_seconds = micros as f64 / 1e6;
    let again = round_half_even(total_seconds * 1e6) as i128;
    check_days(again)
}

/// Strict v3 duration: returns microseconds.
pub fn parse_v3(s: &str) -> Result<i128, String> {
    let is_digit = |c: char| c.is_ascii_digit();
    let mut cur = Cursor { chars: s.chars().collect(), pos: 0, digit: &is_digit };
    let c = match_pattern(&mut cur, false).ok_or_else(|| {
        format!(
            "Invalid ISO 8601 duration '{}'. Expected P[n]Y[n]M[n]W[n]DT[n]H[n]M[n]S, e.g. 'PT1H', 'P7D', 'PT1.5S'",
            s
        )
    })?;
    if s.ends_with('T') {
        return Err(format!("Invalid ISO 8601 duration '{}': 'T' must be followed by a time component", s));
    }
    let too_large = || format!("Duration '{}' exceeds 999999999 days", s);
    let n = |g: &Option<String>| -> Result<i128, String> {
        match g {
            None => Ok(0),
            Some(d) => d.parse::<i128>().map_err(|_| too_large()),
        }
    };
    let mul = |a: i128, b: i128| a.checked_mul(b).ok_or_else(too_large);
    let add = |a: i128, b: i128| a.checked_add(b).ok_or_else(too_large);
    let days = add(add(add(mul(n(&c.years)?, 365)?, mul(n(&c.months)?, 30)?)?, mul(n(&c.weeks)?, 7)?)?, n(&c.days)?)?;
    let mut micros = mul(mul(add(mul(add(mul(days, 24)?, n(&c.hours)?)?, 60)?, n(&c.minutes)?)?, 60)?, MICROS as i128)?;
    if let Some(sec) = &c.seconds {
        let (whole, frac) = match sec.split_once('.') {
            Some((w, f)) => (w, f),
            None => (sec.as_str(), ""),
        };
        if frac.len() > 6 {
            return Err(format!("Duration '{}' is finer than one microsecond", s));
        }
        let whole: i128 = whole.parse().map_err(|_| too_large())?;
        let mut f = frac.to_string();
        while f.len() < 6 {
            f.push('0');
        }
        let frac_us: i128 = f.parse().unwrap_or(0);
        micros = add(add(micros, mul(whole, MICROS as i128)?)?, frac_us)?;
    }
    if micros == 0 {
        return Err(format!("Duration '{}' must be longer than zero", s));
    }
    if micros / (86_400 * MICROS as i128) > MAX_TIMEDELTA_DAYS {
        return Err(format!("Duration '{}' exceeds 999999999 days", s));
    }
    Ok(micros)
}
