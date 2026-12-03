//! CPython-compatible string predicates and normalization.
//!
//! The v2 dialect is defined in terms of CPython's `str.isspace`, `str.isalpha`,
//! `str.isalnum`, `str.isdigit`, `str.casefold`, and NFKC normalization. These
//! helpers reproduce them from tables generated with the reference interpreter
//! (see `tools/gen_unicode_tables.py`).

use unicode_normalization::UnicodeNormalization;

use crate::pytables;

fn in_ranges(table: &[(u32, u32)], c: char) -> bool {
    let cp = c as u32;
    table
        .binary_search_by(|&(lo, hi)| {
            if hi < cp {
                std::cmp::Ordering::Less
            } else if lo > cp {
                std::cmp::Ordering::Greater
            } else {
                std::cmp::Ordering::Equal
            }
        })
        .is_ok()
}

pub fn is_space(c: char) -> bool {
    in_ranges(pytables::SPACE, c)
}

pub fn is_alpha(c: char) -> bool {
    in_ranges(pytables::ALPHA, c)
}

pub fn is_alnum(c: char) -> bool {
    in_ranges(pytables::ALNUM, c)
}

pub fn is_printable(c: char) -> bool {
    in_ranges(pytables::PRINTABLE, c)
}

pub fn is_digit(c: char) -> bool {
    in_ranges(pytables::DIGIT, c)
}

/// The decimal value of a Unicode `Nd` character (what `int()` accepts).
pub fn decimal_value(c: char) -> Option<u8> {
    let cp = c as u32;
    pytables::DECIMAL
        .binary_search_by_key(&cp, |&(k, _)| k)
        .ok()
        .map(|i| pytables::DECIMAL[i].1)
}

pub fn is_decimal(c: char) -> bool {
    decimal_value(c).is_some()
}

/// `str.casefold()`.
pub fn casefold(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        let cp = c as u32;
        match pytables::CASEFOLD.binary_search_by_key(&cp, |&(k, _)| k) {
            Ok(i) => out.push_str(pytables::CASEFOLD[i].1),
            Err(_) => out.push(c),
        }
    }
    out
}

/// `str.strip()` with no arguments.
pub fn strip(s: &str) -> &str {
    s.trim_matches(is_space)
}

/// NFKC as of the reference Unicode version: code points that version leaves
/// unassigned are not normalized (and, being starters with no compositions,
/// they split the input into independently normalized segments).
pub fn nfkc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut segment = String::new();
    for c in s.chars() {
        if in_ranges(pytables::ASSIGNED, c) {
            segment.push(c);
        } else {
            out.extend(segment.nfkc());
            segment.clear();
            out.push(c);
        }
    }
    out.extend(segment.nfkc());
    out
}

/// `unicodedata.normalize('NFKC', s).casefold().strip()` — the v2 identity
/// normalization used for tags, event tokens, and `IN` lists.
pub fn normalize(s: &str) -> String {
    if s.is_ascii() {
        // NFKC is the identity on ASCII and case folding is lowercasing.
        let lowered = s.to_ascii_lowercase();
        return strip(&lowered).to_string();
    }
    strip(&casefold(&nfkc(s))).to_string()
}

/// `str.lower()` restricted to what v2 truthiness needs: the comparison is
/// against ASCII words, so only the full lowercase mapping of the input
/// matters for equality with `false`/`no`/`0`/``.
pub fn lower(s: &str) -> String {
    s.chars().flat_map(|c| c.to_lowercase()).collect()
}

/// Map a run of characters accepted by `str.isdigit()`/`\d` to ASCII digits,
/// failing if any is not a decimal (`Nd`) digit — mirrors `int()`/`float()`.
pub fn to_ascii_decimal(s: &str) -> Option<String> {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if c == '.' {
            out.push('.');
        } else {
            out.push((b'0' + decimal_value(c)?) as char);
        }
    }
    Some(out)
}
