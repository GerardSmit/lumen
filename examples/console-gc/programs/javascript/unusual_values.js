// Each check holds what Node gives. Only a difference prints.
let checks = 0;
const check = (name, run, expected) => {
  let got;
  try { got = JSON.stringify(run()); } catch (e) { got = 'throws ' + e.name; }
  checks++;
  if (got !== expected) console.log(name + ': ' + got + ' instead of ' + expected);
};
const says = (name, run, message) => check(name, () => { try { run(); } catch (e) { return e.message; } }, JSON.stringify(message));
const TYPE = 'throws TypeError', RANGE = 'throws RangeError';

// Own keys of values that are no plain objects.
const tagged = function () {};
tagged.a = 1;
check('keys of text', () => Object.keys('ab'), '["0","1"]');
check('values of text', () => Object.values('ab'), '["a","b"]');
check('entries of text', () => Object.entries('ab'), '[["0","a"],["1","b"]]');
for (const v of [5, NaN, true]) {
  check('keys of ' + v, () => Object.keys(v), '[]');
  check('values of ' + v, () => Object.values(v), '[]');
  check('entries of ' + v, () => Object.entries(v), '[]');
  check('in ' + v, () => 'a' in v, TYPE);
  check('for in ' + v, () => { let n = 0; for (const k in v) n++; return n; }, '0');
  check('hasOwn ' + v, () => Object.hasOwn(v, 'length'), 'false');
}
for (const v of [null, undefined]) {
  check('keys of ' + v, () => Object.keys(v), TYPE);
  check('entries of ' + v, () => Object.entries(v), TYPE);
  check('hasOwn ' + v, () => Object.hasOwn(v, 'a'), TYPE);
}
check('keys of a function', () => Object.keys(tagged), '["a"]');
check('entries of a function', () => Object.entries(tagged), '[["a",1]]');
check('for in text', () => { const keys = []; for (const k in 'ab') keys.push(k); return keys; }, '["0","1"]');
check('names of text', () => Object.getOwnPropertyNames('ab'), '["0","1","length"]');
check('hasOwn text', () => ['length', 0, '1', 2, '01'].map((k) => Object.hasOwn('ab', k)), '[true,true,true,false,false]');
check('hasOwn array', () => ['length', 0, 1].map((k) => Object.hasOwn([4], k)), '[true,true,false]');
check('in text', () => 'a' in 'abc', TYPE);
check('in an array', () => [0 in [4], 1 in [4], 'length' in [4]], '[true,false,true]');

// What is iterable.
for (const [name, v] of [['object', {}], ['number', 5], ['function', () => 1], ['bool', true]]) {
  check('spread of a ' + name, () => [...v], TYPE);
  check('for of a ' + name, () => { for (const x of v); }, TYPE);
  check('pattern on a ' + name, () => { const [x] = v; return x; }, TYPE);
  check('Set of a ' + name, () => new Set(v).size, TYPE);
  check('Map of a ' + name, () => new Map(v).size, TYPE);
  check('fromEntries of a ' + name, () => Object.fromEntries(v), TYPE);
}
for (const v of [null, undefined]) {
  check('Set of ' + v, () => new Set(v).size, '0');
  check('Map of ' + v, () => new Map(v).size, '0');
}
check('Map of numbers', () => new Map([1]).size, TYPE);
check('Map of objects', () => new Map([{ 0: 'k', 1: 'v' }]).get('k'), '"v"');
check('Map of short entries', () => [...new Map([['k']])].length, '1');
check('fromEntries of numbers', () => Object.fromEntries([1, 2]), TYPE);
check('fromEntries of text', () => Object.fromEntries('ab'), TYPE);
check('fromEntries of empty text', () => Object.fromEntries(''), '{}');
check('fromEntries of a Map', () => Object.fromEntries(new Map([['a', 1]])), '{"a":1}');
check('spread of a text object', () => [...new String('ab')], '["a","b"]');
for (const v of [{}, 5, Infinity, false]) check('Array.from ' + v, () => Array.from(v), '[]');
check('Array.from a record', () => Array.from({ length: 2, 0: 'x' }, (x, i) => x + i), '["x0",null]');
check('Array.from null', () => Array.from(null), TYPE);
check('Set forEach', () => { let seen = ''; new Set([3, 4]).forEach((v, k, s) => { seen += v + ':' + k + ':' + s.size + ' '; }); return seen; }, '"3:3:2 4:4:2 "');

// Iterators taken by hand.
const steps = (it) => [it.next(), it.next(), it.next().done];
check('array iterator', () => steps([7, 8][Symbol.iterator]()), '[{"value":7,"done":false},{"value":8,"done":false},true]');
check('text iterator', () => steps('\u{1F600}x'[Symbol.iterator]()), '[{"value":"\u{1F600}","done":false},{"value":"x","done":false},true]');
check('Set iterator', () => steps(new Set([7, 8])[Symbol.iterator]()), '[{"value":7,"done":false},{"value":8,"done":false},true]');
check('Map iterator', () => new Map([['a', 1]])[Symbol.iterator]().next(), '{"value":["a",1],"done":false}');
check('typed iterator', () => steps(new Uint8Array([7, 8])[Symbol.iterator]()), '[{"value":7,"done":false},{"value":8,"done":false},true]');
check('typed values', () => new Uint8Array([7]).values().next(), '{"value":7,"done":false}');
check('typed keys', () => new Uint8Array([7]).keys().next(), '{"value":0,"done":false}');
check('typed entries', () => new Uint8Array([7]).entries().next(), '{"value":[0,7],"done":false}');
check('typed entries in a loop', () => { let sum = 0; for (const [i, v] of new Uint8Array([7, 8]).entries()) sum += i * v; return sum; }, '8');
check('iterator of an iterator', () => [...[7, 8].values()[Symbol.iterator]()], '[7,8]');
check('who has one', () => [[], '', new Map(), new Set(), new Uint8Array(1), 5, {}].map((v) => typeof v[Symbol.iterator]),
  '["function","function","function","function","function","undefined","undefined"]');

// Typed arrays made from, and written with, unusual values.
const bytes = (v) => Array.from(new Uint8Array(v));
check('view of null', () => bytes(null), '[]');
check('view of true', () => bytes(true), '[0]');
check('view of text', () => bytes('12px'), '[]');
check('view of a number in text', () => bytes(' 2 '), '[0,0]');
check('view of a fraction', () => bytes(1.5), '[0]');
check('view of a Set', () => bytes(new Set([1, 2])), '[1,2]');
check('view of a record', () => bytes({ length: 2, 0: 3 }), '[3,0]');
check('from a number', () => Array.from(Uint8Array.from(5)), '[]');
check('from true', () => Array.from(Uint8Array.from(true)), '[]');
check('from text', () => Array.from(Uint8Array.from('12')), '[1,2]');
check('from null', () => Uint8Array.from(null), TYPE);
check('fill from a list', () => Array.from(new Uint8Array(3).fill(1, [1])), '[0,1,1]');
check('fill from an object', () => Array.from(new Uint8Array(3).fill(1, {})), '[1,1,1]');
check('slice from a list', () => Array.from(new Uint8Array([1, 2, 3]).slice([2])), '[3]');
check('set at a list', () => { const a = new Uint8Array(4); a.set([7], [2]); return Array.from(a); }, '[0,0,7,0]');
check('set at an object', () => { const a = new Uint8Array(2); a.set([7], {}); return Array.from(a); }, '[7,0]');
check('set before the start', () => new Uint8Array(4).set([7], -1), RANGE);
check('set far away', () => new Uint8Array(4).set([7], Infinity), RANGE);

// Argument lists.
const count = function () { return arguments.length; };
check('apply null', () => count.apply(null, null), '0');
check('apply undefined', () => count.apply(null, undefined), '0');
check('apply a record', () => count.apply(null, { length: 2 }), '2');
check('apply arguments', () => (function () { return count.apply(null, arguments); })(1, 2, 3), '3');
check('apply text', () => count.apply(null, 'ab'), TYPE);
check('apply a number', () => count.apply(null, 5), TYPE);

// Sizes nothing can have.
check('endless view', () => new Uint8Array(Infinity), RANGE);
check('huge view', () => new Float64Array(1e15), RANGE);
check('negative view', () => new Uint8Array(-1), RANGE);
check('negative array', () => new Array(-1), RANGE);
check('fractional array', () => new Array(1.5), RANGE);
check('huge array', () => new Array(2 ** 32), RANGE);
check('endless record', () => Array.from({ length: Infinity }), RANGE);
check('endless text', () => 'a'.repeat(Infinity), RANGE);
check('endless empty text', () => ''.repeat(Infinity), RANGE);
check('empty text often', () => ''.repeat(2 ** 28), '""');
check('negative text', () => 'a'.repeat(-1), RANGE);
check('endless padding', () => 'a'.padStart(Infinity), RANGE);

// What an error says.
const nothing = undefined, empty = null;
says('read', () => nothing.x, "Cannot read properties of undefined (reading 'x')");
says('write', () => { empty.x = 1; }, "Cannot set properties of null (setting 'x')");
says('in', () => 'a' in 5, "Cannot use 'in' operator to search for 'a' in 5");
says('keys', () => Object.keys(null), 'Cannot convert undefined or null to object');
says('entry', () => Object.fromEntries([1]), 'Iterator value 1 is not an entry object');
says('map entry', () => new Map([1]), 'Iterator value 1 is not an entry object');
says('apply', () => count.apply(null, 5), 'CreateListFromArrayLike called on non-object');
says('array length', () => new Array(-1), 'Invalid array length');
says('view length', () => new Uint8Array(-1), 'Invalid typed array length: -1');
says('count', () => 'a'.repeat(Infinity), 'Invalid count value: Infinity');

console.log(checks + ' checks');
