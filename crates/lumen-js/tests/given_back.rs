//! Functions that give back what they were given, where the caller keeps it in a variable of its own.

#[path = "support/tiers.rs"]
mod tiers;
use tiers::check;

#[test]
fn a_parameter_that_is_put_back_unchanged_keeps_its_value() {
    check(
        "function num(v) { return typeof v === 'number' ? v : typeof v === 'string' ? v.length : 1; }
         function id(v) { return v; }
         function counted(o, n) {
           n = num(n);
           for (let i = 0; i < 5; i++) o.length;
           return n;
         }
         function kept(p, q) {
           q = num(q);
           let i = 0;
           while (true) { if (i++ >= 2) break; if (!q) p = null; }
           return p;
         }
         function same(o, a, b) {
           a = id(a); b = num(id(b));
           for (let i = 0; i < 3; i++) { if (o.x === i) a = num(a); }
           return a + b;
         }
         const seen = {};
         function note(k, i, x, want) { if (x !== want) (seen[k] ||= []).push(i); }
         for (let i = 0; i < 3000; i++) {
           note('counted', i, counted(i, i), i); note('text', i, counted('abc', 'x'.repeat(i % 7)), i % 7);
           note('kept', i, kept(i % 5 ? i : undefined, i % 97), i % 97 ? i % 5 ? i : undefined : null);
           note('same', i, same({ x: i % 4 }, i / 2, i), i / 2 + i);
         }
         JSON.stringify(seen)",
        "{}",
    );
}
