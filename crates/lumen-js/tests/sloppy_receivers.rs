//! The receiver of non-strict functions in every tier: the global object stands for a missing one
//! and a primitive is boxed, also once native code runs the call in place.

#[path = "support/mode.rs"]
mod mode;
use lumen_js::Completion;
use mode::Mode;

fn check(source: &str) {
    for mode in [
        Mode::Interp,
        Mode::Bytecode,
        #[cfg(feature = "jit")]
        Mode::Hot,
        #[cfg(feature = "jit")]
        Mode::Eager,
    ] {
        let script = format!("function assert(x) {{ if (!x) throw new Error('assertion'); }}\n{source}\n'passed'");
        match mode.engine(0).eval(&script, false).unwrap() {
            Completion::Value(v) => assert_eq!(v, "passed", "{mode:?}"),
            Completion::Throw { name, message } => panic!("{mode:?}: {name}: {message}"),
        }
    }
}

#[test]
fn a_hot_call_site_sees_every_kind_of_receiver() {
    check(
        r#"
        function self() { return this; }
        function kind() { return typeof this; }
        function read() { return this.mark; }
        const o = { self, kind, read, mark: 1 };
        globalThis.mark = 2;
        function loop(n, f, on) { let last; for (let i = 0; i < n; i++) last = f.call(on); return last; }
        for (let round = 0; round < 3; round++) {
            assert(loop(400, self, o) === o && loop(400, read, o) === 1);
            for (const none of [undefined, null]) {
                assert(loop(400, self, none) === globalThis && loop(400, read, none) === 2);
            }
            for (const v of [0, 1.5, 'text', true, false, 3n, Symbol('s')]) {
                const boxed = loop(400, self, v);
                assert(typeof boxed === 'object' && boxed.valueOf() === v);
                assert(loop(400, kind, v) === 'object');
            }
        }
        function bare() { return self(); }
        for (let i = 0; i < 400; i++) assert(bare() === globalThis && o.self() === o);
    "#,
    );
}

#[test]
fn a_method_run_in_place_reads_and_writes_its_receiver() {
    check(
        r#"
        function Point(x) { this.x = x; }
        Point.prototype.get = function () { return this.x; };
        Point.prototype.add = function (n) { this.x += n; return this; };
        const read = Point.prototype.get;
        globalThis.x = 5;
        const p = new Point(1);
        let sum = 0;
        for (let i = 0; i < 2000; i++) sum += p.add(1).get();
        assert(p.x === 2001 && sum === 2003000);
        for (let i = 0; i < 2000; i++) sum -= i % 7 ? p.get() : read();
        assert(sum === 2003000 - 286 * 5 - 1714 * 2001);
    "#,
    );
}
