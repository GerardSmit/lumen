//! The methods of arrays, and `TypedArray.prototype.set`, that are declared with `lumen_bind`: packed arrays are
//! handled whole, everything else step by step.

#[path = "support/tiers.rs"]
mod tiers;

/// Runs `body` again and again, so that compiled code calls the methods too, and compares its last value.
/// `show` lists the elements of an array-like, `_` for a hole.
fn check(body: &str, expected: &str) {
    let source = format!(
        "const show = a => {{ const out = []; for (let k = 0; k < a.length; k++) out.push(k in a ? String(a[k]) : '_'); return out.join(); }};
         const kind = f => {{ try {{ f(); return 'none'; }} catch (e) {{ return e.name; }} }};
         const A = Array.prototype;
         let r;
         for (let i = 0; i < 300; i++) {{ {body} }}
         r.join(';')"
    );
    tiers::check(&source, expected);
}

#[test]
fn packed_arrays_are_reordered_and_filled() {
    check(
        "const a = [1, 2, 3];
         r = [
             a.reverse() === a, show(a), show([1, 2, 3, 4].reverse()), show([].reverse()), show([1].reverse()),
             show(new Array(3).fill(0)), show([1, 2, 3, 4].fill('x', 1, -1)), show([1, 2, 3, 4].fill(7, -2)), show([1, 2, 3, 4].fill(5, 1, undefined)),
             show([1, 2, 3, 4, 5].copyWithin(0, 3)), show([1, 2, 3, 4, 5].copyWithin(1, 0)), show([1, 2, 3, 4, 5].copyWithin(0, 1, undefined)),
             show([1, 2, 3, 4, 5].copyWithin(-2, 0, 2)),
         ];",
        "true;3,2,1;4,3,2,1;;1;0,0,0;1,x,x,4;1,2,7,7;1,5,5,5;4,5,3,4,5;1,1,2,3,4;2,3,4,5,5;1,2,3,1,2",
    );
}

#[test]
fn packed_arrays_are_searched_and_copied() {
    check(
        "const a = [1, 2, 3, 2, 1];
         const b = [1, 2, 3, 4];
         r = [
             a.lastIndexOf(2), a.lastIndexOf(2, 2), a.lastIndexOf(2, -3), a.lastIndexOf(2, -10), a.lastIndexOf(2, undefined),
             a.lastIndexOf(1, -0), a.lastIndexOf(2, -Infinity), a.lastIndexOf(2, Infinity), [NaN].lastIndexOf(NaN), [0].lastIndexOf(-0), [].lastIndexOf(1),
             show(b.toReversed()), show(b.with(1, 9)), show(b.with(-1, 9)), show(b.with(-0.5, 9)), show(b),
             show(b.toSpliced()), show(b.toSpliced(1)), show(b.toSpliced(1, 2)), show(b.toSpliced(1, 0, 'a', 'b')), show(b.toSpliced(-1, 1, 'z')),
             show(b.toSpliced(undefined)), show(b.toSpliced(1, undefined)), kind(() => b.with(4, 0)), kind(() => b.with(-5, 0)),
         ];",
        "3;1;1;-1;-1;0;-1;3;-1;0;-1;4,3,2,1;1,9,3,4;1,2,3,9;9,2,3,4;1,2,3,4;1,2,3,4;1;1,4;1,a,b,2,3,4;1,2,3,z;;1,2,3,4;RangeError;RangeError",
    );
}

#[test]
fn holes_stay_holes_and_are_inherited() {
    check(
        "const sparse = () => [1, , 3];
         r = [
             show([1, , 3, 4].reverse()), sparse().lastIndexOf(undefined), show(sparse().toReversed()), show(sparse().with(0, 9)),
             show(sparse().toSpliced(0, 0)), show([, , 1].fill(2, 0, 2)), show([1, , 3, 4].copyWithin(2, 0)), show(Array.from(sparse())),
         ];
         A[1] = 'p';
         r.push(show(sparse().toReversed()), sparse().lastIndexOf('p'), show(Array.from(sparse())));
         delete A[1];",
        "4,3,_,1;-1;3,undefined,1;9,undefined,3;1,undefined,3;2,2,1;1,_,1,_;1,undefined,3;3,p,1;1;1,p,3",
    );
}

#[test]
fn frozen_and_sealed_arrays() {
    check(
        "const f = Object.freeze([1, 2, 3]);
         r = [
             kind(() => f.reverse()), kind(() => f.fill(0)), kind(() => f.copyWithin(0, 1)), show(f),
             f.lastIndexOf(3), show(f.toReversed()), show(f.with(0, 9)), show(f.toSpliced(0, 1)), show(Array.from(f)),
             kind(() => Object.freeze([1]).reverse()), kind(() => f.fill(0, 3)), kind(() => f.copyWithin(0, 3)),
             show(Object.seal([1, 2]).reverse()), show(Object.preventExtensions([1, 2]).fill(4)),
         ];",
        "TypeError;TypeError;TypeError;1,2,3;2;3,2,1;9,2,3;2,3;1,2,3;none;none;none;2,1;4,4",
    );
}

#[test]
fn array_likes_and_receivers() {
    check(
        "const o = () => ({ length: 3, 0: 'a', 1: 'b', 2: 'c' });
         r = [
             show(A.reverse.call(o())), A.lastIndexOf.call(o(), 'b'), show(A.toReversed.call(o())), show(A.with.call(o(), 1, 'z')),
             show(A.toSpliced.call(o(), 1, 1)), show(A.fill.call(o(), 0)), show(A.copyWithin.call(o(), 0, 1)), show(Array.from(o())),
             A.lastIndexOf.call({ length: 2 ** 53 - 1, [2 ** 53 - 2]: 'x' }, 'x'),
             kind(() => A.toSpliced.call({ length: 2 ** 53 - 1 }, 0, 0, 1)), kind(() => A.toReversed.call({ length: 2 ** 32 })),
             kind(() => A.reverse.call(null)), kind(() => A.fill.call(undefined)), kind(() => A.reverse.call('ab')), String(A.reverse.call('')),
         ];",
        "c,b,a;1;c,b,a;a,z,c;a,c;0,0,0;b,c,c;a,b,c;9007199254740990;TypeError;RangeError;TypeError;TypeError;TypeError;",
    );
}

#[test]
fn proxies_see_each_step() {
    check(
        "const log = [];
         const p = () => new Proxy([1, 2], {
             get(t, k, p) { log.push('get ' + String(k)); return Reflect.get(t, k, p); },
             has(t, k) { log.push('has ' + k); return Reflect.has(t, k); },
             set(t, k, v, p) { log.push('set ' + k); return Reflect.set(t, k, v, p); },
         });
         const steps = f => { log.length = 0; f(p()); return log.join(); };
         r = [steps(x => A.reverse.call(x)), steps(x => A.lastIndexOf.call(x, 2)), steps(x => A.toReversed.call(x)), steps(x => A.with.call(x, 0, 9))];",
        "get length,has 0,get 0,has 1,get 1,set 0,set 1;get length,has 1,get 1;get length,get 1,get 0;get length,get 1",
    );
}

#[test]
fn subclasses_and_species() {
    check(
        "class Sub extends Array {}
         const s = Sub.of(1, 2, 3);
         const from = Sub.from([4, 5]);
         r = [
             s.reverse() === s, show(s), s.toReversed().constructor === Array, s.with(0, 0).constructor === Array,
             s.toSpliced(0, 1).constructor === Array, s.fill(1) === s, s.copyWithin(0, 1) === s,
             from instanceof Sub, show(from), Array.from(from).constructor === Array,
         ];",
        "true;3,2,1;true;true;true;true;true;true;4,5;true",
    );
}

#[test]
fn array_from_takes_the_usual_and_the_general_way() {
    check(
        "const a = [1, 2];
         r = [
             Array.from(a) !== a, show(Array.from(a)), show(Array.from(a, x => x * 2)), show(Array.from(a, function (x) { return x + this.n; }, { n: 10 })),
             show(Array.from({ length: 2 })), show(Array.from(new Set([1, 1, 2]))), show(Array.from('ab')), show(Array.from(a, undefined)),
             kind(() => Array.from(a, 1)), kind(() => Array.from(null)), kind(() => Array.from()),
         ];",
        "true;1,2;2,4;11,12;undefined,undefined;1,2;a,b;1,2;TypeError;TypeError;TypeError",
    );
}

#[test]
fn getters_and_setters_run_once() {
    check(
        "let n = 0;
         const with_accessor = (a, k) => Object.defineProperty(a, k, { configurable: true, get() { n++; return 'g'; }, set(v) { n += 10; } });
         const runs = f => { n = 0; f(); return n; };
         const a = [1, 2, 3, 4];
         Object.defineProperty(a, 0, { configurable: true, get() { a.length = 2; return 'g'; } });
         const b = [1, 2, 3];
         Object.defineProperty(b, 2, { configurable: true, get() { b[0] = 'm'; return 'c'; } });
         r = [
             show(a.reverse()), show(b.toReversed()),
             runs(() => with_accessor([0, 1, 2], 1).fill(5)), runs(() => with_accessor([1, 2], 0).reverse()),
             runs(() => with_accessor([1, 2, 3], 1).copyWithin(0, 1)),
             runs(() => Array.from(with_accessor([1, 2], 1))),
             runs(() => new Uint8Array(3).set(with_accessor([1, 2, 3], 1).map(x => x))),
             runs(() => new Uint8Array(3).set({ length: 3, 0: 1, get 1() { n++; return 2; }, 2: 3 })),
         ];",
        "_,_,2,g;c,2,m;10;11;11;1;1;1",
    );
}

#[test]
fn argument_conversion_changes_the_length() {
    check(
        "const at = (a, length, v) => ({ valueOf() { a.length = length; return v; } });
         const a = [1, 2, 3, 4, 5], b = [1, 2, 3, 4, 5], c = [1, 2, 3], d = [1, 2, 3, 4, 5], e = [1, 2, 3], f = [1, 2, 3];
         r = [
             a.lastIndexOf(5, at(a, 2, 4)), b.lastIndexOf(2, at(b, 2, 4)), show(c.fill(0, at(c, 1, 0))), show(d.copyWithin(0, at(d, 3, 3))),
             show(e.with(at(e, 1, 2), 9)), show(f.toSpliced(at(f, 1, 1), 1)),
         ];",
        "-1;1;0,0,0;_,_,3;1,undefined,9;1,undefined",
    );
}

#[test]
fn typed_array_set() {
    check(
        "const t = new Uint8Array(4);
         let n = 0;
         const one = { valueOf() { n++; return 1; } };
         const gone = new Uint8Array(2);
         gone.buffer.transfer();
         r = [t.set([1, 2, 258], 1), show(t)];
         t.set(new Int8Array([-1]));
         r.push(show(t));
         t.set({ length: 1, 0: '7' }, 3);
         r.push(show(t));
         const u = new Uint8Array(2);
         u.set([1], one);
         const big = new BigInt64Array(2);
         big.set([5n], 1);
         r.push(
             n, show(u), show(big), kind(() => t.set([1], -1)), kind(() => t.set([1, 2], 3)), kind(() => t.set(t, 1)),
             kind(() => Uint8Array.prototype.set.call([], [])), kind(() => gone.set([])), kind(() => t.set()), kind(() => big.set([1])),
         );",
        ";0,1,2,2;255,1,2,2;255,1,2,7;1;0,1;0,5;RangeError;RangeError;RangeError;TypeError;TypeError;TypeError;TypeError",
    );
}

#[test]
fn names_lengths_and_property_order() {
    check(
        "const set = Object.getPrototypeOf(Uint8Array.prototype).set;
         const fns = [A.reverse, A.fill, A.lastIndexOf, A.toReversed, A.with, A.toSpliced, A.copyWithin, Array.from, set];
         const moved = ['reduce', 'reverse', 'toString', 'every', 'fill', 'lastIndexOf', 'flat', 'sort', 'toReversed', 'toSorted', 'with',
             'toSpliced', 'reduceRight', 'copyWithin', 'values'];
         const d = Object.getOwnPropertyDescriptor(A, 'reverse');
         r = [
             fns.map(f => f.name + ':' + f.length).join(), fns.some(f => 'prototype' in f),
             Object.getOwnPropertyNames(A).filter(k => moved.includes(k)).join() === moved.join(),
             Object.getOwnPropertyNames(Array).filter(k => ['isArray', 'of', 'from', 'fromAsync'].includes(k)).join(),
             [d.writable, d.enumerable, d.configurable].join(),
         ];",
        "reverse:0,fill:1,lastIndexOf:1,toReversed:0,with:2,toSpliced:2,copyWithin:2,from:1,set:1;false;true;isArray,of,from,fromAsync;true,false,true",
    );
}
