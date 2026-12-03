"""Differential fuzzer: the Python reference evaluator vs. the Rust core (v2).

Run from the API server root with the extension installed in the active venv:

    python dsl-core/conformance/tools/differential.py --cases 20000 --seed 1

Every generated trigger is parsed by both implementations (acceptance, error
class, and exact message must agree) and every accepted trigger is evaluated
against several random contexts (outcome, error class, and matched events
must agree). Disagreements are printed and, with ``--record PATH``, appended
to a corpus file as reference cases so they become permanent regressions.

The generator deliberately concentrates on the places where v2 semantics are
subtle: numeric-string coercion, bool/int/Decimal mixing, Unicode case and
digits, window boundaries, naive/aware datetimes, anchors and binding rules,
project scoping, WHERE templates, legacy functions, and malformed input.
"""

from __future__ import annotations

import argparse
import json
import random
import sys
from datetime import datetime, timedelta, timezone
from decimal import Decimal
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import regex as pyregex  # noqa: E402

import memrail_dsl  # noqa: E402
from record_corpus import encode_context, encode_value  # noqa: E402
from src.core import dsl  # noqa: E402
from src.core.context_builder import BindingContext, build_invocation_binding_context  # noqa: E402
from src.core.models import AnchorRole, BindingRule, EventAnchor, EventAtom, StateAtom  # noqa: E402

STATE_KEYS = ["user.tier", "user.id", "order.total", "order.count", "flag.on", "case.score", "user.email", "budget.limit"]
TAG_KINDS = ["intent", "priority", "Priority", "channel"]
SUBJECTS = ["user", "User", "agent", "order"]
VERBS = ["clicked", "sent", "placed", "Clicked"]
OBJECTS = ["button", "email", "order", "user"]
PROJECTS = ["p1", "p2", "billing"]
DURATIONS = ["PT1H", "PT30M", "P1D", "P7D", "PT0S", "P0D", "PT1.5S", "P1M", "P1Y", "PT", "P", "PT1H\n", "pt1h",
             "P1W2D", "P٥D", "PT90M", "P2W", "PT3600S", "P1DT2H", "P10000Y", "P" + "9" * 4301 + "D",
             "PT" + "1" * 4300 + "M"]
STR_POOL = ["gold", "Gold", " gold ", "GOLD", "5", "05", "5.0", "1e3", "1.5e3", "1_000", "+5", "-3", "true", "True",
            "no", "No", "0", "", "İ", "straße", "STRASSE", "٥", "abc@x.com", "u1", "b1", "nan", "inf", "1.",
            "\x1c5", "5\x1f", "5\x85", "\u20035", "1" * 4301, "1" * 4300, "NaN42"]
INT_POOL = [0, 1, -1, 5, 10, 10 ** 20, True, False, 3 * 10 ** 60 + 1, -(7 ** 90)]
FLOAT_POOL = [0.0, -0.0, 0.1, 5.0, 1e16, 1e-7, 2.5, 1.0, float("inf"), float("-inf"), float("nan"), -float("nan"),
              1791208085409804.25]
DEC_POOL = [Decimal("5.00"), Decimal("0.1"), Decimal("1E+3"), Decimal("-2.5"), Decimal("NaN"), Decimal("Infinity"),
            Decimal("-Infinity"), Decimal("0"), Decimal("sNaN"), Decimal("-sNaN7"), Decimal("NaN42"),
            Decimal("1" * 40 + ".5"), Decimal("2E-30")]
REGEXES = ["^g", "o.d$", "^[a-z]+$", "\\d+", "(?i)GOLD", "^$", "x|y"]


def q(s: str) -> str:
    return "'" + s.replace("\\", "\\\\").replace("'", "\\'") + "'"


class Gen:
    def __init__(self, rng: random.Random):
        self.r = rng

    def choice(self, xs):
        return self.r.choice(xs)

    # --- literals and values -------------------------------------------------
    def literal(self) -> str:
        k = self.r.random()
        if k < 0.45:
            return q(self.choice(STR_POOL))
        if k < 0.85:
            return self.choice(["5", "5.0", "0", "0.1", "10", "12345678901234567.5", "0.0000000000000000000001",
                                "٥", "1.", "100", "2.50", "99999999999999999999"])
        return self.choice(["true", "false"])

    def value(self):
        k = self.r.random()
        if k < 0.45:
            return self.choice(STR_POOL)
        if k < 0.7:
            return self.choice(INT_POOL)
        if k < 0.88:
            return self.choice(FLOAT_POOL)
        return self.choice(DEC_POOL)

    def key(self) -> str:
        return self.choice(STATE_KEYS + ["missing.key", "user.Tier"])

    def path(self, parts=3) -> str:
        p = [self.choice(SUBJECTS), self.choice(VERBS), self.choice(OBJECTS)]
        if parts == 4:
            p.insert(0, self.choice(PROJECTS + ["project"]))
        return ".".join(p)

    def where(self) -> str:
        conds = []
        for _ in range(self.r.randint(1, 2)):
            val = self.choice([q("123"), "123", q("{{user.id}}"), q("{{state.user.id}}"), q("u-{{user.id}}"),
                               q("{{missing.key}}"), q("x"), "1.0"])
            conds.append(f"{self.choice(['k', 'n', 'user_id'])} == {val}")
        return " WHERE " + " AND ".join(conds)

    def arith(self, depth=0) -> str:
        if depth > 1 or self.r.random() < 0.5:
            return self.choice([f"state.{self.key()}", self.literal()])
        op = self.choice(["+", "-", "*", "/"])
        return f"{self.arith(depth + 1)} {op} {self.arith(depth + 1)}"

    # --- predicates ----------------------------------------------------------
    def predicate(self) -> str:
        k = self.r.randrange(18)
        key = self.key()
        op = self.choice(["==", "!=", ">", ">=", "<", "<=", "="])
        if k == 0:
            return f"state.{key} {op} {self.literal()}"
        if k == 1:
            return f"state.{key} {op} state.{self.key()}"
        if k == 2:
            return f"tag.{self.choice(TAG_KINDS)} {self.choice(['==', '!='])} {self.literal()}"
        if k == 3:
            return f"state.{key}"
        if k == 4:
            return f"{self.choice(['state', 'tag'])}.{self.choice([key, self.choice(TAG_KINDS)])} EXISTS"
        if k == 5:
            items = ", ".join(self.literal() for _ in range(self.r.randint(0, 3)))
            return f"{self.choice(['state.' + key, 'tag.' + self.choice(TAG_KINDS)])} IN [{items}]"
        if k == 6:
            sop = self.choice(["STARTS_WITH", "ENDS_WITH", "CONTAINS", "MATCHES"])
            pat = self.choice(REGEXES) if sop == "MATCHES" else self.choice(STR_POOL)
            return f"state.{key} {sop} {q(pat)}"
        if k == 7:
            return f"state.{key} {self.choice(['+', '-', '*', '/'])} {self.arith()} {op} {self.arith()}"
        if k == 8:
            return f"state.{key} {op} {self.arith(1)} {self.choice(['+', '*', '/'])} {self.arith(1)}"
        if k == 9:
            w = self.where() if self.r.random() < 0.4 else ""
            return f"event.{self.path(self.choice([3, 3, 4]))}{w} IN {q(self.choice(DURATIONS))}"
        if k == 10:
            w = self.where() if self.r.random() < 0.4 else ""
            paren = self.r.random() < 0.5
            inner = f"event.{self.path()}{w} IN {q(self.choice(DURATIONS))}"
            inner = f"({inner})" if paren else f" {inner}"
            return f"COUNT{inner} {op} {self.choice(['0', '1', '2', '1.5'])}"
        if k == 11:
            return f"state({key}, {self.choice(['=', '!=', '>', '<=', '=='])}, {self.literal()})"
        if k == 12:
            return f"tag({self.choice(TAG_KINDS)}, {q(self.choice(STR_POOL))})"
        if k in (13, 14, 15):
            fn = self.choice(["recent_event", "count_events", "last_event_at"])
            args = [self.path(self.choice([3, 3, 4]))]
            if fn != "last_event_at":
                if self.r.random() < 0.3:
                    args.append("{" + f"k: {self.literal()}" + "}")
                args.append(q(self.choice(DURATIONS)))
            elif self.r.random() < 0.3:
                args.append("{" + f"k: {self.literal()}" + "}")
            if self.r.random() < 0.4:
                args.append(f"bind(subject={q(self.choice(['same', 'any']))}, object={q(self.choice(['same', 'any']))})")
            if self.r.random() < 0.2:
                args.append("scope='workspace'")
            return f"{fn}({', '.join(args)})"
        if k == 16:
            return f"state.{key} {op} ({self.arith(1)})"
        return f"NOT {self.predicate()}"

    def expr(self, depth=0) -> str:
        if depth >= 2 or self.r.random() < 0.45:
            return self.predicate()
        op = self.choice(["AND", "OR"])
        left = self.expr(depth + 1)
        right = self.expr(depth + 1)
        e = f"{left} {op} {right}"
        if self.r.random() < 0.3:
            e = f"({e})"
        if self.r.random() < 0.15:
            e = f"NOT ({e})"
        return e

    def mutate(self, s: str) -> str:
        chars = list(s)
        for _ in range(self.r.randint(1, 3)):
            k = self.r.randrange(4)
            pos = self.r.randrange(len(chars) + 1)
            if k == 0 and chars:
                del chars[min(pos, len(chars) - 1)]
            elif k == 1:
                chars.insert(pos, self.choice(list("()[]{}',.=!<>+-*/ _aZ9٥é&|\\\"\t") + ["AND", "or", "NOT"]))
            elif k == 2 and len(chars) > 1:
                i = min(pos, len(chars) - 2)
                chars[i], chars[i + 1] = chars[i + 1], chars[i]
            else:
                chars.insert(pos, " ")
        return "".join(chars)

    # --- contexts -------------------------------------------------------------
    def context(self, now: datetime):
        naive_now = self.r.random() < 0.15
        current = None if self.r.random() < 0.1 else (now.replace(tzinfo=None) if naive_now else now)
        state = {}
        for k in STATE_KEYS:
            if self.r.random() < 0.7:
                state[k] = self.value()
        if self.r.random() < 0.05:
            state["user.tier"] = None
        tags = {}
        for k in ["intent", "priority", "channel"]:
            if self.r.random() < 0.6:
                tags[k] = dsl.Evaluator(None).normalize_event_string(self.choice(STR_POOL)) if self.r.random() < 0.7 else self.choice(STR_POOL)
        events = []
        for i in range(self.r.randint(0, 6)):
            offset = self.choice([0, -1, -30 * 60, -3600, -3600 - 1, -86400, 5, -7 * 86400, -1800.5])
            if current is None:
                offset += 0.25
            ts = now + timedelta(seconds=offset)
            if self.r.random() < 0.1:
                ts = ts.replace(tzinfo=None)
            ev = {
                "subject": self.choice(SUBJECTS + [None]),
                "verb": self.choice(VERBS),
                "object": self.choice(OBJECTS),
                "ts": ts if self.r.random() < 0.95 else None,
                "attributes": self.choice([None, {}, {"k": "123"}, {"k": 123}, {"user_id": "u1", "k": True},
                                           {"n": 1}, {"k": "x"}, {"user_id": "u-u1"}, {"k": Decimal("sNaN")},
                                           {"k": Decimal("NaN")}, {"k": 123.0}]),
                "project_id": self.choice(["p1", "p1", "p2", None]),
                "project_slug": self.choice([None, "billing", "p2"]),
                "event_id": self.choice([f"e{i}", f"e{i}", None, ""]),
                "anchor": self.choice([{}, {"subject": {"type": "user", "id": "u1"}},
                                       {"object": {"type": "button", "id": "b1"}},
                                       {"subject": {"type": "user", "id": "u2"}, "object": {"type": "email", "id": "m1"}}]),
            }
            events.append(ev)
        binding = None
        if self.r.random() < 0.7:
            binding = BindingContext()
            for role, rid in (("user", "u1"), ("button", "b1"), ("email", "m1")):
                if self.r.random() < 0.4:
                    binding.set_role_id(role, rid)
        rules = []
        if self.r.random() < 0.3:
            for _ in range(self.r.randint(1, 2)):
                rules.append(BindingRule(
                    subject=self.choice([None, "user", "u*", "[a-u]*"]),
                    verb=self.choice([None, "clicked", "*"]),
                    object=self.choice([None, "button", "?mail"]),
                    project=self.choice([None, "billing"]),
                    defaults_subject=self.choice(["same", "any", "auto"]),
                    defaults_object=self.choice(["same", "any", "auto"]),
                    priority=self.r.randint(1, 20),
                ))
        resolved = self.choice([{}, {"billing": "p2"}, {"p2": "p1"}])
        return dict(state=state, tags=tags, events=events, current=current, project="p1",
                    resolved=resolved, binding=binding, rules=rules)


def python_regex(pattern: str, text: str) -> bool:
    try:
        return pyregex.search(pattern, text, timeout=dsl.MATCHES_TIMEOUT_SECONDS) is not None
    except TimeoutError as e:
        raise ValueError("MATCHES regex exceeded the 20 ms limit") from e
    except pyregex.error as e:
        raise ValueError(f"Invalid regex pattern: {pattern}: {e}")


def raw_key(value):
    """Comparable form of an expression's Python value (datetimes by instant)."""
    if isinstance(value, datetime):
        naive = value.tzinfo is None
        instant = value if naive else value.astimezone(timezone.utc).replace(tzinfo=None)
        return ("datetime", naive, instant.isoformat())
    if isinstance(value, (float, Decimal)):
        return (type(value).__name__, repr(value))
    return (type(value).__name__, value)


def reference_parse(expr):
    try:
        dsl.parse_trigger_dsl(expr)
        return ("ok",)
    except Exception as e:  # noqa: BLE001
        return ("err", type(e).__name__, str(e))


def rust_parse(expr):
    try:
        memrail_dsl.compile(expr, version=2)
        return ("ok",)
    except memrail_dsl.DslParseError as e:
        return ("err", e.python_class, str(e))


def reference_eval(expr, c, now):
    ctx = dsl.Context(state_atoms=c["state"], tag_atoms=c["tags"], events=c["events"], current_time=c["current"],
                      project_id=c["project"], resolved_project_ids=c["resolved"], binding_context=c["binding"],
                      team_binding_rules=c["rules"])
    ctx.checked_event_ids = set()
    try:
        result = dsl.evaluate_trigger_dsl(expr, ctx)
        return ("ok", bool(result), sorted(ctx.checked_event_ids), raw_key(result)), ctx
    except Exception as e:  # noqa: BLE001
        return ("err", type(e).__name__, sorted(ctx.checked_event_ids)), ctx


def rust_eval(trigger, c, now):
    ctx = memrail_dsl.Context(
        state=c["state"], tags=c["tags"], events=c["events"], current_time=c["current"], fallback_now=now,
        project_id=c["project"], resolved_project_ids=c["resolved"],
        roles=c["binding"].to_dict() if c["binding"] is not None else None, binding_rules=c["rules"])
    try:
        out = trigger.evaluate(ctx, regex=python_regex)
        ids = sorted({c["events"][i]["event_id"] for i in out.matched_events})
        return ("ok", out.value, ids, raw_key(out.raw))
    except memrail_dsl.DslEvalError as e:
        ids = sorted({c["events"][i]["event_id"] for i in getattr(e, "matched_events", [])})
        return ("err", e.python_class, ids)


def typed(v):
    return json.dumps(encode_value(v), sort_keys=True, default=str)


def compare_helpers(expr, trigger, current="p1"):
    """Reference vs Rust for the v2 helper queries; returns (mismatches, cases)."""
    out, cases = [], []
    ast = dsl.parse_trigger_dsl(expr)
    ref_patterns = dsl.extract_event_patterns_from_ast(ast)
    got_patterns = trigger.event_patterns()
    cases.append({"kind": "event_patterns", "expr": expr, "result": {"ok": True, "value": encode_value(ref_patterns)}})
    if typed(ref_patterns) != typed(got_patterns):
        out.append({"kind": "event_patterns", "expr": expr, "reference": ref_patterns, "rust": got_patterns})
    ref_projects = dsl.extract_required_projects_from_trigger(expr, current)
    got_projects = set(trigger.required_projects(current))
    cases.append({"kind": "required_projects", "expr": expr, "current": current,
                  "result": {"ok": True, "value": sorted(ref_projects)}})
    if ref_projects != got_projects:
        out.append({"kind": "required_projects", "expr": expr, "reference": sorted(ref_projects), "rust": sorted(got_projects)})
    ref_vars = dsl.extract_variables_from_trigger(expr)
    got_vars = trigger.variables()
    cases.append({"kind": "variables", "expr": expr, "result": {"ok": True, "value": ref_vars}})
    if ref_vars != got_vars:
        out.append({"kind": "variables", "expr": expr, "reference": ref_vars, "rust": got_vars})
    return out, cases, ref_patterns


def compare_canonicalize(g, pattern_pool):
    patterns = [dict(g.choice(pattern_pool)) for _ in range(g.r.randint(1, 6))] if pattern_pool else []
    for p in patterns:
        k = g.r.random()
        if k < 0.3:
            p["duration"] = g.choice(DURATIONS + ["", None, {"subject": "same"}])
        elif k < 0.4:
            p.pop("duration", None)
        elif k < 0.5:
            p["attributes"] = g.choice([None, {}, {"k": "v"}, {"k": 1}, {"k": 1.0}, {"k": True}])
    try:
        ref_value = dsl.canonicalize_event_patterns([dict(p) for p in patterns])
        ref, result = ("ok", typed(ref_value)), {"ok": True, "value": encode_value(ref_value)}
    except Exception as e:  # noqa: BLE001
        ref, result = ("err", type(e).__name__), {"ok": False, "error": type(e).__name__}
    try:
        got = ("ok", typed(memrail_dsl.canonicalize_event_patterns([dict(p) for p in patterns])))
    except memrail_dsl.DslEvalError as e:
        got = ("err", e.python_class)
    case = {"kind": "canonicalize", "input": encode_value(patterns), "result": result}
    return ([] if ref == got else [{"kind": "canonicalize", "input": patterns, "reference": ref, "rust": got}]), case


def compare_duration(g):
    text = g.choice(DURATIONS) if g.r.random() < 0.6 else g.mutate(g.choice(DURATIONS) or "P1D")
    try:
        ref = ("ok", repr(dsl.parse_iso8601_duration(text).total_seconds()))
    except Exception as e:  # noqa: BLE001
        ref = ("err", type(e).__name__)
    try:
        got = ("ok", repr(memrail_dsl.v2_duration_seconds(text)))
    except memrail_dsl.DslEvalError as e:
        got = ("err", e.python_class)
    result = {"ok": True, "value": ref[1]} if ref[0] == "ok" else {"ok": False, "error": ref[1]}
    case = {"kind": "duration", "input": text, "result": result}
    return ([] if ref == got else [{"kind": "duration", "input": text, "reference": ref, "rust": got}]), case


def compare_roles(g):
    atoms = []
    for _ in range(g.r.randint(0, 5)):
        if g.r.random() < 0.6:
            atoms.append(StateAtom(key=g.choice(["user.id", "user.tier", "ticket.id", "order.id", "user.profile.id"]),
                                   value=g.choice(["u1", "u2", 5, True, 1.5, "t9"])))
        else:
            role = lambda: AnchorRole(type=g.choice(["user", "ticket", "button"]), id=g.choice(["u1", "u2", "t9"]))  # noqa: E731
            anchor = EventAnchor(subject=role() if g.r.random() < 0.7 else None,
                                 object=role() if g.r.random() < 0.5 else None)
            atoms.append(EventAtom(subject="user", verb="clicked", object="button", ts=datetime(2026, 1, 1, tzinfo=timezone.utc), project_id="p1",
                                   anchor=anchor if (anchor.subject or anchor.object) else None))
    ref = {r: p["id"] for r, p in build_invocation_binding_context(atoms).to_dict().items() if "id" in p}
    state = [(a.key, a.value) for a in atoms if isinstance(a, StateAtom)]
    anchors = [a.anchor.model_dump(exclude_none=True) for a in atoms if isinstance(a, EventAtom) and a.anchor]
    got = memrail_dsl.roles_from_atoms(state, anchors)
    case = {"kind": "roles", "state": [[k, encode_value(v)] for k, v in state], "anchors": anchors,
            "result": {"ok": True, "value": ref}}
    return ([] if ref == got else [{"kind": "roles", "atoms": state, "anchors": anchors, "reference": ref, "rust": got}]), case


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--cases", type=int, default=5000)
    ap.add_argument("--contexts", type=int, default=4)
    ap.add_argument("--seed", type=int, default=0)
    ap.add_argument("--record", type=Path)
    ap.add_argument("--max-report", type=int, default=25)
    ap.add_argument("--emit-corpus", type=Path, help="write reference outcomes as corpus JSONL")
    args = ap.parse_args()
    import unicodedata

    if unicodedata.unidata_version != memrail_dsl.PY_UNICODE_VERSION:
        sys.exit(
            f"differential.py: this interpreter has Unicode {unicodedata.unidata_version}, the core reproduces "
            f"{memrail_dsl.PY_UNICODE_VERSION} (CPython 3.11); run it under Python 3.11"
        )

    rng = random.Random(args.seed)
    g = Gen(rng)
    now = datetime(2026, 10, 5, 12, 0, 0, tzinfo=timezone.utc)

    # The reference COUNT reads the wall clock when current_time is None; pin
    # it to the same instant the Rust side receives as fallback_now.
    class _FixedClock(datetime):
        @classmethod
        def now(cls, tz=None):
            return now if tz is not None else now.replace(tzinfo=None)

    dsl.datetime = _FixedClock
    parse_cases = eval_cases = accepted = fired = helper_cases = 0
    mismatches = []
    corpus = []
    pattern_pool = []
    for _ in range(args.cases):
        expr = g.expr()
        if rng.random() < 0.25:
            expr = g.mutate(expr)
        parse_cases += 1
        ref, got = reference_parse(expr), rust_parse(expr)
        corpus.append({"kind": "parse", "expr": expr,
                       "result": {"ok": True} if ref[0] == "ok" else {"ok": False, "error": ref[1], "message": ref[2]}})
        if ref != got:
            mismatches.append({"kind": "parse", "expr": expr, "reference": ref, "rust": got})
            continue
        if ref[0] != "ok":
            continue
        accepted += 1
        trigger = memrail_dsl.compile(expr, version=2)
        helper_mismatches, cases, patterns = compare_helpers(expr, trigger)
        mismatches.extend(helper_mismatches)
        corpus.extend(cases)
        pattern_pool.extend(patterns)
        helper_cases += len(cases)
        for compare in (lambda: compare_canonicalize(g, pattern_pool), lambda: compare_duration(g), lambda: compare_roles(g)):
            found, case = compare()
            mismatches.extend(found)
            corpus.append(case)
            helper_cases += 1
        for _ in range(args.contexts):
            c = g.context(now)
            eval_cases += 1
            (ref_e, ref_ctx), got_e = reference_eval(expr, c, now), rust_eval(trigger, c, now)
            if ref_e[0] == "ok" and ref_e[1]:
                fired += 1
            try:
                encoded = encode_context(ref_ctx)
                encoded["now_hint"] = encode_value(now)
                result = ({"ok": True, "value": ref_e[1]} if ref_e[0] == "ok" else {"ok": False, "error": ref_e[1]})
                entry = {"kind": "eval", "expr": expr, "context": encoded, "result": result}
                entry["checked_event_ids"] = sorted(str(x) for x in ref_e[2])
                corpus.append(entry)
            except Exception:  # noqa: BLE001 - unencodable contexts are compared, not emitted
                pass
            if ref_e != got_e:
                case = {"kind": "eval", "expr": expr, "reference": ref_e, "rust": got_e}
                try:
                    case["context"] = encode_context(ref_ctx)
                except Exception:  # noqa: BLE001
                    pass
                mismatches.append(case)

    print(f"parse cases {parse_cases} (accepted {accepted}), eval cases {eval_cases} (fired {fired}), "
          f"helper cases {helper_cases}, mismatches {len(mismatches)}")
    if args.emit_corpus:
        # Cases carrying 4300-digit values are kilobytes each; a few cover
        # those limits, so cap them to keep the checked-in corpus small.
        long_cases = 0
        with args.emit_corpus.open("w", encoding="utf-8", newline="") as fh:
            for case in corpus:
                line = json.dumps(case, ensure_ascii=False, sort_keys=True, default=str)
                if len(line) > 4000:
                    long_cases += 1
                    if long_cases > 40:
                        continue
                fh.write(line + "\n")
    for m in mismatches[: args.max_report]:
        print(json.dumps({k: v for k, v in m.items() if k != "context"}, ensure_ascii=False, default=str))
    if args.record and mismatches:
        with args.record.open("a", encoding="utf-8") as fh:
            for m in mismatches:
                fh.write(json.dumps(m, ensure_ascii=False, default=str) + "\n")
    sys.exit(1 if mismatches else 0)


if __name__ == "__main__":
    main()
