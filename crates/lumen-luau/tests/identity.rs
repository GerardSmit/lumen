//! When two evaluations of a function expression give the same function object, as Luau and Lua 5.2
//! have it.

mod common;
#[path = "common/modes.rs"]
mod modes;

use modes::{each_mode, plain};

#[track_caller]
fn luau(source: &str, want: &str) {
    each_mode(source, want, plain);
}

#[track_caller]
fn lua52(source: &str, want: &str) {
    each_mode(source, want, |rt, source| {
        rt.open_lua();
        plain(rt, source)
    });
}

#[test]
fn no_captures() {
    luau(
        r#"local function mk() return function() return 1 end end
local function printer() return function() return print, math.pi end end
local seen, count = {}, 0
for i = 1, 5000 do
  local f = mk()
  if not seen[f] then seen[f] = true count += 1 end
end
p(count, mk() == mk(), printer() == printer())
local t = {}
for i = 1, 5000 do t[i] = function() return 1 end end
p(t[1] == t[2], t[1] == t[5000], t[5000]())
local function two() return function() return 1 end, function() return 1 end end
local a, b = two()
local c, d = two()
p(a == b, a == c, b == d)"#,
        r#"1 true true
true true 1
false true true"#,
    );
}

#[test]
fn never_reassigned() {
    luau(
        r#"local up = {}
local five = 5
local function mk() return function() return up end end
local function mk2() return function() return five, up end end
local same, same2 = 0, 0
for i = 1, 5000 do
  if mk() == mk() then same += 1 end
  if mk2() == mk2() then same2 += 1 end
end
p(same, same2, mk()() == up, (mk2()()), select(2, mk2()()) == up)
do local q = {} function inblock() return function() return q end end end
if true then local q = {} function inif() return function() return q end end end
while true do local q = {} function inwhile() return function() return q end end break end
repeat local q = {} function inrepeat() return function() return q end end until true
for i = 1, 1 do local q = {} function infor() return function() return q end end end
p(inblock() == inblock(), inif() == inif(), inwhile() == inwhile(), inrepeat() == inrepeat(), infor() == infor())
local C = {}
function C:make() return function() return C end end
p(C:make() == C:make(), C:make()() == C)"#,
        r#"5000 5000 true 5 true
true true false false false
true true"#,
    );
}

#[test]
fn loop_variables() {
    luau(
        r#"local t = {}
for i = 1, 5000 do t[i] = function() return i end end
p(t[1] == t[2], t[1](), t[2](), t[5000]())
for i = 1, 5000 do local k = i t[i] = function() return k end end
p(t[1] == t[2], t[1](), t[5000]())
for i = 1, 5000 do local k = 5 t[i] = function() return k end end
p(t[1] == t[2], t[1] == t[5000], t[1]())
for i = 1, 5000 do local k = "s" .. "t" t[i] = function() return k end end
p(t[1] == t[5000], t[1]())
for i = 1, 5000 do local k = nil t[i] = function() return k end end
p(t[1] == t[5000])
for i = 1, 5000 do local k t[i] = function() return k end end
p(t[1] == t[5000])
for i = 1, 5000 do local k = i // 10000 t[i] = function() return k end end
p(t[1] == t[2], t[1](), t[5000]())
local made = {}
for _, v in { 7, 7 } do table.insert(made, function() return v end) end
p(made[1] == made[2], made[1](), made[2]())
local set, n = {}, 0
for i = 1, 100 do set[function() return i end] = true end
for _ in pairs(set) do n += 1 end
p(n)"#,
        r#"false 1 2 5000
false 1 5000
true true 5
true st
true
true
false 0 0
false 7 7
100"#,
    );
}

#[test]
fn reassigned() {
    luau(
        r#"local w = 1
local function counter() return function() w = w + 1 return w end end
local c = 0
local function rd() return function() return c end end
c += 1
local later = 0
local function rd2() return function() return later end end
later = 2
local same = 0
for i = 1, 5000 do
  if counter() == counter() then same += 1 end
  if rd() == rd() then same += 1 end
  if rd2() == rd2() then same += 1 end
end
p(same, counter()(), rd()(), rd2()())
local function param(x) return function() return x end end
p(param(1) == param(1), param(1) == param(2), param(up) == param(up))
local function localof() local y = {} return function() return y end end
p(localof() == localof())
local function fixed() local y = 3 return function() return y end end
p(fixed() == fixed(), fixed()())
local function vararg(...) local s = ... return function() return s end end
p(vararg(1) == vararg(1))
local function rewritten() local x = function() return 1 end x = x return function() return x end end
p(rewritten() == rewritten())"#,
        r#"0 2 1 2
false false false
false
true 3
false
false"#,
    );
}

#[test]
fn self_and_mutual() {
    luau(
        r#"local function me() return me end
p(me() == me, me()() == me)
local function factory() local function f() return f end return f end
local same = 0
for i = 1, 5000 do local f = factory() assert(f() == f) if factory() == f then same += 1 end end
p(same, factory() == factory())
local function inner() local function f() return function() return f end end return f() == f(), f()() == f end
p(inner())
local function selfrec() local function rec(n) if n == 0 then return 0 end return rec(n - 1) end return rec end
p(selfrec() == selfrec(), selfrec()(3))
local function holder() local function a() return 1 end return function() return a end end
p(holder() == holder(), holder()() == holder()())
local function pair()
  local even, odd
  function even(n) if n == 0 then return true end return odd(n - 1) end
  function odd(n) if n == 0 then return false end return even(n - 1) end
  return even, odd
end
local e1, o1 = pair()
local e2, o2 = pair()
p(e1 == e2, o1 == o2, e1(10), o1(10))
local ev, od
function ev(n) if n == 0 then return true end return od(n - 1) end
function od(n) if n == 0 then return false end return ev(n - 1) end
local function ref() return function() return ev, od end end
p(ref() == ref(), ev(5001), od(5001))
local function enclosing() return function() return enclosing end end
p(enclosing() == enclosing())"#,
        r#"true true
5000 true
false true
true 0
true true
false false true false
false false true
true"#,
    );
}

#[test]
fn lua_no_captures() {
    lua52(
        r#"local function mk() return function() return 1 end end
local function printer() return function() return print end end
local seen, count = {}, 0
for i = 1, 5000 do
  local f = mk()
  if not seen[f] then seen[f] = true count = count + 1 end
end
p(count, mk() == mk(), printer() == printer())
local t = {}
for i = 1, 5000 do t[i] = function() return 1 end end
p(t[1] == t[2], t[1] == t[5000])
local function two() return function() return 1 end, function() return 1 end end
local a, b = two()
local c, d = two()
p(a == b, a == c, b == d)"#,
        r#"1 true true
true true
false true true"#,
    );
}

#[test]
fn lua_loop_variables() {
    lua52(
        r#"local made = {} for _, v in ipairs({7, 7}) do made[#made + 1] = function() return v end end p(made[1] == made[2])
made = {} for i = 1, 2 do made[i] = function() return i end i = 7 end p(made[1] == made[2], made[1](), made[2]())
made = {} for i = 1, 2 do made[i] = function() return made end end p(made[1] == made[2])"#,
        r#"false
false 7 7
true"#,
    );
}

#[test]
fn lua_chunk_captures() {
    lua52(
        r#"local up = 5
local w = 1
local me
local function mk() return function() return up end end
local function counter() return function() w = w + 1 return w end end
local function ref() return function() return mk, me end end
local same = 0
for i = 1, 5000 do
  if mk() == mk() then same = same + 1 end
  if counter() == counter() then same = same + 1 end
  if ref() == ref() then same = same + 1 end
end
p(same, mk()(), counter()())
local t = {}
for i = 1, 5000 do t[i] = function() return up, w end end
p(t[1] == t[2], t[1] == t[5000])
local before = mk()
up = 6
p(before == mk(), before())
local function param(x) return function() return x end end
p(param(1) == param(1), param(1) == param(2))"#,
        r#"15000 5 2
true true
true 6
false false"#,
    );
}
