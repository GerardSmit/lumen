//! Loops inside of others, with jumps out of one that go on with another.

#[path = "support/tiers.rs"]
mod tiers;
use tiers::check;

#[test]
fn a_jump_out_of_a_loop_goes_on_with_the_loop_it_names() {
    check(
        "function count(rows, v) {
             let r = -1, found = 0, c = 0, other = 0;
             outer: while (true) {
                 r++;
                 if (r >= rows.length) return found + other / 1000;
                 const row = rows[r];
                 c = 0;
                 while (true) {
                     if (c >= row.length) break;
                     if (row[c] === v) { found++; c++; if (c > 1) continue outer; }
                     else { other++; c++; }
                     if (row[c] === 9) { found += 10; c++; continue outer; }
                     other += 2;
                 }
                 found += 100;
             }
         }
         function walk(lists, least) {
             let k = 0, sum = 0, l;
             while (true) {
                 if (k === lists.length) return sum;
                 l = lists[k++];
                 while (l) {
                     if (l.v < least) l = l.next;
                     else { sum = sum * 2 + l.v; l = l.next; }
                 }
                 if (sum > 100000) sum -= 100000;
             }
         }
         function deep(n) {
             let i = 0, s = 0;
             a: while (true) {
                 if (i++ > n) return s;
                 let j = 0;
                 b: while (true) {
                     if (j++ > n) { s += 1000; continue a; }
                     let k = 0;
                     while (true) {
                         if (k++ > n) { s += 100; continue b; }
                         if ((i + j + k) % 7 === 0) { s += 10; continue a; }
                         if ((i * j + k) % 5 === 0) { s++; continue b; }
                         if (i * j * k === 24) break a;
                         s += 0.5;
                     }
                 }
             }
             return -s;
         }
         const rows = [[7, 7, 7], [1, 7, 7], [1, 2, 3], [], [7], [9, 9, 7, 7], [1, 9, 7, 1]];
         const list = (...vs) => vs.reduceRight((next, v) => ({ v, next }), null);
         const lists = [list(1, 5, 2, 8), list(), list(9), list(1, 1), list(3, 4, 5)];
         const seen = [[], [], []];
         function note(k, x) { if (!seen[k].includes(x)) seen[k].push(x); }
         for (let i = 0; i < 6000; i++) { note(0, count(rows, 7)); note(1, walk(lists, 3)); note(2, deep(i % 4) + deep(5)); }
         JSON.stringify(seen)",
        "[[324.018],[385],[1034,2237.5,1064,977]]",
    );
}

#[test]
fn a_load_stays_behind_what_a_loop_inside_found_out() {
    check(
        "function fill(p, ...rest) {
             let i = 0;
             while (i++ < 6) {
                 let j = 0;
                 while (true) {
                     if (j++) break;
                     p -= '12'.length;
                     rest[i] = size = rest.length;
                 }
                 last = i;
             }
             return p + rest.length * 100 + size + last / 10;
         }
         size = 0; last = 0; wrong = 0;
         for (i = 0; i < 3000; i++) if (fill(i) !== i - 12 + 700 + 6 + 0.6) wrong++;
         wrong",
        "0",
    );
}

#[test]
fn loops_of_a_function_made_where_it_is_called() {
    check(
        "function num(v) { return v === 'string' ? length : v ? 1 : 0; }
         function twice(p, q, r, s) {
             g = x => {
                 for (var i = 1; i >= 0; i -= 1) {
                     for (var j = 3; j >= 0; j -= 2) { var a = [num(q)]; p = s; }
                     x *= -r | 0;
                 }
                 return x;
             };
             switch (0) { case 0: return g(); }
         }
         wrong = 0;
         for (i = 0; i < 3000; i++) if (!Number.isNaN(twice())) wrong++;
         wrong",
        "0",
    );
}
