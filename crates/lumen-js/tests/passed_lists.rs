//! Loops over the values a function was passed, which compiled code runs through without a list of them.

#[path = "support/tiers.rs"]
mod tiers;
use tiers::check;

#[test]
fn loops_over_any_number_of_passed_values_see_each_once() {
    check(
        "function list() { var res = null; var a = arguments; for (var i = a.length - 1; i >= 0; i--) res = { v: a[i], n: res }; return res; }
         function show(l) { var s = 0; while (l) { s = (s * 31 + l.v) % 1000003; l = l.n; } return s; }
         function sum() { var s = 0; for (var i = 0; i < arguments.length; i++) s = s * 3 + arguments[i]; return s; }
         function find(t) { for (var i = 1; i < arguments.length; i++) if (arguments[i] === t) return i; return -1; }
         function skip() { var s = 0; for (var i = 0; i < arguments.length; i++) { if (arguments[i] % 2) continue; if (arguments[i] > 90) break; s += arguments[i] + i; } return s; }
         function raise() { var a = arguments; for (var i = 0; i < a.length; i++) a[i] = a[i] * 2 + 1; return sum.apply(null, a); }
         function swap(x, y) { var a = arguments, t = a[0]; a[0] = a[1]; a[1] = t; return x * 100 + y * 10 + a.length; }
         function cut() { var a = arguments; a.length = 2; var s = 0; for (var i = 0; i < a.length; i++) s = s * 3 + a[i]; return s; }
         function past() { var n = 0; for (var i = 0; i < arguments.length + 2; i++) if (arguments[i] === undefined) n++; return n; }
         function rest(...xs) { let s = 1; for (const x of xs) for (const y of xs) s = (s * 7 + x * y) % 1000003; return s; }
         function fixed(o) { for (var i = 0; i < 5; i++) { o.n += i; if (o.n % 11 === 0) o.hits++; } return o; }
         function two(p, q) { var s = 0; for (var i = 0; i < p.length; i++) for (var k = 0; k < q.length; k++) s = s * 2 + p[i] * q[k]; return s; }
         function round(k) {
             return [show(list()), show(list(k)), show(list(k, 1)), show(list(k, 1, 2, 3)), show(list(k, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11)),
                 sum(), sum(k), sum(k, 2, 3), find(3, 1, 2, 3, 4), find(k, 1, 2, 3), find(9, 1), skip(k, 2, 4, 5, 6), skip(2, 92, 4), raise(k, 1, 2), raise(),
                 swap(k % 10, 3), swap(1), cut(k, 1, 2, 3), past(k), past(k, undefined, 1), rest(k, 2, 3), rest(), fixed({ n: k, hits: 0 }).hits,
                 two([k, 1, 2], [3, 4]), two([], [1])];
         }
         var all = 0;
         for (var r = 0; r < 4000; r++) { var out = round(r % 97); for (var i = 0; i < out.length; i++) all = (all * 33 + (out[i] === out[i] ? out[i] : 7)) % 1000003; }
         [all, round(5).join()].join(' ')",
        "652065 0,5,156,149981,355518,0,5,54,3,-1,-1,19,2,113,0,352,NaN,16,2,3,653733,1,1,860,0",
    );
}
