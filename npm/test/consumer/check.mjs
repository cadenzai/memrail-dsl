// Consumer check for the packed @memrail/dsl tarball (ESM named + default imports).
import { compile, validate } from '@memrail/dsl';
import dsl from '@memrail/dsl';
if (validate("tag.intent == 'billing'", 3).ok !== true) throw new Error('validate');
const o = compile("state.a.b > 1", 3).evaluate({ state: { 'a.b': 2 }, now: new Date().toISOString() });
if (!o.value || typeof dsl.compile !== 'function') throw new Error('esm');
console.log('esm ok', process.version);
