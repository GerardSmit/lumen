const out=[]; const log=(...a)=>out.push(a.map(String).join(' '));
class P { constructor(x) { this.x = x; } } class Q extends P {} class S2 extends Q {} function F() {} class A2 extends Array {} class E2 extends Error {}
let G = class { m() { return 1; } }; let H = function () {};
class Odd { static [Symbol.hasInstance](v) { return v === 5; } } class OddChild extends Odd {}
const all = [new P(1), new Q(2), new S2(3), {}, new F(), [], new A2(), new E2('m'), new Error('n'), new G(), new H(), 5, null, 'text', undefined, () => 1, Object.create(null), new Map()];
function count(f, n = 1800) { let k = 0; for (let i = 0; i < n; i++) if (f(all[i % all.length])) k += 1 + i % 7; return k; }
const tests = [v => v instanceof P, v => v instanceof Q, v => v instanceof S2, v => v instanceof F, v => v instanceof Array, v => v instanceof A2, v => v instanceof Error, v => v instanceof E2, v => v instanceof Object, v => v instanceof G, v => v instanceof H, v => v instanceof Odd, v => v instanceof OddChild, v => v instanceof Function, v => v instanceof Map];
const run = () => log(tests.map(t => count(t)).join());
run(); run(); run();
const oldG = G; G = P; run(); G = class extends P {}; all[0] = new G(9); run(); G = oldG; run();
G = 5; try { run(); } catch (e) { log(e.name); } G = oldG; run();
Object.setPrototypeOf(all[1], F.prototype); run(); Object.setPrototypeOf(Q, Odd); run(); Object.setPrototypeOf(Q, P); run();
F.prototype = { made: 1 }; run(); all[4] = new F(); run();
Object.defineProperty(P, Symbol.hasInstance, { value: v => v === null, configurable: true }); run(); delete P[Symbol.hasInstance]; run();
let made = class { constructor(v) { this.v = v; } get() { return this.v; } }; let make = v => new made(v).get();
function use(n) { let t = 0; for (let i = 0; i < n; i++) t += make(i); return t; }
log(use(3000)); made = class { get() { return 2; } }; log(use(3000)); make = v => -v; log(use(3000)); make = null; try { use(5); } catch (e) { log(e.name); }
let turn = v => v; function flip(n) { let t = 0; for (let i = 0; i < n; i++) { t += turn(i); if (i % 100 === 99) turn = i & 1 && i % 200 === 199 ? v => v : v => v * 2; } return t; } log(flip(3000), flip(3000));
const B = P.bind(null, 1); log(count(v => v instanceof B));
console.log(out.join('\n'));
