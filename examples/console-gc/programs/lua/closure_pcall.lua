local function derive(n)
  local s = 1
  for i = 1, n do s = (s * 5 + i) % 13 end
  return s
end

local function counter(start)
  local n = start
  return function(step)
    n = n + (step or 1)
    return n
  end
end

local obj = { count = counter(derive(3)) }
print(obj.count(), obj.count(2), obj.count(derive(2)))

local function risky(v)
  if v % 2 == 0 then error({ code = v }) end
  return v, v * 2
end

local first = derive(2)
for i = first, first + 3 do
  local ok, a, b = pcall(risky, i)
  if ok then print("ok", a, b) else print("err", type(a), a.code) end
end

local ok, message = pcall(error, "boom", 0)
print(ok, message)

obj.count = function(...) return select("#", ...), ... end
print(obj.count())
print(obj.count(1, nil))
print(obj.count(derive(1), derive(2), nil))
print((obj.count(7, 8, 9)))
