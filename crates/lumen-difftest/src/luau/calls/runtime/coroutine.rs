use super::super::values::*;
use super::super::Cx;
use super::choose;

pub(in super::super) fn co_create(cx: &mut Cx) -> String {
    match cx.rng.below(6) {
        0 => format!("return coroutine.create({})", wrong(&mut cx.rng)),
        1 => "local co = coroutine.create(math.abs) return type(co), coroutine.resume(co, -3)".to_string(),
        2 => "return coroutine.create()".to_string(),
        _ => format!("local co = coroutine.create({}) return co, coroutine.status(co)", function(&mut cx.rng)),
    }
}

pub(in super::super) fn co_resume(cx: &mut Cx) -> String {
    let (a, b) = (plain(&mut cx.rng), plain(&mut cx.rng));
    match cx.rng.below(8) {
        0 => format!("return coroutine.resume({})", wrong(&mut cx.rng)),
        1 => format!("local co = coroutine.create({}) return {{mk(coroutine.resume(co, {a}, {b}))}}, {{mk(coroutine.resume(co))}}, coroutine.status(co)", function(&mut cx.rng)),
        2 => "local co co = coroutine.create(function() return mk(coroutine.resume(co)) end) return coroutine.resume(co)".to_string(),
        3 => "local co = coroutine.create(function() local x return x.y end) local r = {mk(coroutine.resume(co))} return r, {mk(coroutine.resume(co))}".to_string(),
        4 => "local outer outer = coroutine.create(function() local inner = coroutine.create(function() return mk(coroutine.resume(outer)) end) return coroutine.resume(inner) end) return coroutine.resume(outer)".to_string(),
        _ => format!(
            "local co = coroutine.create(function(...) local c = coroutine.yield(select(\"#\", ...), ...) local d, e = coroutine.yield(c, c) return \"done\", d, e end) local log = {{}} log[1] = {{coroutine.resume(co, {a}, {b})}} log[2] = {{coroutine.resume(co, {b}, {a})}} log[3] = {{coroutine.resume(co, {a})}} log[4] = {{mk(coroutine.resume(co))}} return log"
        ),
    }
}

pub(in super::super) fn co_wrap(cx: &mut Cx) -> String {
    match cx.rng.below(6) {
        0 => format!("return coroutine.wrap({})", wrong(&mut cx.rng)),
        1 => "local f = coroutine.wrap(function() return 1 end) f() return f()".to_string(),
        2 => "local f = coroutine.wrap(function() local x x() end) return f()".to_string(),
        3 => "local f = coroutine.wrap(function() error({5}) end) return f()".to_string(),
        4 => "local f f = coroutine.wrap(function() return f() end) return f()".to_string(),
        _ => format!(
            "local f = coroutine.wrap(function(a) while true do a = coroutine.yield(a, type(a)) end end) return {{f({})}}, {{f({})}}, {{f()}}",
            plain(&mut cx.rng),
            plain(&mut cx.rng)
        ),
    }
}

pub(in super::super) fn co_status(cx: &mut Cx) -> String {
    match cx.rng.below(5) {
        0 => format!("return coroutine.status({})", wrong(&mut cx.rng)),
        1 => "local co co = coroutine.create(function() return coroutine.status(co) end) return coroutine.resume(co)".to_string(),
        2 => "local outer outer = coroutine.create(function() return coroutine.wrap(function() return coroutine.status(outer) end)() end) return coroutine.resume(outer)".to_string(),
        3 => "local co = coroutine.create(function() coroutine.yield() error(\"P:x\", 0) end) local a = coroutine.status(co) coroutine.resume(co) local b = coroutine.status(co) coroutine.resume(co) return a, b, coroutine.status(co)".to_string(),
        _ => "return coroutine.status()".to_string(),
    }
}

pub(in super::super) fn co_yield(cx: &mut Cx) -> String {
    let args: Vec<_> = (0..cx.rng.below(4)).map(|_| plain(&mut cx.rng)).collect();
    let args = args.join(", ");
    let sent = if args.is_empty() { String::new() } else { format!(", {args}") };
    match cx.rng.below(3) {
        0 => yield_across(cx),
        _ => format!("local co = coroutine.create(function() local function deep(n) if n == 0 then return coroutine.yield({args}) end return deep(n - 1) end return deep(3) end) return {{coroutine.resume(co)}}, {{coroutine.resume(co{sent})}}"),
    }
}

/// A yield from inside something that may or may not let it pass.
pub(super) fn yield_across(cx: &mut Cx) -> String {
    let inner = choose(
        cx,
        &[
            "return pcall(function() local x = coroutine.yield(1) return x end)",
            "return xpcall(function() return coroutine.yield(1) end, function(m) return marked(m) end)",
            "local t = setmetatable({}, {__add = function() return coroutine.yield(1) end}) return t + 1",
            "local t = setmetatable({}, {__index = function() return coroutine.yield(1) end}) return t.x",
            "local t = setmetatable({}, {__concat = function() return coroutine.yield(1) end}) return t .. \"\"",
            "local t = {3, 2, 1} table.sort(t, function(a, b) coroutine.yield(1) return a < b end) return t",
            "return string.gsub(\"ab\", \".\", function(c) return coroutine.yield(c) end)",
            "local n = 0 for v in function() n = n + 1 if n < 3 then return coroutine.yield(n) end end do end return n",
            "local t = setmetatable({}, {__eq = function() return coroutine.yield(1) end}) return t == setmetatable({}, getmetatable(t))",
            "local t = setmetatable({}, {__lt = function() return coroutine.yield(1) end}) return t < t",
            "return select(2, pcall(pcall, coroutine.yield, 1))",
            "local t = setmetatable({}, {__len = function() return coroutine.yield(1) end}) return #t",
            "local t = setmetatable({}, {__call = function(_, x) return coroutine.yield(x) end}) return t(1)",
            "local t = setmetatable({}, {__tostring = function() return coroutine.yield(\"s\") end}) return tostring(t)",
        ],
    );
    format!("local co = coroutine.create(function() {inner} end) local a = {{mk(coroutine.resume(co))}} local b = {{mk(coroutine.resume(co, \"back\"))}} return a, b, coroutine.status(co)")
}

pub(in super::super) fn co_running(cx: &mut Cx) -> String {
    if !cx.luau() && cx.rng.chance(30) {
        return "local co, main = coroutine.running() return type(co), main, coroutine.status(co)".to_string();
    }
    choose(
        cx,
        &[
            "return coroutine.wrap(function() local co, main = coroutine.running() return type(co), main end)()",
            "local co co = coroutine.create(function() return coroutine.running() == co end) return coroutine.resume(co)",
            "return coroutine.wrap(function() return coroutine.status((coroutine.running())) end)()",
        ],
    )
}

pub(in super::super) fn co_isyieldable(cx: &mut Cx) -> String {
    choose(
        cx,
        &[
            "return coroutine.wrap(function() return coroutine.isyieldable() end)()",
            "return coroutine.wrap(function() local r table.sort({2, 1}, function(a, b) r = coroutine.isyieldable() return a < b end) return r end)()",
            "return coroutine.wrap(function() local r string.gsub(\"a\", \".\", function() r = coroutine.isyieldable() end) return r end)()",
            "return coroutine.wrap(function() return pcall(coroutine.isyieldable) end)()",
            "return coroutine.wrap(function() local t = setmetatable({}, {__index = function() return coroutine.isyieldable() end}) return t.x end)()",
        ],
    )
}

pub(in super::super) fn co_close(cx: &mut Cx) -> String {
    match cx.rng.below(8) {
        0 => format!("return coroutine.close({})", wrong(&mut cx.rng)),
        1 => "local co = coroutine.create(function() end) return coroutine.close(co), coroutine.status(co), mk(coroutine.resume(co))".to_string(),
        2 => "local co = coroutine.create(function() coroutine.yield() end) coroutine.resume(co) return coroutine.close(co), coroutine.status(co), coroutine.close(co)".to_string(),
        3 => "local co = coroutine.create(function() local x x() end) coroutine.resume(co) return mk(coroutine.close(co))".to_string(),
        4 => "local co = coroutine.create(function() error({3}) end) coroutine.resume(co) return coroutine.close(co)".to_string(),
        5 => "local co co = coroutine.create(function() return coroutine.close(co) end) return mk(coroutine.resume(co))".to_string(),
        6 => "local outer outer = coroutine.create(function() return coroutine.wrap(function() return coroutine.close(outer) end)() end) return mk(coroutine.resume(outer))".to_string(),
        _ => "return coroutine.close()".to_string(),
    }
}

pub(in super::super) fn co_finally(cx: &mut Cx) -> String {
    let body = choose(
        cx,
        &[
            "return 1",
            "coroutine.yield(2) return 3",
            "error(\"P:body\", 0)",
            "error({4})",
            "coroutine.yield()",
        ],
    );
    let finalizer = choose(
        cx,
        &[
            "function(...) log[#log + 1] = {select(\"#\", ...), ...} end",
            "function(a) log[#log + 1] = {type(a), a} return 9 end",
            "function() log[#log + 1] = \"ran\" error(\"P:final\", 0) end",
        ],
    );
    let end = choose(
        cx,
        &[
            "coroutine.resume(co)",
            "coroutine.resume(co) coroutine.resume(co)",
            "coroutine.resume(co) coroutine.close(co)",
            "coroutine.close(co)",
        ],
    );
    match cx.rng.below(8) {
        0 => format!("return coroutine.finally({})", wrong(&mut cx.rng)),
        1 => format!("return coroutine.finally(coroutine.create(print), {})", wrong(&mut cx.rng)),
        2 => "local co = coroutine.create(function() end) coroutine.resume(co) return coroutine.finally(co, print)".to_string(),
        3 => "local log = {} local co = coroutine.create(function() end) coroutine.finally(co, function() log[#log + 1] = 1 end) coroutine.finally(co, function() log[#log + 1] = 2 end) coroutine.resume(co) return log".to_string(),
        _ => format!("local log = {{}} local co = coroutine.create(function() {body} end) local added = coroutine.finally(co, {finalizer}) {end} return added, coroutine.status(co), log"),
    }
}
