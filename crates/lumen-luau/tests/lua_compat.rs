//! Running scripts written for PUC Lua: the syntax and, after `open_lua`, the library. Interpreted
//! and in native code from the first call.

use lumen_luau::{Runtime, Value};

fn eval(source: &str, native: bool, lua: bool) -> Result<Vec<Value>, String> {
    let mut rt = Runtime::new();
    #[cfg(feature = "jit")]
    { rt.native_all = native; }
    #[cfg(not(feature = "jit"))]
    let _ = native;
    if lua {
        rt.open_lua();
    }
    let main = rt.load(source.as_bytes(), "=test").map_err(|e| e.message())?;
    rt.run_main(main, &[]).map_err(|e| e.message())
}

#[track_caller]
fn check(source: &str, lua: bool) {
    for native in [false, true] {
        match eval(source, native, lua) {
            Ok(values) => assert!(matches!(values[..], [Value::Bool(true)]), "native: {native}, got {values:?}"),
            Err(e) => panic!("native: {native}: {e}"),
        }
    }
}

/// The script asserts what it checks and returns `true` when it got to its end.
#[track_caller]
fn passes(source: &str) {
    check(source, true);
}

#[track_caller]
fn passes_without_open_lua(source: &str) {
    check(source, false);
}

#[track_caller]
fn fails(source: &str, message: &str) {
    for native in [false, true] {
        let error = eval(source, native, true).expect_err("the script fails");
        assert!(error.contains(message), "native: {native}: {error}");
    }
}

#[test]
fn hexadecimal_floats() {
    passes_without_open_lua(
        "assert(0x1.8p1 == 3 and 0xA.8 == 10.5 and 0x1p-2 == 0.25 and 0x1P+4 == 16 and 0x.8 == 0.5)
        assert(0x1e+2 == 32 and 0x_ff == 255 and 0b10_10 == 10)
        assert(tonumber('0x1.8p1') == 3)
        return true",
    );
    for source in ["return 0x1p", "return 0x1p+", "return 0x1..2", "return 0x.p1", "return 0b1.1"] {
        fails(source, "Malformed number");
    }
}

#[test]
fn empty_statements() {
    passes(
        ";;; local a = 1;; do ; end ; if a then ;; end
        local function f() return; end
        f()
        return a == 1;",
    );
    fails("return 1;;", "Expected <eof>");
    assert!(eval("local a = 1;; return a", false, false).is_err());
}

#[test]
fn a_call_may_start_on_a_new_line() {
    let source = "local function id(x) return x end
        local v = id
        ('x')
        return v == 'x'";
    passes(source);
    let error = eval(source, false, false).expect_err("ambiguous");
    assert!(error.contains("Ambiguous syntax"), "{error}");
}

#[test]
fn nothing_is_there_without_open_lua() {
    passes_without_open_lua(
        "assert(load == nil and string.gfind == nil and math.mod == nil)
        assert(debug.getinfo == nil and debug.getlocal == nil and debug.setupvalue == nil)
        assert(debug.getregistry == nil and debug.setmetatable == nil)
        local t = setmetatable({1}, { __pairs = function() error('called') end })
        local n = 0
        for _ in pairs(t) do n += 1 end
        assert(n == 1)
        local proxy = setmetatable({}, { __newindex = function() error('called') end })
        table.insert(proxy, 1)
        assert(rawget(proxy, 1) == 1)
        assert(not pcall(string.format, '%s', {}) and not pcall(string.format, '%a', 1))
        return true",
    );
}

#[test]
fn load_compiles_strings_and_readers() {
    passes(
        "assert(load('return 1 + 1')() == 2)
        local pieces, i = { 'return ', '4', '2' }, 0
        assert(load(function() i += 1 return pieces[i] end)() == 42)
        local j = 0
        assert(load(function() j += 1 if j == 1 then return 'return 7' end return '' end)() == 7)
        local f, message = load(function() return {} end)
        assert(f == nil and message:find('must return a string'))
        f, message = load(function() error('broken') end)
        assert(f == nil and message:find('broken'))
        f, message = load('return (')
        assert(f == nil and type(message) == 'string')
        f, message = load('return 1', 'x', 'b')
        assert(f == nil and message == \"attempt to load a text chunk (mode is 'b')\")
        assert(load('return 1', 'x', 't')() == 1)
        assert(select(2, pcall(load('error(\"bad\")', '=named'))):find('named:1: bad'))
        return true",
    );
}

#[test]
fn load_takes_an_environment() {
    passes(
        "local env = { x = 5 }
        assert(load('return x', 'c', 't', env)() == 5)
        load('y = x + 1', 'c', 't', env)()
        assert(env.y == 6 and y == nil)
        assert(load('local function f() return x end return f()', 'c', 'bt', env)() == 5)
        assert(load('return _ENV', 'c', 't', env)() == env)
        assert(load('local a = _ENV.x; _ENV = { x = 9 } return a + x', 'c', 't', env)() == 14)
        assert(not pcall(load('return x', 'c', 't', nil)) or load('return x', 'c', 't', nil)() == nil)
        x = 1
        assert(load('return x')() == 1)
        return true",
    );
}

#[test]
fn pairs_and_ipairs_follow_metamethods() {
    passes(
        "local t = setmetatable({}, { __pairs = function(self) return next, { a = 1 }, nil, 'extra' end })
        local keys = ''
        for k, v in pairs(t) do keys ..= k .. v end
        assert(keys == 'a1')
        assert(select('#', pairs(t)) == 3)
        local proxy = setmetatable({}, { __index = function(_, i) if i <= 3 then return i * 10 end return nil end })
        local sum = 0
        for i, v in ipairs(proxy) do sum += i + v end
        assert(sum == 66)
        local plain = 0
        for _, v in ipairs({ 1, 2, 3 }) do plain += v end
        for _, v in pairs(setmetatable({ 4 }, {})) do plain += v end
        assert(plain == 10)
        assert(not pcall(pairs, 1))
        return true",
    );
}

#[test]
fn table_functions_follow_metamethods() {
    passes(
        "local data = {}
        local proxy = setmetatable({}, {
            __index = data,
            __newindex = data,
            __len = function() return #data end,
        })
        table.insert(proxy, 'b')
        table.insert(proxy, 'c')
        table.insert(proxy, 1, 'a')
        assert(rawlen(proxy) == 0 and table.concat(data) == 'abc')
        assert(table.concat(proxy, ',') == 'a,b,c')
        assert(table.concat(proxy, '', 2, 3) == 'bc')
        local a, b, c = table.unpack(proxy)
        assert(a == 'a' and b == 'b' and c == 'c')
        assert(select('#', unpack(proxy)) == 3)
        assert(table.remove(proxy, 1) == 'a' and table.concat(data) == 'bc')
        assert(table.remove(proxy) == 'c' and #data == 1)
        table.move({ 'x', 'y' }, 1, 2, 2, proxy)
        assert(table.concat(data) == 'bxy')
        assert(table.concat(table.move(proxy, 1, 3, 1, {})) == 'bxy')
        table.sort(proxy, function(l, r) return l > r end)
        assert(table.concat(data) == 'yxb')
        table.sort(proxy)
        assert(table.concat(data) == 'bxy')
        local plain = { 3, 1, 2 }
        table.sort(plain)
        table.insert(plain, 4)
        assert(table.concat(plain) == '1234' and table.remove(plain) == 4)
        return true",
    );
}

#[test]
fn time_takes_local_time_of_any_year() {
    passes(
        "for _, year in ipairs({1950, 1969, 1970, 2024}) do
            local t = os.time({year = year, month = 7, day = 2, hour = 13, min = 5, sec = 9})
            local back = os.date('*t', t)
            assert(back.year == year and back.month == 7 and back.day == 2 and back.hour == 13 and back.min == 5 and back.sec == 9)
        end
        assert(os.time({year = 1960, month = 1, day = 1}) < 0)
        assert(os.time({year = 2024, month = 14, day = -3}) == os.time({year = 2025, month = 1, day = 28}))
        os.time({year = 1e300, month = -1e300, day = 1e300, hour = 0/0})
        return true",
    );
}

#[test]
fn sort_asks_for_the_length() {
    passes(
        "local t = setmetatable({3, 1, 2}, {__len = function() return 2 end})
        table.sort(t)
        assert(t[1] == 1 and t[2] == 3 and t[3] == 2)
        local ok, why = pcall(table.sort, setmetatable({}, {__len = function() return 8 end}))
        assert(not ok and why:find('attempt to compare', 1, true))
        return true",
    );
}

#[test]
fn sort_with_a_comparator() {
    passes(
        "local t = {}
        for i = 1, 1000 do t[i] = (i * 7919) % 1009 end
        table.sort(t, function(a, b) return a < b end)
        for i = 2, #t do assert(t[i - 1] <= t[i]) end
        assert(not pcall(table.sort, t, function() return true end))
        assert(#t == 1000)
        table.sort({}, function() error('not called') end)
        assert(not pcall(table.sort, table.freeze({ 2, 1 }), function(a, b) return a < b end))
        assert(not pcall(table.sort, { 2, 1 }, 1))
        return true",
    );
}

#[test]
fn callbacks_may_yield() {
    passes(
        "local yields = 0
        local co = coroutine.wrap(function()
            local t = { 3, 1, 2 }
            table.sort(t, function(a, b) coroutine.yield('more') return a < b end)
            local s, n = string.gsub('a b c', '%a', function(c) return coroutine.yield('more') or c:upper() end)
            local v = setmetatable({}, { __tostring = function() coroutine.yield('more') return 'v' end })
            local text = tostring(v)
            print(v)
            return table.concat(t) .. s .. n .. text
        end)
        local r = co()
        while r == 'more' do
            yields += 1
            r = co()
        end
        assert(yields > 4 and r == '123A B C3v', r)
        return true",
    );
}

#[test]
fn gsub_with_a_function_matches_like_the_native() {
    passes(
        "local function upper(...) return (...):upper() end
        local s, n = ('hello world'):gsub('o', upper)
        assert(s == 'hellO wOrld' and n == 2)
        assert(('abc'):gsub('', function() return '-' end) == '-a-b-c-')
        assert(('aaa'):gsub('^a', upper) == 'Aaa')
        assert(('aaa'):gsub('a', upper, 2) == 'AAa')
        assert(('k=v'):gsub('(%w)=(%w)', function(k, v) return v .. '=' .. k end) == 'v=k')
        assert(('abc'):gsub('b', function() return false end) == 'abc')
        assert(not pcall(string.gsub, '12', ')', upper))
        assert(('a)'):gsub('%)', function() return 'b' end) == 'ab')
        assert(('abc'):gsub('b', function() return 5 end) == 'a5c')
        assert(not pcall(string.gsub, 'a', 'a', function() return {} end))
        assert(('abc'):gsub('b', 'x') == 'axc')
        return true",
    );
}

#[test]
fn strings() {
    passes(
        "assert(string.rep('a', 3, ',') == 'a,a,a' and ('ab'):rep(2) == 'abab')
        assert(string.rep('a', 0, ',') == '' and string.rep('', 3, '-') == '--')
        local words = {}
        for w in string.gfind('one two', '%a+') do words[#words + 1] = w end
        assert(table.concat(words, '+') == 'one+two')
        local v = setmetatable({}, { __tostring = function() return 'custom' end })
        assert(string.format('%s|%s|%s|%5s', v, nil, true, 1) == 'custom|nil|true|    1')
        assert(tostring(v) == 'custom' and tostring(nil) == 'nil')
        assert(string.format('%a', 3) == '0x1.8p+1' and string.format('%A', 0.5) == '0X1P-1')
        assert(string.format('%q %q %q %q', 12, 1e15, true, nil) == '\"12\" \"1e+15\" true nil')
        assert(string.format('%q', 'a\"b') == '\"a\\\\\"b\"')
        assert(string.format('%i', 3) == '3' and #os.date('%Y', -1e8) == 4)
        return true",
    );
}

#[test]
fn math_and_utf8() {
    passes(
        "assert(math.mod(7, 3) == 1)
        assert(math.atan(1, 1) == math.pi / 4 and math.atan(1) == math.pi / 4)
        assert(math.atan(1, 0) == math.pi / 2)
        local s = 'a\\u{20AC}b'
        local first, last = utf8.offset(s, 2)
        assert(first == 2 and last == 4)
        first, last = utf8.offset(s, 3)
        assert(first == 5 and last == 5)
        first, last = utf8.offset(s, 4)
        assert(first == 6 and last == 6)
        assert(utf8.offset(s, 6) == nil)
        return true",
    );
}

#[test]
fn coroutine_running_tells_the_main_thread() {
    passes(
        "local main, is_main = coroutine.running()
        assert(type(main) == 'thread' and is_main == true)
        local co
        co = coroutine.create(function()
            local me, m = coroutine.running()
            assert(me == co and m == false)
        end)
        assert(coroutine.resume(co))
        return true",
    );
}

#[test]
fn getinfo() {
    passes(
        "local function f(a, b)
            local info = debug.getinfo(1)
            return info
        end
        local info = f()
        assert(info.what == 'Lua' and info.short_src == 'test' and info.source == '@test')
        assert(info.linedefined == 1 and info.currentline == 2 and info.lastlinedefined >= 3)
        assert(info.nparams == 2 and info.isvararg == false and info.func == f)
        assert(info.name == 'f' and info.namewhat == 'local' and info.istailcall == false)
        local by_value = debug.getinfo(f, 'SuL')
        assert(by_value.linedefined == 1 and by_value.activelines[2] and by_value.currentline == nil)
        assert(debug.getinfo(1, 'S').what == 'main')
        local c = debug.getinfo(math.abs)
        assert(c.what == 'C' and c.source == '=[C]' and c.short_src == '[C]' and c.linedefined == -1)
        assert(debug.getinfo(0, 'n').name == 'getinfo')
        assert(debug.getinfo(50) == nil)
        pcall(debug.getinfo, 0/0)
        local function last() return debug.getinfo(1, 'nt') end
        local function calls() return last() end
        local info, other = calls(), last()
        assert(info.istailcall and info.name == nil and not other.istailcall and other.name == 'last')
        assert(loadstring(function() return nil end) and loadstring('return 4')() == 4)
        assert(not pcall(debug.getinfo, 1, '?'))
        assert(load('return debug.getinfo(1, \"S\").source', '=chunk')() == '=chunk')
        local co = coroutine.create(function() coroutine.yield() end)
        coroutine.resume(co)
        assert(debug.getinfo(co, 1, 'l').currentline > 0)
        return true",
    );
}

#[test]
fn locals() {
    passes(
        "local function f(first, ...)
            local x = select('#', ...) + 10
            local seen = {}
            local i = 1
            while true do
                local name, value = debug.getlocal(1, i)
                if not name then break end
                seen[name] = value
                i += 1
            end
            assert(seen.first == 'p' and seen.x == 12)
            local name, value = debug.getlocal(1, -2)
            assert(name == '(*vararg)' and value == 'b')
            return first, x
        end
        local first, x = f('p', 'a', 'b')
        assert(first == 'p' and x == 12)
        assert(debug.getlocal(f, 1) == 'first' and debug.getlocal(f, 2) == nil)
        assert(not pcall(debug.getlocal, 40, 1))
        local co = coroutine.create(function(p) coroutine.yield() return p end)
        coroutine.resume(co, 5)
        local name, value = debug.getlocal(co, 1, 1)
        assert(name == 'p' and value == 5)
        return true",
    );
}

#[test]
fn upvalues() {
    passes(
        "local function make(v)
            local n = v
            return function(set) if set then n = set end return n end
        end
        local a, b = make(tonumber('1')), make(tonumber('2'))
        local name, value = debug.getupvalue(a, 1)
        assert(name == 'n' and value == 1)
        assert(debug.getupvalue(a, 2) == nil and debug.getupvalue(print, 1) == nil)
        assert(debug.setupvalue(a, 1, 10) == 'n' and a() == 10)
        assert(debug.upvalueid(a, 1) ~= debug.upvalueid(b, 1))
        local fixed = a
        local ok, message = pcall(debug.setupvalue, function() return fixed end, 1, b)
        assert(not ok and message:find('nothing assigns', 1, true))
        local chunk = load('local x = _ENV; _ENV = x; return y', 'c', 't', { y = 1 })
        assert(debug.getupvalue(chunk, 1) == '_ENV')
        debug.setupvalue(chunk, 1, { y = 2 })
        assert(chunk() == 2)
        return true",
    );
}

#[test]
fn metatables_and_registry() {
    passes(
        "local t = setmetatable({}, { __metatable = 'locked' })
        assert(type(debug.getmetatable(t)) == 'table')
        assert(debug.setmetatable(t, nil) == t and getmetatable(t) == nil)
        debug.setmetatable(5, { __index = { double = function(n) return n * 2 end } })
        local n = 4
        assert(n:double() == 8)
        local registry = debug.getregistry()
        assert(next(registry) == nil and registry == debug.getregistry())
        return true",
    );
}

#[test]
fn load_from_a_function_is_held_to_the_allocation_limit() {
    let mut rt = Runtime::new();
    rt.open_lua();
    rt.set_alloc_limit(1 << 20);
    let source = "local piece = string.rep(' ', 65536)
        local n = 0
        local f, message = load(function() n += 1 if n <= 64 then return piece end end)
        assert(f == nil and message == 'not enough memory', message)
        assert(n < 20, n)
        return true";
    let main = rt.load(source.as_bytes(), "=test").unwrap_or_else(|e| panic!("{}", e.message()));
    let values = rt.run_main(main, &[]).unwrap_or_else(|e| panic!("{}", e.message()));
    assert!(matches!(values[..], [Value::Bool(true)]), "got {values:?}");
}

#[test]
fn numbers_are_written_as_lua_5_2_writes_them() {
    passes(
        "local cases = {
            { 0.1 + 0.2, '0.3' }, { 1e15, '1e+15' }, { 1e14, '1e+14' }, { 1e13, '10000000000000' },
            { 2^53, '9.007199254741e+15' }, { 1 / 3, '0.33333333333333' }, { 1 / 0, 'inf' }, { -1 / 0, '-inf' },
            { -0.0, '-0' }, { -123456.5, '-123456.5' }, { 1e-5, '1e-05' }, { 100, '100' },
        }
        for _, case in cases do
            local n, text = case[1], case[2]
            assert(tostring(n) == text, text)
            assert(n .. '' == text and '' .. n == text, text)
            assert(string.format('%s', n) == text, text)
            assert(table.concat({ n }) == text, text)
            assert((('x'):gsub('x', function() return n end)) == text, text)
            assert((('x'):gsub('x', { x = n })) == text, text)
            assert(string.len(n) == #text and string.upper(n) == text:upper(), text)
            assert(select(2, pcall(assert, false, n)):sub(-#text) == text, text)
        end
        local a, b = 1e15, 0.5
        assert('<' .. a .. '|' .. b .. '>' == '<1e+15|0.5>')
        local shown = setmetatable({}, { __tostring = function() return 1e15 end })
        assert(tostring(shown) == '1e+15')
        return true",
    );
    passes_without_open_lua(
        "assert(tostring(0.1 + 0.2) == '0.30000000000000004' and 1e15 .. '' == '1000000000000000')
        return true",
    );
}

#[test]
fn inf_and_nan_are_no_numbers() {
    passes(
        "for _, s in { 'nan', 'inf', '-inf', 'infinity', ' -inf ' } do
            assert(tonumber(s) == nil, s)
            assert(not pcall(function() return s + 0 end), s)
        end
        assert(tonumber('0x1p4') == 16 and tonumber('1e999') == 1 / 0 and tonumber(nil) == nil)
        assert(not pcall(tonumber))
        return true",
    );
}

#[test]
fn tonumber_with_a_base() {
    passes(
        "assert(tonumber('-9', 30) == -9 and tonumber('+9', 30) == 9 and tonumber(' 11 ', 2) == 3)
        assert(tonumber(10, 16) == 16 and tonumber('z', 36) == 35 and tonumber('10', 10) == 10)
        for _, case in { { '1.5', 10 }, { '0x10', 16 }, { '2', 2 }, { '', 10 }, { '-', 10 }, { '- 1', 10 }, { '1e3', 10 } } do
            assert(tonumber(case[1], case[2]) == nil, case[1])
        end
        assert(not pcall(tonumber, 10, 1) and not pcall(tonumber, {}, 10))
        return true",
    );
}

#[test]
fn table_positions_are_checked() {
    passes(
        "local t = {}
        assert(select('#', table.remove(t)) == 1 and select('#', table.remove(t, 0)) == 1)
        t[0] = 'z'
        assert(table.remove(t) == 'z' and t[0] == nil)
        for _, list in { { 1, 2 }, setmetatable({ 1, 2 }, {}) } do
            assert(not pcall(table.remove, list, 4) and not pcall(table.remove, list, 0))
            assert(not pcall(table.insert, list, 4, 5) and not pcall(table.insert, list, 0, 5))
            assert(table.remove(list, 3) == nil and #list == 2)
            table.insert(list, 3, 5)
            assert(table.remove(list, 1) == 1 and table.concat(list) == '25')
        end
        return true",
    );
}

#[test]
fn comparisons_take_the_metamethod_of_either_side() {
    passes(
        "local A = setmetatable({}, { __lt = function() return 1 end })
        assert((A < 1) == true and (1 < A) == true and (A > 1) == true)
        assert((A <= 1) == false and (1 >= A) == false)
        assert((A < 'x') == true and ('x' < A) == true)
        local B = setmetatable({}, { __le = function() return nil end })
        assert((A <= B) == false and (B <= A) == false)
        assert(not pcall(function() return B < 1 end))
        assert(#setmetatable({}, { __len = function() return 'x' end }) == 'x')
        return true",
    );
}

#[test]
fn base_functions_as_in_lua_5_2() {
    passes(
        "assert(_VERSION == 'Lua 5.2')
        assert(not pcall(setmetatable, {}) and pcall(setmetatable, {}, nil))
        assert(not pcall(debug.setmetatable, {}) and not pcall(debug.getmetatable))
        assert(xpcall(function() return 1 end, 5))
        for _, handler in { 5, false } do
            assert(xpcall(error, handler) == false)
        end
        assert(xpcall(error, nil) == false and not pcall(xpcall, print))
        for _, option in { 'collect', 'stop', 'restart', 'generational', 'incremental' } do
            assert(collectgarbage(option) == 0, option)
        end
        assert(collectgarbage('isrunning') == true and type(collectgarbage('step', 1)) == 'boolean')
        assert(collectgarbage('setpause', 150) == 200 and collectgarbage('setpause', 200) == 150)
        assert(collectgarbage('setstepmul', 200) == 200 and collectgarbage('setmajorinc', 200) == 200)
        local step = ipairs({})
        assert(select('#', step({}, 1)) == 1 and select('#', step({ 1 }, 1)) == 1)
        local indexed = ipairs(setmetatable({}, { __index = {} }))
        assert(select('#', indexed(setmetatable({}, { __index = {} }), 0)) == 1)
        local sum = 0
        for i, v in ipairs({ 1, 2, 3 }) do sum += i + v end
        assert(sum == 12)
        assert(('abc'):gsub('.', 'x', -1) == 'xxx')
        assert(('abc'):gsub('.', function() return 'y' end, -1) == 'yyy')
        return true",
    );
}

#[test]
fn format_as_in_lua_5_2() {
    passes(
        r#"assert(string.format('[%05s|%-05s|%+5s|%05c|%-05c]', 'ab', 'ab', 'ab', 65, 65) == '[000ab|ab   |   ab|0000A|A    ]')
        assert(string.format('%q', 'a\0b\0001\t\r\n\127"\\') == '"a\\0b\\0001\\9\\13\\\n\\127\\"\\\\"')
        assert(pcall(string.format, '%.3q', 'ab'))
        return true"#,
    );
}

#[test]
fn ipairs_follows_its_metamethod() {
    passes(
        r#"local t = setmetatable({ 1, 2 }, {
            __ipairs = function(self) return function(s, i) if i < 3 then return i + 1, s end end, 'state', 0, 'extra' end,
            __index = function() error('not asked') end,
        })
        assert(select('#', ipairs(t)) == 3)
        local n = 0
        for i, v in ipairs(t) do assert(v == 'state') n = n + i end
        assert(n == 6)
        local one = setmetatable({}, { __ipairs = function() return 1 end })
        local a, b, c = ipairs(one)
        assert(a == 1 and b == nil and c == nil and select('#', ipairs(one)) == 3)
        assert(not pcall(ipairs, setmetatable({}, { __ipairs = false })))
        assert(not pcall(ipairs, 7) and not pcall(ipairs))
        debug.setmetatable(5, { __ipairs = function(v) return 'f', v, 3 end })
        local f, s, i = ipairs(7)
        debug.setmetatable(5, nil)
        assert(f == 'f' and s == 7 and i == 3)
        local co = coroutine.wrap(function()
            local yielding = setmetatable({}, { __ipairs = function()
                return function(_, i) if i < 2 then coroutine.yield(i) return i + 1, 'v' end end, nil, 0
            end })
            for _ in ipairs(yielding) do end
            return 'done'
        end)
        local x = co()
        local y = co()
        assert(x == 0 and y == 1 and co() == 'done')
        return true"#,
    );
}

#[test]
fn getinfo_names_the_call() {
    passes(
        r#"local function who()
            local info = debug.getinfo(2, 'n')
            return tostring(info.namewhat) .. ' ' .. tostring(info.name)
        end
        local function expect(got, want) assert(got == want, got .. ', not ' .. want) end
        local t = { m = function() local r = who() return r end, a = {} }
        t.a.b = t.m
        t[1] = t.m
        g = t.m
        local r = t.m() expect(r, 'field m')
        r = t:m() expect(r, 'method m')
        r = t.a.b() expect(r, 'field b')
        r = t['m']() expect(r, 'field m')
        r = t[1]() expect(r, 'field ?')
        r = g() expect(r, 'global g')
        r = _ENV.g() expect(r, 'global g')
        local l = function() local r = who() return r end
        r = l() expect(r, 'local l')
        local function outer() local r = l() return r end
        r = outer() expect(r, 'upvalue l')
        r = (function() local r = who() return r end)() expect(r, ' nil')
        local ok, message = pcall(t.m)
        expect(message, ' nil')
        local seen
        for _ in function() seen = who() end do end
        expect(seen, 'for iterator for iterator')
        table.sort({ 2, 1 }, function(a, b) seen = who() return a < b end)
        expect(seen, ' nil')
        coroutine.wrap(function() local r = who() seen = r end)()
        expect(seen, ' nil')
        return true"#,
    );
}

#[test]
fn date_takes_the_modifiers_of_c() {
    passes(
        r#"local at = 951782400
        for _, c in ipairs({ 'Ec', 'EC', 'Ex', 'EX', 'Ey', 'EY', 'Od', 'Oe', 'OH', 'OI', 'Om', 'OM', 'OS', 'Ou', 'OU', 'OV', 'Ow', 'OW', 'Oy' }) do
            assert(os.date('!%' .. c, at) == os.date('!%' .. string.sub(c, 2), at), c)
        end
        assert(os.date('!%Od', at) == '29' and os.date('!%F %T', 0) == '1970-01-01 00:00:00')
        for _, bad in ipairs({ '%Ed', '%Oc', '%E', '%O', '%Oa', '%OY', '%EH', '%k', '%', 'a%', '%EOd' }) do
            assert(not pcall(os.date, '!' .. bad, 0), bad)
        end
        return true"#,
    );
}

#[test]
fn hexadecimal_formats() {
    passes(
        r#"local function is(want, format, value)
            local got = string.format(format, value)
            assert(got == want, format .. ': ' .. got .. ', not ' .. want)
        end
        is('  0x2p-4', '%8.a', 0.1)
        is('0x1.ap-4', '%.1a', 0.1)
        is('0X1.999999999999A00P-4', '%.15A', 0.1)
        is('0x2.p+7', '%#.0a', 255.5)
        is('0x0p+0', '%a', 0)
        is('-0x0.00p+0', '%.2a', -0.0)
        is('0x1p-1074', '%a', 2 ^ -1074)
        is('0x1.8p-1023', '%a', 2 ^ -1023 * 1.5)
        is('0x1.f8p+0   |', '%-12a|', 1.96875)
        is('0x00001.8p+0', '%012a', 1.5)
        is('-0x000001p+0', '%012a', -1)
        is('+0x1.80p+1', '%+08.2a', 3)
        is(' 0X1P+0', '%- 1A', 1)
        is('0X0001.P+0', '%#010.0A', 1)
        is(' INF', '%- 1A', 1 / 0)
        is('    +inf', '%+08.2a', 1 / 0)
        is('        -inf', '%012a', -1 / 0)
        is('     nan', '%8.a', 0 / 0)
        is('nan', '%+a', 0 / 0)
        assert(not pcall(string.format, '%100a', 1))
        return true"#,
    );
}

#[test]
fn bit32_rounds_fractions() {
    passes(
        r#"assert(bit32.lshift(1.5, 23) == 16777216 and bit32.lshift(2.5, 0) == 2 and bit32.band(3.5) == 4)
        assert(bit32.band(-1.5) == 4294967294 and bit32.band(-0.5) == 0 and bit32.bnot(0.5) == 4294967295)
        assert(bit32.band(2 ^ 32 + 1.5) == 2 and bit32.band(1 / 0) == 0 and bit32.band(0 / 0) == 0)
        assert(bit32.lshift(1, 1.5) == 2 and bit32.lshift(1, 2.5) == 4 and bit32.rshift(8, -1.5) == 16)
        assert(bit32.extract(255.5, 1.5, 2.5) == 0 and bit32.replace(0, 3.5, 1.5, 2.5) == 0)
        return true"#,
    );
}

#[test]
fn natives_take_no_inf_and_nan_texts() {
    passes(
        r#"local function refused(...)
            local ok, message = pcall(...)
            assert(not ok and string.find(message, 'number expected, got string', 1, true), tostring(message))
        end
        refused(math.tan, 'inf')
        refused(math.atan, 'nan')
        refused(math.floor, '-inf')
        refused(math.max, 1, 'nan')
        refused(string.format, '%g', 'nan')
        refused(string.format, '%d', 'nan')
        refused(string.rep, 'x', 'inf')
        refused(string.sub, 'abc', 'nan')
        refused(string.char, 'inf')
        refused(string.byte, 'a', 'nan')
        refused(bit32.band, 'inf')
        refused(table.concat, {}, '', 'inf')
        refused(table.unpack, {}, 'nan', 2)
        refused(table.insert, {}, 'inf', 1)
        refused(select, 'inf', 1)
        refused(error, 'x', 'nan')
        refused(os.difftime, 'inf')
        refused(collectgarbage, 'step', 'inf')
        assert(not pcall(os.time, { day = 'inf', month = 1, year = 2000 }))
        assert(math.floor('0x10') == 16 and math.abs('  -1e1  ') == 10 and string.format('%s', 'nan') == 'nan')
        return true"#,
    );
}

#[test]
fn error_writes_numbers_as_lua_does() {
    passes(
        r#"local ok, message = pcall(function() error(2 ^ 53) end)
        assert(not ok and string.sub(message, -18) == '9.007199254741e+15', message)
        local _, plain = pcall(error, 1e15, 0)
        assert(plain == 1e15)
        return true"#,
    );
}

/// Ties go to the even digit, as C has it in its default rounding mode.
#[test]
fn hexadecimal_formats_round_ties_to_even() {
    passes(
        "local cases = {
            { 1.5, '%.0a', '0x2p+0' }, { 0x1.08p0, '%.1a', '0x1.0p+0' }, { 0x1.18p0, '%.1a', '0x1.2p+0' },
            { 0x1.f8p0, '%.1a', '0x2.0p+0' }, { 0x1.0800000000001p0, '%.1a', '0x1.1p+0' },
        }
        for _, case in cases do
            local got = string.format(case[2], case[1])
            assert(got == case[3], got)
        end
        return true",
    );
}

#[test]
fn a_returned_call_takes_the_place_of_its_caller() {
    passes(
        r##"
        local function loop(n, a) if n == 0 then return "done", a end return loop(n - 1, a + n) end
        local s, sum = loop(300000, 0)
        assert(s == "done" and sum == 45000150000)
        assert(select(3, pcall(loop, 300000, 1)) == 45000150001)
        local even, odd
        function even(n) if n == 0 then return true end return odd(n - 1) end
        function odd(n) if n == 0 then return false end return even(n - 1) end
        assert(even(300001) == false)
        local t = {}
        function t:go(n) if n == 0 then return self end return self:go(n - 1) end
        assert(t:go(300000) == t)
        local c = setmetatable({}, {__call = function(self, n) if n == 0 then return self end return self(n - 1) end})
        assert(c(300000) == c)
        local function list(n, ...) if n == 0 then return select("#", ...), ... end return list(n - 1, ...) end
        local n, a, b, d = list(100000, 1, nil, 3)
        assert(n == 3 and a == 1 and b == nil and d == 3)
        local function fail(n) if n == 0 then error("deep", 0) end return fail(n - 1) end
        local ok, why = pcall(fail, 300000)
        assert(not ok and why == "deep")
        local function gives(n) if n % 1000 == 0 then coroutine.yield(n) end if n == 0 then return "end" end return gives(n - 1) end
        local co = coroutine.wrap(gives)
        assert(co(3000) == 3000 and co() == 2000 and co() == 1000 and co() == 0 and co() == "end")
        return true
        "##,
    );
}

#[test]
fn nothing_but_a_returned_call_is_a_tail_call() {
    passes(
        r##"
        local function deep(n) if n == 0 then return 1, 2 end return (deep(n - 1)) end
        assert(select("#", deep(50)) == 1)
        local function add(n) if n == 0 then return 0 end return 1 + add(n - 1) end
        assert(add(5000) == 5000)
        assert(not pcall(function() local function forever(n) return (forever(n + 1)) end return forever(1) end))
        return true
        "##,
    );
}

#[test]
fn sorting_compares_as_lua_does() {
    passes(
        r##"
        local t, seen = {}, {}
        for i, k in ipairs({3, 1, 2, 3, 1, 2, 3}) do t[i] = {k = k, i = i} end
        table.sort(t, function(a, b) seen[#seen + 1] = a.i .. b.i return a.k < b.k end)
        local order = {}
        for i = 1, #t do order[i] = t[i].k .. t[i].i end
        assert(table.concat(order, " ") == "15 12 26 23 31 34 37", table.concat(order, " "))
        assert(table.concat(seen, " ") == "71 41 74 24 34 64 54 44 45 51 35 13 23 63 36 33 32 65 25 62", table.concat(seen, " "))
        local ok, why = pcall(table.sort, {3, 1, 2, 5, 4, 9, 8, 7}, function() return true end)
        assert(not ok and why == "invalid order function for sorting")
        return true
        "##,
    );
}

/// Luau and Lua make one function of an expression that captures nothing, as long as the environment is
/// the same.
#[test]
fn functions_that_capture_nothing_are_made_once() {
    let src = r#"
        local function make() return function() return print end end
        local first = make()
        assert(first == make())
        local function captures(x) return function() return x end end
        local one = captures(1)
        assert(one ~= captures(1))
        local t = {}
        for i = 1, 200 do t[i] = function() return i end end
        assert(t[1] ~= t[2])
        for i = 1, 200 do t[i] = function() return "same" end end
        assert(t[1] == t[200] and t[1]() == "same")
        return true
    "#;
    passes(src);
    let mut rt = Runtime::new();
    let f = rt.load(src.as_bytes(), "=test").unwrap();
    assert!(rt.call(&f, &[]).is_ok());
    let image = rt.compile_image(src.as_bytes(), "=test").unwrap();
    let (f, _) = rt.load_image(&image).unwrap();
    assert!(rt.call(&f, &[]).is_ok());
}

#[test]
fn a_function_given_another_environment_is_one_of_its_own() {
    let mut rt = Runtime::new();
    let f = rt
        .load(
            br#"
        local function make() return function() return x end end
        local a, b = make(), make()
        assert(a ~= b)
        setfenv(a, { x = 1 })
        setfenv(b, { x = 2 })
        x = 3
        assert(a() == 1 and b() == 2 and make()() == 3)
    "#,
            "=test",
        )
        .unwrap();
    if let Err(e) = rt.call(&f, &[]) {
        panic!("{}", e.message());
    }
    // Neither chunk sees that the other changes what it made.
    let make = rt.load(b"return function() return function() return x end end", "=test").unwrap();
    let make = rt.call(&make, &[]).unwrap().remove(0);
    let user = rt
        .load(
            br#"
        local make = ...
        x = 3
        local a = setfenv(make(), { x = 1 })
        local b = setfenv(make(), { x = 2 })
        assert(a() == 1 and b() == 2 and make()() == 3 and make() ~= make())
    "#,
            "=test",
        )
        .unwrap();
    if let Err(e) = rt.call(&user, &[make]) {
        panic!("{}", e.message());
    }
}

#[test]
fn a_value_equals_itself_without_asking() {
    let source = r#"
        local asked = 0
        local mt = {__eq = function() asked = asked + 1 return false end}
        local a, b = setmetatable({}, mt), setmetatable({}, mt)
        return a == a, a ~= a, a == b, asked
    "#;
    for (lua, count) in [(true, 1.0), (false, 3.0)] {
        for native in [false, true] {
            let values = eval(source, native, lua).unwrap();
            assert!(matches!(values[..], [Value::Bool(own), Value::Bool(not), Value::Bool(false), Value::Num(n)] if own == lua && not != lua && n == count), "{values:?}");
        }
    }
}

#[test]
fn several_targets_are_stored_last_first() {
    let source = r#"
        local order = ""
        local t = setmetatable({}, {__newindex = function(_, k) order = order .. k end})
        t.a, t.b, t.c = 1, 2, 3
        return order == "cba", order == "abc"
    "#;
    for lua in [false, true] {
        let values = eval(source, false, lua).unwrap();
        assert!(matches!(values[..], [Value::Bool(last), Value::Bool(first)] if last == lua && first != lua), "{values:?}");
    }
}

#[test]
fn a_variable_is_read_when_the_operation_runs() {
    let source = r#"
        local x, t, i, o
        local function add(n) x = x + n return 1 end
        x = 1 assert(x + add(10) == 12)
        x = 1 assert(add(10) + x == 12)
        x = 1 assert((x) * 2 + add(10) == 3)
        x = 1 assert(not (x < add(10)))
        x = 1 if x < add(10) then error("read too early") end
        x = "a" assert(x .. (function() x = "b" return "c" end)() == "ac")
        t = {1} assert(t[(function() t = {2} return 1 end)()] == 2)
        t = {} o = t t[1] = (function() t = {} return 7 end)() assert(o[1] == nil and t[1] == 7)
        t, i = {}, 1 t[i] = (function() i = 2 return 7 end)() assert(t[1] == nil and t[2] == 7)
        t, i = {}, 1 i, t[i] = 5, 20 assert(i == 5 and t[1] == 20)
        i = 1 t = {[i] = (function() i = 2 return 7 end)()} assert(t[1] == nil and t[2] == 7)
        t, i, o = {}, 1, function() i = 3 return 8 end t[i], x = o(), 9 assert(t[3] == 8 and x == 9)
        return true
    "#;
    passes(source);
    passes_without_open_lua(source);
    passes_without_open_lua(
        r#"
        local x, i, t = 1, 1, {1, 1}
        x += (function() x = 10 return 1 end)() assert(x == 11)
        t[i] += (function() i = 2 return 5 end)() assert(t[1] == 1 and t[2] == 6)
        x = "a" x ..= (function() x = "b" return "c" end)() assert(x == "ac")
        return true
        "#,
    );
}
