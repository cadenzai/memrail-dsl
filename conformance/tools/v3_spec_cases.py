"""Generate conformance/corpus/v3/spec.jsonl — the executable v3 specification.

Each case names the SPEC.md rule it demonstrates. Contexts use the plain JSON
encoding (see `memrail_dsl::json::plain_context`).

    python dsl-core/conformance/tools/v3_spec_cases.py > dsl-core/conformance/corpus/v3/spec.jsonl
"""

import json

NOW = "2026-10-05T12:00:00Z"
CASES = []


def ev(expr, context, value, unknown=False, rule=""):
    ctx = {"now": NOW, "project_id": "p1"}
    ctx.update(context)
    CASES.append({"kind": "eval", "rule": rule, "expr": expr, "context": ctx,
                  "result": {"ok": True, "value": value, "unknown": unknown}})


def ok(expr, rule=""):
    CASES.append({"kind": "parse", "rule": rule, "expr": expr, "result": {"ok": True}})


def bad(expr, error="DSLSyntaxError", rule=""):
    CASES.append({"kind": "parse", "rule": rule, "expr": expr, "result": {"ok": False, "error": error}})


def event(subject="user", verb="clicked", obj="button", ts=NOW, **kw):
    e = {"subject": subject, "verb": verb, "object": obj, "ts": ts, "project_id": "p1", "event_id": "e"}
    e.update(kw)
    return e


S = {"state": {"user.tier": "gold", "order.total": 120, "order.rate": 0.1, "flag.on": True,
               "flag.off": False, "user.email": "Ann@Example.com", "user.code": "05", "user.id": "u1",
               "order.count": 3, "user.score": 2.5}}

# --- 3.1 Kleene logic: missing inputs are UNKNOWN -----------------------------
R = "kleene"
ev("state.user.tier == 'gold'", S, True, rule=R)
ev("state.missing.key == 'gold'", S, False, True, rule=R)
ev("state.missing.key != 'gold'", S, False, True, rule=R)
ev("NOT state.missing.key == 'gold'", S, False, True, rule=R)
ev("NOT (state.missing.key == 'gold')", S, False, True, rule=R)
ev("state.missing.key == 'gold' OR state.user.tier == 'gold'", S, True, rule=R)
ev("state.missing.key == 'gold' AND state.user.tier == 'silver'", S, False, rule=R)
ev("state.missing.key == 'gold' AND state.user.tier == 'gold'", S, False, True, rule=R)
ev("NOT NOT state.user.tier == 'gold'", S, True, rule=R)
ev("state.missing.key EXISTS", S, False, rule=R)
ev("NOT state.missing.key EXISTS", S, True, rule=R)
ev("state.user.tier EXISTS", S, True, rule=R)
ev("state.missing.key EXISTS AND state.missing.key == 'x'", S, False, rule=R)
ev("NOT state.missing.key EXISTS OR state.missing.key == 'x'", S, True, rule=R)

# --- 3.2 Types: no implicit string/number coercion ---------------------------
R = "types"
ev("state.user.code == 5", S, False, True, rule=R)
ev("state.user.code == '05'", S, True, rule=R)
ev("state.order.total == 120", S, True, rule=R)
ev("state.order.total == 120.0", S, True, rule=R)
ev("state.order.total == '120'", S, False, True, rule=R)
ev("state.flag.on == 1", S, False, True, rule=R)
ev("state.flag.on == true", S, True, rule=R)
ev("state.user.tier > 3", S, False, True, rule=R)
ev("state.flag.on > 0", S, False, True, rule=R)
bad("state.user.tier > 'a'", "DSLValidationError", rule=R)
bad("'a' == 1", "DSLValidationError", rule=R)
bad("state.flag.on < true", "DSLValidationError", rule=R)

# --- 3.3 Exact decimal numbers ---------------------------------------------
R = "numbers"
ev("state.order.rate == 0.1", S, True, rule=R)
ev("state.order.rate + 0.2 == 0.3", S, True, rule=R)
ev("0.1 + 0.2 == 0.3", {}, True, rule=R)
ev("100 / 3 * 3 == 100", S, False, rule=R)
ev("state.order.total / 3 * 3 == 120", S, True, rule=R)
ev("state.order.total / 0 > 1", S, False, True, rule=R)
ev("state.order.total - 200 < -50", S, True, rule=R)
ev("-state.order.total == -120", S, True, rule=R)
ev("(state.order.total + 30) / 2 == 75", S, True, rule=R)
ev("10 < state.order.total", S, True, rule=R)
ev("state.order.count * state.user.score == 7.5", S, True, rule=R)
ev("state.user.tier + 1 == 2", S, False, True, rule=R)
ok("state.order.total >= -1.5", rule=R)
bad("state.order.total >= 1.", rule=R)

# --- 3.4 Case: state exact, tags normalized -----------------------------------
R = "case"
T = {"state": {"user.tier": "Gold", "user.email": "Ann@Example.com"},
     "tags": {"Intent": "  BILLING ", "channel": "E-Mail"}}
ev("state.user.tier == 'gold'", T, False, rule=R)
ev("state.user.tier IN ['gold', 'silver']", T, False, rule=R)
ev("state.user.tier IN ['Gold']", T, True, rule=R)
ev("state.user.email ENDS_WITH '@example.com'", T, False, rule=R)
ev("state.user.email ENDS_WITH '@Example.com'", T, True, rule=R)
ev("tag.intent == 'billing'", T, True, rule=R)
ev("tag.Intent == 'Billing'", T, True, rule=R)
ev("tag.intent IN ['BILLING', 'refund']", T, True, rule=R)
ev("tag.channel STARTS_WITH 'E-'", T, True, rule=R)
ev("tag.channel MATCHES '^e-mail$'", T, True, rule=R)
ev("tag.missing == 'x'", T, False, True, rule=R)

# --- 3.5 Bare accessors are booleans -----------------------------------------
R = "truthy"
ev("state.flag.on", S, True, rule=R)
ev("state.flag.off", S, False, rule=R)
ev("NOT state.flag.off", S, True, rule=R)
ev("state.user.tier", S, False, True, rule=R)
ev("state.order.count", S, False, True, rule=R)
ev("state.missing.key", S, False, True, rule=R)
ev("NOT state.missing.key", S, False, True, rule=R)
ev("state.flag.on AND state.user.tier == 'gold'", S, True, rule=R)

# --- 3.6 IN lists -------------------------------------------------------------
R = "in"
ev("state.user.tier IN ['gold', 'platinum']", S, True, rule=R)
ev("state.user.tier IN []", S, False, rule=R)
ev("state.missing.key IN []", S, False, True, rule=R)
ev("state.order.total IN [100, 120]", S, True, rule=R)
ev("state.order.total IN [120.00]", S, True, rule=R)
ev("state.order.total IN ['120']", S, False, True, rule=R)
bad("state.user.tier IN ['gold', 1]", "DSLValidationError", rule=R)
bad("state.user.tier IN 'gold'", rule=R)

# --- 3.7 String operations and MATCHES -----------------------------------------
R = "strings"
ev("state.user.email CONTAINS '@'", S, True, rule=R)
ev("state.order.total STARTS_WITH '1'", S, False, True, rule=R)
ev("state.user.code MATCHES '^\\d+$'", S, True, rule=R)
ev("state.user.email MATCHES '(?i)^ann@'", S, True, rule=R)
ev("state.user.tier MATCHES '^(a|aa)+$'", S, False, rule=R)
bad("state.user.tier MATCHES '(?<=x)y'", "DSLValidationError", rule=R)
bad("state.user.tier MATCHES '(a'", "DSLValidationError", rule=R)
bad("state.user.tier MATCHES '(a)\\1'", "DSLValidationError", rule=R)

# --- 3.8 Events: half-open windows, scoping, binding ---------------------------
R = "events"
E = lambda *es, **kw: dict({"events": list(es)}, **kw)  # noqa: E731
ev("event.user.clicked.button IN 'PT1H'", E(event()), True, rule=R)
ev("event.user.clicked.button IN 'PT1H'", E(event(ts="2026-10-05T11:00:00Z")), False, rule=R)
ev("event.user.clicked.button IN 'PT1H'", E(event(ts="2026-10-05T11:00:00.000001Z")), True, rule=R)
ev("event.user.clicked.button IN 'PT1H'", E(event(ts="2026-10-05T12:00:00.000001Z")), False, rule=R)
ev("event.User.Clicked.Button IN 'PT1H'", E(event()), True, rule=R)
ev("event.user.clicked.button IN 'PT1H'", E(event(project_id="p2")), False, rule=R)
ev("event.p2.user.clicked.button IN 'PT1H'", E(event(project_id="p2")), True, rule=R)
ev("event.billing.user.clicked.button IN 'PT1H'", E(event(project_id="p9", project_slug="billing")), True, rule=R)
ev("event.billing.user.clicked.button IN 'PT1H'",
   E(event(project_id="p9", project_slug="billing"), resolved_project_ids={"billing": "p7"}), False, rule=R)
ev("NOT event.user.clicked.button IN 'PT1H'", E(), True, rule=R)
ev("event.user.clicked.button IN 'PT1H'",
   E(event(anchor={"subject": {"type": "user", "id": "u2"}}), roles={"user": "u1"}), False, rule=R)
ev("event.user.clicked.button IN 'PT1H'",
   E(event(anchor={"subject": {"type": "user", "id": "u1"}}), roles={"user": "u1"}), True, rule=R)
ev("event.user.clicked.button IN 'PT1H'",
   E(event(anchor={"object": {"type": "button", "id": "b1"}}), roles={"button": "b1", "user": "u9"}), True, rule=R)
ev("NOT event.user.clicked.button IN 'PT1H'",
   E(event(), binding_rules=[{"subject": "user", "defaults_subject": "same", "defaults_object": "any", "priority": 1}],
     roles={}), False, True, rule=R)

# --- 3.9 COUNT ---------------------------------------------------------------
R = "count"
three = [event(event_id=f"e{i}", ts=f"2026-10-05T11:{30 + i}:00Z") for i in range(3)]
ev("COUNT event.user.clicked.button IN 'PT1H' >= 3", E(*three), True, rule=R)
ev("COUNT(event.user.clicked.button IN 'PT1H') == 3", E(*three), True, rule=R)
ev("COUNT event.user.clicked.button IN 'PT1H' == 0", E(), True, rule=R)
ev("COUNT event.user.clicked.button IN 'PT29M' == 1", E(*three), True, rule=R)
ev("COUNT event.p1.user.clicked.button IN 'PT1H' == 3", E(*three), True, rule=R)
ev("COUNT event.user.clicked.button IN 'PT1H' == 1",
   E(*[event(event_id=f"e{i}", anchor={"subject": {"type": "user", "id": f"u{i}"}}) for i in range(3)],
     roles={"user": "u1"}), True, rule=R)
bad("COUNT event.user.clicked.button IN 'PT1H' = 3", rule=R)
bad("COUNT event.user.clicked.button IN 'PT1H' >= 'x'", "DSLValidationError", rule=R)

# --- 3.10 WHERE -------------------------------------------------------------
R = "where"
ev("event.user.clicked.button WHERE n == 5 IN 'PT1H'", E(event(attributes={"n": 5})), True, rule=R)
ev("event.user.clicked.button WHERE n == 5 IN 'PT1H'", E(event(attributes={"n": "5"})), False, rule=R)
ev("event.user.clicked.button WHERE n == '5' IN 'PT1H'", E(event(attributes={"n": "5"})), True, rule=R)
ev("event.user.clicked.button WHERE ok == true IN 'PT1H'", E(event(attributes={"ok": True})), True, rule=R)
ev("event.user.clicked.button WHERE uid == '{{user.id}}' IN 'PT1H'",
   dict(E(event(attributes={"uid": "u1"}, anchor={"subject": {"type": "user", "id": "u1"}})), state={"user.id": "u1"}),
   True, rule=R)
# Without explicit roles, `user.id` binds the subject role (AUTO), so an
# unanchored event does not match.
ev("event.user.clicked.button IN 'PT1H'", dict(E(event()), state={"user.id": "u1"}), False, rule="events")
ev("event.user.clicked.button WHERE n == '{{order.count}}' IN 'PT1H'",
   dict(E(event(attributes={"n": 3})), state={"order.count": 3}), True, rule=R)
ev("event.user.clicked.button WHERE ref == 'o-{{order.count}}' IN 'PT1H'",
   dict(E(event(attributes={"ref": "o-3"})), state={"order.count": 3}), True, rule=R)
ev("NOT event.user.clicked.button WHERE uid == '{{user.id}}' IN 'PT1H'", E(event()), False, True, rule=R)
ev("event.user.clicked.button WHERE a == 1 AND b == 'x' IN 'PT1H'", E(event(attributes={"a": 1, "b": "x"})), True, rule=R)
bad("event.user.clicked.button WHERE a == 1 AND a == 2 IN 'PT1H'", "DSLValidationError", rule=R)
bad("event.user.clicked.button WHERE a == '{{Bad Key}}' IN 'PT1H'", "DSLValidationError", rule=R)

# --- 3.11 Durations -----------------------------------------------------------
R = "durations"
for d in ["PT1H", "P7D", "PT1.5S", "P1W", "P1DT2H", "PT0.000001S", "P1Y2M"]:
    ok(f"event.a.b.c IN '{d}'", rule=R)
for d in ["PT0S", "P0D", "PT", "P", "pt1h", "PT1H\n", "PT1.5H", "PT0.0000001S", "P٥D", "1H"]:
    bad(f"event.a.b.c IN '{d}'", "DSLValidationError", rule=R)

# --- 3.12 Syntax ---------------------------------------------------------------
R = "syntax"
ok("state.user.tier == 'gold' AND (tag.intent == 'billing' OR NOT state.flag.on)", rule=R)
ok("state.a.b == 'it\\'s'", rule=R)
bad("state.user.tier = 'gold'", rule=R)
bad("state.user.tier == \"gold\"", rule=R)
bad("state.user.tier == 'gold' and state.flag.on", rule=R)
bad("state.user.tier == 'gold' && state.flag.on", rule=R)
bad("state(user.tier, =, 'gold')", "DSLValidationError", rule=R)
bad("recent_event(user.clicked.button, 'PT1H')", "DSLValidationError", rule=R)
bad("state.User.tier == 'gold'", "DSLValidationError", rule=R)
bad("state.tier == 'gold'", "DSLValidationError", rule=R)
bad("event.a.b IN 'PT1H'", "DSLValidationError", rule=R)
bad("event.a.b.c.d.e IN 'PT1H'", "DSLValidationError", rule=R)
bad("", rule=R)
bad("state.user.tier == 'gold' state.flag.on", rule=R)
bad("stäte.user.tier == 1", rule=R)
# Later segments may begin with a digit (tag kinds, event tokens, project
# slugs); event segments may contain '-' but not start with it.
ok("tag.2fa == 'on'", rule=R)
bad("state.user.2fa_enabled == true", "DSLValidationError", rule=R)  # state keys follow the state atom key pattern
ok("event.2024-returns.user.clicked.button IN 'PT1H'", rule=R)
bad("event.-a.b.c IN 'PT1H'", rule=R)
bad("event.a.-b.c IN 'PT1H'", rule=R)

for c in CASES:
    print(json.dumps(c, ensure_ascii=False, sort_keys=True))
