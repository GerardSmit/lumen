local type_, select_, pcall_, tostring_, print_ = type, select, pcall, tostring, print
local next_, rawget_, setmetatable_ = next, rawget, setmetatable
local format, byte, gsub, sub, match = string.format, string.byte, string.gsub, string.sub, string.match
local concat, sort, unpack_ = table.concat, table.sort, table.unpack
local buffer_tostring = buffer and buffer.tostring

local function esc(s)
  return (gsub(s, ".", function(c)
    local b = byte(c)
    if b < 32 or b > 126 or b == 34 or b == 92 then return format("\\%03d", b) end
  end))
end
local function num(n)
  if n ~= n then return "nan" end
  if n == 0 then
    if 1 / n < 0 then return "-0" end
    return "0"
  end
  if n == 1 / 0 then return "inf" end
  if n == -1 / 0 then return "-inf" end
  return format("%.17g", n)
end
local MSG = {}
local function render(v, depth, seen)
  local t = type_(v)
  if t == "number" then return "number " .. num(v) end
  if t == "string" then return 'string "' .. esc(v) .. '"' end
  if t == "nil" or t == "boolean" then return tostring_(v) end
  if t == "vector" then return "vector " .. num(v.x) .. " " .. num(v.y) .. " " .. num(v.z) end
  if t == "buffer" then return 'buffer "' .. esc(buffer_tostring(v)) .. '"' end
  if t ~= "table" then return t end
  local message = rawget_(v, MSG)
  if message then return "\1" .. esc(message) .. "\2" end
  if seen[v] then return "cycle" end
  if depth >= 3 then return "{...}" end
  seen[v] = true
  local parts, n, k, x = {}, 0, nil, nil
  while true do
    k, x = next_(v, k)
    if k == nil then break end
    n = n + 1
    -- Lua and Luau keep the sign of a zero key; it finds the same field.
    if k == 0 then k = 0 end
    parts[n] = render(k, depth + 1, seen) .. " = " .. render(x, depth + 1, seen)
  end
  seen[v] = nil
  sort(parts)
  return "{" .. concat(parts, "; ") .. "}"
end
local function failure(e)
  if type_(e) ~= "string" then return "error: " .. render(e, 0, {}) end
  local own = match(e, "^.-:%d+: (P:.*)$")
  if own then
    if STRIP then e = own end
    return "error: " .. esc(e)
  end
  if sub(e, 1, 2) == "P:" then return "error: " .. esc(e) end
  return "error: \1" .. esc(e) .. "\2"
end
local function outcome(ok, ...)
  if not ok then return failure((...)) end
  local n = select_("#", ...)
  local parts = {}
  for i = 1, n do parts[i] = render((select_(i, ...)), 0, {}) end
  local s = n .. ": " .. concat(parts, ", ")
  if #s > 3000 then s = sub(s, 1, 3000) .. " ... of " .. #s end
  return s
end
local function case(n, label, f)
  print_(n .. "\t" .. label .. "\t" .. outcome(pcall_(f)))
end

-- error messages that come back as values are marked like raised ones
local function mk(ok, ...)
  if ok == false then
    local e = ...
    if type_(e) == "string" then
      local own = match(e, "^.-:%d+: (P:.*)$")
      if own then
        if STRIP then e = own end
      elseif sub(e, 1, 2) ~= "P:" then
        e = { [MSG] = e }
      end
      return ok, e
    end
  end
  return ok, ...
end
local function marked(e)
  local _, m = mk(false, e)
  return m
end
local function approx(digits, ...)
  local n = select_("#", ...)
  local r = { ... }
  for i = 1, n do
    local v = r[i]
    if type_(v) == "number" then
      if v ~= v then r[i] = "nan" else r[i] = format(digits, v) end
    elseif type_(v) == "vector" then
      r[i] = format(digits, v.x) .. " " .. format(digits, v.y) .. " " .. format(digits, v.z)
    end
  end
  return unpack_(r, 1, n)
end
local function g13(...) return approx("%.13g", ...) end
local function g6(...) return approx("%.6g", ...) end

local function desc(x)
  local t = type_(x)
  if t == "number" then return num(x) end
  if t == "string" then return "'" .. x .. "'" end
  if t == "table" and rawget_(x, "v") then return "obj " .. desc(rawget_(x, "v")) end
  return t
end
local function value(x)
  if type_(x) == "table" then return rawget_(x, "v") end
  return x
end
local handlers = {
  __unm = function(a) return "unm " .. desc(a) end,
  __concat = function(a, b) return "concat " .. desc(a) .. " " .. desc(b) end,
  __len = function(a) return "len " .. desc(a) end,
  __eq = function(a, b) return value(a) == value(b) end,
  __lt = function(a, b) return value(a) < value(b) end,
  __le = function(a, b) return value(a) <= value(b) end,
  __index = function(t, k) return "index " .. desc(k) end,
  __newindex = function(t, k, v) rawset(t, k, "new " .. desc(v)) end,
  __call = function(self, ...) return "call", desc(self), select_("#", ...), ... end,
  __tostring = function(a) return "T(" .. desc(a) .. ")" end,
  __metatable = "locked",
}
for _, name in next, { "add", "sub", "mul", "div", "mod", "pow", "idiv" } do
  handlers["__" .. name] = function(a, b) return name .. " " .. desc(a) .. " " .. desc(b), "extra" end
end
local metas, all = {}, {}
for event, handler in next, handlers do
  metas[sub(event, 3)] = { [event] = handler }
  if event ~= "__metatable" then all[event] = handler end
end
metas.all = all
local function O(v, event) return setmetatable_({ v = v }, metas[event]) end

local function logged(t, log)
  return setmetatable_(t, {
    __index = function(_, k) log[#log + 1] = "get " .. desc(k) return 9 end,
    __newindex = function(s, k, v) log[#log + 1] = "set " .. desc(k) rawset(s, k, v) end,
    __len = function() return 2 end,
  })
end
local function sortkey(x)
  if type_(x) == "table" then return "table" end
  return type_(x) .. tostring_(x)
end
local every_byte = {}
for i = 0, 255 do every_byte[i + 1] = string.char(i) end
local ALL = concat(every_byte)
