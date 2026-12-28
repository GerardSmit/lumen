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
fn sort_with_a_comparator() {
    passes(
        "local t = {}
        for i = 1, 1000 do t[i] = (i * 7919) % 1009 end
        table.sort(t, function(a, b) return a < b end)
        for i = 2, #t do assert(t[i - 1] <= t[i]) end
        table.sort(t, function() return true end)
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
        assert(string.format('%q %q %q', 12, true, nil) == '12 true nil')
        for _, n in { 0.1, -2.5, 1e300, 1 / 0, -1 / 0, 7 } do
            assert(load('return ' .. string.format('%q', n))() == n)
        end
        assert(string.format('%q', 'a\"b') == '\"a\\\\\"b\"')
        assert(string.format('%i', 3) == '3')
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
            assert(name == '(vararg)' and value == 'b')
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
