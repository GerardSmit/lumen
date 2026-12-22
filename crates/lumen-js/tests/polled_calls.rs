//! Loops that run long enough to poll inside of calls: the frames around them go on where they were.

#[path = "support/tiers.rs"]
mod tiers;
use tiers::check;

#[test]
fn the_caller_of_a_long_loop_goes_on_after_it() {
    check(
        "const count = n => { let r = 0; for (let i = 0; i < n; i++) r += i; return r; };
         const twice = () => {
            const p = 'p', q = 'q';
            const a = count(9000);
            return p + q + a + count(9000);
         };
         String(twice())",
        "pq4049550040495500",
    );
}

#[test]
fn callbacks_of_natives_with_long_loops() {
    check(
        "const step = x => x + 1;
         const count = (f, n) => { let r = 0; for (let i = 0; i < n; i++) r = f(r); return r; };
         const outer = x => { const kept = { x }, a = count(step, 9000 + x); return [kept.x, a, count(step, 5000)]; };
         JSON.stringify([1, 2].map(outer)) + String(Reflect.apply(outer, null, [3])) + `${outer(4)}`",
        "[[1,9001,5000],[2,9002,5000]]3,9003,50004,9004,5000",
    );
}

#[test]
fn a_throw_after_a_long_loop_reaches_the_handler_around_the_call() {
    check(
        "const spin = n => { let r = 0; for (let i = 0; i < n; i++) r += i; if (n > 9000) throw new Error('at ' + r); return r; };
         const guard = n => { const tag = 'g' + n; try { return tag + spin(n); } catch (e) { return tag + e.message; } finally { spin(5000); } };
         [guard(9000), guard(9001), guard(9000)].join()",
        "g900040495500,g9001at 40504500,g900040495500",
    );
}
