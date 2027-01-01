//! The parser accepts Luau's syntax and rejects what Luau rejects.

use lumen_luau::parser::{parse, parse_as};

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
fn resolves_late_aliases_and_keeps_field_and_function_names() {
    use lumen_luau::ast::{ExprKind, Stat, TypeAnn};
    let src = b"function a.b:c(x: Alias) return {key = self.value} end type Alias = number";
    let main = parse(src, "m").unwrap();
    let Stat::Function { func, target, .. } = &main.body.stats[0] else { panic!() };
    assert_eq!(&*func.name, "c");
    assert_eq!(func.param_types, [TypeAnn::Table, TypeAnn::Number]);
    let ExprKind::Index(base, key) = &target.kind else { panic!() };
    assert!(matches!(&key.kind, ExprKind::Str(s) if &**s == b"c"));
    let ExprKind::Index(_, key) = &base.kind else { panic!() };
    assert!(matches!(&key.kind, ExprKind::Str(s) if &**s == b"b"));
}

#[test]
fn restores_bindings_after_nested_shadowing() {
    use lumen_luau::ast::{ExprKind, Stat};
    let src = b"local x, y = 1, 2 do local x = 3 local x = x local function f(y) return x, y end end return x, y";
    let main = parse(src, "m").unwrap();
    let Stat::Return { exprs, .. } = &main.body.stats[2] else { panic!() };
    assert!(matches!(exprs[0].kind, ExprKind::Local(0)));
    assert!(matches!(exprs[1].kind, ExprKind::Local(1)));
    assert!(main.locals[3].captured);
}

#[test]
fn short_and_long_locals_restore_after_shadowing_and_capture() {
    use lumen_luau::ast::{ExprKind, Stat, UpvalSource};
    let src = b"local A, z, _, aa = 1, 2, 3, 4
        do
            local A, aa = A, aa
            local function f(z) return A, aa, z, _, a end
        end
        return A, z, _, aa, a, f";
    for lua in [false, true] {
        let main = parse_as(src, "m", lua).unwrap();
        let Stat::Do(block) = &main.body.stats[1] else { panic!() };
        let Stat::Local { exprs, .. } = &block.stats[0] else { panic!() };
        assert!(matches!(exprs[0].kind, ExprKind::Local(0)));
        assert!(matches!(exprs[1].kind, ExprKind::Local(3)));
        let Stat::LocalFunction { func, .. } = &block.stats[1] else { panic!() };
        let sources: Vec<_> = func.upvals.iter().map(|p| p.1).collect();
        assert_eq!(sources, [UpvalSource::Local(4), UpvalSource::Local(5), UpvalSource::Local(2)]);
        let Stat::Return { exprs, .. } = &main.body.stats[2] else { panic!() };
        for (i, expr) in exprs[..4].iter().enumerate() {
            assert!(matches!(expr.kind, ExprKind::Local(id) if id as usize == i));
        }
        assert!(matches!(&exprs[4].kind, ExprKind::Global(n) if &**n == "a"));
        assert!(matches!(&exprs[5].kind, ExprKind::Global(n) if &**n == "f"));
    }
    bad("local _ = 1 type function g() return _ end", "cannot reference outer local '_'");
    assert!(parse_as(b"return goto", "m", true).is_err());
    ok("return goto");
}

#[test]
fn errors() {
    bad("x = ", "Expected identifier when parsing expression");
    bad("break", "break statement must be inside a loop");
    bad("@foo function f() end", "Invalid attribute");
    bad("local function f() return ... end", "Cannot use '...' outside of a vararg function");
    bad("f() x", "Incomplete statement");
}

/// Sources with what the reference answers: the line and message, or nothing for a chunk that parses.
#[test]
fn messages_of_the_reference() {
    let cases: &[(&str, &str)] = &[
        ("x = 1 8", "1: Expected identifier when parsing expression, got '8'"),
        ("local x = f [[\na\nb]] (1)", ""),
        ("local x = f \"a\\\nb\" (1)", ""),
        ("local x = f [[\na]]\n(1)", "3: Ambiguous syntax: this looks like an argument list for a function call, but could also be a start of new statement; use ';' to separate statements"),
        ("local x: (V) : V = 1", "1: Return types in function type annotations are written after '->' instead of ':'"),
        ("type T = A<(V) : V>", "1: Return types in function type annotations are written after '->' instead of ':'"),
        ("local x: ()\n", "1: Expected '->' after '()' when parsing function type; did you mean 'nil'?"),
        ("local function f(a: (V)): V return a end", ""),
        ("type T<U... = local> = V", "1: Expected type, got 'local'"),
        ("type T<U... = V\n> = V", "1: Expected type pack after '=', got type"),
        ("do export\nlocal x = 1 end", "1: 'export' may only be applied to top-level statements"),
        ("x = f( 1 8)", "1: Expected ')' (to close '(' at column 6), got '8'"),
        ("x = (1 0b1)", "1: Expected ')' (to close '(' at column 5), got '0b1'"),
        ("x = (1 'a')", "1: Expected ')' (to close '(' at column 5), got \"a\""),
        ("x = (1 [[a]])", "1: Expected ')' (to close '(' at column 5), got \"a\""),
        ("x = (1 `a`)", "1: Expected ')' (to close '(' at column 5), got `a`"),
        ("x = (1 @native)", "1: Expected ')' (to close '(' at column 5), got 'native'"),
        ("x = $", "1: Expected identifier when parsing expression, got '$'"),
        ("x = \"abc", "1: Malformed string; did you forget to finish it?"),
        ("x = 1 --[[", "1: Expected identifier when parsing expression, got unfinished comment"),
        ("do\n x()\n", "3: Expected 'end' (to close 'do' at line 1), got <eof>"),
        ("while x do", "1: Expected 'end' (to close 'do' at column 9), got <eof>"),
        ("if a then else", "1: Expected 'end' (to close 'else' at column 11), got <eof>"),
        ("x = {1", "1: Expected '}' (to close '{' at column 5), got <eof>"),
        ("x = {a=1 b=2}", "1: Expected ',' after table constructor element"),
        ("x = (a=1)", "1: Expected ')' (to close '(' at column 5), got '='; did you mean to use '{' when defining a table?"),
        ("x = x\0<", ""),
        ("x = 0x7fffffffffffffffff", ""),
        ("x = 1..", "1: Malformed number"),
        ("return 3x", "1: Malformed number"),
        ("f`abc`", "1: Incomplete statement: expected assignment or a function call"),
        (":: top", "1: Expected identifier when parsing expression, got '::'"),
        ("#!lua\nx = 1", "1: Expected identifier when parsing expression, got '#'"),
        ("type F = (...number) -> ()", ""),
        ("type F = (string, ...any) -> (...any)", ""),
        ("type F = <T...>(T...) -> T...", ""),
        ("type F = (a: number, ...string) -> ()", ""),
        ("type T<A, B... = ...number> = { read [string]: A, [\"k\"]: typeof(x) }", ""),
        ("type T = | 'a' | true | nil", ""),
        ("type T = A | B & C", "1: Mixing union and intersection types is not allowed; consider wrapping in parentheses."),
        ("type T = ()", "1: Expected '->' after '()' when parsing function type; did you mean 'nil'?"),
        ("type T = {number, string}", "1: Expected '}' (to close '{' at column 10), got ','"),
        ("x = a :: any :: number", "1: Expected identifier when parsing expression, got '::'"),
        ("while x do continue x() end", "1: Expected 'end' (to close 'do' at column 9), got 'x'"),
        ("do return;; end", "1: Expected 'end' (to close 'do' at column 1), got ';'"),
        ("type = 1 export = type continue = export(continue)", ""),
        ("continue", "1: continue statement must be inside a loop"),
        ("f() += 1", "1: Expected identifier when parsing expression, got '+='"),
        ("a.b. 1 = 2", "1: Expected identifier, got '1'"),
        ("local and = 1", "1: Expected identifier when parsing variable name, got 'and'"),
        ("x = f(a,)", "1: Expected expression after ',' but got ')' instead"),
        ("x = a && b", "1: Unexpected '&&'; did you mean 'and'?"),
        ("x = a != b", "1: Unexpected '!='; did you mean '~='?"),
        ("x = !a", "1: Unexpected '!'; did you mean 'not'?"),
        ("x = `a{1}b", "1: Malformed interpolated string; did you forget to add a '`'?"),
        ("x = `a{1", "1: Malformed interpolated string; did you forget to add a '}'?"),
        ("x = `{x y}`", "1: Malformed interpolated string, got 'y'"),
        ("x = `{{`", "1: Double braces are not permitted within interpolated strings; did you mean '\\{'?"),
        ("x = '\\u{110000}'", "1: String literal contains malformed escape sequence"),
        ("@[] function f() end", "1: Attribute list cannot be empty"),
        ("@native local x", "1: Expected 'function' after local declaration with attribute, but got 'x' instead"),
        ("@debugnoinline function f() end", "1: Invalid attribute '@debugnoinline'"),
        ("\nexport\nconst\nfunction f() end", "2: 'export' must be followed by an identifier or 'function'"),
        ("export local function f() end", "1: 'export' must be followed by an identifier or 'function'; try removing 'local'"),
        ("export local x = 1\nreturn x", "2: Exporting values is not compatible with top-level return (export/return conflict)"),
        ("local x function f() type function g() return x end end", "1: Type function cannot reference outer local 'x'"),
        ("@", "1: Attribute name is missing"),
        ("@ % true", "1: Attribute name is missing"),
        ("x = @8\n_9", "1: Attribute name is missing"),
        ("const A = 1\n@ native\nlocal function", "2: Attribute name is missing"),
        ("@ deprecated for ( ( ) end", "1: Attribute name is missing"),
        ("@ [native] function f() end", "1: Attribute name is missing"),
        ("@native @ function f() end", "1: Attribute name is missing"),
        ("f(@)", "1: Attribute name is missing"),
        ("x = (1 @)", "1: Expected ')' (to close '(' at column 5), got ''"),
        ("a.@", "1: Expected identifier, got ''"),
        ("local @", "1: Expected identifier when parsing variable name, got ''"),
        ("@[@]", "1: Expected identifier when parsing attribute name, got ''"),
        ("type T = @", "1: attributes are not allowed in declaration context"),
    ];
    for &(src, expected) in cases {
        let got = parse(src.as_bytes(), "t").err().map(|e| format!("{}: {}", e.line, e.msg)).unwrap_or_default();
        assert_eq!(got, expected, "{src:?}");
    }
}

#[test]
fn lua_syntax() {
    let accepts = |src: &str| parse_as(src.as_bytes(), "t", true).is_ok();
    for src in [";;", "while x do break x() end", "f\n(x)", "local i = 0\n::top::\ngoto top"] {
        assert!(accepts(src), "{src:?}");
    }
    for src in ["x = 1..", "local i = 0\n:: top", "local goto = 1", "x = `a` f`b`", "#!lua\nx = 1"] {
        assert!(!accepts(src), "{src:?}");
    }
}

fn names(n: usize) -> String {
    (1..=n).map(|i| format!("a{i}")).collect::<Vec<_>>().join(",")
}

/// `n` copies of `item`, with `#` counting from 1.
fn many(n: usize, item: &str) -> String {
    (1..=n).map(|i| item.replace('#', &i.to_string()) + " ").collect()
}

fn too_many_locals(src: &str, name: &str) {
    bad(src, &format!("Out of local registers when trying to allocate {name}: exceeded limit 200"));
}

#[test]
fn parameters_and_lists_of_locals_are_limited() {
    ok(&format!("local function f({}) end", names(200)));
    too_many_locals(&format!("local function f({}) end", names(201)), "a201");
    too_many_locals(&format!("local t = {{}} function t:m({}) end", names(200)), "a200");
    too_many_locals(&format!("local {} = f()", names(201)), "a201");
    too_many_locals(&format!("for {} in x do end", names(201)), "a201");
    ok(&format!("local {} = 1", names(256)));
    ok(&many(101, "local a#, b# = f()"));
    bad(&format!("local {} = f()", names(255)), "Exceeded result count limit; simplify the code to compile");
    for src in [format!("local {} = f()", names(256)), format!("local function f({}) end", names(256))] {
        bad(&src, "Out of registers when trying to allocate 256 registers: exceeded limit 255");
    }
    bad(&format!("for {} in x do end", names(253)), "Out of registers when trying to allocate 253 registers");
}

#[test]
fn a_local_is_in_use_until_the_last_statement_that_refers_to_it() {
    let declare = format!("local {} = g() ", names(200));
    let used = many(200, "g(a#)");
    let next = "local c = g() g(c) ";
    ok(&format!("{declare}{used}{next}"));
    ok(&format!("{declare}while x do {used} end {next}"));
    too_many_locals(&format!("{declare}{next}{used}"), "c");
    too_many_locals(&format!("{declare}while x do {used}{next} end"), "c");
    too_many_locals(&format!("{declare}{}{next}", many(200, "g(function() return a# end)")), "c");
    let params = names(150);
    let more = many(60, "local b# = g()") + &many(60, "g(b#)");
    too_many_locals(&format!("local function f({params}) {} {more} end", many(150, "g(a#)")), "b51");
    ok(&format!("local {params} = f() {} {more}", many(150, "g(a#)")));
}

#[test]
fn lua_limits() {
    let error = |src: &str| parse_as(src.as_bytes(), "t", true).err().map(|e| e.msg);
    let locals = "too many local variables (limit is 200)";
    for src in [
        many(200, "local a#"),
        many(300, "do local a# end"),
        many(196, "local a#") + "for i = 1, 2 do end",
        many(195, "local a#") + "for k, v in x do end",
    ] {
        assert_eq!(error(&src), None, "{src:?}");
    }
    for src in [
        many(201, "local a#"),
        many(201, "local a# = 1"),
        format!("local function f({}) end", names(201)),
        many(197, "local a#") + "for i = 1, 2 do end",
        many(196, "local a#") + "for k, v in x do end",
        many(200, "local a#") + "local function f() end",
    ] {
        assert_eq!(error(&src).as_deref(), Some(locals), "{src:?}");
    }
    let upvalues = |more: usize, global: &str| {
        let used: String = (1..=150).map(|i| format!("x = a{i} ")).chain((1..=more).map(|i| format!("x = b{i} "))).collect();
        let inner: Vec<String> = (1..=more).map(|i| format!("b{i}")).collect();
        format!(
            "local x local {} local function f() local {} local function h() local x {used}{global} end end",
            names(150),
            inner.join(",")
        )
    };
    let too_many = Some("too many upvalues (limit is 255)");
    assert_eq!(error(&upvalues(105, "")), None);
    assert_eq!(error(&upvalues(106, "")).as_deref(), too_many);
    assert_eq!(error(&upvalues(105, "y = 1")).as_deref(), too_many);
}

#[test]
fn lua_tokens() {
    let accepts = |src: &str| parse_as(src.as_bytes(), "t", true).is_ok();
    for src in [r#"x = "\a\b\f\n\r\t\v\\\"\'\x41\65""#, "x = \"\\z  \n a\"", "x = \"\\\n\"", r#"x = "\u{41}""#] {
        assert!(accepts(src), "{src:?}");
    }
    for src in ["x = 1or 2", "x = 1g = 2", "x = 6 _ = 1", "x = 0x1g = 1", "x = 0x1p+4", "x = 0XAp-2"] {
        assert!(accepts(src), "{src:?}");
    }
    for src in [r#"x = "\q""#, r#"x = "\ ""#, r#"x = "\/""#] {
        let got = parse_as(src.as_bytes(), "t", true).err().map(|e| e.msg);
        assert_eq!(got.as_deref(), Some("invalid escape sequence"), "{src:?}");
    }
    for src in ["x = 6_", "x = 1__0", "x = 0x_1", "x = 0b1", "x = 1_000", "x = 0x1_", "x = 1and 2", "x = 1end", "x = 0x"] {
        assert!(!accepts(src), "{src:?}");
    }
}

#[test]
fn locals_declared_together_keep_their_registers() {
    let pairs = |n: usize| "local a, b = f() x = a ".repeat(n);
    ok(&pairs(127));
    ok(&format!("do {} end {}", pairs(127), pairs(127)));
    bad(&pairs(128), "Out of registers when trying to allocate 2 registers: exceeded limit 255");
    ok(&"local a = f() x = a ".repeat(300));
}

#[test]
fn only_locals_that_take_a_register_are_limited() {
    let locals = |value: &str| {
        let names: String = (0..201).map(|i| format!("local v{i} = {value} ")).collect();
        let uses: String = (0..201).map(|i| format!("print(v{i}) ")).collect();
        names + &uses
    };
    ok(&locals("1"));
    ok(&"local x = f() ".repeat(300));
    bad(&locals("f()"), "Out of local registers when trying to allocate v200: exceeded limit 200");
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

#[test]
fn nested_functions_reuse_captures_and_restore_shadowed_locals() {
    use lumen_luau::ast::{ExprKind, Stat, UpvalSource};
    let src = b"local x = 1
        do
            local x = 2
            local function f()
                return function() return x, x end
            end
        end
        return x";
    let main = parse(src, "m").unwrap();
    let Stat::Do(block) = &main.body.stats[1] else { panic!() };
    let Stat::LocalFunction { func, .. } = &block.stats[1] else { panic!() };
    assert_eq!(func.upvals.len(), 1);
    assert_eq!(func.upvals[0].1, UpvalSource::Local(1));
    let Stat::Return { exprs, .. } = &func.body.stats[0] else { panic!() };
    let ExprKind::Function(inner) = &exprs[0].kind else { panic!() };
    assert_eq!(inner.upvals.len(), 1);
    assert_eq!(inner.upvals[0].1, UpvalSource::Upval(0));
    assert_eq!(&*inner.upvals[0].0, "x");
    let Stat::Return { exprs, .. } = &main.body.stats[2] else { panic!() };
    assert!(matches!(exprs[0].kind, ExprKind::Local(0)));
    assert!(!main.locals[0].captured);
    assert!(main.locals[1].captured);
}

#[test]
fn precedence_and_lines_survive_literal_and_identifier_operands() {
    use lumen_luau::ast::{BinOp, ExprKind, Stat, UnOp};
    let src = b"local x = 1\nreturn -2^2, 2^3^2, 7-2-1, x\n + x * x, not x :: boolean, x .. x .. x, f 's', `{x}`";
    for lua in [false, true] {
        let main = parse_as(src, "m", lua).unwrap();
        let Stat::Return { exprs, .. } = &main.body.stats[1] else { panic!() };
        for (expr, expected) in exprs.iter().zip([-4.0, 512.0, 4.0]) {
            assert!(matches!(expr.kind, ExprKind::Num(n) if n == expected));
        }
        let ExprKind::Bin(BinOp::Add, l, r) = &exprs[3].kind else { panic!() };
        assert_eq!((exprs[3].line, l.line, r.line), (3, 2, 3));
        assert!(matches!(r.kind, ExprKind::Bin(BinOp::Mul, ..)));
        let ExprKind::Un(UnOp::Not, inside) = &exprs[4].kind else { panic!() };
        assert!(matches!(inside.kind, ExprKind::Local(0)));
        let ExprKind::Bin(BinOp::Concat, _, rhs) = &exprs[5].kind else { panic!() };
        assert!(matches!(rhs.kind, ExprKind::Bin(BinOp::Concat, ..)));
        let ExprKind::Call(_, args) = &exprs[6].kind else { panic!() };
        assert!(matches!(&args[0].kind, ExprKind::Str(s) if &**s == b"s"));
        assert!(matches!(exprs[7].kind, ExprKind::Interp(..)));
    }
    bad("return a + b || c", "did you mean 'or'");
    bad("type S = `{x}`", "Interpolated string literals cannot be used as types");
    bad("return f '\\xQ0'", "malformed escape sequence");
}

#[test]
fn jumps_cross_empty_blocks_and_singletons_keep_their_grammar() {
    ok("do do goto finish end end\n::finish::\nreturn 1");
    bad("do goto finish end\nlocal x = 1\n::finish::\nreturn x", "jumps into the scope of local 'x'");
    bad("do goto missing end", "no visible label 'missing'");
    ok("local a, b = 1, 2; f(a, b); return { b = a; }");
    ok("return f(x), g 'text', h {x}, a.b[c]:method(x), x :: number");
    bad("f(x,)", "Expected expression after ','");
    bad("return a\n(b)", "Ambiguous syntax");
    bad("return x && y", "did you mean 'and'");
}
