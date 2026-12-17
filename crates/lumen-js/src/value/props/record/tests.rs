use crate::value::Value;
use crate::test_mode::Mode;
use crate::Engine;

#[lumen_bind::module(name = "records")]
mod records {
    #[record]
    pub struct Vector {
        x: f64,
        #[name("y")]
        second: f32,
        z: f64,
    }

    #[record]
    pub struct Other {
        z: f64,
        x: f64,
        y: f64,
    }

    #[record]
    pub struct Color {
        red_value: f64,
        green: f64,
        blue: f64,
        #[name("a")]
        alpha: f64,
    }

    #[op]
    pub fn color(v: Color) -> Color {
        v
    }

    #[record]
    pub struct Matrix {
        a: f64,
        b: f64,
        c: f64,
        d: f64,
        tx: f64,
        ty: f64,
    }

    #[op]
    pub fn matrix(v: Matrix) -> Matrix {
        v
    }

    #[op]
    pub fn copy(v: Vector) -> Vector {
        v
    }

    #[op]
    pub fn code(v: Vector) -> f64 {
        v.x * 100. + v.second as f64 * 10. + v.z
    }

    #[op]
    pub fn other(v: Other) -> f64 {
        v.z * 100. + v.x * 10. + v.y
    }

    #[op]
    pub fn reorder(v: Other) -> Other {
        v
    }
}

fn engine(mode: Mode) -> Engine {
    let mut e = mode.engine(0);
    assert!(e.define_module::<records::Module>().is_ok());
    e
}

fn eval(e: &mut Engine, src: &str) -> Value {
    e.eval_value(src)
        .expect("parse")
        .ok()
        .unwrap_or_else(|| panic!("threw: {src}"))
}

fn check(e: &mut Engine, src: &str) {
    assert!(matches!(eval(e, src), Value::Bool(true)), "{src}");
}

fn packed(e: &mut Engine, src: &str, expected: bool) {
    let Value::Obj(o) = eval(e, src) else {
        panic!("expected a record")
    };
    let b = o.borrow();
    assert_eq!(b.props.entries.is_packed_record(), expected, "{src}");
    if expected {
        assert_eq!(b.props.record_slots().len(), b.props.iter_named().count());
        let c = b.props.census();
        assert_eq!((c.entries_len, c.entries_cap), (0, 0));
        assert_eq!(c.named_len, b.props.record_slots().len());
    }
}

#[test]
fn three_coordinates_fit_the_narrow_inline_class() {
    use crate::value::{heap::SlotClass, Property};
    use lumen_vm::table::entry_vec::InlineRecord;
    let slots = size_of::<InlineRecord>().div_ceil(size_of::<Property>());
    let packed = SlotClass::inline_for(slots).size();
    let ordinary = SlotClass::inline_for(3).size();
    eprintln!("JS three-field box: {ordinary} bytes, packed: {packed} bytes");
    assert!(packed <= ordinary);
    if cfg!(target_pointer_width = "64") {
        assert!(packed < ordinary);
    }
}

#[test]
fn defaulted_argument_packs_its_prefix_and_rechecks_inheritance() {
    use crate::embed_convert::{ArgCx, JsHost};
    use lumen_bind::{Field, RecordHost};
    static FIELDS: [Field; 3] = [
        Field::new("x", "x"),
        Field::new("y", "y"),
        Field::new("z", "z"),
    ];
    fn read(e: &mut Engine, v: &Value) -> Option<[f64; 3]> {
        let cx = ArgCx::new(e.ctx(), &Value::Undefined, &[], &records::code::DESC);
        JsHost::try_read_floats(&cx, v, &FIELDS, Some([0., 0., 17.]))
    }

    let e = &mut engine(Mode::default());
    let p = eval(e, "globalThis.p = {x: 1, y: 2}; p");
    assert_eq!(read(e, &p), Some([1., 2., 17.]));
    packed(e, "p", true);
    eval(e, "Object.prototype.z = 8");
    assert_eq!(read(e, &p), None);
    check(e, "records.code(p) === 128");
    eval(e, "delete Object.prototype.z");
    assert_eq!(read(e, &p), Some([1., 2., 17.]));
    packed(e, "p.z = 5; p", true);
    assert_eq!(read(e, &p), Some([1., 2., 5.]));
    let other = eval(e, "globalThis.other = {cols:1, rows:2}; other");
    assert_eq!(read(e, &other), Some([0., 0., 17.]));
    packed(e, "other", false);
}

#[test]
fn byte_views_never_switch_to_record_defaults() {
    use crate::embed_convert::{ArgCx, JsHost};
    use lumen_bind::{Kind, RecordHost};
    let e = &mut engine(Mode::default());
    eval(
        e,
        "const buf = new ArrayBuffer(12, {maxByteLength: 24});
         const floats = new Float32Array(buf, 0, 3), view = new DataView(buf, 4, 8);
         floats.x = view.x = buf.x = 1;",
    );
    for action in ["void 0", "buf.resize(2)", "buf.transfer()"] {
        eval(e, action);
        for src in ["buf", "floats", "view"] {
            let v = eval(e, src);
            let cx = ArgCx::new(e.ctx(), &Value::Undefined, &[], &records::code::DESC);
            assert_eq!(JsHost::kind(&cx, &v), Kind::Bytes, "{src} after {action}");
        }
    }
}

#[test]
fn cold_literal_promotes_in_place_on_first_use() {
    let e = &mut engine(Mode::Bytecode);
    e.set_tier(crate::bytecode::Tier::Interp);
    packed(e, "globalThis.orig = {x: 1, y: 2, z: 3}; orig", false);
    packed(e, "globalThis.ref = orig; records.code(orig); orig", true);
    check(e, "ref === orig && records.other(ref) === 312");
    packed(e, "globalThis.next = {x: 4, y: 5}; next", true);
    packed(e, "next.z = 6; next", true);
    check(e, "records.code(next) === 456");
    packed(
        e,
        "globalThis.frozen = Object.freeze({x:1, z:2, y:3}); records.code(frozen); frozen",
        false,
    );
    check(e, "!Reflect.set(frozen,'x',9) && frozen.x === 1");
}

#[test]
fn trained_literals_and_native_returns_keep_identity_and_presence() {
    let e = &mut engine(Mode::Bytecode);
    packed(
        e,
        "globalThis.make = (x, y, z) => ({x, y, z}); make(1,2,3)",
        false,
    );
    check(e, "records.code(make(1,2,3)) === 123");
    packed(e, "make(1,2,3)", true);
    packed(e, "make(1,'string',3)", false);
    check(
        e,
        "make(1,'string',3).z === 3 && make(1,'string',3).y === 'string'",
    );
    packed(e, "globalThis.p = ((x, y) => ({x, y}))(1, 2); p", true);
    check(
        e,
        "!Object.hasOwn(p,'z') && !('z' in p) && Object.keys(p).join() === 'x,y'",
    );
    packed(e, "globalThis.alias = p; p.z = 3; p", true);
    check(
        e,
        "alias === p && records.code(alias) === 123 && records.other(alias) === 312",
    );
    packed(e, "globalThis.q = records.copy(p); q", true);
    check(e, "q !== p && Object.getPrototypeOf(q) === Object.prototype && JSON.stringify(q) === '{\"x\":1,\"y\":2,\"z\":3}'");
    packed(e, "alias.z = undefined; p", true);
    check(e, "p.z === undefined && 'z' in p && Object.hasOwn(p,'z') && Object.keys(p).join() === 'x,y,z'");
    check(
        e,
        "delete p.z && !('z' in alias) && (p.z = 6, records.code(alias) === 126)",
    );
    check(
        e,
        "delete q.y && (q.y = 4, Object.keys(q).join() === 'x,z,y') && records.code(q) === 143",
    );
}

#[test]
fn layout_uses_binding_names_and_handles_wide_records() {
    let e = &mut engine(Mode::default());
    packed(
        e,
        "globalThis.c = records.color({a:4, green:2, redValue:1, blue:3}); c",
        true,
    );
    check(e, "Object.keys(c).join() === 'redValue,green,blue,a' && Object.values(c).join() === '1,2,3,4'");
    packed(e, "c.extra = 5; c", false);
    check(e, "c.extra === 5 && records.color(c).a === 4");
    packed(
        e,
        "globalThis.m = records.matrix({ty:6, tx:5, d:4, a:1, c:3, b:2}); m",
        false,
    );
    check(e, "Object.values(m).join() === '1,2,3,4,5,6'");
    check(
        e,
        r#"
        (() => {
            let errors = 0;
            for (const p of [{x:1, y:2}, {x:1, y:2, z:undefined}, {x:1, y:2, z:'3'}]) {
                try { records.code(p); } catch (e) { if (e instanceof TypeError) ++errors; }
            }
            return errors === 3;
        })()
    "#,
    );
}

#[test]
fn output_cache_boundaries_and_special_properties() {
    use crate::embed_convert::JsHost;
    use lumen_bind::{Field, RecordHost};
    static ONE: [Field; 1] = [Field::new("x", "x")];
    static TWO: [Field; 2] = [Field::new("x", "x"), Field::new("y", "y")];
    static LENGTH: [Field; 2] = [Field::new("x", "x"), Field::new("length", "length")];
    let e = &mut engine(Mode::Bytecode);
    let Some(Value::Obj(single)) = JsHost::try_write_floats(e.ctx(), &ONE, [1.]) else {
        panic!("one-field result")
    };
    assert!(!single.borrow().props.packed_record());
    for i in 0..2 {
        let Some(Value::Obj(pair)) = JsHost::try_write_floats(e.ctx(), &TWO, [i as f64, 2.]) else {
            panic!("two-field result")
        };
        assert!(pair.borrow().props.packed_record());
        assert_eq!(pair.borrow().props.float_at(0), Some(i as f64));
        assert!(JsHost::try_write_floats(e.ctx(), &LENGTH, [0., 1.]).is_none());
    }
}

#[test]
fn returned_templates_check_the_field_list_even_at_the_same_width() {
    let e = &mut engine(Mode::default());
    check(
        e,
        r#"
        (() => {
            const p = {x: 1, y: 2, z: 3};
            for (let i = 0; i < 2500; ++i) {
                const v = (i & 1 ? records.copy : records.reorder)(p);
                if (Object.keys(v).join() !== (i & 1 ? "x,y,z" : "z,x,y")) return false;
                if (v.x !== 1 || v.y !== 2 || v.z !== 3) return false;
                v.x = 9;
            }
            return p.x === 1;
        })()
        "#,
    );
    packed(e, "records.reorder({x:1, y:2, z:3})", true);
}

#[test]
fn accessors_proxies_descriptors_and_reentrancy() {
    let e = &mut engine(Mode::default());
    packed(
        e,
        "globalThis.r = records.copy({y: 2, z: 3, x: 1}); r",
        true,
    );
    check(
        e,
        r#"
        (() => {
            const d = Object.getOwnPropertyDescriptor(r, 'y');
            if (!d.writable || !d.enumerable || !d.configurable || d.value !== 2) return false;
            const log = [];
            Object.defineProperty(r, 'x', {get() {
                log.push('get');
                r.y = records.code({x:0, y:0, z:4});
                return 1;
            }});
            const proxy = new Proxy(r, {get(t,k) { log.push(k); return t[k]; }});
            if (records.code(proxy) !== 143 || log.join() !== 'x,get,y,z') return false;
            delete r.x;
            Object.setPrototypeOf(r, {x: 8});
            if (records.code(r) !== 843) return false;
            const s = records.copy(r);
            Object.freeze(s);
            if (!Object.isFrozen(s) || Reflect.set(s, 'y', 0) || records.code(s) !== 843) return false;
            let seen = '';
            try {
                records.code({get x() { seen += 'x'; throw 17; }, get y() { seen += 'y'; }});
            } catch (e) { return e === 17 && seen === 'x'; }
            return false;
        })()
    "#,
    );
}

#[test]
fn packed_words_preserve_numbers_and_expand_for_references() {
    let e = &mut engine(Mode::default());
    packed(
        e,
        "globalThis.v = records.copy({x: -0, y: Infinity, z: NaN}); v",
        true,
    );
    check(
        e,
        "Object.is(v.x, -0) && v.y === Infinity && Number.isNaN(v.z)",
    );
    check(e, "v.x = 1 + Number.EPSILON; v.y = 1.1; records.copy(v).x === v.x && records.copy(v).y === Math.fround(v.y)");
    packed(e, "v.x = false; v.y = null; v.z = undefined; v", true);
    check(e, "v.x === false && v.y === null && v.z === undefined");
    packed(e, "v.z = {n: 42, cycle: v}; v", false);
    e.collect_garbage();
    check(e, "v.z.n === 42 && v.z.cycle === v && ({...v}).z === v.z");
    check(
        e,
        "v[1] = 'a'; v[Symbol.for('k')] = 7; v[1] === 'a' && v[Symbol.for('k')] === 7",
    );
}

#[test]
fn hot_creation_keeps_numeric_prefixes_and_guards_the_transition() {
    let e = &mut engine(Mode::default());
    check(
        e,
        r#"
        function prefix(x) { return {x, y: 2}; }
        function add(p, z) { p.z = z; return p; }
        function fourth(p) { p.w = 4; return p; }
        records.code({x:1, y:2, z:3});
        (() => {
            for (let i = 0; i < 5000; ++i) {
                const p = prefix(i);
                if (add(p, i) !== p || fourth(p) !== p || p.z !== i || p.w !== 4) return false;
            }
            return true;
        })()
        "#,
    );
    packed(e, "globalThis.a = fourth(add(prefix(1), 3)); a", true);
    check(
        e,
        "Object.keys(a).join() === 'x,y,z,w' && records.code(a) === 123",
    );
    packed(e, "a.fifth = 5; a", false);
    check(e, "a.w === 4 && a.fifth === 5 && records.code(a) === 123");
    packed(e, "globalThis.v = add(prefix(1), {key:42}); v", false);
    e.collect_garbage();
    check(
        e,
        r#"
        (() => {
            if (v.z.key !== 42) return false;
            if (Object.hasOwn(add(Object.preventExtensions(prefix(2)), 3), "z")) return false;
            let seen = 0;
            try {
                Object.defineProperty(Object.prototype, "z", {
                    set(n) { seen += n; }, configurable: true
                });
                if (Object.hasOwn(add(prefix(3), 9), "z") || seen !== 9) return false;
            } finally {
                delete Object.prototype.z;
            }
            return add(prefix(4), 5).z === 5;
        })()
        "#,
    );
}

#[test]
fn hot_sites_check_the_actual_callee_layout_and_storage() {
    for mode in [
        Mode::Bytecode,
        #[cfg(feature = "jit")]
        Mode::Hot,
        #[cfg(feature = "jit")]
        Mode::Eager,
    ] {
        let e = &mut engine(mode);
        check(
            e,
            r#"
            (() => {
                function invoke(f, v) { return f(v); }
                function change(v, x) { v.x = x; return v.x; }
                const ordinary = {x: 1, y: 2, z: 3}, compact = records.copy({x:1, y:2, z:3});
                for (let i = 0; i < 5000; ++i) {
                    if (change(compact, i) !== i || invoke(records.code, compact) !== 100*i + 23) return false;
                }
                if (change(ordinary, 5) !== 5 || invoke(records.other, ordinary) !== 352) return false;
                if (invoke(v => v.y, compact) !== 2 || invoke(records.code, {z:3, x:1, y:2}) !== 123) return false;
                if (change(compact, {k: 8}).k !== 8 || change(compact, 7) !== 7) return false;
                Object.defineProperty(compact, "x", {writable: false});
                return change(compact, 9) === 7 && invoke(records.code, compact) === 723;
            })()
        "#,
        );
    }
}
