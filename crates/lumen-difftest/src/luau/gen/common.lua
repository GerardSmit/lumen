--@ builder
local parts = {}
for i = 1, $n do
  parts[#parts + 1] = string.format("%d:%s", i, $s)
  $$
end
local joined = table.concat(parts, ";")
show(joined, #joined, string.len(joined), joined:sub(-7), joined:upper():lower() == joined:lower())
--@ serialiser
local function ser(v, depth)
  local t = type(v)
  if t == "string" then return string.format("%q", v) end
  if t ~= "table" then return fmt(v, 0) end
  if depth > 3 then return "..." end
  if #v > 0 then
    local out = {}
    for i, x in ipairs(v) do out[i] = ser(x, depth + 1) end
    return "[" .. table.concat(out, ",") .. "]"
  end
  local keys = {}
  for k in next, v do keys[#keys + 1] = k end
  table.sort(keys)
  local out = {}
  for _, k in ipairs(keys) do out[#out + 1] = k .. ":" .. ser(v[k], depth + 1) end
  return "{" .. table.concat(out, ",") .. "}"
end
show(ser({name = $s, list = {$a, $b, {$c, {}}}, flag = $q, nested = {deep = {deeper = {deepest = {1}}}}}, 0))
--@ tokenizer
local text = "x = " .. $s .. " + 42 * (y - 3.5) -- tail 0x1F \"q\"  "
local pos, tokens = 1, {}
while pos <= #text do
  local a, b, word = string.find(text, "^([%a_][%w_]*)", pos)
  if a then
    tokens[#tokens + 1] = "name:" .. word
  else
    a, b = string.find(text, "^%d+%.?%d*", pos)
    if a then
      tokens[#tokens + 1] = "num:" .. string.sub(text, a, b)
    else
      a, b = string.find(text, "^%s+", pos)
      if not a then
        a, b = pos, pos
        tokens[#tokens + 1] = "op:" .. text:sub(pos, pos)
      end
    end
  end
  pos = b + 1
end
show(#tokens, table.concat(tokens, " "))
for word, after in string.gmatch(text, "(%a+)(%A?)") do show(word, after) end
show(string.find(text, "(%d+)(%.?)", 3), string.match(text, "()(%a+)()", 2))
--@ queue
local Queue = {}
Queue.__index = Queue
function Queue.new() return setmetatable({first = 1, last = 0, items = {}}, Queue) end
function Queue:push(v) self.last = self.last + 1 self.items[self.last] = v return self end
function Queue:pop()
  if self.first > self.last then return nil end
  local v = self.items[self.first]
  self.items[self.first] = nil
  self.first = self.first + 1
  return v
end
local q = Queue.new():push($a):push($b):push($c)
for i = 1, $n do
  local v = q:pop()
  if v == nil then break end
  if i < $m then q:push(v + i):push($x) end
  $$
  show(i, v, q.last - q.first + 1)
end
--@ stack
local stack = {n = 0}
function stack.push(...)
  for i = 1, select("#", ...) do
    stack.n = stack.n + 1
    stack[stack.n] = (select(i, ...))
  end
end
function stack.pop(k)
  if stack.n == 0 or k == 0 then return end
  local v = stack[stack.n]
  stack[stack.n] = nil
  stack.n = stack.n - 1
  return v, stack.pop((k or 1) - 1)
end
stack.push($a, $b, $c)
stack.push($x, "s")
show(stack.pop($n))
show(select("#", stack.pop(2)), stack.n)
--@ linked
local head = nil
for i = 1, $n do head = {value = i * $a, next = head} end
local function reverse(node)
  local prev = nil
  while node do node.next, prev, node = prev, node, node.next end
  return prev
end
head = reverse(head)
local node, total = head, 0
while node ~= nil do
  total = total + node.value
  show(node.value)
  node = node.next
  $$
end
show(total)
--@ tree
local function insert(t, k)
  if t == nil then return {key = k, count = 1} end
  if k < t.key then t.left = insert(t.left, k)
  elseif k > t.key then t.right = insert(t.right, k)
  else t.count = t.count + 1 end
  return t
end
local root
local seed = $n
for i = 1, 4 * $m do
  seed = (seed * 75 + 74) % 65537
  root = insert(root, seed % 23)
end
local function walk(t, visit, depth)
  if not t then return depth end
  local l = walk(t.left, visit, depth + 1)
  visit(t.key, t.count, depth)
  return math.max(l, walk(t.right, visit, depth + 1))
end
local seen = {}
show(walk(root, function(k, c, d) seen[#seen + 1] = k .. "x" .. c .. "@" .. d end, 0))
show(table.concat(seen, " "))
--@ heap
local heap = {}
local function push(v)
  local i = #heap + 1
  heap[i] = v
  while i > 1 do
    local p = math.floor(i / 2)
    if heap[p] <= heap[i] then break end
    heap[p], heap[i] = heap[i], heap[p]
    i = p
  end
end
local function pop()
  local top, last = heap[1], table.remove(heap)
  if #heap > 0 then
    heap[1] = last
    local i = 1
    while true do
      local l, r, s = 2 * i, 2 * i + 1, i
      if l <= #heap and heap[l] < heap[s] then s = l end
      if r <= #heap and heap[r] < heap[s] then s = r end
      if s == i then break end
      heap[i], heap[s] = heap[s], heap[i]
      i = s
    end
  end
  return top
end
for i = 1, 3 * $n do push((i * $m * 7) % 31) end
push(int($x, 50))
local out = {}
while #heap > 0 do out[#out + 1] = pop() end
show(table.concat(out, ","))
--@ memoize
local calls = 0
local function memo(f)
  local cache = setmetatable({}, {__index = function(t, k)
    calls = calls + 1
    local v = f(k)
    rawset(t, k, v)
    return v
  end})
  return function(k) return cache[k] end, cache
end
local fib
fib = memo(function(k) if k < 2 then return k end return fib(k - 1) + fib(k - 2) end)
show(fib(20 + $n), fib(10), calls)
local sq, cache = memo(function(k) return k * k + $a end)
show(sq($m), sq($m), sq(3), calls, rawget(cache, 3), rawget(cache, 99))
--@ matrix
local function mat(r, c, f)
  local m = {}
  for i = 1, r do
    m[i] = {}
    for j = 1, c do m[i][j] = f(i, j) end
  end
  return m
end
local function mul(a, b)
  return mat(#a, #b[1], function(i, j)
    local s = 0
    for k = 1, #b do s = s + a[i][k] * b[k][j] end
    return s
  end)
end
local a = mat($n, $m, function(i, j) return (i - j) * $a end)
local b = mat($m, $n, function(i, j) return i * j % 5 + 0.5 end)
for _, row in ipairs(mul(a, b)) do show(table.unpack(row)) end
--@ sieve
local limit = 50 * $n
local composite, primes = {}, {}
for i = 2, limit do
  if not composite[i] then
    primes[#primes + 1] = i
    for j = i * i, limit, i do composite[j] = true end
  end
end
show(#primes, primes[#primes], table.concat(primes, " ", 1, math.min(#primes, 12)))
--@ permutations
local function permgen(a, n)
  n = n or #a
  if n <= 1 then
    coroutine.yield(a)
  else
    for i = 1, n do
      a[n], a[i] = a[i], a[n]
      permgen(a, n - 1)
      a[n], a[i] = a[i], a[n]
    end
  end
end
local function permutations(a)
  return coroutine.wrap(function() permgen(a) end)
end
local count = 0
for p in permutations({1, 2, 3, $a}) do
  count = count + 1
  if count % $n == 1 then show(count, table.unpack(p)) end
  $$
end
show(count)
--@ classes
local Base = {} Base.__index = Base
function Base.new(name, v) return setmetatable({name = name, v = v}, Base) end
function Base:describe() return "base " .. self.name .. " " .. self:area() end
function Base:area() return self.v end
Base.__tostring = function(s) return s:describe() end
local Mid = setmetatable({}, {__index = Base}) Mid.__index = Mid Mid.__tostring = Base.__tostring
function Mid.new(name, v) local o = Base.new(name, v) return setmetatable(o, Mid) end
function Mid:area() return Base.area(self) * 2 end
local Leaf = setmetatable({}, {__index = Mid}) Leaf.__index = Leaf Leaf.__tostring = Base.__tostring
function Leaf.new(name, v) local o = Mid.new(name, v) return setmetatable(o, Leaf) end
function Leaf:describe() return "leaf<" .. Mid.describe(self) .. ">" end
for _, o in ipairs({Base.new($s, $a), Mid.new($s, $b), Leaf.new($s, $c)}) do
  show(o:describe(), tostring(o), o.area(o), getmetatable(o) == Leaf, o.missing)
  $$
end
--@ events
local Bus = {handlers = {}}
function Bus.on(name, fn)
  local list = Bus.handlers[name] or {}
  list[#list + 1] = fn
  Bus.handlers[name] = list
end
function Bus.emit(name, ...)
  local list = Bus.handlers[name]
  if not list then return 0, "none" end
  for i = 1, #list do
    local ok, e = pcall(list[i], ...)
    if not ok then say(e) end
  end
  return #list, ...
end
local total = 0
Bus.on("add", function(a, b) total = total + num(a) + num(b) end)
Bus.on("add", function(...) show("add got", select("#", ...), ...) end)
Bus.on("fail", function(v) error("E:fail " .. tostring(v)) end)
Bus.on("fail", function(v) total = total - 1 end)
show(Bus.emit("add", $a, $b))
show(Bus.emit("add", $x))
show(Bus.emit("fail", $n), total)
show(Bus.emit("nothing", $c))
--@ words
local text = "the quick fox " .. $s .. " the lazy dog; The end, the END. quick!"
local freq, order = {}, {}
for w in text:gmatch("%a+") do
  local l = w:lower()
  if not freq[l] then freq[l] = 0 order[#order + 1] = l end
  freq[l] = freq[l] + 1
end
table.sort(order, function(a, b)
  if freq[a] ~= freq[b] then return freq[a] > freq[b] end
  return a < b
end)
for i = 1, math.min(#order, $n) do show(order[i], freq[order[i]]) end
--@ records
local records = {}
for i = 1, 2 * $n do
  records[i] = {name = string.char(97 + (i * $m) % 26) .. i, score = (i * 37 + $m) % 11, id = i}
end
table.sort(records, function(a, b)
  if a.score ~= b.score then return a.score > b.score end
  return a.id < b.id
end)
for _, r in ipairs(records) do show(r.name, r.score) end
local nums = clean({$a, $b, $c, $x, $a, $b, 3, 1, 2})
table.sort(nums)
show(table.unpack(nums))
table.sort(nums, function(a, b) return a > b end)
show(table.concat(nums, "|"))
local strs = {"b", "a", $s, "B", "10", "9", ""}
table.sort(strs)
show(table.concat(strs, ","))
--@ reversal
local s = "stressed " .. $s .. " parts"
local r = {}
for i = #s, 1, -1 do r[#r + 1] = s:sub(i, i) end
show(table.concat(r), s:reverse(), table.concat(r) == string.reverse(s))
local rev = s:gsub("(%S+)", function(w) return w:reverse() end)
show(rev)
show(s:gsub("%S+", "<%0>"))
show((s:gsub("(%a)(%a*)", function(h, t) return h:upper() .. t end)))
show(s:byte(1, -1))
show(string.char(s:byte(-5, -1)))
--@ bases
local digits = "0123456789abcdefghijklmnopqrstuvwxyz"
local function to(n, base)
  if n == 0 then return "0" end
  local out, neg = {}, n < 0
  n = math.abs(n)
  while n > 0 do
    local d = n % base
    table.insert(out, 1, digits:sub(d + 1, d + 1))
    n = math.floor(n / base)
  end
  return (neg and "-" or "") .. table.concat(out)
end
for _, base in ipairs({2, 8, 16, 36, $n}) do
  local v = int($x, 100000) * $m
  local text = to(v, base)
  show(v, base, text, tonumber(text, base), tonumber(text:upper(), base))
end
--@ lcs
local function lcs(a, b)
  local rows = {}
  for i = 0, #a do
    rows[i] = {[0] = 0}
    for j = 1, #b do
      if i == 0 then
        rows[i][j] = 0
      elseif a:byte(i) == b:byte(j) then
        rows[i][j] = rows[i - 1][j - 1] + 1
      else
        rows[i][j] = math.max(rows[i - 1][j], rows[i][j - 1])
      end
    end
  end
  local out, i, j = {}, #a, #b
  while i > 0 and j > 0 do
    if a:sub(i, i) == b:sub(j, j) then
      table.insert(out, 1, a:sub(i, i))
      i, j = i - 1, j - 1
    elseif rows[i - 1][j] >= rows[i][j - 1] then
      i = i - 1
    else
      j = j - 1
    end
  end
  return rows[#a][#b], table.concat(out)
end
show(lcs("kitten sitting " .. $s, "sunday saturday " .. $t))
--@ machine
local state, log = "idle", {}
local transitions = {
  idle = {start = "run", quit = "done"},
  run = {pause = "wait", stop = "idle", quit = "done"},
  wait = {start = "run", stop = "idle"},
  done = {},
}
local inputs = {"start", "pause", "start", "stop", "bogus", "start", "quit", "start"}
for i = 1, #inputs + $n do
  local input = inputs[(i * $m) % #inputs + 1]
  local nxt = transitions[state][input]
  if nxt then state = nxt end
  log[#log + 1] = state:sub(1, 1)
  if state == "done" then break end
  $$
end
show(state, table.concat(log))
--@ menu
local menu = {{"File", "open", "F"}, {"Edit", "copy", "e"}, {"Help", "help", "F1"}, {"View", "zoom", $s}}
local keys = {f = "mod+f", e = "mod+e", v = "mod+v", a = "mod+a"}
local chord = {}
for _, entry in ipairs(menu) do
  if #entry[3] == 1 then chord[keys[string.lower(entry[3])] or entry[3]] = entry[2] end
end
show(chord)
--@ varargs
local function pack(...) return {n = select("#", ...), ...} end
local function count(...) return select("#", ...) end
local function fwd(f, ...) return f(...) end
local function fwd2(f, a, ...) return f(..., a) end
local function fwd3(f, ...) local x, y = ... return f((...), x, y, ...) end
local function fwd4(...) local t = {...} return count(...), count((...)), count(..., 1), count(1, ...), #t end
show(count(), count(nil), count(nil, nil), count($a, nil))
show(fwd(count, 1, nil, 3, nil))
show(fwd2(pack, $a, $b, $c))
show(fwd3(pack, $a))
show(fwd3(count))
show(fwd4($a, $b, $c))
show(fwd4())
local p = pack(fwd(pack, $a, nil, $b))
show(p.n, p[1].n)
show(select(-1, 1, 2, $a), select(-2, $b, $c))
show(select($n, 1, 2, 3, 4, 5, 6, 7, 8, 9))
show(trap(pcall(select, 0, 1)))
show(trap(pcall(select, -5, 1)))
local a, b, c = fwd(function(...) return ... end, $x)
show(a, b, c)
local function long(a, b, c, d, e, f, g, h, i, j, k, l, m, n, o, p, q, r, s, t, u, v, w, x, y, z, aa, bb, cc, dd) return a, z, dd, q end
show(long(1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, $a, 18, 19, 20, 21, 22, 23, 24, 25, $b, 27, 28, 29))
show(long(long(long(1, 2, 3))))
--@ adjust
local function three() return $a, $b, $c end
local function none() end
local function holes() return nil, 2, nil end
show(three())
show((three()))
show(three(), 10)
show(10, three())
show(three(), three())
show(select("#", none()), select("#", (none())), select("#", holes()), select("#", (holes())))
show(#{three()}, #{three(), 1}, #{1, three()}, #{(three())})
local t = {three(), x = three(), (three()), [select("#", three())] = three()}
show(t[1], t[2], t.x, t[3])
local a, b, c, d, e = 1, three()
show(a, b, c, d, e)
local f, g = three()
show(f, g)
local h, i, j = three(), 7
show(h, i, j)
local k, l, m = none()
show(k, l, m)
local n = {table.unpack({three()}, 1, 3)}
show(#n)
local function ret() return 0, three() end
local function ret2() return three(), 0 end
show(ret())
show(ret2())
local p = table.pack(holes())
show(p.n, p[1], p[2], p[3])
for x, y, z in next, {three()} do show(x, y, z) break end
local function gen() return next, {$a}, nil end
for x, y in gen() do show(x, y) end
--@ generators
local function range(a, b) return coroutine.wrap(function() for i = a, b do coroutine.yield(i) end return nil end) end
local function map(f, g) return coroutine.wrap(function() for v in g do coroutine.yield(f(v)) end end) end
local function filter(p, g) return coroutine.wrap(function() for v in g do if p(v) then coroutine.yield(v) end end end) end
local function take(n, g) return coroutine.wrap(function() for i = 1, n do local v = g() if v == nil then return end coroutine.yield(v) end end) end
local pipe = take($n, filter(function(v) return v % 2 == 1 end, map(function(v) return v * $m + 1 end, range(1, 30))))
for v in pipe do
  show(v)
  $$
end
show(trap(pcall(pipe)))
show(trap(pcall(pipe)))
local function walk(n) return coroutine.wrap(function() if n > 0 then for v in walk(n - 1) do coroutine.yield(v) end coroutine.yield(n) for v in walk(n - 1) do coroutine.yield(v) end end end) end
local out = {}
for v in walk(int($a, 4)) do out[#out + 1] = v end
show(table.concat(out))
--@ protocol
local co
co = coroutine.create(function(a, ...)
  show("in", coroutine.status(co), a, select("#", ...), ...)
  local b, c = coroutine.yield(a, $a)
  show("got", b, c)
  local r = {coroutine.yield()}
  show(#r, r[1], r[2])
  show(trap(coroutine.resume(co)))
  local function deep(n) if n == 0 then return coroutine.yield("deep") end return (deep(n - 1)) end
  show(deep($n))
  return "end", ...
end)
show(coroutine.status(co), type(co))
for i = 1, 6 do
  show(i, trap(coroutine.resume(co, i, $x, nil)))
  show(coroutine.status(co))
  $$
end
local main, ismain = coroutine.running()
show(type(main), ismain)
local w = coroutine.wrap(function() local x, y = coroutine.running() return type(x), y end)
show(w())
show(trap(pcall(w)))
local bad = coroutine.wrap(function(a) coroutine.yield(a) error("E:wrapped " .. a) end)
show(bad($n))
show(trap(pcall(bad)))
show(trap(pcall(bad)))
local tbl = coroutine.create(function() error({code = $a}) end)
show(trap(coroutine.resume(tbl)))
show(coroutine.status(tbl))
show(trap(coroutine.resume(tbl)))
local outer = coroutine.create(function()
  local me = coroutine.running()
  local inner = coroutine.create(function() show(coroutine.status(me)) show(trap(coroutine.resume(me))) coroutine.yield(1) return 2 end)
  show(coroutine.resume(inner))
  coroutine.yield(coroutine.status(inner))
  show(coroutine.resume(inner))
  return coroutine.status(inner)
end)
show(trap(coroutine.resume(outer)))
show(trap(coroutine.resume(outer)))
show(trap(coroutine.resume(outer)))
show(trap(pcall(coroutine.create, 1)))
--@ yields
local co = coroutine.wrap(function(x)
  local ok, v = pcall(function()
    local y = coroutine.yield(x)
    local ok2, v2 = pcall(function() local z = coroutine.yield(y + 1) error("E:inner " .. z) end)
    say(v2)
    coroutine.yield(ok2)
    return y
  end)
  show(ok, v)
  local iter = function(_, i) i = (i or 0) + 1 if i <= $n then coroutine.yield("in iterator", i) return i end end
  for i in iter do
    coroutine.yield("in body", i)
    $$
  end
  show(pcall(coroutine.yield, "pcall yield"))
  show(xpcall(function() coroutine.yield("xpcall yield") error("E:after") end, function(m) say(m) return "handled" end))
  return "done"
end)
for i = 1, 25 do
  local r = {trap(pcall(co, i))}
  show(table.unpack(r))
  if not r[1] or r[2] == "done" then break end
end
--@ boundaries
local function probe(name, f)
  local co = coroutine.create(f)
  for i = 1, 6 do
    local r = {coroutine.resume(co, i)}
    if r[1] then show(name, table.unpack(r)) else say(r[2]) end
    if coroutine.status(co) == "dead" then break end
  end
end
local mt = {
  __add = function() return coroutine.yield("add") end,
  __eq = function() coroutine.yield("eq") return true end,
  __lt = function() coroutine.yield("lt") return false end,
  __le = function() coroutine.yield("le") return true end,
  __index = function(_, k) coroutine.yield("index") return k end,
  __newindex = function(t, k, v) coroutine.yield("newindex") rawset(t, k, v) end,
  __call = function(_, a) coroutine.yield("call") return a end,
  __concat = function() coroutine.yield("concat") return "c" end,
  __len = function() coroutine.yield("len") return $n end,
  __unm = function() coroutine.yield("unm") return 0 end,
}
local a, b = setmetatable({}, mt), setmetatable({}, mt)
probe("add", function() return a + 1 end)
probe("eq", function() return a == b end)
probe("lt", function() return a < b end)
probe("le", function() return a <= b end)
probe("index", function() return a.zz end)
probe("newindex", function() a.yy = 1 return rawget(a, "yy") end)
probe("call", function() return a($a) end)
probe("concat", function() return a .. "x" end)
probe("len", function() return #a end)
probe("unm", function() return -a end)
probe("sort", function() local t = {3, 2, 1} table.sort(t, function(x, y) coroutine.yield("cmp") return x < y end) return t[1] end)
probe("gsub", function() return (string.gsub("ab", ".", function(c) coroutine.yield(c) return c end)) end)
probe("tostring", function() return tostring(setmetatable({}, {__tostring = function() coroutine.yield("ts") return "x" end})) end)
