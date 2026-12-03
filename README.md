# memrail-dsl

The reference implementation of the [Memrail](https://docs.memrail.com) trigger
DSL: one Rust core, used by the Memrail API server, the Python SDK
(`memrail-dsl` on PyPI), and the TypeScript SDK (`@memrail/dsl` on npm, via
WebAssembly). Validate and evaluate triggers locally and get exactly the
answer the server would give.

```
state.customer.tier IN ['gold', 'platinum']
  AND tag.intent == 'refund'
  AND NOT event.agent.escalated.ticket WHERE ticket_id == '{{ticket.id}}' IN 'PT4H'
  AND COUNT event.customer.opened.ticket IN 'P7D' >= 3
```

## Why

Policy you cannot evaluate yourself is policy you have to trust. With the
evaluator open you can:

* **unit-test triggers** against fixture atoms and event logs, offline;
* **catch errors in CI** with the same parser the server uses, including
  positions and fix suggestions;
* **inspect dependencies** (atoms, events, windows, templates) for
  reachability analysis;
* **audit** exactly what a deployed rule means.

## Dialects

Each EMU has a `dsl_version`:

* **2** — the original language, preserved exactly (including its quirks) so
  existing EMUs keep their meaning. Default when absent. (v2 `MATCHES` is
  exact when the host supplies Python's `regex` engine, as the server does.)
* **3** — same syntax, corrected semantics: three-valued logic for missing
  inputs, strict types, exact decimals, consistent case rules, linear-time
  regexes, half-open windows, typed WHERE templates.

See [SPEC.md](SPEC.md) for the language and the full list of differences.

## Python

```bash
pip install memrail-dsl
```

```python
from datetime import datetime, timezone
import memrail_dsl

trigger = memrail_dsl.compile(
    "state.user.tier == 'gold' AND NOT event.agent.sent.email IN 'P1D'", version=3
)
ctx = memrail_dsl.Context(
    state={"user.tier": "gold", "user.id": "u-1"},
    events=[],
    current_time=datetime.now(timezone.utc),
    project_id="support",
    roles={"user": "u-1"},
)
outcome = trigger.evaluate(ctx)
outcome.value, outcome.unknown          # (True, False)
trigger.dependencies()                  # {'state_keys': ['user.tier'], 'events': [...], ...}

try:
    memrail_dsl.compile("state.user.tier = 'gold'", version=3)
except memrail_dsl.DslSyntaxError as e:
    print(e.position, e.suggestion)     # 16 Use '==' for equality
```

v2 `MATCHES` is defined by Python's `regex` module. For results identical to
the server, pass that engine: `trigger.evaluate(ctx, regex=search)` where
`search(pattern, text)` returns a bool (see `SPEC.md` §4). Without it, and in
the WebAssembly build, v2 `MATCHES` uses a built-in approximation.

## TypeScript / JavaScript

```bash
npm install @memrail/dsl
```

```ts
import { compile, validate } from '@memrail/dsl';

const trigger = compile("tag.intent IN ['billing', 'refund']", 3);
trigger.evaluate({ tags: { intent: 'Billing' }, now: new Date().toISOString() });
// { value: true, unknown: false, matchedEvents: [] }

validate("state.user.tier = 'gold'", 3);
// { ok: false, error: { kind: 'syntax', message: "Unexpected '='", position: 16, ... } }
```

Errors are `Error`s named `DslParseError` (with `detail: {kind, message,
position, suggestion, formatted, resourceLimit}`) or `DslEvalError` (with
`pythonClass` and `matchedEvents`, the events matched before the failure).
`resourceLimit` marks a v2 trigger that is valid but exceeds this
implementation's limits; the API server accepts it.

In browsers, import from `@memrail/dsl` with a bundler, or call the default
export `init()` first when loading the `web` build directly.

### Context (plain JSON)

```json
{
  "state": {"user.tier": "gold", "order.total": 120},
  "tags": {"intent": "billing"},
  "events": [{"subject": "user", "verb": "clicked", "object": "button",
              "ts": "2026-10-05T12:00:00Z", "attributes": {"k": "v"},
              "project_id": "support", "event_id": "e1",
              "anchor": {"subject": {"type": "user", "id": "u-1"}}}],
  "now": "2026-10-05T12:30:00Z",
  "project_id": "support",
  "resolved_project_ids": {"billing": "p-2"},
  "roles": {"user": "u-1"},
  "binding_rules": [{"subject": "user", "defaults_subject": "same", "defaults_object": "any", "priority": 10}]
}
```

Numbers that must stay exact can be sent as `{"$decimal": "19.99"}`.

## Rust

```rust
use memrail_dsl::{compile, Context, Version, value::Value};

let t = compile("state.user.tier IN ['gold']", Version::V3)?;
let mut ctx = Context::default();
ctx.state.insert("user.tier".into(), Value::str("gold"));
assert!(t.evaluate(&ctx)?.value);
```

## Conformance

`conformance/corpus/` is the language test suite, shared by every binding:

* `v2/recorded-*.jsonl` — cases recorded from the original server's test
  suites (parse acceptance, error class and exact message; evaluation
  outcome and matched events).
* `v3/spec.jsonl` — the executable v3 specification, one case per rule.
* `tools/differential.py` — a fuzzer that compares the original Python
  evaluator with this implementation (40k triggers / 100k evaluations per
  run, zero mismatches at release).

```bash
cargo test                       # Rust core, both corpora
(cd npm && npm test)             # WASM build, both corpora
```

## Releasing

Development happens in Memrail's server repository; this directory is
published to [github.com/cadenzai/memrail-dsl](https://github.com/cadenzai/memrail-dsl)
as one commit per release (`scripts/mirror.sh`), so the build scripts below
refer to files of the server repository.

`scripts/release.sh` builds the artifacts with `Dockerfile.validation`'s
`release-artifacts` stage (the same build the `wheels` 6ev validation runs):
amd64 manylinux2014 and musllinux_1_2 wheels, the sdist and the npm tarball,
each installed and checked on Debian and Alpine, plus a native wheel when run
on a Mac. It prints what would be uploaded and publishes to PyPI, npm and
crates.io only with `--publish` and the version typed back to confirm.
`--docker-host ssh://user@host` builds on a remote amd64 Docker engine.
After publishing, `scripts/mirror.sh` pushes the released tree and a
`v<version>` tag to the public repository.

## Repository layout

```
crates/memrail-dsl        core library (parser, evaluator, analyzer)
crates/memrail-dsl-py     PyO3 bindings -> memrail-dsl (PyPI)
crates/memrail-dsl-wasm   wasm-bindgen bindings -> @memrail/dsl (npm)
conformance/              corpus and tools
SPEC.md                   language specification
```

## License

Apache-2.0. See [LICENSE](LICENSE).
