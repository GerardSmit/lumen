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

/// A variable that gets a new object in each turn has another one than before, whoever still has that.
#[test]
fn a_loop_puts_objects_in_the_place_of_others() {
    check(
        "function chain(n) { let p = { x: 0, y: 0 }; for (let i = 0; i < n; i++) p = { x: p.x + 1, y: p.y - i }; return p.x + ',' + p.y; }
         function swap(n) { let p = { x: 0, y: 1 }; for (let i = 0; i < n; i++) p = { x: p.y, y: p.x + p.y }; return p.x; }
         function held(n) {
             let p = { v: 0 }, q = null, same = 0;
             for (let i = 0; i < n; i++) { const r = p; p = { v: p.v + 1 }; if (q === r) same++; q = p; }
             return same + ',' + q.v + ',' + p.v;
         }
         function old(n) { let p = { v: 0 }, q = p; for (let i = 0; i < n; i++) { q = p; p = { v: p.v + 1 }; q.v += 10; } return q.v + ',' + p.v; }
         function some(n) { let p = { v: 0 }; for (let i = 0; i < n; i++) { if (i % 3) p = { v: p.v + i }; else p.v++; } return p.v; }
         function linked(n) { let p = { v: 0, next: null }, s = 0; for (let i = 0; i < n; i++) p = { v: i, next: p }; while (p) { s = s * 2 + p.v; p = p.next; } return s; }
         function kept(n) { const all = []; let p = { v: 0 }; for (let i = 0; i < n; i++) { all.push(p); p = { v: p.v + 2 }; } return all.map(o => o.v).join() + ':' + new Set(all).size; }
         class P { constructor(x, y) { this.x = x; this.y = y; } plus(o) { return new P(this.x + o.x, this.y + o.y); } }
         class Q extends P { constructor(x, y, z) { super(x, y); this.z = z; } }
         function points(n) { let p = new P(0, 0); for (let i = 0; i < n; i++) p = p.plus(i & 1 ? new P(i, 1) : new Q(1, i, 2)); return p.constructor.name + p.x + ',' + p.y; }
         function mixed(n) { let p = { v: 0 }; for (let i = 0; i < n; i++) p = { v: i === 7 ? 's' : p.v + 1 }; return p.v; }
         function thrown(n) { let p = { v: 0 }; try { for (;;) { p = { v: p.v + 1 }; if (p.v > n) throw p; } } catch (e) { return (e === p) + ',' + p.v; } }
         function lists(n) { let l = [0, 1]; for (let i = 0; i < n; i++) l = [l[1], l[0] + l[1]]; return l.join() + l.length; }
         [() => chain(10), () => swap(10), () => held(10), () => old(10), () => some(10), () => linked(4), () => kept(4), () => points(10), () => mixed(10), () => thrown(10), () => lists(10)]
             .map(f => { let r; for (let i = 0; i < 400; i++) r = f(); return r; }).join(' ')",
        "10,-45 55 9,10,10 19,10 31 68 0,2,4,6:4 P30,25 s11 true,11 55,892",
    );
}
