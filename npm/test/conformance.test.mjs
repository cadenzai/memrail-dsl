// Runs the shared conformance corpus through the Node (WASM) build using the
// same Rust checker as `cargo test` (exported as __checkCase), so every case
// kind — parse, eval, and the v2 helper queries — is covered in WASM.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync, readdirSync } from 'node:fs';
import { createRequire } from 'node:module';

const require = createRequire(import.meta.url);
const dsl = require('../dist/node/memrail_dsl.js');
const corpus = new URL('../../conformance/corpus/', import.meta.url);

function lines(version) {
  const dir = new URL(`${version}/`, corpus);
  return readdirSync(dir)
    .filter((f) => f.endsWith('.jsonl'))
    .flatMap((f) => readFileSync(new URL(f, dir), 'utf8').split('\n').filter(Boolean));
}

function divergences(version) {
  try {
    return JSON.parse(readFileSync(new URL(`${version}/known-divergences.json`, corpus), 'utf8')).cases.map((c) => c.expr);
  } catch {
    return [];
  }
}

for (const [dir, version] of [['v2', 2], ['v3', 3]]) {
  test(`${dir} corpus (all case kinds)`, () => {
    const skip = new Set(divergences(dir));
    const failures = [];
    const kinds = {};
    for (const line of lines(dir)) {
      const c = JSON.parse(line);
      kinds[c.kind] = (kinds[c.kind] || 0) + 1;
      const problem = dsl.__checkCase(line, version);
      if (problem !== null && !skip.has(c.expr)) failures.push(problem);
    }
    assert.deepEqual(failures.slice(0, 20), [], `${failures.length} failures`);
    assert.ok(Object.keys(kinds).length >= 2);
  });
}

test('public API: validate(), dependencies(), evaluate()', () => {
  const bad = dsl.validate("state.user.tier = 'gold'", 3);
  assert.equal(bad.ok, false);
  assert.equal(bad.error.kind, 'syntax');
  assert.equal(bad.error.position, 16);
  assert.match(bad.error.suggestion, /==/);

  const t = dsl.compile(
    "state.order.total > 10 AND tag.intent == 'refund' AND event.p.user.paid.invoice WHERE uid == '{{user.id}}' IN 'P1D'",
    3,
  );
  const deps = t.dependencies();
  assert.deepEqual(deps.state_keys, ['order.total', 'user.id']);
  assert.deepEqual(deps.tag_kinds, ['intent']);
  assert.equal(deps.events[0].path, 'user.paid.invoice');
  assert.equal(deps.events[0].project, 'p');
  assert.equal(deps.events[0].window, 'P1D');
  assert.deepEqual(deps.events[0].template_keys, ['user.id']);
  assert.deepEqual(deps.comparisons[0], { source: 'state', key: 'order.total', operator: '>' });

  const out = dsl.compile("tag.intent IN ['billing']", 3).evaluate({ tags: { intent: ' BILLING ' }, now: '2026-10-05T12:00:00Z' });
  assert.deepEqual(out, { value: true, unknown: false, matchedEvents: [] });
  const unknown = dsl.compile("NOT state.a.b == 1", 3).evaluate({ now: '2026-10-05T12:00:00Z' });
  assert.deepEqual(unknown, { value: false, unknown: true, matchedEvents: [] });
});

test('rolesFromAtoms() mirrors the server', () => {
  assert.deepEqual(dsl.rolesFromAtoms({ 'user.id': 'u1', 'ticket.id': 7 }, []), { ticket: '7', user: 'u1' });
  const anchors = [{ anchor: { subject: { type: 'agent', id: 'a1' } } }, { anchor: { subject: { type: 'agent', id: 'a1' } } }];
  assert.deepEqual(dsl.rolesFromAtoms({}, anchors), { agent: 'a1' });
  const conflicting = [{ subject: { type: 'agent', id: 'a1' } }, { subject: { type: 'agent', id: 'a2' } }];
  assert.deepEqual(dsl.rolesFromAtoms({}, conflicting), {});
});

test('hostile input is rejected, never crashes', () => {
  for (const v of [2, 3]) {
    assert.throws(() => dsl.compile('('.repeat(10000) + 'state.a.b == 1' + ')'.repeat(10000), v), /nested too deeply/);
    assert.throws(() => dsl.compile(Array(2000).fill('state.a.b == 1').join(' AND '), v), /too many operators/);
    assert.throws(() => dsl.compile('x'.repeat(70000), v), /too long/);
    assert.ok(dsl.compile(Array(400).fill('state.a.b == 1').join(' AND '), v));
  }
  assert.throws(() => dsl.compile('NOT '.repeat(30000) + 'state.a.b', 3));
  // Random token soup: errors only, no aborts.
  const tokens = ['state.a.b', 'tag.x', 'event.a.b.c', 'COUNT', 'WHERE', 'IN', 'AND', 'OR', 'NOT', '==', '=', '(', ')', '[', ']',
    ',', "'PT1H'", "'x'", '5', '-', '+', 'MATCHES', "'(a'", 'state(', 'true', '{', '}'];
  let seed = 7;
  const rand = (n) => ((seed = (seed * 1103515245 + 12345) & 0x7fffffff) % n);
  for (let i = 0; i < 5000; i++) {
    const src = Array.from({ length: 1 + rand(12) }, () => tokens[rand(tokens.length)]).join(' ');
    for (const v of [2, 3]) {
      try {
        dsl.compile(src, v).evaluate({ now: '2026-10-05T12:00:00Z', state: { 'a.b': 1 } });
      } catch (e) {
        assert.ok(['DslParseError', 'DslEvalError'].includes(e.name), `${src}: ${e}`);
      }
    }
  }
});

test('runtime errors carry matched events; malformed context is rejected, not a trap', () => {
  const t = dsl.compile("event.a.b.c IN 'PT1H' AND state.a.b > 'bad'", 2);
  const ctx = {
    now: '2026-10-05T12:00:00Z',
    state: { 'a.b': 5 },
    events: [{ subject: 'a', verb: 'b', object: 'c', ts: '2026-10-05T11:59:00Z', event_id: 'e1' }],
  };
  assert.throws(() => t.evaluate(ctx), (e) => {
    assert.equal(e.name, 'DslEvalError');
    assert.equal(e.pythonClass, 'DSLValidationError');
    assert.deepEqual(e.matchedEvents, [0]);
    return true;
  });
  for (const now of ['😀😀😀', '2026-10-0😀T12:00:00Z', '2026-10-05T12:00:00.😀Z']) {
    try {
      dsl.compile('state.a.b == 1', 3).evaluate({ now, state: { 'a.b': 1 } });
    } catch (e) {
      assert.ok(!(e instanceof WebAssembly.RuntimeError), `${now}: ${e}`);
    }
  }
});
