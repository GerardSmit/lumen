//! The coroutine library, its limits, and coroutines made after others ended, against what real Luau
//! prints.

mod common;
#[path = "common/modes.rs"]
mod modes;

use modes::{each_mode, plain};

#[track_caller]
fn luau(source: &str, want: &str) {
    each_mode(source, want, plain);
}

#[test]
fn basics() {
    luau(
        r##"local function show(...) local t = {...} for i = 1, select("#", ...) do t[i] = (tostring(t[i]):gsub("0x%x+", "PTR")) end p(select("#", ...), table.concat(t, " ")) end
local co = coroutine.create(function(...) show("in", ...) local a, b = coroutine.yield(1, nil, 3, nil) show(a, b) show(coroutine.yield()) error("boom") end)
show(coroutine.resume(co, 1, nil)) show(coroutine.status(co))
local ok, e = coroutine.resume(co, "x") show(ok, e)
ok, e = coroutine.resume(co) show(ok, short(e)) show(coroutine.status(co))
ok, e = coroutine.resume(co) show(ok, short(e)) show(coroutine.status(co))
show(coroutine.resume(co))
ok, e = coroutine.close(co) show(ok, short(e)) show(coroutine.close(co))
local w = coroutine.wrap(function(a) while true do a = coroutine.yield(a, a) end end) show(w(1)) show(w()) show(w(nil))
show(coroutine.resume(coroutine.create(function(...) return ... end)))
show(coroutine.resume(coroutine.create(function(...) return ... end), 1, 2, nil))
show(coroutine.resume(coroutine.create(print)))
show(coroutine.resume(coroutine.create(coroutine.yield), 1, 2))
local many = {} for i = 1, 500 do many[i] = i end
local m = coroutine.wrap(function(...) local n = select("#", ...) while true do n = select("#", coroutine.yield(n, table.unpack(many))) end end)
show(select("#", m(table.unpack(many)))) show((m(table.unpack(many)))) show((m())) show((m(nil, nil)))"##,
        r#"3 in 1 nil
5 true 1 nil 3 nil
1 suspended
2 x nil
2 true nil
0 
2 false 5: boom
1 dead
2 false cannot resume dead coroutine
1 dead
2 false cannot resume dead coroutine
2 false 5: boom
1 true
2 1 1
2 nil nil
2 nil nil
1 true
4 true 1 2 nil
1 true
3 true 1 2
1 501
1 500
1 0
1 2"#,
    );
}

#[test]
fn errors() {
    luau(
        r##"local function show(...) local t = {...} for i = 1, select("#", ...) do t[i] = (tostring(t[i]):gsub("0x%x+", "PTR")) end p(select("#", ...), table.concat(t, " ")) end
local function err(...) local ok, e = pcall(...) show(ok, short(e)) end
err(coroutine.wrap(function() error({}) end))
err(coroutine.wrap(function() error("s") end))
err(coroutine.wrap(function() local x = nil + 1 end))
err(coroutine.resume) err(coroutine.resume, 1) err(coroutine.close) err(coroutine.wrap) err(coroutine.create, 1) err(coroutine.status, nil)
local dead = coroutine.wrap(function() end) dead() err(dead)
local c2
c2 = coroutine.create(function()
  show(coroutine.resume(c2)) show(coroutine.status(c2)) show(coroutine.isyieldable()) show(coroutine.running() == c2)
  err(coroutine.close, c2)
  return coroutine.resume(coroutine.create(function() show(coroutine.status(c2)) coroutine.yield(5) end))
end)
show(coroutine.resume(c2))
show(coroutine.isyieldable()) show(coroutine.running())
local c3 = coroutine.create(function() coroutine.yield() end)
coroutine.resume(c3) show(coroutine.close(c3)) show(coroutine.status(c3)) show(coroutine.resume(c3))
local c4 = coroutine.create(function() end) show(coroutine.close(c4)) show(coroutine.status(c4))
show(coroutine.resume(coroutine.create(function() local t = setmetatable({}, {__index = function() coroutine.yield(1) end}) return t.x end)))
local ok, a, b = coroutine.resume(coroutine.create(function() return pcall(function() coroutine.yield(1) error("late") end) end))
show(ok, a, b)
local c5 = coroutine.create(function() return pcall(function() coroutine.yield(1) error("late") end) end)
coroutine.resume(c5)
ok, a, b = coroutine.resume(c5) show(ok, a, short(b))"##,
        r#"2 false  PTR
2 false 7: s
2 false 8: attempt to perform arithmetic (add) on nil and number
2 false missing argument #1 to 'resume' (thread expected)
2 false invalid argument #1 to 'resume' (thread expected, got number)
2 false missing argument #1 to 'close' (thread expected)
2 false missing argument #1 to 'wrap' (function expected)
2 false invalid argument #1 to 'create' (function expected, got number)
2 false invalid argument #1 to 'status' (thread expected, got nil)
2 false cannot resume dead coroutine
2 false cannot resume running coroutine
1 running
1 true
1 true
2 false cannot close running coroutine
1 normal
3 true true 5
1 true
1 thread: PTR
1 true
1 dead
2 false cannot resume dead coroutine
1 true
1 dead
2 false attempt to yield across metamethod/C-call boundary
3 true 1 nil
3 true false 25: late"#,
    );
}

#[test]
fn nesting() {
    luau(
        r#"local function rec(n) if n == 0 then coroutine.yield("deep") return 0 end return 1 + rec(n - 1) end
local c = coroutine.create(rec)
p(coroutine.resume(c, 150))
p(coroutine.resume(c))
local function nest(n) if n == 0 then return "bottom" end local ok, r = coroutine.resume(coroutine.create(nest), n - 1) return r end
p(nest(150))
p(short(nest(250)))
p(nest(150))
for i = 1, 3 do
  local s = 0
  for v, x in coroutine.wrap(function() for j = 1, 5 do coroutine.yield(j, j * i) end end) do s = s + x end
  p(s)
end"#,
        r#"true deep
true 150
bottom
C stack overflow
bottom
15
30
45"#,
    );
}

#[test]
fn many() {
    luau(
        r##"local function locals200()
  local src = {}
  for i = 1, 199 do src[#src + 1] = "local v" .. i .. " = " .. i end
  src[#src + 1] = "coroutine.yield(v1 + v199) return v1 + v100 + v199"
  return assert(loadstring(table.concat(src, " ")))
end
local big = locals200()
local function deep(n) if n == 0 then coroutine.yield("bottom") return 0 end return 1 + deep(n - 1) end
local function fresh()
  local c = coroutine.create(function(...)
    local n = select("#", ...)
    local a, b, d, e, f, g
    local yieldable = coroutine.isyieldable()
    local trace = debug.traceback()
    local got = coroutine.yield(n)
    return yieldable, a == nil and b == nil and d == nil and e == nil and f == nil and g == nil, got, trace
  end)
  local r1 = { coroutine.resume(c) }
  assert(#r1 == 2 and r1[1] == true and r1[2] == 0, "first resume")
  local ok, y, clean, got, trace = coroutine.resume(c)
  assert(ok and y and clean and got == nil, "second resume")
  assert(coroutine.status(c) == "dead")
  return trace
end
local first = fresh()
local bad, errors, closed, depth, wide = 0, 0, 0, 0, 0
for i = 1, 3000 do
  local kind = i % 5
  if kind == 0 then
    local c = coroutine.create(function() local x, y, z = i, i, i error("e" .. i) end)
    local ok, e = coroutine.resume(c)
    if not ok and string.find(e, ": e" .. i .. "$") and coroutine.status(c) == "dead" then errors += 1 end
  elseif kind == 1 then
    local c = coroutine.create(function() local x, y, z = i, i, i coroutine.yield(x, y, z) end)
    coroutine.resume(c)
    if coroutine.close(c) and coroutine.status(c) == "dead" then closed += 1 end
  elseif kind == 2 then
    local c = coroutine.create(deep)
    local _, a = coroutine.resume(c, 60)
    local _, b = coroutine.resume(c)
    if a == "bottom" and b == 60 then depth += 1 end
  elseif kind == 3 then
    local c = coroutine.create(big)
    local _, a = coroutine.resume(c)
    local _, b = coroutine.resume(c)
    if a == 200 and b == 300 then wide += 1 end
  else
    local c = coroutine.create(function() return pcall(function() error("inner") end) end)
    coroutine.resume(c)
  end
  if fresh() ~= first then bad += 1 end
end
p(errors, closed, depth, wide, bad)
p((first:gsub("[^\n]-:(%d+)", "%1")))"##,
        r#"600 600 600 600 0
17
"#,
    );
}

#[test]
fn from_coroutine() {
    luau(
        r#"local outer = coroutine.create(function(rounds)
  local me = coroutine.running()
  local sum, fails = 0, 0
  for i = 1, rounds do
    local kept = i * 2
    local c = coroutine.create(function(a)
      local b = coroutine.yield(a + 1)
      if i % 7 == 0 then error("seven") end
      return b * 2, coroutine.status(me)
    end)
    local _, x = coroutine.resume(c, i)
    local ok, y, st = coroutine.resume(c, x)
    if ok then sum += y assert(st == "normal") else fails += 1 end
    assert(coroutine.status(c) == "dead" and coroutine.status(me) == "running" and coroutine.isyieldable())
    assert(kept == i * 2 and coroutine.running() == me)
    if i % 1000 == 0 then coroutine.yield(sum, fails) end
  end
  return sum, fails
end)
p(coroutine.resume(outer, 5000))
for i = 1, 5 do p(coroutine.resume(outer)) end
p(coroutine.status(outer))"#,
        r#"true 860574 142
true 3434860 285
true 7722860 428
true 13724574 571
true 21440002 714
true 21440002 714
dead"#,
    );
}

#[test]
fn limits() {
    luau(
        r##"local function vals(n) local t = {} for i = 1, n do t[i] = i end return t end
local function try(n, name, f) local ok, r = pcall(f) p(n, name, ok, ok and r or short(r)) end
for _, n in { 7990, 7996, 7997, 7998, 7999 } do
  local t = vals(n)
  try(n, "results", function() return select("#", coroutine.resume(coroutine.create(function() return unpack(t) end))) end)
  try(n, "echo", function() return select("#", coroutine.resume(coroutine.create(function(...) return ... end), unpack(t))) end)
  try(n, "wrap", function() return select("#", coroutine.wrap(function() return unpack(t) end)()) end)
  try(n, "wrap echo", function() return select("#", coroutine.wrap(function(...) return ... end)(unpack(t))) end)
  try(n, "yield", function() return select("#", coroutine.resume(coroutine.create(function() coroutine.yield(unpack(t)) end))) end)
end
p(select("#", coroutine.resume(coroutine.create(function() return 1 end))))"##,
        r#"7990 results true 7991
7990 echo true 7991
7990 wrap true 7990
7990 wrap echo true 7990
7990 yield true 7991
7996 results true 7997
7996 echo true 7997
7996 wrap true 7996
7996 wrap echo true 7996
7996 yield true 7997
7997 results true 7998
7997 echo true 7998
7997 wrap true 7997
7997 wrap echo true 7997
7997 yield true 7998
7998 results true 7999
7998 echo true 7999
7998 wrap true 7998
7998 wrap echo true 7998
7998 yield true 7999
7999 results false 8: too many results to resume
7999 echo false 9: too many results to resume
7999 wrap true 7999
7999 wrap echo true 7999
7999 yield false 12: too many results to resume
2"#,
    );
}

#[test]
fn finished_coroutines_give_their_memory_back() {
    each_mode(
        r#"local function deep(n) if n == 0 then return 0 end return 1 + deep(n - 1) end
local sum = 0
for i = 1, 20000 do
  local c = coroutine.create(function(a)
    local s = string.rep("x", 1000) .. a
    local d = deep(if a % 100 == 0 then 1000 else 10)
    coroutine.yield(#s)
    if a % 3 == 0 then error("failed") end
    return d
  end)
  assert(coroutine.resume(c, i))
  if i % 5 == 0 then
    coroutine.close(c)
  else
    local ok, d = coroutine.resume(c)
    assert(ok == (i % 3 ~= 0))
    if ok then sum += d end
  end
end
p(sum)"#,
        "106670",
        |rt, source| {
            rt.set_heap_limit(16 << 20);
            plain(rt, source)
        },
    );
}
