//! Private members on every tier: their names are new each time a class runs, and only the object
//! that got them has them.

#[path = "support/tiers.rs"]
mod tiers;
use tiers::check;

#[test]
fn fields_and_methods_in_hot_code() {
    check(
        "class Counter {
            #n = 0; #step; #last = null;
            constructor(step) { this.#step = step; }
            #add(k) { this.#n += k * this.#step; return this; }
            tick(k) { this.#add(k); this.#last = 'k' + k; return this.#n; }
            get last() { return this.#last; }
            sum(n) { let t = 0; for (let i = 0; i < n; i++) { t += this.#n; this.#n = i & 7; } return t; }
         }
         const a = new Counter(2), b = new Counter(3);
         let s = 0;
         for (let i = 0; i < 5000; i++) s += a.tick(i & 3) + b.tick(1);
         [s, a.last, b.last, a.sum(5000), a.sum(8)].join()",
        "75002500,k3,k1,32493,28",
    );
}

#[test]
fn the_store_of_a_value_is_seen_by_the_next_read() {
    check(
        "class Pair {
            #a = 1; #b = 'x';
            swap(other) { const a = this.#a; this.#a = other.#b; other.#b = a; return this.#a; }
            both() { return `${typeof this.#a}:${this.#a}/${typeof this.#b}:${this.#b}`; }
            twice(v) { this.#a = v; const x = this.#a; this.#a = [x]; return this.#a[0] === v; }
         }
         const p = new Pair, q = new Pair;
         for (let i = 0; i < 4001; i++) { p.swap(q); p.swap(p); }
         let all = true;
         for (let i = 0; i < 4000; i++) all = p.twice(i % 3 ? i : 's' + i) && all;
         [q.both(), all].join()",
        "number:1/string:x,true",
    );
}

#[test]
fn a_class_that_runs_again_has_other_names() {
    check(
        "const make = tag => class {
            #v = tag;
            read() { return this.#v; }
            write(v) { this.#v = v; return this.#v; }
            static has(o) { return #v in o; }
            static of(o) { return o.#v; }
         };
         const classes = Array.from({ length: 9 }, (_, i) => make('t' + i));
         const objects = classes.map(C => new C);
         const out = [];
         for (let turn = 0; turn < 400; turn++)
            for (let i = 0; i < 9; i++) {
                const o = objects[i];
                if (o.read() !== 't' + i || o.write(turn) !== turn || o.write('t' + i) !== 't' + i) out.push('wrong ' + i);
                for (const C of [classes[i], classes[(i + 1) % 9]]) {
                    let got;
                    try { got = C.of(o); } catch (e) { got = e.name; }
                    const own = C === classes[i];
                    if (C.has(o) !== own || got !== (own ? 't' + i : 'TypeError')) out.push('brand ' + i);
                }
            }
         out.length + ''",
        "0",
    );
}

#[test]
fn only_the_object_itself_has_them() {
    check(
        "class Base {
            #v = 7;
            static #s = 1;
            read() { return this.#v; }
            write(v) { this.#v = v; }
            static next() { return ++this.#s; }
         }
         class Derived extends Base {}
         const o = new Base, heir = Object.create(o), plain = { read: o.read };
         const attempt = f => { try { return f(); } catch (e) { return e.name; } };
         let seen = new Set;
         for (let i = 0; i < 3000; i++) {
            o.write(i);
            seen.add([
                o.read() === i,
                attempt(() => heir.read()), attempt(() => heir.write(1)), attempt(() => plain.read()),
                attempt(() => Base.next()) === i + 2, attempt(() => Derived.next()),
                attempt(() => o.read.call(1)), new Derived().read(),
            ].join());
         }
         [...seen].join('|')",
        "true,TypeError,TypeError,TypeError,true,TypeError,TypeError,7",
    );
}

#[test]
fn frozen_objects_keep_private_fields_writable() {
    check(
        "class Box { #v = 0; bump() { return ++this.#v; } }
         const b = Object.freeze(new Box);
         let r; for (let i = 0; i < 3000; i++) r = b.bump();
         r + ',' + Object.keys(b).length",
        "3000,0",
    );
}
