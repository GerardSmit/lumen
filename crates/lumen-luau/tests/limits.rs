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
    std::thread::Builder::new()
        .stack_size(lumen_common::stack::MAIN_THREAD_STACK_SIZE)
        .spawn(move || {
            let mut rt = rt();
            let f = rt.load(src.as_bytes(), "=limits").unwrap_or_else(|e| panic!("{}", e.message()));
            let r = rt.run_main(f, &[]).unwrap_or_else(|e| panic!("{}", e.message()));
            r.iter().map(Value::as_num).collect::<Vec<_>>()
        })
        .unwrap()
        .join()
        .unwrap()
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
