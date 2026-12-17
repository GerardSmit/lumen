//! JS AOT blobs on the shared loop: the prototype images stored with each chunk, and the machine
//! code stored after a unit's bytecode, run the program the source runs.

use lumen_js::precompiled::{PrecompileBundle, SourceKind};
use lumen_js::{Completion, Engine, Precompiled};

const SOURCE: &str = r#"
function fib(n) { return n < 2 ? n : fib(n - 1) + fib(n - 2); }
class P { constructor(x) { this.x = x; } get double() { return this.x * 2; } }
function sum(n) { let s = 0; for (let i = 0; i < n; i++) s += i * 0.5; return s; }
function shape(o) { return o.a + o.b; }
let total = 0;
for (let i = 0; i < 200; i++) total += shape({ a: i, b: 1 }) + sum(50);
const t = [1, 2, 3].map(v => `v${v}`).join(',');
globalThis.out = [fib(18), sum(5000), total, new P(4).double, 2n ** 70n, -5n, t, /a(b+)/.exec('xabbby')[1], 0.1 + 0.2, 'é'.length].join('|');
"#;

#[cfg(feature = "jit")]
fn supports_native() -> bool {
    lumen_vm::bytecode::jit::aot::host_target([0; 16], 0).is_some()
}

fn blob(source: &str, native: bool) -> Vec<u8> {
    let mut bundle = PrecompileBundle::new();
    #[cfg(feature = "jit")]
    bundle.set_shared_native(native);
    #[cfg(not(feature = "jit"))]
    assert!(!native);
    bundle.add("app.js", source, SourceKind::Script).unwrap();
    bundle.finish()
}

fn read_out(engine: &mut Engine) -> String {
    match engine.eval("out", false).unwrap() {
        Completion::Value(v) => v,
        Completion::Throw { name, message } => panic!("{name}: {message}"),
    }
}

fn run_source() -> String {
    let mut engine = Engine::new();
    assert!(matches!(engine.eval(SOURCE, false).unwrap(), Completion::Value(_)));
    read_out(&mut engine)
}

fn run_blob(blob: &[u8]) -> String {
    let mut engine = Engine::new();
    let precompiled = Precompiled::from_bytes(blob.to_vec().into());
    assert!(matches!(engine.load_precompiled(&precompiled).unwrap(), Completion::Value(_)));
    read_out(&mut engine)
}

#[test]
fn images_run_like_their_source() {
    let want = run_source();
    assert!(want.starts_with("2584|"), "{want}");

    let plain = blob(SOURCE, false);
    Precompiled::from_bytes(plain.clone().into()).validate().unwrap();
    assert_eq!(run_blob(&plain), want, "bytecode with prototype images");
    #[cfg(feature = "jit")]
    {
        let native = blob(SOURCE, true);
        if supports_native() {
            assert!(native.len() > plain.len(), "the native image is stored with the bytecode");
        } else {
            assert_eq!(native, plain);
        }
        let plain_image = Precompiled::from_bytes(plain.into());
        let image = Precompiled::from_bytes(native.clone().into());
        assert_eq!(plain_image.shared_native_units().unwrap(), 0);
        assert_eq!(image.shared_native_units().unwrap(), usize::from(supports_native()));
        image.validate().unwrap();
        assert_eq!(run_blob(&native), want, "native request");
    }
}

fn check_image(source: &str, expected: &str) {
    let bytes = blob(source, cfg!(feature = "jit"));
    let image = Precompiled::from_bytes(bytes.clone().into());
    image.validate().unwrap();
    #[cfg(feature = "jit")]
    assert_eq!(image.shared_native_units().unwrap(), usize::from(supports_native()));
    assert_eq!(run_blob(&bytes), expected);
}

#[test]
fn images_return_numeric_and_coerced_results_from_the_same_callee() {
    check_image(
        r#"var out = (function() {
            function add(x, y) { return x + y; }
            function sub(x) { return x - 2; }
            function mul(x, y) { return x * y; }
            function div(x, y) { return x / y; }
            let sum = 0, calls = 0, caught = 0;
            let v = { valueOf() { ++calls; return 6; } };
            let other = { valueOf() { ++calls; throw 17; } };
            for (let n = 0; n < 128; n++) {
                sum += add(n, 2);
                sum += add("s", n).length;
                sum += sub("4") + mul(v, 3) + div("8", 2);
                try { add(n, other); } catch (x) { caught += x; }
            }
            let bad;
            try { sub(1n); } catch (e) { bad = e.name; }
            return [sum, calls, caught, bad, add(3n, 4n), mul(-2n, 3n), div(5n, 2n),
                    div(1, -0), Object.is(mul(-0, 7), -0), Number.isNaN(div(0, 0))].join();
        })();"#,
        "11858,256,2176,TypeError,7,-6,2,-Infinity,true,true",
    );
}

#[test]
fn images_recheck_arithmetic_operands_and_run_coercion_once() {
    check_image(
        r#"var out = (function() {
            let events = [];
            let item = {
                get x() { events.push("get"); return this; },
                [Symbol.toPrimitive](hint) { events.push(hint); return 42; }
            };
            function key(o, i) { return "p" + o.x + ":" + i; }
            function mixed(x) {
                let v = "v";
                if (x) v = 2;
                return v + 3 + 4;
            }
            let sum = 0;
            for (let i = 0; i < 200; ++i) {
                sum += key({x:i}, i) === "p" + i + ":" + i;
                sum += mixed(i % 2) === (i % 2 ? 9 : "v34");
            }
            let result = key(item, 7);
            item[Symbol.toPrimitive] = () => { events.push("throw"); throw "stop"; };
            try { key(item, 8); } catch (e) { events.push(e); }
            return [result, sum, events.join(","), "4" - 2 + 5, "L" + 2n].join("|");
        })();"#,
        "p42:7|400|get,default,get,throw,stop|7|L2",
    );
}

#[test]
fn images_include_destructuring_loops_and_close_on_binding_errors() {
    // The only function must be in the image. A fallback to freshly
    // generated bytecode could otherwise mask an invalid handler depth.
    let map = r#"function walk(rows) {
    let n = 0;
    for (const [k,v] of rows) {
        if (v === 1) continue;
        n += k.length + v;
        if (n > 7) break;
    }
    return n;
}
var out = [walk(new Map([["a",1],["bc",2],["def",3],["gh",4]])), walk([])].join(",");"#;
    let abrupt = r#"var out = (function () {
    let closed = 0, calls = 0;
    const rows = {
        [Symbol.iterator]() {
            return {
                next() { calls++; return { value: null, done: false }; },
                return() { closed++; throw "close"; }
            };
        }
    };
    function walk(value) {
        let v = 11;
        try {
            for (const [k] of value) { v = k; }
        } catch (e) {
            return [e.name, v];
        }
    }
    function collect(a) {
        let read = [];
        for (const {n} of a) read.push(() => n);
        return read.map(f => f()).join(",");
    }
    let sum = 0;
    for (let i=0; i<500; i++) sum += collect([{n:1},{n:2}]) === "1,2";
    return [walk(rows), closed, calls, sum].join("|");
})();"#;
    for (source, expected) in [(map, "10,0"), (abrupt, "TypeError,11|1|1|500")] {
        let unit = lumen_js::precompiled::CompiledUnit::compile(source, SourceKind::Script).unwrap();
        assert_eq!(unit.bytecode_stats().unserializable, 0);
        check_image(source, expected);
    }
}

#[test]
fn images_keep_captured_new_target_across_a_loop_exit() {
    check_image(
        r#"var out = (function() {
            function fail() {
                for (const x of [1, 2]) {
                    if (x === 2) throw x;
                }
            }
            let init, seen;
            class Parent { constructor() { seen = new.target; } }
            class Derived extends Parent {
                constructor() {
                    init = () => super();
                    fail();
                }
            }
            class Child extends Derived {}
            let caught;
            for (let k = 0; k < 40; ++k) {
                try { new Child(); } catch (x) { caught = x; }
            }
            const value = init();
            return [caught, seen === Child, value instanceof Child].join();
        })();"#,
        "2,true,true",
    );
}

#[test]
fn images_recheck_inherited_methods_and_the_receiver() {
    let source = r#"var out = (function() {
    'use strict';
    function invoke(o, count) {
        let sum = 0;
        for (let n = 0; n < count; ++n) sum += o.f(5);
        return sum;
    }
    function first(n) { return this.x + n; }
    function second(n) { return this.x - n; }
    const p = {f:first}, q = {f:second};
    const obj = Object.create(p);
    obj.x = 8;
    let hits = 0;
    const log = [invoke(obj, 500)];
    p.f = second;
    log.push(invoke(obj, 1));
    p.f = first;
    Object.setPrototypeOf(obj, q);
    log.push(invoke(obj, 1));
    obj.f = first;
    log.push(invoke(obj, 1));
    delete obj.f;
    log.push(invoke(obj, 1));
    Object.defineProperty(q, 'f', {
        configurable: true, get() { ++hits; return hits === 1 ? first : second; }
    });
    log.push(invoke(obj, 1), invoke(obj, 1));
    Object.setPrototypeOf(obj, new Proxy(p, {
        get(t, k, r) { ++hits; return Reflect.get(t, k, r); }
    }));
    log.push(invoke(obj, 1), hits);
    Object.setPrototypeOf(obj, null);
    try { invoke(obj, 1); } catch (e) { log.push(e.name); }
    Object.setPrototypeOf(obj, p);
    log.push(invoke(obj, 1));
    return log.join('|');
})();"#;
    check_image(source, "6500|3|3|13|3|13|3|13|3|TypeError|13");
}

#[test]
fn live_field_cache_misses_after_a_shape_or_descriptor_change() {
    let source = r#"var out = (function() {
    'use strict';
    function read(o) { return o.x; }
    function write(o, x) { o.x = x; return o.x; }
    function sum(list, n) {
        for (let i = 0; i < n; i++) list[0].x += 1;
        return list[0].x;
    }
    const a = {x: 0}, b = {pad: 0, x: 'v'}, shared = {other: 1};
    const log = [sum([a], 5000)];
    for (let i = 0; i < 80; i++) {
        if (read(a) !== a.x || write(a, i) !== i) throw 'numeric hit';
        if (write(b, shared) !== shared || read(b) !== shared) throw 'handle hit';
        if (write(b, 'v') !== 'v') throw 'string hit';
    }
    log.push(read(a), read(b));
    let g = 0, s = 0;
    Object.defineProperty(a, 'x', {
        configurable: true, get() { ++g; return s; }, set(v) { s = v + 1; }
    });
    log.push(read(a), write(a, 41), g, s);
    delete a.x;
    Object.setPrototypeOf(a, {x: 7});
    log.push(read(a), write(a, 9));
    Object.defineProperty(a, 'x', {writable: false});
    try { write(a, 11); } catch (e) { log.push(e.name); }
    const p = new Proxy(a, {get(t, k) { ++g; return t[k]; }});
    log.push(read(p), g, read(a));
    return log.join('|');
})();"#;
    check_image(source, "5000|79|v|0|42|2|42|7|9|TypeError|9|3|9");
}

#[test]
fn images_recheck_recursive_bindings_after_discarded_method_calls() {
    let source = r#"var out = (function () {
    let count = (n, x) => n <= 0 ? x : count(n - 1, x + n);
    const original = count;
    const table = new Map();
    function put(i) {
        table.set(i % 8, original(4, i));
    }
    for (let i = 0; i < 1000; ++i) put(i);
    const first = table.get(7);
    table.clear();
    let calls = 0, caught;
    table.set = function (k, v) {
        ++calls;
        count = (n, x) => 100 * n + x;
        if (k === 5) throw "stop";
        return Map.prototype.set.call(this, k, v);
    };
    try {
        for (let i = 0; i < 8; ++i) put(i);
    } catch (e) { caught = e; }
    let sum = 0;
    for (const value of table.values()) sum += value;
    const changed = original(4, 1);
    count = original;
    return [first, calls, caught, sum, changed, original(4, 1)].join();
})();"#;
    check_image(source, "1009,6,stop,1236,305,11");
}
