--@ all
local Stack = {}
Stack.__index = Stack
function Stack.new(...)
  local self = setmetatable({ n = 0 }, Stack)
  for i = 1, select("#", ...) do
    self:push((select(i, ...)))
  end
  return self
end
function Stack:push(v)
  self.n = self.n + 1
  self[self.n] = v
end
function Stack:pop()
  if self.n == 0 then return nil, "empty" end
  local v = self[self.n]
  self[self.n] = nil
  self.n = self.n - 1
  return v
end
local s = Stack.new(1, 2, 3)
while s.n > 0 do print(s:pop()) end
--@ all
local function fib(n)
  if n < 2 then return n end
  return fib(n - 1) + fib(n - 2)
end
local memo = setmetatable({}, {__mode = "k", __index = function(t, k)
  local v = fib(k)
  rawset(t, k, v)
  return v
end})
for i = 10, 1, -1 do
  print(i, memo[i])
end
--@ all
local words = { "alpha", "beta"; "gamma", [10] = "ten", key = [[long
string]] }
table.sort(words, function(a, b) return #a < #b or (#a == #b and a < b) end)
local out = {}
for index, word in ipairs(words) do
  out[#out + 1] = string.format("%d:%s", index, word:upper())
end
repeat
  local last = table.remove(out)
until not last or last:find("^1")
do local a, b, c = unpack({ 1, 2, 3 }) print(a + b * c ^ -2, -a % b) end
--@ all
local co = coroutine.wrap(function(...)
  local args = { ... }
  while true do
    local x = coroutine.yield(#args, ...)
    if x == nil then break elseif x > 0 then args[#args + 1] = x else args = {} end
  end
  return "done"
end)
print(co(1, 2, 3))
for i = 1, 5 do print(co(i)) end
print(co(nil))
--@ all
local state, handlers = "idle", {}
function handlers.idle(e) if e == "go" then return "busy" end return "idle" end
function handlers.busy(e)
  return e == "stop" and "idle" or e == "die" and "dead" or "busy"
end
handlers["dead"] = function() error({ code = 1, msg = 'dead' }) end
for _, event in next, { "go", "x", "stop", "go", "die", "go" } do
  local ok, result = pcall(handlers[state], event)
  if not ok then print(result.code) break end
  state = result
end
--@ all
local function compose(f, ...)
  if select("#", ...) == 0 then return f end
  local g = compose(...)
  return function(...) return f(g(...)) end
end
local inc = function(x) return x + 1 end
local double = function(x) return x * 2 end
print(compose(inc, double, inc)(5))
local t = {}
t.a, t.b, t[1], t[#t + 1] = 1, 2, 3, 4
print(#t, t.a .. t.b, not t.c, -#"xyz")
while next(t) do t[next(t)] = nil end
--@ lua52
local i = 0
::top::
i = i + 1
if i < 10 then goto top end
for j = 1, 3 do
  for k = 1, 3 do
    if k == 2 then goto continue end
    if j == 3 then goto done end
    io.write(j, k)
    ::continue::
  end
end
::done::
local env = { print = print }
local function show() local _ENV = env print "inside" end
show()
--@ lua52
local goto_count, continue = 0, 1
do
  local x = 0x1.8p3
  local y = "\x41\z
             \65"
  ::retry::
  goto_count = goto_count + continue
  if goto_count < x then goto retry end
  _ENV.result = y .. #[==[ ]] ]==];
end
--@ luau
type Vec = { x: number, y: number }
export type Shape<T = Vec> = { points: {T}, name: string? }
local function add(a: Vec, b: Vec): Vec
  return { x = a.x + b.x, y = a.y + b.y }
end
local total: Vec = { x = 0, y = 0 }
local points = { { x = 1, y = 2 }, { x = 3, y = 4 } } :: {Vec}
for _, p: Vec in points do
  if p.x < 0 then continue end
  total = add(total, p)
  total.x += 1
  total.y //= 1
end
print(`total is {total.x}, {total.y} {if total.x > 2 then "big" else "small"}`)
--@ luau
const LIMIT = 1_000
local mask = 0b1010_1010
@native
local function sum<T>(list: {T}, key: (T) -> number): number
  local acc = 0
  for i = #list, 1, -1 do
    acc += key(list[i])
    if acc > LIMIT then break end
  end
  return acc
end
local s = "\u{48}\z
   \x69"
s ..= `!{mask % 7}`
print(sum({ 1, 2 }, function(x: number): number return x ^ 2 end), s)
--@ all
local Matrix = {}
function Matrix.new(n, m)
  local self = {}
  for i = 1, n do
    self[i] = {}
    for j = 1, m do self[i][j] = (i == j) and 1 or 0 end
  end
  return setmetatable(self, { __index = Matrix, __mul = function(a, b) return a:mul(b) end })
end
function Matrix:mul(other)
  local out = Matrix.new(#self, #other[1])
  for i = 1, #self do
    for j = 1, #other[1] do
      local acc = 0
      for k = 1, #other do acc = acc + self[i][k] * other[k][j] end
      out[i][j] = acc
    end
  end
  return out
end
return (Matrix.new(2, 2) * Matrix.new(2, 2))[1][1] == 1
--@ all
local parts = {}
for key, value in string.gmatch("a=1, b=2, c=3", "(%w+)=(%w+)") do
  parts[key] = tonumber(value)
end
local text = ("x"):rep(3) .. string.gsub("hello world", "o", { o = "0" })
local ok, message = pcall(function()
  local nothing
  return nothing.field
end)
assert(not ok, message)
if parts.a then
  if parts.b then
    while parts.c > 0 do parts.c = parts.c - 1 end
  elseif not parts.d then
    error("P:no", 2)
  else
    return
  end
end
return text, parts
