-- crosstest-stress: depths=1,8,50,95,96,97,100,120,140 iters=10
local seen = 0
local function finite(v) return type(v) == "number" and v == v end
local viaIndex, viaCall, viaAdd, viaLt, viaConcat, viaNewindex
function viaIndex(n)
  if n == 0 then return if finite(n) then 1 else 0 end
  local t = setmetatable({}, {__index = function(_, k) seen = seen + 1 return viaIndex(n - 1) + 1 end})
  return t.v
end
function viaCall(n)
  if n == 0 then return 0 end
  local t = setmetatable({}, {__call = function(_, x) return viaCall(x) + 1 end})
  return t(n - 1)
end
function viaAdd(n)
  if n == 0 then return 0 end
  local mt = {__add = function(a, b) return viaAdd(n - 1) + 1 end}
  local a = setmetatable({}, mt)
  return a + 1
end
function viaLt(n)
  if n == 0 then return 0 end
  local mt
  mt = {__lt = function(a, b) return viaLt(n - 1) >= 0 and a.k < b.k end}
  local x, y = setmetatable({k = 1}, mt), setmetatable({k = 2}, mt)
  return (if x < y then 1 else 0) + viaLt(n - 1)
end
function viaConcat(n)
  if n == 0 then return "z" end
  local t = setmetatable({}, {__concat = function(a, b) return viaConcat(n - 1) .. "y" end})
  return t .. "x"
end
function viaNewindex(n)
  if n == 0 then return 0 end
  local out = 0
  local t = setmetatable({}, {__newindex = function(_, k, v) out = viaNewindex(n - 1) + v end})
  t.x = 1
  return out
end
for i = 0, __ITERS__ - 1 do
  local r = {viaIndex(__N__), viaCall(__N__), viaAdd(__N__), viaLt(math.min(__N__, 12)), #viaConcat(__N__), viaNewindex(__N__)}
  if i == 0 or i == __ITERS__ - 1 then print(table.concat(r, " "), seen > 0) end
end
