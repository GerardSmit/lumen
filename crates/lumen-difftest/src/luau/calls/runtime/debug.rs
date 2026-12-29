use super::super::values::*;
use super::super::Cx;
use super::choose;

pub(in super::super) fn debug_info(cx: &mut Cx) -> String {
    let mut options = String::new();
    for _ in 0..1 + cx.rng.below(4) {
        let option = pick(&mut cx.rng, b"slnaf") as char;
        if !options.contains(option) {
            options.push(option);
        }
    }
    if cx.rng.chance(8) {
        options.push(pick(&mut cx.rng, b"qsl") as char);
    }
    // The source of a function of this program is the name of its file, so only loaded ones and C
    // functions are asked for theirs.
    let unsourced = options.replace('s', "");
    match cx.rng.below(8) {
        0 => format!("local f = loadstring(\"return function(a, b, ...) end\", \"=chunk\")() return debug.info(f, \"{options}\")"),
        1 => format!("return debug.info({}, \"{options}\")", choose(cx, &["math.abs", "print", "string.rep"])),
        2 => format!("local function named(a, ...) local r = {{debug.info(1, \"{unsourced}\")}} return r end return named(1)"),
        3 => format!("return debug.info({}, \"{unsourced}\")", choose(cx, &["100", "-1", "0"])),
        4 => format!("local co = coroutine.create(function() coroutine.yield() end) coroutine.resume(co) return debug.info(co, {}, \"{unsourced}\")", choose(cx, &["0", "1", "2", "-1"])),
        5 => format!("return debug.info({}, \"l\")", wrong(&mut cx.rng)),
        6 => format!("return debug.info(1, {})", wrong(&mut cx.rng)),
        _ => "local f = loadstring(\"local function g() return debug.info(1, 'slna') end return g()\", \"=chunk\") return f()".to_string(),
    }
}

pub(in super::super) fn traceback(cx: &mut Cx) -> String {
    choose(
        cx,
        &[
            "return (string.match(debug.traceback(\"msg\"), \"^[^\\n]*\"))",
            "return (string.match(debug.traceback(\"msg\", 1), \"^[^\\n]*\"))",
            "return (string.match(debug.traceback(12), \"^[^\\n]*\"))",
            "local t = {} return debug.traceback(t) == t",
            "return type(debug.traceback())",
            "return type(debug.traceback(nil))",
            "return debug.traceback(true)",
            "return debug.traceback(coroutine.create(function() end))",
            "return debug.traceback(coroutine.create(function() end), \"fresh\")",
            "return type(debug.traceback(\"m\", 100))",
            "return type(debug.traceback(\"m\", \"x\"))",
        ],
    )
}

pub(in super::super) fn getinfo(cx: &mut Cx) -> String {
    choose(
        cx,
        &[
            "local f = load(\"return function(a, b, ...) local c = a return c end\", \"=chunk\")() local i = debug.getinfo(f) return i.what, i.source, i.short_src, i.linedefined, i.lastlinedefined, i.currentline, i.nups, i.nparams, i.isvararg, i.func == f",
            "local i = debug.getinfo(math.abs) return i.what, i.source, i.short_src, i.linedefined, i.currentline, i.nparams, i.isvararg",
            "local i = debug.getinfo(1, \"l\") return i.currentline",
            "local function named() local i = debug.getinfo(1, \"n\") return i.name, i.namewhat end local a, b = named() return a, b",
            "local t = {} function t.m() local i = debug.getinfo(1, \"n\") return i.name, i.namewhat end local a, b = t.m() return a, b",
            "local x, y = 1, 2 local i = debug.getinfo(function() return x + y end, \"u\") return i.nups, i.nparams, i.isvararg",
            "return debug.getinfo(100)",
            "return debug.getinfo(1, \"?\")",
            "return debug.getinfo({})",
            "local function t() local i = debug.getinfo(1, \"t\") return i.istailcall end local function g() return t() end return g()",
            "local f = load(\"local a = 1\\n\\nreturn a\", \"=chunk\") local i = debug.getinfo(f, \"SL\") return i.what, i.activelines",
        ],
    )
}

pub(in super::super) fn getlocal(cx: &mut Cx) -> String {
    let n = choose(cx, &["1", "2", "3", "4", "0", "-1", "-2", "50"]);
    // Levels also show unnamed temporaries, which depend on how registers are used.
    let named = choose(cx, &["1", "2", "0", "-1", "-2", "50"]);
    match cx.rng.below(5) {
        0 => format!("local function f(first, second) local third end return debug.getlocal(f, {n})"),
        1 => format!("local function f(p, ...) local q = 2 return debug.getlocal(1, {named}) end local a, b = f(1, \"v1\", \"v2\") return a, b"),
        2 => format!("return debug.getlocal(100, {n})"),
        3 => format!("return debug.getlocal(math.abs, {n})"),
        _ => format!("local alpha, beta = 10, 20 local name, v = debug.getlocal(1, {named}) return name, v"),
    }
}

pub(in super::super) fn upvalues(cx: &mut Cx, name: &'static str) -> String {
    let n = choose(cx, &["1", "2", "3", "0", "-1"]);
    let setup = "local x, y = 10, 20 local function f() return x, y end";
    match cx.rng.below(10) {
        0 => format!("return {name}({})", wrong(&mut cx.rng)),
        1..=3 => format!("return {name}(math.abs, {n}, 5)"),
        _ if name == "debug.upvalueid" => {
            format!("{setup} local function g() return y end return debug.upvalueid(f, 2) == debug.upvalueid(g, 1), debug.upvalueid(f, 1) == debug.upvalueid(f, {n})")
        }
        // Lumen can set those that some code assigns.
        _ => format!("{setup} local function set(a, b) x, y = a, b end local name = {name}(f, {n}, \"set\") set(y, x) return name, x, y, f()"),
    }
}

pub(in super::super) fn debug_meta(cx: &mut Cx, name: &'static str) -> String {
    if name == "debug.getmetatable" {
        return choose(
            cx,
            &[
                "return debug.getmetatable(O(1, \"metatable\")).__metatable",
                "return debug.getmetatable(\"\").__index == string, debug.getmetatable(1), debug.getmetatable(nil)",
                "return debug.getmetatable({}), debug.getmetatable()",
            ],
        );
    }
    choose(
        cx,
        &[
            "local t = setmetatable({}, {__metatable = 1}) local r = debug.setmetatable(t, {__index = function() return 2 end}) return r == t, t.x",
            "debug.setmetatable(5, {__index = function(n, k) return n * 2 end}) local v = (7).x debug.setmetatable(5, nil) return v",
            "debug.setmetatable(nil, {__index = function(_, k) return k end}) local z local v = z.name debug.setmetatable(nil, nil) return v",
            "debug.setmetatable(true, {__len = function(b) return b and 1 or 0 end}) local v = #true debug.setmetatable(true, nil) return v",
            "return debug.setmetatable({}, 1)",
            "return debug.setmetatable({})",
        ],
    )
}

pub(in super::super) fn registry(_: &mut Cx) -> String {
    "return type(debug.getregistry())".to_string()
}
