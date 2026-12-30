--@ sandbox
local code = "local n = ... x = (x or 0) + n return x, y, type(math)"
local env = setmetatable({y = $s}, {__index = _G})
local chunk = assert(loadstring(code))
setfenv(chunk, env)
show(chunk($a))
show(chunk($n), rawget(env, "x"), x_unset)
local function probe() return y, z end
setfenv(probe, {z = $b, y = 1})
show(probe())
show(type(getfenv(probe)), getfenv(probe).z)
local broken, why = loadstring("return (")
show(broken)
say(why)
show(trap(pcall(loadstring("error('E:loaded')"))))
show(loadstring("return ...", "name")(1, 2, $c))
--@ compound
local t = {x = {y = $a}, 1, 2, 3}
local evals = 0
local function key(k) evals = evals + 1 show("key", k) return k end
local function obj() show("obj") return t end
obj()[key("x")].y += $b
show(t.x.y, evals)
t[key(1)] -= $c
t[key(2)] *= 3
t[key(3)] /= 4
t.x[key("y")] //= 2
t.x.y = near(t.x.y)
t.x.y %= 5
t.x.y ^= 2
show(t)
local s = "s"
s ..= $a
s ..= "-" .. $n
t[key(1)] = "c" t[key(1)] ..= "d" .. s
show(s, t[1], evals)
local u = $a
local function bump() u += 1 return u end
u += bump()
show(u)
u -= bump() + bump()
show(u)
g_total = $n
g_total += bump()
g_total *= g_total
show(g_total)
local m = setmetatable({}, {__add = function(a, b) return "added" end, __concat = function() return "cat" end, __idiv = function() return "idiv" end, __sub = function() return 1 end})
local v = m
v += 1
show(v)
v = m v //= 2 show(v)
v = m v ..= "x" show(v)
local proxy = setmetatable({}, {__index = function(_, k) show("get", k) return 10 end, __newindex = function(r, k, val) show("set", k, val) rawset(r, k, val) end})
proxy.n += $b
proxy.n += 1
show(proxy.n)
--@ continue
local out = {}
for i = 1, 3 * $n do
  if i % 3 == 0 then continue end
  local j = 0
  while j < i do
    j += 1
    if j == 2 then continue end
    if j > $m then break end
    out[#out + 1] = i * 10 + j
  end
  local k = 0
  repeat
    k += 1
    local last = k >= 3
    if k == 1 then continue end
    out[#out + 1] = -k
  until last
  for _, v in {1, 2, 3} do
    if v == 2 then continue end
    out[#out + 1] = v
  end
  $$
  if i > 12 then continue end
end
show(table.concat(out, " "))
--@ ifexpr
local x = $x
local y = $a
show(if x > 0 then "pos" elseif x < 0 then "neg" elseif x == 0 then "zero" else "nan")
show((if y then y else $s), if not $q then 1 else 2)
show(if x == y then if x then "a" else "b" elseif y == 0 then "c" else if y > 1 then "d" else "e")
local t = {if $q then nil else 2, if $q then 3 else nil}
show(t[1], t[2], select("#", if $q then table.unpack({1, 2}) else 3))
show(1 + if x > 1 then 2 else 3 + 4)
local function pick(...) return if select("#", ...) > 1 then ... else "one" end
show(pick(1), pick(5, 6))
--@ interpolation
local name, v = $s, $a
show(`hello {name}!`)
show(`v={v} sum={v + 1} neg={-v} t={type(v)}`)
show(`nested {`inner {name .. `{v}`}`} done`)
show(`brace \{ } tick \` backslash \\ newline\nend {""}`)
show(`{nil} {true} {false} {1.5} {-0} {1/0} {100/3} {2^53}`)
show(`{if v > 0 then "p" else "n"} {({1, 2})[2]} {({n = 1}).n}`)
show(`{setmetatable({}, {__tostring = function() return "custom" end})}`)
show(#`{name}{name}{name}`, (`x{v}`):rep(2))
local function two() return 1, 2 end
show(`{two()}|`)
show(string.format("%*|%*|%*", v, nil, true))
--@ types
type Point = {x: number, y: number?, tag: "a" | "b"}
export type List<T> = {T} | nil
type Fn<A..., R...> = (A...) -> R...
type Both = Point & {z: number}
type Lit = typeof(string.len) | ((number, ...string) -> (boolean, ...any))
local p: Point = {x = $a, y = nil, tag = "a"}
local q: List<Point>? = {p}
local r = (p :: any) :: Point
local n: number = r.x
local function generic<T, U...>(first: T, ...: U...): (T, U...) return first, ... end
local function typed(a: number, b: string?, ...: number): (number, ...any)
  return a, b, select("#", ...)
end
local f: <T>(T) -> T = function(v) return v end
local t: {[string]: {number}} = {k = {1, 2}}
for k: string, v: {number} in pairs(t) do
  for i: number = 1, #v do show(k, v[i] :: number) end
end
show(generic($n, $s, 3))
show(typed($x, nil, 1, 2))
show(f($b), n + (1 :: number), ({p.tag} :: {string})[1])
local x, y: string, z: {a: number, b: {c: (number) -> ()}}? = 1, "s", nil
show(x, y, z)
--@ vectors
local v = vector.create($n, -$m, 0.5)
local w = vector.create(1, 2, $n)
show(v, w, v.x, v.y, v.z, type(v), typeof(v))
show(v + w, v - w, v * w, v / w, v * 2, 2 * v, v / 4, -v, v // 2, v == w, v ~= w, v == vector.create($n, -$m, 0.5))
show(vector.dot(v, w), vector.cross(v, w), vector.magnitude(v), vector.normalize(w))
show(vector.abs(v), vector.floor(v), vector.ceil(v), vector.sign(v), vector.max(v, w), vector.min(v, w, vector.zero), vector.clamp(v, -vector.one, vector.one))
show(vector.lerp(v, w, 0.5), vector.angle(w, w), vector.zero, vector.one)
show(tostring(v), `{v}`, vector.create(1, 2))
local sum = vector.zero
for i = 1, 3 * $m do
  sum += vector.create(i, i * 2, -i) / 2
end
show(sum)
local keyed = {[v] = 1}
show(keyed[vector.create($n, -$m, 0.5)])
show(trap(pcall(function() return v + 1 end)))
show(trap(pcall(function() return v < w end)))
show(trap(pcall(function() v.x = 1 end)))
show(trap(pcall(function() return v.nope end)))
--@ buffers
local b = buffer.create(32)
for i = 0, 7 do buffer.writeu8(b, i, i * $m + 250) end
local bytes = {}
for i = 0, 7 do bytes[#bytes + 1] = buffer.readu8(b, i) .. "/" .. buffer.readi8(b, i) end
show(table.concat(bytes, " "))
buffer.writei16(b, 8, -$n) buffer.writeu16(b, 10, 65535 + $n)
buffer.writei32(b, 12, int($a, 100000) - 50000) buffer.writeu32(b, 16, -1)
buffer.writef32(b, 20, 0.1) buffer.writef64(b, 24, $b)
show(buffer.readi16(b, 8), buffer.readu16(b, 8), buffer.readu16(b, 10), buffer.readi32(b, 12), buffer.readu32(b, 16), buffer.readi32(b, 16))
show(buffer.readf32(b, 20), buffer.readf64(b, 24), buffer.len(b), type(b), typeof(b))
local s = buffer.fromstring("hello " .. $s)
show(buffer.tostring(s), buffer.len(s), buffer.readstring(s, 1, 3))
buffer.writestring(s, 0, "HE")
buffer.fill(s, 2, 65, 2)
show(buffer.tostring(s))
buffer.copy(b, 0, s, 1, 3)
show(buffer.readstring(b, 0, 8):byte(1, -1))
buffer.writebits(b, 3, 13, $n * 1000)
show(buffer.readbits(b, 3, 13), buffer.readbits(b, 0, 32))
show(trap(pcall(buffer.readu32, b, 30)))
show(trap(pcall(buffer.writeu8, b, -1, 0)))
show(trap(pcall(buffer.create, -1)))
--@ tablelib
local t = table.create($n, $a)
show(#t, table.unpack(t))
show(table.find(t, $b), table.find({1, 2, 3, 2}, 2), table.find({1, 2, 3, 2}, 2, 3))
local c = table.clone(t)
c[#c + 1] = 1
show(#c, #t, c ~= t)
table.clear(c)
show(#c, next(c))
local frozen = table.freeze({1, 2, inner = {}})
show(table.isfrozen(frozen), table.isfrozen(frozen.inner), frozen[1], #frozen)
show(trap(pcall(function() frozen[1] = 2 end)))
show(trap(pcall(function() frozen.new = 2 end)))
show(trap(pcall(table.insert, frozen, 1)))
show(trap(pcall(rawset, frozen, 1, 2)))
show(trap(pcall(table.sort, frozen)))
show(table.clone(frozen)[2], table.isfrozen(table.clone(frozen)))
show(table.move({1, 2, 3, 4}, 2, 4, 1))
show(table.move({1, 2}, 1, 2, 3, {9, 9, 9, 9, 9}))
show(table.getn({1, 2, 3}))
table.foreach({$a}, function(k, v) show("each", k, v) end)
table.foreachi({4, 5}, function(i, v) show("eachi", i, v) end)
show(string.split("a,b,,c", ","))
show(string.split("abc", ""))
show(string.split($s, "b"))
local text = string.pack("<i4 I2 z d s1", -$n, $m, "zed", 0.5, "str")
show(#text, string.unpack("<i4 I2 z d s1", text))
show(string.packsize("i4i8d"), string.unpack(">I3", "\1\2\3"))
show(math.clamp($x, -1, 1), math.sign($a), math.round($b), math.lerp(1, $n, 0.25), math.map($m, 0, 10, 100, 200), math.isnan($c), math.isinf($a), math.isfinite($b))
show(bit32.countlz(int($x, 1000)), bit32.countrz(int($a, 1000) * 8), bit32.byteswap(int($b, 100000)))
show(typeof(nil), typeof(1), typeof("s"), typeof(print), typeof({}), typeof(coroutine.create(print)), type(newproxy()), type(gcinfo()), rawlen({1, 2, $c}))
--@ utf8lib
local s = "aäb€c𝄞" .. $s
show(#s, utf8.len(s), utf8.len(s, 2), utf8.len("\255"))
for p, c in utf8.codes(s) do show(p, c, utf8.char(c)) end
show(utf8.codepoint(s, 1, -1))
show(utf8.offset(s, 3), utf8.offset(s, -1), utf8.offset(s, 0, 3), utf8.offset(s, 20))
show(utf8.char(), utf8.char(72, 228, 8364, 119070, $n))
for ch in s:gmatch(utf8.charpattern) do show(ch:byte(1, -1)) end
show(trap(pcall(utf8.codepoint, s, 3)))
show(trap(pcall(utf8.char, -1)))
--@ iteration
local arr = {$a, $b, $c, 4, 5}
for i, v in arr do
  show(i, v)
  if i < 5 then arr[i] = v end
  $$
end
local rec = {a = 1, b = 2, c = $n}
local keys = {}
for k, v in rec do keys[#keys + 1] = k .. "=" .. fmt(v, 0) end
table.sort(keys)
show(table.concat(keys, " "))
local coll = setmetatable({items = {$a, $b}}, {__iter = function(self)
  local i = 0
  return function()
    i += 1
    if i <= #self.items then return i, self.items[i], "extra" end
    return nil
  end
end})
for a, b, c, d in coll do show(a, b, c, d) end
local viaNext = setmetatable({}, {__iter = function() return next, {7, 8, $n} end})
for k, v in viaNext do show(k, v) end
local callable = setmetatable({}, {__call = function(_, _, i) i = (i or 0) + 1 if i <= $m then return i end end})
for i in callable do show(i) end
for a, b, c, d, e, f in function(_, x) if x == nil then return 1, 2, 3, 4, 5, 6 end end do show(a, b, c, d, e, f) end
local gen = coroutine.wrap(function() for i = 1, $n do coroutine.yield(i, i * i) end end)
for i, sq in gen do show(i, sq) end
show(trap(pcall(function() for k in 1 do end end)))
show(trap(pcall(function() for k in setmetatable({}, {__iter = function() error("E:iter") end}) do end end)))
show(trap(pcall(function() for k in setmetatable({}, {__iter = function() return 1 end}) do end end)))
--@ consts
const limit = $n
const name, other = $s, $a
const function double(v) return v * 2 end
local function use() const inner = limit + 1 return inner, name, other, double(limit) end
show(use())
const t = {limit}
t[#t + 1] = double(t[1])
show(t)
--@ numbers
show(1_000_000, 0x_FF, 0b1010, 0B11_11, 1_0.5_0, 2e1_0, 0XF_F, .5_0)
show(7 // 2, -7 // 2, 7.5 // 2, 7 // 0, -7 // 0, 0 // 0, 7 // -0, $a // $b)
show(2 + 3 // 2 * 2, -2 // 3, (-2) // 3, 2 ^ 3 // 3, "7" // 2, 7 // "2")
show(tostring(0.1), tostring(1 / 3), tostring(100 / 3), tostring(2 ^ 63), tostring(-2 ^ 64), tostring(1e300), tostring(5e-324), tostring(1e-7), tostring(123456.75), tostring(2 ^ 53 + 2))
show(`{$a} {$b} {$x}`, $a .. " " .. $b .. " " .. $x)
show(math.floor($x) // $n, int($a, 100) // $m)
--@ finally
local function probe(a, ...)
  local t = {}
  for i = 1, select("#", ...) do t[i] = select(i, ...) end
  return debug.info(1, "n"), debug.info(1, "a"), debug.info(2, "l")
end
show(probe($a, 1, 2))
show((debug.traceback("E:trace"):match("^[^\n]*")))
local co = coroutine.create(function() coroutine.yield(1) end)
show(coroutine.resume(co))
show(coroutine.status(co), coroutine.isyieldable())
show(coroutine.close(co))
show(coroutine.status(co), trap(coroutine.resume(co)))
show(coroutine.close(coroutine.create(print)))
local bad = coroutine.create(function() error({$a}) end)
coroutine.resume(bad)
show(coroutine.close(bad))
show(coroutine.wrap(function() return coroutine.isyieldable() end)())
show(trap(pcall(coroutine.close, coroutine.running())))
--@ finalizers
local function note(name) return function(...) show(name, select("#", ...), ...) end end
local co = coroutine.create(function(a) coroutine.yield(a) return a, $b end)
show(coroutine.finally(co, note("first")))
show(coroutine.finally(co, note("second")))
show(coroutine.resume(co, $a))
show(coroutine.resume(co))
show(coroutine.status(co), trap(pcall(coroutine.finally, co, note("late"))))
local bad = coroutine.create(function() coroutine.finally(coroutine.running(), function(e) say(e) end) error("E:finalized " .. $n) end)
show(trap(coroutine.resume(bad)))
local held = coroutine.create(function() coroutine.yield() end)
coroutine.finally(held, note("closed"))
show(coroutine.resume(held))
show(coroutine.close(held))
show(math.nan, math.e, math.phi, math.tau, math.sqrt2, string.format("%.5f", math.noise($n % 8, 1.5, 2.5)), string.format("%.5f", math.noise($n / 3)))
--@ same functions
local function make() return function(x) return x end end
local first, second = make(), make()
show(first == second, first($a), second($b))
local function keeps(x) return function() return x end end
local one, two = keeps($a), keeps($a)
show(one == two, one(), two())
local list, bound = {}, {}
for i = 1, 5 do
  list[i] = function() return "same" end
  bound[i] = function() return i end
end
show(list[1] == list[5], bound[1] == bound[5], list[3](), bound[3]())
local seen = {[first] = "found"}
show(seen[second], seen[one])
--@ identityvalues
local up, w, late, fixed, text = $n, 0, 1, {}, $s
local function rd() return function() return up end end
local function ref() return function() return fixed, text, up end end
local function wr() return function() w += 1 return w end end
local function lt() return function() return late end end
show(rd() == rd(), ref() == ref(), wr() == wr(), lt() == lt())
late = $m
$$
show(rd()(), wr()(), lt()())
local t = {}
for i = 1, $n do local k = $m t[i] = function() return k end end
show(t[1] == t[2], t[1] == t[$n])
for i = 1, $n do local k = if i > 1 then $m else $n t[i] = function() return k end end
show(t[1] == t[2], t[2] == t[$n], t[1](), t[2]())
for i = 1, $n do local k t[i] = function() return k end end
show(t[1] == t[2])
for i = 1, $n do local k t[i] = function() return k end k = i end
show(t[1] == t[2], t[1]())
for i, v in {$m, $m, $n} do t[i] = function() return v end end
show(t[1] == t[2], t[2] == t[3], t[3]())
for i = 1, 2 do local function inner() return function() return i end end t[i] = inner() == inner() end
show(t[1], t[2])
do local q = {} function t.block() return function() return q end end end
while true do local q = {} function t.loop() return function() return q end end break end
repeat local q = {} function t.last() return function() return q end end until true
show(t.block() == t.block(), t.loop() == t.loop(), t.last() == t.last())
--@ identityfunctions
local function me() return me end
local function holder() local function a() return $n end return function() return a end end
local function rec() local function f(n) if n == 0 then return 0 end return f(n - 1) end return f end
local function back() local function f() return function() return f end end return f() == f(), f()() == f end
show(me() == me, holder() == holder(), holder()() == holder()(), rec() == rec(), rec()($n), back())
local function pair()
  local even, odd
  function even(n) if n == 0 then return true end return odd(n - 1) end
  function odd(n) if n == 0 then return false end return even(n - 1) end
  return even, odd
end
local e1, o1 = pair()
local e2, o2 = pair()
show(e1 == e2, o1 == o2, e1($n), o1($m))
local function first(...) local s = ... return function() return s end end
local function known() local y = $m return function() return y end end
local function made() local y = {} return function() return y end end
local function called() local y = id($n) return function() return y end end
local function again() local x = function() return $a end x = x return function() return x end end
show(first($n) == first($n), known() == known(), known()(), made() == made(), called() == called(), again() == again())
local function free() return function() return x_unset end end
local f = free()
local g = setfenv(free, setmetatable({ x_unset = $m }, { __index = getfenv(1) }))()
show(f == g, free() == g, free() == free(), f(), g())
