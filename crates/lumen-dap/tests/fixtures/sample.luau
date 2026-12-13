local function add(a, b)
  local s = a + b
  return s
end

local total = 0
for i = 1, 3 do
  total = add(total, i)
end
print("total", total)
