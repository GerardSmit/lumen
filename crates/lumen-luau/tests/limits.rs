//! Upstream's call limits (`LUAI_MAXCCALLS` for calls from Rust and coroutine resumes, with the
//! extra room an error handler gets) and function environments, which must behave the same in
//! every build profile.

mod common;
use common::*;
use lumen_luau::Value;

/// Run `src` as the main thread on a stack as large as the CLI's, so the nested native frames
/// of a debug build fit under the counted limits. Results are numbers (values stay on their
/// thread).
fn run(src: &'static str) -> Vec<Value> {
    on_stack(lumen_common::stack::MAIN_THREAD_STACK_SIZE, move || {
        let mut rt = rt();
        let f = rt.load(src.as_bytes(), "=limits").unwrap_or_else(|e| panic!("{}", e.message()));
        let r = rt.run_main(f, &[]).unwrap_or_else(|e| panic!("{}", e.message()));
        r.iter().map(Value::as_num).collect::<Vec<_>>()
    })
    .into_iter()
    .map(|x| x.map_or(Value::Nil, Value::Num))
    .collect()
}

#[test]
fn setfenv_replaces_the_environment_of_a_running_function() {
    let got = run(r#"
        X = 20
        local function f()
            local g = getfenv()
            setfenv(1, setmetatable({}, {__index = g}))
            X = X + 10
            return X, g.X
        end
        local a, b = f()
        local h = function() return Y end
        setfenv(h, {Y = 7})
        return a, b, h(), X
    "#);
    check(&got, &[n(30.0), n(20.0), n(7.0), n(20.0)]);
}

#[test]
fn nested_resumes_count_against_the_c_call_limit() {
    let got = run(r#"
        local count = 0
        local function foo()
            count += 1
            pcall(1)
            coroutine.wrap(foo)()
        end
        local ok, err = pcall(foo)
        assert(not ok and string.find(err, "C stack overflow"), err)
        return count
    "#);
    check(&got, &[n(200.0)]);
}

#[test]
fn xpcall_handler_runs_after_a_c_stack_overflow() {
    let got = run(r#"
        local depth = 0
        local t = setmetatable({}, {__index = function(self, k) depth += 1; return self[k] end})
        local inner, nested, resumed
        local ok, res = xpcall(function() return t.x end, function(e)
            inner = depth
            assert(string.find(e, "C stack overflow"), e)
            -- The handler gets an eighth more calls, then fails as upstream's hard limit does.
            depth = 0
            local ps, pe = pcall(function() return t.y end)
            assert(not ps and string.find(pe, "error in error handling"), pe)
            nested = depth
            local rs, re = coroutine.resume(coroutine.create(function() end))
            assert(not rs and string.find(re, "C stack overflow"), re)
            resumed = 1
            return 42
        end)
        assert(not ok)
        return res, resumed, inner > 1 and 1 or 0, nested > 1 and nested < 30 and 1 or 0
    "#);
    check(&got, &[n(42.0), n(1.0), n(1.0), n(1.0)]);
}

/// A host may run scripts on a thread whose stack ends before the counted limits are reached.
#[test]
fn a_small_stack_ends_nested_calls_with_an_error() {
    let nests = [
        "local function f() coroutine.wrap(f)() end return pcall(f)",
        "local function f() string.gsub('a', 'a', f) end return pcall(f)",
        "local function f() table.sort({2, 1}, function() f() return true end) end return pcall(f)",
        "local t = setmetatable({}, {}) getmetatable(t).__index = function(t, k) return t[k] end return pcall(function() return t.x end)",
        "local t = setmetatable({}, {}) getmetatable(t).__tostring = function(t) return tostring(t) end return pcall(tostring, t)",
        "local t = setmetatable({}, {}) getmetatable(t).__eq = function(a, b) return a == setmetatable({}, getmetatable(t)) end
         return pcall(function() return t == setmetatable({}, getmetatable(t)) end)",
        "local function f() error(setmetatable({}, {__tostring = f})) end
         local function g() return xpcall(f, function(e) return tostring(e) end) end return g()",
    ];
    for src in nests {
        on_stack(1 << 20, move || {
            let mut rt = rt();
            let f = rt.load(src.as_bytes(), "=nest").unwrap_or_else(|e| panic!("{}", e.message()));
            let r = rt.run_main(f, &[]).unwrap_or_else(|e| panic!("{}: {src}", e.message()));
            assert!(matches!(r.first(), Some(Value::Bool(_))), "{src}");
        });
    }
}

/// Sources that nest `n` deep, each in another construct.
const DEEP: &str = r#"
    local function rep(a, n, inner, b) return string.rep(a, n) .. inner .. string.rep(b or "", n) end
    local deep = {
        parens = function(n) return "return " .. rep("(", n, "1", ")") end,
        tables = function(n) return "return " .. rep("{a = {", n, "1", "}}") end,
        unary = function(n) return "return " .. rep("not ", n, "1") end,
        power = function(n) return "return " .. rep("1^", n, "1") end,
        sum = function(n) return "return " .. rep("a+", n, "a") end,
        both = function(n) return "return " .. rep("a and (b or ", n, "a", ")") end,
        blocks = function(n) return rep("do ", n, "", "end ") end,
        loops = function(n) return rep("while x do ", n, "", "end ") end,
        ifs = function(n) return rep("if x then else ", n, "", "end ") end,
        arms = function(n) return "if x then " .. rep("elseif x then ", n, "end") end,
        functions = function(n) return "return " .. rep("function() return ", n, "1", " end") end,
        calls = function(n) return "f" .. rep("()", n, "") end,
        methods = function(n) return "f" .. rep(":a()", n, "") end,
        fields = function(n) return "a" .. rep(".b", n, "") .. " = 1" end,
        keys = function(n) return "return " .. rep("a[", n, "1", "]") end,
        choices = function(n) return "return " .. rep("if a then b else ", n, "1") end,
        text = function(n) return "return " .. rep("`{", n, "1", "}`") end,
        types = function(n) return "local x: " .. rep("{(", n, "a", ")}") end,
        results = function(n) return "local x: " .. rep("() -> (", n, "a", ")") end,
    }
"#;

/// A chunk that nests too deep is an error of the compiler, not the end of the process.
#[test]
fn deep_nesting_is_an_error() {
    for (stack, depths) in [(1 << 20, "{10, 240, 990, 100000}"), (lumen_common::stack::MAIN_THREAD_STACK_SIZE, "{100000}")] {
        let src = format!(
            "{DEEP}
            local failed = 0
            for name, make in deep do
                for _, n in {depths} do
                    local f, e = loadstring(make(n))
                    if not f and string.find(e, 'Exceeded allowed recursion depth', 1, true) then failed += 1
                    else assert(n < 100000, name) end
                    if n == 10 then assert(f, name) end
                end
            end
            return failed"
        );
        on_stack(stack, move || {
            let mut rt = rt();
            let f = rt.load(src.as_bytes(), "=deep").unwrap_or_else(|e| panic!("{}", e.message()));
            let r = rt.run_main(f, &[]).unwrap_or_else(|e| panic!("{}", e.message()));
            assert!(matches!(r.first(), Some(Value::Num(n)) if *n >= 19.0));
        });
    }
}

/// Lua limits how deep a chunk nests, and not how long a chain is.
#[test]
fn chains_of_lua_end_with_the_stack() {
    const SRC: &str = "
        local fits, n = {}, ...
        for name, src in pairs {
            sum = 'return ' .. string.rep('a + ', n) .. '1',
            calls = 'f' .. string.rep('()', n),
            fields = 'a' .. string.rep('.b', n) .. ' = 1',
            arms = 'if a then ' .. string.rep('elseif a then ', n) .. 'end',
        } do fits[#fits + 1] = load(src) and name or nil end
        assert(not load('return ' .. string.rep('(', 201) .. '1' .. string.rep(')', 201)))
        assert(load('return ' .. string.rep('(', 150) .. '1' .. string.rep(')', 150)) or n ~= 3000)
        return #fits";
    // How many of the four fit is only said where the stack surely has room, or has none.
    for (stack, length, fit) in [
        (lumen_common::stack::MAIN_THREAD_STACK_SIZE, 3_000, 4..5),
        (lumen_common::stack::MAIN_THREAD_STACK_SIZE, 300_000, 0..5),
        (1 << 20, 300_000, 0..2),
        (1 << 20, 1_000, 1..5),
    ] {
        on_stack(stack, move || {
            let mut rt = rt();
            rt.open_lua();
            let f = rt.load(SRC.as_bytes(), "=chains").unwrap_or_else(|e| panic!("{}", e.message()));
            let r = rt.run_main(f, &[Value::Num(f64::from(length))]).unwrap_or_else(|e| panic!("{}", e.message()));
            assert!(matches!(r.first(), Some(Value::Num(n)) if fit.contains(&(*n as i32))), "{length} on {stack}");
        });
    }
}

/// Each part of a chain puts all before it a level down, so chains inside each other make a tree far deeper
/// than what is around any place in the source.
#[test]
fn chains_in_each_other_end_with_the_stack() {
    for (lua, levels) in [(false, 400), (true, 180)] {
        on_stack(1 << 20, move || {
            let mut rt = rt();
            if lua {
                rt.open_lua();
            }
            for before in ["return ", "local a = 1 local b = ", "a.b = "] {
                for part in ["+a", " and a", "..a", ".a", "()"] {
                    let source = (0..levels).fold("a".to_string(), |all, _| format!("({all}{})", part.repeat(500)));
                    let message = rt.load(format!("{before}{source}").as_bytes(), "=t").expect_err(part).message();
                    assert!(["recursion depth", "C levels"].iter().any(|m| message.contains(m)), "{before}{part}: {message}");
                }
                // Parts next to each other do not add up.
                let list = vec!["(a+a+(a.b.c))"; 3000].join(",");
                rt.load(format!("{before}{{{list}}}").as_bytes(), "=t").unwrap_or_else(|e| panic!("{}", e.message()));
            }
        });
    }
}
