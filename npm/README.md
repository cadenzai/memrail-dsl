# @memrail/dsl

The [Memrail](https://docs.memrail.com) trigger DSL reference implementation,
compiled to WebAssembly: validate and evaluate EMU triggers locally with the
same parser and evaluator the Memrail server runs. One package for every OS
and CPU; Node 18+ and modern browsers.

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

Each EMU has a `dsl_version`: **2** (the original language, reproduced
exactly) or **3** (same syntax, corrected semantics). Pass it as the second
argument.

Errors are `Error`s named `DslParseError` (with `detail: {kind, message,
position, suggestion, formatted, resourceLimit}`) or `DslEvalError` (with
`pythonClass` and `matchedEvents`). `resourceLimit` marks a v2 trigger that is
valid but exceeds this implementation's size limits; the Memrail server
accepts it.

In browsers, import with a bundler, or call the default export `init()` first
when loading the `web` build directly. v2 `MATCHES` uses a built-in regex
engine here; the server's is Python's `regex` module (see SPEC.md §4).

`@memrail/sdk` uses this package, when installed, for `memrail emu-plan` /
`emu-apply` local validation.

Apache-2.0.
