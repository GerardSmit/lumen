//! `goto`, labels and `_ENV`: interpreted and in native code from the first call.

use lumen_luau::{Runtime, Value};

fn eval(source: &str, native: bool) -> Result<Vec<Value>, String> {
    let mut rt = Runtime::new();
    #[cfg(feature = "jit")]
    { rt.native_all = native; }
    #[cfg(not(feature = "jit"))]
    let _ = native;
    let main = rt.load(source.as_bytes(), "=test").map_err(|e| e.message())?;
    rt.run_main(main, &[]).map_err(|e| e.message())
}

/// The script asserts what it checks and returns `true` when it got to its end.
#[track_caller]
fn passes(source: &str) {
    for native in [false, true] {
        match eval(source, native) {
            Ok(values) => assert!(matches!(values[..], [Value::Bool(true)]), "native: {native}, got {values:?}"),
            Err(e) => panic!("native: {native}: {e}"),
        }
    }
}

#[track_caller]
fn fails(source: &str, message: &str) {
    for native in [false, true] {
        let error = eval(source, native).expect_err("the script fails");
        assert!(error.contains(message), "native: {native}: {error}");
    }
}

#[test]
fn goto_continues_and_leaves_loops() {
    passes(
        "local odd = 0
        for i = 1, 10 do
            if i % 2 == 0 then goto continue end
            odd = odd + i
            ::continue::
        end
        assert(odd == 25)

        local found
        for x = 1, 10 do
            for y = 1, 10 do
                if x * y == 42 then found = x .. 'x' .. y goto done end
            end
        end
        ::done::
        assert(found == '6x7')

        local n = 0
        while true do
            n = n + 1
            for _, v in ipairs({1, 2, 3}) do
                if v == 2 then
                    if n < 5 then goto again end
                    goto out
                end
            end
            ::again::
        end
        ::out::
        assert(n == 5)
        return true",
    );
}

#[test]
fn goto_makes_loops() {
    passes(
        "local i, sum = 0, 0
        ::top::
        i = i + 1
        sum = sum + i
        if i < 100000 then goto top end
        assert(sum == 5000050000)

        local function collatz(n)
            local steps = 0
            ::again::
            if n == 1 then return steps end
            steps = steps + 1
            if n % 2 == 0 then n = n / 2 goto again end
            n = 3 * n + 1
            goto again
        end
        assert(collatz(27) == 111)
        return true",
    );
}

/// A loop with two entries, which no `while` can make.
#[test]
fn goto_into_the_middle_of_a_goto_loop() {
    passes(
        "local function run(skip)
            local log = {}
            local i = 0
            if skip then goto middle end
            ::top::
            log[#log + 1] = 'a'
            ::middle::
            log[#log + 1] = 'b'
            i = i + 1
            if i < 3 then goto top end
            return table.concat(log)
        end
        for _ = 1, 300 do
            assert(run(false) == 'ababab')
            assert(run(true) == 'babab')
        end
        return true",
    );
}

#[test]
fn a_local_after_a_label_is_new_each_time() {
    passes(
        "local fs = {}
        local i = 1
        ::top::
        do
            local x
            assert(x == nil)
            x = i
            fs[i] = function() x = x + 1 return x end
        end
        i = i + 1
        if i <= 3 then goto top end
        assert(fs[1]() == 2 and fs[1]() == 3)
        assert(fs[2]() == 3 and fs[3]() == 4)
        return true",
    );
}

#[test]
fn the_innermost_label_wins() {
    passes(
        "local log = ''
        for i = 1, 2 do
            for j = 1, 2 do
                if j == 1 then goto continue end
                log = log .. i .. j .. ' '
                ::continue::
            end
            if i == 1 then goto continue end
            log = log .. i
            ::continue::
        end
        assert(log == '12 22 2')
        return true",
    );
}

#[test]
fn a_label_at_the_end_of_a_block_is_past_its_locals() {
    passes(
        "local n = 0
        for i = 1, 3 do
            if i == 2 then goto continue end
            local double = i * 2
            n = n + double
            ::continue:: ::also::
        end
        assert(n == 8)
        return true",
    );
    fails(
        "do goto skip local x = 1 ::skip:: print(x) end",
        "test:1: <goto skip> jumps into the scope of local 'x'",
    );
    fails(
        "repeat goto cont local done = true ::cont:: until done",
        "test:1: <goto cont> jumps into the scope of local 'done'",
    );
}

#[test]
fn goto_sees_labels_of_its_own_function_only() {
    fails("goto nowhere", "test:1: no visible label 'nowhere' for <goto>");
    fails("do ::inner:: end\ngoto inner", "test:2: no visible label 'inner' for <goto>");
    fails("::l::\nlocal function f() goto l end", "test:2: no visible label 'l' for <goto>");
    fails("::l::\n::l::", "test:2: label 'l' already defined on line 1");
}

#[test]
fn goto_stays_a_name_and_types_stay_types() {
    passes(
        "local goto = 5
        goto = goto + 1
        assert(goto == 6)
        local t = { goto = 1 }
        assert(t.goto == 1)
        local a = 1 :: number
        local b = a :: any ::label:: assert(b == 1)
        local c = a ::other::
        assert(c == 1)
        return true",
    );
}

#[test]
fn a_goto_leaves_protected_calls_and_coroutines_alone() {
    passes(
        "local co = coroutine.wrap(function()
            local i = 0
            ::top::
            i = i + 1
            coroutine.yield(i)
            if i < 5 then goto top end
            return 'end'
        end)
        for i = 1, 5 do assert(co() == i) end
        assert(co() == 'end')
        return true",
    );
}

#[test]
fn a_local_environment_holds_the_globals() {
    passes(
        "local assert, setmetatable, print = assert, setmetatable, print
        local outer = _ENV
        do
            local _ENV = { y = 2 }
            x = 1
            assert(x == 1 and _ENV.x == 1 and y == 2)
            assert(print == outer.print)
            function f() return x + y end
            assert(_ENV.f() == 3)
        end
        assert(x == nil and f == nil and outer.x == nil)

        local function with(_ENV) return a + b end
        assert(with({ a = 1, b = 2 }) == 3)
        assert(with({ a = 10, b = 20 }) == 30)

        local _ENV = setmetatable({}, { __index = _ENV })
        z = 1
        assert(string.format('%d', z) == '1')
        assert(outer.z == nil)
        return true",
    );
}

#[test]
fn the_environment_is_the_table_of_globals() {
    passes(
        "answer = 42
        assert(_ENV.answer == 42 and _ENV._G.answer == 42 and _ENV == getfenv())
        _ENV.other = 1
        assert(other == 1)
        _ENV['string'] = { format = 'mine' }
        assert(string.format == 'mine')
        local function f() return _ENV end
        assert(f() == _ENV)
        return true",
    );
}

#[test]
fn an_assigned_environment_is_shared_by_the_chunk() {
    passes(
        "local assert, outer = assert, _ENV
        local function get() return name end
        name = 'before'
        assert(get() == 'before' and outer.name == 'before')
        _ENV = { name = 'after' }
        assert(get() == 'after' and name == 'after' and outer.name == 'before')
        local function set(e) _ENV = e end
        set({ name = 'third' })
        assert(name == 'third' and get() == 'third')
        set(outer)
        for i = 1, 3 do total = (total or 0) + i end
        assert(total == 6)
        return true",
    );
    fails("local e = _ENV\n_ENV = nil\nx = 1", "test:3: attempt to index nil with 'x'");
    fails("const _ENV = {}\n_ENV = {}", "test:2: Variable '_ENV' is constant and may not be reassigned");
}

#[test]
fn function_environments_and_env_are_one_thing() {
    passes(
        "local assert, getfenv, setfenv, loadstring = assert, getfenv, setfenv, loadstring
        local function user() return word end
        local other = { word = 'other' }
        local before = _ENV
        setfenv(user, other)
        assert(user() == 'other' and getfenv(user) == other)
        assert(_ENV == before and word == nil)

        local chunk = loadstring('return _ENV, word')
        setfenv(chunk, other)
        local env, value = chunk()
        assert(env == other and value == 'other')
        return true",
    );
    // The module pattern that serves Lua 5.1 and later versions.
    for select in ["if setfenv then setfenv(1, M) else _ENV = M end", "_ENV = M", "local _ENV = M"] {
        passes(&format!(
            "local assert, outer = assert, _ENV
            local M = {{}}
            {select}
            function greet() return 'hello ' .. who end
            who = 'you'
            assert(M.greet() == 'hello you' and M.who == 'you' and outer.who == nil)
            return true"
        ));
    }
    passes(
        "local assert, getfenv, setfenv = assert, getfenv, setfenv
        _ENV = { word = 'one' }
        local function get() return word end
        assert(getfenv(get).word == 'one')
        setfenv(get, { word = 'two' })
        assert(get() == 'two' and getfenv(get).word == 'two')
        return true",
    );
}

/// Imports are kept from one use to the next, until something could change them.
#[test]
fn an_environment_that_was_read_can_change_what_was_imported() {
    passes(
        "local function floor(x) return math.floor(x) end
        for i = 1, 200 do assert(floor(1.5) == 1) end
        local env = _ENV
        env.math = { floor = function() return 'mine' end }
        assert(floor(1.5) == 'mine')
        return true",
    );
}

#[test]
fn casts_of_casts_need_parentheses() {
    passes(
        "local x = 1
        local a = (x :: any) :: number
        local b = (x :: any) :: {number}
        local c = (x :: any) :: (number)
        local d = (x :: any) :: typeof(y)
        local e = (x :: any) ::\"a\"
        assert(a == 1 and b == 1 and c == 1 and d == 1 and e == 1)
        return true",
    );
    fails("local x = 1 local a = x :: any :: number", "Expected identifier when parsing expression, got '::'");
}

#[test]
fn a_label_after_an_expression_is_told_from_a_cast() {
    passes(
        "local calls, t, y = 0, {}, 1
        local function bump() calls = calls + 1 return t end
        local b
        b = y ::one:: bump()
        if calls < 0 then goto two end
        b = y ::two:: t.x = 1
        if calls < 0 then goto three end
        b = y ::three:: (bump)()
        b = y
        ::four:: (bump)()
        b = y
        ::five:: t.y = 2
        b = y ::six:: goto done
        ::done::
        assert(b == 1 and calls == 3 and t.x == 1 and t.y == 2)
        return true",
    );
}

#[test]
fn setfenv_changes_one_function_of_those_that_share_env() {
    passes(
        "local assert, setfenv, getfenv = assert, setfenv, getfenv
        _ENV = _ENV
        x = nil
        local function a() return x end
        local function b() return x end
        for _ = 1, 200 do assert(a() == nil and b() == nil) end
        local env = { x = 1 }
        setfenv(a, env)
        for _ = 1, 200 do assert(a() == 1 and b() == nil) end
        assert(x == nil and getfenv(a) == env and getfenv(b) ~= env)

        local function c()
            setfenv(1, { x = 2 })
            return x, function() return x end
        end
        local own, later = c()
        assert(own == 2 and later() == 2 and x == nil and b() == nil and a() == 1)
        return true",
    );
}
