-- crosstest-stress: depths=1,8,50,95,96,97,98,100,120,128,200,500,1000 iters=5
local g = 1
local hot, hot2, hotInt, hotInt2, isEven, isOdd, cold, coldTernary
function hot(x) if x > 0 and x % 2 == 0 then return true end return x > 10 and hot2(x - 1) end
function hot2(x) return x % 3 == 0 or x % 5 == 0 end
function hotInt(x, y) if y > 0 then return hotInt2(x + y) end return x - 1 end
function hotInt2(x) return x % 97 end
function isEven(n) return n == 0 or isOdd(n - 1) end
function isOdd(n) return n ~= 0 and isEven(n - 1) end
function cold(n, acc)
  if n == 0 then
    local s = 0
    for i = 0, 49 do s = s + (if hot(i) then 1 else 0) + hotInt(i, i % 4) end
    return s + acc
  end
  local r = cold(n - 1, acc + (if hot(n) then 1 else 0))
  g = (g * 31 + r) % 1000003
  return r
end
function coldTernary(n)
  if n <= 0 then return hotInt(n, 1) end
  if n % 2 == 1 then return coldTernary(n - 1) end
  return hotInt(coldTernary(n - 2), 1)
end
for i = 0, 1999 do hot(i) hotInt(i, i % 2) end
for i = 0, __ITERS__ - 1 do
  local r = {cold(__N__, 0), tostring(isEven(__N__)), tostring(isOdd(__N__)), tostring(isEven(__N__ + 1)), coldTernary(__N__), g}
  if i == 0 or i == __ITERS__ - 1 then print(table.concat(r, " ")) end
end
