local pcall, print, error, byte, format, gsub = pcall, print, error, string.byte, string.format, string.gsub
local function esc(s)
  return (gsub(s, ".", function(c)
    local b = byte(c)
    if b < 32 or b > 126 or b == 34 or b == 92 then return format("\\%03d", b) end
  end))
end
local function case(n, label, f)
  local ok, loaded, message = pcall(f)
  if ok and loaded == "ran" then
    print(n .. "\t" .. label .. "\tran " .. message)
  elseif ok and loaded then
    print(n .. "\t" .. label .. "\tok")
  else
    if not ok then message = loaded end
    print(n .. "\t" .. label .. "\terror: \1" .. esc(message) .. "\2")
  end
end
local function wide(start, item, n, between, close)
  local parts = {}
  for i = 1, n do parts[i] = string.gsub(item, "~", i) end
  return start .. table.concat(parts, between) .. close
end
local function run(f, why)
  if not f then return f, why end
  local a, b = f()
  return "ran", format("%.17g %s", a, b == nil and "" or format("%.17g", b))
end
