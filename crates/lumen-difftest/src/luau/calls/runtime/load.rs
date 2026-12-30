//! `load`, `loadstring`, packages and `string.dump`.

use super::super::values::*;
use super::super::Cx;
use super::choose;

const SOURCES: &[&[u8]] = &[
    b"return 1, 2",
    b"return ...",
    b"local a, b = ... return (a or 0) + 1, b",
    b"return zz_absent",
    b"return math.max(3, 4), string.rep('x', 3)",
    b"syntax error here",
    b"return (",
    b"x = = 1",
    b"return 'unfinished",
    b"--[[ unfinished",
    b"",
    b"   -- nothing",
    b"error('P:in chunk', 0)",
    b"error({1})",
    b"local t = nil return t.x",
    b"local a = {} return a.b.c",
    b"return 1 + {}",
    b"nothing()",
    b"for i = 1 do end",
    b"return 3x",
    b"local function f() return f end return type(f())",
    b"break",
    b"return 1; return 2",
    b"\n\nlocal x\nreturn x()",
    b"return \"\\q\"",
    b"end",
];

const CHUNK_NAMES: &[&[u8]] = &[
    b"=chunk",
    b"@file.lua",
    b"plain name",
    b"=",
    b"@",
    b"=a chunk name that is very much longer than the sixty characters that are kept of it",
    b"@some/very/long/path/to/a/file/that/goes/on/and/on/and/on/and/on/name.lua",
    b"first line\nsecond line",
    b"a string that is longer than the space there is for it in a message, so it is cut",
];

/// The loaded function is run; a source that does not compile raises its message.
fn run(load: String, args: &str) -> String {
    format!("local f, e = {load} if not f then error(e, 0) end return f({args})")
}

pub(in super::super) fn loadstring(cx: &mut Cx) -> String {
    let source = quote(pick(&mut cx.rng, SOURCES));
    let name = if cx.rng.chance(50) { format!(", {}", quote(pick(&mut cx.rng, CHUNK_NAMES))) } else { String::new() };
    match cx.rng.below(10) {
        0 => run(format!("loadstring({})", wrong(&mut cx.rng)), ""),
        1 => format!("local f, e = loadstring({source}{name}) return type(f), type(e)"),
        _ => run(format!("loadstring({source}{name})"), choose(cx, &["", "1", "5, \"b\""]).as_str()),
    }
}

pub(in super::super) fn load(cx: &mut Cx) -> String {
    let source = quote(pick(&mut cx.rng, SOURCES));
    let name = quote(pick(&mut cx.rng, CHUNK_NAMES));
    match cx.rng.below(10) {
        // A reader that never ends the text would be asked for ever.
        0 => run(format!("load({})", wrong(&mut cx.rng).replace("function() return 1 end", "\"\"")), ""),
        1 => run(format!("load({source})"), "7"),
        2 => run(format!("load({source}, {name}, {})", choose(cx, &["\"t\"", "\"bt\"", "\"b\"", "\"x\"", "nil", "5"])), ""),
        3 => run(format!("load({source}, {name}, \"t\", {{zz_absent = 11, math = math, string = string, error = error}})"), ""),
        4 => run(
            "load((function() local parts, i = {\"return \", \"1\", \" + \", \"2\"}, 0 return function() i = i + 1 return parts[i] end end)(), \"=reader\")".to_string(),
            "",
        ),
        5 => run(format!("load(function() return {} end)", choose(cx, &["nil", "\"\"", "{}", "error(\"P:reader\", 0)", "true"])), ""),
        6 => "local env = {} local f = load(\"v = 1 return _ENV\", \"=e\", \"t\", env) return f() == env, env".to_string(),
        _ => run(format!("load({source}, {name})"), "1, 2"),
    }
}
