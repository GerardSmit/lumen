//! An engine that is dropped leaves no object behind, whatever its compiled code kept.

#[path = "support/tiers.rs"]
mod tiers;
use tiers::{engines, run};

const PROGRAMS: &[(&str, &str)] = &[
    ("plain class", "class M { count = 0; } const all = []; for (let i = 0; i < 128; i++) { const m = new M(); m.count = i; all.push(m); } all.length"),
    ("accessor field", "class M { accessor count = 0; } const all = []; for (let i = 0; i < 128; i++) { const m = new M(); m.count = i; all.push(m); } all.length"),
    ("private field", "class M { #c = 0; get count() { return this.#c; } set count(v) { this.#c = v; } } const all = []; for (let i = 0; i < 128; i++) { const m = new M(); m.count = i; all.push(m); } all.length"),
    ("derived class", "class B { id = 0; constructor() { this.made = true; } } class M extends B { count = 0; } const all = []; for (let i = 0; i < 128; i++) { const m = new M(); m.count = i; all.push(m); } all.length"),
    ("class decorator", "const seen = []; const entity = (n) => (v, c) => { seen.push(n, c.name); return v; }; @entity('a') class M { count = 0; } const all = []; for (let i = 0; i < 128; i++) { const m = new M(); m.count = i; all.push(m); } all.length"),
    ("field decorator", "const sync = (v, c) => ({ get() { return v.get.call(this); }, set(x) { v.set.call(this, x); }, init(x) { return x; } }); class M { @sync accessor count = 0; } const all = []; for (let i = 0; i < 128; i++) { const m = new M(); m.count = i; all.push(m); } all.length"),
    ("both decorators", "const kinds = new Map(), ids = new WeakMap(); const entity = (n) => (v, c) => { kinds.set(n, { v, fields: c.metadata }); }; const sync = (v, c) => { c.addInitializer(function () { ids.set(this, c.name); }); return { get() { return v.get.call(this); }, set(x) { v.set.call(this, x); if (this.owner) this.owner.dirty = true; } }; }; class E { owner = null; } @entity('a') class M extends E { @sync accessor count = 0; } const net = { entities: [], spawn(e) { e.owner = this; this.entities.push(e); } }; for (let i = 0; i < 128; i++) { const m = new M(); m.count = i; net.spawn(m); } const frame = () => net.entities[0].count++; frame(); net.entities.length"),
    ("collections in a circle", "const all = []; for (let i = 0; i < 128; i++) { const m = new Map(), s = new Set([m]); m.set(s, { m }); all.push(s); } all.length"),
    ("weak collections in a circle", "const all = []; for (let i = 0; i < 128; i++) { const w = new WeakMap(), s = new WeakSet(), k = { w }; w.set(k, w); w.set(s, k); s.add(k); all.push(k); } all.length"),
    ("a chain of maps", "let m = null; for (let i = 0; i < 100000; i++) m = new Map([[i, m]]); m = null; 128"),
    ("closures", "const all = []; for (let i = 0; i < 128; i++) { const o = { i }; o.f = () => o.i; all.push(o); } all.reduce((s, o) => s + o.f(), 0) > 0 ? 128 : 0"),
];

#[test]
fn a_dropped_engine_leaves_no_object() {
    let mut left = Vec::new();
    for &(program, source) in PROGRAMS {
        for n in 0..engines().count() {
            // Another thread has a heap of its own.
            let (name, objects) = std::thread::Builder::new().stack_size(64 << 20).spawn(move || {
                let heap = lumen_js::HeapStats::current();
                let before = heap.live_objects();
                let (name, mut engine) = engines().nth(n).unwrap();
                for _ in 0..20 {
                    assert_eq!(run(&mut engine, &format!("{{ {source} }}")), "128", "{program}, {name}");
                }
                drop(engine);
                (name, heap.live_objects() as i64 - before as i64)
            }).unwrap().join().unwrap();
            if objects != 0 { left.push(format!("{program}, {name}: {objects}")); }
        }
    }
    assert!(left.is_empty(), "{left:#?}");
}
