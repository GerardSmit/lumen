const a = Object.freeze({ x: 1 });
const b = Object.seal(Object.create(a));
const results = [delete a.missing, delete b.x, delete a.x, Reflect.deleteProperty(a, 'missing'), Reflect.deleteProperty(a, 'x')];
function strict(o, k) { 'use strict'; return delete o[k]; }
results.push(strict(a, 'missing'));
try { strict(a, 'x'); } catch (e) { results.push(e.name); }
console.log(results.join('|'));
