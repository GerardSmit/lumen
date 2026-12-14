-- crosstest-stress: depths=1,8,50,95,96,97,100,120,140 iters=10
local calls = 0
local function key(x) calls = calls + 1 return (x * 7) % 11 end
local viaSort, viaPcall, viaGsub, viaXpcall, viaFilter
function viaSort(n)
  if n == 0 then return 1 end
  local inner = 0
  local a = {3, 1, 2}
  table.sort(a, function(x, y)
    if inner == 0 then inner = viaSort(n - 1) + 1 end
    local kx, ky = key(x), key(y)
    return kx < ky or (kx == ky and x < y)
  end)
  return inner + a[1]
end
function viaPcall(n)
  if n == 0 then return 0 end
  local ok, v = pcall(viaPcall, n - 1)
  if not ok then error(v, 0) end
  return v + 1
end
function viaGsub(n)
  if n == 0 then return "z" end
  return (string.gsub("ab", "a", function() return viaGsub(n - 1) end))
end
function viaXpcall(n)
  if n == 0 then return 0 end
  local ok, v = xpcall(function() return viaXpcall(n - 1) end, function(e) return e end)
  return (if ok then v else -1000) + 1
end
local function tailAnd(x) return x > 0 and key(x) >= 0 end
function viaFilter(n)
  if n == 0 then
    local c = 0
    for _, v in {1, 2, 3} do if tailAnd(v) then c = c + 1 end end
    return c
  end
  local ok, v = pcall(function() return viaFilter(0) + viaFilter(n - 1) end)
  return (if ok then v else -1000) + 1
end
for i = 0, __ITERS__ - 1 do
  local r = {viaSort(__N__), viaPcall(__N__), #viaGsub(__N__), viaXpcall(__N__), viaFilter(__N__)}
  if i == 0 or i == __ITERS__ - 1 then print(table.concat(r, " ")) end
end
print(calls > 0)
