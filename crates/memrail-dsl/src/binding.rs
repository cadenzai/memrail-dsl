//! Role binding for event predicates (AUTO with optional team rules).
//!
//! Resolution cascade, identical in v2 and v3:
//! 1. an explicit `bind(...)` override (v2 legacy functions only);
//! 2. the first team rule (lowest priority value) whose globs match;
//! 3. AUTO: if the invocation binds the object role, object='same' and
//!    subject='any'; else if it binds the subject role, subject='same';
//!    else both 'any'.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Same,
    Any,
    Auto,
}

impl Mode {
    pub fn parse(s: &str) -> Option<Mode> {
        match s {
            "same" => Some(Mode::Same),
            "any" => Some(Mode::Any),
            "auto" => Some(Mode::Auto),
            _ => None,
        }
    }
}

/// Role identifiers bound by the invocation (`ctx.<role>.id`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BindingContext {
    pub role_ids: HashMap<String, String>,
}

impl BindingContext {
    pub fn has_role(&self, role: &str) -> bool {
        self.role_ids.contains_key(role)
    }

    pub fn role_id(&self, role: &str) -> Option<&str> {
        self.role_ids.get(role).map(|s| s.as_str())
    }
}

/// An invocation event's anchor roles: `(type, id)` pairs.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct InvocationAnchor {
    pub subject: Option<(String, String)>,
    pub object: Option<(String, String)>,
}

/// `build_invocation_binding_context`: role ids from invocation atoms.
///
/// State atoms `role.id` bind `role` (later atoms win; values rendered with
/// Python `str()`). An invocation event anchor may supply a role the state
/// atoms did not bind, but only when every anchor naming that role agrees on
/// its id. Persisted events must not be passed: they are observations, not
/// invocation identity.
pub fn roles_from_atoms(state: &[(String, crate::value::Value)], anchors: &[InvocationAnchor]) -> BindingContext {
    let mut role_ids: HashMap<String, String> = HashMap::new();
    for (key, value) in state {
        let mut parts = key.splitn(2, '.');
        let role = parts.next().unwrap_or("");
        if let Some(property) = parts.next() {
            if property == "id" {
                role_ids.insert(role.to_string(), crate::value::py_str(value));
            }
        }
    }
    let mut from_anchors: Vec<(String, Vec<String>)> = Vec::new();
    for anchor in anchors {
        for (ty, id) in [&anchor.subject, &anchor.object].into_iter().flatten() {
            if role_ids.contains_key(ty) {
                continue;
            }
            match from_anchors.iter_mut().find(|(t, _)| t == ty) {
                Some((_, ids)) => {
                    if !ids.contains(id) {
                        ids.push(id.clone());
                    }
                }
                None => from_anchors.push((ty.clone(), vec![id.clone()])),
            }
        }
    }
    for (ty, ids) in from_anchors {
        if ids.len() == 1 {
            role_ids.insert(ty, ids[0].clone());
        }
    }
    BindingContext { role_ids }
}

/// A team binding rule with fnmatch-style glob patterns.
#[derive(Clone, Debug)]
pub struct BindingRule {
    pub project: Option<Glob>,
    pub subject: Option<Glob>,
    pub verb: Option<Glob>,
    pub object: Option<Glob>,
    pub defaults_subject: Mode,
    pub defaults_object: Mode,
    pub priority: i64,
}

/// A compiled `fnmatch.fnmatchcase` pattern.
///
/// Matching follows CPython 3.11's `fnmatch.translate` exactly, but is
/// implemented directly (no regex), so every pattern is valid and no pattern
/// can silently fail to match.
#[derive(Clone, Debug)]
pub struct Glob {
    source: String,
    tokens: Vec<GlobTok>,
}

#[derive(Clone, Debug, PartialEq)]
enum GlobTok {
    Lit(char),
    One,
    Star,
    /// `negated`, singles, ranges. An empty, non-negated class never matches.
    Class(bool, Vec<char>, Vec<(char, char)>),
    /// `[!]` style: any single character.
    AnyChar,
}

impl Glob {
    pub fn new(pattern: &str) -> Glob {
        Glob { source: pattern.to_string(), tokens: compile_glob(pattern) }
    }

    pub fn source(&self) -> &str {
        &self.source
    }

    pub fn matches(&self, token: &str) -> bool {
        let text: Vec<char> = token.chars().collect();
        glob_match_from(&self.tokens, &text)
    }
}

fn class_contains(neg: bool, singles: &[char], ranges: &[(char, char)], c: char) -> bool {
    let hit = singles.contains(&c) || ranges.iter().any(|&(lo, hi)| lo <= c && c <= hi);
    hit != neg
}

/// Iterative glob matcher (classic star backtracking; linear in practice).
fn glob_match_from(tokens: &[GlobTok], text: &[char]) -> bool {
    let (mut t, mut i) = (0usize, 0usize);
    let mut star: Option<(usize, usize)> = None;
    loop {
        if t < tokens.len() {
            match &tokens[t] {
                GlobTok::Star => {
                    star = Some((t, i));
                    t += 1;
                    continue;
                }
                tok if i < text.len() => {
                    let ok = match tok {
                        GlobTok::Lit(c) => *c == text[i],
                        GlobTok::One | GlobTok::AnyChar => true,
                        GlobTok::Class(neg, singles, ranges) => {
                            !(singles.is_empty() && ranges.is_empty() && !*neg)
                                && class_contains(*neg, singles, ranges, text[i])
                        }
                        GlobTok::Star => unreachable!(),
                    };
                    if ok {
                        t += 1;
                        i += 1;
                        continue;
                    }
                }
                _ => {}
            }
        } else if i == text.len() {
            return true;
        }
        match star {
            Some((st, si)) if si < text.len() => {
                star = Some((st, si + 1));
                t = st + 1;
                i = si + 1;
            }
            _ => return false,
        }
    }
}

/// Port of CPython 3.11 `fnmatch.translate`, producing glob tokens.
fn compile_glob(pat: &str) -> Vec<GlobTok> {
    let p: Vec<char> = pat.chars().collect();
    let n = p.len();
    let mut out = Vec::new();
    let mut i = 0;
    while i < n {
        let c = p[i];
        i += 1;
        match c {
            '*' => {
                while i < n && p[i] == '*' {
                    i += 1;
                }
                out.push(GlobTok::Star);
            }
            '?' => out.push(GlobTok::One),
            '[' => {
                let mut j = i;
                if j < n && p[j] == '!' {
                    j += 1;
                }
                if j < n && p[j] == ']' {
                    j += 1;
                }
                while j < n && p[j] != ']' {
                    j += 1;
                }
                if j >= n {
                    out.push(GlobTok::Lit('['));
                    continue;
                }
                // `stuff` exactly as translate() builds it (a regex class body).
                let raw: String = p[i..j].iter().collect();
                let stuff: String = if !raw.contains('-') {
                    raw.replace('\\', "\\\\")
                } else {
                    let mut chunks: Vec<String> = Vec::new();
                    let mut ii = i;
                    let mut k = if p[i] == '!' { i + 2 } else { i + 1 };
                    while let Some(kk) = (k..j).find(|&x| p[x] == '-') {
                        chunks.push(p[ii..kk].iter().collect());
                        ii = kk + 1;
                        k = kk + 3;
                    }
                    let chunk: String = p[ii..j].iter().collect();
                    if !chunk.is_empty() {
                        chunks.push(chunk);
                    } else if let Some(last) = chunks.last_mut() {
                        last.push('-');
                    }
                    let mut kx = chunks.len();
                    while kx > 1 {
                        kx -= 1;
                        let (a, b) = (chunks[kx - 1].chars().last(), chunks[kx].chars().next());
                        if let (Some(a), Some(b)) = (a, b) {
                            if a > b {
                                let mut merged: String =
                                    chunks[kx - 1].chars().take(chunks[kx - 1].chars().count() - 1).collect();
                                merged.extend(chunks[kx].chars().skip(1));
                                chunks[kx - 1] = merged;
                                chunks.remove(kx);
                            }
                        }
                    }
                    chunks
                        .iter()
                        .map(|s| s.replace('\\', "\\\\").replace('-', "\\-"))
                        .collect::<Vec<_>>()
                        .join("-")
                };
                i = j + 1;
                if stuff.is_empty() {
                    out.push(GlobTok::Class(false, Vec::new(), Vec::new()));
                    continue;
                }
                if stuff == "!" {
                    out.push(GlobTok::AnyChar);
                    continue;
                }
                // Parse the class body with Python `re` semantics.
                let body: Vec<char> = stuff.chars().collect();
                let (neg, mut q) = if body[0] == '!' { (true, 1) } else { (false, 0) };
                // A leading '^' or '[' was escaped by translate: both literal.
                let mut items: Vec<char> = Vec::new();
                let mut escaped: Vec<bool> = Vec::new();
                while q < body.len() {
                    if body[q] == '\\' && q + 1 < body.len() {
                        items.push(body[q + 1]);
                        escaped.push(true);
                        q += 2;
                    } else {
                        items.push(body[q]);
                        escaped.push(false);
                        q += 1;
                    }
                }
                let mut singles = Vec::new();
                let mut ranges = Vec::new();
                let mut x = 0;
                while x < items.len() {
                    if x + 2 < items.len() && items[x + 1] == '-' && !escaped[x + 1] {
                        ranges.push((items[x], items[x + 2]));
                        x += 3;
                    } else {
                        singles.push(items[x]);
                        x += 1;
                    }
                }
                out.push(GlobTok::Class(neg, singles, ranges));
            }
            other => out.push(GlobTok::Lit(other)),
        }
    }
    out
}

/// `_match_pattern`: None, "" and "*" match anything.
fn glob_match(token: &str, pattern: &Option<Glob>) -> bool {
    match pattern {
        None => true,
        Some(g) if g.source.is_empty() || g.source == "*" => true,
        Some(g) => g.matches(token),
    }
}

/// `resolve_binding_modes`.
pub fn resolve(
    subject: &str,
    verb: &str,
    object: &str,
    project_slug: Option<&str>,
    ctx: Option<&BindingContext>,
    rules: &[BindingRule],
    dsl_override: Option<&HashMap<String, String>>,
) -> (Mode, Mode) {
    if let Some(ov) = dsl_override {
        if !ov.is_empty() {
            let get = |k: &str| ov.get(k).and_then(|v| Mode::parse(v)).unwrap_or(Mode::Any);
            return (get("subject"), get("object"));
        }
    }
    let mut subj = Mode::Auto;
    let mut obj = Mode::Auto;
    let mut order: Vec<&BindingRule> = rules.iter().collect();
    order.sort_by_key(|r| r.priority);
    for rule in order {
        if glob_match(project_slug.unwrap_or(""), &rule.project)
            && glob_match(subject, &rule.subject)
            && glob_match(verb, &rule.verb)
            && glob_match(object, &rule.object)
        {
            subj = rule.defaults_subject;
            obj = rule.defaults_object;
            break;
        }
    }
    let has_object = ctx.map(|c| c.has_role(object)).unwrap_or(false);
    let has_subject = ctx.map(|c| c.has_role(subject)).unwrap_or(false);
    if obj == Mode::Auto {
        obj = if has_object { Mode::Same } else { Mode::Any };
    }
    if subj == Mode::Auto {
        subj = if has_object {
            Mode::Any
        } else if has_subject {
            Mode::Same
        } else {
            Mode::Any
        };
    }
    (subj, obj)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fnmatch_basics() {
        assert!(Glob::new("user*").matches("user_login"));
        assert!(!Glob::new("user*").matches("admin"));
        assert!(Glob::new("u?er").matches("user"));
        assert!(Glob::new("[a-c]x").matches("bx"));
        assert!(!Glob::new("[!a-c]x").matches("bx"));
        assert!(Glob::new("[").matches("["));
        assert!(!Glob::new("User").matches("user"));
    }
}
