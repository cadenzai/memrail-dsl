"""Pytest plugin: run the server's DSL tests against the Rust core.

    PYTHONPATH=dsl-core/conformance/tools pytest -p rust_dsl_shim tests/unit ...

The public functions of ``src/core/dsl.py`` are replaced by ``memrail_dsl``
(v2) implementations, so the existing assertions exercise the Rust core:

* ``parse_trigger_dsl`` — acceptance and errors (class, message, position,
  suggestion) come from Rust. Accepted triggers still return the reference
  AST, because a few tests inspect AST shape; if the reference disagrees
  about acceptance the shim fails loudly.
* ``evaluate_trigger_dsl`` and root ``Evaluator.evaluate`` on parsed ASTs —
  evaluated by Rust (``MATCHES`` through Python ``regex``, as on the server),
  including ``checked_event_ids``; runtime errors are re-raised as the
  reference exception class with Rust's message.
* ``extract_event_patterns_from_ast``, ``extract_required_projects_from_trigger``,
  ``extract_variables_from_trigger``, ``canonicalize_event_patterns``,
  ``parse_iso8601_duration`` — served by Rust.
* ``build_invocation_binding_context`` — computed by both; role ids must agree.

Calls Rust cannot serve (hand-built AST nodes, direct calls to Evaluator
internals) fall back to the reference and are counted; the totals are printed
at the end of the run.
"""

from __future__ import annotations

import collections
from datetime import datetime, timedelta, timezone

import memrail_dsl
import pytest

STATS: collections.Counter = collections.Counter()

_EXCEPTIONS = {
    "ValueError": ValueError,
    "TypeError": TypeError,
    "AttributeError": AttributeError,
    "OverflowError": OverflowError,
    "RuntimeError": RuntimeError,
    "KeyError": KeyError,
}


def pytest_configure(config):
    import unicodedata

    if unicodedata.unidata_version != memrail_dsl.PY_UNICODE_VERSION:
        raise pytest.UsageError(
            f"rust_dsl_shim: this interpreter has Unicode {unicodedata.unidata_version}, the core reproduces "
            f"{memrail_dsl.PY_UNICODE_VERSION} (CPython 3.11); run the shim under Python 3.11"
        )
    from src.core import context_builder, dsl, dsl_engine

    originals = {}

    def patch(module, name, replacement):
        original = getattr(module, name)
        originals[original] = replacement
        setattr(module, name, replacement)
        return original

    def parse_error(err):
        cls = dsl.DSLSyntaxError if err.python_class == "DSLSyntaxError" else dsl.DSLValidationError
        return cls(err.message, err.position, err.expression, err.suggestion)

    def eval_error(err):
        if err.python_class == "DSLValidationError":
            return dsl.DSLValidationError(err.message)
        return _EXCEPTIONS.get(err.python_class, RuntimeError)(err.message)

    original_parse = dsl.parse_trigger_dsl
    original_evaluate_trigger = dsl.evaluate_trigger_dsl

    class LimitFallback(Exception):
        """The Rust core's size limits apply, or the input holds lone
        surrogates it cannot represent; the server uses the reference."""

    def compile_v2(expression):
        try:
            return memrail_dsl.compile(expression, version=2)
        except UnicodeError:
            STATS["unicode.reference_fallback"] += 1
            raise LimitFallback() from None
        except memrail_dsl.DslParseError as err:
            if getattr(err, "resource_limit", False):
                STATS["limit.reference_fallback"] += 1
                raise LimitFallback() from None
            STATS["parse.rust_rejected"] += 1
            raise parse_error(err) from None

    def shim_parse(expression):
        if not isinstance(expression, str):
            STATS["parse.reference_non_str"] += 1
            return original_parse(expression)
        try:
            compile_v2(expression)
        except LimitFallback:
            return original_parse(expression)
        STATS["parse.rust_accepted"] += 1
        try:
            ast = original_parse(expression)
        except Exception as exc:  # noqa: BLE001
            raise AssertionError(f"rust_dsl_shim: Rust accepted {expression!r}, reference raised {exc!r}") from exc
        try:
            object.__setattr__(ast, "_rust_source", expression)
        except Exception:  # noqa: BLE001
            pass
        return ast

    def reference_evaluate(expression, ctx):
        # The unshimmed reference end to end (its own parser and evaluator).
        evaluator = dsl.Evaluator(ctx)
        evaluator.evaluate = original_evaluate.__get__(evaluator)
        return original_evaluate(evaluator, original_parse(expression))

    def rust_evaluate(expression, ctx):
        try:
            trigger = compile_v2(expression)
        except LimitFallback:
            return reference_evaluate(expression, ctx)
        try:
            rust_ctx = memrail_dsl.Context(
                state=ctx.state_atoms,
                tags=ctx.tag_atoms,
                events=ctx.events,
                current_time=ctx.current_time,
                fallback_now=datetime.now(timezone.utc),
                project_id=ctx.project_id,
                resolved_project_ids=ctx.resolved_project_ids,
                roles=ctx.binding_context.to_dict() if ctx.binding_context is not None else None,
                binding_rules=ctx.team_binding_rules,
            )
        except UnicodeError:
            STATS["unicode.reference_fallback"] += 1
            return reference_evaluate(expression, ctx)
        checked = getattr(ctx, "checked_event_ids", None)

        def record(indices):
            if checked is not None:
                for index in indices:
                    event_id = ctx.events[index].get("event_id")
                    if event_id:
                        checked.add(event_id)

        try:
            outcome = trigger.evaluate(rust_ctx, regex=dsl_engine.python_regex_search)
        except memrail_dsl.DslEvalError as err:
            STATS["eval.rust_error"] += 1
            record(getattr(err, "matched_events", []))
            raise eval_error(err) from None
        record(outcome.matched_events)
        STATS["eval.rust"] += 1
        return outcome.raw

    def shim_evaluate_trigger(expression, context):
        return rust_evaluate(expression, context)

    original_evaluate = dsl.Evaluator.evaluate
    depth = {"n": 0}

    def shim_evaluator_evaluate(self, node):
        source = getattr(node, "_rust_source", None)
        if depth["n"] == 0 and source is not None:
            return rust_evaluate(source, self.context)
        STATS["eval.reference_fallback" if depth["n"] == 0 else "eval.reference_nested"] += 1
        # Nested ``self.evaluate`` calls bypass the shim so it adds no stack
        # depth: deep triggers must hit the reference's recursion limit
        # exactly where they do in production.
        depth["n"] += 1
        self.evaluate = original_evaluate.__get__(self)
        try:
            return original_evaluate(self, node)
        finally:
            del self.evaluate
            depth["n"] -= 1

    original_patterns = dsl.extract_event_patterns_from_ast

    def shim_patterns(node):
        source = getattr(node, "_rust_source", None)
        if source is None:
            STATS["event_patterns.reference_fallback"] += 1
            return original_patterns(node)
        try:
            trigger = compile_v2(source)
        except LimitFallback:
            return original_patterns(node)
        STATS["event_patterns.rust"] += 1
        return trigger.event_patterns()

    original_projects = dsl.extract_required_projects_from_trigger
    original_variables = dsl.extract_variables_from_trigger

    def shim_required_projects(expression, current_project_id):
        STATS["required_projects.rust"] += 1
        try:
            trigger = memrail_dsl.compile(expression, version=2)
        except memrail_dsl.DslParseError as err:
            if getattr(err, "resource_limit", False):
                return original_projects(expression, current_project_id)
            return {current_project_id}
        return set(trigger.required_projects(current_project_id))

    def shim_variables(expression):
        STATS["variables.rust"] += 1
        try:
            return compile_v2(expression).variables()
        except LimitFallback:
            return original_variables(expression)

    def shim_canonicalize(patterns):
        STATS["canonicalize.rust"] += 1
        try:
            return memrail_dsl.canonicalize_event_patterns(list(patterns))
        except memrail_dsl.DslEvalError as err:
            raise OverflowError(str(err)) from None

    original_duration = dsl.parse_iso8601_duration

    def shim_duration(duration_str):
        if not isinstance(duration_str, str):
            STATS["duration.reference_non_str"] += 1
            return original_duration(duration_str)
        STATS["duration.rust"] += 1
        try:
            seconds = memrail_dsl.v2_duration_seconds(duration_str)
        except memrail_dsl.DslEvalError as err:
            raise eval_error(err) from None
        return timedelta(seconds=seconds)

    original_roles = context_builder.build_invocation_binding_context

    def shim_roles(atoms):
        from src.core.models import EventAtom, StateAtom

        result = original_roles(atoms)
        state = [(a.key, a.value) for a in atoms if isinstance(a, StateAtom)]
        anchors = [a.anchor.model_dump(exclude_none=True) for a in atoms if isinstance(a, EventAtom) and a.anchor]
        expected = {r: p["id"] for r, p in result.to_dict().items() if "id" in p}
        try:
            got = memrail_dsl.roles_from_atoms(state, anchors)
        except UnicodeError:
            # Lone surrogates: not representable in Rust; the server derives
            # roles in Python regardless.
            STATS["unicode.reference_fallback"] += 1
            return result
        if got != expected:
            raise AssertionError(f"rust_dsl_shim: roles {got} != reference {expected}")
        STATS["roles.rust_checked"] += 1
        return result

    patch(dsl, "parse_trigger_dsl", shim_parse)
    patch(dsl, "evaluate_trigger_dsl", shim_evaluate_trigger)
    patch(dsl, "extract_event_patterns_from_ast", shim_patterns)
    patch(dsl, "extract_required_projects_from_trigger", shim_required_projects)
    patch(dsl, "extract_variables_from_trigger", shim_variables)
    patch(dsl, "canonicalize_event_patterns", shim_canonicalize)
    patch(dsl, "parse_iso8601_duration", shim_duration)
    patch(context_builder, "build_invocation_binding_context", shim_roles)
    dsl.Evaluator.evaluate = shim_evaluator_evaluate
    config._rust_dsl_shim = originals


def pytest_collection_finish(session):
    """Test modules bind the functions by name at import; repoint them."""
    import sys

    originals = getattr(session.config, "_rust_dsl_shim", {})
    for module in list(sys.modules.values()):
        for name, value in list(getattr(module, "__dict__", {}).items()):
            try:
                replacement = originals.get(value)
            except TypeError:
                continue
            if replacement is not None:
                setattr(module, name, replacement)


def pytest_terminal_summary(terminalreporter):
    if STATS:
        terminalreporter.write_sep("-", "rust_dsl_shim")
        for key in sorted(STATS):
            terminalreporter.write_line(f"{key:40s} {STATS[key]}")


def pytest_sessionfinish(session, exitstatus):
    import json
    import os

    out = os.environ.get("RUST_DSL_SHIM_STATS")
    if out:
        worker = os.environ.get("PYTEST_XDIST_WORKER", "main")
        with open(f"{out}.{worker}.json", "w") as handle:
            json.dump(dict(STATS), handle)
