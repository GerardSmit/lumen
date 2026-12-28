//! `debugger.luau`: upstream's `Debugger` test case (`tests/Conformance.test.cpp`). A
//! `breakpoint(line[, enabled])` global sets breakpoints in the main chunk; the `debugbreak`
//! callback breaks on every odd hit (so each breakpoint reports twice), `debuginterrupt`
//! records the interrupted coroutine, and at every break the checks of the upstream host run,
//! then the interrupted coroutine (if any) is resumed before the main thread.

use std::cell::RefCell;

use lumen_luau::debugger::{self, with_thread};
use lumen_luau::error::{LResult, LuauError};
use lumen_luau::obj::Obj;
use lumen_luau::{LuauCtx, Runtime, Value};
use lumen_vm::heap::Gc;

#[derive(Default)]
struct State {
    breakhits: u32,
    interrupted: Option<Gc<Obj>>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
}

/// `breakpoint(line[, enabled])`: on the outermost function of the stack (the main chunk).
#[lumen_bind::op(name = "breakpoint")]
fn breakpoint(rt: &mut LuauCtx, line: f64, enabled: Option<bool>) {
    if let Some(f) = rt.outer_function(0) {
        debugger::breakpoint(&f, line as u32, enabled.unwrap_or(true));
    }
}

pub fn install(rt: &mut Runtime) {
    debugger::set_debugbreak(rt, |rt, _| {
        let hits = STATE.with(|s| {
            let mut s = s.borrow_mut();
            s.breakhits += 1;
            s.breakhits
        });
        // `lua_debugtrace`: the stack must be traceable at every breakpoint.
        let _ = rt.frames().iter().map(|f| f.line()).count();
        if hits % 2 == 1 {
            debugger::lua_break(rt);
        }
    });
    rt.debug_interrupt = Some(Box::new(|_, co| {
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            assert!(s.interrupted.is_none(), "debuginterrupt while a coroutine is interrupted");
            s.interrupted = Some(co.clone());
        })
    }));
    let f = lumen_luau::obj::new_native(
        "breakpoint",
        <lumen_luau::bind::Luau as lumen_bind::Host>::entry::<breakpoint::Op>().call,
        Vec::new(),
    );
    rt.set_global("breakpoint", f);
}

fn fail(msg: String) -> LuauError {
    LuauError::thrown(Value::str(format!("debugger check failed: {msg}")))
}

fn check(ok: bool, what: impl FnOnce() -> String) -> LResult<()> {
    if ok {
        Ok(())
    } else {
        Err(fail(what()))
    }
}

fn num(v: Option<Value>) -> Option<f64> {
    match v {
        Some(Value::Num(n)) => Some(n),
        _ => None,
    }
}

/// The main thread's checks at a break (upstream's yield callback).
pub fn on_break(rt: &mut Runtime) -> LResult<()> {
    let (hits, interrupted) = STATE.with(|s| {
        let s = s.borrow();
        (s.breakhits, s.interrupted.clone())
    });
    check(hits % 2 == 1, || format!("break on even hit {hits}"))?;
    let main = rt.main_coroutine().ok_or_else(|| fail("no main thread".into()))?;
    // Suspended inside a native (`coroutine.wrap`'s function), the native is level 0 upstream;
    // the bytecode built-ins (`coroutine.resume`) are frames of their own.
    let in_native = interrupted.is_some()
        && with_thread(&main, |th| th.debug_frames().first().is_some_and(|f| !f.proto.data.builtin)).unwrap_or(false);
    let level = |l: usize| if in_native { l - 1 } else { l };
    let find_local = |level: usize, name: &str| -> Option<Value> {
        with_thread(&main, |th| th.frame_locals(level).into_iter().find(|l| &*l.name == name).map(|l| l.value)).flatten()
    };
    match hits {
        1 => {
            let (a, v) = with_thread(&main, |th| (th.getargument(0, 1), th.getargument(0, 2))).unwrap_or((None, None));
            check(num(a) == Some(50.0) && num(v) == Some(42.0), || "lua_getargument".into())?;
            check(num(find_local(0, "b")) == Some(50.0), || "local b".into())?;
            let f = with_thread(&main, |th| {
                let fr = &th.debug_frames()[0];
                th.slot(fr.func).clone()
            })
            .unwrap_or_default();
            let u = debugger::getupvalue(&f, 1);
            check(
                matches!(&u, Some((n, Value::Num(x))) if &**n == "a" && *x == 5.0),
                || format!("upvalue 1 of foo: {u:?}"),
            )?;
        }
        3 => check(num(find_local(0, "a")) == Some(6.0), || "local a == 6".into())?,
        5 | 7 | 9 => {
            let want = [7.0, 8.0, 9.0][(hits as usize - 5) / 2];
            let got = find_local(level(1), "a");
            check(num(got.clone()) == Some(want), || format!("local a == {want}, got {got:?}"))?;
        }
        13 => check(matches!(find_local(0, "a"), Some(Value::Nil)), || "local a is nil".into())?,
        15 => {
            let (x, a1) = with_thread(&main, |th| (th.getlocal(2, 1), th.getlocal(2, 2))).unwrap_or((None, None));
            check(x.as_ref().is_some_and(|(n, _)| &**n == "x"), || format!("local 1 is x: {:?}", x.map(|x| x.0)))?;
            check(a1.is_none(), || format!("local 2 is out of scope: {:?}", a1.map(|x| x.0)))?;
        }
        17 | 19 | 23 | 25 => {
            let co = interrupted.clone().ok_or_else(|| fail(format!("no interrupted thread at hit {hits}")))?;
            let x = with_thread(&co, |th| th.getlocal(0, 1)).flatten();
            check(
                matches!(&x, Some((n, Value::Num(v))) if &**n == "arg" && *v == 21.0),
                || format!("interrupted local 1: {x:?}"),
            )?;
        }
        21 => {
            let x = with_thread(&main, |th| th.getlocal(0, 2)).flatten();
            check(
                matches!(&x, Some((n, Value::Num(v))) if &**n == "value" && *v == 42.0),
                || format!("local 2 is value: {x:?}"),
            )?;
        }
        _ => {}
    }
    if let Some(co) = interrupted {
        STATE.with(|s| s.borrow_mut().interrupted = None);
        let _ = lumen_luau::lang::resume(rt, &co, &[]);
    }
    Ok(())
}

/// After the script: two hits per enabled breakpoint.
pub fn done() -> Result<(), String> {
    let hits = STATE.with(|s| s.borrow().breakhits);
    if hits == 26 {
        Ok(())
    } else {
        Err(format!("{hits} breakpoint hits, expected 26"))
    }
}
