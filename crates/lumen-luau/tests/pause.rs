//! Scripts that pause, or yield, in a function that a metamethod or a function of the library called: what
//! called it goes on afterwards as if nothing had happened.

mod common;
use common::on_stack;
use lumen_common::limits::{TickBudget, WhenSpent};
use lumen_luau::obj::new_native;
use lumen_luau::stdlib::string::format;
use lumen_luau::{LResult, Progress, Runtime, Script, Value};
use std::cell::RefCell;
use std::rc::Rc;

/// What every script starts with: `busy` works for longer than a turn takes, `log` keeps what is said.
const PRELUDE: &str = "
    local out = {}
    local function log(...)
        local line = {...}
        for i = 1, select('#', ...) do line[i] = tostring(line[i]) end
        out[#out + 1] = table.concat(line, ' ')
    end
    local function busy(v) for i = 1, 60 do end return v end
    local function text(v) return tostring(v) end
";

/// The parts of the script: each one runs alone, and in a loop so that it gets native code.
const PARTS: &[&str] = &[
    // Arithmetic of each kind, with the metamethod on either side and constants.
    "local m = {}
     for i, n in ipairs({'add', 'sub', 'mul', 'div', 'mod', 'pow'}) do
         m['__' .. n] = function(a, b) return busy(n .. text(type(a)) .. text(type(b))) end
     end
     m.__unm = function(a) return busy('unm') end
     local t = setmetatable({}, m)
     local x = 7
     log(t + x, x - t, t * 2, 2 / t, t % t, t ^ x, -t, 1 + t, t - 1)",
    // The other operands and locals around it are as they were.
    "local t = setmetatable({}, {__add = function(a, b) return busy(100) end})
     local a, b, c, d = 1, 2.5, 'x', true
     for i = 1, 3 do
         a = a + (t + 1) * b
         log(a, b, c, text(d), i)
     end",
    "local reads, writes = {}, {}
     local t = setmetatable({}, {
         __index = function(_, k) reads[#reads + 1] = text(k) return busy(#text(k)) end,
         __newindex = function(_, k, v) writes[#writes + 1] = text(k) .. text(v) busy() end,
     })
     local k = 'key'
     t.a = 1 t[k] = 2 t[3] = 3
     log(t.a, t[k], t[3], t.long)
     t.x = t.y + t.z
     log(table.concat(reads, ','), table.concat(writes, ','))",
    // Comparisons, as values and as conditions, true and false.
    "local yes, no
     local function make(lt, le, eq)
         local m = {
             __lt = lt ~= nil and function() return busy(lt) end or nil,
             __le = le ~= nil and function() return busy(le) end or nil,
             __eq = eq ~= nil and function() return busy(eq) end or nil,
         }
         return setmetatable({}, m), setmetatable({}, m)
     end
     for _, r in ipairs({true, false}) do
         local a, b = make(r, r, r)
         log(text(a < b), text(a <= b), text(a > b), text(a >= b), text(a == b), text(a ~= b))
         if a < b then log('lt') else log('not lt') end
         if a <= b then log('le') else log('not le') end
         if a > b then log('gt') else log('not gt') end
         if a >= b then log('ge') else log('not ge') end
         if a == b then log('eq') else log('not eq') end
         if a ~= b then log('ne') else log('not ne') end
         if not (a < b) then log('not lt') end
         if not (a == b) then log('not eq') end
         local n = 0
         while a < b do n = n + 1 if n == 3 then break end end
         log(n)
         -- `<=` through `__lt`.
         local c, d = make(r, nil, nil)
         log(text(c <= d), text(c >= d))
         if c <= d then log('le') else log('not le') end
         if not (c >= d) then log('not ge') end
     end",
    // What a metamethod returns is only as true as any value.
    "local m = {__eq = function() return busy(1) end, __lt = function() busy() end}
     local a, b = setmetatable({}, m), setmetatable({}, m)
     log(text(a == b), text(a ~= b), text(a < b))",
    "local t = setmetatable({}, {__len = function() return busy(42) end})
     log(#t, #t + 1)",
    // Concatenation of several operands, of which several have a metamethod, that give any value.
    "local n = 0
     local m = {}
     m.__concat = function(a, b)
         n = n + 1
         local s = (type(a) == 'table' and 'T' or a) .. '+' .. (type(b) == 'table' and 'T' or b)
         return busy(n % 4 == 0 and setmetatable({}, m) or s)
     end
     local t = setmetatable({}, m)
     local function show(v) return type(v) == 'table' and 'table' or v end
     log(show(t .. 'a'), show('a' .. t), show('a' .. 1 .. t .. 'b' .. 2 .. t .. 'c'))
     log(show(t .. t .. t .. t .. t .. t), show('x' .. 'y' .. t), show(t .. 1.5 .. 'z'))
     local five = setmetatable({}, {__concat = function() return busy(5) end})
     log(five .. 'a' == 5 and 'number' or 'other', 'b' .. five .. 'a')",
    // Methods.
    "local class = {}
     local obj = setmetatable({name = 'obj'}, {__index = function(self, k) return busy(function(me, a) return me.name .. k .. a end) end})
     log(obj:first(1), obj:second('two'))
     log(text(pcall(function() return setmetatable({}, {__index = function() busy() end}):missing() end)))",
    // Metamethods in metamethods, and in functions that these call.
    "local inner = setmetatable({}, {__index = function(_, k) return busy(k * 2) end})
     local mid = setmetatable({}, {__add = function(_, b) local x = inner[b] busy() return x + inner[1] end})
     local outer = setmetatable({}, {__index = function(_, k)
         local function f(n) if n == 0 then return mid + k end return (f(n - 1)) end
         return f(3) + busy(0)
     end})
     log(outer[5], outer[6] + outer[7])",
    // Errors in them, before and after a pause, and in what is left of the instruction.
    "local t = setmetatable({}, {
         __index = function(_, k) busy() if k == 'bad' then error('no ' .. k, 0) end return k end,
         __add = function() busy() error({code = 5}) end,
         __concat = function() return busy({}) end,
     })
     log(text(pcall(function() return t.bad end)), select(2, pcall(function() return t.bad end)))
     log(select(2, pcall(function() return t + 1 end)).code)
     log(select(2, pcall(function() return 'a' .. ('b' .. t) .. 'c' end)))
     log(select(2, pcall(function() return 'a' .. t .. 'c' end)))
     log(t.good)
     log(select(2, xpcall(function() return t.bad end, function(e) return 'handled ' .. e end)))",
    // Tail calls and many or no results.
    "local function many(...) return busy(...), 2, 3 end
     local function none() busy() end
     local t = setmetatable({}, {
         __index = function(_, k) return many(k) end,
         __add = function() return none() end,
         __sub = function(a, b) local function f(n) if n > 0 then return f(n - 1) end return many('deep') end return f(5) end,
         __call = function(self, a) return many(a) end,
     })
     local list = {t.x, t.y}
     log(#list, list[1], list[2], text(t + 1), t - 1, t('called'), select('#', t(1)))",
    // Coroutines in them, and them in coroutines.
    "local t = setmetatable({}, {__index = function(_, k)
         local co = coroutine.wrap(function(a) busy() local b = coroutine.yield(a + 1) busy() return b * 2 end)
         return co(k) + co(10)
     end})
     log(t[1], t[2])
     local co = coroutine.wrap(function() for i = 1, 3 do coroutine.yield(t[i]) end return 'end' end)
     log(co(), co(), co(), co())
     local ok, x = coroutine.resume(coroutine.create(function() return t[7] end))
     log(text(ok), x)",
    // Loops with conditions and steps that call them.
    "local m = {}
     m.__lt = function(a, b) return busy(a.n < b.n) end
     m.__add = function(a, b) busy() return setmetatable({n = a.n + b}, m) end
     local limit = setmetatable({n = 5}, m)
     local n = setmetatable({n = 0}, m)
     while n < limit do n = n + 1 end
     log(n.n)
     local i = setmetatable({n = 0}, m)
     repeat i = i + 1 until not (i < limit)
     log(i.n)",
];

const LUAU: &[&str] = &[
    "local t = setmetatable({}, {__idiv = function(a, b) return busy('idiv') end, __tostring = function() return busy('text') end})
     log(t // 2, `a{t}b{t}`)
     local x = setmetatable({}, {__add = function(a, b) return a end, __name = 'x'})
     x += 1
     log(text(x == x))",
    "log(select(2, pcall(function() return #setmetatable({}, {__len = function() return busy('x') end}) end)))
     log(select(2, pcall(function() return `{setmetatable({}, {__tostring = function() return busy({}) end})}` end)))",
    "local t = setmetatable({}, {__iter = function(self) busy() return function(s, i) i += 1 if i < 4 then return i, i * 10 end end, self, 0 end})
     for i, v in t do log(i, v) end
     for i, v in setmetatable({}, {__iter = function(self) busy() return next, {5, 6} end}) do log(i, v) end
     log(select(2, pcall(function() for i in setmetatable({}, {__iter = function() busy() end}) do end end)))",
    // Luau lets no metamethod yield, whether it has paused or not.
    "local t = setmetatable({}, {__index = function(_, k) busy(k) log(text(coroutine.isyieldable())) coroutine.yield(1) return 5 end})
     local co = coroutine.create(function() return t.x end)
     log(text(coroutine.resume(co)), select(2, coroutine.resume(coroutine.create(function() return t.y end))))",
];

const LUA: &[&str] = &[
    // A global through `_ENV`, read and written.
    "local seen = {}
     local env = setmetatable({}, {
         __index = function(_, k) return busy(k .. '!') end,
         __newindex = function(_, k, v) busy() seen[#seen + 1] = k .. v end,
     })
     do local _ENV = env a = b c = d end
     log(table.concat(seen, ' '))",
    // Lua lets a metamethod yield.
    "local m = {}
     for _, n in ipairs({'__index', '__add', '__lt', '__le', '__eq', '__concat', '__len', '__unm', '__call'}) do
         m[n] = function(a, b) busy() return (coroutine.yield(n)) end
     end
     m.__newindex = function(t, k, v) coroutine.yield('__newindex' .. k) busy() end
     local a, b = setmetatable({}, m), setmetatable({}, m)
     local function drive(f)
         local co, given = coroutine.create(f), nil
         while true do
             local ok, v = coroutine.resume(co, given)
             if coroutine.status(co) == 'dead' then log('gave', text(ok), text(v)) return end
             log('yields', v)
             given = v ~= '__eq' and 7 or false
         end
     end
     drive(function() return a.x end)
     drive(function() return a + 1 end)
     drive(function() return a < b end)
     drive(function() return a <= b end)
     drive(function() return a == b end)
     drive(function() return a ~= b end)
     drive(function() if a == b then return 'eq' else return 'ne' end end)
     drive(function() return 'x' .. 'y' .. a end)
     drive(function() return #a end)
     drive(function() return -a end)
     drive(function() return a(1) end)
     drive(function() a.field = 1 return 'set' end)
     local deep = setmetatable({}, {__index = function(_, k) return a[k] + 1 end})
     drive(function() return deep.x + deep.y end)",
];

fn run(lua: bool, part: &str, turn: Option<u64>) -> Result<(String, usize), String> {
    let mut rt = Runtime::new();
    if lua {
        rt.open_lua();
    }
    let budget = turn.map(|n| TickBudget::new(n, WhenSpent::Pause));
    rt.set_tick_budget(budget.clone());
    let printed = Rc::new(RefCell::new(Vec::new()));
    let to = printed.clone();
    rt.output = Box::new(move |line| to.borrow_mut().extend_from_slice(line));
    let src = format!("{PRELUDE} for round = 1, 1500 do {part} end return table.concat(out, '\\n')");
    let f = rt.load(src.as_bytes(), "=test").map_err(|e| e.message())?;
    let script = Script::new(f);
    let (mut turns, mut debt) = (1, 0);
    loop {
        match script.resume(&mut rt, &[]).map_err(|e| e.message())? {
            Progress::Paused => {
                let (budget, turn) = (budget.as_ref().unwrap(), turn.unwrap());
                debt = debt.max(budget.used() as i64 - turns as i64 * turn as i64);
                if turns % 16 == 0 {
                    rt.collect_gc().map_err(|e| e.message())?;
                }
                budget.refill(turn);
            }
            Progress::Finished(v) => match &v[..] {
                [Value::Str(s)] => {
                    // `out` grows in one go, which counts for as many ticks as it has lines.
                    assert!(debt < 20_000, "paused {debt} ticks late: {part}");
                    let text = [s.as_bytes(), &printed.borrow()].concat();
                    return Ok((String::from_utf8_lossy(&text).into_owned(), turns));
                }
                v => return Err(format!("gave {v:?}")),
            },
            Progress::Yielded(v) => return Err(format!("yielded {v:?}")),
        }
        turns += 1;
    }
}

/// Functions of the library that call functions of the script.
const NATIVES: &[&str] = &[
    "local t = {5, 3, 9, 1, 7, 7, 2}
     local n = 0
     table.sort(t, function(a, b) n = n + 1 busy() return a < b end)
     log(table.concat(t, ','), n)
     table.sort(t, function(a, b) return busy(a > b) end)
     log(table.concat(t, ','))",
    // Enough to split many times, and so many alike that it goes on with a heap.
    "if round % 50 == 1 then
         local t, n = {}, 0
         for i = 1, 150 do t[i] = (i * 7919) % 31 end
         table.sort(t, function(a, b) n = n + 1 busy() return a < b end)
         log(table.concat(t, ','), n)
         for i = 1, 150 do t[i] = i % 2 == 0 and i or 150 - i end
         table.sort(t, function(a, b) n = n + 1 busy() return a > b end)
         log(table.concat(t, ','), n)
     end",
    "local m = {}
     m.__lt = function(a, b) return busy(a.n < b.n) end
     local t = {}
     for i = 1, 6 do t[i] = setmetatable({n = (i * 5) % 7}, m) end
     table.sort(t)
     for i = 1, 6 do log(t[i].n) end",
    "log(pcall(table.sort, {3, 2, 1}, function() busy() error('no order', 0) end))
     log(select(2, pcall(table.sort, {3, 2, 1, 5, 4}, function() return busy(true) end)))
     local t = {3, 1, 2}
     log(text(pcall(table.sort, t, function(a, b) busy() t[4] = 0 return a < b end)))",
    "log(string.gsub('one two  three', '%w+', function(w) return busy(w:upper()) end))
     log((string.gsub('k=v, a=b', '(%w)=(%w)', function(k, v) busy() return v .. k end)))
     log(string.gsub('abc', '', function() return busy('-') end))
     log(string.gsub('hello', '^h', function() busy() return false end))
     log(string.gsub('aaaa', 'a', function(a) return busy(1.5) end, 2))
     log(string.gsub('x y', '%w', setmetatable({}, {__index = function(_, k) return busy(k .. k) end})))
     log(select(2, pcall(string.gsub, 'x', 'x', function() return busy({}) end)))
     log(select(2, pcall(string.gsub, 'x', 'x', function() busy() error('in gsub', 0) end)))",
    // As many results as the call wants.
    "local function up(w) return busy(w:upper()) end
     local a, b, c = string.gsub('a b', '%w', up)
     log(a, b, text(c))
     local t = {string.gsub('a b', '%w', up), string.gsub('c d', '%w', up)}
     log(#t, t[1], t[2], t[3])
     string.gsub('a b', '%w', up)
     local function pass(s) return string.gsub(s, '%w', up) end
     log(pass('q r'))
     log(select('#', pass('q r')), (pass('q')))
     if string.gsub('a', 'a', up) == 'A' then log('A') end",
    "local t = setmetatable({}, {__tostring = function() return busy('T') end})
     local u = setmetatable({}, {__tostring = function() return busy('U') end})
     log(tostring(t), tostring(u) .. tostring(t))
     print(t, 1, u, nil, t)
     print(u)
     local once = setmetatable({}, {__tostring = function(v) setmetatable(v, nil) return busy('once') end})
     local other = setmetatable({}, {__tostring = function(v) busy() setmetatable(v, nil) busy() return 'other' end})
     print(once, 1, other, u)
     local bad = setmetatable({}, {__tostring = function() busy() return {} end})
     log(select(2, pcall(tostring, bad)))",
    // One in the other.
    "local m = {__index = function(_, k)
         return (string.gsub(k, '.', function(c)
             local t = {c, 'b', 'a'}
             table.sort(t, function(x, y) return busy(x < y) end)
             return table.concat(t)
         end))
     end}
     local t = setmetatable({}, m)
     log(t.xyz, t.q .. t.r)",
    "local co = coroutine.wrap(function(a)
         local s = string.gsub('a-b', '%w', function(w) return busy(w .. a) end)
         local b = coroutine.yield(s)
         table.sort({2, 1}, function(x, y) busy() return x < y end)
         return b
     end)
     log(co('1'), co('2'))",
];

/// Those that only Luau has.
const LUAU_NATIVES: &[&str] = &[
    "local t = {10, 20, 30, k = 'v'}
     table.foreachi(t, function(i, v) log(i, v) busy() end)
     log(table.foreachi(t, function(i, v) busy() if v == 20 then return i end end))
     local n = 0
     table.foreach(t, function(k, v) busy() n = n + 1 t[k] = nil end)
     log(n, text(next(t)))
     log(select('#', table.foreach({1}, busy)), table.foreach({1}, function(k) return busy('r') end))",
    "local m = {__eq = function(a, b) return busy(a.n == b.n) end}
     local function make(n) return setmetatable({n = n}, m) end
     local t = {make(1), 2, make(3), make(4)}
     log(text(table.find(t, make(3))), text(table.find(t, make(5))), text(table.find(t, make(1), 2)))",
    "local t = setmetatable({}, {__tostring = function() return busy('T') end})
     log(string.format('%* and %* of %d', t, t, 3), ('%*'):format(t))",
    // A function called by one of these still cannot yield.
    "log(pcall(string.gsub, 'x', 'x', function() busy() coroutine.yield() end))
     log(pcall(table.sort, {2, 1}, function() busy() coroutine.yield() end))
     local co = coroutine.create(function() table.foreach({1}, function() busy() log(text(coroutine.isyieldable())) end) end)
     log(text(coroutine.resume(co)))",
];

/// Those that only Lua has.
const LUA_NATIVES: &[&str] = &[
    "local parts = {'return ', '1 +', ' 2', nil}
     local i = 0
     local f, e = load(function() i = i + 1 return busy(parts[i]) end)
     log(f(), text(e))
     log(load(function() busy() error('no more', 0) end))
     log(load(function() return busy({}) end))
     log(text((load(function() busy() i = i + 1 return i < 9 and 'x = = ' or nil end, 'name'))))",
    "local t = setmetatable({}, {
         __pairs = function(t) busy() return function(_, k) busy() if not k then return 1, 'a' end end, t, nil end,
         __ipairs = function(t) busy() return function(_, i) busy() if i < 2 then return i + 1, 'i' end end, t, 0 end,
     })
     for k, v in pairs(t) do log(k, v) end
     for k, v in ipairs(t) do log(k, v) end
     local t = setmetatable({}, {__index = function(_, i) busy() if i < 4 then return i * i end end})
     for i, v in ipairs(t) do log(i, v) end",
    "local function proxy(...)
         local inner = {...}
         return setmetatable({}, {
             __len = function() return busy(#inner) end,
             __index = function(_, k) return busy(inner[k]) end,
             __newindex = function(_, k, v) busy() inner[k] = v end,
         }), inner
     end
     local t, inner = proxy(3, 1, 2)
     table.insert(t, 9) table.insert(t, 1, 8)
     log(table.concat(inner, ','), table.concat(t, ';'), table.concat(t, '', 2, 3))
     log(table.remove(t), table.remove(t, 1), text(table.remove(t, 4)), table.concat(inner, ','))
     log(table.unpack(t)) log(table.unpack(t, 2, 3))
     table.sort(t) log(table.concat(inner, ','))
     table.sort(t, function(a, b) return busy(a > b) end) log(table.concat(inner, ','))
     log(select(2, pcall(table.insert, t, 9, 1)))
     log(select(2, pcall(table.remove, t, 9)))
     log(select(2, pcall(table.concat, t, ',', 1, 5)))",
    "local t = setmetatable({}, {__tostring = function() return busy('T') end})
     log(string.format('%s and %5s of %d', t, t, 3))
     print(t, t)",
    // All of them let a function yield.
    "local co = coroutine.wrap(function()
         local t = setmetatable({}, {
             __pairs = function(t) coroutine.yield('pairs') return next, {}, nil end,
             __index = function(_, k) if k < 3 then return coroutine.yield('index') end end,
             __len = function() return coroutine.yield('len') end,
             __tostring = function() return coroutine.yield('text') end,
         })
         for _ in pairs(t) do end
         for i, v in ipairs(t) do log(i, v) end
         log(table.concat(t, ','))
         log(tostring(t))
         table.sort({2, 1}, function(a, b) coroutine.yield('sort') return a < b end)
         log(string.gsub('ab', '.', function(c) return coroutine.yield(c) end))
         return 'done'
     end)
     local n = 0
     repeat n = n + 1 local v = co(n > 3 and n < 6 and 2 or 'x') busy() log(v) until v == 'done'",
];

fn same_in_turns(lua: bool, parts: &[&str]) {
    for part in parts {
        let whole = run(lua, part, None).unwrap_or_else(|e| panic!("{e}\n{part}"));
        for turn in [40, 1_000, 7_777] {
            let (text, turns) = run(lua, part, Some(turn)).unwrap_or_else(|e| panic!("in turns of {turn}: {e}\n{part}"));
            let other = text.lines().zip(whole.0.lines()).position(|(got, want)| got != want);
            if let Some(i) = other.or((text.len() != whole.0.len()).then_some(0)) {
                let line = |of: &str| of.lines().nth(i).map(str::to_owned);
                panic!("in turns of {turn}, line {i}: {:?}, not {:?}: {part}", line(&text), line(&whole.0));
            }
            assert!(turns > 3, "{turns} turns of {turn}: {part}");
        }
    }
}

#[test]
fn a_native_goes_on_after_a_pause() {
    on_stack(64 << 20, || same_in_turns(false, NATIVES));
}

#[test]
fn a_native_of_luau_goes_on_after_a_pause() {
    on_stack(64 << 20, || same_in_turns(false, LUAU_NATIVES));
}

#[test]
fn a_native_of_lua_goes_on_after_a_pause() {
    on_stack(64 << 20, || same_in_turns(true, NATIVES));
}

#[test]
fn a_native_of_lua_goes_on_after_a_yield() {
    on_stack(64 << 20, || same_in_turns(true, LUA_NATIVES));
}

#[test]
fn an_operator_goes_on_after_a_pause() {
    on_stack(64 << 20, || same_in_turns(false, PARTS));
}

#[test]
fn an_operator_of_luau_goes_on_after_a_pause() {
    on_stack(64 << 20, || same_in_turns(false, LUAU));
}

#[test]
fn an_operator_of_lua_goes_on_after_a_pause() {
    on_stack(64 << 20, || same_in_turns(true, PARTS));
}

#[test]
fn an_operator_of_lua_goes_on_after_a_yield() {
    on_stack(64 << 20, || same_in_turns(true, LUA));
}

/// Only the host knows what is left to do in a native of its own, so the script is not paused in there.
#[test]
fn a_native_of_the_host_that_uses_the_library_is_done_in_one_turn() {
    fn say(rt: &mut Runtime, args: &[Value], out: &mut Vec<Value>) -> LResult<()> {
        let text = format(rt, b"%*, %*", args)?;
        let said = rt.get_global("said");
        let Value::Num(n) = said else { panic!("{said:?}") };
        rt.set_global("said", Value::Num(n + 1.0));
        out.extend([Value::Str(text), Value::Num(n)]);
        Ok(())
    }
    on_stack(64 << 20, || {
        let mut rt = Runtime::new();
        rt.set_global("say", new_native("say", say, Vec::new()));
        rt.set_global("said", Value::Num(0.0));
        let budget = TickBudget::new(100, WhenSpent::Pause);
        rt.set_tick_budget(Some(budget.clone()));
        let src = "
            local slow = setmetatable({}, {__tostring = function() for i = 1, 500 do end return 'slow' end})
            for i = 1, 3000 do
                local text, before = say(slow, i)
                assert(text == 'slow, ' .. i and before == i - 1)
            end
            return said";
        let script = Script::new(rt.load(src.as_bytes(), "=test").unwrap());
        let mut turns = 0;
        let said = loop {
            match script.resume(&mut rt, &[]).unwrap_or_else(|e| panic!("{}", e.message())) {
                Progress::Paused => budget.refill(100),
                Progress::Finished(values) => break values,
                Progress::Yielded(values) => panic!("{values:?}"),
            }
            turns += 1;
        };
        assert!(matches!(said[..], [Value::Num(3000.0)]), "{said:?}");
        assert!(turns >= 3000, "{turns} turns");
    });
}

/// A script that does little itself between functions that cannot be paused, which are too short to fail.
#[test]
fn a_script_pauses_between_the_callbacks_of_natives() {
    fn twice(rt: &mut Runtime, args: &[Value], _: &mut Vec<Value>) -> LResult<()> {
        rt.call(&args[0], &[])?;
        rt.call(&args[0], &[]).map(drop)
    }
    on_stack(64 << 20, || {
        for body in ["twice(f)", "xpcall(error, f)", "coroutine.wrap(function() twice(f) end)()", "twice(function() twice(f) end)"] {
            let mut rt = Runtime::new();
            rt.set_global("twice", new_native("twice", twice, Vec::new()));
            let budget = TickBudget::new(1000, WhenSpent::Pause);
            budget.count_time(false);
            budget.set_overdraft(20_000);
            rt.set_tick_budget(Some(budget.clone()));
            let src = format!("local n = 0 local function f() for i = 1, 1000 do n += 1 end end for i = 1, 3000 do {body} end return n");
            let script = Script::new(rt.load(src.as_bytes(), "=test").unwrap());
            let mut turns = 0;
            while let Progress::Paused = script.resume(&mut rt, &[]).unwrap_or_else(|e| panic!("{}: {body}", e.message())) {
                budget.refill(1000);
                turns += 1;
            }
            assert!(turns >= 3000, "{turns} turns: {body}");
        }
    });
}
