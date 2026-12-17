const target = { a: 1, b: 2 };
const seen = [];
const p = new Proxy(target, {
  get(t, k, r) { seen.push('get ' + String(k)); return k in t ? Reflect.get(t, k, r) : 'default'; },
  set(t, k, v) { seen.push('set ' + k); t[k] = v * 2; return true; },
  has(t, k) { return k !== 'hidden' && k in t; },
  deleteProperty(t, k) { seen.push('delete ' + k); return delete t[k]; },
  ownKeys(t) { return Reflect.ownKeys(t).filter((k) => k !== 'b'); },
});
console.log(p.a, p.missing);
p.c = 5;
console.log(target.c, 'a' in p, 'hidden' in p);
delete p.a;
console.log(Object.keys(p).join(','), seen.join('; '));
const fn = new Proxy(function add(x, y) { return x + y; }, {
  apply(t, thisArg, args) { return t(...args) * 10; },
});
console.log(fn(1, 2));
const Cls = new Proxy(class Pt { constructor(x) { this.x = x; } }, {
  construct(t, args) { return new t(args[0] + 1); },
});
console.log(new Cls(1).x);
console.log(Reflect.has({ q: 1 }, 'q'), Reflect.ownKeys({ x: 1, y: 2 }).join(','));
console.log(Reflect.getPrototypeOf([]) === Array.prototype);
const o = {};
console.log(Reflect.defineProperty(o, 'k', { value: 7 }), o.k);
console.log(Reflect.apply(Math.max, null, [1, 9, 3]));
const frozen = Object.freeze({ z: 1 });
console.log(Reflect.set(frozen, 'z', 2), frozen.z, Object.isFrozen(frozen));
const sealed = Object.seal({ s: 1 });
sealed.s = 2;
console.log(Object.isSealed(sealed), sealed.s, Object.isExtensible(sealed), Object.isFrozen(sealed));
const { proxy, revoke } = Proxy.revocable({}, {});
revoke();
try { proxy.x; console.log('no throw'); } catch (e) { console.log(e instanceof TypeError); }
