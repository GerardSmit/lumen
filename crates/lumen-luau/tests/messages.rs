//! Results and error messages of the library functions, as real Luau 0.750 gives them.

mod common;

use common::*;
use lumen_luau::Value;

/// Run `src`, which starts on line 10 of the chunk, through `pcall` and describe what comes back.
fn outcome(src: &str) -> String {
    let mut rt = rt();
    let chunk = format!(
        "local function show(ok, ...)
            local out = {{}}
            for i = 1, select('#', ...) do
                local v = select(i, ...)
                out[i] = type(v) == 'string' and v or type(v) == 'number' and 'n:' .. tostring(v) or type(v)
            end
            return (ok and 'ok ' or 'error ') .. table.concat(out, ' ')
        end
        return show(pcall(function()
            {src}
        end))"
    );
    let f = rt.load(chunk.as_bytes(), "=test").unwrap_or_else(|e| panic!("{src}: {}", e.message()));
    let out = rt.call(&f, &[]).unwrap_or_else(|e| panic!("{src}: {}", e.message()));
    text(out.first().unwrap_or(&Value::Nil))
}

#[track_caller]
fn table(cases: &[(&str, &str)]) {
    let wrong: Vec<String> = cases
        .iter()
        .filter_map(|(src, want)| {
            let got = outcome(src);
            (got != *want).then(|| format!("{src}\n  got  {got}\n  want {want}"))
        })
        .collect();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn errors_of_the_vm_have_no_position() {
    table(&[
        ("rawset({}, nil, 1)", "error table index is nil"),
        ("rawset({}, 0/0, 1)", "error table index is NaN"),
        ("rawset(table.freeze({}), 1, 1)", "error attempt to modify a readonly table"),
        ("table.insert(table.freeze({}), 1)", "error attempt to modify a readonly table"),
        ("table.clear(table.freeze({}))", "error attempt to modify a readonly table"),
        ("setmetatable(table.freeze({}), {})", "error attempt to modify a readonly table"),
        ("next({}, 'none')", "error invalid key to 'next'"),
        ("table.sort({1, nil, 2})", "error attempt to compare nil < number"),
        ("table.sort({2, 1}, coroutine.yield)", "error attempt to yield across metamethod/C-call boundary"),
        ("tostring(setmetatable({}, {__tostring = 5}))", "error attempt to call a number value"),
        ("buffer.create(2^30 + 1)", "error memory allocation error: buffer too big (exceeds maximum of 1073741824 bytes)"),
    ]);
}

#[test]
fn errors_of_library_functions_have_a_position() {
    table(&[
        ("coroutine.resume('')", "error test:10: invalid argument #1 to 'resume' (thread expected, got string)"),
        ("coroutine.resume()", "error test:10: missing argument #1 to 'resume' (thread expected)"),
        ("coroutine.close()", "error test:10: missing argument #1 to 'close' (thread expected)"),
        (
            "return coroutine.wrap(function()
                return select(2, pcall(function() coroutine.close(coroutine.running()) end))
            end)()",
            "ok test:11: cannot close running coroutine",
        ),
        ("pcall()", "error test:10: missing argument #1"),
        ("xpcall(nil)", "error test:10: missing argument #2 to 'xpcall' (function expected)"),
    ]);
}

#[test]
fn missing_arguments() {
    table(&[
        ("coroutine.status()", "error test:10: missing argument #1 to 'status' (thread expected)"),
        ("setmetatable({})", "error test:10: missing argument #2 to 'setmetatable' (nil or table expected)"),
        ("setmetatable({}, 1)", "error test:10: invalid argument #2 to 'setmetatable' (nil or table expected, got number)"),
        ("select()", "error test:10: missing argument #1 to 'select' (number expected)"),
        ("return pcall(nil)", "ok boolean attempt to call a nil value"),
        ("return type(setmetatable({}, nil))", "ok table"),
        ("return coroutine.close(coroutine.create(print))", "ok boolean"),
        ("return coroutine.resume(coroutine.create(function(...) return ... end), 1, nil)", "ok boolean n:1 nil"),
    ]);
}

#[test]
fn arguments_are_checked_in_order() {
    table(&[
        ("string.byte({}, false, '')", "error test:10: invalid argument #1 to 'byte' (string expected, got table)"),
        ("bit32.lrotate('a', 'b')", "error test:10: invalid argument #2 to 'lrotate' (number expected, got string)"),
        ("bit32.rrotate(nil)", "error test:10: missing argument #2 to 'rrotate' (number expected)"),
        ("table.concat(nil, true)", "error test:10: invalid argument #2 to 'concat' (string expected, got boolean)"),
    ]);
}

#[test]
fn functions_without_a_name() {
    table(&[
        (
            "local next = ipairs({}) next(1)",
            "error test:10: missing argument #2 (number expected)",
        ),
        (
            "local next = ipairs({}) next(1, 1)",
            "error test:10: invalid argument #1 (table expected, got number)",
        ),
        (
            "local v = vector.create(1, 2, 3) return getmetatable(v).__index(1, 'x')",
            "error test:10: invalid argument #1 (vector expected, got number)",
        ),
    ]);
}

#[test]
fn error_with_a_number() {
    table(&[
        ("error(12.5)", "error test:10: 12.5"),
        ("error(12.5, 0)", "error n:12.5"),
        ("error(12.5, -1)", "error n:12.5"),
    ]);
}

#[test]
fn collectgarbage_options() {
    let only = "error test:10: collectgarbage must be called with 'count' or 'collect'";
    table(&[
        ("return collectgarbage('nooption')", only),
        ("return collectgarbage(1)", only),
        ("return collectgarbage('collect')", "ok "),
        ("return collectgarbage()", "ok "),
        ("return type(collectgarbage('count', 'x'))", "ok number"),
    ]);
}

#[test]
fn results() {
    table(&[
        ("return table.foreach({1}, function() end)", "ok "),
        ("return table.foreachi({1}, function() end)", "ok "),
        ("return table.foreachi({1}, function() return 2 end)", "ok n:2"),
        ("return math.modf(-1)", "ok n:-1 n:-0"),
        ("return math.modf(-1/0)", "ok n:-inf n:-0"),
        ("return math.noise(1000.7, 0.3)", "ok n:0.2150854766368866"),
    ]);
}

#[test]
fn debug_library() {
    table(&[
        (
            "local co = coroutine.create(function() coroutine.yield() end)
            coroutine.resume(co)
            return debug.info(co, 0, 'n')",
            "ok yield",
        ),
        ("debug.traceback(true)", "error test:10: invalid argument #1 to 'traceback' (string expected, got boolean)"),
        ("debug.traceback('', {})", "error test:10: invalid argument #2 to 'traceback' (number expected, got table)"),
        ("debug.info(1)", "error test:10: missing argument #2 to 'info' (string expected)"),
        ("return debug.info('1', 's') ~= nil", "ok boolean"),
    ]);
}

#[test]
fn call_metamethod_must_be_a_function() {
    let setup = "local t = setmetatable({}, {__call = setmetatable({}, {__call = print})})\n";
    for call in ["t()", "local o = {m = t} o:m()", "for _ in t do end"] {
        let got = outcome(&format!("{setup}{call}"));
        assert!(got.contains("attempt to") && got.starts_with("error "), "{call}: {got}");
    }
    let sorted = outcome(&format!("{setup}table.sort({{2, 1}}, t)"));
    assert!(sorted.ends_with("invalid argument #2 to 'sort' (function expected, got table)"), "{sorted}");
    let got = outcome(&format!("{setup}return pcall(t)"));
    assert_eq!(got, "ok boolean attempt to call a table value");
}

#[test]
fn a_missing_argument_is_blamed_in_order() {
    table(&[
        ("string.rep()", "error test:10: missing argument #1 to 'rep' (string expected)"),
        ("utf8.offset()", "error test:10: missing argument #1 to 'offset' (string expected)"),
        ("string.rep('a')", "error test:10: missing argument #2 to 'rep' (number expected)"),
        ("string.gsub('a', 'a')", "error test:10: missing argument #3 to 'gsub' (string/function/table expected)"),
        (
            "string.gsub('a', 'a', nil)",
            "error test:10: invalid argument #3 to 'gsub' (string/function/table expected, got nil)",
        ),
        ("string.pack('i10d', 1)", "error test:10: invalid argument #3 to 'pack' (number expected, got nil)"),
        ("string.pack('s')", "error test:10: invalid argument #2 to 'pack' (string expected, got nil)"),
        ("string.pack('i4 i4', 1)", "error test:10: invalid argument #3 to 'pack' (number expected, got nil)"),
    ]);
}

#[test]
fn what_only_lua_mode_changes() {
    table(&[
        ("return os.date('!%Od', 0)", "error test:10: invalid argument #1 to 'date' (invalid conversion specifier)"),
        ("return bit32.lshift(1.5, 23), bit32.band(3.5)", "ok n:8388608 n:3"),
        ("return string.format('%a', 1)", "error test:10: invalid option '%a' to 'format'"),
    ]);
}
