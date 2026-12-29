local function id(...) return ... end
local function num(v) if type(v) == "number" then return v end return 0 end
-- A whole number so small that products of two are exact.
local function near(v) if type(v) ~= "number" or v ~= v or v > 67108864 or v < -67108864 then return 7 end return math.floor(v) end
local function int(v, n) return near(v) % n + 1 end
local function cap(s) if #s > 120 then return string.sub(s, 1, 120) end return s end
local function fmt(v, d)
  local t = type(v)
  if t == "number" then
    if v ~= v then return "nan" end
    local s, q = string.format("%.14g", v), tostring(v)
    if v == 0 and 1 / v < 0 then s = "-0" end
    if q ~= s then return s .. "/" .. q end
    return s
  end
  if t == "table" then
    if d >= 2 then return "{..}" end
    local keys = {}
    for k in pairs(v) do keys[#keys + 1] = k end
    table.sort(keys, function(a, b) return type(a) .. fmt(a, 2) < type(b) .. fmt(b, 2) end)
    local out = {}
    for i = 1, #keys do out[i] = fmt(keys[i], 2) .. "=" .. fmt(rawget(v, keys[i]), d + 1) end
    return "{" .. table.concat(out, ",") .. "}"
  end
  if t == "function" or t == "thread" or t == "userdata" or t == "buffer" then return t end
  return tostring(v)
end
local function show(...)
  local out = {}
  for i = 1, select("#", ...) do out[i] = fmt((select(i, ...)), 0) end
  print(table.concat(out, " "))
end
local function say(e)
  if type(e) ~= "string" then return show("raised", type(e), e) end
  local own = string.match(e, "E:.*")
  if own == nil then return print("\1" .. e .. "\2") end
  print(OWN_MESSAGE)
end
local function trap(ok, ...)
  if ok then return true, ... end
  local e = ...
  if type(e) == "string" then
    say(e)
    return false, "err"
  end
  return false, e
end
local MT = {
  __index = function(t, k) return #k end,
  __newindex = function(t, k, v) rawset(t, k, num(v) + 1) end,
  __call = function(self, a, b) return self.v + num(a), num(b) end,
  __add = function(a, b)
    local x, y = a, b
    if type(a) == "table" then x = a.v end
    if type(b) == "table" then y = b.v end
    return x + y
  end,
  __eq = function(a, b) return a.v == b.v end,
  __lt = function(a, b) return a.v < b.v end,
  __le = function(a, b) return a.v <= b.v end,
  __concat = function(a, b)
    if type(a) == "table" then a = "<obj>" end
    if type(b) == "table" then b = "<obj>" end
    return a .. b
  end,
  __len = function(a) return a.v end,
}
local MT2 = { __index = { a = 1, b = 2, c = 3 }, __eq = MT.__eq, __lt = MT.__lt, __le = MT.__le, __add = MT.__add, __len = MT.__len, __concat = MT.__concat, __call = MT.__call }
local function obj(v, mt) return setmetatable({ v = v }, mt) end
local function clean(t)
  local r = {}
  for i = 1, math.min(#t, 20) do
    local v = t[i]
    if v ~= v then v = 0 end
    r[i] = v + 0
  end
  return r
end
