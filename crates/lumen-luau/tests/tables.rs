//! Table semantics: keys, border, `next`, readonly, and weak tables on the shared collector.

mod common;
use common::*;
use lumen_luau::obj::{collect_garbage, new_table, table, table_mut};
use lumen_luau::table::{KeyError, Table};
use lumen_luau::{ops, Value};

fn tbl(t: Table) -> Value {
    new_table(t)
}

fn len(v: &Value) -> usize {
    table(v.as_table().unwrap()).len()
}

#[test]
fn nested_reads_allow_aliases_and_retry_index_metamethods_once() {
    let mut vm = rt();
    let f = vm.load(br#"
        local function bykey(a, i, j) return a[i][j] end
        local function named(a) return a.inner.value end
        local a = {false, 12, value = 5}
        a[1] = a
        a.inner = a
        local b = {inner = {value = 1}}
        local v = named(a) + named(b) + bykey(a, 1, 2)
        local calls = 0
        local function fallback(t, k)
            calls += 1
            t[k] = 17
            return t[k]
        end
        local child = setmetatable({}, {__index = fallback})
        b.inner = child
        local x = named(b) + named(b)
        local y = bykey({child}, 1, 2)
        local z = bykey({[0] = {[1.5] = 13}}, 0, 1.5)
        local ok = pcall(bykey, {}, 1, 2)
        return v, x, y, z, calls, ok
    "#, "=nested-reads").unwrap_or_else(|e| panic!("{}", e.message()));
    let got = vm.run_main(f, &[]).unwrap_or_else(|e| panic!("{}", e.message()));
    check(&got, &[n(18.0), n(34.0), n(17.0), n(13.0), n(2.0), Value::Bool(false)]);
}

#[test]
fn key_normalisation() {
    let mut t = Table::new();
    t.set(n(-0.0), s("zero")).unwrap();
    assert!(same(&t.get(&n(0.0)), &s("zero")));
    t.set(n(2.0), s("two")).unwrap();
    assert!(same(&t.get(&n(2.0)), &s("two")));
    t.set(n(1.5), s("x")).unwrap();
    assert!(same(&t.get(&n(1.5)), &s("x")));
    t.set(s("k"), Value::Bool(true)).unwrap();
    assert!(same(&t.get(&s("k")), &Value::Bool(true)));
    assert_eq!(t.set(Value::Nil, n(1.0)), Err(KeyError::Nil));
    assert_eq!(t.set(n(f64::NAN), n(1.0)), Err(KeyError::NaN));
    assert!(t.get(&Value::Nil).is_nil());
    assert!(t.get(&n(f64::NAN)).is_nil());
    let rt = &mut rt();
    let v = tbl(Table::new());
    assert_eq!(ops::set_index(rt, &v, &Value::Nil, n(1.0)).unwrap_err().message(), "table index is nil");
    assert_eq!(ops::set_index(rt, &v, &n(f64::NAN), n(1.0)).unwrap_err().message(), "table index is NaN");
    // setting nil at a missing key is not an error
    ops::set_index(rt, &v, &n(1.0), Value::Nil).unwrap();
}

#[test]
fn array_migration_and_border() {
    let mut t = Table::new();
    t.set_int(3, n(3.0));
    t.set_int(2, n(2.0));
    assert_eq!(t.len(), 0);
    t.set_int(1, n(1.0));
    // `rehash` sizes the array part to the power of two that is more than half used.
    assert_eq!(t.array_len(), 4);
    assert_eq!(t.hash_len(), 0);
    assert_eq!(t.len(), 3);

    let v = tbl(Table::from_array(vec![n(1.0), n(2.0), Value::Nil, n(4.0)]));
    assert_eq!(len(&v), 4);
    let v = tbl(Table::from_array(vec![n(1.0), n(2.0), Value::Nil, Value::Nil]));
    assert_eq!(len(&v), 2);
    let v = tbl(Table::from_array(vec![n(1.0), Value::Nil, n(3.0), Value::Nil]));
    assert!([1, 3].contains(&len(&v)));
    let v = tbl(Table::from_array(vec![Value::Nil; 5]));
    assert_eq!(len(&v), 0);

    let mut t = Table::from_array((1..=10).map(|i| n(i as f64)).collect());
    t.set_int(10, Value::Nil);
    assert_eq!(t.len(), 9);
    t.set_int(5, Value::Nil);
    let l = t.len();
    assert!(l == 4 || l == 9, "{l}");
    t.set_int(10, n(10.0));
    assert_eq!(t.len(), 10);

    let rt = &mut rt();
    let v = tbl(Table::from_array(vec![n(1.0), n(2.0)]));
    check(&ok(rt, "rawlen", std::slice::from_ref(&v)), &[n(2.0)]);
    check(&ok(rt, "rawlen", &[s("abc")]), &[n(3.0)]);
    check(&[ops::len(rt, &v).unwrap()], &[n(2.0)]);
    assert_eq!(err(rt, "rawlen", &[n(1.0)]), "invalid argument #1 to 'rawlen' (table or string expected)");
}

fn traverse(t: &Value) -> Vec<(Value, Value)> {
    let mut out = Vec::new();
    let mut k = Value::Nil;
    loop {
        let r = table(t.as_table().unwrap()).next(&k).unwrap();
        let Some((nk, v)) = r else { return out };
        out.push((nk.clone(), v));
        k = nk;
    }
}

#[test]
fn next_order_and_stability() {
    let mut t = Table::from_array(vec![s("a"), s("b"), s("c")]);
    for i in 0..20 {
        t.set_str(&format!("k{i}"), n(i as f64));
    }
    t.set(n(1.5), s("half")).unwrap();
    let v = tbl(t);
    let all = traverse(&v);
    assert_eq!(all.len(), 24);
    check(&[all[0].0.clone(), all[1].0.clone(), all[2].0.clone()], &[n(1.0), n(2.0), n(3.0)]);
    assert!(all[3..].iter().any(|(k, _)| same(k, &s("k0"))));

    // assigning nil to the current (and other existing) fields during traversal is allowed
    let mut seen = 0;
    let mut k10_first = false;
    let mut k = Value::Nil;
    loop {
        let r = table(v.as_table().unwrap()).next(&k).unwrap();
        let Some((nk, _)) = r else { break };
        seen += 1;
        table_mut(v.as_table().unwrap()).set(nk.clone(), Value::Nil).unwrap();
        if let Value::Str(sk) = &nk {
            if sk.as_bytes() == b"k10" {
                k10_first = true;
            }
            if sk.as_bytes() == b"k3" && !k10_first {
                table_mut(v.as_table().unwrap()).set_str("k10", Value::Nil);
            }
        }
        k = nk;
    }
    assert_eq!(seen, if k10_first { 24 } else { 23 });
    assert!(traverse(&v).is_empty());

    let rt = &mut rt();
    let t = tbl(Table::from_array(vec![n(1.0)]));
    assert_eq!(err(rt, "next", &[t.clone(), s("missing")]), "invalid key to 'next'");
    check(&ok(rt, "next", std::slice::from_ref(&t)), &[n(1.0), n(1.0)]);
    check(&ok(rt, "next", &[t, n(1.0)]), &[Value::Nil]);
}

#[test]
fn pairs_ipairs_select_unpack() {
    let rt = &mut rt();
    let t = tbl(Table::from_array(vec![s("a"), s("b"), Value::Nil, s("d")]));
    let r = ok(rt, "ipairs", std::slice::from_ref(&t));
    let mut got = Vec::new();
    let mut ctl = r[2].clone();
    loop {
        let step = rt.call(&r[0], &[r[1].clone(), ctl.clone()]).unwrap();
        if step.is_empty() {
            break;
        }
        got.push(text(&step[1]));
        ctl = step[0].clone();
    }
    assert_eq!(got, ["a", "b"]);
    let p = ok(rt, "pairs", std::slice::from_ref(&t));
    check(&p[1..], &[t.clone(), Value::Nil]);
    check(&[p[0].clone()], &[global(rt, "next")]);
    check(&ok(rt, "select", &[s("#"), n(1.0), n(2.0)]), &[n(2.0)]);
    check(&ok(rt, "select", &[n(2.0), s("a"), s("b"), s("c")]), &[s("b"), s("c")]);
    check(&ok(rt, "select", &[n(-1.0), s("a"), s("b")]), &[s("b")]);
    check(&ok(rt, "select", &[n(5.0), s("a")]), &[]);
    assert_eq!(err(rt, "select", &[n(0.0), s("a")]), "invalid argument #1 to 'select' (index out of range)");
    check(&ok(rt, "unpack", &[t.clone(), n(1.0), n(2.0)]), &[s("a"), s("b")]);
    check(&ok(rt, "table.unpack", &[t.clone(), n(2.0), n(4.0)]), &[s("b"), Value::Nil, s("d")]);
    check(&ok(rt, "table.unpack", &[t.clone(), n(3.0), n(2.0)]), &[]);
    let packed = ok1(rt, "table.pack", &[n(1.0), Value::Nil, n(3.0)]);
    check(&[table(packed.as_table().unwrap()).get_str(b"n")], &[n(3.0)]);
}

#[test]
fn table_library() {
    let rt = &mut rt();
    let t = tbl(Table::new());
    for x in ["c", "a", "b"] {
        ok(rt, "table.insert", &[t.clone(), s(x)]);
    }
    ok(rt, "table.insert", &[t.clone(), n(1.0), s("z")]);
    let items = |rt: &mut lumen_luau::Runtime, t: &Value| -> Vec<String> {
        let _ = rt;
        let tb = table(t.as_table().unwrap());
        (1..=tb.len() as i64).map(|i| text(&tb.get_int(i))).collect()
    };
    assert_eq!(items(rt, &t), ["z", "c", "a", "b"]);
    check(&ok(rt, "table.remove", &[t.clone(), n(1.0)]), &[s("z")]);
    check(&ok(rt, "table.remove", std::slice::from_ref(&t)), &[s("b")]);
    assert_eq!(items(rt, &t), ["c", "a"]);
    ok(rt, "table.sort", std::slice::from_ref(&t));
    assert_eq!(items(rt, &t), ["a", "c"]);
    assert_eq!(err(rt, "table.insert", &[t.clone(), n(1.0), n(2.0), n(3.0)]), "wrong number of arguments to 'insert'");

    let nums = tbl(Table::from_array([5.0, 3.0, 9.0, 1.0, 7.0, 2.0, 8.0, 6.0, 4.0, 0.0].map(n).to_vec()));
    ok(rt, "table.sort", std::slice::from_ref(&nums));
    let sorted: Vec<f64> = (1..=10).map(|i| table(nums.as_table().unwrap()).get_int(i).as_num().unwrap()).collect();
    assert_eq!(sorted, [0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0]);
    let mixed = tbl(Table::from_array(vec![n(1.0), s("x")]));
    assert_eq!(err(rt, "table.sort", &[mixed]), "attempt to compare string < number");

    check(&ok(rt, "table.find", &[nums.clone(), n(7.0)]), &[n(8.0)]);
    check(&ok(rt, "table.find", &[nums.clone(), n(70.0)]), &[Value::Nil]);
    check(&ok(rt, "table.find", &[nums.clone(), n(1.0), n(3.0)]), &[Value::Nil]);
    let moved = ok1(rt, "table.move", &[nums.clone(), n(1.0), n(3.0), n(2.0)]);
    check(&[moved], std::slice::from_ref(&nums));
    let first: Vec<f64> = (1..=4).map(|i| table(nums.as_table().unwrap()).get_int(i).as_num().unwrap()).collect();
    assert_eq!(first, [0.0, 0.0, 1.0, 2.0]);
    let created = ok1(rt, "table.create", &[n(3.0), s("v")]);
    assert_eq!(len(&created), 3);
    check(&ok(rt, "table.maxn", std::slice::from_ref(&created)), &[n(3.0)]);

    let f = ok1(rt, "table.freeze", std::slice::from_ref(&created));
    check(&[f], std::slice::from_ref(&created));
    check(&ok(rt, "table.isfrozen", std::slice::from_ref(&created)), &[Value::Bool(true)]);
    assert_eq!(ops::set_index(rt, &created, &n(1.0), n(0.0)).unwrap_err().message(), "attempt to modify a readonly table");
    assert_eq!(err(rt, "rawset", &[created.clone(), n(1.0), n(0.0)]), "attempt to modify a readonly table");
    assert_eq!(err(rt, "table.insert", &[created.clone(), n(1.0)]), "attempt to modify a readonly table");
    assert_eq!(err(rt, "table.freeze", std::slice::from_ref(&created)), "invalid argument #1 to 'freeze' (table is already frozen)");
    let c = ok1(rt, "table.clone", std::slice::from_ref(&created));
    check(&ok(rt, "table.isfrozen", std::slice::from_ref(&c)), &[Value::Bool(false)]);
    assert_eq!(len(&c), 3);
    ok(rt, "table.clear", std::slice::from_ref(&c));
    assert_eq!(len(&c), 0);
}

fn weak_table(mode: &str) -> Value {
    let mut mt = Table::new();
    mt.set_str("__mode", s(mode));
    let mut t = Table::new();
    t.meta = new_table(mt).as_table().cloned();
    tbl(t)
}

fn count(t: &Value) -> usize {
    traverse(t).len()
}

#[test]
fn weak_values_collected() {
    let t = weak_table("v");
    let keep = tbl(Table::new());
    {
        let mut tb = table_mut(t.as_table().unwrap());
        tb.set_int(1, tbl(Table::new()));
        tb.set_int(2, keep.clone());
        tb.set_str("s", s("strings are values, never collected"));
        tb.set_str("x", tbl(Table::new()));
    }
    assert_eq!(count(&t), 4);
    collect_garbage();
    let tb = table(t.as_table().unwrap());
    assert!(tb.get_int(1).is_nil());
    assert!(same(&tb.get_int(2), &keep));
    assert!(!tb.get_str(b"s").is_nil());
    assert!(tb.get_str(b"x").is_nil());
    drop(tb);
    assert_eq!(count(&t), 2);
}

#[test]
fn weak_keys_collected() {
    let t = weak_table("k");
    let keep = tbl(Table::new());
    {
        let mut tb = table_mut(t.as_table().unwrap());
        tb.set(tbl(Table::new()), n(1.0)).unwrap();
        tb.set(keep.clone(), n(2.0)).unwrap();
        tb.set_str("str", tbl(Table::new()));
    }
    collect_garbage();
    let entries = traverse(&t);
    assert_eq!(entries.len(), 2, "{entries:?}");
    let tb = table(t.as_table().unwrap());
    assert!(same(&tb.get(&keep), &n(2.0)));
    // a weak-keyed table holds its values strongly
    assert!(!tb.get_str(b"str").is_nil());
}

#[test]
fn weak_keys_hold_values_strongly() {
    let t = weak_table("k");
    let survivor = tbl(Table::new());
    {
        // value refers to its own key: Luau has no ephemerons, so the strong value keeps it
        let k = tbl(Table::new());
        let v = tbl(Table::from_array(vec![k.clone()]));
        table_mut(t.as_table().unwrap()).set(k, v).unwrap();
        // value refers to a key reachable from outside: kept
        let v2 = tbl(Table::from_array(vec![survivor.clone()]));
        table_mut(t.as_table().unwrap()).set(survivor.clone(), v2).unwrap();
        // chain: k1 -> v1 = {k2}, k2 -> v2; only k1 dies
        let k1 = tbl(Table::new());
        let k2 = tbl(Table::new());
        table_mut(t.as_table().unwrap()).set(k2.clone(), s("v2")).unwrap();
        table_mut(t.as_table().unwrap()).set(k1, tbl(Table::from_array(vec![k2]))).unwrap();
    }
    assert_eq!(count(&t), 4);
    collect_garbage();
    let entries = traverse(&t);
    assert_eq!(entries.len(), 3, "{entries:?}");
    assert!(entries.iter().any(|(k, _)| same(k, &survivor)));
}

#[test]
fn strong_tables_keep_and_cycles_collect() {
    let before = lumen_luau::obj::live_objects();
    {
        let a = tbl(Table::new());
        let b = tbl(Table::new());
        table_mut(a.as_table().unwrap()).set_str("b", b.clone());
        table_mut(b.as_table().unwrap()).set_str("a", a.clone());
        table_mut(a.as_table().unwrap()).set_str("self", a.clone());
    }
    let stats = collect_garbage();
    assert!(stats.garbage >= 2, "{stats:?}");
    assert!(lumen_luau::obj::live_objects() <= before);

    let t = weak_table("kv");
    let k = tbl(Table::new());
    let v = tbl(Table::new());
    table_mut(t.as_table().unwrap()).set(k.clone(), v.clone()).unwrap();
    collect_garbage();
    assert_eq!(count(&t), 1);
    drop(v);
    collect_garbage();
    assert_eq!(count(&t), 0);
    drop(k);
}

#[test]
fn rawequal_rawget_rawset_metatables() {
    let rt = &mut rt();
    let t = tbl(Table::new());
    check(&ok(rt, "rawset", &[t.clone(), s("a"), n(1.0)]), std::slice::from_ref(&t));
    check(&ok(rt, "rawget", &[t.clone(), s("a")]), &[n(1.0)]);
    check(&ok(rt, "rawequal", &[t.clone(), t.clone()]), &[Value::Bool(true)]);
    check(&ok(rt, "rawequal", &[s("x"), s("x")]), &[Value::Bool(true)]);
    check(&ok(rt, "rawequal", &[n(0.0), n(-0.0)]), &[Value::Bool(true)]);
    assert_eq!(err(rt, "rawequal", std::slice::from_ref(&t)), "missing argument #2");
    assert_eq!(err(rt, "rawget", &[n(1.0), n(1.0)]), "invalid argument #1 to 'rawget' (table expected, got number)");
    assert_eq!(err(rt, "rawset", &[t.clone(), Value::Nil, n(1.0)]), "table index is nil");

    let mt = tbl(Table::new());
    ok(rt, "setmetatable", &[t.clone(), mt.clone()]);
    check(&ok(rt, "getmetatable", std::slice::from_ref(&t)), std::slice::from_ref(&mt));
    table_mut(mt.as_table().unwrap()).set_str("__metatable", s("locked"));
    check(&ok(rt, "getmetatable", std::slice::from_ref(&t)), &[s("locked")]);
    assert_eq!(err(rt, "setmetatable", &[t.clone(), Value::Nil]), "cannot change a protected metatable");
    assert_eq!(
        err(rt, "setmetatable", &[tbl(Table::new()), n(1.0)]),
        "invalid argument #2 to 'setmetatable' (nil or table expected, got number)"
    );
    check(&ok(rt, "getmetatable", &[s("x")]).iter().map(|v| v.type_name()).map(Value::str).collect::<Vec<_>>(), &[s("table")]);
    check(&ok(rt, "type", &[n(1.0)]), &[s("number")]);
    check(&ok(rt, "type", &[Value::Nil]), &[s("nil")]);
    assert_eq!(err(rt, "type", &[]), "missing argument #1");
}
