"""Checks an installed memrail-dsl wheel on the current platform.

Usage: python wheel_check.py CORPUS_DIR

Smoke-tests the public API (compile, evaluate, errors, resource limits, exact
v2 numerics, panic safety), reports the installed wheel's platform tag, then
replays every corpus parse case (acceptance, error class and exact message).
Used by the `wheels` 6ev validation and by scripts/release.sh, so published
artifacts are the ones that passed it.
"""
import glob
import json
import os
import pathlib
import sys
import sysconfig
import unicodedata
from datetime import datetime, timezone
from decimal import Decimal
import memrail_dsl as m

site = sysconfig.get_paths()["purelib"]
tags = [l.split(":", 1)[1].strip() for f in glob.glob(os.path.join(site, "memrail_dsl-*.dist-info/WHEEL")) for l in open(f) if l.startswith("Tag:")]
now = datetime(2026, 10, 6, 12, tzinfo=timezone.utc)
t = m.compile("state.user.tier == 'gold' AND NOT event.agent.sent.email IN 'P1D'", version=3)
o = t.evaluate(m.Context(state={"user.tier": "gold"}, events=[], current_time=now, project_id="p"))
assert o.value and not o.unknown
try:
    m.compile("state.a.b = 1", version=3); raise SystemExit("accepted invalid v3")
except m.DslSyntaxError as e:
    assert e.position == 10, e.position
try:
    m.compile("(" * 101 + "state.a.b == 1" + ")" * 101, version=2); raise SystemExit("no limit")
except m.DslParseError as e:
    assert e.resource_limit
# v2 exact numerics through the binding: Decimal, big ints, float repr ties.
v2 = m.compile("state.a.b / 3 > 0.3333 AND state.c.d + 1 > 10000000000000000000000", version=2)
assert v2.evaluate(m.Context(state={"a.b": Decimal("1"), "c.d": 10**22}, current_time=now)).value
# Rust panics must surface as Python exceptions, never abort the process.
for src in ["", "(" * 5000, "state." * 3000, "'" * 9]:
    for v in (2, 3):
        try: m.compile(src, version=v)
        except Exception: pass
print(f"smoke ok  py{sys.version.split()[0]}  tag={','.join(tags)}  core_unicode={m.PY_UNICODE_VERSION} interp_unicode={unicodedata.unidata_version}")

root = pathlib.Path(sys.argv[1])
n = bad = 0
for version, d in ((2, "v2"), (3, "v3")):
    for f in sorted((root / d).glob("*.jsonl")):
        for line in f.read_text(encoding="utf-8").split("\n"):
            if not line:
                continue
            c = json.loads(line)
            if c.get("kind") != "parse" or c.get("entry", "parse_trigger_dsl") != "parse_trigger_dsl":
                continue
            try:
                m.compile(c["expr"], version=version); got = ("ok",)
            except m.DslParseError as e:
                if version == 2 and e.resource_limit:
                    continue  # documented: the server uses the reference
                got = ("err", e.python_class, str(e))
            r = c["result"]
            want_ok = r.get("ok")
            ok = (got[0] == "ok") == bool(want_ok) and (want_ok or (got[1] == r["error"] and (not r.get("message") or got[2] == r["message"])))
            n += 1
            if not ok:
                bad += 1
                if bad <= 5: print("MISMATCH", d, repr(c["expr"])[:80], got[:2], r.get("error"))
print(f"parse replay: {n} cases, {bad} mismatches")
sys.exit(1 if bad else 0)
