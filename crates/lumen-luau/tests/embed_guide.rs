//! The Luau examples of `docs/embedding.md`. The guide quotes this file verbatim
//! (`crates/lumen-bind/tests/docs_sync.rs` checks it).

use lumen_luau::bind::{install_module, register_module};
use lumen_luau::lang::{co_status, new_coroutine, resume};
use lumen_luau::obj::{new_table, table, table_mut, CoStatus};
use lumen_luau::table::Table;
use lumen_common::limits::{InterruptHandle, TickBudget, WhenSpent};
use lumen_luau::{Progress, Runtime, Script, Value};
use std::cell::RefCell;
use std::rc::Rc;

fn on_big_stack(f: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new()
        .stack_size(lumen_common::stack::MAIN_THREAD_STACK_SIZE)
        .spawn(f)
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn run_a_script_and_read_its_results() {
    on_big_stack(|| {
        let mut rt = Runtime::new();
        let chunk = rt.load(b"return 6 * 7, 'done'", "=answer").unwrap();
        let results = rt.run_main(chunk, &[]).unwrap();
        assert!(matches!(results[0], Value::Num(n) if n == 42.0));
        assert!(matches!(&results[1], Value::Str(s) if s.as_bytes() == b"done"));
    });
}

#[test]
fn script_arguments_are_the_chunk_varargs() {
    on_big_stack(|| {
        let mut rt = Runtime::new();
        let chunk = rt.load(b"local a, b = ...; return a .. b", "=args").unwrap();
        let results = rt.run_main(chunk, &[Value::str("x"), Value::str("y")]).unwrap();
        assert!(matches!(&results[0], Value::Str(s) if s.as_bytes() == b"xy"));
    });
}

#[test]
fn start_from_a_compiled_image() {
    on_big_stack(|| {
        let mut build = Runtime::new();
        let image = build.compile_image(b"local name = ... return 'hello ' .. name", "=greet").unwrap();

        let mut rt = Runtime::new();
        let (chunk, name) = rt.load_image(&image).unwrap();
        assert_eq!(name, "=greet");
        let results = rt.run_main(chunk, &[Value::str("you")]).unwrap();
        assert!(matches!(&results[0], Value::Str(s) if s.as_bytes() == b"hello you"));
    });
}

#[test]
fn capture_print() {
    on_big_stack(|| {
        let mut rt = Runtime::new();
        let lines = Rc::new(RefCell::new(Vec::<u8>::new()));
        let sink = lines.clone();
        rt.output = Box::new(move |bytes| sink.borrow_mut().extend_from_slice(bytes));
        let chunk = rt.load(b"print('captured', 1)", "=print").unwrap();
        rt.run_main(chunk, &[]).unwrap();
        assert_eq!(String::from_utf8_lossy(&lines.borrow()), "captured\t1\n");
    });
}

#[test]
fn call_a_function_from_rust() {
    on_big_stack(|| {
        let mut rt = Runtime::new();
        let chunk = rt
            .load(b"function add(a, b) return a + b, a * b end", "=lib")
            .unwrap();
        rt.run_main(chunk, &[]).unwrap();

        let add = rt.get_global("add");
        let results = rt.call(&add, &[Value::Num(2.0), Value::Num(3.0)]).unwrap();
        assert!(matches!(results[0], Value::Num(n) if n == 5.0));
        assert!(matches!(results[1], Value::Num(n) if n == 6.0));
    });
}

#[test]
fn exchange_tables_with_a_script() {
    on_big_stack(|| {
        let mut rt = Runtime::new();
        let settings = new_table(Table::new());
        let Value::Table(handle) = &settings else { unreachable!() };
        table_mut(handle).set_str("retries", Value::Num(3.0));
        table_mut(handle).set_str("name", Value::str("demo"));
        rt.set_global("settings", settings.clone());

        let chunk = rt
            .load(b"settings.retries += 1; return settings.name .. settings.retries", "=table")
            .unwrap();
        let results = rt.run_main(chunk, &[]).unwrap();
        assert!(matches!(&results[0], Value::Str(s) if s.as_bytes() == b"demo4"));
        assert!(matches!(table(handle).get_str(b"retries"), Value::Num(n) if n == 4.0));
    });
}

#[test]
fn errors_carry_a_message_and_a_trace() {
    on_big_stack(|| {
        let mut rt = Runtime::new();

        let syntax = rt.load(b"local = 1", "=broken").unwrap_err();
        assert!(syntax.message().starts_with("broken:1:"), "{}", syntax.message());

        let chunk = rt
            .load(b"local function inner() error('boom') end\nlocal function outer() inner() end\nouter()", "=app")
            .unwrap();
        let failure = rt.run_main(chunk, &[]).unwrap_err();
        assert_eq!(failure.message(), "app:1: boom");
        assert!(rt.trace.iter().any(|line| line.contains("inner")), "{:?}", rt.trace);
        assert!(rt.trace.iter().any(|line| line.contains("outer")), "{:?}", rt.trace);
    });
}

#[test]
fn any_value_can_be_thrown() {
    on_big_stack(|| {
        let mut rt = Runtime::new();
        let chunk = rt.load(b"error({code = 7})", "=throw").unwrap();
        let failure = rt.run_main(chunk, &[]).unwrap_err();
        let Value::Table(error) = &failure.value else { panic!("expected a table") };
        assert!(matches!(table(error).get_str(b"code"), Value::Num(n) if n == 7.0));
        assert_eq!(failure.message(), "(table error object)");
    });
}

#[lumen_bind::module(name = "host")]
pub mod host {
    use lumen_bind::{NativeError, NativeResult};

    #[op]
    pub fn double(x: f64) -> f64 {
        x * 2.0
    }

    #[op]
    pub fn checked_sqrt(x: f64) -> NativeResult<f64> {
        if x < 0.0 {
            return Err(NativeError::value_error("math domain error"));
        }
        Ok(x.sqrt())
    }
}

#[test]
fn natives_declared_with_lumen_bind() {
    on_big_stack(|| {
        let mut rt = Runtime::new();
        install_module::<host::Module>(&mut rt, Some("host")).unwrap();
        let chunk = rt
            .load(
                b"local ok, err = pcall(host.checked_sqrt, -1)\nreturn host.double(21), ok, err.kind, tostring(err)",
                "=native",
            )
            .unwrap();
        let results = rt.run_main(chunk, &[]).unwrap();
        assert!(matches!(results[0], Value::Num(n) if n == 42.0));
        assert!(matches!(results[1], Value::Bool(false)));
        assert!(matches!(&results[2], Value::Str(s) if s.as_bytes() == b"value"));
        assert!(matches!(&results[3], Value::Str(s) if s.as_bytes() == b"math domain error"));
    });
}

#[test]
fn drive_a_coroutine_from_rust() {
    on_big_stack(|| {
        let mut rt = Runtime::new();
        let chunk = rt
            .load(
                b"return function(a) local b = coroutine.yield(a + 1) return a + b end",
                "=co",
            )
            .unwrap();
        let body = rt.run_main(chunk, &[]).unwrap().remove(0);

        let co = new_coroutine(body);
        let Value::Thread(thread) = &co else { unreachable!() };

        let yielded = resume(&mut rt, thread, &[Value::Num(10.0)]).unwrap();
        assert!(matches!(yielded[0], Value::Num(n) if n == 11.0));
        assert_eq!(co_status(thread), CoStatus::Suspended);

        let finished = resume(&mut rt, thread, &[Value::Num(5.0)]).unwrap();
        assert!(matches!(finished[0], Value::Num(n) if n == 15.0));
        assert_eq!(co_status(thread), CoStatus::Dead);
    });
}

#[test]
fn a_script_may_yield_out_of_run_main() {
    on_big_stack(|| {
        let mut rt = Runtime::new();
        let chunk = rt.load(b"coroutine.yield(1)", "=yield").unwrap();
        let failure = rt.run_main(chunk, &[]).unwrap_err();
        assert_eq!(failure.message(), "thread yielded unexpectedly");

        let chunk = rt.load(b"coroutine.yield(1) coroutine.yield(2) return 3", "=yield").unwrap();
        let mut seen = 0;
        let results = rt
            .run_main_with(chunk, &[], |_| {
                seen += 1;
                Ok(())
            })
            .unwrap();
        assert_eq!(seen, 2);
        assert!(matches!(results[0], Value::Num(n) if n == 3.0));
    });
}

#[test]
fn sandbox_a_runtime() {
    on_big_stack(|| {
        let mut rt = Runtime::new();
        rt.sandbox();
        let chunk = rt
            .load(b"string.upper = nil", "=attack")
            .unwrap();
        let failure = rt.run_main(chunk, &[]).unwrap_err();
        assert!(failure.message().contains("readonly"), "{}", failure.message());

        let chunk = rt.load(b"counter = (counter or 0) + 1 return counter", "=ok").unwrap();
        let results = rt.run_main(chunk, &[]).unwrap();
        assert!(matches!(results[0], Value::Num(n) if n == 1.0));
    });
}

#[test]
fn limits() {
    on_big_stack(|| {
        let mut rt = Runtime::new();
        rt.set_alloc_limit(1 << 20);
        let chunk = rt.load(b"return pcall(table.create, 1e7)", "=alloc").unwrap();
        let results = rt.run_main(chunk, &[]).unwrap();
        assert!(matches!(results[0], Value::Bool(false)));

        let chunk = rt
            .load(b"local function f() return f() + 1 end return pcall(f)", "=depth")
            .unwrap();
        let results = rt.run_main(chunk, &[]).unwrap();
        assert!(matches!(results[0], Value::Bool(false)));
        assert!(matches!(&results[1], Value::Str(s) if s.as_bytes().ends_with(b"stack overflow")));
    });
}

#[test]
fn require_a_native_module() {
    on_big_stack(|| {
        let mut rt = Runtime::new();
        register_module::<host::Module>(&mut rt).unwrap();
        let chunk = rt
            .load(b"local host = require('host') return host.double(4), _G.host == nil", "=req")
            .unwrap();
        let results = rt.run_main(chunk, &[]).unwrap();
        assert!(matches!(results[0], Value::Num(n) if n == 8.0));
        assert!(matches!(results[1], Value::Bool(true)));
    });
}

#[test]
fn stop_a_script_from_another_thread() {
    on_big_stack(|| {
        let mut rt = Runtime::new();
        let stop = InterruptHandle::new();
        rt.set_interrupt(stop.clone());
        let watchdog = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(100));
            stop.interrupt();
        });
        let chunk = rt.load(b"while true do end", "=spin").unwrap();
        let failure = rt.run_main(chunk, &[]).unwrap_err();
        watchdog.join().unwrap();
        assert_eq!(failure.message(), lumen_luau::runtime::INTERRUPTED);
    });
}

#[test]
fn heap_limit() {
    on_big_stack(|| {
        let mut rt = Runtime::new();
        rt.set_heap_limit(64 << 20);
        let chunk = rt
            .load(b"local keep = {} while true do keep[#keep + 1] = {} end", "=grow")
            .unwrap();
        let failure = rt.run_main(chunk, &[]).unwrap_err();
        assert_eq!(failure.message(), "not enough memory");
    });
}

#[test]
fn scripts_take_turns() {
    on_big_stack(|| {
        let mut rt = Runtime::new();
        let budget = TickBudget::new(0, WhenSpent::Pause);
        rt.set_tick_budget(Some(budget.clone()));

        let count = b"local n = 0 for i = 1, 100000 do n += i end return n";
        let mut waiting = std::collections::VecDeque::new();
        for name in ["=first", "=second"] {
            waiting.push_back(Script::new(rt.load(count, name).unwrap()));
        }

        let mut turns = 0;
        while let Some(script) = waiting.pop_front() {
            turns += 1;
            budget.refill(20_000);
            match script.resume(&mut rt, &[]).unwrap() {
                Progress::Paused => waiting.push_back(script),
                Progress::Yielded(_) => unreachable!("neither script yields"),
                Progress::Finished(values) => assert!(matches!(values[0], Value::Num(n) if n == 5000050000.0)),
            }
        }
        assert!((10..=16).contains(&turns), "{turns} turns");
    });
}

#[test]
fn end_a_script_that_never_yields() {
    on_big_stack(|| {
        let mut rt = Runtime::new();
        let budget = TickBudget::new(0, WhenSpent::Pause);
        rt.set_tick_budget(Some(budget.clone()));
        let chunk = rt.load(b"while true do end", "=busy").unwrap();
        let script = Script::new(chunk);

        for _ in 0..5 {
            budget.refill_for(1_000_000, std::time::Duration::from_millis(5));
            assert!(matches!(script.resume(&mut rt, &[]), Ok(Progress::Paused)));
        }

        budget.refill(10_000);
        budget.fail("Too long without yielding");
        let failure = script.resume(&mut rt, &[]).unwrap_err();
        assert_eq!(failure.message(), "busy:1: Too long without yielding");
    });
}

#[test]
fn run_lua_scripts() {
    on_big_stack(|| {
        let mut rt = Runtime::new();
        rt.open_lua();
        rt.sandbox();
        let source = b"
            local found
            for i = 1, 10 do
                for j = 1, 10 do
                    if i * j == 42 then found = i goto done end
                end
            end
            ::done::
            local function sum(_ENV) return a + b end
            return found, sum { a = 1, b = 2 }, load('return ...', '=chunk', 't', {})(5)
        ";
        let chunk = rt.load(source, "=lua").unwrap();
        let results = rt.run_main(chunk, &[]).unwrap();
        assert!(matches!(results[..], [Value::Num(a), Value::Num(b), Value::Num(c)] if (a, b, c) == (6.0, 3.0, 5.0)));
    });
}

/// A computer of a player: the functions of the game, and its script.
fn computer() -> (Runtime, TickBudget) {
    let mut rt = Runtime::new();
    rt.open_lua();
    rt.sandbox();
    let budget = TickBudget::new(0, WhenSpent::Pause);
    rt.set_tick_budget(Some(budget.clone()));
    (rt, budget)
}

#[test]
fn a_script_goes_on_after_a_restart() {
    on_big_stack(|| {
        let file = std::env::temp_dir().join(format!("computer-{}.state", std::process::id()));

        let (mut rt, budget) = computer();
        let source = b"local n = 0 for i = 1, 100000 do n += i end return n";
        let script = Script::new(rt.load(source, "=count").unwrap());
        budget.refill(20_000);
        assert!(matches!(script.resume(&mut rt, &[]), Ok(Progress::Paused)));
        let state = rt.save_state(&[script.thread()]).unwrap();
        lumen_os::fs::replace_file(&file, &state, true).unwrap();
        drop((script, rt));

        // After the restart, in another process.
        let (mut rt, budget) = computer();
        let held = rt.restore_state(&std::fs::read(&file).unwrap()).unwrap();
        let script = Script::of_thread(&held[0]).unwrap();
        budget.refill(1_000_000);
        let done = script.resume(&mut rt, &[]).unwrap();
        assert!(matches!(done, Progress::Finished(values) if matches!(values[0], Value::Num(n) if n == 5000050000.0)));
        std::fs::remove_file(&file).unwrap();
    });
}
