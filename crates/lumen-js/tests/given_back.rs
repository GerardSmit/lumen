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

#[test]
fn a_number_given_back_stays_in_a_variable_that_may_hold_anything() {
    check(
        "function num(v) { return typeof v === 'number' ? v : typeof v === 'string' ? v.length : v ? 1 : 0; }
         function first(list, p, q, name) {
           list = [1, 2, 3];
           p = num(p);
           list[0] = 1;
           if (name === 'none') p = q;
           if (name !== `p${p}q`) for (let i = 0; i < list.length; i++) name += i;
           return p;
         }
         function second(list, p, q) {
           list = [1, 2, 3];
           p = num(p);
           list[0] = 1;
           switch (1) { case 'y': p = p ? 1 : q; }
           if (`p${p}q`) for (let i = 0; i < list.length; i++) last = i;
           return p;
         }
         let last = 0; const seen = {};
         function note(k, i, x, want) { if (x !== want) (seen[k] ||= []).push(i); }
         for (let i = 0; i < 3000; i++) {
           note('first', i, first(0, i / 2, {}, 'k'), i / 2); note('second', i, second(0, i, {}), i);
         }
         JSON.stringify(seen)",
        "{}",
    );
}
