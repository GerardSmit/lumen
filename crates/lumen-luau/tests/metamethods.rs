//! Metamethod dispatch and operator errors (`ops`).

mod common;
use common::*;
use lumen_luau::obj::{new_native, new_table, table, table_mut};
use lumen_luau::ops::{self, arith, concat, concat_all, eq, index, le, lt, set_index, unm};
use lumen_luau::table::{Table, Tm};
use lumen_luau::{LResult, Runtime, Value};

fn native(f: lumen_luau::obj::NativeFn) -> Value {
    new_native("mm", f, Vec::new())
}

fn with_meta(t: Table, mt: &Value) -> Value {
    let v = new_table(t);
    table_mut(v.as_table().unwrap()).meta = mt.as_table().cloned();
    v
}

fn meta(pairs: &[(&str, Value)]) -> Value {
    let mut t = Table::new();
    for (k, v) in pairs {
        t.set_str(k, v.clone());
    }
    new_table(t)
}

fn idx_fn(rt: &mut Runtime, a: &[Value], out: &mut Vec<Value>) -> LResult<()> {
    out.push(concat(rt, &a[1], &s("!"))?);
    Ok(())
}

fn newidx_fn(_: &mut Runtime, a: &[Value], _: &mut Vec<Value>) -> LResult<()> {
    let doubled = Value::Num(a[2].as_num().unwrap() * 2.0);
    table_mut(a[0].as_table().unwrap()).set(a[1].clone(), doubled).unwrap();
    Ok(())
}

fn name_fn(_: &mut Runtime, a: &[Value], out: &mut Vec<Value>) -> LResult<()> {
    out.push(s(format!("op{}", a.len())));
    Ok(())
}

fn true_fn(_: &mut Runtime, _: &[Value], out: &mut Vec<Value>) -> LResult<()> {
    out.push(Value::Bool(true));
    Ok(())
}

fn lt_fn(_: &mut Runtime, a: &[Value], out: &mut Vec<Value>) -> LResult<()> {
    let v = |x: &Value| table(x.as_table().unwrap()).get_str(b"v").as_num().unwrap();
    out.push(Value::Bool(v(&a[0]) < v(&a[1])));
    Ok(())
}

fn count_fn(_: &mut Runtime, a: &[Value], out: &mut Vec<Value>) -> LResult<()> {
    out.push(Value::Num(a.len() as f64));
    out.push(s("second"));
    Ok(())
}

fn num42(_: &mut Runtime, _: &[Value], out: &mut Vec<Value>) -> LResult<()> {
    out.push(Value::Num(42.0));
    Ok(())
}

fn table_fn(_: &mut Runtime, _: &[Value], out: &mut Vec<Value>) -> LResult<()> {
    out.push(new_table(Table::new()));
    Ok(())
}

fn str_x(_: &mut Runtime, _: &[Value], out: &mut Vec<Value>) -> LResult<()> {
    out.push(s("x"));
    Ok(())
}

#[test]
fn index_chains() {
    let rt = &mut rt();
    let base = new_table({
        let mut t = Table::new();
        t.set_str("inherited", n(1.0));
        t
    });
    let mid = with_meta(Table::new(), &meta(&[("__index", base)]));
    let obj = with_meta(Table::new(), &meta(&[("__index", mid)]));
    check(&[index(rt, &obj, &s("inherited")).unwrap()], &[n(1.0)]);
    check(&[index(rt, &obj, &s("missing")).unwrap()], &[Value::Nil]);

    let f = with_meta(Table::new(), &meta(&[("__index", native(idx_fn))]));
    check(&[index(rt, &f, &s("key")).unwrap()], &[s("key!")]);

    let lp = new_table(Table::new());
    let lp_meta = meta(&[("__index", lp.clone())]);
    table_mut(lp.as_table().unwrap()).meta = lp_meta.as_table().cloned();
    assert_eq!(index(rt, &lp, &s("x")).unwrap_err().message(), "'__index' chain too long; possible loop");
    table_mut(lp.as_table().unwrap()).meta = None;

    assert_eq!(index(rt, &Value::Nil, &s("field")).unwrap_err().message(), "attempt to index nil with 'field'");
    assert_eq!(index(rt, &n(1.0), &n(2.0)).unwrap_err().message(), "attempt to index number with number");
    let long = "k".repeat(65);
    assert_eq!(index(rt, &Value::Bool(true), &s(&long)).unwrap_err().message(), "attempt to index boolean with string");
}

#[test]
fn newindex() {
    let rt = &mut rt();
    let store = new_table(Table::new());
    let proxy = with_meta(Table::new(), &meta(&[("__newindex", store.clone())]));
    set_index(rt, &proxy, &s("a"), n(1.0)).unwrap();
    assert!(table(proxy.as_table().unwrap()).get_str(b"a").is_nil());
    check(&[table(store.as_table().unwrap()).get_str(b"a")], &[n(1.0)]);
    // existing keys are assigned directly
    table_mut(proxy.as_table().unwrap()).set_str("b", n(0.0));
    set_index(rt, &proxy, &s("b"), n(5.0)).unwrap();
    check(&[table(proxy.as_table().unwrap()).get_str(b"b")], &[n(5.0)]);

    let f = with_meta(Table::new(), &meta(&[("__newindex", native(newidx_fn))]));
    set_index(rt, &f, &s("x"), n(21.0)).unwrap();
    check(&[table(f.as_table().unwrap()).get_str(b"x")], &[n(42.0)]);

    assert_eq!(set_index(rt, &Value::Nil, &s("k"), n(1.0)).unwrap_err().message(), "attempt to index nil with 'k'");
}

#[test]
fn arithmetic_metamethods() {
    let rt = &mut rt();
    let mt = meta(&[
        ("__add", native(name_fn)),
        ("__unm", native(name_fn)),
        ("__concat", native(name_fn)),
        ("__idiv", native(name_fn)),
    ]);
    let a = with_meta(Table::new(), &mt);
    check(&[arith(rt, Tm::Add, &a, &n(1.0)).unwrap()], &[s("op2")]);
    check(&[arith(rt, Tm::Add, &n(1.0), &a).unwrap()], &[s("op2")]);
    check(&[arith(rt, Tm::IDiv, &a, &a).unwrap()], &[s("op2")]);
    check(&[unm(rt, &a).unwrap()], &[s("op2")]);
    assert_eq!(
        arith(rt, Tm::Sub, &a, &n(1.0)).unwrap_err().message(),
        "attempt to perform arithmetic (sub) on table and number"
    );
    assert_eq!(arith(rt, Tm::Mod, &a, &a).unwrap_err().message(), "attempt to perform arithmetic (mod) on table");
    assert_eq!(unm(rt, &s("x")).unwrap_err().message(), "attempt to perform arithmetic (unm) on string");
    check(&[unm(rt, &s("2")).unwrap()], &[n(-2.0)]);
    check(&[concat(rt, &a, &s("x")).unwrap()], &[s("op2")]);
    check(&[concat(rt, &n(1.0), &s("x")).unwrap()], &[s("1x")]);
    assert_eq!(
        concat(rt, &Value::Bool(true), &s("x")).unwrap_err().message(),
        "attempt to concatenate boolean with string"
    );
    check(&[concat_all(rt, &[s("a"), n(1.0), s("b"), n(2.5)]).unwrap()], &[s("a1b2.5")]);
    check(&[concat_all(rt, &[s("a"), a.clone(), s("b")]).unwrap()], &[s("aop2")]);
}

#[test]
fn comparison_metamethods() {
    let rt = &mut rt();
    let mt = meta(&[("__eq", native(true_fn)), ("__lt", native(lt_fn))]);
    let mk = |v: f64| {
        let mut t = Table::new();
        t.set_str("v", n(v));
        with_meta(t, &mt)
    };
    let (a, b) = (mk(1.0), mk(2.0));
    assert!(eq(rt, &a, &b).unwrap());
    assert!(!eq(rt, &a, &new_table(Table::new())).unwrap());
    assert!(!eq(rt, &a, &n(1.0)).unwrap());
    assert!(lt(rt, &a, &b).unwrap());
    assert!(!lt(rt, &b, &a).unwrap());
    // `<=` falls back to `not (b < a)`
    assert!(le(rt, &a, &b).unwrap());
    assert!(!le(rt, &b, &a).unwrap());
    let plain = new_table(Table::new());
    assert_eq!(lt(rt, &plain, &plain).unwrap_err().message(), "attempt to compare table < table");
    assert_eq!(le(rt, &n(1.0), &s("1")).unwrap_err().message(), "attempt to compare number <= string");
    assert!(lt(rt, &s("a"), &s("b")).unwrap());
    assert!(lt(rt, &s(b"alo\0alo"), &s(b"alo\0b")).unwrap());
    assert!(le(rt, &s(b"\0\0\0"), &s(b"\0\0\0\0")).unwrap());
    assert!(!lt(rt, &s(b"\0\0b"), &s(b"\0\0a\0")).unwrap());
    assert!(!eq(rt, &n(f64::NAN), &n(f64::NAN)).unwrap());
    assert!(eq(rt, &n(0.0), &n(-0.0)).unwrap());
}

#[test]
fn len_call_tostring_type() {
    let rt = &mut rt();
    let t = with_meta(Table::from_array(vec![n(1.0)]), &meta(&[("__len", native(num42))]));
    check(&[ops::len(rt, &t).unwrap()], &[n(42.0)]);
    let bad = with_meta(Table::new(), &meta(&[("__len", native(str_x))]));
    assert_eq!(ops::len(rt, &bad).unwrap_err().message(), "'__len' must return a number");
    assert_eq!(ops::len(rt, &n(1.0)).unwrap_err().message(), "attempt to get length of a number value");

    let callable = with_meta(Table::new(), &meta(&[("__call", native(count_fn))]));
    check(&rt.call(&callable, &[n(1.0), n(2.0)]).unwrap(), &[n(3.0), s("second")]);
    assert_eq!(rt.call(&n(1.0), &[]).unwrap_err().message(), "attempt to call a number value");
    assert_eq!(rt.call(&Value::Nil, &[]).unwrap_err().message(), "attempt to call a nil value");

    let typed = with_meta(Table::new(), &meta(&[("__type", s("Point")), ("__tostring", native(str_x))]));
    check(&ok(rt, "typeof", std::slice::from_ref(&typed)), &[s("table")]);
    check(&ok(rt, "type", std::slice::from_ref(&typed)), &[s("table")]);
    check(&ok(rt, "tostring", std::slice::from_ref(&typed)), &[s("x")]);
    let num_ts = with_meta(Table::new(), &meta(&[("__tostring", native(num42))]));
    check(&ok(rt, "tostring", &[num_ts]), &[s("42")]);
    let bad_ts = with_meta(Table::new(), &meta(&[("__tostring", native(table_fn))]));
    assert_eq!(err(rt, "tostring", &[bad_ts]), "'__tostring' must return a string");
    let named = with_meta(Table::new(), &meta(&[("__type", s("Point"))]));
    assert_eq!(
        arith(rt, Tm::Add, &named, &n(1.0)).unwrap_err().message(),
        "attempt to perform arithmetic (add) on table and number"
    );

    let ud = ok1(rt, "newproxy", &[Value::Bool(true)]);
    let m = ok1(rt, "getmetatable", std::slice::from_ref(&ud));
    table_mut(m.as_table().unwrap()).set_str("__type", s("Custom"));
    // newproxy userdata ignore __type
    check(&ok(rt, "typeof", std::slice::from_ref(&ud)), &[s("userdata")]);
    check(&ok(rt, "type", &[ud]), &[s("userdata")]);
}

#[test]
fn print_and_error() {
    use std::cell::RefCell;
    use std::rc::Rc;
    let rt = &mut rt();
    let out = Rc::new(RefCell::new(Vec::new()));
    let sink = out.clone();
    rt.output = Box::new(move |b| sink.borrow_mut().extend_from_slice(b));
    ok(rt, "print", &[s("a"), n(1.0), Value::Nil, Value::Bool(true)]);
    ok(rt, "print", &[]);
    assert_eq!(out.borrow().as_slice(), b"a\t1\tnil\ttrue\n\n");

    let e = call(rt, "error", &[s("boom")]).unwrap_err();
    assert_eq!(e.message(), "boom");
    let t = new_table(Table::new());
    let e = call(rt, "error", std::slice::from_ref(&t)).unwrap_err();
    assert!(same(&e.value, &t));
    assert_eq!(err(rt, "assert", &[Value::Bool(false)]), "assertion failed!");
    assert_eq!(err(rt, "assert", &[Value::Nil, s("custom")]), "custom");
    check(&ok(rt, "assert", &[n(1.0), s("m"), n(3.0)]), &[n(1.0), s("m"), n(3.0)]);
    assert_eq!(err(rt, "assert", &[]), "missing argument #1");
}

#[test]
fn absence_cache_invalidated_on_write() {
    let rt = &mut rt();
    let mt = new_table(Table::new());
    let a = with_meta(Table::new(), &mt);
    let b = with_meta(Table::new(), &mt);
    assert!(!eq(rt, &a, &b).unwrap());
    assert!(table(mt.as_table().unwrap()).tm_known_absent(Tm::Eq));
    table_mut(mt.as_table().unwrap()).set_str("__eq", native(true_fn));
    assert!(!table(mt.as_table().unwrap()).tm_known_absent(Tm::Eq));
    assert!(eq(rt, &a, &b).unwrap());
}
