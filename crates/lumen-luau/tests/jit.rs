//! Native code's inline paths (`Lang::JIT_TABLE` array access and `#`, natives called from
//! native code on a coroutine): every script runs with every function compiled at its first
//! entry or loop backedge, so guards compiled for one shape of table meet others.

mod common;
use common::*;
use lumen_common::limits::{TickBudget, WhenSpent};
use lumen_luau::{Runtime, Value};

/// Run `src` as the main thread (a coroutine, as the CLI runs scripts) with eager compilation.
fn run(src: &str) -> Vec<Value> {
    // SAFETY: every test of this binary sets the same value before any runtime reads it.
    std::env::set_var("LUMEN_VM_JIT", "eager");
    let mut rt = rt();
    let f = rt.load(src.as_bytes(), "=jit").unwrap_or_else(|e| panic!("{}", e.message()));
    rt.run_main(f, &[]).unwrap_or_else(|e| panic!("{}", e.message()))
}

fn run_err(src: &str) -> String {
    std::env::set_var("LUMEN_VM_JIT", "eager");
    let mut rt = rt();
    let f = rt.load(src.as_bytes(), "=jit").unwrap_or_else(|e| panic!("{}", e.message()));
    match rt.run_main(f, &[]) {
        Ok(v) => panic!("expected an error, got {v:?}"),
        Err(e) => e.message(),
    }
}

#[test]
fn array_reads_out_of_bounds_and_odd_keys() {
    let got = run(r#"
        local function get(t, k) return t[k] end
        local t = {10, 20, 30}
        local s = 0
        for i = 1, 3 do s = s + get(t, i) end
        return s, get(t, 0), get(t, 4), get(t, -1), get(t, 1.5), get(t, 0/0), get(t, 2^40),
            get(t, 2.0), get(t, "1"), get({}, 1)
    "#);
    check(&got, &[n(60.0), Value::Nil, Value::Nil, Value::Nil, Value::Nil, Value::Nil, Value::Nil, n(20.0), Value::Nil, Value::Nil]);
}

#[test]
fn array_writes_out_of_bounds_grow_the_table() {
    let got = run(r#"
        local t = {}
        local s = 0
        for i = 1, 100 do
            t[i] = i
            s = s + #t
        end
        local u = {}
        for i = 1, 50 do u[#u + 1] = i * 2 end
        t[0] = "zero"
        t[1.0] = "one"
        t[2.5] = "half"
        return s, #t, #u, u[50], t[0], t[1], t[2.5], t[100]
    "#);
    check(&got, &[n(5050.0), n(100.0), n(50.0), n(100.0), s("zero"), s("one"), s("half"), n(100.0)]);
}

#[test]
fn holes_and_nil() {
    let got = run(r#"
        local function get(t, k) return t[k] end
        local function set(t, k, v) t[k] = v end
        local t = {1, nil, 3, nil}
        local a, b = get(t, 2), get(t, 4)
        set(t, 1, nil)
        set(t, 3, false)
        return a, b, get(t, 1), get(t, 3), rawlen(t) <= 4
    "#);
    check(&got, &[Value::Nil, Value::Nil, Value::Nil, Value::Bool(false), Value::Bool(true)]);
}

#[test]
fn metatable_added_after_compilation() {
    let got = run(r#"
        local function get(t, k) return t[k] end
        local function set(t, k, v) t[k] = v end
        local t = {1, nil, 3}
        get(t, 1); get(t, 2); set(t, 1, 1)
        local seen = {}
        setmetatable(t, {
            __index = function(_, k) return "idx" .. k end,
            __newindex = function(tt, k, v) seen[#seen + 1] = k; rawset(tt, k, v * 10) end,
        })
        local r1, r2 = get(t, 1), get(t, 2)
        set(t, 1, 5)
        set(t, 2, 7)
        return r1, r2, rawget(t, 1), rawget(t, 2), #seen, seen[1]
    "#);
    check(&got, &[n(1.0), s("idx2"), n(5.0), n(70.0), n(1.0), n(2.0)]);
}

#[test]
fn readonly_tables_refuse_inline_writes() {
    let msg = run_err(r#"
        local function set(t, k, v) t[k] = v end
        local t = {1, 2, 3}
        set(t, 1, 1)
        table.freeze(t)
        set(t, 2, 5)
    "#);
    assert!(msg.contains("readonly"), "{msg}");
}

#[test]
fn len_respects_metamethods() {
    let got = run(r#"
        local function len(t) return #t end
        local t = {1, 2, 3}
        local a = len(t)
        setmetatable(t, {__len = function() return 42 end})
        local b = len(t)
        setmetatable(t, {})
        local c = len(t)
        return a, b, c, len("abcd")
    "#);
    check(&got, &[n(3.0), n(42.0), n(3.0), n(4.0)]);
}

#[test]
fn array_part_grows_inside_the_loop() {
    let got = run(r#"
        local t = {}
        local s = 0
        for i = 1, 1000 do
            t[#t + 1] = i
            s = s + t[i] + #t
        end
        local u = {}
        for i = 1, 300 do u[i] = tostring(i) end
        local cat = 0
        for i = 1, #u do cat = cat + #u[i] end
        return s, cat
    "#);
    check(&got, &[n(1001000.0), n(792.0)]);
}

#[test]
fn element_kinds_round_trip() {
    let got = run(r#"
        local function copy(src, dst)
            for i = 1, #src do dst[i] = src[i] end
            return dst
        end
        local f = function() return 7 end
        local src = {1.5, "s", true, false, {8}, f, vector.create(1, 2, 3), 0/0}
        local d = copy(src, {0, 0, 0, 0, 0, 0, 0, 0})
        return d[1], d[2], d[3], d[4], d[5][1], d[6](), d[7].y, d[8] ~= d[8], d[5] == src[5]
    "#);
    check(
        &got,
        &[n(1.5), s("s"), Value::Bool(true), Value::Bool(false), n(8.0), n(7.0), n(2.0), Value::Bool(true), Value::Bool(true)],
    );
}

#[test]
fn overwritten_elements_are_released() {
    std::env::set_var("LUMEN_VM_JIT", "eager");
    let mut rt = rt();
    let f = rt
        .load(
            br#"
        local t = {0, 0, 0, 0}
        for i = 1, 2000 do
            t[i % 4 + 1] = {i}
            t[(i + 1) % 4 + 1] = "s" .. i
        end
        for i = 1, 4 do t[i] = 0 end
        return t
    "#,
            "=jit",
        )
        .unwrap();
    let before = lumen_luau::obj::live_objects();
    let r = rt.run_main(f, &[]).unwrap();
    drop(r);
    let after = lumen_luau::obj::live_objects();
    assert!(after - before < 50, "{before} -> {after}");
}

#[test]
fn natives_yield_out_of_native_code() {
    let got = run(r#"
        local function inner(i) return coroutine.yield(i) end
        local co = coroutine.wrap(function()
            local s = 0
            for i = 1, 50 do
                s = s + coroutine.yield(i) + inner(i)
                s = s + #tostring(i)
            end
            return -s
        end)
        local last = co()
        local n = 0
        while last > 0 do
            n = n + 1
            last = co(2)
        end
        return last, n
    "#);
    check(&got, &[n(-(50.0 * 4.0 + 91.0)), n(100.0)]);
}

#[test]
fn natives_from_native_code_on_the_main_thread() {
    let got = run(r#"
        local s = 0
        for i = 1, 200 do s = s + #tostring(i) + select('#', i, i) end
        return s
    "#);
    check(&got, &[n(492.0 + 400.0)]);
}

#[test]
fn field_caches_follow_the_table() {
    let got = run(r#"
        local function get(o) return o.x end
        local function set(o, v) o.x = v end
        local a, b = {x = 1}, {y = 0, x = 2}
        local r = get(a) + get(a) + get(b) + get(b)
        set(a, "s"); set(a, {}); set(b, 5); set(a, 7)
        local seen
        local c = {x = 1}
        set(c, 2); set(c, nil)
        setmetatable(c, {__index = function(_, k) return "idx" .. k end, __newindex = function(_, k, v) seen = v end})
        local miss = get(c)
        set(c, 9)
        local frozen = table.freeze({x = 1})
        local ok = pcall(set, frozen, 3)
        return r, get(a), get(b), miss, seen, rawget(c, "x"), ok, frozen.x
    "#);
    check(&got, &[n(6.0), n(7.0), n(5.0), s("idxx"), n(9.0), Value::Nil, Value::Bool(false), n(1.0)]);
}

#[test]
fn field_writes_clear_known_absent_metamethods() {
    let got = run(r#"
        local mt = {}
        -- Called through a table so the compiler does not inline it: one cache site.
        local setlen = ({function(m, v) m.__len = v end})[1]
        setlen(mt, 1)
        setlen(mt, nil)
        local t = setmetatable({1, 2}, mt)
        local function len(o) return #o end
        local before = len(t)
        setlen(mt, false)
        return before, pcall(len, t)
    "#);
    check(&got[..2], &[n(2.0), Value::Bool(false)]);
}



/// The prototypes of a loaded chunk's nested functions that have native code, by name.
fn compiled(src: &str) -> Option<Vec<String>> {
    compiled_in(&mut rt(), src)
}

fn compiled_in(rt: &mut Runtime, src: &str) -> Option<Vec<String>> {
    std::env::set_var("LUMEN_VM_JIT", "eager");
    let f = rt.load(src.as_bytes(), "=jit").unwrap_or_else(|e| panic!("{}", e.message()));
    if !rt.codegen_supported() {
        return None;
    }
    let Value::Function(g) = &f else { panic!("not a function") };
    let lumen_luau::obj::ObjKind::Closure(c) = &g.borrow().kind else { panic!("not a closure") };
    let p = c.cl.proto.clone();
    Some(p.protos.iter().filter(|q| q.jit.has_code()).map(|q| q.name.to_string()).collect())
}

#[test]
fn native_attribute_compiles_at_load() {
    let Some(got) = compiled("@native local function a() return 1 end\nlocal function b() return 2 end\nreturn a() + b()") else { return };
    assert_eq!(got, ["a"]);
}

#[test]
fn native_hotcomment_compiles_the_module_at_load() {
    let Some(got) = compiled("-- header\n--!native\nlocal function a() return 1 end\nlocal function b() return 2 end\nreturn a() + b()") else { return };
    assert_eq!(got, ["a", "b"]);
    let mut budgeted = rt();
    budgeted.set_tick_budget(Some(TickBudget::new(1_000, WhenSpent::Fail)));
    let Some(got) = compiled_in(&mut budgeted, "--!native\n@native local function a() return 1 end\nreturn a()") else { return };
    assert!(got.is_empty(), "{got:?}");
    let Some(got) = compiled("local x = 1\n--!native\nlocal function a() return 1 end\nreturn a()") else { return };
    assert!(got.is_empty(), "{got:?}");
}

#[test]
fn very_long_functions_are_not_compiled_at_load() {
    let long = "x = x + 1 ".repeat(20_000);
    let src = format!("--!native\nlocal function short(x) return x end\nlocal function long(x) {long} return x end\nreturn long(short(1))");
    let Some(got) = compiled(&src) else { return };
    assert_eq!(got, ["short"]);
}

#[test]
fn typed_parameters_mismatched_run_interpreted() {
    let got = run(r#"
        --!native
        local function add(a: number, b: number) return a + b end
        local function cat(s: string?, t: {x: number}) return (s or "nil") .. t.x end
        local mt = setmetatable({}, {__add = function(x, y) return "meta" end})
        local ok, err = pcall(add, nil, 2)
        return add(1, 2), add(mt, 1), cat(nil, {x = 1}), cat("a", {x = 2}), ok, (string.find(err, "arithmetic") ~= nil)
    "#);
    check(&got, &[n(3.0), s("meta"), s("nil1"), s("a2"), Value::Bool(false), Value::Bool(true)]);
}

/// `src` as a chunk whose environment is as an embedder sets it up, and as a script of the command line
/// has it.
fn run_in_both(src: &str) -> [Vec<Value>; 2] {
    // SAFETY: see `run`.
    std::env::set_var("LUMEN_VM_JIT", "eager");
    [false, true].map(|safe| {
        let mut rt = rt();
        if safe {
            rt.sandbox();
        }
        let f = rt.load(src.as_bytes(), "=jit").unwrap_or_else(|e| panic!("{}", e.message()));
        rt.run_main(f, &[]).unwrap_or_else(|e| panic!("{}", e.message()))
    })
}

#[test]
fn a_path_from_the_globals_is_read_as_it_is_now() {
    let src = r#"
        engine = { step = function(x) return x + 1 end, deep = { size = 2 } }
        local function calls(times) local n = 0 for i = 1, times do n = engine.step(n) end return n end
        local function reads(times) local n = 0 for i = 1, times do n = n + engine.deep.size end return n end
        local a, b = calls(5000), reads(5000)
        engine.step = function(x) return x + 10 end
        engine.deep = { size = 3 }
        local c, d = calls(5000), reads(5000)
        engine = nil
        local ok, e = pcall(calls, 1)
        return a, b, c, d, ok, e
    "#;
    for got in run_in_both(src) {
        check(&got[..5], &[n(5000.0), n(10000.0), n(50000.0), n(15000.0), Value::Bool(false)]);
        let Value::Str(e) = &got[5] else { panic!("{:?}", got[5]) };
        assert_eq!(String::from_utf8_lossy(e), "jit:3: attempt to index nil with 'step'");
    }
}

#[test]
fn names_of_the_host_and_of_chunks_are_the_same_strings() {
    let mut rt = rt();
    let mut host = lumen_luau::table::Table::new();
    host.set_str("step", n(1.0));
    let host = lumen_luau::obj::new_table(host);
    rt.share_names(host.as_table().unwrap());
    rt.set_global("engine", host);
    let mut run = |src: &str| {
        let f = rt.load(src.as_bytes(), "=names").unwrap_or_else(|e| panic!("{}", e.message()));
        rt.run_main(f, &[]).unwrap_or_else(|e| panic!("{}", e.message()))
    };
    let first = run("local own = { step = 2 } return (next(engine)), (next(own)), 'step'");
    let second = run("return 'step'");
    for name in first.iter().chain(&second) {
        assert_eq!(name.identity(), first[0].identity());
    }
}

#[test]
fn globals_that_a_metatable_finds_and_new_ones_are_read() {
    let got = run(r#"
        local function reads(times) local n = 0 for i = 1, times do n = n + (level or 100) end return n end
        local a = reads(5000)
        level = 1
        local b = reads(5000)
        for i = 1, 100 do getfenv(1)["g" .. i] = i end
        local c = reads(5000)
        setfenv(reads, setmetatable({}, { __index = function(_, k) return k == "level" and 2 or nil end }))
        local d = reads(5000)
        getfenv(reads).level = 3
        local e = reads(5000)
        getfenv(reads).level = nil
        return a, b, c, d, e, reads(5000)
    "#);
    check(&got, &[n(500000.0), n(5000.0), n(5000.0), n(10000.0), n(15000.0), n(10000.0)]);
}

#[test]
fn fields_of_tables_with_a_metatable_are_replaced_and_new_ones_go_to_newindex() {
    let got = run(r#"
        local Mover = {}
        Mover.__index = Mover
        function Mover:step() self.x = self.x + self.v self.name = self.name == "a" and "b" or "a" end
        local m = setmetatable({ x = 0, v = 1, name = "a" }, Mover)
        for i = 1, 5000 do m:step() end
        local log = {}
        local w = setmetatable({ on = 1 }, { __newindex = function(t, k, v) log[#log + 1] = k .. tostring(v) if v == 3 then rawset(t, k, v) end end })
        local function put(t, v) t.on = v end
        for i = 1, 3000 do put(w, i) end
        local n = #log
        put(w, nil) put(w, 2) put(w, 3) put(w, 4)
        table.freeze(m)
        local ok, e = pcall(put, table.freeze(setmetatable({ on = 1 }, Mover)), 2)
        return m.x, m.name, n, table.concat(log, ","), w.on, ok, e
    "#);
    check(&got[..6], &[n(5000.0), s("a"), n(0.0), s("on2,on3"), n(4.0), Value::Bool(false)]);
    let Value::Str(e) = &got[6] else { panic!("{:?}", got[6]) };
    assert_eq!(String::from_utf8_lossy(e), "jit:9: attempt to modify a readonly table");
}

#[test]
fn an_import_follows_the_environment_of_its_function() {
    let src = r#"
        local function floors(times) local n = 0 for i = 1, times do n = n + math.floor(1.5) end return n end
        local a = floors(5000)
        setfenv(floors, { math = { floor = function() return 7 end } })
        local b = floors(5000)
        setfenv(floors, getfenv(1))
        return a, b, floors(5000)
    "#;
    for got in run_in_both(src) {
        check(&got, &[n(5000.0), n(35000.0), n(5000.0)]);
    }
}

#[test]
fn a_loop_bound_that_is_a_known_boolean_raises() {
    let got = run_in_both(r#"
        local function count(from, to, step)
            local n = 0
            for _ = from, to, step do n += 1 end
            return n
        end
        local function limit() local n = 0 for i = -1, true do n += i end return n end
        local function first(x) local b = x == 1 local n = 0 for i = b, 3 do n += i end return n end
        local function step(x) local n = 0 for i = 1, 3, not x do n += i end return n end
        local out = {}
        for _, f in {limit, first, step, function() return count(1, false, 1) end} do
            local ok, message = pcall(f, 1)
            table.insert(out, tostring(ok) .. " " .. string.gsub(tostring(message), "^.-:%d+: ", ""))
        end
        return table.concat(out, "|"), count(1, 4, 1)
    "#);
    for v in got {
        check(&v, &[
            s("false invalid 'for' limit (number expected, got boolean)|false invalid 'for' initial value (number \
               expected, got boolean)|false invalid 'for' step (number expected, got boolean)|false invalid 'for' \
               limit (number expected, got boolean)"),
            n(4.0),
        ]);
    }
}
