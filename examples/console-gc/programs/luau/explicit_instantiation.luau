local function derive(n: number): number
  local s = 1
  for i = 1, n do s = (s * 3 + i) % 7 end
  return s
end

local function identity<T>(x: T): T
  return x
end

local function pair<T>(x: T): (T, T)
  return x, x
end

local function pack<T...>(...: T...): T...
  return ...
end

local t = { base = derive(4) }

function t:scale<T>(x: number): number
  return x * self.base
end

function t:forward<T...>(...: T...): T...
  return ...
end

print(identity<<number>>(derive(3)), t:scale(derive(2)))
local a, b = pair<<number>>(derive(5))
print(a, b)
print(select("#", pack<<(number, number, nil)>>(derive(1), derive(2), nil)))
print(pack<<(string, number)>>("a", derive(3)))

local u = { base = derive(6) }
u.scale = t.scale
u.forward = t.forward
print(u:scale(derive(2)), t:scale(derive(2)))
print(select("#", u:forward<<(number, nil)>>(derive(2), nil)))
print(u:forward<<(number, number, number)>>(derive(1), derive(2), derive(3)))
