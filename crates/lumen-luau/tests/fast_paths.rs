//! What compiled code and the library do without a full lookup or call: inherited fields, table
//! constructors, library functions, numeric loops and calls, against what real Luau and Lua 5.2 print.

mod common;
#[path = "common/modes.rs"]
mod modes;

use lumen_luau::Runtime;
use modes::{each_mode, plain};

#[track_caller]
fn luau(source: &str, want: &str) {
    each_mode(source, want, plain);
}

#[track_caller]
fn sandboxed(source: &str, want: &str) {
    each_mode(source, want, |rt, source| {
        rt.sandbox();
        plain(rt, source)
    });
}

#[track_caller]
fn lua52(source: &str, want: &str) {
    each_mode(source, want, |rt, source| {
        rt.open_lua();
        plain(rt, source)
    });
}

#[track_caller]
fn from_image(source: &str, want: &str) {
    each_mode(source, want, |rt, source| {
        let image = Runtime::new().compile_image(source.as_bytes(), "=test")?;
        rt.load_image(&image).map(|(main, _)| main)
    });
}

#[test]
fn inherited() {
    luau(
        r#"local last = { deep = "c", shared = "c" }
local mid = setmetatable({ mid = "b" }, { __index = last })
local top = { __index = mid }
local o = setmetatable({ own = "a" }, top)
function last.hello(self) return "last " .. self.own end
local function read() return o.own, o.mid, o.deep, o.shared, o.late end
local function run(label)
  local a, b, c, d, e
  for i = 1, 3000 do a, b, c, d, e = read() end
  p(label, a, b, c, d, e)
end
local function call()
  local r
  for i = 1, 3000 do r = o:hello() end
  p("call", r)
end
run("start") call()
o.shared = "own" run("shadow in object")
o.shared = nil run("unshadow")
mid.shared = "mid" run("shadow in middle")
mid.shared = nil run("unshadow middle")
last.late = "L" run("add last")
mid.late = "M" run("add middle")
o.late = "O" run("add object")
rawset(o, "late", nil) run("rawset nil")
mid.late = nil run("remove middle")
rawset(last, "late", nil) run("remove last")
function mid.hello(self) return "mid " .. self.own end call()
function o.hello(self) return "obj " .. self.own end call()
o.hello = nil mid.hello = nil call()
setmetatable(o, { __index = last }) run("replaced metatable")
setmetatable(o, top) run("restored metatable")
top.__index = function(t, k) return "fn " .. k end run("index function")
top.__index = mid run("index table")
getmetatable(mid).__index = { deep = "other" } run("last replaced")
setmetatable(mid, nil) run("middle cut")
table.freeze(mid) run("frozen")
local ok, e = pcall(function() mid.mid = 1 end)
p(ok, short(e))
o.mid = "own over frozen" run("write over frozen")
setmetatable(o, nil) run("no metatable")"#,
        r#"start a b c c nil
call last a
shadow in object a b c own nil
unshadow a b c c nil
shadow in middle a b c mid nil
unshadow middle a b c c nil
add last a b c c L
add middle a b c c M
add object a b c c O
rawset nil a b c c M
remove middle a b c c L
remove last a b c c nil
call mid a
call obj a
call last a
replaced metatable a nil c c nil
restored metatable a b c c nil
index function a fn mid fn deep fn shared fn late
index table a b c c nil
last replaced a b other nil nil
middle cut a b nil nil nil
frozen a b nil nil nil
false 41: attempt to modify a readonly table
write over frozen a own over frozen nil nil nil
no metatable a own over frozen nil nil nil"#,
    );
}

#[test]
fn changes_during_loop() {
    luau(
        r#"local last = { v = 1 }
local mid = setmetatable({}, { __index = last })
local o = setmetatable({}, { __index = mid })
local function get() return o.v end
local sum, trace = 0, {}
for i = 1, 8000 do
  if i == 1000 then last.v = 2
  elseif i == 2000 then mid.v = 3
  elseif i == 3000 then o.v = 4
  elseif i == 4000 then o.v = nil
  elseif i == 5000 then mid.v = nil
  elseif i == 6000 then getmetatable(mid).__index = function() return 5 end
  elseif i == 7000 then setmetatable(o, { __index = { v = 6 } })
  end
  local v = get()
  sum += v
  if v ~= trace[#trace] then trace[#trace + 1] = v end
end
p(sum, table.concat(trace, ","))"#,
        r#"26005 1,2,3,4,3,2,5,6"#,
    );
}

#[test]
fn constructors() {
    luau(
        r#"local function order(t)
  local s = {}
  for k, v in next, t do s[#s + 1] = tostring(k) .. "=" .. tostring(v) end
  return table.concat(s, ",")
end
local function make(i, n)
  local a = { a = i, b = i, c = 3 }
  local b = { zeta = i, alpha = n, mid = 3, omega = i }
  local c = { a = 1, b = 2, a = i }
  local d = { x = n, y = n }
  local e = { __index = i, __add = 2, __len = 3, __eq = 4, name = 5, value = 6, count = 7, next = 8 }
  return a, b, c, d, e
end
local a, b, c, d, e
for i = 1, 5000 do a, b, c, d, e = make(i, nil) end
p(order(a)) p(order(b)) p(order(c)) p(order(d), next(d)) p(order(e))
a, b, c, d, e = make(7, 8)
p(order(a)) p(order(b)) p(order(c)) p(order(d)) p(order(e))
a.d = 4 a.a = nil a.e = 5 p(order(a))
a.a = 9 p(order(a))
b.alpha = 1 b.zeta = nil b.extra = 2 p(order(b))
d.y = 2 d.x = 1 p(order(d))
for i = 1, 20 do c["k" .. i] = i end p(order(c))
for i = 1, 20 do c["k" .. i] = nil end p(order(c))
local x = make(1, nil) local y = make(2, nil) x.a = 100 p(x.a, y.a, x.c, y.c)"#,
        r#"a=5000,c=3,b=5000
omega=5000,zeta=5000,mid=3
a=5000,b=2
 nil
__add=2,next=8,name=5,__eq=4,__len=3,count=7,__index=5000,value=6
a=7,c=3,b=7
omega=7,zeta=7,alpha=8,mid=3
a=7,b=2
y=8,x=8
__add=2,next=8,name=5,__eq=4,__len=3,count=7,__index=7,value=6
e=5,d=4,c=3,b=7
a=9,c=3,b=7,e=5,d=4
extra=2,mid=3,alpha=1,omega=7
y=2,x=1
k12=12,b=2,k11=11,k16=16,k19=19,k14=14,k17=17,k20=20,k10=10,k8=8,k1=1,k15=15,k3=3,k2=2,a=7,k13=13,k18=18,k9=9,k6=6,k7=7,k4=4,k5=5
b=2,a=7
100 2 3 3"#,
    );
}

#[test]
fn constructors_from_an_image() {
    from_image(
        r#"local function order(t)
  local s = {}
  for k, v in next, t do s[#s + 1] = tostring(k) .. "=" .. tostring(v) end
  return table.concat(s, ",")
end
local function make(i, n)
  local a = { a = i, b = i, c = 3 }
  local b = { zeta = i, alpha = n, mid = 3, omega = i }
  local c = { a = 1, b = 2, a = i }
  local d = { x = n, y = n }
  local e = { __index = i, __add = 2, __len = 3, __eq = 4, name = 5, value = 6, count = 7, next = 8 }
  return a, b, c, d, e
end
local a, b, c, d, e
for i = 1, 5000 do a, b, c, d, e = make(i, nil) end
p(order(a)) p(order(b)) p(order(c)) p(order(d), next(d)) p(order(e))
a, b, c, d, e = make(7, 8)
p(order(a)) p(order(b)) p(order(c)) p(order(d)) p(order(e))
a.d = 4 a.a = nil a.e = 5 p(order(a))
a.a = 9 p(order(a))
b.alpha = 1 b.zeta = nil b.extra = 2 p(order(b))
d.y = 2 d.x = 1 p(order(d))
for i = 1, 20 do c["k" .. i] = i end p(order(c))
for i = 1, 20 do c["k" .. i] = nil end p(order(c))
local x = make(1, nil) local y = make(2, nil) x.a = 100 p(x.a, y.a, x.c, y.c)"#,
        r#"a=5000,c=3,b=5000
omega=5000,zeta=5000,mid=3
a=5000,b=2
 nil
__add=2,next=8,name=5,__eq=4,__len=3,count=7,__index=5000,value=6
a=7,c=3,b=7
omega=7,zeta=7,alpha=8,mid=3
a=7,b=2
y=8,x=8
__add=2,next=8,name=5,__eq=4,__len=3,count=7,__index=7,value=6
e=5,d=4,c=3,b=7
a=9,c=3,b=7,e=5,d=4
extra=2,mid=3,alpha=1,omega=7
y=2,x=1
k12=12,b=2,k11=11,k16=16,k19=19,k14=14,k17=17,k20=20,k10=10,k8=8,k1=1,k15=15,k3=3,k2=2,a=7,k13=13,k18=18,k9=9,k6=6,k7=7,k4=4,k5=5
b=2,a=7
100 2 3 3"#,
    );
}

#[test]
fn tostring_meta() {
    luau(
        r#"local calls = 0
local mt = { __tostring = function(s) calls += 1 return "obj " .. s.n end }
local function str(v) return tostring(v) end
local r
for i = 1, 3000 do r = str(i) end
p(r)
for i = 1, 3000 do r = str(setmetatable({ n = i }, mt)) end
p(r, calls)
p(str(1.5), str(nil), str(true), str("s"), str(-0), str(1/0))
mt.__tostring = function() return 5 end
local ok, e = pcall(str, setmetatable({}, mt))
p(ok, short(e))
mt.__tostring = function() error("in tostring") end
ok, e = pcall(str, setmetatable({}, mt))
p(ok, short(e))
ok, e = pcall(tostring)
p(ok, short(e))
p(str(setmetatable({}, { __name = "x", __tostring = function(s) return tostring(1) .. "|" .. str(2) end })))"#,
        r#"3000
obj 3000 3000
1.5 nil true s -0 inf
true 5
false 16: in tostring
false missing argument #1
1|2"#,
    );
}

#[test]
fn gsub() {
    luau(
        r#"local function sub(s, pat, r, n) return string.gsub(s, pat, r, n) end
local r, n
for i = 1, 3000 do r, n = sub("abc", "%a", "%0%0") end
p(r, n)
for i = 1, 3000 do r, n = sub("one two " .. i, "%a+", function(w) return w:upper() end) end
p(r, n)
p(sub("abc", ".", function(c) if c == "a" then return nil elseif c == "b" then return false end return 7 end))
local tbl = setmetatable({ one = 1 }, { __index = function(_, k) return "<" .. k .. ">" end })
for i = 1, 3000 do r, n = sub("one two three", "%a+", tbl) end
p(r, n)
p(sub("hello world", "o", { o = "0" }))
p(sub("hello world", "(o)(.)", "%2%1"))
p(sub("hello", "", "-", 3))
p(sub("abc", "b", "%%"))
for _, bad in { { "abc", "(", "x" }, { "abc", "a", "%2" }, { "abc", "a", "%" }, { "abc", "a", 1 > 0 } } do
  local ok, e = pcall(sub, table.unpack(bad))
  p(ok, short(e))
end
local ok, e = pcall(sub, "abc", "a", function() return {} end)
p(ok, short(e))
ok, e = pcall(sub, "abc", "b", function() error("inside") end)
p(ok, short(e))
p(sub("abc", "%a", function(c) return (sub(c, ".", "%0.")) end))"#,
        r#"aabbcc 3
ONE TWO 3000 2
ab7 3
1 <two> <three> 3
hell0 w0rld 2
hell owrold 2
-h-e-llo 3
a%c 1
true xaxbxcx
false 4: invalid capture index
false 4: invalid use of '%' in replacement string
false 4: invalid argument #3 to 'gsub' (string/function/table expected, got boolean)
false 4: invalid replacement value (a table)
false 24: inside
a.b.c. 3"#,
    );
}

#[test]
fn sort() {
    luau(
        r#"local function cmp(a, b) return a < b end
for _, size in { 0, 1, 2, 3, 100 } do
  local t
  for round = 1, 100 do
    t = {}
    for i = 1, size do t[i] = (i * 37 + 11) % 101 end
    table.sort(t, cmp)
  end
  p(size, table.concat(t, ","))
  table.sort(t, function(a, b) return a > b end)
  p(table.concat(t, ","))
  table.sort(t)
  p(table.concat(t, ","))
end
local words = { "pear", "Apple", "fig", "apple", "", "figs" }
table.sort(words) p(table.concat(words, ","))
table.sort(words, function(a, b) return #a < #b or (#a == #b and a < b) end) p(table.concat(words, ","))
local function try(...) local ok, e = pcall(table.sort, ...) p(ok, short(e)) end
try({ 3, 2, 1 }, function(a, b) error("cmp failed") end)
try({ 3, 2, 1 }, function(a, b) error(12) end)
try({ 3, "a", 1 })
try({ {}, {} })
try({ 1, 2 }, 3)
try()
local t = { 5, 4, 3, 2, 1 }
local calls = 0
pcall(table.sort, t, function(a, b) calls += 1 if calls == 3 then error("stop") end return a < b end)
table.sort(t) p(table.concat(t, ","))"#,
        r#"0 


1 48
48
48
2 48,85
85,48
48,85
3 21,48,85
85,48,21
21,48,85
100 0,1,2,3,4,5,6,7,8,9,10,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31,32,33,34,35,36,37,38,39,40,41,42,43,44,45,46,47,48,49,50,51,52,53,54,55,56,57,58,59,60,61,62,63,64,65,66,67,68,69,70,71,72,73,74,75,76,77,78,79,80,81,82,83,84,85,86,87,88,89,90,91,92,93,94,95,96,97,98,99,100
100,99,98,97,96,95,94,93,92,91,90,89,88,87,86,85,84,83,82,81,80,79,78,77,76,75,74,73,72,71,70,69,68,67,66,65,64,63,62,61,60,59,58,57,56,55,54,53,52,51,50,49,48,47,46,45,44,43,42,41,40,39,38,37,36,35,34,33,32,31,30,29,28,27,26,25,24,23,22,21,20,19,18,17,16,15,14,13,12,10,9,8,7,6,5,4,3,2,1,0
0,1,2,3,4,5,6,7,8,9,10,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31,32,33,34,35,36,37,38,39,40,41,42,43,44,45,46,47,48,49,50,51,52,53,54,55,56,57,58,59,60,61,62,63,64,65,66,67,68,69,70,71,72,73,74,75,76,77,78,79,80,81,82,83,84,85,86,87,88,89,90,91,92,93,94,95,96,97,98,99,100
,Apple,apple,fig,figs,pear
,fig,figs,pear,Apple,apple
false 22: cmp failed
false 23: 12
false attempt to compare string < number
false attempt to compare table < table
false invalid argument #2 to 'sort' (function expected, got number)
false missing argument #1 to 'sort' (table expected)
1,2,3,4,5"#,
    );
}

#[test]
fn concat_select() {
    luau(
        r##"local function cat(...) return table.concat(...) end
local r
for i = 1, 3000 do r = cat({ 1, "b", i }, "-") end
p(r, cat({}), cat({ 1, 2, 3 }, ", ", 2, 3), cat({ 1 }, "x", 2, 1))
local function try(f, ...) local ok, e = pcall(f, ...) p(ok, short(e)) end
try(cat, { 1, {}, 3 })
try(cat, { 1, nil, 3 }, "", 1, 3)
try(cat, { true })
try(cat, 5)
try(cat, {}, {})
try(cat, { 1 }, "", 1, 2)
local function count(...) return select("#", ...) end
local function last(...) return select(-1, ...) end
local function from(n, ...) return select(n, ...) end
local a, b
for i = 1, 3000 do a, b = count(i, nil, nil), last(1, 2, i) end
p(a, b, count(), count(nil))
p(from(2, "a", "b", "c"))
p(from(-2, "a", "b", "c"))
p(count(from(4, "a", "b", "c")))
p(from(1.7, "a", "b"))
p(from("2", "a", "b"))
p(from("#", 1, 2))
try(from, 0, 1)
try(from, -4, 1, 2, 3)
try(from, "x", 1)
try(from, {}, 1)
try(from, nil)
try(function() return select(0) end)
try(function() return select(-1) end)
try(function() return select() end)
for i = 1, 3000 do a, b = pcall(from, 0, i) end
p(a, short(b))"##,
        r#"1-b-3000  2, 3 
false 4: invalid value (table) at index 2 in table for 'concat'
false 4: invalid value (nil) at index 2 in table for 'concat'
false 4: invalid value (boolean) at index 1 in table for 'concat'
false 4: invalid argument #1 to 'concat' (table expected, got number)
false 4: invalid argument #2 to 'concat' (string expected, got table)
false 4: invalid value (nil) at index 2 in table for 'concat'
3 3000 0 1
b c
b c
0
a b
b
2
false 17: invalid argument #1 to 'select' (index out of range)
false 17: invalid argument #1 to 'select' (index out of range)
false 17: invalid argument #1 to 'select' (number expected, got string)
false 17: invalid argument #1 to 'select' (number expected, got table)
false 17: invalid argument #1 to 'select' (number expected, got nil)
false 32: invalid argument #1 to 'select' (index out of range)
false 33: invalid argument #1 to 'select' (index out of range)
false 34: missing argument #1 to 'select' (number expected)
false 17: invalid argument #1 to 'select' (index out of range)"#,
    );
}

#[test]
fn string_methods() {
    sandboxed(
        r#"local function byte(s) return s:byte() end
local r
for i = 1, 3000 do r = byte("x") end
p(r, ("x"):byte(), ("abc"):byte(1, -1), ("abc"):len(), ("ab"):rep(3))
local function name(s) return s:name() end
local ok, e
for i = 1, 3000 do ok, e = pcall(name, "x") end
p(ok, short(e))
ok, e = pcall(function() string.name = function() end end)
p(ok, short(e))
ok, e = pcall(function() local s = "x" return s.nothing.x end)
p(ok, short(e))
p(("x").len == string.len, ("x")[1])"#,
        r#"120 120 97 3 ababab
false 8: attempt to call missing method 'name' of string
false 12: attempt to modify a readonly table
false 14: attempt to index nil with 'x'
true nil"#,
    );
}

#[test]
fn string_methods_added() {
    luau(
        r#"local function name(s) return s:name() end
local ok, e
for i = 1, 3000 do ok, e = pcall(name, "x") end
p(ok, short(e))
function string.name(s) return "name of " .. s end
local r
for i = 1, 3000 do r = name("x") end
p(r)
function string.name(s) return "new " .. s end
p(name("y"))
string.name = nil
for i = 1, 3000 do ok, e = pcall(name, "x") end
p(ok, short(e))
local up = string.upper
local function upper(s) return s:upper() end
for i = 1, 3000 do r = upper("q") end
p(r)
string.upper = function(s) return "mine " .. s end
p(upper("q"))
string.upper = nil
ok, e = pcall(upper, "q")
p(ok, short(e))
string.upper = up
p(upper("q"))"#,
        r#"false 4: attempt to call missing method 'name' of string
name of x
new y
false 4: attempt to call missing method 'name' of string
Q
mine q
false 18: attempt to call missing method 'upper' of string
Q"#,
    );
}

#[test]
fn gmatch() {
    luau(
        r##"local function all(s, pat)
  local got = {}
  for a, b, c, d in s:gmatch(pat) do got[#got + 1] = tostring(a) .. "/" .. tostring(b) .. "/" .. tostring(c) .. "/" .. tostring(d) end
  return table.concat(got, " ")
end
local r
for i = 1, 1000 do r = all("ab cd ef", "%a+") end
p(r)
p(all("k=v, x=y", "(%w+)=%w+"))
p(all("2024-01-31 1999-12-05", "(%d+)-(%d+)-(%d+)"))
p(all("hello", "()l()"))
p(all("abc", ""))
p(all("abc", "x*"))
p(all("a,b,,c", "([^,]*)"))
p(all("aaa", "^a"))
local function broken()
  local seen = {}
  for a in ("aaa%b"):gmatch("a*[") do seen[#seen + 1] = a end
end
local ok, e = pcall(broken)
p(ok, short(e))
local it = ("xy"):gmatch("(.)(")
ok, e = pcall(it)
p(ok, short(e))
p(all("after", "%a"))
p(("after"):find("t"))
p(("k1"):match("(%a)(%d)"))
local bad = ("ab!"):gmatch("%f")
ok, e = pcall(bad)
p(ok, short(e))
p(("ab"):gsub("b", "B"))
p(select("#", ("zz"):match("z")), ("zz"):match("z"))"##,
        r#"ab/nil/nil/nil cd/nil/nil/nil ef/nil/nil/nil
k/nil/nil/nil x/nil/nil/nil
2024/01/31/nil 1999/12/05/nil
3/4/nil/nil 4/5/nil/nil
/nil/nil/nil /nil/nil/nil /nil/nil/nil /nil/nil/nil
/nil/nil/nil /nil/nil/nil /nil/nil/nil /nil/nil/nil
a/nil/nil/nil /nil/nil/nil b/nil/nil/nil /nil/nil/nil /nil/nil/nil c/nil/nil/nil /nil/nil/nil

false 21: malformed pattern (missing ']')
false unfinished capture
a/nil/nil/nil f/nil/nil/nil t/nil/nil/nil e/nil/nil/nil r/nil/nil/nil
3 3
k 1
false missing '[' after '%f' in pattern
aB 1
1 z"#,
    );
}

#[test]
fn numeric_for() {
    luau(
        r#"local function c(a, b, s)
  local n, first, last = 0, nil, nil
  for i = a, b, s do n = n + 1 first = first or i last = i if n > 20 then break end end
  return n, first, last
end
for round = 1, 500 do c(1, 3, 1) end
p(c(1, 10, 1)) p(c(10, 1, -3)) p(c(1, 0, 1)) p(c(1, 2, -1)) p(c(0, 1, 0.1)) p(c(1, 0, -0.25))
p(c(1, 3, 0)) p(c(3, 1, 0)) p(c(0/0, 1, 1)) p(c(1, 0/0, 1)) p(c(1, 3, 0/0)) p(c(1, 1/0, 1))
p(c(-1/0, 1, 1)) p(c(1, -1/0, -1)) p(c(2^53 - 2, 2^53 + 4, 1)) p(c(1, 2, 1/0))
local function try(a, b, s) local ok, e = pcall(c, a, b, s) p(ok, short(e)) end
try("x", 2, 1) try(1, {}, 1) try(1, 2, nil) try(nil, 2, 1) try(1, "y", 1) try(1, 2, true)
p(pcall(c, "1", "3", "1"))
local t = {}
for i = 1, 5000 do t[i] = function() i = i + 1 return i end end
p(t[1](), t[1](), t[5000]())
local s = {}
for i = 1, 3 do local j = i i = i * 10 s[#s + 1] = j .. ":" .. i end
p(table.concat(s, " "))
local n = 0
for i = 1, 5000 do n += 1 i = i * 1000 end
p(n)
local function nested(m)
  local sum = 0
  for i = 1, m do
    for j = i, m, 2 do
      for k = 3, 1, -1 do sum += i * k + j end
    end
  end
  return sum
end
p(nested(10), nested(100), nested(200))
local f = 0
for x = 0.5, 3000.5, 1.5 do f += x end
p(f)"#,
        r#"10 1 10
4 10 1
0 nil nil
0 nil nil
11 0 0.9999999999999999
5 1 0
0 nil nil
21 3 3
0 nil nil
0 nil nil
0 nil nil
21 1 21
21 -inf -inf
21 1 -19
21 9007199254740990 9007199254740992
1 1 1
false 6: invalid 'for' initial value (number expected, got string)
false 6: invalid 'for' limit (number expected, got table)
false 6: invalid 'for' step (number expected, got nil)
false 6: invalid 'for' initial value (number expected, got nil)
false 6: invalid 'for' limit (number expected, got string)
false 6: invalid 'for' step (number expected, got boolean)
true 3 1 3
2 3 5001
1:10 2:20 3:30
5000
1365 1034025 8135550
3002500.5"#,
    );
}

#[test]
fn call_results() {
    luau(
        r#"local function f(x) return x, x + 1 end
local function add(a, i) return a + i, "extra" end
local t, a, s = {}, 0, {}
for i = 1, 5000 do
  t[i] = f(i)
  a = add(a, i)
  s[#s + 1] = f(i)
end
p(#t, t[1], t[5000], a, #s, s[5000])
local x = 0
for i = 1, 5000 do x = f(f(x)) end
p(x)
for i = 1, 5000 do t[i] = (f(f(i))) end
p(t[1], t[5000], (f(1)))
for i = 1, 5000 do local k, v = f(i) t[k] = v end
p(t[1], t[5000])
local o = { v = 0 }
function o:g(k) self.v = self.v + (k or 0) return self, k end
for i = 1, 5000 do o:g(1):g(2) end
local q = o:g(1):g(2):g(3)
p(q == o, o.v)
local holder = { list = {} }
for i = 1, 5000 do holder.list[i] = f(i) holder.last = f(i) end
p(#holder.list, holder.last)
local function none() end
local function nothing() return end
local r = { 1, 2, 3 }
for i = 1, 3000 do r[1] = none() r[2] = (nothing()) r[3] = f(i) end
p(r[1], r[2], r[3])
p(#{ f(1) }, #{ (f(1)) }, #{ f(1), f(2) })
local ok, e = pcall(function() local v = f(1) return v.x.y end)
p(ok, short(e))
local frozen = table.freeze({})
ok, e = pcall(function() for i = 1, 10 do frozen[i] = f(i) end end)
p(ok, short(e))
local seen = {}
local proxy = setmetatable({}, { __newindex = function(_, k, v) seen[k] = v end })
for i = 1, 3000 do proxy[i] = f(i) end
p(#seen, seen[3000], rawget(proxy, 1))"#,
        r#"5000 1 5000 12502500 5000 5000
0
1 5000 1
2 5001
true 15006
5000 5000
nil nil 3000
2 1 3
false 34: attempt to index number with 'x'
false 37: attempt to modify a readonly table
3000 3000 nil"#,
    );
}

#[test]
fn local_functions() {
    luau(
        r#"local function fib(n) if n < 2 then return n end return fib(n - 1) + fib(n - 2) end
local function use() return fib(15) end
local sum = 0
for i = 1, 100 do sum += use() end
p(sum)
local function early(n)
  local x = 10
  local function g(k) if k == 0 then return x end return g(k - 1) end
  local first = g(n)
  local y = first + 1
  local function h() return g(0) + y end
  return first, h()
end
local a, b
for i = 1, 3000 do a, b = early(3) end
p(a, b)
local function before()
  local y
  local function f() return y end
  local r1 = f()
  y = 5
  return r1, f()
end
for i = 1, 3000 do a, b = before() end
p(a, b)
local function step(n) return n + 1 end
local function viaup(n) return step(n) end
local r = 0
for i = 1, 5000 do r = viaup(r) end
p(r)
step = function(n) return n + 100 end
p(viaup(1))
local function w(n) if n > 0 then w = function() return "new" end return w() end return "old" end
p(w(0), w(1), w(5))
local function target() return "a" end
local function caller() return target() end
local got = {}
for i = 1, 6000 do
  if i == 3000 then function target() return "b" end end
  local v = caller()
  if v ~= got[#got] then got[#got + 1] = v end
end
p(table.concat(got))
local t = {}
for i = 1, 3000 do local function r(n) if n == 0 then return i end return r(n - 1) end t[i] = r end
p(t[1](3), t[2](3), t[3000](0), t[1] == t[2])"#,
        r#"61000
10 21
nil 5
5000
101
old new new
ab
1 2 3000 false"#,
    );
}

/// (They honor metamethods, as those of Lua 5.3 and ComputerCraft.)
#[test]
fn lua_table_functions() {
    lua52(
        r#"local log = {}
local function proxy(back)
  return setmetatable({}, {
    __index = function(_, k) log[#log + 1] = "get " .. tostring(k) return back[k] end,
    __newindex = function(t, k, v) log[#log + 1] = "set " .. tostring(k) rawset(t, k, v) end,
  })
end
local function raw(t)
  local s = {}
  for i = 1, 6 do s[#s + 1] = tostring(rawget(t, i)) end
  return table.concat(s, ",")
end
local function flush() p(table.concat(log, ";")) log = {} end
for round = 1, 300 do
  log = {}
  local t = proxy({ 10, 20, 30 })
  table.insert(t, 7)
  table.insert(t, 4)
  table.insert(t, 1, 9)
  if round == 300 then p(raw(t)) flush() end
  local x = table.remove(t)
  local y = table.remove(t, 1)
  if round == 300 then p(x, y, raw(t)) flush() end
  table.sort(t)
  if round == 300 then p(raw(t)) flush() end
end
local sized = setmetatable({ 3, 1, 2 }, { __len = function() return 2 end })
table.insert(sized, 9) p(raw(sized))
table.sort(sized) p(raw(sized))
p(table.remove(sized), raw(sized))
local empty = proxy({ 5 })
p(table.remove(empty), #empty)
flush()"#,
        r#"9,7,4,nil,nil,nil
set 1;set 2;set 3
4 9 7,nil,nil,nil,nil,nil

7,nil,nil,nil,nil,nil

3,1,9,nil,nil,nil
1,3,9,nil,nil,nil
3 1,nil,9,nil,nil,nil
nil 0
get 0"#,
    );
}

/// (`ipairs` honors `__index`, as that of Lua 5.3 and ComputerCraft.)
#[test]
fn lua_pairs_ipairs() {
    lua52(
        r#"local function walk(iter, t)
  local s = {}
  for k, v in iter(t) do s[#s + 1] = tostring(k) .. "=" .. tostring(v) end
  return table.concat(s, ",")
end
local plain = { 1, 2, 3 }
local r
for i = 1, 3000 do r = walk(pairs, plain) .. ";" .. walk(ipairs, plain) end
p(r)
local function upto(n)
  return function(self)
    return function(_, i) if i < n then return i + 1, self.tag .. (i + 1) end end, self, 0
  end
end
local t = setmetatable({ 7, 8, tag = "v" }, { __pairs = upto(3), __ipairs = upto(2) })
for i = 1, 3000 do r = walk(pairs, t) .. ";" .. walk(ipairs, t) end
p(r)
getmetatable(t).__pairs = nil
p(walk(ipairs, t))
getmetatable(t).__ipairs = nil
p(walk(ipairs, t))
local idx = setmetatable({ 1 }, { __index = function(_, i) if i < 4 then return i * 10 end end })
p(walk(ipairs, idx))
p(walk(pairs, idx))
p(pcall(pairs, 1))
p(pcall(ipairs, nil))"#,
        r#"1=1,2=2,3=3;1=1,2=2,3=3
1=v1,2=v2,3=v3;1=v1,2=v2
1=v1,2=v2
1=7,2=8
1=1,2=20,3=30
1=1
false invalid argument #1 to 'pairs' (table expected, got number)
false invalid argument #1 to 'ipairs' (table expected, got nil)"#,
    );
}

#[test]
fn a_handler_is_there_in_every_call() {
    luau(
        r#"
        local handled, wrong = 0, 0
        for i = 1, 20000 do
            local ok, e = xpcall(function() if i % 2 == 0 then error("bad", 0) end return i end, function(e)
                handled += 1
                return e .. i
            end)
            if ok and e ~= i or not ok and e ~= "bad" .. i then wrong += 1 end
        end
        p(handled, wrong)
        "#,
        "10000 0",
    );
}
