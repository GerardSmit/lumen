//! `typeof` compared with a text is one test of the kind of a value in every tier.

#[path = "support/tiers.rs"]
mod tiers;
use tiers::check;

const VALUES: &str = "
    class C { get g() { return 1; } }
    const values = {
        undef: undefined, nul: null, yes: true, no: false, zero: 0, minus: -0, nan: NaN, half: 1.5, text: 'x', empty: '', symbol: Symbol('s'), big: 10n,
        object: {}, list: [1], date: new Date(0), regex: /x/, map: new Map(), promise: Promise.resolve(1), error: new Error('e'),
        fn: function () {}, arrow: () => 1, cls: C, inst: new C(), bound: (function () {}).bind(null), native: Math.max, generator: function* () {},
        iterator: [][Symbol.iterator](), view: new Uint8Array(4), buffer: new ArrayBuffer(8), args: (function () { return arguments; })(1),
        callable: new Proxy(function () {}, {}), proxy: new Proxy({}, {}), boxed: new String('q'), bare: Object.create(null), math: Math,
    };
    const names = ['undefined', 'object', 'boolean', 'number', 'string', 'symbol', 'bigint', 'function', 'null'];
    const name = x => typeof x;
";

#[test]
fn a_test_agrees_with_the_name() {
    check(
        &format!(
            "{VALUES}
             const is = x => [typeof x === 'undefined', typeof x == 'object', 'boolean' === typeof x, typeof (x) === 'number', (typeof x) === 'string',
                 typeof x === 'symbol', typeof x === 'bigint', typeof x === 'function', typeof x === 'null'];
             const not = x => [typeof x !== 'undefined', 'object' !== typeof x, typeof x != 'boolean', typeof x !== 'number', typeof x !== 'string',
                 typeof x !== 'symbol', typeof x !== 'bigint', typeof x !== 'function', typeof x !== 'null'];
             function branch(x) {{
                 let r = 0;
                 if (typeof x === 'undefined') r |= 1;
                 if (typeof x === 'object' && x !== null) r |= 2;
                 if (!(typeof x !== 'boolean')) r |= 4;
                 if (typeof x === 'number' || typeof x === 'bigint') r |= 8;
                 r |= typeof x === 'function' ? 16 : 32;
                 while (typeof x === 'nothing') r = 0;
                 return r;
             }}
             const wrong = [], seen = {{}};
             for (let turn = 0; turn < 300; turn++) for (const key in values) {{
                 const x = values[key], a = is(x), n = not(x), t = name(x);
                 for (let i = 0; i < names.length; i++) if (a[i] !== (t === names[i]) || n[i] === a[i]) wrong.push(key + names[i]);
                 (seen[key] ??= new Set()).add(branch(x));
             }}
             wrong.join() + Object.values(seen).map(s => [...s].join('/')).join()"
        ),
        "33,32,36,36,40,40,40,40,32,32,32,40,34,34,34,34,34,34,34,16,16,16,34,16,16,16,34,34,34,34,16,34,34,34,34",
    );
}

#[test]
fn a_name_that_was_never_declared_is_undefined() {
    check(
        "let calls = 0;
         const effect = () => { calls++; return 'x'; };
         const out = [];
         for (let i = 0; i < 300; i++) {
             out[0] = typeof missing === 'undefined'; out[1] = typeof missing != 'undefined';
             out[2] = typeof effect() === 'string'; out[3] = typeof effect() === 'no such text';
             try { out[4] = typeof later === 'undefined'; let later = 1; } catch (e) { out[4] = e.name; }
         }
         out.join() + calls",
        "true,false,true,false,ReferenceError600",
    );
}

#[test]
fn objects_that_code_makes_and_never_stores() {
    check(
        "function made(k) {
             const o = { k }, f = () => k, l = [k];
             return (typeof o === 'object') + (typeof f === 'function') * 2 + (typeof l === 'object') * 4 + (typeof f === 'object') * 8
                 + (typeof (k + 1) === 'number') * 16 + (typeof (k + '') === 'string') * 32 + (typeof !k === 'boolean') * 64 + (typeof void 0 === 'undefined') * 128;
         }
         let sum = 0;
         for (let i = 0; i < 4000; i++) sum += made(i);
         sum",
        "988000",
    );
}
