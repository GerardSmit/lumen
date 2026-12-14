-- crosstest-stress: depths=1,8,50,95,96,97,100,120,140 iters=10
local state = 0
local function thrower(n) if n == 0 then error({code = 7}, 0) end return n end
local bySort, byPcall, catchAt, rethrow
function bySort(n)
  if n == 0 then thrower(0) end
  local a = {2, 1}
  local r = 0
  table.sort(a, function(x, y) if r == 0 then r = bySort(n - 1) + 1 end return x < y end)
  return r
end
function byPcall(n)
  if n == 0 then return thrower(0) end
  local ok, v = pcall(byPcall, n - 1)
  if not ok then error(v, 0) end
  return v + 1
end
function catchAt(n, at)
  if n == at then
    local ok, v = pcall(byPcall, n)
    if ok then return v end
    state = state + 1
    return -v.code
  end
  return catchAt(n + 1, at) + 1
end
function rethrow(n)
  if n == 0 then thrower(0) end
  local ok, v = pcall(rethrow, n - 1)
  if not ok then v.code = v.code + 1 error(v, 0) end
  return v
end
local function okf(x) return x > 0 and thrower(x) > 0 end
for i = 0, __ITERS__ - 1 do
  local out = {}
  for _, p in {{bySort, "s"}, {byPcall, "p"}, {rethrow, "r"}} do
    local ok, v = pcall(p[1], __N__)
    table.insert(out, if ok then tostring(v) else p[2] .. tostring(v.code))
  end
  table.insert(out, tostring(catchAt(0, __N__ // 2)))
  table.insert(out, tostring(okf(5)))
  table.insert(out, tostring(state))
  if i == 0 or i == __ITERS__ - 1 then print(table.concat(out, " ")) end
end
