-- crosstest-stress: depths=1,8,50,95,96,97,98,100,119,120,121,128,200,500,1000 iters=20
local hits = 0
local total = 0
local function finite(v) return type(v) == "number" and v == v and v ~= math.huge and v ~= -math.huge end
local function both(a, b) hits = hits + 1 return a > 0 and finite(b) end
local function pick(a) if a > 2 then return both(a, a) end return finite(a) end
local function either(a) return a < 0 or finite(a) end
local function sum3(a, b, c) return a + b + c end
local function deep(n)
  if n == 0 then
    return table.concat({tostring(finite(2)), tostring(finite(nil)), tostring(finite("x")), tostring(both(1, 2)), tostring(pick(3)), tostring(either(-1)), type(print)}, ",")
  end
  local r = deep(n - 1)
  total = sum3(total, 1, 0)
  return r
end
local function deepTail(n, acc)
  if n == 0 then return acc > 0 and finite(acc) end
  return deepTail(n - 1, acc + 1)
end
local function deepClosure(n)
  local f = function(x) return x > 0 and finite(x) end
  if n == 0 then return f(1) end
  local r = deepClosure(n - 1)
  return r and f(n)
end
local function deepMixed(n)
  if n == 0 then return if pick(5) then 1 else 0 end
  local a = deepMixed(n - 1)
  local b = if both(n, a) then 2 else 3
  return a + b
end
for i = 0, __ITERS__ - 1 do
  local s = deep(__N__)
  local t = deepTail(__N__, i)
  local u = deepClosure(__N__)
  local m = deepMixed(__N__)
  local k = sum3(i, 2, 3)
  if i == 0 or i == __ITERS__ - 1 then print(i, s, t, u, m, k) end
end
print(hits, total)
