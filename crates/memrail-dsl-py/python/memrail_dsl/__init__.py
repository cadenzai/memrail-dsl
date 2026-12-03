"""Reference parser, evaluator, and analyzer for the Memrail trigger DSL.

    >>> import memrail_dsl
    >>> t = memrail_dsl.compile("state.user.tier IN ['gold']", version=3)
    >>> t.evaluate(memrail_dsl.Context(state={"user.tier": "gold"})).value
    True

Two dialects are available: ``version=2`` reproduces the original language
exactly (as deployed EMUs expect); ``version=3`` fixes its semantic quirks.
See https://docs.memrail.com for the language reference.
"""

from memrail_dsl._native import (
    PY_UNICODE_VERSION,
    Context,
    DslError,
    DslEvalError,
    DslParseError,
    DslSyntaxError,
    DslValidationError,
    Outcome,
    Trigger,
    __version__,
    canonicalize_event_patterns,
    compile,
    duration_seconds,
    normalize,
    roles_from_atoms,
    v2_duration_seconds,
)

__all__ = [
    "PY_UNICODE_VERSION",
    "Context",
    "DslError",
    "DslEvalError",
    "DslParseError",
    "DslSyntaxError",
    "DslValidationError",
    "Outcome",
    "Trigger",
    "__version__",
    "canonicalize_event_patterns",
    "compile",
    "duration_seconds",
    "normalize",
    "roles_from_atoms",
    "v2_duration_seconds",
]
