--@ sandbox
local code = "local n = ... x = (x or 0) + n return x, y, type(math)"
local env = setmetatable({y = $s}, {__index = _G})
local chunk = assert(load(code, "chunk", "t", env))
show(chunk($a))
show(chunk($n), rawget(env, "x"), x_unset)
show(load("return y, z", "c", "t", {z = $b, y = 1})())
local broken, why = load("return (")
show(broken)
say(why)
show(trap(pcall(load("error('E:loaded')"))))
show(load("return ...", "name")(1, 2, $c))
local pieces = {"return ", "1 + ", "", "$n"}
local at = 0
local f = load(function() at = at + 1 if pieces[at] == "" then at = at + 1 end return pieces[at] end)
show(f(), at)
local refused, why = load("return 1", "c", "b")
show(refused)
say(why)
show(load("return x", "c", "bt", {x = $a})())
show(select("#", load("return 1, 2, 3")()))
show(load(function() return nil end)())
local counter = load("local n = 0 return function() n = n + 1 return n end")()
show(counter(), counter(), counter())
--@ envs
local x, y = $a, $b
do
  local _ENV = setmetatable({x = $n}, {__index = _G})
  x = x + 1
  z = x * 2
  show(x, z, rawget(_ENV, "z"), rawget(_ENV, "show"))
  local function read(k) w = (w or 0) + k return w, z end
  show(read(1))
  show(read($m))
end
show(z_unset, x, y)
local function with(_ENV, a)
  v = u + a
  return v, u
end
local t = {u = $a}
show(with(t, $x))
show(t.v, t.u)
local function make()
  local _ENV = {count = 0}
  return function() count = count + 1 return count end, _ENV
end
local f, env = make()
show(f(), f(), env.count)
local function swap()
  local print_, _ENV = show, {a = 1}
  print_(a)
  _ENV = {a = 2, p = print_}
  p(a)
  do
    local _ENV = {a = 3}
    print_(a)
  end
  p(a)
end
swap()
local function shared()
  local _ENV = {n = 1}
  local function set(e) _ENV = e end
  local function get() return n end
  local first = get()
  set({n = $n})
  return first, get(), n
end
show(shared())
show(_ENV == _G, type(_ENV.math), _G._G == _G)
_ENV.g_made = $c
show(g_made, _G.g_made)
show(trap(pcall(function() local _ENV = nil x_missing = 1 end)))
show(trap(pcall(function() local _ENV = {} return some.field end)))
--@ gotos
local out = {}
for i = 1, $n do
  for j = 1, $m do
    if j == i then goto continue end
    if j > 4 then goto done end
    out[#out + 1] = i * 10 + j
    ::continue::
  end
  ::done::
  $$
end
show(table.concat(out, " "))
local fns = {}
local i = $n
::back::
do
  local x = i * 2
  fns[#fns + 1] = function() x = x + 1 return x, i end
end
i = i - 1
if i > 0 then goto back end
for k = 1, #fns do show(fns[k]()) end
do
  local a = 1
  goto skip
  ::skip::
end
do
  goto finish
  local unused = 1
  ::finish::
end
do
  goto last
  local a, b = 2, 3
  ::last::
  ;
  ;;
end
local n = 0
::top::
n = n + 1
if n < 5 then
  if n % 2 == 0 then goto top end
  goto top
end
show(n)
local depth = {}
for a = 1, 3 do
  for b = 1, 3 do
    for c = 1, 3 do
      if c == 2 then goto next_a end
      if b == 3 then goto out end
      depth[#depth + 1] = a .. b .. c
    end
  end
  ::next_a::
end
::out::
show(table.concat(depth, ","))
local m = 0
while true do
  m = m + 1
  local y = m
  if y > $n then break end
  if y % 2 == 1 then goto cont end
  show("even", y)
  ::cont::
end
local r = 0
repeat
  r = r + 1
  if r == 2 then goto skip_print end
  show("r", r)
  ::skip_print::
until r >= $m
local function early(v)
  if v > 2 then goto big end
  do return "small" end
  ::big::
  return "big"
end
show(early(1), early($n), early($x))
--@ meta52
local t = setmetatable({$a, $b}, {
  __pairs = function(t) return function(_, k) if k == nil then return "p", 1 end if k == "p" then return "q", 2 end end, t, nil end,
  __ipairs = function(t) return function(_, i) if i < $n then return i + 1, "v" .. (i + 1) end end, t, 0 end,
})
for k, v in pairs(t) do show(k, v) end
for i, v in ipairs(t) do show(i, v) end
for k, v in next, t do show(k, v) end
local p = setmetatable({}, {__pairs = function() return next, {$c}, nil end})
for k, v in pairs(p) do show(k, v) end
show(trap(pcall(pairs, setmetatable({}, {__pairs = function() error("E:pairs") end}))))
local m = setmetatable({}, {__len = function() return $s end, __unm = function() return 1, 2 end, __concat = function(a, b) return "cc", 2 end, __lt = function() return 1 end, __le = function() return nil end})
local m2 = setmetatable({}, getmetatable(m))
show(#m, -m, m .. "x", 1 .. m, m < m2, m <= m2, m > m2, m >= m2)
show(select("#", -m), select("#", m .. m))
show(string.format("%s and %s", setmetatable({}, {__tostring = function() return "TS" .. $n end}), true))
show(string.format("%s %s %s", nil, false, $x))
--@ lib52
show(string.rep("ab", $n, ", "), string.rep("x", 1, "-"), string.rep("", 3, ";"), string.rep("a", 0, "b"))
show(math.log(8, 2), math.log(100, 10), math.log($n * $n, $n), math.ldexp(1, $n), math.frexp(1024), math.pow(2, $m), math.cosh(0), math.fmod(-$n, 3))
show(table.pack().n, table.pack(nil).n, table.pack(1, nil, 3, nil).n)
show(select("#"), select("#", nil, nil), select(-1, 1, 2, $a))
show(table.unpack({1, nil, 3}, 1, 3))
show(unpack({$a, $b}))
show(xpcall(function(a, b, c) return a, b, c end, print, 1, $a, nil))
show(rawlen({1, 2, 3}), rawlen("abcd"), rawequal(t, t))
show(string.format("%d %d %d", 2 ^ 31, -2 ^ 31, 2 ^ 53), 1e15, 2 ^ 53, 1e14 + 0.5, -2 ^ 63, 100 / 3)
show(tostring(1e15), tostring(2 ^ 63), tostring(10 ^ 14), tostring(0.1), $a .. "")
show(0x.8p1, 0xA.8, 0x1p4, 0x10P-2, 0xffffffffff, 3 ..  4, 5. + .5)
show("\x41\x7a|\z
      joined|\65\066\n|")
show(type(collectgarbage("count")), collectgarbage(), collectgarbage("isrunning"))
show((debug.traceback("E:trace"):match("^[^\n]*")))
show(trap(pcall(string.format, "%d", "x")))
show(os.date("!%H:%M:%S", $n * 3661), os.time({year = 2000, month = 1, day = 1, hour = 0, min = $m, sec = 90}))
show(string.len("abc"), ("abc"):byte(-1), tostring(nil), type(nil))
--@ yieldmeta
local mt = {}
mt.__add = function(a, b) local r = coroutine.yield("add") return r end
mt.__sub = function(a, b) return (coroutine.yield("sub")) end
mt.__mul = function(a, b) return coroutine.yield("mul"), 2 end
mt.__div = function(a, b) return coroutine.yield("div") end
mt.__mod = function(a, b) return coroutine.yield("mod") end
mt.__pow = function(a, b) return coroutine.yield("pow") end
mt.__unm = function(a) return coroutine.yield("unm") end
mt.__concat = function(a, b) return coroutine.yield("concat") end
mt.__len = function(a) return coroutine.yield("len") end
mt.__eq = function(a, b) coroutine.yield("eq") return true end
mt.__lt = function(a, b) coroutine.yield("lt") return false end
mt.__le = function(a, b) coroutine.yield("le") return true end
mt.__index = function(t, k) return coroutine.yield("index " .. k) end
mt.__newindex = function(t, k, v) rawset(t, k, coroutine.yield("newindex " .. k)) end
mt.__call = function(self, a) return coroutine.yield("call"), a end
local co = coroutine.wrap(function()
  local a, b = setmetatable({}, mt), setmetatable({}, mt)
  local s = "x"
  show(a + 1, a - 1, a * 1, a / 1, a % 1, a ^ 1, -a)
  show(a .. s, s .. a, "l" .. s .. a .. "r" .. s)
  show(#a, a == b, a ~= b, a < b, a <= b, a > b, a >= b)
  show(a.field, a.field2)
  a.other = $a
  show(rawget(a, "other"))
  show(a($b))
  local ok, v = pcall(function() return a + b end)
  show(ok, v)
  for k in function(_, i) local v = coroutine.yield("iter") if not i then return 1 end end do
    show("body", k, a[k])
  end
  return "finished"
end)
for i = 1, 60 do
  local r = co(i * $m)
  show(i, r)
  if r == "finished" then break end
end
--@ strings52
show(("%5.1s|"):format("abc"), ("%-4d|"):format($n), ("%+05.1f"):format($m), ("%c"):format(65, 66), ("%i"):format(-$n))
show(string.format("%q", "a\nb\"c\\d\re\0f\26g\200"))
show(string.format("%10.3s|%-10s|%.0s", "abcdef", "hi", "gone"))
local packed = {}
for w, d in string.gmatch("a1 b22 c333", "(%a)(%d+)") do packed[#packed + 1] = w .. "=" .. d end
show(table.concat(packed, ";"))
show(string.find("abc\0def", "\0d"), string.match("abc\0def", "%z(%a+)"), #"\0\0")
show(trap(pcall(string.rep)))
--@ recursion52
local function down(n, acc) if n == 0 then return acc end return down(n - 1, acc + 1) end
show(down(10000 + $n, $m))
local even, odd
function even(n) if n == 0 then return true end return odd(n - 1) end
function odd(n) if n == 0 then return false end return even(n - 1) end
show(even(5000 + $n), odd(5000))
local t = setmetatable({}, {__call = function(self, n) if n == 0 then return "called" end return self(n - 1) end})
show(t(150))
--@ identityvariables
show(load([==[
local id = ...
local up, w, me, t, out = $n, 0, nil, {}, {}
collectgarbage("stop")
local function rd() return function() return up end end
local function wr() return function() w = w + 1 return w end end
local function ref() return function() return rd, me end end
out[1] = rd() == rd()
out[2] = wr() == wr()
out[3] = ref() == ref()
for i = 1, $n do t[i] = function() return up, w end end
out[4] = t[1] == t[2]
out[5] = t[1] == t[$n]
local before = rd()
up = $a
out[6] = before == rd()
out[7] = before()
out[8] = wr()()
for i = 1, $n do t[i] = function() return up, i end end
out[9] = t[1] == t[2]
function me() return me end
out[10] = me() == me
local function count(n) if n > 0 then t[n] = function() return w end return count(n - 1) end return t[1] == t[$m] end
out[11] = count($m)
collectgarbage("restart")
return table.unpack(out)
]==])(id))
