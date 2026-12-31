//! The methods of numbers, symbols, BigInts, weak objects, Sets and `Atomics` that are declared with
//! `lumen_bind`: direct calls give and throw what ordinary ones do.

#[path = "support/tiers.rs"]
mod tiers;
use tiers::check;

#[test]
fn numbers() {
    check(
        "const log = [];
         const digits = { valueOf() { log.push('d'); return 2; } };
         const kind = f => { try { return String(f()); } catch (e) { return e.name; } };
         let r;
         for (let i = 0; i < 300; i++) {
             log.length = 0;
             r = [(123.456).toExponential(digits), (0).toExponential(), new Number(5).toExponential(1), Infinity.toExponential(200),
                 Number.isSafeInteger(9007199254740991), Number.isSafeInteger(9007199254740992), Number.isSafeInteger('1'), Number.isSafeInteger(),
                 kind(() => (1).toExponential(101)), kind(() => Number.prototype.toExponential.call('1', digits)), log.join('')];
         }
         r.push(Number.prototype.toExponential.length, Number.isSafeInteger.length, Number.isSafeInteger.name, Object.getOwnPropertyNames(Number.prototype).sort().join(' '));
         r.join()",
        "1.23e+2,0e+0,5.0e+0,Infinity,true,false,false,false,RangeError,TypeError,d,1,1,isSafeInteger,constructor toExponential toFixed toLocaleString toPrecision toString valueOf",
    );
}

#[test]
fn symbols() {
    check(
        "const log = [];
         const name = { toString() { log.push('s'); return 'shared'; } };
         const kind = f => { try { return String(f()); } catch (e) { return `${e.name}`; } };
         const get = Object.getOwnPropertyDescriptor(Symbol.prototype, 'description').get;
         const s = Symbol('it');
         let r;
         for (let i = 0; i < 300; i++) {
             log.length = 0;
             r = [s.toString(), s.valueOf() === s, Object(s).valueOf() === s, s.description, String(Symbol().description),
                 Symbol.for(name) === Symbol.for('shared'), Symbol.keyFor(Symbol.for(name)), String(Symbol.keyFor(s)), Symbol.for().description,
                 kind(() => Symbol.for(Symbol())), kind(() => Symbol.keyFor('a')), kind(() => Symbol.prototype.toString.call(1)),
                 kind(() => get.call({})), log.join('')];
         }
         r.push(Symbol.for.length, Symbol.for.name, Symbol.keyFor.length, Symbol.prototype.toString.length, get.name);
         r.join()",
        "Symbol(it),true,true,it,undefined,true,shared,undefined,undefined,TypeError,TypeError,TypeError,TypeError,ss,1,for,1,0,get description",
    );
}

#[test]
fn big_integers() {
    check(
        "const log = [];
         const n = (name, v) => ({ valueOf() { log.push(name); return v; } });
         const kind = f => { try { return String(f()); } catch (e) { return e.name; } };
         let r;
         for (let i = 0; i < 300; i++) {
             log.length = 0;
             r = [(255n).toString(), (255n).toString(n('r', 16)), Object(7n).valueOf(), BigInt.asIntN(8, 255n), BigInt.asUintN(n('b', 8), n('v', -1n)),
                 BigInt.asIntN(0, 5n), kind(() => (1n).toString(null)), kind(() => (1n).toString(37)), kind(() => BigInt.asIntN(-1, 1n)),
                 kind(() => BigInt.asUintN(8, 1)), kind(() => BigInt.prototype.valueOf.call(1)), log.join('')];
         }
         r.push(BigInt.prototype.toString.length, BigInt.asIntN.length, BigInt.asIntN.name, BigInt.asUintN.name);
         r.join()",
        "255,ff,7,-1,255,0,RangeError,RangeError,RangeError,TypeError,TypeError,rbv,0,2,asIntN,asUintN",
    );
}

#[test]
fn weak_references_and_registries() {
    check(
        "const kind = f => { try { return String(f()); } catch (e) { return e.name; } };
         const target = {}, token = {}, ref = new WeakRef(target), registry = new FinalizationRegistry(() => {});
         let r;
         for (let i = 0; i < 300; i++) {
             r = [ref.deref() === target, String(registry.register(target, 1, token)), registry.unregister(token), registry.unregister(token),
                 String(registry.register(target)), kind(() => registry.register(1)), kind(() => registry.register(target, target)),
                 kind(() => registry.register(target, 1, null)), kind(() => registry.unregister()), kind(() => registry.register(Symbol.for('x'))),
                 kind(() => WeakRef.prototype.deref.call({})), kind(() => FinalizationRegistry.prototype.unregister.call(ref, token))];
         }
         r.push(WeakRef.prototype.deref.length, FinalizationRegistry.prototype.register.length, FinalizationRegistry.prototype.unregister.length,
             FinalizationRegistry.prototype.register.name);
         r.join()",
        "true,undefined,true,false,undefined,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,0,2,1,register",
    );
}

#[test]
fn weak_collections() {
    check(
        "const kind = f => { try { return String(f()); } catch (e) { return e.name; } };
         const key = {}, other = {};
         let r;
         for (let i = 0; i < 300; i++) {
             const map = new WeakMap, set = new WeakSet;
             r = [map.set(key, 1) === map, map.get(key), map.getOrInsert(key, 2), map.getOrInsert(other, 3), map.delete(key), map.delete(key), map.delete(1),
                 set.add(key) === set, set.has(key), set.delete(key), set.has(key),
                 kind(() => map.set(1, 1)), kind(() => set.add('a')), kind(() => map.getOrInsert(1, 1)), kind(() => set.add()),
                 kind(() => WeakMap.prototype.set.call(set, key, 1)), kind(() => WeakSet.prototype.add.call(map, key)),
                 kind(() => WeakSet.prototype.delete.call(new Set, key))];
         }
         r.push(WeakMap.prototype.set.length, WeakSet.prototype.add.length, WeakMap.prototype.delete.length, WeakMap.prototype.getOrInsert.name);
         r.join()",
        "true,1,1,3,true,false,false,true,true,true,false,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,2,1,1,getOrInsert",
    );
}

#[test]
fn atomics_on_elements() {
    check(
        "const log = [];
         const n = (name, v) => ({ valueOf() { log.push(name); return v; } });
         const kind = f => { try { return String(f()); } catch (e) { return e.name; } };
         let r;
         for (let i = 0; i < 300; i++) {
             log.length = 0;
             const a = new Int8Array(4), b = new BigInt64Array(2);
             r = [Atomics.store(a, n('i', 1), n('v', 5.9)), Atomics.add(a, 1, 126), Atomics.load(a, 1), Atomics.sub(a, 1, 1), Atomics.and(a, 1, 6),
                 Atomics.or(a, 1, 9), Atomics.xor(a, 1, 3), Atomics.exchange(a, 1, 257), Atomics.compareExchange(a, 1, n('e', 257), n('w', -2)), a[1],
                 Atomics.store(a, 2, Infinity), a[2], 1 / Atomics.store(a, 2, -0), Atomics.store(a, 2, 1e300), a[2],
                 Atomics.store(b, 0, 1n << 70n) === 1n << 70n, b[0], Atomics.add(b, 1, -3n), Atomics.load(b, 1),
                 Atomics.isLockFree(4), Atomics.isLockFree(3), Atomics.isLockFree(n('l', 8.5)),
                 kind(() => Atomics.add(new Float64Array(1), n('never', 0), 1)), kind(() => Atomics.load(a, 4)), kind(() => Atomics.load(a, -1)),
                 kind(() => Atomics.load({}, 0)), kind(() => Atomics.add(b, 0, 1)), log.join('')];
         }
         r.push(Atomics.add.length, Atomics.load.length, Atomics.compareExchange.length, Atomics.isLockFree.length, Atomics.compareExchange.name);
         r.join()",
        "5,5,-125,-125,-126,2,11,8,1,-2,Infinity,0,Infinity,1e+300,0,true,0,0,-3,true,false,true,TypeError,RangeError,RangeError,TypeError,TypeError,ivewl,3,2,4,1,compareExchange",
    );
}

#[test]
fn atomics_when_the_conversion_takes_the_buffer() {
    check(
        "let r;
         for (let i = 0; i < 300; i++) {
             const a = new Int32Array(new ArrayBuffer(8));
             try { Atomics.store(a, 0, { valueOf() { a.buffer.transfer(); return 1; } }); r = 'stored'; } catch (e) { r = e.name; }
         }
         r",
        "TypeError",
    );
}

const OPERATIONS: &str = "const names = ['union', 'intersection', 'difference', 'symmetricDifference', 'isSubsetOf', 'isSupersetOf', 'isDisjointFrom'];
     const show = v => v instanceof Set ? [...v].join('') : String(v);";

#[test]
fn sets_with_sets() {
    check(
        &format!(
            "{OPERATIONS}
             const a = new Set([1, 2, 3]), b = new Set([3, 2]), c = new Set([4, 0, 5, 1]);
             let r;
             for (let i = 0; i < 300; i++) r = [a, b, c].map(other => names.map(name => show(a[name](other))).join(' '));
             r.push(names.map(name => `${{Set.prototype[name].name === name}}${{Set.prototype[name].length}}`).join(''));
             r.join()"
        ),
        "123 123   true true false,123 32 1 1 false true false,123405 1 23 23405 false false false,true1true1true1true1true1true1true1",
    );
}

#[test]
fn sets_with_set_like_objects() {
    check(
        &format!(
            "{OPERATIONS}
             const log = [];
             const like = {{
                 get size() {{ log.push('s'); return 2; }},
                 get has() {{ log.push('h'); return v => v === 2 || v === 9; }},
                 get keys() {{ log.push('k'); return () => [9, 2].values(); }},
             }};
             const a = new Set([1, 2, 3]);
             const kind = f => {{ try {{ return show(f()); }} catch (e) {{ return e.name; }} }};
             let r;
             for (let i = 0; i < 300; i++) {{
                 log.length = 0;
                 r = names.map(name => show(a[name](like)));
                 r.push(log.join(''), kind(() => a.union(1)), kind(() => a.union({{ size: NaN }})), kind(() => a.union({{ size: -1 }})),
                     kind(() => Set.prototype.union.call(new Map, like)), kind(() => a.union({{ size: 1, has() {{}}, keys: () => 1 }})));
             }}
             r.join()"
        ),
        "1239,2,13,139,false,false,false,shkshkshkshkshkshkshk,TypeError,TypeError,RangeError,TypeError,TypeError",
    );
}

/// A Set whose `has`, `size`, iteration or closing is not that of the language is asked as any set-like object.
#[test]
fn sets_that_are_changed() {
    check(
        "const a = new Set([1, 2, 3]);
         let r;
         for (let i = 0; i < 300; i++) {
             const own = new Set([1]);
             own.has = () => true;
             const sized = new Set([1]);
             Object.defineProperty(sized, 'size', { value: 10 });
             r = [[...a.intersection(own)].join(''), a.isSubsetOf(sized)];
         }
         let closed = 0;
         const iterators = Object.getPrototypeOf(new Set().values());
         const b = new Set([7]);
         for (let i = 0; i < 300; i++) a.isDisjointFrom(new Set([1]));
         iterators.return = () => (closed++, {});
         for (let i = 0; i < 300; i++) r[2] = a.isDisjointFrom(new Set([1])) + ' ' + a.isSupersetOf(b);
         delete iterators.return;
         const next = iterators.next;
         let steps = 0;
         iterators.next = function () { steps++; return next.call(this); };
         for (let i = 0; i < 300; i++) r[3] = [...a.union(b)].join('');
         iterators.next = next;
         r.push(closed, steps > 0);
         r.join()",
        "1,false,false false,1237,600,true",
    );
}

/// An iterator that is its own set-like object is stepped once for each value, also when a step needs script code.
#[test]
fn an_iterator_is_stepped_once() {
    check(
        "let r;
         for (let i = 0; i < 300; i++) {
             const list = [1, 2, 3];
             let reads = 0;
             Object.defineProperty(list, 1, { get() { reads++; return 5; } });
             const steps = list.values();
             steps.size = 3;
             steps.has = Math.abs;
             steps.keys = Array.prototype[Symbol.iterator].call([]).__proto__.__proto__[Symbol.iterator];
             r = [[...new Set([0]).union(steps)].join(''), reads];
         }
         r.join()",
        "0153,1",
    );
}
