# Memrail Trigger DSL — Specification

Status: v3 is normative as of `memrail-dsl` 0.1.0. v2 is specified by
reference (it is the language as implemented by the original Memrail server,
preserved exactly).

A **trigger** is a boolean expression over an evaluation context: *state*
atoms (typed facts), *tag* atoms (classifications), and *events*
(timestamped observations). An EMU fires when its trigger evaluates to TRUE.

Each EMU carries a `dsl_version`. Absent means 2. The executable form of this
document is `conformance/corpus/`; every rule below cites the corpus tag that
tests it (`rule` field in `corpus/v3/spec.jsonl`).

---

## 1. Lexical structure (v3)

* Source text is Unicode. Outside string literals only ASCII is allowed.
* Whitespace (Unicode `White_Space`) separates tokens.
* **Keywords** are uppercase and reserved: `AND OR NOT IN EXISTS COUNT WHERE
  STARTS_WITH ENDS_WITH CONTAINS MATCHES`. Lowercase spellings are errors
  (with a suggestion). `true` and `false` are boolean literals.
* **Names** are dot-separated segments. The first segment is
  `[A-Za-z_][A-Za-z0-9_]*`; later segments are `[A-Za-z0-9_]+` (tag kinds,
  event tokens and project slugs may begin with a digit, e.g. `tag.2fa`). In
  names that begin with `event.`, segments may also contain `-` (project
  slugs), but not as their first character. State keys must also match the
  state-atom key format (§2 validation table), whose segments start with a
  lowercase letter.
* **Strings** are single-quoted. `\'` is a quote and `\\` a backslash; any
  other backslash sequence is kept verbatim (so `'\d+'` is a regex).
* **Numbers** are `digits` or `digits.digits`. Negative numbers use unary `-`.
* **Operators**: `== != < <= > >= + - * / ( ) [ ] ,`. A single `=` is an error.

## 2. Grammar (v3)

```
trigger    := or
or         := and ("OR" and)*
and        := not ("AND" not)*
not        := "NOT" not | atom
atom       := "(" or ")" | count | event | predicate
predicate  := ref "EXISTS"
            | ref "IN" "[" (literal ("," literal)*)? "]"
            | ref ("STARTS_WITH" | "ENDS_WITH" | "CONTAINS" | "MATCHES") string
            | ref                                   -- boolean accessor
            | operand cmp operand
cmp        := "==" | "!=" | "<" | "<=" | ">" | ">="
operand    := term (("+" | "-") term)*
term       := unary (("*" | "/") unary)*
unary      := "-" unary | primary
primary    := number | string | "true" | "false" | ref | "(" operand ")"
ref        := "state." key | "tag." kind
event      := "event." path where? "IN" duration
count      := "COUNT" ( "(" event ")" | event ) cmp number
where      := "WHERE" attr "==" (literal | template) ("AND" attr "==" (literal | template))*
path       := [project "."] subject "." verb "." object
```

`(` at the start of an atom is a boolean group unless it begins a comparison
(`(state.a + 1) > 3`).

### Static rules (parse-time errors)

| Rule | Error |
|---|---|
| State keys match `^[a-z][a-z0-9_]*(\.[a-z][a-z0-9_]*){1,6}$` (the state-atom key format) | validation |
| Event paths have exactly 3 or 4 parts | validation |
| Ordering operators (`< <= > >=`) cannot take a string or boolean literal | validation |
| A comparison between two literals of different types | validation |
| `IN` lists are homogeneous (all strings, all numbers, or all booleans) | validation |
| `MATCHES` patterns compile in the linear-time dialect (§3.7), ≤ 1 MiB program | validation |
| WHERE filters an attribute at most once; templates name valid state keys | validation |
| Durations follow §3.11 | validation |
| Legacy function syntax (`state(...)`, `recent_event(...)`, ...) | validation, with the accessor equivalent |

## 3. Semantics (v3)

### 3.1 Three-valued logic — `kleene`

Every predicate evaluates to TRUE, FALSE, or **UNKNOWN**. A trigger fires only
on TRUE. UNKNOWN arises from missing inputs and type mismatches; `NOT`
preserves it, and `AND`/`OR` follow Kleene's strong logic:

| a | b | a AND b | a OR b |
|---|---|---|---|
| T | U | U | T |
| F | U | F | U |
| U | U | U | U |

So `NOT state.x == 'a'` does **not** fire when `state.x` is absent. Use
`NOT state.x EXISTS` (always TRUE or FALSE) to act on absence explicitly.

### 3.2 Types — `types`

Values are **strings**, **numbers**, or **booleans**. Host integers, floats,
and decimals are numbers; host floats are read through their shortest
round-tripping decimal (`0.1` is exactly one tenth). There is no implicit
conversion: `'05' == 5` is UNKNOWN, `true == 1` is UNKNOWN. Ordering is
defined for numbers only; ordering strings or booleans is UNKNOWN (or a
parse error if a literal makes it visible).

### 3.3 Numbers — `numbers`

Numbers are exact decimals. `+ - *` are exact; `/` rounds to 34 significant
digits, half-even. Division by zero and arithmetic on non-numbers yield a
missing value (so the enclosing comparison is UNKNOWN).

### 3.4 Case — `case`

* State strings compare exactly, for every operator.
* Tags are classifications: tag kinds, tag values, and string operands
  compared with a tag are normalized (NFKC, case-folded, trimmed) for every
  operator — `==`, `IN`, string operations, and `MATCHES` input.

### 3.5 Boolean accessors — `truthy`

`state.k` alone is TRUE if the value is boolean true, FALSE if boolean false,
UNKNOWN otherwise (including strings such as `'yes'` and numbers).

### 3.6 Membership — `in`

`x IN [...]` is UNKNOWN if `x` is missing or of a different type than the
list's elements; otherwise TRUE iff some element equals `x` under §3.2/§3.4.
`x IN []` is FALSE (or UNKNOWN when `x` is missing).

### 3.7 Strings and regular expressions — `strings`

`STARTS_WITH`, `ENDS_WITH`, `CONTAINS` apply to strings only (else UNKNOWN).
`MATCHES` uses the Rust `regex` dialect (RE2 family: no backreferences or
look-around; inline flags such as `(?i)` are allowed), searches anywhere in
the value, and runs in linear time. Patterns are compiled when the trigger
is compiled.

### 3.8 Events — `events`

`event.[project.]subject.verb.object IN 'D'` is TRUE iff at least one event
matches, else FALSE. An event matches when:

1. its subject, verb, and object (strings) equal the path tokens after
   normalization (§3.4);
2. **project**: with a 3-part path, the event's `project_id` equals the
   context `project_id`; with a 4-part path, it equals
   `resolved_project_ids[project]` when the host resolved it, otherwise the
   event's `project_id` or `project_slug` equals the prefix;
3. **binding** (below) holds;
4. every WHERE filter holds (§3.10);
5. its timestamp `t` satisfies `now − D < t ≤ now` (half-open).

`now` is the context's `current_time`; a v3 trigger with event predicates
cannot be evaluated without it.

**Binding.** Event predicates correlate with the invocation's identities
(`roles`, e.g. `{"user": "u-1"}`). Modes come from the first matching team
binding rule (globs on project, subject, verb, object; lowest `priority`
first), else AUTO: object `same` if the object role is bound; otherwise
subject `same` if the subject role is bound; otherwise `any`. A `same` role
requires the event's `anchor.<role>` to have that type and id. If a rule
demands `same` but the invocation does not bind the role, the predicate is
**UNKNOWN** (v2: FALSE).

### 3.9 Counting — `count`

`COUNT event... IN 'D' op n` counts matching events (same rules as §3.8,
including 4-part paths and binding) and compares the count with the number
`n`. It is UNKNOWN only when a WHERE template input is missing.

### 3.10 Event filters — `where`

`WHERE attr == v` compares the event attribute with typed equality (§3.2).
`v` may be a literal or a template string:

* `'{{key}}'` (the whole string) — the state atom's typed value;
* `'prefix-{{key}}'` — string interpolation (numbers in canonical decimal
  form, booleans as `true`/`false`).

`key` may be written with or without a `state.` prefix. If a referenced atom
is missing, the event predicate is UNKNOWN.

### 3.11 Durations — `durations`

`P[nY][nM][nW][nD][T[nH][nM][n[.f]S]]` with ASCII digits; years are 365 days
and months 30 days. At least one component, total length > 0, fractions
only on seconds and at most 6 digits, at most 999 999 999 days, and a `T`
must be followed by a time component.

---

## 4. The v2 dialect (reference)

v2 is the language as originally implemented in `src/core/dsl.py` of the
Memrail API server, preserved exactly so deployed EMUs keep their meaning.
`memrail-dsl` reproduces it bit-for-bit, including CPython string predicates
and case folding (tables generated from CPython 3.11, Unicode 14.0) and the
reference error messages. Conformance: `corpus/v2/` (recorded from the
reference's own test suites) and a differential fuzzer
(`tools/differential.py`). The behaviours v3 changes:

| # | v2 behaviour | v3 |
|---|---|---|
| 1 | A missing atom makes a comparison FALSE, and `NOT` turns it TRUE (`!=` too). | UNKNOWN; `NOT` preserves it. |
| 2 | Both sides of AND/OR are evaluated; an error on either side fails the trigger. Ordering non-numbers, string arithmetic, regex timeouts, and invalid regexes are runtime errors. | Total evaluation; type errors are UNKNOWN; regexes are validated at parse time. |
| 3 | Numeric-looking strings are coerced for every operator (`'05' == 5`, `' 5 ' == 5`, `'1_000' == 1000`); `true == 1`. | No coercion. |
| 4 | `IN` and tag equality are case-insensitive, state `==` and string operations are case-sensitive; tag kinds are normalized only for `==`. | State exact everywhere; tags normalized everywhere. |
| 5 | A bare accessor is falsy only for `'false'`, `'no'`, `'0'`, `''`, `0`, `false`. | TRUE only for boolean true. |
| 6 | Floating-point arithmetic (`0.1 + 0.2 != 0.3`); `Decimal` only for literals with more than 15 digits. | Exact decimals. |
| 7 | No negative literals; a comparison must start with an accessor. | Unary minus; any operand order. |
| 8 | Event paths with 5+ parts are accepted and always error at runtime. | Rejected at parse time. |
| 9 | `COUNT … = n` parses and always errors at runtime; COUNT ignores binding and cross-project paths. | `==` only; COUNT supports 4-part paths and binding. |
| 10 | Event windows include the lower bound (`now − D ≤ t`) while the server's loader excludes it. Without `current_time` there is no window. | `now − D < t ≤ now`; `current_time` required. |
| 11 | WHERE templates are stringified (`'{{order.count}}'` never equals a numeric attribute); unresolved templates silently fail to match. | Typed substitution; missing input is UNKNOWN. |
| 12 | `MATCHES` uses Python's `regex` module with a 20 ms wall-clock timeout (machine-dependent outcome). | Linear-time dialect, no timeout. |
| 13 | Durations accept non-ASCII digits, a trailing newline, and zero length. | Strict (§3.11). |
| 14 | Hyphenated state keys are accepted but can never be supplied. | Rejected. |
| 15 | Legacy function syntax (`state()`, `tag()`, `recent_event()`, `count_events()`, `last_event_at()`, `bind()`). | Removed; use accessors. |

### v2 `MATCHES` and host regex engines

v2 `MATCHES` is defined by the reference's engine: Python's third-party
`regex` module (`regex.search`, with its syntax extensions such as `(?V1)`,
fuzzy matching and POSIX classes) under a 20 ms wall-clock timeout. A v2
result is exact only when the host evaluates `MATCHES` with that engine. The
API server does (it passes a `regex` callback), so server decisions are exact.

The built-in engine — used by the WebAssembly build and by the Python binding
when no callback is given — is a best-effort approximation: it translates
Python anchor semantics (`$`, `\Z`) and agrees with the reference on common
syntax, but it may reject or evaluate differently patterns that use
`regex`-module-specific syntax, and its timeout is a backtracking step limit
rather than wall-clock time. For exact local v2 results in Python, pass
`regex=` (a callable `(pattern, text) -> bool` that raises like the
reference). v3 is unaffected: its `MATCHES` dialect is fully specified (§3.7).

`corpus/v2/known-divergences.json` lists recorded cases whose outcome depends
on the host engine.

## 5. Resource limits (both dialects)

Implementations reject, at compile time, triggers longer than 65 536
characters, nested more than 100 parentheses deep, or containing more than 500
operators (`AND`, `OR`, `NOT`, arithmetic, unary minus). The limits keep
parsing and evaluation within a bounded stack. They sit below the sizes at
which the v2 reference fails with `RecursionError` (about 240 levels of
parentheses and about 950 chained operators), so every v2 trigger accepted
here is also accepted by the reference; the reverse holds for all triggers
within the limits. Because v2 must keep deployed policies working, the API
server evaluates v2 triggers beyond these limits with the reference
implementation (which bounds its own recursion); only v3 treats the limits as
part of the language. v3 additionally allows at most 8 `MATCHES` operators per
trigger, each compiling to at most 128 KiB with a 64 KiB match cache.

## 6. Unicode

v2 string predicates, NFKC normalization, and case folding are those of
CPython 3.11 (Unicode 14.0), the reference interpreter: code points that
Unicode 14 leaves unassigned are not normalized. `memrail-dsl` matches
CPython 3.11 on every code point. v3 uses the same normalization for tags and
event tokens.

Text is a sequence of Unicode scalar values. Hosts whose strings can hold
lone surrogates (Python, JavaScript, JSON `\ud800` escapes) replace each one
with U+FFFD before v3 sees it: the WebAssembly build's string conversion does
this for every input, and the API server does it for v3 evaluation contexts
(it rejects v3 triggers containing a lone surrogate). The v2 reference treats
lone surrogates as ordinary code points, so the server evaluates such v2
contexts and triggers with the reference in every engine mode.

## 7. Conformance

An implementation conforms to dialect *vN* if it passes `corpus/vN/*.jsonl`
except the cases listed in `corpus/vN/known-divergences.json`. Each line is:

```json
{"kind": "parse", "expr": "...", "result": {"ok": false, "error": "DSLValidationError", "message": "..."}}
{"kind": "eval", "expr": "...", "context": {...}, "result": {"ok": true, "value": true, "unknown": false}}
```

v2 contexts use the typed encoding and v3 contexts the plain encoding
documented in `crates/memrail-dsl/src/json.rs`.
