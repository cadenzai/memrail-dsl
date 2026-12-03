"""Pytest plugin that records the v2 reference evaluator's behaviour as a corpus.

Run the server's DSL test suites with ``-p dsl-core.conformance.tools.record_corpus``
(or ``-p record_corpus`` with this directory on ``PYTHONPATH``) and set
``DSL_CORPUS_OUT`` to a directory. Every call to ``parse_trigger_dsl`` and every
root-level ``Evaluator.evaluate`` on an AST produced by the parser is captured
with its full input and outcome, so the Rust core can be held to the exact
behaviour of ``src/core/dsl.py``.

Values are encoded with explicit Python types because v2 semantics depend on
them (``True == 1``, ``'5' == 5`` after coercion, ``Decimal`` precision).
"""

from __future__ import annotations

import hashlib
import json
import os
import threading
from datetime import datetime, timezone
from decimal import Decimal

import pytest

_OUT_DIR = os.environ.get("DSL_CORPUS_OUT")
_local = threading.local()
_parse_cases: dict[str, dict] = {}
_eval_cases: dict[str, dict] = {}
_helper_cases: dict[str, dict] = {}


def _record_helper(case: dict) -> None:
    _helper_cases.setdefault(_key(case), case)
_STATS: dict[str, int] = {"root": 0, "no_source": 0}


def _tag_ast(ast, expression: str) -> None:
    try:
        object.__setattr__(ast, "_corpus_source", expression)
    except Exception:
        pass


class Unencodable(Exception):
    pass


def encode_value(value):
    """Encode a Python value with its exact type."""
    if value is None:
        return {"none": None}
    if isinstance(value, bool):
        return {"bool": value}
    if isinstance(value, int):
        return {"int": str(value)}
    if isinstance(value, float):
        return {"float": repr(value)}
    if isinstance(value, Decimal):
        return {"decimal": str(value)}
    if isinstance(value, str):
        return {"str": value}
    if isinstance(value, datetime):
        return {"datetime": value.isoformat()}
    if isinstance(value, dict):
        return {"dict": [[k, encode_value(v)] for k, v in value.items() if isinstance(k, str)]}
    if isinstance(value, (list, tuple)):
        return {"list": [encode_value(v) for v in value]}
    raise Unencodable(type(value).__name__)


def encode_context(ctx) -> dict:
    binding = ctx.binding_context
    if binding is None:
        encoded_binding = None
    elif hasattr(binding, "to_dict"):
        encoded_binding = {
            role: {prop: encode_value(val) for prop, val in props.items()}
            for role, props in binding.to_dict().items()
        }
    else:
        raise Unencodable("binding_context")

    rules = []
    for rule in ctx.team_binding_rules or []:
        dump = rule.model_dump() if hasattr(rule, "model_dump") else dict(rule)
        rules.append(
            {
                "project": dump.get("project"),
                "subject": dump.get("subject"),
                "verb": dump.get("verb"),
                "object": dump.get("object"),
                "defaults_subject": getattr(dump.get("defaults_subject"), "value", dump.get("defaults_subject")),
                "defaults_object": getattr(dump.get("defaults_object"), "value", dump.get("defaults_object")),
                "priority": dump.get("priority"),
            }
        )

    return {
        "state": {k: encode_value(v) for k, v in ctx.state_atoms.items()},
        "tags": {k: encode_value(v) for k, v in ctx.tag_atoms.items()},
        "events": [encode_value(e) for e in ctx.events],
        "current_time": encode_value(ctx.current_time),
        "project_id": encode_value(ctx.project_id),
        "resolved_project_ids": {k: encode_value(v) for k, v in (ctx.resolved_project_ids or {}).items()},
        "binding_context": encoded_binding,
        "team_binding_rules": rules,
        "tracks_checked_event_ids": hasattr(ctx, "checked_event_ids"),
        # COUNT falls back to the wall clock when current_time is None.
        "now_hint": encode_value(datetime.now(timezone.utc)) if ctx.current_time is None else None,
    }


def _key(case: dict) -> str:
    return hashlib.sha256(json.dumps(case, sort_keys=True).encode()).hexdigest()[:20]


def _error(exc: BaseException) -> dict:
    return {"ok": False, "error": type(exc).__name__, "message": str(exc)}


def pytest_configure(config):
    if not _OUT_DIR:
        return
    from src.core import dsl

    original_parse = dsl.parse_trigger_dsl
    original_parser_parse = dsl.Parser.parse
    original_evaluate = dsl.Evaluator.evaluate

    def recorded_parser_parse(self):
        try:
            ast = original_parser_parse(self)
        except Exception as exc:
            _record_parse(self.expression, _error(exc), stripped=True)
            raise
        _tag_ast(ast, self.expression)
        _record_parse(self.expression, {"ok": True}, stripped=True)
        return ast

    def recorded_parse(expression):
        try:
            ast = original_parse(expression)
        except Exception as exc:
            if isinstance(expression, str):
                _record_parse(expression, _error(exc), stripped=False)
            raise
        if isinstance(expression, str):
            _tag_ast(ast, expression)
            _record_parse(expression, {"ok": True}, stripped=False)
        return ast

    def recorded_evaluate(self, node):
        depth = getattr(_local, "depth", 0)
        if depth:
            _local.depth = depth + 1
            try:
                return original_evaluate(self, node)
            finally:
                _local.depth -= 1

        expression = getattr(node, "_corpus_source", None)
        _STATS["root"] += 1
        if expression is None:
            _STATS["no_source"] += 1
        try:
            encoded = encode_context(self.context) if expression is not None else None
        except Unencodable as exc:
            _STATS["unencodable:" + str(exc)] = _STATS.get("unencodable:" + str(exc), 0) + 1
            encoded = None
        before = set(getattr(self.context, "checked_event_ids", set()) or set())

        _local.depth = 1
        # Nested ``self.evaluate`` calls bypass this wrapper so recording adds
        # no stack depth: deep triggers must hit the reference's recursion
        # limit exactly where they do in production.
        self.evaluate = original_evaluate.__get__(self)
        try:
            result = original_evaluate(self, node)
        except Exception as exc:
            if encoded is not None:
                after = set(getattr(self.context, "checked_event_ids", set()) or set())
                _record_eval(
                    expression,
                    encoded,
                    _error(exc),
                    sorted(str(x) for x in after - before) if encoded["tracks_checked_event_ids"] else None,
                )
            raise
        finally:
            _local.depth = 0
            del self.evaluate

        if encoded is not None:
            after = set(getattr(self.context, "checked_event_ids", set()) or set())
            _record_eval(
                expression,
                encoded,
                {"ok": True, "value": bool(result)},
                sorted(str(x) for x in after - before) if encoded["tracks_checked_event_ids"] else None,
            )
        return result

    dsl.parse_trigger_dsl = recorded_parse
    dsl.Parser.parse = recorded_parser_parse
    dsl.Evaluator.evaluate = recorded_evaluate
    patches = {original_parse: recorded_parse}

    def wrap(module, name, record):
        original = getattr(module, name)

        def wrapper(*args, **kwargs):
            try:
                result = original(*args, **kwargs)
            except Exception as exc:
                try:
                    record(args, kwargs, None, exc)
                except Exception:
                    pass
                raise
            try:
                record(args, kwargs, result, None)
            except Exception:
                pass
            return result

        setattr(module, name, wrapper)
        patches[original] = wrapper

    def outcome(result, exc, encode):
        return _error(exc) if exc is not None else {"ok": True, "value": encode(result)}

    def rec_patterns(args, kwargs, result, exc):
        node = args[0] if args else kwargs.get("node")
        expression = getattr(node, "_corpus_source", None)
        if expression is not None:
            _record_helper({"kind": "event_patterns", "expr": expression, "result": outcome(result, exc, encode_value)})

    def rec_projects(args, kwargs, result, exc):
        expression, current = (list(args) + [kwargs.get("expression"), kwargs.get("current_project_id")])[:2]
        if isinstance(expression, str) and isinstance(current, str):
            _record_helper({"kind": "required_projects", "expr": expression, "current": current,
                            "result": outcome(result, exc, lambda r: sorted(r))})

    def rec_variables(args, kwargs, result, exc):
        expression = args[0] if args else kwargs.get("expression")
        if isinstance(expression, str):
            _record_helper({"kind": "variables", "expr": expression, "result": outcome(result, exc, lambda r: r)})

    def rec_canonicalize(args, kwargs, result, exc):
        patterns = args[0] if args else kwargs.get("patterns")
        _record_helper({"kind": "canonicalize", "input": encode_value(patterns),
                        "result": outcome(result, exc, encode_value)})

    def rec_duration(args, kwargs, result, exc):
        text = args[0] if args else kwargs.get("duration_str")
        if isinstance(text, str):
            _record_helper({"kind": "duration", "input": text,
                            "result": outcome(result, exc, lambda td: repr(td.total_seconds()))})

    def rec_roles(args, kwargs, result, exc):
        from src.core.models import EventAtom, StateAtom

        atoms = args[0] if args else kwargs.get("atoms")
        state, anchors = [], []
        for atom in atoms:
            if isinstance(atom, StateAtom):
                state.append([atom.key, encode_value(atom.value)])
            elif isinstance(atom, EventAtom) and atom.anchor:
                anchors.append(atom.anchor.model_dump(exclude_none=True))
        roles = {r: p["id"] for r, p in result.to_dict().items() if "id" in p} if exc is None else None
        _record_helper({"kind": "roles", "state": state, "anchors": anchors,
                        "result": {"ok": exc is None, "value": roles}})

    from src.core import context_builder

    wrap(dsl, "extract_event_patterns_from_ast", rec_patterns)
    wrap(dsl, "extract_required_projects_from_trigger", rec_projects)
    wrap(dsl, "extract_variables_from_trigger", rec_variables)
    wrap(dsl, "canonicalize_event_patterns", rec_canonicalize)
    wrap(dsl, "parse_iso8601_duration", rec_duration)
    wrap(context_builder, "build_invocation_binding_context", rec_roles)
    config._dsl_corpus_patch = patches


def pytest_collection_finish(session):
    """Test modules import parse_trigger_dsl by name after configure; repoint them."""
    patches = getattr(session.config, "_dsl_corpus_patch", None)
    if not patches:
        return
    import sys

    for module in list(sys.modules.values()):
        for name, value in list(getattr(module, "__dict__", {}).items()):
            try:
                replacement = patches.get(value)
            except TypeError:
                continue
            if replacement is not None:
                setattr(module, name, replacement)


def _record_parse(expression: str, outcome: dict, stripped: bool) -> None:
    # Parser(...) receives the already-stripped text; parse_trigger_dsl the raw.
    case = {"kind": "parse", "entry": "parser" if stripped else "parse_trigger_dsl", "expr": expression, "result": outcome}
    _parse_cases.setdefault(_key(case), case)


def _record_eval(expression: str, context: dict, outcome: dict, checked) -> None:
    case = {"kind": "eval", "expr": expression, "context": context, "result": outcome}
    if checked is not None:
        case["checked_event_ids"] = checked
    # The wall-clock hint must not defeat de-duplication.
    identity = dict(case, context={k: v for k, v in context.items() if k != "now_hint"})
    _eval_cases.setdefault(_key(identity), case)


def pytest_sessionfinish(session, exitstatus):
    if not _OUT_DIR:
        return
    os.makedirs(_OUT_DIR, exist_ok=True)
    worker = os.environ.get("PYTEST_XDIST_WORKER", "main")
    with open(os.path.join(_OUT_DIR, f"stats.{worker}.json"), "w") as handle:
        json.dump(_STATS, handle)
    for name, cases in (("parse", _parse_cases), ("eval", _eval_cases), ("helpers", _helper_cases)):
        path = os.path.join(_OUT_DIR, f"{name}.{worker}.jsonl")
        with open(path, "w", encoding="utf-8") as handle:
            for key in sorted(cases):
                handle.write(json.dumps(cases[key], ensure_ascii=False, sort_keys=True) + "\n")
