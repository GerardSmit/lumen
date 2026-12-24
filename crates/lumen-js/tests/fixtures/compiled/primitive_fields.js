// fields, order and type names of values that are no objects, in code that saw other kinds first
const vals = [1, -0, NaN, 2.5, 'a', '', 'é', 'x€y', '\u{1F600}', '\ud83d', 'zz'.repeat(40), 'ü'.repeat(300), true, false, null, undefined, Symbol('s'), 10n, { a: 1, next: 5 }, [1, 2], function f(a, b) {}, { length: 'own' }];
Number.prototype.num = 'N'; String.prototype.str = 'S'; Boolean.prototype.boo = 'B'; Object.prototype.all = 'O';
Object.defineProperty(Number.prototype, 'getter', { get() { return typeof this + String(this); }, configurable: true });
Object.defineProperty(String.prototype, 'strict', { get() { 'use strict'; return typeof this; }, configurable: true });
const show = v => typeof v === 'symbol' ? 'sym' : typeof v === 'bigint' ? v + 'n' : typeof v === 'function' ? 'fn' : v === null ? 'null' : Array.isArray(v) ? 'list' + v.length : typeof v === 'object' ? 'obj' : Object.is(v, -0) ? '-0' : typeof v + ':' + escape(v);
const reads = {
  length: v => v.length, num: v => v.num, str: v => v.str, boo: v => v.boo, all: v => v.all, next: v => v.next, getter: v => v.getter, strict: v => v.strict, constructor: v => v.constructor === undefined, zero: v => v[0], toString: v => typeof v.toString, description: v => v.description,
  kind: v => typeof v, kindLength: v => (typeof v).length, neg: v => typeof v === 'object',
};
const orders = { lt: (a, b) => a < b, le: (a, b) => a <= b, gt: (a, b) => a > b, ge: (a, b) => a >= b, iflt: (a, b) => { if (a < b) return 1; return 0; }, ifge: (a, b) => a >= b ? 'y' : 'n', notlt: (a, b) => !(a < b) ? 'n' : 'y' };
function all(round) {
  let h = 0; const out = [];
  for (const [name, f] of Object.entries(reads)) for (const v of vals) { let r; try { r = show(f(v)); } catch (e) { r = e.name; } out.push(name + ' ' + show(v).slice(0, 12) + ' ' + r); }
  for (const [name, f] of Object.entries(orders)) for (const a of vals) for (const b of vals) { let r; try { r = String(f(a, b)); } catch (e) { r = e.name; } out.push(r); }
  const text = out.join('\n'); for (let i = 0; i < text.length; i++) h = (h * 31 + text.charCodeAt(i)) | 0;
  if (round === 0) console.log(out.slice(0, Object.keys(reads).length * vals.length).join('\n'));
  return h;
}
let last = 0; for (let k = 0; k < 300; k++) { if (k === 150) { delete Number.prototype.num; String.prototype.next = 'later'; } if (k === 200) Object.defineProperty(Object.prototype, 'str', { value: 'low', configurable: true }), delete String.prototype.str; const h = all(k); if (h !== last) { console.log(k + ' ' + h); last = h; } }
