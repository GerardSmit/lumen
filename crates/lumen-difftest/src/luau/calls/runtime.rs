//! The basic functions, coroutines, loading, debugging, packages and the clock-free part of `os`.

mod coroutine;
mod debug;
mod load;

pub(super) use self::coroutine::*;
pub(super) use self::debug::*;
pub(super) use self::load::*;

use super::values::*;
use super::{choose, Cx};

pub(super) fn globals(cx: &mut Cx) -> String {
    let n = cx.fresh();
    // Upstream's program runs sandboxed, so in Luau nothing may be written to `_G` or a library.
    let writable = !cx.luau();
    match cx.rng.below(3) {
        0 => "return type(_G), _G == _G._G, _G.math == math, _G.string.len(\"ab\"), rawget(_G, \"absent\")".to_string(),
        1 if writable => format!("_G.gg_{n} = {n} return _G.gg_{n}, rawget(_G, \"gg_{n}\")"),
        _ => format!("gv_{n} = {n} return gv_{n}, rawlen(\"abc\"), _G.absent"),
    }
}

pub(super) fn version(_: &mut Cx) -> String {
    "return _VERSION, type(_VERSION)".to_string()
}

pub(super) fn constant(_: &mut Cx, name: &'static str) -> String {
    format!("return {name}, -{name}, {name} == {name}, type({name})")
}

pub(super) fn assert(cx: &mut Cx) -> String {
    let value = choose(cx, &["true", "false", "nil", "0", "\"\"", "{}", "1 == 2"]);
    let rest = choose(
        cx,
        &["", ", \"P:asserted\"", ", nil", ", 5", ", {1}", ", false", ", \"a\", \"b\"", ", \"P:%d\", 3", ", O(1, \"tostring\")"],
    );
    if cx.rng.chance(5) {
        return "return assert()".to_string();
    }
    format!("return assert({value}{rest})")
}

pub(super) fn error(cx: &mut Cx) -> String {
    let message = choose(cx, &["\"P:boom\"", "\"P:two\\nlines\"", "nil", "false", "true", "{code = 1}", "12", "12.5", "{}", "O(1, \"tostring\")", "\"P:\\000\\255\""]);
    let level = choose(cx, &["", ", 0", ", 1", ", 2", ", 3", ", nil", ", 99", ", -1"]);
    match cx.rng.below(8) {
        0 => "error()".to_string(),
        1 => format!("local function f() error({message}{level}) end local function g() f() end return mk(pcall(g))"),
        2 => format!("return select(\"#\", pcall(error, {message}{level})), mk(pcall(error, {message}{level}))"),
        3 => format!("error({message}, {})", wrong(&mut cx.rng)),
        _ => format!("error({message}{level})"),
    }
}

pub(super) fn collectgarbage(cx: &mut Cx) -> String {
    if cx.luau() {
        return choose(
            cx,
            &[
                "return collectgarbage(\"collect\")",
                "return type(collectgarbage(\"count\"))",
                "return collectgarbage(\"stop\")",
                "return collectgarbage(\"step\")",
                "return collectgarbage(1)",
                "return type(collectgarbage())",
            ],
        );
    }
    choose(
        cx,
        &[
            "return collectgarbage(\"collect\")",
            "return collectgarbage()",
            "return type(collectgarbage(\"count\"))",
            "return collectgarbage(\"stop\"), collectgarbage(\"isrunning\"), collectgarbage(\"restart\"), collectgarbage(\"isrunning\")",
            "local a = collectgarbage(\"setpause\", 150) return a, collectgarbage(\"setpause\", a)",
            "local a = collectgarbage(\"setstepmul\", 300) return a, collectgarbage(\"setstepmul\", a)",
            "return type(collectgarbage(\"step\", 1))",
            "return collectgarbage(\"generational\"), collectgarbage(\"incremental\")",
            "return collectgarbage(\"bad\")",
            "return collectgarbage(1)",
            "return collectgarbage(\"setpause\", \"x\")",
        ],
    )
}

pub(super) fn getmetatable(cx: &mut Cx) -> String {
    let value = any(&mut cx.rng);
    match cx.rng.below(8) {
        0 => "return getmetatable(\"x\").__index == string, getmetatable(5), getmetatable(nil), getmetatable(true)".to_string(),
        1 => "return getmetatable(O(1, \"metatable\")), getmetatable(setmetatable({}, {__metatable = false}))".to_string(),
        2 => "local m = {} local t = setmetatable({}, m) return getmetatable(t) == m".to_string(),
        3 => "return getmetatable()".to_string(),
        _ => format!("return type(getmetatable({value}))"),
    }
}

pub(super) fn setmetatable(cx: &mut Cx) -> String {
    match cx.rng.below(8) {
        0 => format!("return setmetatable({}, {{}})", wrong(&mut cx.rng)),
        1 => format!("return setmetatable({{}}, {})", wrong(&mut cx.rng)),
        2 => "local t = setmetatable({}, {__metatable = \"locked\"}) return setmetatable(t, {})".to_string(),
        3 => "local t = {1} local u = setmetatable(t, {__index = {2, 3}}) return u == t, t[1], t[2], t[3]".to_string(),
        4 => "local t = setmetatable({1}, {__index = function(_, k) return k end}) setmetatable(t, nil) return t[5], getmetatable(t)".to_string(),
        5 => "return setmetatable({}, nil, 3)".to_string(),
        6 => "return setmetatable({})".to_string(),
        _ => "local m = {__index = function(s, k) rawset(s, k, k .. \"!\") return rawget(s, k) end} local t = setmetatable({}, m) return t.a, t.b, t"
            .to_string(),
    }
}

pub(super) fn ipairs(cx: &mut Cx) -> String {
    let t = choose(cx, &["{}", "{1, 2, 3}", "{1, nil, 3}", "{a = 1}", "{[0] = 0, 1}", "setmetatable({}, {__index = {4, 5}})"]);
    match cx.rng.below(6) {
        0 => format!("return ipairs({})", choose(cx, &["", "nil", "1", "\"x\""])),
        1 => format!("local t = {t} local f, s, i = ipairs(t) return type(f), s == t, i, f(s, i)"),
        2 => format!("local f = ipairs({{}}) return f({t}, {})", choose(cx, &["0", "1", "5", "-1", "nil"])),
        _ => format!("local out = {{}} for i, v in ipairs({t}) do out[#out + 1] = {{i, v}} end return out"),
    }
}

pub(super) fn pairs(cx: &mut Cx) -> String {
    let t = map(&mut cx.rng);
    match cx.rng.below(6) {
        0 => format!("return pairs({})", choose(cx, &["", "nil", "1", "\"x\""])),
        1 => format!("local t = {t} local f, s, k = pairs(t) return type(f), s == t, k"),
        _ => format!(
            "local t = {t} t[{}] = {} local out = {{}} for k, v in pairs(t) do out[#out + 1] = tostring(k) .. \"=\" .. tostring(v) t[k] = {} end table.sort(out) return out, next(t) == nil",
            1 + cx.rng.below(5),
            cx.rng.below(9),
            choose(cx, &["v", "nil", "0"]),
        ),
    }
}

pub(super) fn next(cx: &mut Cx) -> String {
    choose(
        cx,
        &[
            "return next({})",
            "return next({5})",
            "return next({5}, 1)",
            "return next({x = 1})",
            "return next({x = 1}, \"x\")",
            "return next({1, 2}, 1)",
            "return next({1, 2}, nil)",
            "return next({1}, \"nokey\")",
            "return next({1}, 7)",
            "return next()",
            "return next(1)",
            "return next({}, 1.5)",
            "local t = {1, 2, 3} local k, v = next(t) t[k] = nil return k, v, next(t, k)",
        ],
    )
}

pub(super) fn pcall(cx: &mut Cx) -> String {
    let f = function(&mut cx.rng);
    let args: Vec<_> = (0..cx.rng.below(4)).map(|_| plain(&mut cx.rng)).collect();
    let args: String = args.iter().map(|a| format!(", {a}")).collect();
    match cx.rng.below(8) {
        0 => "return pcall()".to_string(),
        1 => format!("return mk(pcall({}{args}))", wrong(&mut cx.rng)),
        2 => format!("return mk(select(2, pcall(pcall, {f}{args})))"),
        3 => "local n = 0 local function f() n = n + 1 if n < 30 then return pcall(f) end error(\"P:deep\", 0) end return pcall(f)".to_string(),
        4 => "return mk(pcall(function() local x = nil; return x.y end))".to_string(),
        _ => format!("return mk(pcall({f}{args}))"),
    }
}

pub(super) fn xpcall(cx: &mut Cx) -> String {
    let f = choose(
        cx,
        &[
            "function(...) return ... end",
            "function() error(\"P:x\", 0) end",
            "function() error({7}) end",
            "function() local a a() end",
            "function() return 1 + {} end",
            "nil",
        ],
    );
    let handler = choose(
        cx,
        &[
            "function(m) return marked(m) end",
            "function(m) return \"h\", 2 end",
            "function(...) return select(\"#\", ...), type((...)) end",
            "function() error(\"P:in handler\", 0) end",
            "function() end",
            "nil",
            "5",
        ],
    );
    let extra = choose(cx, &["", ", 1", ", nil, 2", ", \"a\", \"b\", \"c\""]);
    if cx.rng.chance(5) {
        return format!("return xpcall({f})");
    }
    format!("return mk(xpcall({f}, {handler}{extra}))")
}

pub(super) fn select(cx: &mut Cx) -> String {
    let index = choose(cx, &["\"#\"", "1", "2", "3", "5", "-1", "-2", "-4", "-10", "0", "100", "1.5", "\"2\"", "\"x\"", "nil", "2147483647"]);
    let args: Vec<_> = (0..cx.rng.below(5))
        .map(|_| if cx.rng.chance(30) { "nil".to_string() } else { plain(&mut cx.rng) })
        .collect();
    let args: String = args.iter().map(|a| format!(", {a}")).collect();
    format!("return select({index}{args})")
}

pub(super) fn type_of(cx: &mut Cx) -> String {
    match cx.rng.below(8) {
        0 => "return type()".to_string(),
        1 if cx.luau() => format!("return type({}), type({}), type(newproxy())", vector(&mut cx.rng), buffer(&mut cx.rng)),
        _ => format!("return type({}), type(({}))", any(&mut cx.rng), any(&mut cx.rng)),
    }
}

pub(super) fn typeof_(cx: &mut Cx) -> String {
    match cx.rng.below(6) {
        0 => "return typeof()".to_string(),
        1 => format!("return typeof({}), typeof({})", vector(&mut cx.rng), buffer(&mut cx.rng)),
        2 => "local p = newproxy(true) getmetatable(p).__type = \"Thing\" return typeof(p), type(p), typeof(setmetatable({}, {__type = \"T\"}))".to_string(),
        _ => format!("return typeof({})", any(&mut cx.rng)),
    }
}

pub(super) fn raw(cx: &mut Cx, name: &'static str) -> String {
    let proxy = "setmetatable({1, 2}, {__index = function() return \"idx\" end, __newindex = function() error(\"P:ni\", 0) end, __len = function() return 9 end, __eq = function() return true end})";
    if cx.rng.chance(8) {
        return format!("return {name}()");
    }
    if cx.rng.chance(10) {
        return format!("return {name}({})", wrong(&mut cx.rng));
    }
    let key = choose(cx, &["1", "2", "3", "\"a\"", "1.5", "true", "nil", "(0/0)", "(-0.0)", "{}"]);
    match name {
        "rawequal" => {
            let a = any(&mut cx.rng);
            match cx.rng.below(3) {
                0 => format!("local a = {a} return rawequal(a, a), rawequal(a, {a}), a == a"),
                1 => format!("return rawequal({proxy}, {proxy}), rawequal(O(1, \"eq\"), O(1, \"eq\"))"),
                _ => format!("return rawequal({a}, {})", any(&mut cx.rng)),
            }
        }
        "rawlen" => format!(
            "return rawlen({})",
            choose(cx, &[proxy, "\"abc\"", "\"\"", "{}", "{1, 2, 3}", "{n = 1}", "5", "nil"])
        ),
        "rawget" => format!("local t = {proxy} t.a = 1 return rawget(t, {key})"),
        _ => format!("local t = {proxy} local u = rawset(t, {key}, {}) return u == t, t", plain(&mut cx.rng)),
    }
}

pub(super) fn getfenv(cx: &mut Cx) -> String {
    choose(
        cx,
        &[
            "return type(getfenv()), type(getfenv(1)), getfenv(1) == getfenv()",
            "return type(getfenv(0)), type(getfenv(print)), type(getfenv(function() end))",
            "local function f() end return getfenv(f) == getfenv(1)",
            "return getfenv(-1)",
            "return getfenv(100)",
            "return getfenv(\"x\")",
            "return getfenv(1.5) == nil",
            "local f = function() return zz_absent end setfenv(f, {zz_absent = 5}) return getfenv(f).zz_absent, f()",
        ],
    )
}

pub(super) fn setfenv(cx: &mut Cx) -> String {
    let n = cx.rng.below(100);
    match cx.rng.below(10) {
        0 => format!("local f = function() return zz_ end local r = setfenv(f, {{zz_ = {n}}}) return r == f, f()"),
        1 => format!("local f = function() g_ = {n} return g_ end local env = {{}} setfenv(f, env) return f(), env, g_"),
        2 => format!("setfenv(1, {{zz_ = {n}}}) return zz_, math"),
        3 => "return setfenv(print, {})".to_string(),
        4 => "return setfenv(100, {})".to_string(),
        5 => format!("return setfenv(function() end, {})", wrong(&mut cx.rng)),
        6 => "return setfenv(-1, {})".to_string(),
        7 => format!("local f = function() return type(zz_), zz_ end setfenv(f, setmetatable({{}}, {{__index = function(_, k) return k .. {n} end}})) return f()"),
        8 => "local f = function() return math.abs(-1), #\"ab\" end setfenv(f, {math = {abs = function() return \"mine\" end}}) return f()".to_string(),
        _ => "local f = function() return x.y end setfenv(f, {}) return f()".to_string(),
    }
}

pub(super) fn newproxy(cx: &mut Cx) -> String {
    choose(
        cx,
        &[
            "local p = newproxy() return type(p), typeof(p), getmetatable(p), p == p, p == newproxy()",
            "local p = newproxy(false) return type(p), getmetatable(p)",
            "local p = newproxy(true) return type(p), type(getmetatable(p))",
            "local p = newproxy(true) getmetatable(p).__index = function(_, k) return k .. \"?\" end return p.abc, p[1]",
            "local p = newproxy(true) getmetatable(p).__len = function() return 3 end return #p",
            "local p = newproxy(true) getmetatable(p).__tostring = function() return \"proxy!\" end return tostring(p)",
            "local p = newproxy(true) getmetatable(p).__add = function(a, b) return type(a), type(b) end return p + 1",
            "local p = newproxy() return p.x",
            "local p = newproxy() p.x = 1",
            "local p = newproxy() return #p",
            "local p = newproxy() return p + 1",
            "return newproxy(1)",
            "return newproxy({})",
            "return newproxy(nil)",
            "local p = newproxy(true) return newproxy(p)",
        ],
    )
}

pub(super) fn string_meta(cx: &mut Cx) -> String {
    if !cx.luau() && cx.rng.chance(15) {
        return "getmetatable(\"\").__index.zz_added = 1 return (\"a\").zz_added".to_string();
    }
    choose(
        cx,
        &[
            "local s = \"abc\" return s:len(), s:upper(), (\"x\"):rep(3), s.sub == string.sub",
            "return getmetatable(\"\").__index == string, type(getmetatable(\"\").__index)",
            "local s = \"abc\" return s.absent, s[1]",
            "local s = \"abc\" return s:absent()",
            "return (\"%d-%s\"):format(5, \"a\")",
        ],
    )
}

pub(super) fn date(cx: &mut Cx) -> String {
    let time = choose(cx, &["0", "1", "86399", "951782400", "978307199", "1000000000", "1700000000", "2147483648", "4102444800", "-1", "1.5", "\"100\""]);
    match cx.rng.below(8) {
        0 => format!("return os.date(\"!*t\", {time})"),
        1 => {
            let bad = choose(cx, &["\"!%q\"", "\"!%\"", "\"!%Ex\"", "\"!%Od\"", "\"!x%1\"", "5", "{}", "\"!\""]);
            format!("return os.date({bad}, {time})")
        }
        2 => format!("return os.date(\"!%Y\", {})", wrong(&mut cx.rng)),
        _ => {
            let mut format = String::from("!");
            for _ in 0..1 + cx.rng.below(5) {
                format.push('%');
                format.push(pick(&mut cx.rng, b"aAbBcdHIjmMpSUwWxXyYzZ%") as char);
                format.push_str(pick(&mut cx.rng, &[" ", "-", ":", ""]));
            }
            format!("return os.date(\"{format}\", {time})")
        }
    }
}

pub(super) fn time(cx: &mut Cx) -> String {
    let field = |cx: &mut Cx, name: &str, low: i64, span: usize| {
        let value = match cx.rng.below(14) {
            0 => return String::new(),
            1 => choose(cx, &["\"x\"", "\"3\"", "1.5", "-1", "100", "true"]),
            _ => (low + cx.rng.below(span) as i64).to_string(),
        };
        format!("{name} = {value}, ")
    };
    let mut fields = field(cx, "year", 1970, 130);
    fields += &field(cx, "month", 0, 15);
    fields += &field(cx, "day", 0, 34);
    if cx.rng.chance(60) {
        fields += &field(cx, "hour", 0, 26);
        fields += &field(cx, "min", 0, 62);
        fields += &field(cx, "sec", 0, 62);
    }
    if cx.rng.chance(5) {
        return format!("return os.time({})", choose(cx, &["1", "\"x\"", "{}", "true"]));
    }
    format!("local t = os.time({{{fields}}}) return t, os.date(\"!%Y-%m-%d %H:%M:%S\", t or 0)")
}

/// Scenarios in which several of these work together.
pub(super) fn deep(cx: &mut Cx) -> (String, String) {
    match cx.rng.below(3) {
        0 => ("yield across".to_string(), yield_across(cx)),
        1 => ("metamethod".to_string(), metamethods(cx)),
        _ => ("load".to_string(), loadstring(cx)),
    }
}

fn metamethods(cx: &mut Cx) -> String {
    let lua52 = !cx.luau();
    if cx.rng.chance(30) {
        return if lua52 {
            choose(
                cx,
                &[
                    "local t = setmetatable({}, {__pairs = function(s) return function(_, k) if not k then return 1, s ~= nil end end, s, nil end}) local out = {} for k, v in pairs(t) do out[#out + 1] = {k, v} end return out",
                    "local t = setmetatable({}, {__ipairs = function(s) return function(_, i) if i < 3 then return i + 1, i end end, s, 0 end}) local out = {} for k, v in ipairs(t) do out[#out + 1] = {k, v} end return out",
                    "return pairs(setmetatable({}, {__pairs = function() return 1, 2, 3, 4 end}))",
                    "local t = setmetatable({1, 2, 3}, {__len = function() return 1 end}) return #t, rawlen(t), unpack_(t)",
                ],
            )
        } else {
            choose(
                cx,
                &[
                    "local t = setmetatable({}, {__iter = function(s) return next, {7, 8} end}) local out = {} for k, v in t do out[#out + 1] = {k, v} end return out",
                    "local t = setmetatable({}, {__iter = function() return 1 end}) for k in t do end",
                    "local t = setmetatable({}, {__iter = function() end}) for k in t do return 1 end return 2",
                    "local t = setmetatable({}, {__call = function(s, a, i) i = (i or 0) + 1 if i < 4 then return i end end}) local out = {} for i in t do out[#out + 1] = i end return out",
                    "local out = {} for i, v in {4, 5, 6} do out[#out + 1] = {i, v} end return out",
                    "local t = setmetatable({1, 2, 3}, {__len = function() return 1 end}) return #t, rawlen(t), unpack_(t)",
                    "local t = setmetatable({}, {__idiv = function() return 3 end}) return t // 2, 2 // t",
                ],
            )
        };
    }
    choose(
        cx,
        &[
            "local a = setmetatable({}, {__index = {x = 1}}) local b = setmetatable({}, {__index = a}) return b.x, b.y, rawget(b, \"x\")",
            "local store = {} local t = setmetatable({}, {__newindex = store}) t.a = 1 t.a = 2 return t, store",
            "local t = setmetatable({}, {__newindex = function(s, k, v) rawset(s, k, v * 2) end}) t.a = 4 t.a = 5 return t",
            "local t = setmetatable({}, {__index = function(s, k) return s[k .. \"x\"] end}) return t.a",
            "local t = {} setmetatable(t, {__index = t}) return t.a",
            "local a, b = O(1, \"eq\"), O(1, \"eq\") return a == b, a ~= b, a == 1, rawequal(a, b)",
            "local a, b = O(1, \"lt\"), O(2, \"lt\") return a < b, a > b",
            "local a, b = O(1, \"lt\"), O(2, \"lt\") return mk(pcall(function() return a <= b, a >= b end))",
            "local a, b = O(1, \"le\"), O(2, \"le\") return a <= b, a >= b",
            "local a = O(1, \"all\") return a + a, a - 1, 2 * a, a / a, a % 3, a ^ 2, -a, a .. \"s\", \"s\" .. a, a .. a",
            "local a = O(3, \"all\") return #a, a.field, a[1], a(1, nil), tostring(a), getmetatable(a)",
            "local a = O(\"v\", \"concat\") return 1 .. a, a .. 2.5, \"x\" .. \"y\" .. a .. \"z\"",
            "local f = setmetatable({}, {__call = setmetatable({}, {__call = function() return 1 end})}) return f()",
            "local a = O(1, \"add\") return 1 + a, a + \"2\", a + nil",
            "local t = setmetatable({}, {__tostring = function() return \"named\" end, __name = \"N\"}) return tostring(t)",
        ],
    )
}
