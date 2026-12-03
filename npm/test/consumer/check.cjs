// Consumer check for the packed @memrail/dsl tarball (CommonJS). Run from a
// project that installed the tarball; used by the 'wheels' 6ev validation.
const d = require('@memrail/dsl');
const v = d.validate("state.a.b = 1", 3);
if (v.ok || v.error.position !== 10) throw new Error('validate');
const t = d.compile("tag.intent IN ['billing', 'refund']", 3);
const o = t.evaluate({ tags: { intent: 'Billing' }, now: new Date().toISOString() });
if (!o.value) throw new Error('evaluate');
try { d.compile('('.repeat(101) + 'state.a.b == 1' + ')'.repeat(101), 2); throw new Error('limit'); }
catch (e) { if (e.name !== 'DslParseError' || !e.detail.resourceLimit) throw e; }
console.log('cjs ok', process.version);
