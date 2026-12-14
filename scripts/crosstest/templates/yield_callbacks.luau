-- crosstest-stress: depths=1,8,50,95,96,97,100,120,140 iters=10
local log = 0
local function counter(n)
  return coroutine.wrap(function()
    for i = 0, n - 1 do
      local ok, e = pcall(function() coroutine.yield(i) end)
      log = log + 1
      if not ok then error(e, 0) end
    end
  end)
end
local function nested(n)
  return coroutine.wrap(function()
    if n == 0 then coroutine.yield(1) return end
    for v in nested(n - 1) do coroutine.yield(v) end
    coroutine.yield(n)
  end)
end
local function throwing(n)
  return coroutine.wrap(function()
    for i = 0, n - 1 do
      if i == 3 then error({msg = "g" .. i}, 0) end
      coroutine.yield(i)
    end
  end)
end
local deepConsume
function deepConsume(n)
  if n == 0 then
    local s = 0
    for v in counter(5) do s = s + v * 2 end
    return s
  end
  local ok, r = pcall(deepConsume, n - 1)
  if not ok then error(r, 0) end
  local c = 0
  for _ in counter(2) do c = c + 1 end
  return r and c + r - 2
end
local function yieldAcrossPcall(n)
  local co = coroutine.create(function()
    local total = 0
    for i = 1, n do
      local ok, v = pcall(function() return coroutine.yield(i) * 2 end)
      total = total + (if ok then v else -1)
    end
    return total
  end)
  local _, v = coroutine.resume(co)
  while coroutine.status(co) ~= "dead" do
    _, v = coroutine.resume(co, v + 1)
  end
  return v
end
local function sortByGen(n)
  local g = counter(1000)
  local a = {5, 3, 9, 1}
  table.sort(a, function(x, y) g() return x < y end)
  local s = 0
  for v in nested(math.min(n, 60)) do s = s + v end
  return table.concat(a, ",") .. ":" .. s
end
local function catchGen(n)
  local s = 0
  local ok, e = pcall(function() for v in throwing(n) do s = s + v end end)
  if not ok then s = s + #e.msg end
  return s
end
for i = 0, __ITERS__ - 1 do
  local r = {tostring(deepConsume(__N__)), sortByGen(__N__), tostring(yieldAcrossPcall(__N__)), tostring(catchGen(10)), tostring(log > 0)}
  for v in counter(10) do if v == 2 then break end end
  if i == 0 or i == __ITERS__ - 1 then print(table.concat(r, " ")) end
end
