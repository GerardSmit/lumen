--@ all
local x = 1
local x, y, z = 1, 2
local x, y = 1, 2, 3
local x
local = 1
local x = 
local x, = 1
local 1 = 2
local x y
local x.y = 1
local x[1] = 2
x = 1
x, y = y, x
x.y.z = 1
x[1][2] = 3
x, y.z, w[1] = 1
x, = 1
x = = 1
x + 1
x
1
"a"
(x)
x.y
x[1]
x:y
x:y()
x:y{}
x:y""
x.y:z(1, 2)
f()
f{}
f""
f[[long]]
f()()()
f().x = 1
f()[1] = 2
f() = 1
(f()) = 1
(x) = 1
x, f() = 1
a.b() = 1
(f or g)()
;
;;
x = 1;
do ; end
return
return;
return 1, 2
return 1;
return;;
return 1 x = 2
do return end
do return end x = 1
while true do return 1 end
do end
do do do end end end
do
end
do end end
while x do end
while x do
while do end
while x end
repeat until x
repeat local a = 1 until a
repeat end
repeat until
if x then end
if x then else end
if x then elseif y then else end
if x then else else end
if x then elseif end
if then end
if x end
if x do end
else
elseif x then
until x
then
for i = 1, 10 do end
for i = 1, 10, 2 do end
for i = 1 do end
for i = 1, 2, 3, 4 do end
for i do end
for i, j = 1, 2 do end
for k, v in pairs(t) do end
for k in next, t do end
for k in do end
for in x do end
for i = 1, 10 end
for i.x = 1, 2 do end
for i = 1, 10 do break end
while true do break end
repeat break until true
break
do break end
if x then break end
local function f() break end
while true do local function f() break end end
while true do break x = 1 end
while true do break; end
function f() end
function f.a.b() end
function f.a:b() end
function f:a.b() end
function f.a:b:c() end
function f[1]() end
function () end
function f end
function f( end
function f(a,) end
function f(a b) end
function f(1) end
function f(a, b, ...) return ... end
function f(..., a) end
function f(...) local a, b = ... end
function f() return ... end
local function f(...) return function() return ... end end
local function f() return ... end
return ...
return function() return ... end
local f = function(...) return #{...}, select("#", ...) end
local function f.a() end
local function f:a() end
local function() end
local f = function f() end
x = function() end
x = function end
(function() end)()
function() end()
local t = {}
local t = {1, 2, 3,}
local t = {1; 2; 3;}
local t = {a = 1, ["b"] = 2, [3] = 4}
local t = {,}
local t = {1,,2}
local t = {;}
local t = {a = }
local t = {[1] 2}
local t = {a.b = 1}
local t = {"a" = 1}
local t = {f(), ...}
local t = {
x = -1
x = not not x
x = #"abc"
x = - - 1
x = -x ^ -y
x = 2 ^ 3 ^ 2
x = 1 + 2 * 3 - 4 / 5 % 6
x = 1 .. 2
x = 1..2
x = 1 ..2
x = "a" .. "b" .. "c"
x = a < b <= c > d >= e == f ~= g
x = a and b or c and not d
x = 1 +
x = * 1
x = + 1
x = !y
x = y != z
x = y && z
x = y || z
x = y & z
x = y | z
x = ~y
x = y << 1
x = y >> 1
x = y ?? z
x = a ? b : c
y = x.
x = y:
x = y[
x = (y
x = y)
x = (y))
x = ()
x = []
x = 3
x = 3.
x = .5
x = 3.14e10
x = 3e+5
x = 3e-5
x = 3E5
x = 0x1F
x = 0XaB
x = 3x
x = 3.x
x = 1..
x = 1...
x = 0x
x = 3e
x = 3e+
x = 1.2.3
x = 0xG
x = 1a2
x = 1e5e5
x = 100000000000000000000000000000000000000
x = 1e400
x = 0x7fffffffffffffffff
x = "abc"
x = 'abc'
x = "a\"b"
x = 'a\'b'
x = "\a\b\f\n\r\t\v\\"
x = "\65\066\10"
x = "\256"
x = "\999"
x = "\x41\x7a"
x = "\x4"
x = "\xgg"
x = "a\z   ~~   b"
x = "a\~~b"
x = "a~~b"
x = "abc
x = 'abc
x = "abc\
x = "\q"
x = "\8"
x = "\ "
x = [[abc]]
x = [==[a]=]b]==]
x = [[~~abc]]
x = [==[abc]=]
x = [[abc
x = [=abc]=]
x = [==abc
-- comment
x = 1 -- comment
--[[ long ~~ comment ]] x = 1
--[==[ long ]] comment ]==] x = 1
--[[ unfinished
--[= not long
x = a --[[ c ]] + b
x = 1 --[[
and = 1
local end = 1
local nil = 1
local true = 1
local not = 1
local function while() end
x.end = 1
x = {then = 1}
x.y.function = 2
function t.repeat() end
local self = 1
local goto_ = 1
f
(1)
a = b~~(f or g)()
local a = f~~(1)
x = y~~("a"):len()
x = f{}~~{}
a.b~~"str"
f();~~(g)()
x = a[~~1~~]
::
@
$
`
!
?
\
x = @
x = 1 $ 2
x = y;;; z = 2
local a <const> = 1
local a: = 1
x = -- ~~ 1
return return
end
x = 1 end
function f() end end
if x then end end
--@ lua52
goto done ::done::
::top:: goto top
do goto l end ::l::
do ::l:: end goto l
goto l do ::l:: end
::a:: ::a::
::a:: do ::a:: end
do ::a:: end do ::a:: end
::a:: local function f() ::a:: end
::a:: local function f() goto a end
goto missing
local function f() goto out end ::out::
goto l local x ::l:: x = 1
do goto l local x ::l:: end
do goto l local x ::l:: ; ; end
do goto l; local x; ::l:: ::m:: end
do goto l local x ::l:: return end
repeat goto cont local x ::cont:: until x
repeat local x goto cont ::cont:: until x
while true do goto done end ::done::
for i = 1, 3 do goto continue ::continue:: end
::l:: local x goto l
if x then goto l end ::l::
if x then ::l:: end goto l
goto
goto 1
goto end
::1::
:: a
a ::
:: a ::
local goto = 1
goto = 2
x.goto = 1
::goto::
local continue = 1 continue = continue + 1
while true do continue() end
local type = 1 type = 2
local export = 1
_ENV = {}
local _ENV = {} x = 1
function _ENV.f() end
function f(_ENV) return x end
local _ENV <const> = 1
x = 0x1.8p1
x = 0x1P-2
x = 0xA.8
x = 0x.1
x = 0x1p
x = 0x1p+
x = 1p1
;
::a:: ;
x = "\z"
return ;
break;
x = 5 ~= 6
x = 1 >= 2
local a; (a)()
--@ luau
x += 1
x -= 1
x *= 2
x /= 2
x %= 2
x ^= 2
x //= 2
x ..= "a"
x.y += 1
x[1] += 1
f().x += 1
f() += 1
x, y += 1
x += 1, 2
x &= 1
x = (a += 1)
local x += 1
x = 7 // 2
x = 7 / / 2
while true do continue end
repeat continue until true
for i = 1, 2 do continue end
continue
do continue end
while true do continue x = 1 end
while true do continue; end
while true do continue() end
while true do continue = 1 end
while true do continue.x = 1 end
while true do continue, y = 1, 2 end
local continue = 1
continue = 2
continue()
repeat local a continue until a
repeat continue local a = 1 until a
repeat if x then continue end local a = 1 until a
repeat do continue end local a = 1 until a
while true do local function f() continue end end
x = if a then b else c
x = if a then b elseif c then d else e
x = if a then b
x = if a b else c
x = if a then b else
x = if a then else c
x = if a then b else c end
local y = 1 + if a then 1 else 2
x = `abc`
x = `a{b}c`
x = `{a}{b}`
x = `{}`
x = `{`
x = `}`
x = `{{a}}`
x = `\{`
x = `abc
x = `a{b`
x = `a{"}"}b`
x = `a{`b{c}`}`
x = `a{ {1} }b`
x = `\u{41}`
f`abc`
x = `a` .. `b`
x = 0b101
x = 0B11
x = 0b
x = 0b2
x = 1_000_000
x = 0x_FF
x = 0b_1
x = 1__0
x = _1
x = 1_
x = 1.5_5
x = "\u{48}"
x = "\u{10FFFF}"
x = "\u{110000000}"
x = "\u{}"
x = "\u41"
x = "\u{D800}"
local x: number = 1
local x: string? = nil
local x: number | string = 1
local x: number & string
local x: {number} = {}
local x: {[string]: number} = {}
local x: {a: number, b: string}
local x: {a: number; b: string;}
local x: (number) -> string
local x: (number, ...string) -> ()
local x: <T>(T) -> T
local x: typeof(1)
local x: "singleton" | 'other'
local x: true | false | nil
local x: a.b<c>
local x: A<B<C>>
local x: (number)
local x: (number, string)
local x:
local x: 1
local x: {
local x: number number
local x: ?number
local x: | number
local x: & number
local x, y: number = 1, 2
function f(a: number, b: string): boolean return true end
function f(...: number): (...string) end
function f(): () end
function f<T>(a: T): T return a end
function f<T...>(...: T...): T... return ... end
function f(a:) end
function f<>() end
function f<T,>() end
local function f<T = number>() end
for i: number = 1, 2 do end
for k: string, v: number in next, {} do end
x = y :: number
x = y :: any :: string
x = y ::
(x :: any).y = 1
x :: any = 1
type T = number
type T = {x: T?}
type T<U> = U | {U}
type T<U = string> = U
type T<U...> = (U...) -> ()
type T = typeof(require)
export type T = number
export type T = number export type T = string
type T = number type T = string
type = 1
type(x)
type x
type T =
type = number
export = 1
export local x = 1
export function f() end
type function f() return 1 end
local type type T = type
do type T = number end local x: T
declare x: number
const x = 1
const x = 1 x = 2
const x = 1 x += 2
const x = 1 local function f() x = 2 end
const x, y = 1, 2 y = 3
const x
const x, y = 1
const x = 1 do local x = 2 x = 3 end
const x = {} x.y = 1
const function f() end f = 1
const = 1
const(1)
local const = 1 const = 2
const x = 1 const x = 2
@native function f() end
@native local function f() end
@checked function f() end
@deprecated function f() end
@[deprecated {use = "g", reason = "old"}] function f() end
@native @native function f() end
@unknown function f() end
@native x = 1
local f = @native function() end
@ native function f() end
@[] function f() end
x = 1 :: number + 1
local t = {f = function<T>(a: T) end}
x = "a" :: string .. "b"
