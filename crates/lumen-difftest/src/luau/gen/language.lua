--@ tailmutual
local isodd
local function iseven(n) if n == 0 then return true end return isodd(n - 1) end
function isodd(n) if n == 0 then return false end return iseven(n - 1) end
show(iseven($n * 7), isodd($n * 9 + 1), iseven(150))
local function loop(n, acc, ...) if n == 0 then return acc, select("#", ...), ... end return loop(n - 1, acc + n % $m, ...) end
show(loop(150, 0, $a, $b))
local function depth(n) if n == 0 then return 0 end local r = 1 + depth(n - 1) return r end
show(depth(100 * $m))
local function multi(n) if n == 0 then return end return n, multi(n - 1) end
show(multi($n * 3))
local Obj = {n = 0}
function Obj:down(k) if k <= 0 then return self.n end self.n = self.n + 1 return self:down(k - 1) end
show(Obj:down($n * 20))
--@ peritem
local kept = {}
for i = 1, $n + 2 do
  local x = i * 10
  kept[#kept + 1] = function(d) x = x + num(d) return x, i end
  if i == $m then break end
end
local j = 0
while j < $n do
  j = j + 1
  local y, z = j, {}
  kept[#kept + 1] = function() y = y + 1 z[#z + 1] = y return y, #z, j end
end
local r = 0
repeat
  r = r + 1
  local w = r * r
  kept[#kept + 1] = function() w = w + r return w end
until w > 10 or r >= $n
for _, v in ipairs({$a, $b, $c}) do
  local function f() v = v + 1 return v end
  local function g() return v end
  kept[#kept + 1] = function() return f(), g() end
end
for k = 1, #kept do show(k, kept[k](1)) end
for k = #kept, 1, -2 do show(k, kept[k]($x)) end
--@ levels
local a = $a
local function l1()
  local b = $b
  local function l2()
    local c = 3
    local function l3()
      local d = 4
      local function l4()
        local e = 5
        local function l5()
          local f = 6
          local function l6()
            a, b, c = a + 1, b + a, c + b
            d, e, f = d + c, e + d, f + e
            return a + b + c + d + e + f
          end
          local r = l6()
          f = f * 2
          return r, l6
        end
        local r, g = l5()
        e = e + 1
        return r + g(), g
      end
      local r, g = l4()
      return r, g
    end
    return l3()
  end
  local r, g = l2()
  show(r, a, b)
  return g
end
local g = l1()
show(g())
show(g(), a)
a = 100
show(g())
--@ sharedcall
local x = $a
local function bump(d) x = x + d return d end
show(x + bump(1), x)
show(bump(2) + x, x)
local y = 1
local function twice() y = y * 2 return 10 end
show(y + twice(), y, twice() + y)
show(y .. twice(), y)
show({y, twice(), y})
show(y < twice(), y == twice(), y)
local up = 5
local function set() up = up + 1 return 100 end
local function use() return up + set(), up - set(), -up, set() * up end
show(use())
g_shared = 1
local function gset() g_shared = g_shared + 1 return 1000 end
show(g_shared + gset(), gset() + g_shared, g_shared)
local t = {k = 1}
local function tset() t.k = t.k + 1 return 10 end
show(t.k + tset(), t.k)
--@ prec
local a, b, c, d = $a, $b, $c, int($x, 9)
local s, f, n = $s, false, nil
show(a + b * c, (a + b) * c, a - b - c, a - (b - c), a / b / c, near(a) % near(b) % near(c), near(a) * near(b) % near(c) / d)
show(-d ^ 2, (-d) ^ 2, 2 ^ -3 ^ 2, 2 ^ d ^ 2, (2 ^ d) ^ 2, - - d, -2 ^ -2, d ^ -d)
show(not a == b, not (a == b), not f ~= n, not not d, -a + b, -(a + b), - - a ^ 2)
show(a .. b .. c, a .. b + c .. d, "x" .. -d .. 1 ^ 2, s .. "" == s, #s + d, (#s) ^ 2, -#s, not #s)
show(a < b == (c < d), a <= b ~= (c >= d), 1 + 2 < 3 + d == true, "a" .. "b" < "a" .. "c")
show(f or n, n or f, f and a, n and a, a and b or c, f and b or c, n or f or d, a and n, a and f or n)
show(f or n and a, (f or n) and a, not f and b, not (f and b), d or error(), f == n, n == nil, f ~= nil, 0 and "zero", "" or 1)
--@ forloops
for i = 1, 3, 0.5 do show(i) end
for i = 3, 1, -0.75 do show(i) end
for i = 0, 1, 0.1 * $n do show(i) end
for i = 5, 1 do show("never", i) end
for i = 1, 5, -1 do show("never", i) end
for i = 1, 0 / 0 do show("never nan", i) end
for i = 0 / 0, 3 do show("never nan", i) end
for i = 1, 3, 0 / 0 do show("nan step", i) break end
for i = 1, 3, 0 do show("zero step", i) break end
for i = 3, 1, 0 do show("zero step down", i) break end
for i = 1, math.huge do if i > $n then break end show(i) end
for i = -1, -math.huge, -2 do if i < -$n then break end show(i) end
for i = 9007199254740990, 9007199254740992 do show(i) break end
for i = 2147483646, 2147483649 do show(i) end
for i = -2147483649, -2147483647 do show(i) end
for i = 1, $n do local j = i show(i) i = i * 100 show(i, j) end
for i = "1", "3" + 0 do show(i) end
for i = 1, 3 do
  for j = i, 3 do
    if j == 3 then break end
    for k = 1, j do
      if k == 2 then break end
      show(i, j, k)
    end
  end
  $$
end
show(trap(pcall(function() for i = "a", 2 do end end)))
show(trap(pcall(function() for i = 1, nil do end end)))
show(trap(pcall(function() for i = 1, 2, {} do end end)))
--@ coercion
show("10" + 1, "10" - "3", "3" * "4", "7" / "2", "7" % "4", "2" ^ "3", -"5", "0x10" * 2, " 12 " + 0, "1e2" + 0, ".5" + 0, "5." + 0)
show(10 .. 20, 1.5 .. "", -0.5 .. "|", 2 ^ 31 .. "", 2 ^ 53 .. "", 1e15 .. "", 1e100 .. "", 100 / 3 .. "")
show("10" < "9", "a" < "b", "abc" < "abd", "" < "a", "Z" < "a", "a\0b" < "a\0c", "10" == 10, 0 == -0)
show(2147483647 + 1, 4294967295 + 1, 4294967296 * 4294967296, 9007199254740992 + 1, -9007199254740993, 123456789012345678, 0.1 + 0.2, 1 / 3, -7 % 3, 7 % -3, -7 % -3, 5.5 % 2)
show(1 / 0, -1 / 0, 0 / 0, -0, 0 * -1, 1e308 * 10, 5e-324, 1e-310)
show(trap(pcall(function() return "abc" + 1 end)))
show(trap(pcall(function() return "" * 2 end)))
show(trap(pcall(function() return -"x" end)))
show(trap(pcall(function() return "1" < 2 end)))
show(tonumber("0x1F"), tonumber("  12  "), tonumber("12a"), tonumber(""), tonumber("z", 36), tonumber("11", 2), tonumber("9", 8), tonumber("-0x10"), tonumber("1e+3"), tonumber(nil ~= nil and 1 or "7"), tonumber($s), tonumber($a))
show(tostring(nil), tostring(false), tostring($a), tostring(1e21), tostring(-1e-7), tostring(100), type(tostring(print)))
--@ literals
local s = "a\tb\nc\\d\"e\'f\a\b\f\r\v\065\x41\z
  g\0h\255"
show(#s, s:byte(1, -1))
show('single "quoted"', "double 'quoted'", [[long
string]], [==[with ]] inside ]=] ]==], [[
leading newline skipped]])
local n --[[ a comment ]] = --[==[ another
spanning lines ]] still ]==] $a -- trailing
show(n, 0x10, 0xff, 0XAbC, 1E2, 1e-2, .5, 5., 3.14e+1, 00012, 0x7fffffff, 100000000000000000000)
show(("abc"):len())
--@ methods
local a = {b = {c = {}}}
function a.b.c:d(x) return self == a.b.c, x end
function a.b.c.e(...) return select("#", ...) end
function a.b:f(n) self.n = (self.n or 0) + n return self end
show(a.b.c:d($a))
show(a.b.c.e(a, b), a.b.c:e())
show(a.b:f($n):f(2):f($x).n)
local function arg1(x) return type(x), x end
show(arg1"str")
show(arg1{1, $a})
show(arg1[[long]])
show(("x"):rep($n), ("abc"):upper(), #("abc"), ("%d-%s"):format($n, "v"))
local chain = {}
function chain:b() return self end
function chain:c() return function() return {d = {$a, {e = chain}}} end end
show(chain:b():c()().d[1], chain:b():b().c(chain)().d[2].e == chain)
local fs = {function() return function() return function() return $b end end end}
show(fs[1]()()())
--@ scopes
local x = $a
local y
local z, w = 1
show(x, y, z, w)
do
  local x = x + 1
  local y = x
  do local x = x * 2 show(x, y) end
  show(x)
end
show(x)
local x = x
local f
do
  local hidden = $b
  function f() hidden = hidden + 1 return hidden end
end
show(f(), f(), hidden)
local function g(x, x) return x end
show(g(1, 2))
do end
do do do end end end
local function empty() end
local e2 = function(...) end
show(empty(), e2(1, 2), select("#", empty()))
if x then end
while false do end
repeat until true
for i = 1, 0 do end
local n = 0
while n < $n do local m = n + 1 n = m end
repeat local m = n n = m - 1 until m <= 1
show(n)
--@ metaevents
local log = {}
local function note(...) log[#log + 1] = select("#", ...) end
local mt = {}
local function new(v) return setmetatable({v = v}, mt) end
local function val(a) if type(a) == "table" then return rawget(a, "v") or 0 elseif type(a) == "string" then return #a end return num(a) end
mt.__add = function(a, b) note(a, b) return new(val(a) + val(b)), "extra" end
mt.__sub = function(a, b) return new(val(a) - val(b)) end
mt.__mul = function(a, b) return val(a) * val(b), 2 end
mt.__div = function(a, b) return val(a) / val(b) end
mt.__mod = function(a, b) return val(a) % val(b) end
mt.__pow = function(a, b) return val(a) ^ val(b) end
mt.__unm = function(a) return new(-val(a)) end
mt.__concat = function(a, b) return "(" .. val(a) .. "&" .. val(b) .. ")" end
mt.__eq = function(a, b) note("eq") return val(a) == val(b) end
mt.__lt = function(a, b) return val(a) < val(b) end
mt.__le = function(a, b) return val(a) <= val(b) and "yes" end
mt.__len = function(a) return val(a) + 1 end
mt.__tostring = function(a) return "V" .. val(a) end
local x, y = new($a), new($b)
show((x + y).v, (x + 2).v, (2 + x).v, (x + "abc").v, ("ab" + x).v, (x + {}).v)
show((x - y).v, x * y, x * 3, 3 / x, x % 7, 2 ^ x, x ^ y, (-x).v)
show(x .. y, x .. "s", "s" .. x, x .. 5, 5 .. x, x .. y .. x, "a" .. "b" .. x .. "c" .. "d")
show(x == y, x ~= y, x < y, x <= y, x > y, x >= y, x == x, x == 1, x == {v = $a}, rawequal(x, y))
show(#x, tostring(x), select("#", x + y), #log)
show(trap(pcall(function() return x < 1 end)))
show(trap(pcall(function() return x + nil end)))
mt.__add = function() error("E:add failed") end
show(trap(pcall(function() return x + y end)))
mt.__lt = function() error({$a}) end
show(trap(pcall(function() return x < y end)))
mt.__sub = 5
show(trap(pcall(function() return x - y end)))
--@ indexchain
local c1 = {one = 1}
local c2 = setmetatable({two = 2}, {__index = c1})
local c3 = setmetatable({three = 3}, {__index = c2})
local c4 = setmetatable({}, {__index = c3})
local c5 = setmetatable({}, {__index = function(t, k) return c4[k] or "?" .. tostring(k) end})
local c6 = setmetatable({}, {__index = c5})
show(c6.one, c6.two, c6.three, c6.four, c6[1], c4.four, rawget(c6, "one"))
local store, seen = {}, {}
local p = setmetatable({}, {__newindex = store, __index = store})
p.a = $a
p.b = $b
show(rawget(p, "a"), store.a, p.b)
local q = setmetatable({}, {__newindex = function(t, k, v) seen[#seen + 1] = tostring(k) .. "=" .. fmt(v, 0) rawset(t, k, v) end})
q.x = 1
q.x = 2
q[1], q[2] = $a, $b
show(table.concat(seen, " "), q.x)
local deep = setmetatable({}, {__newindex = p})
deep.z = $c
show(rawget(deep, "z"), store.z)
local str = setmetatable({}, {__index = string})
show(str.upper("abc"), str.rep("-", $n))
show(trap(pcall(function() local t = setmetatable({}, {__index = function(t, k) error("E:index " .. k) end}) return t.boom end)))
show(trap(pcall(function() local t = setmetatable({}, {__newindex = 5}) t.x = 1 end)))
--@ callmeta
local mt = {__call = function(self, ...) return self.tag, select("#", ...), ... end}
local f = setmetatable({tag = $s}, mt)
show(f())
show(f($a, nil, $b))
show(pcall(f, 1))
local function apply(g, ...) return g(...) end
show(apply(f, $x))
for i in setmetatable({}, {__call = function(_, _, i) i = (i or 0) + 1 if i <= $n then return i end end}) do show(i) end
local c = setmetatable({}, mt)
show(trap(pcall(setmetatable({}, {__call = c}))))
show(coroutine.wrap(function() return f(coroutine.yield) end)())
show(xpcall(f, say, 2))
--@ protect
local mt = {__metatable = "locked", __index = {a = 1}}
local t = setmetatable({}, mt)
show(getmetatable(t), t.a, trap(pcall(setmetatable, t, {})))
show(getmetatable("s").__index == string, type(getmetatable("")), getmetatable(1), getmetatable({}))
local u = setmetatable({}, {__metatable = false})
show(getmetatable(u))
local v = setmetatable({1, 2}, {__index = function(_, k) return k * 2 end})
show(rawlen(v), rawlen("abc"), v[10], rawget(v, 10), rawequal(v, v), rawequal("a", "a"), rawequal(1, 1.0), rawequal({}, {}))
show(rawset(v, 3, $a)[3], #v)
show(setmetatable(v, nil) == v, v[10])
show(tostring(setmetatable({}, {__tostring = function() return "custom " .. $s end})))
--@ errorvalues
local values = {"E:string", 42, -0.5, true, false, {code = $a}, print, coroutine.create(print)}
for i = 1, 8 do
  local v = values[i]
  local level = (i == 2 or i == 3) and 0 or nil
  show(i, trap(pcall(error, v, level)))
  show(i, trap(pcall(function() error(v, level) end)))
end
show(trap(pcall(error)))
show(trap(pcall(error, nil)))
show(trap(pcall(function() error(nil, 2) end)))
--@ errorlevels
local function thrower(level) error("E:at level " .. level, level) end
local function middle(level)
  thrower(level)
  return 1
end
local function outer(level)
  local r = middle(level)
  return r
end
for level = 0, 3 do
  show(level, trap(pcall(outer, level)))
  show(level, trap(pcall(function()
    outer(level)
  end)))
end
local ok, e = pcall(function() local ok2, e2 = pcall(outer, 1) error(e2, 0) end)
say(e)
local ok, e = pcall(function() local ok2, e2 = pcall(error, {n = $n}) error(e2) end)
show(ok, e)
--@ handlers
show(xpcall(function() return 1, 2, 3 end, print))
show(xpcall(function(a, b) return a, b end, print, $a, $b))
show(xpcall(function() error("E:one") end, function(m) say(m) return "handled", 2 end))
show(xpcall(function() error({$a}) end, function(m) return m[1] end))
show(trap(xpcall(function() error("E:two") end, function(m) error("E:handler") end)))
show(trap(xpcall(function() local x x.y = 1 end, function(m) local z z() end)))
show(xpcall(function() error("E:three") end, function(m) local ok, e = pcall(error, "E:nested") say(e) say(m) return $n end))
show(trap(pcall(pcall)))
show(trap(pcall(xpcall)))
show(pcall(pcall, pcall, pcall, print))
show(select("#", pcall(function() end)), pcall(function(...) return ... end, 1, nil, 3))
local function nest(n)
  local ok, e = pcall(function()
    if n > 0 then nest(n - 1) end
    error("E:depth " .. n)
  end)
  say(e)
  if n % 2 == 1 then error(e, 0) end
  return n
end
show(trap(pcall(nest, int($x, 6))))
show(trap(pcall(assert, false)))
show(trap(pcall(assert, nil, "E:assert message")))
show(trap(pcall(assert, $q, "E:maybe")))
show(select("#", assert(1, "a", 3)))
show(assert($a, "unused"))
--@ errorkinds
local nothing
local tbl = {inner = {}}
local word = "w"
local function try(f) show(trap(pcall(f))) end
try(function() nothing() end)
try(function() local a; a() end)
try(function() undefined_global() end)
try(function() tbl.missing() end)
try(function() tbl.inner.missing.field = 1 end)
try(function() return tbl.inner.missing.field end)
try(function() tbl:method() end)
try(function() word:nomethod() end)
try(function() return word.x.y end)
try(function() return nothing.x end)
try(function() nothing.x = 1 end)
try(function() return nothing[1] end)
try(function() return undefined_global.x end)
try(function() return (5)() end)
try(function() return word() end)
try(function() return tbl() end)
try(function() return {} + 1 end)
try(function() return 1 - nothing end)
try(function() return tbl.inner * tbl.inner end)
try(function() return word / 2 end)
try(function() return -tbl end)
try(function() return nothing ^ 2 end)
try(function() return true % 3 end)
try(function() return 1 < nothing end)
try(function() return tbl <= tbl end)
try(function() return {} > {} end)
try(function() return word < 1 end)
try(function() return true < false end)
try(function() return "a" .. nothing end)
try(function() return tbl .. "a" end)
try(function() return 1 .. true end)
try(function() return #nothing end)
try(function() return #5 end)
try(function() return #true end)
try(function() local t = {} t[nothing] = 1 end)
try(function() local t = {} t[0 / 0] = 1 end)
try(function() return ({})[nothing] end)
try(function() for k in 5 do end end)
try(function() for k in pairs(nothing) do end end)
try(function() return ipairs() end)
try(function() return string.rep() end)
try(function() return string.sub(word, "x") end)
try(function() return math.floor("y") end)
try(function() return setmetatable(1, {}) end)
try(function() return table.insert(nothing, 1) end)
try(function() return table.insert({}, 1, 2, 3) end)
try(function() return table.concat({1, {}, 3}) end)
try(function() return unpack(5) end)
try(function() return next({}, "nokey") end)
try(function() return string.format("%d", "x") end)
try(function() return string.char(256) end)
try(function() return tonumber("1", 99) end)
--@ errorplaces
local function try(f, ...) show(trap(pcall(f, ...))) end
try(function() for k in function() error("E:iterator") end do end end)
try(function() local t = {3, 1, 2} table.sort(t, function(a, b) error("E:comparator") end) end)
try(function() local t = {3, 1, 2} table.sort(t, function(a, b) return a.x < b.x end) end)
try(function() return string.gsub("abc", "b", function() error("E:gsub") end) end)
try(function() return string.gsub("abc", "b", function() return {} end) end)
try(function() return string.gsub("abc", "b", {b = true}) end)
try(function() return tostring(setmetatable({}, {__tostring = function() error("E:tostring") end})) end)
try(function() local co = coroutine.wrap(function() local x x() end) co() end)
try(function() local co = coroutine.create(function() local x = {} + 1 end) local ok, e = coroutine.resume(co) error(e, 0) end)
try(function() for i, v in ipairs({1, 2, 3}) do if v == 2 then error("E:mid loop " .. i) end end end)
for _, v in ipairs({$a, $b, $c}) do try(function(x) if x > 2 then error("E:big") end return x end, v) end
--@ library
show(string.byte("ABC", -1), string.byte("ABC", 0), string.byte("ABC", 2, 10), string.byte(""))
show(string.char(), string.char(72, 105), ("Hello World"):len(), ("MiXed"):lower(), ("MiXed"):upper())
local s = "hello world " .. $s
show(string.sub(s, 2), string.sub(s, -3), string.sub(s, 4, 2), string.sub(s, 0, 100), string.sub(s, int($x, 9), -int($x, 3)))
show(string.find(s, "o"), string.find(s, "o", -3), string.find(s, "l+"), string.find(s, ""), string.find(s, "", 100), string.find(s, "(o)(r)"))
show(string.find("a.b+c", ".+", 1, true), string.find("a.b+c", "%.%a%+"), string.match(s, "^%a+"), string.match(s, "%a+$"), string.match(s, "(%a+) (%a+)"), string.match(s, "()o()"), string.match(s, "xyz"))
show(("key = value"):match("^(%w+)%s*=%s*(%w+)$"))
show(("f(a(b)c)d"):match("%b()"), ("THE (quick) Brown"):find("%f[%a]%a+", 3), ("aaa"):match("^(a-)a*$"), ("[x]"):match("^%[(.-)%]$"), ("abab"):match("(a.)%1"), ("  t  "):match("^%s*(.-)%s*$"))
show(("x123abc"):gsub("[^%a]", "_"))
show(("hello"):gsub("", "-"))
show(("hello"):gsub("l", "%%"))
show(("hello"):gsub("(l)(l)", "%2%1%0"))
show(("abc"):gsub("%w", {a = "1", b = false, c = 3}))
show(("@x and @y"):gsub("@(%w+)", {x = "ex"}))
show(("abc"):gsub(".", "%0%0", $n % 3))
show(("abc def"):gsub("(%w)(%w*)", function(a, b) if a == "a" then return end return a:upper() .. b end))
show(trap(pcall(string.gsub, "abc", "b", "%2")))
show(trap(pcall(string.find, "abc", "(")))
show(trap(pcall(string.find, "abc", "[a")))
show(trap(pcall(string.match, "abc", "%")))
show(string.format("%d %i %5d|%-5d|%05d %+d", $n, -$n, 42, 42, -42, 7))
show(string.format("%x %X %#x %o %08.3f|%.0f %.10f %10.4f|", 255, 3054, 16, 8, -3.14159, 2.5, 1 / 3, math.pi))
show(string.format("%e %.3E %g %G %.3g %.14g %.17g", 12345.678, -0.00012, 0.0001, 1e20, 3.14159, 100 / 3, 0.1))
show(string.format("%s|%10s|%-10s|%.2s|%c%c|%%", "a", "right", "left", "truncate", 76, 117))
show(string.format("%q", "line\n\"quoted\"\\\t\0\1\127 " .. $s))
show(string.format("%s %s %.14g", $a .. "", $s, $x))
show(("ab"):rep(0), ("ab"):rep(-1), ("ab"):rep($n, ","), ("x"):rep(1, "sep"), string.reverse(""), #("ab"):rep(100))
--@ mathlib
local x, y = $a, $b
local z = $x
show(math.abs(x), math.floor(x), math.ceil(x), math.max(x, y, z), math.min(x, y, z), math.sqrt(math.abs(z)))
show(math.floor(-3.5), math.ceil(-3.5), math.abs(-0), math.max(0 / 0, 1), math.min(0 / 0, 1), math.max(1, 0 / 0), math.floor(1 / 0), math.ceil(-0.5))
show(math.sin(z), math.cos(z), math.tan(1), math.asin(0.5), math.acos(0.5), math.atan(1), math.atan2(y, x), math.sinh(1), math.cosh(1), math.tanh(1))
show(math.exp(1), math.log(10), math.log10(1000), math.log(8, 2), math.log(100, 10), math.log(27, 3), math.pow(2, 10), math.ldexp(3, 4), math.frexp(48))
show(math.fmod(7, 3), math.fmod(-7, 3), math.fmod(7, -3), math.fmod(x, 7), math.modf(3.75), math.modf(-3.75), math.deg(math.pi), math.rad(180), math.pi, -math.huge)
show(trap(pcall(math.max)))
show(math.max("3", 2), math.floor("2.5"))
show(os.date("!%Y-%m-%d %H:%M:%S", 86400 * int($x, 20000)), os.date("!%A %B %j %p %y %a %b %d %%", 1000000000 + $n * 100000))
show(os.time({year = 2000, month = $n, day = 40, hour = 12}), os.time({year = 1999, month = 14, day = 1}), os.difftime(10, $n))
local d = os.date("!*t", 90061 * $m)
show(d.year, d.month, d.day, d.hour, d.min, d.sec, d.wday, d.yday, d.isdst)
show(type(os.clock()), type(os.time()), type(collectgarbage("count")))
--@ bits
local x, y = int($x, 100000) - 500, int($a, 4294967295)
local n = int($b, 31) - 1
show(bit32.band(x, y), bit32.bor(x, y), bit32.bxor(x, y, 3), bit32.bnot(x), bit32.band(), bit32.bor(), bit32.btest(x, y), bit32.btest(1, 2))
show(bit32.lshift(x, n), bit32.rshift(x, n), bit32.arshift(x, n), bit32.arshift(-x, n), bit32.lrotate(x, n), bit32.rrotate(x, n), bit32.lshift(x, -n), bit32.lshift(1, 32), bit32.arshift(-1, 40))
show(bit32.extract(x, int(n, 16) - 1), bit32.extract(x, 4, 12), bit32.replace(x, 5, 3, 4), bit32.replace(x, 1, 31))
show(bit32.band(-1), bit32.band(4294967296 + 5), bit32.bor(2.0, "3"))
show(trap(pcall(bit32.extract, 1, 32)))
show(trap(pcall(bit32.replace, 1, 1, 30, 4)))
--@ tables
local t = {$a, $b, $c}
table.insert(t, $x)
table.insert(t, 1, 0)
table.insert(t, 3, -1)
table.insert(t, #t + 1, 9)
show(table.unpack(t))
show(table.remove(t), table.remove(t, 1), table.remove(t, 2), #t)
show(table.concat(t), table.concat(t, ", "), table.concat(t, "-", 2), table.concat(t, "-", 2, 1), table.concat({}), table.concat(t, "+", 2, 3))
show(unpack(t, 2))
show(table.unpack(t, 2, 6))
show(table.unpack({1, 2, 3}, -1, 1))
local p = table.pack(table.unpack(t))
show(p.n, #p)
show(table.maxn({1, 2, [10] = 1, [2.5] = 1}), table.maxn({}))
show(table.remove({}), #{n = 1})
local big = {}
for i = 1, 40 * $n do big[i] = (i * 17) % 101 end
table.sort(big)
show(#big, big[1], big[#big], table.concat(big, " ", 1, 15))
local sparse = {}
for i = 10, 1, -1 do sparse[i] = i * i end
show(#sparse, sparse[$n])
local mixed = {10, 20, 30, k = "v", [1.5] = "h", [true] = "t", [false] = "f", [-1] = "m"}
show(mixed)
local seen = 0
for k, v in pairs(mixed) do mixed[k] = v seen = seen + 1 end
show(seen, next({}), type(next(mixed)))
for k in pairs(mixed) do mixed[k] = nil end
show(next(mixed))
--@ varnames
local t = {n = 0}
local function key(k) show("key", k) t.n = t.n + 1 return k end
local function tab(name) show("tab", name) return t end
tab("a")[key("x")], tab("b")[key("y")] = key(1), key(2)
show(t)
local a, b, c = 1, 2, 3
a, b, c = c, a, b
show(a, b, c)
local i, arr = 1, {}
i, arr[i] = i + 1, 20
show(i, arr[1], arr[2])
local p = {x = {}}
p, p.x.y = {}, $a
show(p)
--@ identity
-- Lua 5.2 forgets which function it made last when it collects garbage.
if _VERSION == "Lua 5.2" then collectgarbage("stop") end
local function mk() return function() return $a end end
local function two(k) if k then return function() return $n end end return function() return $n end end
local f, t = mk(), {}
for i = 1, $n do t[i] = function(x) return x end end
show(mk() == f, two($q) == two($q), two(true) == two(false), t[1] == t[$n], t[1] == t[2])
local seen, count = {}, 0
for i = 1, 40 * $n do
  local g = mk()
  if not seen[g] then seen[g] = true count = count + 1 end
end
show(count, f())
for i = 1, $n do t[i] = function() return i end end
show(t[1] == t[2], t[1](), t[$n]())
for i, v in ipairs({$m, $m}) do t[i] = function() return v end end
show(t[1] == t[2], t[1](), t[2]())
for i = 1, 2 do t[i] = function() i = i + 1 return i end end
show(t[1] == t[2], t[1](), t[1](), t[2]())
local function param(x) return function() return x end end
show(param($n) == param($n), param($n) == param($m), param($x)())
if _VERSION == "Lua 5.2" then collectgarbage("restart") end
