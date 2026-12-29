//! Loops over the values a function was passed, which compiled code runs through without a list of them, and copies of
//! long lists, which borrow their elements.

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

#[test]
fn copies_of_long_lists_stay_apart_whatever_changes() {
    check(
        "function make(n) { return Array.from({ length: n }, (_, i) => ({ id: i, me: null })); }
         function sum(l) { let s = 0; for (let i = 0; i < l.length; i++) { const x = l[i]; s += x === undefined ? 7 : typeof x === 'object' ? x.id : typeof x === 'number' ? x : x.length; } return s; }
         function churn(k) { let keep = null; for (let i = 0; i < k; i++) { const a = { id: i, me: null }, b = { id: i, me: a }; a.me = b; keep = a; } return keep.id; }
         const ways = {
             push(l, r) { l.push({ id: r }); l.push({ id: r + 1 }, r); }, pop(l) { return l.pop().id + l.pop().id; }, shift(l) { return l.shift().id; }, unshift(l, r) { l.unshift({ id: r }); },
             set(l, r) { l[r % l.length] = { id: r }; }, sets(l, r) { for (let i = 0; i < 12; i++) l[(r + i * 5) % l.length] = { id: r + i }; }, number(l, r) { l[r % l.length] = r; }, text(l, r) { l[r % l.length] = 't' + r; },
             splice(l, r) { return sum(l.splice(r % 60, 3, { id: r })); }, grow(l, r) { l.splice(r % 60, 1, { id: r }, { id: 2 }, { id: 3 }); }, reverse(l) { l.reverse(); }, sort(l) { l.sort((a, b) => (b.id | 0) - (a.id | 0)); },
             fill(l, r) { l.fill({ id: r }, 5, 20); }, cut(l) { l.length = 70; }, empty(l) { l.length = 0; }, longer(l) { l.length += 5; }, remove(l, r) { delete l[r % l.length]; }, within(l) { l.copyWithin(3, 10, 40); },
             own(l) { l[1].me = l; l.push(l[1]); }, freeze(l) { Object.freeze(l); },
         };
         const copies = { slice: (l) => l.slice(), part: (l) => l.slice(1, -1), spread: (l) => [...l], more: (l) => [...l, 1, 'x', ...l.slice(0, 70)], concat: (l) => l.concat(l, [3]), from: (l) => Array.from(l), rest: (l) => { const [, ...b] = l; return b; } };
         const all = [];
         for (const how in copies) {
             let total = 0;
             for (const name in ways) for (let r = 0; r < 12; r++) {
                 const l = make(100), a = copies[how](l), b = copies[how](a), c = copies[how](b);
                 total += ways[name]([l, a, b][r % 3], r) | 0;
                 if (r % 5 === 0) churn(300);
                 if (name !== 'freeze') ways[name](c, r + 1);
                 total += sum(l) + 3 * sum(a) + 5 * sum(b) + 7 * sum(c) + l.length + a.length + b.length + c.length;
             }
             all.push(total);
         }
         let kept = make(200), chain = [];
         for (let r = 0; r < 400; r++) { const next = kept.slice(r % 2); next.push({ id: r, me: next }); if (r % 3 === 0) next[r % 50] = { id: -r, me: kept }; chain.push(next); if (chain.length > 5) chain.shift(); kept = next; churn(50); }
         all.push(kept.length, ...chain.map(sum));
         all.join(' ')",
        "18170915 17431851 18170915 36527347 91543063 18170915 18174563 400 73373 73329 73528 73926 74243",
    );
}
