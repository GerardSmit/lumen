// Functions with a receiver and arguments bound to them.
const t = (n, f) => { let r; try { r = JSON.stringify(f()); } catch (e) { r = 'throws ' + e.constructor.name + ' ' + e.message; } console.log(n + ': ' + r); };
const add = (a, b) => [a, b]; function plain(a, b) { return [a, b]; } function me(a) { return [this && this.k, a]; }
t('arrow', () => add.bind(null, 3)(4)); t('arrow this', () => add.bind({ k: 1 })(4, 5)); t('plain', () => plain.bind({ k: 1 }, 3)(4)); t('me', () => me.bind({ k: 1 }, 3)(4));
t('twice', () => me.bind({ k: 1 }).bind({ k: 2 }, 7)()); t('twice arrow', () => add.bind({ k: 1 }, 1).bind({ k: 2 }, 7)()); t('name', () => [add.bind(1).name, add.bind(1, 2).length]);
t('gen', () => [...(function* (a) { yield a; }).bind(null, 5)()]); t('class', () => { class P { constructor(a, b) { this.a = a; this.b = b; this.t = new.target === P; } } const B = P.bind(null, 1); const p = new B(2); return [p, p instanceof P, p instanceof B, new B(...[5])]; });

t('timers', () => ['a', 'b'].map(String.prototype.toUpperCase.call.bind(String.prototype.toUpperCase)));
t('reduce', () => [1, 5, 2].reduce(Math.max.bind(Math), 0)); t('has', () => { const has = Object.prototype.hasOwnProperty; return [has.call({ a: 1 }, 'a'), has.bind({ a: 1 })('b')]; });
t('via', () => { const o = { f: Math.max }; return [o.f(1, 2), o.f.call(o, 3, 4), o.f.apply(o, [3, 4]), Reflect.apply(o.f, o, [7, 8])]; });
t('max', () => Math.max.bind(Math)(1, 2)); t('max null', () => Math.max.bind(null, 7)(1, 2)); t('push', () => { const l = [1]; const p = l.push.bind(l); p(2, 3); return l; });
t('proto push', () => { const l = [1]; const p = Array.prototype.push.bind(l, 5); p(2); return l; }); t('slice', () => Array.prototype.slice.call([1, 2, 3], 1)); t('uncurry', () => Function.prototype.call.bind(Array.prototype.slice)([1, 2, 3], 1));
t('isArray', () => [[1], 2].map(Array.isArray.bind(Array))); t('json', () => JSON.stringify.bind(JSON)({ a: 1 })); t('parse', () => parseInt.bind(null)('12px'));
t('from', () => Array.from.bind(Array)('ab')); t('keys', () => Object.keys.bind(Object)({ a: 1 })); t('has', () => Object.prototype.hasOwnProperty.bind({ a: 1 })('a'));
t('call max', () => Math.max.call(Math, 1, 2)); t('apply max', () => Math.max.apply(Math, [1, 2])); t('of', () => Array.of.bind(Array)(1, 2)); t('fcc', () => String.fromCharCode.bind(String)(65));
t('text', () => 'abc'.toUpperCase.bind('abc')()); t('date', () => typeof Date.now.bind(Date)()); t('map get', () => { const m = new Map([[1, 2]]); return m.get.bind(m)(1); });
t('user', () => (function (a) { return [this.k, a]; }).bind({ k: 1 })(2)); const { log } = console; t('hook', () => [3, 1, 2].sort(Reflect.apply.bind(Reflect, (a, b) => a - b, null, [0, 0]) && ((a, b) => a - b)));
class P { constructor(a, b) { this.a = a; this.b = b; } static s(x) { return [this === P, x]; } static bind2() { return 2; } }
class Q extends P { static call(x) { return 'own ' + x; } }
t('length', () => [P.length, Q.length, P.name, Q.name]); t('typeof', () => [typeof P.bind, typeof P.call, typeof P.apply, typeof P.toString, typeof P.nothing]); t('own call', () => Q.call(1));
t('static bound', () => P.s.bind(P)(3)); t('bound static', () => P.s.call(Q, 3)); t('in', () => ['bind' in P, 'nothing' in P]); t('nothing', () => [P.nothing === undefined, P.map === undefined, P.push === undefined]);
t('instance', () => [new P(1).bind === undefined, new P(1).call === undefined, ({}).bind === undefined, [].bind === undefined]);
t('own', () => [P.hasOwnProperty('s'), P.hasOwnProperty('bind'), Object.keys(P)]);
