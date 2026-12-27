//! Array patterns take values from lists, texts, Maps, Sets and iterators as the protocol does, also where no
//! iterator is made for it.

#[path = "support/tiers.rs"]
mod tiers;
use tiers::check;

#[test]
fn first_values_of_what_the_language_goes_over() {
    check(
        "const out = [];
         const l = [1, 2, 3], m = new Map([['a', 1], ['b', 2]]), s = new Set([7, 8, 9]);
         (function () { let r; for (let i = 0; i < 1500; i++) { const [a, b] = m, [c] = s, [d, e] = m.keys(), [f] = m.values(), [g, h] = l.entries(), [j, k] = l.keys(), [n, , o] = l.values(), [p, q, t, u] = l; r = [a, b, c, d, e, f, g, h, j, k, n, o, p, q, t, u].join(); } out.push(r); })();
         (function () { let r; for (let i = 0; i < 1500; i++) { const [a, b] = 'xyz', [c, d] = new Uint8Array([4]), [e] = new Map(), [f] = [].values(), [g] = new Set().entries(); r = [a, b, c, d, e, f, g].join(); } out.push(r); })();
         out.join('  ')",
        "a,1,b,2,7,a,b,1,0,1,1,2,0,1,1,3,1,2,3,  x,y,4,,,,",
    );
}

/// An iterator that a pattern took values from goes on behind them, and stays done once it was.
#[test]
fn iterators_go_on_behind_the_values() {
    check(
        "const out = [];
         const l = [1, 2, 3], m = new Map([['a', 1], ['b', 2]]);
         (function () { let r; for (let i = 0; i < 1500; i++) { const it = m.entries(), [x] = it, y = it.next(), li = l.values(), [z] = li, w = li.next().value, [v, u] = li; r = [x[0], y.value[0], z, w, v, u, li.next().done].join(); } out.push(r); })();
         (function () { let r; for (let i = 0; i < 1500; i++) { const g = [1], gi = g.values(), [a, b] = gi, s = new Set([1]), si = s.values(), [c, d] = si; g.push(5); s.add(2); r = [a, b, c, d, gi.next().done, si.next().done].join(); } out.push(r); })();
         out.join('  ')",
        "a,b,1,2,3,,true  1,,1,,true,true",
    );
}

#[test]
fn kept_array_iterators_read_entries_once_and_skip_reads_for_keys() {
    check(
        r#"
        function take(it) { const [v] = it; return v; }
        const obj = {}, a = [obj, 5];
        let out;
        for (let k = 0; k < 1500; ++k) {
            const it = a.entries(), p = take(it);
            a[1] = k;
            const q = take(it);
            p[0] = 9;
            out = [p !== q, p[1] === obj, q[0], q[1], it.next().done];
        }
        const x = [0, 7, 8], keys = x.keys(), entries = x.entries();
        let reads = 0;
        Object.defineProperty(x, 0, {get() { ++reads; return entries.next().value[1]; }});
        out.push(take(keys), reads, take(entries).join(), reads, take(entries).join());
        x.length = 1;
        out.push(take(keys), take(entries));
        x.push(6, 7, 8);
        out.push(keys.next().done, entries.next().done);
        out.join('|')
        "#,
        "true|true|1|1499|true|0|0|0,7|1|2,8|||true|true",
    );
}

#[test]
fn index_steps_read_the_live_length_without_fetching_elements() {
    check(
        r#"
        function sum(a, change) {
            let s = 0;
            for (const k of a.keys()) {
                s += k;
                if (change && k === 1) a.length = 5;
                if (change && k === 3) a.length = 2;
            }
            return s;
        }
        function collect(it) {
            const out = [];
            for (const x of it) out.push(String(x));
            return out.join(";");
        }
        let warm = 0;
        for (let i = 0; i < 800; i++) {
            const a = [7, 8, 9];
            warm += sum(a, false) + collect(a.keys()).length;
        }
        let gets = 0;
        const a = [1, 2];
        Object.defineProperty(a, 0, {get() { gets++; return 6; }});
        const n = sum(a, true), before = gets;
        [warm, n, before, sum(new Array(5), false), collect(a.entries()), gets,
         collect("a💡"), collect(new Set([9, 7])), collect([4, 3])].join("|")
        "#,
        "6400|6|0|10|0,6;1,2|1|a;💡|9;7|4;3",
    );
}

#[test]
fn what_is_left_goes_to_a_list() {
    check(
        "const out = [];
         const l = [1, 2, 3], m = new Map([['a', 1], ['b', 2]]), s = new Set([7, 8, 9]);
         (function () { let r; for (let i = 0; i < 1500; i++) { const [a, ...r1] = l, [b, ...r2] = m, [c, ...r3] = s.values(), [d, ...r4] = l.entries(), [e, ...r5] = 'xyz', [...r6] = new Uint8Array([4, 5]), [f, g, h, k, ...r7] = l; r1.push(9); r = [r1, r2, r3, r4, r5, r6, r7.length, l.length, a, b, c, d, e].join('|'); } out.push(r); })();
         out.join('  ')",
        "2,3,9|b,2|8,9|1,2,2,3|y,z|4,5|0|3|1|a,1|7|0,1|x",
    );
}

/// An iterator of the program is closed once when it was not done, and not when it was or failed.
#[test]
fn iterators_of_the_program_are_closed_as_ever() {
    check(
        "const out = [];
         let closed = 0;
         const user = (n, fails) => { let k = 0; return { [Symbol.iterator]() { return this; }, next() { if (k === fails) throw 'x'; return k < n ? { value: k++, done: false } : { value: undefined, done: true }; }, return() { closed++; return {}; } }; };
         (function () { let r; for (let i = 0; i < 1500; i++) { closed = 0; const [a, b] = user(5), c1 = closed, [c, d] = user(1), c2 = closed, [e, ...f] = user(3), c3 = closed; r = [a, b, c1, c, d, c2, e, f.length, c3].join(); } out.push(r); })();
         (function () { let r; for (let i = 0; i < 1500; i++) { closed = 0; try { const [a, ...b] = user(5, 2); r = b.length; } catch (e) { r = e + closed; } } out.push(r); })();
         (function () { function* g() { try { yield 1; yield 2; yield 3; } finally { closed++; } } let r; for (let i = 0; i < 1500; i++) { closed = 0; const [a] = g(), c1 = closed, [b, ...c] = g(); r = [a, c1, b, c.join('-'), closed].join(); } out.push(r); })();
         out.join('  ')",
        "0,1,1,0,,1,0,2,1  x0  1,1,1,2-3,2",
    );
}

/// What the program changes of the iterators of the language shows.
#[test]
fn changed_iterators_are_asked() {
    check(
        "const out = [];
         const ap = Object.getPrototypeOf([][Symbol.iterator]()), mp = Object.getPrototypeOf(new Map().entries()), m = new Map([['a', 1]]);
         (function () {
             let n = 0, r;
             const first = l => { const [a] = l, [b] = m, [c] = l.values(); return a + b[1] + c; };
             for (let i = 0; i < 1500; i++) r = first([1, 2]);
             ap.return = mp.return = function () { n++; return {}; };
             r += first([1, 2]); r += '|' + n;
             delete ap.return; delete mp.return;
             r += '|' + first([1, 2]) + '|' + n;
             out.push(r);
         })();
         (function () {
             const h = [, 2], both = () => { const [a, b] = h, [c, ...d] = h; return [a, b, c, d].join(); };
             let r;
             for (let i = 0; i < 1500; i++) r = both();
             Array.prototype[0] = 'p'; r += '|' + both(); delete Array.prototype[0];
             out.push(r);
         })();
         (function () {
             const both = l => { const [a] = l, [b, ...c] = l; return [a, b, c].join(); };
             let r;
             for (let i = 0; i < 1500; i++) r = both([1, 2, 3]);
             const next = ap.next;
             ap.next = function () { const s = next.call(this); if (!s.done) s.value *= 10; return s; };
             r += '|' + both([1, 2, 3]);
             ap.next = next;
             out.push(r + '|' + both([1, 2, 3]));
         })();
         (function () {
             const both = l => { const [a, b] = l, [c, ...d] = l; return [a, b, c, d.length].join(); };
             let r;
             for (let i = 0; i < 1500; i++) r = both([1, 2, 3]);
             const own = [1, 2, 3]; own[Symbol.iterator] = function* () { yield 'o'; };
             out.push(r + '|' + both(own));
         })();
         out.join('  ')",
        "6|3|3|3  ,2,,2|p,2,p,2  1,1,2,3|10,10,20,30|1,1,2,3  1,2,1,2|o,,o,0",
    );
}

#[test]
fn variable_spreads_keep_live_sources_and_follow_the_iterator() {
    check(
        r#"
        function spread(a) { return [...a]; }
        function copy(a, k) { return [...a.slice(k)]; }
        function keep(a, k) {
            const src = a.slice(k), alias = src, copy = [...src];
            copy[2] = null;
            alias[1] = -1;
            return [src[2].i, copy[1].i, src[1], copy[3] === src[3]].join();
        }
        const a = Array.from({length: 91}, (_, i) => ({i}));
        let x, y, z;
        for (let k = 0; k < 500; k++) {
            x = spread(a);
            y = copy(a, k % 5);
            z = keep(a, k % 5);
        }
        x[7].i = 700;
        x[8] = 0;
        const out = [x !== a, x[7] === y[3], y[3].i, a[8].i, y.pop().i, z];
        delete a[8];
        const holes = spread(a);
        out.push(8 in holes, holes[8] === undefined, holes[9].i);
        a[Symbol.iterator] = function* () { yield this[3]; yield this[2]; };
        const custom = spread(a);
        out.push(custom[0].i, custom[1].i, custom.length);
        out.join("|")
        "#,
        "true|true|700|8|90|6,5,-1,true|true|true|9|3|2|2",
    );
}

#[test]
fn spread_keeps_the_prefix_and_rechecks_each_source() {
    check(
        r#"
        function twice(xs) { return [0, ...xs, -1, ...xs]; }
        const a = [1, 2];
        let last;
        for (let k = 0; k < 1500; ++k) last = twice(a);
        const out = [last.join()];
        a.pop();
        out.push(twice(a).join(), twice([]).join());
        a[Symbol.iterator] = function* () { yield 9; yield 8; yield 7; };
        out.push(twice(a).join());
        const sparse = twice([4,,6]);
        out.push(sparse.join(), 2 in sparse, 6 in sparse);
        let reads = 0;
        const b = [0, 5];
        Object.defineProperty(b, 0, {get() { b.length = 1; return 10 + ++reads; }});
        out.push(twice(b).join(), reads);
        const c = Array.from({length: 70}, (_, k) => ({k})), copy = twice(c);
        copy[4] = null;
        out.push(copy.length, copy[75] === c[3], c[3].k, copy[141].k);
        out.join('|')
        "#,
        "0,1,2,-1,1,2|0,1,-1,1|0,-1|0,9,8,7,-1,9,8,7|0,4,,6,-1,4,,6|true|true|0,11,-1,12|2|142|true|3|69",
    );
}

#[test]
fn a_spread_cannot_take_a_reachable_buffer_or_ignore_a_new_iterator() {
    check(
        r#"
        const source = Array.from({length: 93}, (_, n) => ({n}));
        let alias, weak;
        function input(k, mode) {
            const a = source.slice(k);
            if (mode === 1) alias = a;
            if (mode === 2) weak = new WeakRef(a);
            return a;
        }
        function copy(k, mode) { return [...input(k, mode), {n: -1}]; }
        for (let k = 0; k < 300; ++k) copy(k % 7, 0);
        const first = copy(3, 1), second = copy(5, 2);
        $262.gc();
        const original = weak.deref();
        first[0] = second[0] = null;
        const out = [alias[0].n, original[0].n, first[1] === alias[1], second[1] === original[1]];
        const iterator = Array.prototype[Symbol.iterator];
        let changed;
        try {
            Array.prototype[Symbol.iterator] = function* () {
                $262.gc();
                yield this[2]; yield this[0];
            };
            changed = copy(7, 0);
        } finally {
            Array.prototype[Symbol.iterator] = iterator;
        }
        out.push(changed.length, changed[0].n, changed[1].n, changed[2].n);
        out.join()
        "#,
        "3,5,true,true,3,9,7,-1",
    );
}
