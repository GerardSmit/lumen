//! Natives that native code calls without a frame: what they give, throw and run is what an ordinary call does.

#[path = "support/tiers.rs"]
mod tiers;
use tiers::check;

#[test]
fn pushed_literals_survive_growth_aliases_and_guard_misses() {
    check(
        r#"
        function put(a, k, prev) {
            return a.push({k, prev, child: {value: k + 1}});
        }
        function build(n) {
            const a = [];
            for (let k = 0; k < n; k++) put(a, k, a[k - 1]);
            return a;
        }
        let a;
        for (let j = 0; j < 160; j++) a = build(80);
        const tail = a.pop(), first = a[0], saved = a[37];
        a.length = 0;
        let link = tail;
        while (link.prev) link = link.prev;
        const tagged = [];
        tagged.extra = true;
        const count = put(tagged, 3, saved);
        let calls = 0, captured, failed = false;
        const intercepted = [];
        Object.defineProperty(Array.prototype, "0", {
            configurable: true, set(v) { captured = v; calls++; }
        });
        try { put(intercepted, 41, tail); } finally { delete Array.prototype[0]; }
        try { put(Object.freeze([]), 99, first); } catch (e) { failed = e instanceof TypeError; }
        [link === first, tail.prev.child.value, count, tagged[0].prev === saved,
         saved.prev.k, calls, captured.prev === tail, captured.child.value,
         intercepted.length, 0 in intercepted, failed].join("|")
        "#,
        "true|79|1|true|36|1|true|42|1|false|true",
    );
}

#[test]
fn dense_push_keeps_links_and_observes_array_guards() {
    check(
        r#"
        function put(a, x) { return a.push(x); }
        function chain(n) {
            const a = [];
            a.note = "kept";
            let total = 0;
            for (let k = 0; k < n; k++) {
                const node = {k, prev: a[k - 1]};
                if (node.prev) node.prev.next = node;
                total += put(a, node);
            }
            return [a, total];
        }
        let pair;
        for (let k = 0; k < 150; k++) pair = chain(24);
        const [a, total] = pair, last = a[23];
        const self = put(a, a), many = a.push(last, a[0]);
        const locked = [], sealed = [];
        Object.defineProperty(locked, "length", {writable: false});
        Object.preventExtensions(sealed);
        let errors = 0, seen = 0;
        try { put(locked, 1); } catch (e) { errors += e instanceof TypeError; }
        try { put(sealed, 2); } catch (e) { errors += e instanceof TypeError; }
        const b = [];
        Object.defineProperty(Array.prototype, "0", {
            configurable: true, set(v) { seen += v; }
        });
        try { put(b, 5); } finally { delete Array.prototype[0]; }
        [total, a.note, a[10].prev.next === a[10], last.prev.k, self, a[24] === a,
         many, a[25] === last, a[26] === a[0], errors, locked.length, sealed.length,
         seen, b.length, 0 in b].join("|")
        "#,
        "300|kept|true|22|25|true|27|true|true|2|0|0|5|1|false",
    );
}

/// The usual case of a native gives what the native does.
#[test]
fn natives_on_texts_and_numbers() {
    check(
        r#"const out = [];
         (function () { let r; for (let i = 0; i < 1500; i++) r = 'abc'.toUpperCase(); out.push(r); })();
         (function () { let r; for (let i = 0; i < 1500; i++) r = 'stra\u00dfe'.toUpperCase(); out.push(r); })();
         (function () { let r; for (let i = 0; i < 1500; i++) r = '\u0130'.toLowerCase().length; out.push(r); })();
         (function () { let r; for (let i = 0; i < 1500; i++) r = 'A\u03a3'.toLowerCase(); out.push(r); })();
         (function () { let r; for (let i = 0; i < 1500; i++) r = '  x '.trim() + '|' + '  x '.trimStart() + '|' + '  x '.trimEnd() + '|'; out.push(r); })();
         (function () { let r; for (let i = 0; i < 1500; i++) r = 'ab'.padStart(5, 'xy') + 'ab'.padStart(5) + 'ab'.padStart(1) + 'ab'.padEnd(6, '') + 'ab'.padEnd(4, 'z'); out.push(r); })();
         (function () { let r; for (let i = 0; i < 1500; i++) r = 'ab'.padStart(5, '\u00e9'); out.push(r); })();
         (function () { let r; for (let i = 0; i < 1500; i++) r = 'a-b-c'.split('-').length + 'abc'.split('').join('|') + 'a-b'.split() + 'a-b-c'.split('-', 2); out.push(r); })();
         (function () { let r; for (let i = 0; i < 1500; i++) r = 'aXbX'.replace('X', '$&$&') + 'aXbX'.replaceAll('X', '-') + 'aX'.replace('Y', 'z'); out.push(r); })();
         (function () { let r; for (let i = 0; i < 1500; i++) r = 'abab'.lastIndexOf('b') + 'abab'.lastIndexOf('b', 2) + 'abab'.lastIndexOf('c'); out.push(r); })();
         (function () { let r; for (let i = 0; i < 1500; i++) r = 'abcdef'.substr(-3, 2) + 'abcdef'.substring(4, 1) + 'abcdef'.slice(-2) + 'abcdef'.slice(1, -1); out.push(r); })();
         (function () { let r; for (let i = 0; i < 1500; i++) r = 'a'.localeCompare('b') + 'b'.localeCompare('a') + 'a'.localeCompare('a'); out.push(r); })();
         (function () { let r; for (let i = 0; i < 1500; i++) r = 'a'.concat('b', 'c') + 'a'.concat(1, null); out.push(r); })();
         (function () { let r; for (let i = 0; i < 1500; i++) r = '\u00e9'.normalize('NFD').length + '\u00e9'.normalize().length; out.push(r); })();
         (function () { let r; for (let i = 0; i < 1500; i++) r = (255).toString(16) + (255).toString() + (0.5).toString(2) + (-255).toString(36); out.push(r); })();
         (function () { let r; for (let i = 0; i < 1500; i++) r = (0.1).toFixed(20) + ' ' + (1.005).toFixed(2) + ' ' + (1e21).toFixed(2) + ' ' + (-1.5).toFixed(0) + ' ' + (0).toFixed(); out.push(r); })();
         (function () { let r; for (let i = 0; i < 1500; i++) r = (123.456).toPrecision(4) + ' ' + (0.00001).toPrecision(1) + ' ' + (123.456).toPrecision(); out.push(r); })();
         (function () { let r; for (let i = 0; i < 1500; i++) r = parseInt('12px') + parseInt('0x1f') + parseInt('11', 2) + parseInt(' -7 ') + ' ' + parseInt('') + parseInt(null) + parseInt('z', 36); out.push(r); })();
         (function () { let r; for (let i = 0; i < 1500; i++) r = parseFloat('3.5abc') + parseFloat('.5') + ' ' + parseFloat('-0') + parseFloat('e') + parseFloat('1e400'); out.push(r); })();
         (function () { let r; for (let i = 0; i < 1500; i++) r = [isNaN('x'), isNaN('1'), isNaN(undefined), isFinite('5'), isFinite('x'), isFinite(null)].join(); out.push(r); })();
         (function () { let r; for (let i = 0; i < 1500; i++) r = String.fromCharCode(65, 66) + String.fromCharCode(0xd83d, 0xde00).length + String.fromCharCode(65601); out.push(r); })();
         (function () { let r; for (let i = 0; i < 1500; i++) r = String.fromCodePoint(0x1f600).length + String.fromCodePoint(97, 98); out.push(r); })();
         (function () { let r; for (let i = 0; i < 1500; i++) r = String(12) + String(null) + String(undefined) + String() + String(true) + String(-0) + String(Symbol('q')) + String([1, [2, 3]]) + String({}); out.push(r); })();
         (function () { let r; for (let i = 0; i < 1500; i++) r = [Boolean(''), Boolean('0'), Boolean(NaN), Boolean([]), Boolean()].join(); out.push(r); })();
         (function () { let r; for (let i = 0; i < 1500; i++) r = [Object.is(NaN, NaN), Object.is(0, -0), Object.is('a', 'a'), Object.is(1)].join(); out.push(r); })();
         (function () { let r; for (let i = 0; i < 1500; i++) r = [Array.isArray([]), Array.isArray({ length: 0 }), Array.isArray(new Proxy([], {})), Array.isArray('x'), Array.isArray()].join(); out.push(r); })();
         (function () { let r; for (let i = 0; i < 1500; i++) r = [Object.getPrototypeOf([]) === Array.prototype, Object.getPrototypeOf('x') === String.prototype, Object.getPrototypeOf(Object.create(null))].join(); out.push(r); })();
         (function () { let r; for (let i = 0; i < 1500; i++) r = [Number('12'), Number(' 0x10 '), Number(''), Number(true), Number(null), Number(undefined), Number('1_0')].join(); out.push(r); })();
         (function () { let r; for (let i = 0; i < 1500; i++) r = 'x'.repeat(3) + 'x'.repeat(0) + '|' + 'abc'.at(-1) + 'abc'.at(5) + 'abc'.charAt(1) + 'abc'.charAt(9) + '|' + 'abc'.charCodeAt(9); out.push(r); })();
         (function () { let r; for (let i = 0; i < 1500; i++) r = ['abc'.startsWith('b', 1), 'abc'.endsWith('b', 2), 'abc'.includes('c', 3), 'abc'.includes(''), 'abc'.indexOf('c', -5), 'abc'.indexOf('', 9)].join(); out.push(r); })();
         out.join('  ')"#,
        "ABC  STRASSE  2  aς  x|x |  x|  xyxab   ababababzz  éééab  3a|b|ca-ba,b  aXXbXa-b-aX  3  debcdefbcde  0  abca1null  3  ff2550.1-73  0.10000000000000000555 1.00 1e+21 -2 0  123.5 0.00001 123.456  39 NaNNaN35  4 0NaNInfinity  true,false,true,true,false,true  AB2A  2ab  12nullundefinedtrue0Symbol(q)1,2,3[object Object]  false,true,false,true,false  true,false,true,false  true,false,true,false,false  true,true,  12,16,0,1,0,NaN,NaN  xxx|cundefinedb|NaN  true,true,false,true,2,3",
    );
}

/// Arguments past those that a native takes, and those that are not there.
#[test]
fn natives_with_other_counts_of_arguments() {
    check(
        "const out = [];
         (function () { let r; for (let i = 0; i < 1500; i++) r = ['abc'.indexOf(), 'undefined'.indexOf(), 'abc'.toUpperCase(1, 2, 3), 'a'.padStart(3, 'b', 'c'), 'a'.padStart()].join(); out.push(r); })();
         (function () { let r; for (let i = 0; i < 1500; i++) r = [String(1, 2, 3), String.fromCharCode() === '', String.fromCharCode(65, 66, 67, 68, 69, 70, 71)].join(); out.push(r); })();
         (function () { let r; for (let i = 0; i < 1500; i++) r = [isNaN(), isFinite(), parseInt(), parseFloat(), Object.is(), 'a'.concat(), 'a'.concat('b', 'c', 'd', 'e')].join(); out.push(r); })();
         (function () { let r; for (let i = 0; i < 1500; i++) r = [Math.floor(1.5, 7), Math.floor(), Math.abs(-1, 2, 3), Math.max(), Math.max(1), Math.max(1, 5, 3, 2), Math.min(4, undefined), Math.pow(2), Math.hypot(3, 4, 0)].join(); out.push(r); })();
         (function () { let r; for (let i = 0; i < 1500; i++) r = ['abc'.slice(1, 2, 0), 'abc'.substring(1, 2, 0), 'a b'.split(' ', 1, 5), 'aa'.replace('a', 'b', 'c'), 'abc'.at(), 'abc'.charAt(), 'abc'.charCodeAt()].join(); out.push(r); })();
         (function () { let r; for (let i = 0; i < 1500; i++) r = [(12).toString(undefined), (1.5).toFixed(undefined), 'x'.repeat(), 'x'.normalize(undefined), [1, 2].join(undefined), [1, 2].slice().length].join(); out.push(r); })();
         (function () { let r; for (let i = 0; i < 1500; i++) r = (() => { let n = 0; const o = { valueOf() { n++; return 1; }, toString() { n++; return 'x'; } }; Math.floor(1.5, o); 'abc'.trim(o); isNaN(1, o); parseFloat('1', o); Array.isArray(1, o); return n; })(); out.push(r); })();
         out.join('  ')",
        "-1,0,ABC,bba,a  1,true,ABCDEFG  true,false,NaN,NaN,true,a,abcde  1,NaN,1,-Infinity,1,5,NaN,NaN,5  b,b,a,ba,a,a,97  12,2,,x,1,2,2  0",
    );
}

/// What a native throws, it throws from each call.
#[test]
fn natives_throw_each_time() {
    check(
        "function kind(f) { let r = ''; for (let i = 0; i < 300; i++) { try { f(); r = 'none'; } catch (e) { r = e.constructor.name; } } return r; }
[
    kind(() => 'x'.repeat(-1)), kind(() => 'x'.repeat(Infinity)), kind(() => (1).toFixed(101)), kind(() => (1).toPrecision(0)),
    kind(() => (10).toString(1)), kind(() => 'x'.normalize('bad')), kind(() => String.fromCodePoint(-1)), kind(() => String.fromCodePoint(1.5)),
    kind(() => Object.getPrototypeOf(null)), kind(() => Object.prototype.hasOwnProperty.call(null, 'a')), kind(() => Object.hasOwn(undefined, 'a')),
    kind(() => Object.assign(null, {})), kind(() => Date.prototype.getTime.call({})), kind(() => Date.prototype.getHours.call(1)),
    kind(() => Number.prototype.valueOf.call('1')), kind(() => String.prototype.valueOf.call({})), kind(() => Boolean.prototype.toString.call(1)),
    kind(() => String.prototype.trim.call(null)), kind(() => parseInt(Symbol())), kind(() => `${Symbol()}`), kind(() => 'a'.padStart(Symbol())),
    kind(() => isNaN(1n)), kind(() => Math.floor(1n)), kind(() => Object.freeze([1]).unshift(0)), kind(() => 'a'.localeCompare(Symbol())),
].join()",
        "RangeError,RangeError,RangeError,RangeError,RangeError,RangeError,RangeError,RangeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError",
    );
}

/// A native that is given an object runs what the object is converted by, once and in order.
#[test]
fn natives_convert_objects_once() {
    check(
        "const log = [];
         const n = v => ({ valueOf() { log.push('v' + v); return v; }, toString() { log.push('s' + v); return String(v); } });
         function each() {
             const r = [];
             r.push(parseInt(n(42)), parseInt('11', n(2)), parseFloat(n(1.5)), isNaN(n(1)), isFinite(n(2)));
             r.push('ab'.padStart(n(4), n(7)), 'a7b'.split(n(7)).length, 'abc'.slice(n(1), n(2)), 'abc'.indexOf(n(3), n(4)), 'x'.repeat(n(2)));
             r.push(String(n(5)), Number(n(6)), Math.max(n(3), 2, n(9)), Math.floor(n(2.5)), (255).toString(n(16)), (1).toFixed(n(1)));
             r.push(String.fromCharCode(n(65), n(66)), 'a1a'.replace(n(1), n(2)), ({ 8: 1 }).hasOwnProperty(n(8)), Object.hasOwn({ 8: 1 }, n(8)));
             r.push([1, 2, 3].at(n(1)), [1, 2, 3].join(n(0)), 'abc'.concat(n(1), n(2)), [1, 2, 3].slice(n(1)).length, 'a'.localeCompare(n(1)));
             return r.join();
         }
         let last; let steps = '';
         for (let i = 0; i < 400; i++) { log.length = 0; last = each(); if (i === 0) steps = log.join(' '); else if (steps !== log.join(' ')) last = 'other steps ' + log.join(' '); }
         last + ' ' + steps",
        "42,3,1.5,false,true,77ab,2,b,-1,xx,5,6,9,2,ff,1.0,AB,a2a,true,true,2,10203,abc12,2,1 s42 v2 s1.5 v1 v2 v4 s7 s7 v1 v2 s3 v4 v2 s5 v6 v3 v9 v2.5 v16 v1 v65 v66 s1 s2 s8 s8 v1 s0 s1 s2 v1 s1",
    );
}

/// Of its own, by every kind of key and of object.
#[test]
fn whether_an_object_has_a_property() {
    check(
        "const sym = Symbol('s');
         class P { #x = 1; static has(o) { return o.hasOwnProperty('#x'); } }
         const list = [1, , 3]; list.extra = 1;
         const o = { a: 1, 5: 2, get g() { return 1; }, [sym]: 3, length: 9 };
         const child = Object.create(o); child.own = 1;
         const args = (function () { return arguments; })(1, 2);
         function has(o, k) { return o.hasOwnProperty(k); }
         function hasOwn(o, k) { return Object.hasOwn(o, k); }
         const of = [o, child, list, 'text', new String('text'), args, function named(a) {}, new Error('e'), new Date(0), 7, true, new Map(), new Uint8Array(2), globalThis];
         const keys = ['a', 'own', 'g', 'length', 'extra', 'name', 'message', 'toString', 0, 1, 5, '0', '1', '01', -0, 1.5, sym, 'Array', 'size'];
         let text = '';
         for (let round = 0; round < 60; round++) {
             text = '';
             for (const x of of) { for (const k of keys) text += has(x, k) === hasOwn(x, k) ? +has(x, k) : 'x'; text += ' '; }
         }
         text + P.has(new P())",
        "1011000000100000100 0100000000000000000 0001100010010010000 0001000011011010000 0001000011011010000 0001000011011010000 0001010000000000000 0000001000000000000 0000000000000000000 0000000000000000000 0000000000000000000 0000000000000000000 0000000011011010000 0000000000000000010 false",
    );
}

/// In order, through setters, with every kind of key.
#[test]
fn assigning_objects_to_others() {
    check(
        "const s = Symbol('s'); const log = [];
         function assign(to, from) { return Object.assign(to, from); }
         const kinds = [
             () => [{}, { a: 1, b: 2 }], () => [{ a: 0, z: 1 }, { a: 1, b: 2 }], () => [{ a: 0, b: 0 }, { b: 1, a: 2 }],
             () => [{ set a(v) { log.push(v); } }, { a: 1 }], () => [{}, { get a() { log.push('g'); return 3; }, b: 1 }],
             () => [[1, 2, 3], [4, 5]], () => [{ x: 1 }, 'hi'], () => [{}, null], () => [{}, undefined], () => [{}, [7, , 8]],
             () => [{}, { [s]: 5, a: 1 }], () => [{ 1: 1 }, { 0: 0, 2: 2, b: 1 }], () => [function f() {}, { a: 1 }],
             () => [{}, Object.create({ inherited: 1 }, { own: { value: 1, enumerable: true }, hidden: { value: 2 } })], () => ['ab', { q: 1 }],
         ];
         function show(o) { return Reflect.ownKeys(o).filter(k => typeof o !== 'function' || k === 'a').map(k => String(k) + '=' + String(typeof o === 'object' && k in o ? o[k] : 1)).join('&'); }
         let out;
         for (let round = 0; round < 200; round++) { out = kinds.map(k => { const [to, from] = k(); const r = assign(to, from); return show(r) + (r === to || typeof to === 'string'); }); }
         let failed = 0;
         for (let i = 0; i < 200; i++) { try { assign(Object.freeze({ a: 1 }), { a: 2 }); } catch (e) { failed += e instanceof TypeError; } }
         out.join(' ') + ' ' + log.length + ' ' + log.slice(0, 2) + ' ' + failed",
        "a=1&b=2true a=1&z=1&b=2true a=2&b=1true a=undefinedtrue a=3&b=1true 0=4&1=5&2=3&length=3true 0=h&1=i&x=1true true true 0=7&2=8true a=1&Symbol(s)=5true 0=0&1=1&2=2&b=1true a=1true own=1true 0=a&1=b&length=2&q=1true 400 1,g 200",
    );
}

/// Also of one with holes, one that is no array, and one that may not change.
#[test]
fn adding_in_front_of_an_array() {
    check(
        "function add(a, v) { return a.unshift(v); }
         let out;
         for (let round = 0; round < 300; round++) {
             out = [];
             const list = []; for (let i = 0; i < 5; i++) out.push(add(list, i)); out.push(list.join(''));
             const holes = [1, , 3]; add(holes, 0); out.push(holes.length, 2 in holes, holes.join('.'));
             const like = { length: 2, 0: 'a', 1: 'b' }; out.push(Array.prototype.unshift.call(like, 'c'), like[0] + like[1] + like[2] + like.length);
             const many = [1]; out.push(many.unshift(2, 3, 4), many.unshift(), many.join(''));
             const mixed = [1.5, 'a']; add(mixed, {}); out.push(mixed.length, typeof mixed[0], mixed[2]);
         }
         out.join()",
        "1,2,3,4,5,43210,4,false,0.1..3,3,cab3,4,4,2341,3,object,a",
    );
}

/// Neither is the same from turn to turn of a loop that reads nothing else.
#[test]
fn clocks_and_random_numbers_are_read_each_time() {
    check(
        "function wait(ms) { const from = Date.now(); let turns = 0; do turns++; while (Date.now() - from < ms); return turns > 0; }
         function same(n) { const first = Math.random(); let k = 0; for (let i = 0; i < n; i++) if (Math.random() === first) k++; return k; }
         function between(n) { let low = 1, high = 0; for (let i = 0; i < n; i++) { const r = Math.random(); if (r < low) low = r; if (r > high) high = r; } return low >= 0 && low < 0.1 && high > 0.9 && high < 1; }
         [wait(5), wait(5), same(20000), between(20000)].join()",
        "true,true,0,true",
    );
}

/// Code that ran the engine's own runs the program's from then on.
#[test]
fn natives_that_the_program_replaces() {
    check(
        "const date = new Date(5), text = ' a ';
         function read() { return text.trim() + date.getTime() + Array.isArray([]) + String(1) + isNaN(1) + Math.floor(1.5); }
         function hot() { let r; for (let i = 0; i < 3000; i++) r = read(); return r; }
         const out = [hot()];
         const kept = [String.prototype.trim, Date.prototype.getTime, Array.isArray, isNaN, Math.floor, String];
         String.prototype.trim = function () { return 'T'; }; out.push(hot());
         Date.prototype.getTime = function () { return 'D'; }; out.push(hot());
         Array.isArray = () => 'A'; out.push(hot());
         globalThis.isNaN = () => 'N'; out.push(hot());
         Math.floor = () => 'F'; out.push(hot());
         String.prototype.trim = kept[0]; Date.prototype.getTime = kept[1]; Array.isArray = kept[2]; globalThis.isNaN = kept[3]; Math.floor = kept[4]; out.push(hot());
         date.getTime = () => 'own'; out.push(hot());
         out.join(' ')",
        "a5true1false1 T5true1false1 TDtrue1false1 TDA1false1 TDA1N1 TDA1NF a5true1false1 aowntrue1false1",
    );
}

/// Of good, bad and far ones, of subclasses, before and after they are set.
#[test]
fn dates_by_their_parts() {
    check(
        "class D extends Date { getDay() { return 'day' + super.getDay(); } }
         const dates = [new Date(0), new Date(1709210096789), new Date(-1), new Date(NaN), new Date(8.64e15), new Date(-8.64e15), new D(86400000), new Date(2024, 1, 29, 12, 34, 56, 789)];
         function parts(d) {
             return [d.getTime(), d.valueOf(), d.getFullYear(), d.getMonth(), d.getDate(), d.getDay(), d.getHours(), d.getMinutes(), d.getSeconds(), d.getMilliseconds(), d.getTimezoneOffset(),
                 d.getUTCFullYear(), d.getUTCMonth(), d.getUTCDate(), d.getUTCDay(), d.getUTCHours(), d.getUTCMinutes(), d.getUTCSeconds(), d.getUTCMilliseconds()].join();
         }
         let out; for (let i = 0; i < 400; i++) out = dates.map(parts);
         const d = new Date(0); let sum = 0; for (let i = 0; i < 4000; i++) { d.setTime(i * 1000); sum += d.getTime() + d.getSeconds(); }
         out.join(' ') + ' ' + sum + ' ' + (new Date(9) - new Date(4)) + ' ' + (new Date(9) > new Date(4))",
        "0,0,1970,0,1,4,0,0,0,0,0,1970,0,1,4,0,0,0,0 1709210096789,1709210096789,2024,1,29,4,12,34,56,789,0,2024,1,29,4,12,34,56,789 -1,-1,1969,11,31,3,23,59,59,999,0,1969,11,31,3,23,59,59,999 NaN,NaN,NaN,NaN,NaN,NaN,NaN,NaN,NaN,NaN,NaN,NaN,NaN,NaN,NaN,NaN,NaN,NaN,NaN 8640000000000000,8640000000000000,275760,8,13,6,0,0,0,0,0,275760,8,13,6,0,0,0,0 -8640000000000000,-8640000000000000,-271821,3,20,2,0,0,0,0,0,-271821,3,20,2,0,0,0,0 86400000,86400000,1970,0,2,day5,0,0,0,0,0,1970,0,2,5,0,0,0,0 1709210096789,1709210096789,2024,1,29,4,12,34,56,789,0,2024,1,29,4,12,34,56,789 7998117600 5 true",
    );
}

/// Also of the prototype, and of one that was compiled again.
#[test]
fn parts_of_regular_expressions() {
    check(
        r#"const all = [/a/, /b/g, /c/gi, /d/my, /e/su, /f/dg, /g\/h/, new RegExp(''), new RegExp('/'), RegExp.prototype];
         function flags(r) { return [r.global, r.ignoreCase, r.multiline, r.dotAll, r.unicode, r.sticky, r.hasIndices, r.unicodeSets].map(b => b === undefined ? 'u' : +b).join('') + r.source + r.flags; }
         let out; for (let i = 0; i < 400; i++) out = all.map(flags);
         const again = /x/g; for (let i = 0; i < 400; i++) flags(again); again.compile('y', 'i');
         let failed = 0; for (let i = 0; i < 300; i++) { try { flags({ __proto__: RegExp.prototype }); } catch (e) { failed += e instanceof TypeError; } }
         out.join(' ') + ' ' + flags(again) + ' ' + failed"#,
        "00000000a 10000000bg 11000000cgi 00100100dmy 00011000esu 10000010fdg 00000000g\\/h 00000000(?:) 00000000\\/ uuuuuuuu(?:) 01000000yi 300",
    );
}

#[test]
fn wrapped_values_give_what_they_hold() {
    check(
        "const out = [];
         (function () { let r; for (let i = 0; i < 1500; i++) r = [new Number(5).valueOf(), (5).valueOf(), new Boolean(false).valueOf(), true.valueOf(), new String('a').valueOf(), 'b'.valueOf(), new String('c').toString(), true.toString(), new Boolean(false).toString()].join(); out.push(r); })();
         (function () { let r; for (let i = 0; i < 1500; i++) r = new Number(5) + 1 + new String('a') + (new Boolean(true) + 1); out.push(r); })();
         (function () { let r; for (let i = 0; i < 1500; i++) r = typeof new Number(5).valueOf() + typeof new String('').toString() + typeof Object('x').valueOf(); out.push(r); })();
         out.join('  ')",
        "5,5,false,true,a,b,c,true,false  6a2  numberstringstring",
    );
}

/// Lists searched for objects: each place of one, none there, holes, and elements that change between two searches.
#[test]
fn objects_are_found_in_lists() {
    check(
        "const out = [];
         const all = Array.from({ length: 41 }, (_, k) => ({ k }));
         (function () { let r = 0; for (let i = 0; i < 1500; i++) { const k = i % 41; if (all.indexOf(all[k]) !== k || !all.includes(all[k])) r++; } out.push(r); })();
         (function () { let r = 0; for (let i = 0; i < 1500; i++) { r += all.indexOf({ k: 3 }) + all.includes({}) + all.indexOf(undefined) + all.includes(null); } out.push(r); })();
         (function () { const l = all.slice(), o = {}; let r = ''; for (let i = 0; i < 1500; i++) { l[33] = o; const a = l.indexOf(o); delete l[20]; const b = l.indexOf(o), c = l.includes(undefined), d = l.indexOf(undefined); l[20] = o; r = [a, b, c, d, l.indexOf(o)].join(); } out.push(r); })();
         (function () { const l = [1, , 3]; let r; for (let i = 0; i < 1500; i++) r = [l.concat([4]).length, 1 in l.concat([4]), l.includes(undefined), l.join('-')].join(); out.push(r); })();
         (function () { const o = {}, l = [, , o]; let r = 0; Array.prototype[1] = o; for (let i = 0; i < 1500; i++) r += l.indexOf(o); delete Array.prototype[1]; out.push(r); })();
         out.join('  ')",
        "0  -3000  20,33,true,-1,20  4,false,true,1--3  1500",
    );
}

/// What a loop has of a Set stays good when the loop deletes from it, whatever the keys are.
#[test]
fn keys_deleted_in_a_loop() {
    check(
        "const out = [];
         (function () { let r; for (let i = 0; i < 1500; i++) { const s = new Set(); for (let k = 0; k < 40; k++) s.add(k % 13); let n = 0; for (const v of s) { if (v % 3 === 0) n += s.delete(v + 1) ? 1 : 0; n += v; } r = [n, s.size, s.delete(1), s.delete(1), s.delete(99)].join(); } out.push(r); })();
         (function () { let r; for (let i = 0; i < 1500; i++) { const s = new Set([-0, NaN, 1.5]); r = [s.delete(0), s.delete(NaN), s.delete(1.5), s.delete(1.5), s.size].join(); } out.push(r); })();
         (function () { let r; for (let i = 0; i < 1500; i++) { const s = new Set(); for (let k = 0; k < 12; k++) s.add({ k }); r = 0; for (const o of s) { s.delete(o); r += o.k; } r += ',' + s.size; } out.push(r); })();
         (function () { let r; for (let i = 0; i < 1500; i++) { const m = new Map(); for (let k = 0; k < 12; k++) m.set(k, { k }); r = 0; for (const [k, o] of m) { m.delete(k); r += o.k; } r += ',' + m.size; } out.push(r); })();
         (function () { let r; for (let i = 0; i < 1500; i++) { const s = new Set(); for (let k = 0; k < 12; k++) s.add('t' + k); r = ''; for (const t of s) { s.delete(t); r += t.length; } r += ',' + s.size; } out.push(r); })();
         out.join('  ')",
        "60,9,false,false,false  true,true,true,false,0  66,0  66,0  222222222233,0",
    );
}

/// Lists put together from any number of lists and other values, and what is no usual list among them.
#[test]
fn lists_joined_with_values() {
    check(
        "const out = [];
         const o = {}, long = Array.from({ length: 20 }, (_, k) => k % 2 ? o : k);
         (function () { let r; for (let i = 0; i < 1500; i++) { const c = long.concat(); r = [c !== long, c.length, c[1] === o, long.concat(1, 'a').slice(-2), long.concat(null, [undefined], true).length, long.concat(long, long)[41] === o].join(); } out.push(r); })();
         (function () { let r; for (let i = 0; i < 1500; i++) r = [1].concat(2, [3, [4]], 'x').length + '|' + [1].concat({ length: 2 }).length + '|' + [].concat().length + '|' + [1].concat(1, 2, 3, 4).length; out.push(r); })();
         (function () { const s = { length: 2, 0: 'p', 1: 'q', [Symbol.isConcatSpreadable]: true }; let r; for (let i = 0; i < 1500; i++) r = [1].concat(s, 5).join(''); out.push(r); })();
         (function () { const s = [7, 8]; s[Symbol.isConcatSpreadable] = false; let r; for (let i = 0; i < 1500; i++) r = [1].concat(s, s).length; out.push(r); })();
         (function () { let r; for (let i = 0; i < 1500; i++) { const c = [1].concat([2, , 4], 5); r = [c.length, 2 in c, c[4]].join(); } out.push(r); })();
         (function () { class L extends Array {} const l = L.of(1, 2); let r; for (let i = 0; i < 1500; i++) r = [l.concat(3) instanceof L, [0].concat(l, 3).length, Array.from(l) instanceof L].join(); out.push(r); })();
         (function () { let r; for (let i = 0; i < 1500; i++) { const c = Array.from(long); c[0] = 'n'; r = [c.length, c[1] === o, long[0], 1 in Array.from([1, , 3]), Array.from([1, , 3]).length].join(); } out.push(r); })();
         (function () { const f = Array.prototype.concat; let r; for (let i = 0; i < 1500; i++) r = f.call('ab', 1, [2]).length; out.push(r); })();
         (function () { let r = 0; const join = l => l.concat(9).length; for (let i = 0; i < 1500; i++) r = join([1, 2]); String.prototype[Symbol.isConcatSpreadable] = true; r += '|' + [1].concat('ab').length; Array.prototype[Symbol.isConcatSpreadable] = false; r += '|' + join([1, 2]); delete Array.prototype[Symbol.isConcatSpreadable]; delete String.prototype[Symbol.isConcatSpreadable]; out.push(r + '|' + join([1, 2])); })();
         out.join('  ')",
        "true,20,true,1,a,23,true  5|2|0|5  1pq5  3  5,false,5  true,4,false  20,true,0,true,3  3  3|2|2|3",
    );
}

#[test]
fn lengths_of_copies_still_observe_reads_and_construction() {
    check(
        r#"
        function sizes(a, b, from) {
            const joined = a.concat(b, 5).length;
            const part = a.slice(from, -1).length;
            const spread = [false, ...a].length;
            return [joined, part, spread].join('/');
        }
        const a = Array.from({length: 33}, (_, i) => ({i})), b = Array(9).fill(0);
        let last;
        for (let i = 0; i < 1500; ++i) last = sizes(a, b, -7);
        const out = [last];
        const proto = Object.getPrototypeOf(a.values()), next = proto.next;
        proto.next = function() { return {done: true}; };
        try { out.push(sizes(a, b, -7)); } finally { proto.next = next; }
        b.pop();
        a.push({});
        out.push(sizes(a, b, 31));
        a[Symbol.iterator] = function* () { yield 1; yield 2; };
        b[Symbol.isConcatSpreadable] = false;
        out.push(sizes(a, b, 40));
        let reads = 0;
        const x = [1, 2, 3];
        Object.defineProperty(x, 0, {get() { ++reads; return 4; }});
        out.push(sizes(x, [], 0), reads);
        const log = [];
        x.constructor = { [Symbol.species]: function(n) { log.push(n); return []; } };
        out.push(sizes(x, [], 0), log.join(), reads);
        const y = [1,,3];
        Object.defineProperty(Array.prototype, 1, {get() { ++reads; return 2; }, configurable: true});
        let seen;
        try { seen = sizes(y, [], 0); } finally { delete Array.prototype[1]; }
        out.push(seen, reads);
        out.join('|')
        "#,
        "43/6/34|43/6/1|43/2/35|36/0/3|4/2/4|3|4/2/4|0,2|6|4/2/4|9",
    );
}

#[test]
fn wide_concat_and_short_slices_preserve_order_and_aliases() {
    check(
        r#"
        function mix(a, b, c) { return a.concat(b, 7, a, c, "end"); }
        function cut(a, k) { return a.slice(k, 3); }
        const first = {k: 1}, last = {k: 2};
        const a = [first, last], b = [last], c = [{k: 3}];
        let joined, part;
        for (let k = 0; k < 500; k++) {
            joined = mix(a, b, c);
            part = cut(joined, 1);
        }
        joined[1] = null;
        const applied = Array.prototype.concat.apply(a, [b, 7, a, c, "end"]);
        const log = [];
        Object.defineProperty(b, Symbol.isConcatSpreadable, {
            get() { log.push("spread"); c[0] = first; return false; }
        });
        a.constructor = { [Symbol.species]: function(n) { log.push(n); return []; } };
        const changed = mix(a, b, c);
        const sliced = cut(a, {valueOf() { log.push("start"); return 0; }});
        [joined[0] === joined[4], joined[6].k, joined[7], part[0] === last,
         part[0] === part[1], applied[2] === last, applied[3], applied[6].k,
         changed[2] === b, changed[6] === first, sliced[1] === last, log.join()].join("|")
        "#,
        "true|3|end|true|true|true|7|3|true|true|true|0,spread,start,2",
    );
}

#[test]
fn lengths_do_not_consume_live_copies() {
    check(
        r#"
        const a = Array.from({length: 37}, (_, k) => ({k}));
        function copy(xs, keep) {
            const x = xs.concat(xs), y = xs.slice(1), z = [...xs];
            const alias = x;
            const n = x.length + y.length + z.length;
            if (keep) return [n, alias[38] === xs[1], y[0] === z[1], z !== xs].join();
            return n;
        }
        let n;
        for (let k = 0; k < 1500; k++) n = copy(a, false);
        n + '|' + copy(a, true)
        "#,
        "147|147,true,true,true",
    );
}

#[test]
fn splice_moves_shifted_references_into_independent_arrays() {
    check(
        r#"
        function cut() {
            const a = [], alias = a;
            for (let k = 0; k < 96; k++) a.push({k});
            const small = a.splice(0, 3);
            const part = a.splice(20, 32, small[2]);
            const all = a.splice(0, a.length, part[1]);
            all[20].k = -2;
            alias[0].k = -1;
            small.push(all.shift());
            all.push({k: 100});
            alias.push(part.pop());
            return [small[2].k, small[3].k, part[0].k, part[1].k,
                    all[18].k, all[19] === small[2], all[20].k, all[61].k,
                    a.length, a[1].k, a[0] === part[1], part.length].join();
        }
        let result;
        for (let i = 0; i < 250; i++) result = cut();
        result
        "#,
        "-2,3,23,-1,22,true,55,100,2,54,true,31",
    );
}

/// Lists put together from others, and lists that get elements in the place of others.
#[test]
fn natives_on_runs_of_elements() {
    check(
        "const out = [];
         (function () { let r; for (let i = 0; i < 1500; i++) { const l = [1, 2, 3, 4, 5]; const a = l.splice(1, 2, 'x'), b = l.splice(0, 0, 'y'); l.splice(4, 1, {}); r = a.join() + '|' + b.length + '|' + l.join(); } out.push(r); })();
         (function () { const o = {}, l = []; for (let k = 0; k < 30; k++) l.push(k % 3 ? k : o); let r; for (let i = 0; i < 1500; i++) r = [l.concat(l).length, [...l, ...l].length, l.concat([]).length, l.concat(l)[33] === o, [].concat([]).length].join(); out.push(r); })();
         (function () { let r; for (let i = 0; i < 1500; i++) { const l = [1, , 3].concat([4]); r = [l.length, 1 in l].join(); } out.push(r); })();
         (function () { let r; for (let i = 0; i < 1500; i++) { const l = Object.preventExtensions([1, 2]); l.splice(0, 1, 3); try { l.splice(0, 0, 4); r = 'none'; } catch (e) { r = e.name + l[1]; } } out.push(r); })();
         (function () { let n = 0; Object.defineProperty(Array.prototype, 2, { set(v) { n += v; }, configurable: true }); for (let i = 0; i < 1500; i++) [1, 2].splice(1, 0, 9); delete Array.prototype[2]; out.push(n); })();
         out.join('  ')",
        "2,3|0|y,1,x,4,[object Object]  60,60,30,true,0  4,false  TypeError2  3000",
    );
}

#[test]
fn splice_keeps_both_arrays_alive_when_the_source_is_an_inserted_item() {
    check(
        r#"
        function take(a, at, n) { return a.splice(at, n, a); }
        function round(n, at, count) {
            const a = Array.from({length: n}, (_, k) => ({k}));
            a[at].source = a;
            const removed = take(a, at, count);
            removed.tag = n;
            $262.gc();
            if (removed.tag !== n || removed[0].source !== a || a[at] !== a || a.length !== n - count + 1)
                throw new Error("broken cycle");
            a.length = 0;
            return removed;
        }
        for (let k = 0; k < 300; ++k) take([{}, {}, {}], 1, 1);
        const kept = [round(3, 0, 3), round(7, 1, 4), round(5, 0, 5), round(6, 0, 6), round(140, 0, 97),
                      round(91, 13, 65), round(128, 0, 128)];
        $262.gc();
        kept.map(a => [a[0].source.length, a[0].k, a.pop().k].join()).join("|")
        "#,
        "0,0,2|0,1,4|0,0,4|0,0,5|0,0,96|0,13,77|0,0,127",
    );
}

#[test]
fn a_site_of_one_native_keeps_its_errors_positions_and_later_callees() {
    check(
        r#"
        function call(f, x) { return f(x); }
        const out = [];
        for (let k = 0; k < 400; k++) call(Object.isFrozen, k);
        out.push(call(Object.isFrozen, {}), call(x => x + 1, 1), call(Object.isFrozen, Object.freeze([])));
        function define(o) { return Object.defineProperty(o, "x", { value: 1 }); }
        for (let k = 0; k < 400; k++) define({});
        for (const bad of [1, Object.freeze({})]) {
            try { define(bad); } catch (e) { out.push(e.name, /define/.test(e.stack)); }
        }
        let ran = 0;
        function keys(o) { return Object.getOwnPropertyNames(o).length; }
        for (let k = 0; k < 400; k++) keys({ a: k });
        out.push(keys(new Proxy({}, { ownKeys() { ran++; return []; } })), ran);
        const real = Object.getOwnPropertyNames;
        Object.getOwnPropertyNames = () => ({ length: "other" });
        out.push(keys({}));
        Object.getOwnPropertyNames = real;
        function text(x) { return Object.fromEntries(x); }
        for (let k = 0; k < 400; k++) text([[k, k]]);
        try { text({ [Symbol.iterator]() { throw new RangeError("own"); } }); } catch (e) { out.push(e.name); }
        out.join()
        "#,
        "false,2,true,TypeError,true,TypeError,true,0,1,other,RangeError",
    );
}
