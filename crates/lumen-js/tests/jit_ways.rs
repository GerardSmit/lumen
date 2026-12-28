//! Ways through a function that leave unlike things in a variable: objects of different kinds, or a text and
//! something else. What each way knows of its own holds for that one alone.

#[path = "support/tiers.rs"]
mod tiers;
use tiers::check;

#[test]
fn objects_of_several_classes_keep_their_own_fields_and_methods() {
    check(
        r#"
        class A { constructor(v) { this.v = v; } get() { return this.v; } kind() { return "A"; } }
        class B extends A { constructor(v) { super(v); this.w = v + 1; } get() { return this.v + this.w; } kind() { return "B"; } }
        class C { constructor(v) { this.w = v; this.v = -v; } get() { return this.w * 3; } kind() { return "C"; } }
        const kept = [];
        function two(n) {
            let s = 0;
            for (let i = 0; i < n; i++) {
                const o = i & 1 ? new B(i) : new A(i);
                s += o.get() + o.v;
            }
            return s;
        }
        function three(n) {
            let s = 0;
            for (let i = 0; i < n; i++) {
                let o;
                if (i % 3 === 0) o = new A(i);
                else if (i % 3 === 1) o = new B(i);
                else o = new C(i);
                o.v += 2;
                s += o.get();
                if (i % 50 === 49) kept.push(o);
                if (o.kind() === "C") s -= o.w;
            }
            return s;
        }
        function make(k, v) { return k ? new B(v) : new C(v); }
        function returned(n) {
            let s = 0;
            for (let i = 0; i < n; i++) {
                const o = make(i % 5 < 2, i);
                s += o.get() + (o instanceof A ? 1 : 0) + ("w" in o ? 0 : 1000);
            }
            return s;
        }
        function carried(n) {
            let last = new A(1), s = 0;
            for (let i = 0; i < n; i++) {
                s += last.get();
                last = i & 2 ? new C(i) : new B(last.v & 7);
            }
            return s + last.kind();
        }
        function some(n) {
            let s = 0;
            for (let i = 0; i < n; i++) {
                const o = i % 7 ? new A(i) : null;
                s += o ? o.get() : -1;
                const p = i & 1 ? { v: i } : i;
                s += typeof p === "number" ? p : p.v;
            }
            return s;
        }
        let out;
        for (let k = 0; k < 40; k++) out = [two(101), three(100), returned(100), carried(100), some(100)];
        out.push(kept.length, kept.slice(0, 2).map(o => o.kind() + o.v + "," + o.w).join(";"), kept[0] === kept[2]);
        out.join("|")
        "#,
        "12650|8384|13010|7621C|9150|80|B51,50;A101,undefined|false",
    );
}

#[test]
fn texts_grow_by_what_each_way_adds() {
    check(
        r#"
        function build(n) {
            let t = "";
            for (let i = 0; i < n; i++) t += i + (i % 3 === 0 ? "a" : `${i * 0.5}:`);
            return t;
        }
        function mixed(n, parts) {
            let t = "x", u = "";
            for (let i = 0; i < n; i++) {
                t += parts[i % parts.length];
                u += `<${parts[i % parts.length]}|${-i}>`;
                if (i % 40 === 39) { u = u.slice(-9); }
            }
            return t.length + ":" + u;
        }
        function twice(n) {
            let t = "ab";
            for (let i = 0; i < n; i++) t += t.length < 4000 ? t : i;
            return t.length;
        }
        function shared(n) {
            const all = [];
            let t = "";
            for (let i = 0; i < n; i++) { t += i % 10; if (i % 25 === 0) all.push(t); t += "é"; }
            return all.map(s => s.length).join() + all[1].slice(-3);
        }
        function halves(n) {
            let t = "";
            for (let i = 0; i < n; i++) { t += "\ud83d"; t += "\ude00"; }
            return t.length + "," + t.codePointAt(2 * n - 2) + "," + [...t].length;
        }
        const parts = ["p", 7, -0, 1e21, 0.1, NaN, "", "żółw", null, undefined, true, "q".repeat(70)];
        let out;
        for (let k = 0; k < 40; k++) out = [build(30), mixed(130, parts), twice(60), shared(80), halves(60)];
        out.join("/")
        "#,
        "0a10.5:21:3a42:52.5:6a73.5:84:9a105:115.5:12a136.5:147:15a168:178.5:18a199.5:2010:21a2211:2311.5:24a2512.5:2613:27a2814:2914.5:/1082:qqq|-119><p|-120><7|-121><0|-122><1e+21|-123><0.1|-124><NaN|-125><|-126><żółw|-127><null|-128><undefined|-129>/4194/1,51,101,1514é5/120,128512,60",
    );
}
