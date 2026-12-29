//! Calls, tables and functions near the limits of a frame, and what depends on the collector.

use super::values::*;
use super::{choose, Cx};

fn list(n: usize, item: impl FnMut(usize) -> String) -> String {
    (1..=n).map(item).collect::<Vec<_>>().join(", ")
}

/// The most values at once: more need registers that the functions of the references do not have.
const MOST: usize = 240;

/// A size that is often just around a limit.
fn size(cx: &mut Cx, most: usize) -> usize {
    let near = [1, 2, 3, 7, 8, 9, 15, 16, 17, 31, 32, 33, 49, 50, 51, 63, 64, 65, 99, 100, 101, 127, 128, 129, 180, 200, 230, 239, 240];
    let n = if cx.rng.chance(60) { near[cx.rng.below(near.len())] } else { 1 + cx.rng.below(MOST) };
    n.min(most)
}

/// `n` arguments of one kind, which need `x` and `g`.
fn arguments(cx: &mut Cx, n: usize) -> String {
    let kind = cx.rng.below(7);
    list(n, |i| match kind {
        0 => i.to_string(),
        1 => "x".to_string(),
        2 => format!("g({i})"),
        3 => format!("x + {i}"),
        4 => format!("\"s{i}\""),
        5 => if i % 3 == 0 { "g(x)" } else { "x" }.to_string(),
        _ => format!("x and {i}"),
    })
}

fn wide(cx: &mut Cx) -> String {
    let setup = "local x = 5 local function g(...) return ... end local function count(...) return select(\"#\", ...), (select(-1, ...)) end";
    let n = size(cx, MOST);
    let args = arguments(cx, n);
    let few = list(1 + cx.rng.below(4), |i| format!("x + {i}"));
    match cx.rng.below(10) {
        0 => format!("{setup} return count({args})"),
        1 => format!("{setup} return g(count({args}))"),
        2 => format!("{setup} return count({few}, g({}))", arguments(cx, n.min(230))),
        3 => format!("{setup} local a, b = count({args}) return a, b, x"),
        4 => format!("{setup} local t = {{{args}}} return #t, t[1], t[#t]"),
        5 => format!("{setup} local t = {{{args}, g({few})}} return #t, t[1], t[#t]"),
        6 => {
            let n = size(cx, 120);
            let names = list(n, |i| format!("v{i}"));
            format!("{setup} local {names} = g({}) return v1, v{n}, count({names})", arguments(cx, n))
        }
        7 => {
            let n = size(cx, 200);
            format!("return string.char({}):byte(1, 3)", list(n, |i| (32 + i % 90).to_string()))
        }
        8 => {
            let n = size(cx, 120);
            let names = list(n, |i| format!("p{i}"));
            format!("{setup} local function f({names}) return p1, p{n}, count({names}) end return f({})", arguments(cx, n))
        }
        _ => {
            let depth = 2 + cx.rng.below(12);
            let mut call = arguments(cx, 3);
            for k in 0..depth {
                call = if k % 3 == 2 { format!("x, g({call}), {k}") } else { format!("{k}, g({call})") };
            }
            format!("{setup} return count({call})")
        }
    }
}

/// Constants that do not fit an operand, and jumps that do not either.
fn long(cx: &mut Cx) -> String {
    let compile = if cx.luau() { "loadstring" } else { "load" };
    let n = choose(cx, &["200", "255", "257", "300", "32767", "33000", "66000"]);
    let part = match cx.rng.below(4) {
        0 => "\"t[\" .. i .. \"] = \" .. i .. \".5\"",
        1 => "\"t[\\\"k\" .. i .. \"\\\"] = \" .. i",
        2 => "\"if t[\" .. i .. \"] then t.x = t.k\" .. i .. \" end\"",
        _ => "\"t[1] = (t[1] or 0) + \" .. i % 7",
    };
    // A jump does not get over the longest ones in the references.
    let around: &[_] = if n.len() < 5 { &[("", ""), ("for i = 1, 3 do if i == 2 then", "end end"), ("repeat", "until true"), ("while not t[1] do t[1] = 1", "end")] } else { &[("", "")] };
    let (open, close) = pick(&mut cx.rng, around);
    format!(
        "local out = {{}} for i = 1, {n} do out[i] = {part} end local f = {compile}(\"local t = {{}} {open} \" .. table.concat(out, \" \") .. \" {close} return t\") \
         local t = f() local n = 0 for _ in pairs(t) do n = n + 1 end return n, #t, t[1], t[{n}], t[\"k{n}\"], t.x"
    )
}

fn deep(cx: &mut Cx) -> String {
    let n = choose(cx, &["10", "150", "15000"]);
    if !cx.luau() && cx.rng.chance(50) {
        return choose(
            cx,
            &[
                "local function loop(n, a) if n == 0 then return a, \"done\" end return loop(n - 1, a + 1) end return loop(300000, 0)",
                "local t = {} function t:go(n) if n == 0 then return \"done\" end return self:go(n - 1) end return t:go(300000)",
                "local a, b function a(n) if n == 0 then return \"a\" end return b(n - 1) end function b(n) if n == 0 then return \"b\" end return a(n - 1) end return a(300001)",
                "local function loop(n, ...) if n == 0 then return select(\"#\", ...) end return loop(n - 1, ...) end return loop(100000, 1, nil, nil)",
            ],
        );
    }
    match cx.rng.below(4) {
        0 => format!("local function sum(n) if n == 0 then return 0 end return n + sum(n - 1) end return sum({n})"),
        1 => format!("local function nest(n) if n == 0 then return {{}} end return {{nest(n - 1)}} end local t, d = nest({n}), 0 while t[1] do t, d = t[1], d + 1 end return d"),
        2 => "local function forever(n) return 1 + forever(n + 1) end local ok, m = pcall(forever, 1) return ok, (string.find(tostring(m), \"stack overflow\")) ~= nil".to_string(),
        _ => "local t = setmetatable({}, {__index = function(t, k) return t[k + 1] end}) return (pcall(function() return t[1] end))".to_string(),
    }
}

fn weak(cx: &mut Cx) -> String {
    let mode = choose(cx, &["\"k\"", "\"v\"", "\"kv\""]);
    let body = choose(
        cx,
        &[
            "w[{}] = 1 w.a = 2 w[1] = {} w[2] = \"s\" w[3] = print",
            "w[1] = kept w[kept] = {} w[2] = {1} w[{}] = kept",
            "for i = 1, 40 do w[i] = {i} end w[41] = kept",
            "w[function() return kept end] = 1 w.f = function() return w end w.c = coroutine.create(print)",
            "w[kept] = kept kept = nil",
        ],
    );
    format!("local kept = {{}} local w = setmetatable({{}}, {{__mode = {mode}}}) {body} collectgarbage() collectgarbage() local out = {{}} for k, v in pairs(w) do out[#out + 1] = type(k) .. type(v) end table.sort(out) return out")
}

/// Any call, table or function near a limit.
pub(super) fn any(cx: &mut Cx) -> (String, String) {
    match cx.rng.below(20) {
        0..=12 => ("wide".to_string(), wide(cx)),
        13 => ("long".to_string(), long(cx)),
        14..=16 => ("deep".to_string(), deep(cx)),
        _ => ("weak".to_string(), weak(cx)),
    }
}

/// Luau gives the same numbers after the same seed; those of Lua 5.2 are the C library's.
pub(super) fn random(cx: &mut Cx, name: &'static str) -> String {
    let bound = |cx: &mut Cx| choose(cx, &["1", "2", "6", "10", "100", "2147483647", "(-5)", "0", "3.7"]);
    let (a, b) = (bound(cx), bound(cx));
    if cx.rng.chance(20) {
        return format!("return type({name}({}, {a}))", wrong(&mut cx.rng));
    }
    if cx.luau() {
        let seed = choose(cx, &["1", "42", "(-3)", "7.9", "1e9", "123456789"]);
        return format!("math.randomseed({seed}) return math.random(), math.random({a}), math.random({a}, {b}), math.random()");
    }
    format!("math.randomseed(4) for _ = 1, 20 do local r = math.random({a}, {b}) if r < {a} - 1 or r > {b} + 1 then return false end end local r = math.random() return r >= 0 and r < 1")
}
