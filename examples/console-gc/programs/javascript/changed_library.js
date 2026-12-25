const out = [], log = (...a) => out.push(a.join(' '));
// The namespaces are held by objects too, so nothing proves that they stay as they are.
const held = { number: Number, array: Array, object: Object };
const whole = (n) => { let c = 0; for (let i = 0; i < n; i++) if (Number.isInteger(i / 2)) c++; return c; };
const lists = (all) => { let c = 0; for (const x of all) if (Array.isArray(x)) c++; return c; };
const own = (o, n) => { let c = 0; for (let i = 0; i < n; i++) if (Object.hasOwn(o, 'k' + i)) c++; return c; };
log(whole(10), lists([1, [2], 'a', []]), own({ k1: 0, k3: 0 }, 5));
log(Number.isInteger('4'), Number.isInteger(), Number.isInteger(-0));
held.number.isInteger = (x) => x > 1;
log(whole(10));
{ let c = 0; for (let i = 0; i < 6; i++) { if (i === 3) held.array.isArray = () => true; if (Array.isArray(i)) c++; } log(c); }
delete held.number.isInteger;
try { whole(10); } catch (e) { log(e.name); }
console.log(out.join('\n'));
