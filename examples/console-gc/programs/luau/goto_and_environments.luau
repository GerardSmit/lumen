local function collatz(n)
  local steps = 0
  ::again::
  if n == 1 then return steps end
  steps += 1
  if n % 2 == 0 then n /= 2 goto again end
  n = 3 * n + 1
  goto again
end
print(collatz(27), collatz(97))

-- A loop with two entries.
local function entered(skip)
  local log, i = {}, 0
  if skip then goto middle end
  ::top::
  table.insert(log, "a")
  ::middle::
  table.insert(log, "b")
  i += 1
  if i < 3 then goto top end
  return table.concat(log)
end
print(entered(false), entered(true))

for x = 1, 10 do
  for y = 1, 10 do
    if x * y == 42 then print(x, y) goto done end
  end
end
::done::

local counters = {}
local i = 1
::fresh::
do
  local x
  assert(x == nil)
  x = i
  counters[i] = function() x += 1 return x end
end
i += 1
if i <= 3 then goto fresh end
print(counters[1](), counters[1](), counters[2](), counters[3]())

local steps = coroutine.wrap(function()
  local n = 0
  ::top::
  n += 1
  coroutine.yield(n)
  if n < 3 then goto top end
  return "end"
end)
print(steps(), steps(), steps(), steps())

local print, outer = print, _ENV
total = 1
local function inside(_ENV) total = (total or 0) + 5 return total end
print(inside({ total = 2 }), inside({}), total, outer.total)

local function read() return name end
name = "before"
print(read(), outer.name)
_ENV = { name = "after" }
print(read(), name, outer.name)
name = "changed"
print(read(), outer.name, _ENV == outer)
