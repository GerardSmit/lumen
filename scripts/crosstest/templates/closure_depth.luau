-- crosstest-stress: depths=1,8,50,95,96,97,100,120,128,200,500 iters=5
local made = {}
local mk
function mk(n)
  local c = n
  local function inc() c = (c * 3 + 1) % 1009 return c end
  local function get() return c > 0 and c < 2000 end
  table.insert(made, inc)
  if n == 0 then return inc, get end
  local rf, rg = mk(n - 1)
  c = c + rf()
  return function() return rf() + inc() end, function() return rg() and get() end
end
local function counterAt(n)
  if n == 0 then local k = 0 return function() k = k + 1 return k end end
  local f = counterAt(n - 1)
  f()
  return f
end
for i = 0, __ITERS__ - 1 do
  table.clear(made)
  local f, ok = mk(__N__)
  local s = 0
  for _ = 1, 20 do s = (s + f()) % 1000003 end
  local t = 0
  for _, m in made do t = (t * 7 + m()) % 1000003 end
  local c = counterAt(__N__)
  if i == 0 or i == __ITERS__ - 1 then print(s, t, ok(), c(), c()) end
end
