//! Garbage that refers to itself: what the collector finds, and what it leaves alone.

#[path = "support/tiers.rs"]
mod tiers;
use tiers::{engines, run};

const MAKE: &str = "
    const shared = { n: 0 }, watched = [], old = [];
    class Node { constructor(at) { this.at = at; this.next = this; this.shared = shared; } get twice() { return this.at * 2; } }
    function closure(at) { const big = [at, at]; let self = () => self ? big[0] + big[1] : 0; self.table = new Map([[self, big]]); return self; }
    function accessor(at) { const o = { at, get me() { return o; }, set me(v) { o.at = v; } }; o.me = at; return o; }
    function fill(n) {
        let s = 0;
        for (let i = 0; i < n; i++) {
            const all = [new Node(i), closure(i), accessor(i)];
            all.push(all, ...all);
            s += all[0].next.twice - all[1]() + all[2].me.at - i;
            if (i % 50 === 0) for (const v of all.slice(0, 3)) watched.push(new WeakRef(v));
            if (i % 500 === 0) { old.push(all[1]); all[0].kept = old; }
        }
        return s;
    }";

#[test]
fn what_only_refers_to_itself_goes_and_the_rest_stays() {
    for (name, mut engine) in engines() {
        run(&mut engine, MAKE);
        for _ in 0..4 {
            assert_eq!(run(&mut engine, "fill(6000)"), "0", "{name}");
        }
        engine.collect_garbage();
        // The closures in `old`.
        assert_eq!(run(&mut engine, "watched.filter(r => r.deref() !== undefined).length"), "48", "{name}");
        assert_eq!(run(&mut engine, "old.length + ' ' + old.reduce((s, f) => s + f() + f.table.get(f)[1], 0) + ' ' + shared.n"), "48 396000 0", "{name}");
        run(&mut engine, "old.length = 0; fill(6000)");
        assert_eq!(run(&mut engine, "old.map(f => f()).join()"), "0,1000,2000,3000,4000,5000,6000,7000,8000,9000,10000,11000", "{name}");
    }
}
