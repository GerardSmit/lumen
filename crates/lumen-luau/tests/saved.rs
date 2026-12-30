//! States of runtimes that go on in another one.

mod common;
#[path = "common/turns.rs"]
mod turns;

use common::on_stack;
use lumen_bind::{register_stored, Host, NativeError, NativeResult, Stored};
use lumen_common::limits::{TickBudget, WhenSpent};
use lumen_common::native::Data;
use lumen_luau::bind::{install_module, Luau};
use lumen_luau::obj::{new_entry, new_native, new_userdata, BoundFn};
use lumen_luau::{ops, LResult, LuauError, Progress, Runtime, Script, Value};
use turns::{same, How, LUA, LUAU, LUAU_NATIVES, LUA_NATIVES, NATIVES, PARTS};

/// A script that moves to another runtime very often, and one that has native code when it does.
fn same_elsewhere(lua: bool, parts: &[&str]) {
    let few = [37, 211].map(|turn| How { rounds: 12, turn: Some(turn), moved: Some(1) });
    let many = How { rounds: 1500, turn: Some(2_000), moved: Some(97) };
    same(lua, parts, &[few[0], few[1], many]);
}

macro_rules! parts_go_on {
    ($($name:ident: $lua:literal, $parts:ident;)*) => {$(
        #[test]
        fn $name() {
            on_stack(64 << 20, || same_elsewhere($lua, $parts));
        }
    )*};
}

parts_go_on! {
    a_native_goes_on_elsewhere: false, NATIVES;
    a_native_of_luau_goes_on_elsewhere: false, LUAU_NATIVES;
    a_shared_native_of_lua_goes_on_elsewhere: true, NATIVES;
    a_native_of_lua_goes_on_elsewhere: true, LUA_NATIVES;
    an_operator_goes_on_elsewhere: false, PARTS;
    an_operator_of_luau_goes_on_elsewhere: false, LUAU;
    a_shared_operator_of_lua_goes_on_elsewhere: true, PARTS;
    an_operator_of_lua_goes_on_elsewhere: true, LUA;
}

/// Run `make` in one runtime, save that, and run `check` there and in one that loaded the state.
#[track_caller]
fn both(lua: bool, prepare: fn(&mut Runtime), make: &str, check: &str) -> String {
    let new = || {
        let mut rt = Runtime::new();
        if lua {
            rt.open_lua();
        }
        prepare(&mut rt);
        rt
    };
    let mut rt = new();
    run(&mut rt, make).unwrap();
    let state = rt.save_state(&[]).unwrap();
    let mut other = new();
    other.restore_state(&state).unwrap();
    // What was loaded can be saved again.
    let state = other.save_state(&[]).unwrap();
    let mut third = new();
    third.restore_state(&state).unwrap();
    let want = run(&mut rt, check).unwrap();
    assert_eq!(run(&mut other, check).unwrap(), want);
    assert_eq!(run(&mut third, check).unwrap(), want);
    want
}

fn run(rt: &mut Runtime, src: &str) -> Result<String, String> {
    let f = rt.load(src.as_bytes(), "=test").map_err(|e| e.message())?;
    let values = rt.run_main(f, &[]).map_err(|e| e.message())?;
    Ok(values.iter().map(ops::default_tostring).collect::<Vec<_>>().join(" "))
}

#[test]
fn values_and_tables_are_the_same_elsewhere() {
    let make = "
        t = {1, 2.5, -0, 0/0, 1/0, -1e300, 'text', string.rep('long ', 100), true, false, 2^31, -2^31, 2^53,
             vector.create(1, 2.5, -3), buffer.fromstring('\\0bytes\\255')}
        t[100] = 'far' t.name = t t[t] = 'itself'
        keys = {}
        for i = 1, 40 do keys[i] = {i} end
        by_object, by_mix = {}, {}
        for i, k in keys do by_object[k] = i by_mix['k' .. i] = i by_mix[i * 3.5] = k by_mix[vector.create(i, 0, 0)] = i end
        for i = 1, 40, 3 do by_object[keys[i]] = nil by_mix['k' .. i] = nil end
        frozen = table.freeze({1, 2, x = 3})
        sized = table.create(10, 'x')
        holes = {1, 2, 3, nil, 5, nil, nil, 8}
        weak = setmetatable({}, {__mode = 'k'})
        weak[keys[1]] = 'kept' weak[{}] = 'gone'
        proxy = newproxy(true)
        getmetatable(proxy).__len = function() return 77 end
        for i = 1, 100 do math.random() end
        shown = {tostring(t), tostring(keys[7]), tostring(print), tostring(proxy)}";
    let check = "
        local out = {}
        local function add(...) for i = 1, select('#', ...) do table.insert(out, tostring((select(i, ...)))) end end
        for i = 1, 14 do add(t[i]) end
        add(buffer.tostring(t[15]), 1 / t[3], t[100], t.name == t, t[t], #t)
        local n = 0
        for k, v in by_object do add(v, by_object[k], by_object[keys[v]]) end
        for k, v in by_mix do add(k, if type(v) == 'table' then v[1] else v) end
        add(by_mix.k2, by_mix[7][1], by_mix[vector.create(5, 0, 0)])
        add(pcall(function() frozen.x = 1 end)) add(table.isfrozen(frozen), table.isfrozen(t))
        add(#sized, #holes, next(holes, 5))
        for k, v in weak do add(k[1], v) end
        add(#proxy, typeof(proxy))
        for i, v in {t, keys[7], print, proxy} do add(tostring(v) == shown[i]) end
        for i = 1, 10 do add(math.random(1000)) end
        add(('x'):upper())
        return table.concat(out, ' ')";
    let said = both(false, |_| (), make, check);
    assert!(said.contains("77 userdata true true true true") && !said.contains("gone"), "{said}");
}

#[test]
fn functions_share_their_variables_elsewhere() {
    let make = "
        local n, name = 0, 'n'
        function up() n += 1 return n end
        function get() return name .. n end
        up() up()
        local function same() return function() return 1 end end
        one, two = same(), same()
        function rec(i) return if i == 0 then 'done' else rec(i - 1) end
        co = coroutine.create(function(a) local b = coroutine.yield(a + 1) local c = coroutine.yield(a + b) error('at ' .. c) end)
        coroutine.resume(co, 1)
        fresh = coroutine.create(function(...) return select('#', ...) end)
        dead = coroutine.create(function() end) coroutine.resume(dead)
        failed = coroutine.create(function() error('x') end) coroutine.resume(failed)
        words = string.gmatch('one two three', '%w+') words()
        wrapped = coroutine.wrap(function() for i = 1, 5 do coroutine.yield(i) end end) wrapped()
        shown = tostring(up) .. tostring(co)";
    let check = "
        local a = {up(), get(), tostring(one == two), rec(1000)}
        table.insert(a, tostring(select(2, coroutine.resume(co, 5))))
        table.insert(a, tostring(select(2, coroutine.resume(co, 'end'))))
        table.insert(a, coroutine.status(co) .. coroutine.status(fresh) .. coroutine.status(dead) .. coroutine.status(failed))
        table.insert(a, select(2, coroutine.resume(fresh, 1, 2, 3)))
        table.insert(a, words()) table.insert(a, wrapped())
        table.insert(a, debug.info(up, 'l') .. debug.info(up, 's') .. debug.info(up, 'n'))
        table.insert(a, debug.traceback(failed))
        table.insert(a, tostring(shown == tostring(up) .. tostring(co)))
        -- What is new is not shown as something that is known.
        for i = 1, 1000 do assert(tostring({}) ~= shown) end
        return table.concat(a, ' ')";
    let said = both(false, |_| (), make, check);
    assert!(said.starts_with("3 n3 true done 6 test:"), "{said}");
}

#[test]
fn lua_is_the_same_elsewhere() {
    let make = "
        env = setmetatable({}, {__index = _G})
        chunk = load('x = (x or 0) + 1 return x', 'chunk', 't', env)
        chunk()
        local f
        do local _ENV = {} function inner() y = (y or 0) + 1 return y end f = inner end
        inner = f inner()
        co = coroutine.create(function() for i, v in ipairs({5, 6, 7}) do coroutine.yield(i, v) end end)
        coroutine.resume(co)
        co2 = coroutine.wrap(function() for k in pairs({a = 1}) do coroutine.yield(k) end return 'end' end)
        co2()
        debug.sethook = nil
        function first() local a = 1 return function() a = a + 1 return a end, function() return a end end
        inc, see = first() inc()
        id = debug.upvalueid(inc, 1)
        shown = tostring(env)";
    let check = "
        inc()
        return chunk(), env.x, rawget(_G, 'x'), inner(), rawget(_G, 'y'), select(3, coroutine.resume(co)), co2(), see(),
            tostring(id == debug.upvalueid(see, 1)), tostring(env) == shown, _VERSION";
    let said = both(true, |_| (), make, check);
    assert!(said.starts_with("2 2 nil 2 nil 6 end 3 true true Lua 5.2"), "{said}");
}

#[test]
fn classes_of_scripts_are_the_same_elsewhere() {
    let make = "
        class Point
            public x: number
            public y
            function sum(self) return self.x + self.y end
            function __tostring(self) return 'Point ' .. self:sum() end
        end
        p = Point { x = 1, y = 2 }
        P = Point";
    let check = "
        local q = P { x = 5, y = 6 }
        p.x += 10
        return p:sum(), tostring(p), tostring(q), typeof(P), pcall(function() return p.z end)";
    let said = both(false, |_| (), make, check);
    assert!(said.starts_with("13 Point 13 Point 11"), "{said}");
}

#[lumen_bind::module(name = "game")]
pub mod game {
    /// Something that a host can save.
    #[class]
    pub struct Chest {
        pub items: Vec<String>,
    }

    #[methods]
    impl Chest {
        #[constructor]
        fn new() -> Chest {
            Chest { items: Vec::new() }
        }

        fn put(&mut self, item: String) -> usize {
            self.items.push(item);
            self.items.len()
        }

        fn list(&self) -> String {
            self.items.join(",")
        }
    }

    /// Something that it cannot.
    #[class]
    pub struct Socket {}

    #[methods]
    impl Socket {
        #[constructor]
        fn new() -> Socket {
            Socket {}
        }
    }

    #[op]
    pub fn double(x: f64) -> f64 {
        x * 2.0
    }
}

#[lumen_bind::module(name = "marks")]
pub mod marks {
    /// A class of which scripts only get instances.
    #[class]
    pub struct Mark {}

    #[methods]
    impl Mark {}
}

impl Stored for marks::Mark {
    const NAME: &'static str = "marks.Mark";

    fn store(&self) -> NativeResult<Data> {
        Ok(Data::List(Vec::new()))
    }

    fn restore(_: Data) -> NativeResult<Self> {
        Ok(marks::Mark {})
    }
}

impl Stored for game::Chest {
    const NAME: &'static str = "game.Chest";

    fn store(&self) -> NativeResult<Data> {
        Ok(Data::List(self.items.iter().map(|item| Data::Str(item.clone())).collect()))
    }

    fn restore(data: Data) -> NativeResult<Self> {
        let Data::List(items) = data else { return Err(NativeError::value_error("no items")) };
        let text = |item| if let Data::Str(text) = item { Ok(text) } else { Err(NativeError::value_error("no item")) };
        Ok(game::Chest { items: items.into_iter().map(text).collect::<Result<_, _>>()? })
    }
}

/// `next()` gives one more each time.
fn next(rt: &mut Runtime, _: &[Value], out: &mut Vec<Value>) -> LResult<()> {
    let Value::Num(n) = rt.callee_upvals()[0] else { unreachable!() };
    rt.set_callee_upval(0, Value::Num(n + 1.0));
    out.push(Value::Num(n));
    Ok(())
}

/// `ask(question)` yields the question, and returns the answer in capitals.
fn ask(rt: &mut Runtime, args: &[Value], out: &mut Vec<Value>) -> LResult<()> {
    let answered = rt.get_global("answered");
    rt.yield_to(answered);
    out.extend_from_slice(args);
    Ok(())
}

fn wait(rt: &mut Runtime, _: &[Value], _: &mut Vec<Value>) -> LResult<()> {
    rt.yield_with(Box::new(|_, _| Ok(Vec::new())));
    Ok(())
}

fn host(rt: &mut Runtime) {
    register_stored::<game::Chest>().unwrap();
    install_module::<game::Module>(rt, Some("game")).unwrap();
    rt.set_global("next_number", new_native("next_number", next, vec![Value::Num(1.0)]));
    rt.set_global("ask", new_native("ask", ask, Vec::new()));
    rt.set_global("wait", new_native("wait", wait, Vec::new()));
    let f = rt.load(b"return function(text) return text:upper() end", "=host").unwrap();
    let answered = rt.run_main(f, &[]).unwrap();
    rt.set_global("answered", answered[0].clone());
    let world = new_userdata(9, None, Box::new(42_u8));
    rt.set_permanent("world", &world);
    rt.set_global("world", world);
}

#[test]
fn what_the_host_gave_scripts_goes_on_elsewhere() {
    let make = "
        chest = game.Chest.new() chest:put('gold')
        same = {chest, chest}
        next_number() next_number()
        double = game.double
        co = coroutine.create(function() return 'said ' .. ask('who') end)
        question = select(2, coroutine.resume(co))
        in_table = {[world] = 'the world'}";
    let check = "
        return chest:put('silver'), same[2]:list(), typeof(chest), next_number(), double(21), question,
            select(2, coroutine.resume(co, 'me')), in_table[world], tostring(getmetatable(chest) == getmetatable(game.Chest.new()))";
    assert_eq!(both(false, host, make, check), "2 gold,silver Chest 3 42 who said ME the world true");
}

#[test]
fn what_cannot_be_saved_is_named() {
    let two = |rt: &mut Runtime, _: &[Value], _: &mut Vec<Value>| -> LResult<()> { rt.work(1) };
    for (make, why) in [
        (
            "here = {list = {1, game.Socket.new()}}",
            "cannot save _G.here.list[2]: it is an object of the host, which needs `register_stored` or `set_permanent`",
        ),
        (
            "local s = game.Socket.new() function use() return s end",
            "cannot save _G.use (its variable 's'): it is an object of the host, which needs `register_stored` or `set_permanent`",
        ),
        (
            "co = coroutine.wrap(wait) co()",
            "a function of the host waits in it that yielded with `yield_with` (`yield_to` can be saved)",
        ),
        ("", "cannot save _G.b: the host has several functions named 'twin', which only `new_entry` or `set_permanent` tells apart"),
    ] {
        let mut rt = Runtime::new();
        host(&mut rt);
        if make.is_empty() {
            rt.set_global("a", new_native("twin", next, vec![Value::Num(1.0)]));
            rt.set_global("b", new_native("twin", two, Vec::new()));
        }
        run(&mut rt, make).unwrap();
        let e = rt.save_state(&[]).unwrap_err().to_string();
        assert!(e.ends_with(why), "{e}");
    }
    let mut rt = Runtime::new();
    let value = new_userdata(3, None, Box::new(1_u8));
    assert_eq!(
        rt.save_state(&[value]).unwrap_err().to_string(),
        "cannot save a userdata of the host: it is an object of the host, which needs `register_stored` or `set_permanent`"
    );
    // Functions of one name that say which they are.
    rt.set_global("a", new_entry("twin", BoundFn { call: next, leaf: None, path: "game::a" }, vec![Value::Num(1.0)]));
    rt.set_global("b", new_entry("twin", BoundFn { call: two, leaf: None, path: "game::b" }, Vec::new()));
    let state = rt.save_state(&[]).unwrap();
    rt.restore_state(&state).unwrap();
    assert_eq!(run(&mut rt, "return a(), a(), select('#', b())").unwrap(), "1 2 0");
}

#[test]
fn a_state_needs_a_runtime_like_the_one_it_is_of() {
    let mut rt = Runtime::new();
    host(&mut rt);
    run(&mut rt, "chest = game.Chest.new()").unwrap();
    let state = rt.save_state(&[]).unwrap();

    let refused = |rt: &mut Runtime, state: &[u8], why: &str| {
        run(rt, "kept = 'as it was' t = {1, 2, 3}").unwrap();
        let e = rt.restore_state(state).unwrap_err().to_string();
        assert!(e.contains(why), "{e}");
        assert_eq!(run(rt, "return kept, #t, math.max(1, 2)").unwrap(), "as it was 3 2");
    };
    let mut bare = Runtime::new();
    refused(&mut bare, &state, "the state needs the permanent value 'world', which this runtime does not have");
    bare.set_permanent("world", &new_userdata(9, None, Box::new(())));
    refused(&mut bare, &state, "', which this runtime does not have");
    let mut lua = Runtime::new();
    lua.open_lua();
    refused(&mut lua, &state, "the state is of a runtime for Luau");
    refused(&mut rt, &state[..state.len() - 1], "");
    refused(&mut rt, b"", "");
    let mut damaged = state.clone();
    *damaged.last_mut().unwrap() ^= 1;
    refused(&mut rt, &damaged, "the saved state is damaged");
    rt.restore_state(&state).unwrap();
    assert_eq!(run(&mut rt, "return kept, chest:list()").unwrap(), "nil ");
}

/// `save()` tries what only the host may do between the turns of scripts.
fn save(rt: &mut Runtime, _: &[Value], _: &mut Vec<Value>) -> LResult<()> {
    rt.save_state(&[]).map(drop).map_err(|e| LuauError::rt(e.0.clone()))?;
    unreachable!("it is refused")
}

#[test]
fn a_script_that_runs_cannot_be_saved() {
    let mut rt = Runtime::new();
    rt.set_global("save", new_native("save", save, Vec::new()));
    for src in ["save()", "coroutine.wrap(save)()", "table.sort({2, 1}, save)"] {
        assert!(run(&mut rt, src).unwrap_err().contains("a script is running"), "{src}");
    }
    let script = Script::new(rt.load(b"save()", "=s").unwrap());
    assert!(script.resume(&mut rt, &[]).unwrap_err().message().contains("a script is running"));
    rt.save_state(&[script.thread()]).unwrap();
}

/// Many scripts with a budget and a limit of memory, as a server has them.
#[test]
fn a_server_goes_on_with_its_scripts() {
    let start = || {
        let mut rt = Runtime::new();
        rt.open_lua();
        rt.sandbox();
        let budget = TickBudget::new(500, WhenSpent::Pause);
        rt.set_tick_budget(Some(budget.clone()));
        rt.set_heap_limit(4 << 20);
        (rt, budget)
    };
    let (mut rt, mut budget) = start();
    let mut scripts: Vec<Script> = (0..20)
        .map(|i| {
            let src = format!(
                "local id, n = {i}, 0
                 while true do
                     local got = coroutine.yield(id, n)
                     for i = 1, 50 * id do n = n + got end
                     local t = {{}}
                     for i = 1, 200 do t[i] = tostring(i) end
                     if n > 10000 then return id, #table.concat(t) end
                 end"
            );
            Script::new(rt.load(src.as_bytes(), "=player").unwrap())
        })
        .collect();
    let mut done = [false; 20];
    let mut said = Vec::new();
    for round in 0.. {
        for (i, script) in scripts.iter().enumerate() {
            if done[i] {
                continue;
            }
            let given = if script.is_paused() { vec![] } else { vec![Value::Num(2.0)] };
            match script.resume(&mut rt, &given).unwrap() {
                Progress::Finished(values) => {
                    done[i] = true;
                    said.push(values.iter().map(ops::default_tostring).collect::<Vec<_>>().join(" "));
                }
                Progress::Paused | Progress::Yielded(_) => {}
            }
            budget.refill(500);
        }
        done[0] = true;
        if done.iter().all(|done| *done) {
            break;
        }
        if round % 5 == 0 {
            let held: Vec<Value> = scripts.iter().map(Script::thread).collect();
            let state = rt.save_state(&held).unwrap();
            (rt, budget) = start();
            scripts = rt.restore_state(&state).unwrap().iter().map(|v| Script::of_thread(v).unwrap()).collect();
        }
    }
    said.sort();
    let mut want: Vec<String> = (1..20).map(|i| format!("{i} 492")).collect();
    want.sort();
    assert_eq!(said, want);
    // The limit still holds for what was loaded.
    let grab = Script::new(rt.load(b"local t = {} while true do t[#t + 1] = {} end", "=grab").unwrap());
    let e = loop {
        match grab.resume(&mut rt, &[]) {
            Ok(_) => budget.refill(100_000),
            Err(e) => break e.message(),
        }
    };
    assert!(e.contains("not enough memory"), "{e}");
}

/// The object of the host has another place in memory in each runtime, and tables tell where theirs are by that.
#[test]
fn a_table_with_a_permanent_key_is_walked_to_its_end() {
    let make = "
        t = {[world] = 'w', [1] = 1, [2] = 2, [2.5] = 3, [true] = 4}
        for i = 1, 40 do t['key' .. i] = i end
        for i = 1, 20 do t[{}] = i end
        seen, count = {}, 0
        walk = coroutine.wrap(function()
            for key, value in pairs(t) do
                if seen[key] then error('twice') end
                seen[key], t[key] = value, nil
                count += 1
                coroutine.yield()
            end
            return 'done'
        end)
        for i = 1, 9 do walk() end";
    let check = "while walk() ~= 'done' do end return count, next(t), seen[world], seen.key7, seen[2.5]";
    assert_eq!(both(false, host, make, check), "65 nil w 7 3");
}

#[test]
fn states_know_functions_that_nothing_has_any_more() {
    let mut rt = Runtime::new();
    rt.set_global("f", new_native("counts", next, vec![Value::Num(5.0)]));
    let with = rt.save_state(&[]).unwrap();
    run(&mut rt, "f() f = nil").unwrap();
    lumen_luau::obj::collect_garbage();
    let without = rt.save_state(&[]).unwrap();
    rt.restore_state(&with).unwrap();
    assert_eq!(run(&mut rt, "return f(), f()").unwrap(), "5 6");
    rt.restore_state(&without).unwrap();
    assert_eq!(run(&mut rt, "return f").unwrap(), "nil");
    rt.restore_state(&with).unwrap();
    assert_eq!(run(&mut rt, "return f(), f()").unwrap(), "5 6");
}

/// The state has the one that is gone, so the other one with its name must not take its place.
#[test]
fn functions_with_one_name_are_not_mistaken_for_each_other() {
    let mut rt = Runtime::new();
    rt.set_global("a", new_native("f", next, vec![Value::Num(5.0)]));
    rt.set_global("b", new_native("f", ask, Vec::new()));
    run(&mut rt, "spare = b b = nil").unwrap();
    let spare = rt.get_global("spare");
    run(&mut rt, "spare = nil").unwrap();
    let state = rt.save_state(&[]).unwrap();
    rt.set_global("b", spare);
    run(&mut rt, "a = nil").unwrap();
    lumen_luau::obj::collect_garbage();
    for _ in 0..2 {
        let error = rt.restore_state(&state).unwrap_err().to_string();
        assert!(error.contains("several functions named 'f'"), "{error}");
        run(&mut rt, "b = nil").unwrap();
        lumen_luau::obj::collect_garbage();
    }
    let mut other = Runtime::new();
    other.set_global("a", new_native("f", next, vec![Value::Num(1.0)]));
    other.restore_state(&state).unwrap();
    assert_eq!(run(&mut other, "return a()").unwrap(), "5");
}

#[test]
fn an_object_of_a_class_that_the_runtime_has_yet_to_make() {
    register_stored::<marks::Mark>().unwrap();
    let give = |rt: &mut Runtime, name: &'static str| {
        Luau::class_object::<marks::Mark>(rt).unwrap();
        let mark = Luau::new_instance(rt, marks::Mark {}).unwrap();
        rt.set_global(name, mark);
    };
    let mut rt = Runtime::new();
    give(&mut rt, "a");
    give(&mut rt, "b");
    let state = rt.save_state(&[]).unwrap();
    let mut other = Runtime::new();
    other.restore_state(&state).unwrap();
    let state = other.save_state(&[]).unwrap();
    for rt in [&mut other, &mut Runtime::new()] {
        rt.restore_state(&state).unwrap();
        assert_eq!(run(rt, "return typeof(a), getmetatable(a) == getmetatable(b)").unwrap(), "Mark true");
        give(rt, "c");
        assert_eq!(run(rt, "return getmetatable(a) == getmetatable(c)").unwrap(), "true");
    }
}
