//! The parser accepts Luau's syntax and rejects what Luau rejects.

use lumen_luau::parser::parse;

fn ok(src: &str) {
    if let Err(e) = parse(src.as_bytes(), "t") {
        panic!("{src:?}: line {}: {}", e.line, e.msg);
    }
}

fn bad(src: &str, msg: &str) {
    match parse(src.as_bytes(), "t") {
        Ok(_) => panic!("{src:?} parsed"),
        Err(e) => assert!(e.msg.contains(msg), "{src:?}: {}", e.msg),
    }
}

#[test]
fn statements() {
    ok("local x = 1 x += 2 x //= 3 x ..= 'a'");
    ok("for i = 1, 10, 2 do if i % 2 == 0 then continue end end");
    ok("for k, v in t do print(k, v) end");
    ok("repeat local y = 1 until y");
    ok("local function f(a: number, ...: string): (number, string) return a, ... end");
    ok("function a.b.c:m() return self end");
    ok("@native function f() end @[deprecated {use = 'g'}] local function h() end");
    ok("local continue = 1 continue = 2");
    ok("type A<T = number> = { [string]: T, read x: number, f: (T) -> () } export type B = A<string> | nil");
    ok("type function gen(t) return t end");
    ok("local v = if a then b elseif c then d else e");
    ok("local s = `a {x} b {y + 1} c`");
    ok("local t = {1, 2; x = 3, [4] = 5}");
    ok("local n = 0x_ff + 0b1010 + 1_000 + .5 + 1e-3");
    ok("local x = (y :: any) :: number");
}

#[test]
fn errors() {
    bad("x = ", "Expected identifier when parsing expression");
    bad("break", "break statement must be inside a loop");
    bad("@foo function f() end", "Invalid attribute");
    bad("local function f() return ... end", "Cannot use '...' outside of a vararg function");
    bad("f() x", "Incomplete statement");
}

/// Every vendored conformance script parses.
#[test]
fn conformance_scripts_parse() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/conformance");
    let mut failures = Vec::new();
    let mut n = 0;
    for e in std::fs::read_dir(&dir).unwrap() {
        let p = e.unwrap().path();
        if p.extension().is_none_or(|x| x != "luau") {
            continue;
        }
        n += 1;
        let src = std::fs::read(&p).unwrap();
        if let Err(err) = parse(&src, "t") {
            failures.push(format!("{}:{}: {}", p.file_name().unwrap().to_string_lossy(), err.line, err.msg));
        }
    }
    assert!(n > 50);
    assert!(failures.is_empty(), "{} of {n} failed:\n{}", failures.len(), failures.join("\n"));
}
