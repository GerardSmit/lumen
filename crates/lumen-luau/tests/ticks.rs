//! Tick budgets: counting, pausing scripts and failing them.

mod common;
use common::on_stack;
use lumen_common::limits::{InterruptHandle, TickBudget, WhenSpent};
use lumen_luau::bind::install_module;
use lumen_luau::{LResult, LuauCtx, Progress, Runtime, Script, Value};

fn load(rt: &mut Runtime, src: &str) -> Value {
    rt.load(src.as_bytes(), "=test").unwrap_or_else(|e| panic!("{}", e.message()))
}

fn budgeted(ticks: u64, when: WhenSpent) -> (Runtime, TickBudget) {
    let mut rt = Runtime::new();
    let budget = TickBudget::new(ticks, when);
    budget.count_time(false);
    rt.set_tick_budget(Some(budget.clone()));
    (rt, budget)
}

#[lumen_bind::module(name = "slow")]
mod slow {
    #[op]
    pub fn work() {
        let began = std::time::Instant::now();
        let worked = || lumen_os::time::cpu_time_ns(true).unwrap_or_else(|_| began.elapsed().as_nanos() as i128);
        let until = worked() + 2_000_000;
        while worked() < until {}
    }
}

/// A native of the host that takes long is paid for, so that a loop around it does not hold up the others.
#[test]
fn natives_that_take_long_cost_ticks() {
    let (mut rt, budget) = budgeted(20_000, WhenSpent::Pause);
    budget.count_time(true);
    install_module::<slow::Module>(&mut rt, None).unwrap();
    let script = Script::new(load(&mut rt, "for i = 1, 100 do work() end"));
    let mut turns = 1;
    while let Progress::Paused = script.resume(&mut rt, &[]).unwrap() {
        turns += 1;
        budget.refill(20_000);
    }
    assert!((3..=30).contains(&turns), "{turns} turns");
}

/// Run `src` in turns of `turn` ticks; what it returned and how many turns it took.
fn in_turns(src: &str, turn: u64) -> (Vec<Value>, usize) {
    let (mut rt, budget) = budgeted(turn, WhenSpent::Pause);
    let f = load(&mut rt, src);
    let script = Script::new(f);
    for turns in 1..100_000 {
        match script.resume(&mut rt, &[]) {
            Ok(Progress::Paused) => budget.refill(turn),
            Ok(Progress::Finished(v)) => return (v, turns),
            Ok(Progress::Yielded(v)) => panic!("yielded {v:?}"),
            Err(e) => panic!("{}", e.message()),
        }
    }
    panic!("does not end");
}

fn number(v: &[Value]) -> f64 {
    match v {
        [Value::Num(n)] => *n,
        v => panic!("{v:?}"),
    }
}

fn within(got: u64, want: u64) {
    assert!(got >= want * 9 / 10 && got <= want * 11 / 10 + 2048, "{got} ticks, not about {want}");
}

#[test]
fn counts_turns_and_calls() {
    let cases = [
        ("for i = 1, 1000000 do end", 1_000_000),
        ("local n = 0 while n < 1000000 do n += 1 end", 1_000_000),
        ("for i = 1, 1000 do for j = 1, 1000 do end end", 1_000_000),
        ("for i = 1, 100000 do for j = 1, 10 do end end", 1_100_000),
        ("local function fib(n) if n < 2 then return n end return fib(n - 1) + fib(n - 2) end fib(25)", 242_785),
        ("local t = {} for i = 1, 500000 do t[i % 7] = i end", 500_000),
    ];
    for (src, want) in cases {
        let (mut rt, budget) = budgeted(u64::MAX, WhenSpent::Fail);
        let f = load(&mut rt, src);
        rt.run_main(f, &[]).unwrap();
        println!("{src}: {} of {want}", budget.used());
        within(budget.used(), want);
    }
}

#[test]
fn a_script_runs_in_turns_and_cannot_tell() {
    let (v, turns) = in_turns("local s = 0 for i = 1, 300000 do s += i end return s", 10_000);
    assert_eq!(number(&v), 45_000_150_000.0);
    assert!((20..=40).contains(&turns), "{turns} turns");
}

#[test]
fn a_script_pauses_after_a_coroutine_that_paused_and_failed() {
    let src = "
        local function busy(n) local sum = 0 for i = 1, n do sum += i end return sum end
        local n = 0
        for i = 1, 20 do
            local ok = pcall(coroutine.wrap(function() busy(500) error('x') end))
            n += if ok then 1000 else busy(500) - 125249
        end
        return n";
    let (v, turns) = in_turns(src, 50);
    assert_eq!(number(&v), 20.0);
    assert!(turns > 20, "{turns} turns");
}

/// A script that only loads other files makes few calls, but each of them can take long.
#[test]
fn a_script_that_loads_files_pauses_between_them() {
    let src = "
        local file = string.rep('local function f(a, b) return a + b end\\n', 40) .. 'return f(1, 2)'
        local n = 0
        for i = 1, 14 do n += loadstring(file, '=file')() end
        return n";
    let (v, turns) = in_turns(src, 5_000);
    assert_eq!(number(&v), 42.0);
    assert!(turns > 14, "{turns} turns");
}

#[test]
fn recursion_pauses() {
    let src = "local function fib(n) if n < 2 then return n end return fib(n - 1) + fib(n - 2) end return fib(22)";
    let (v, turns) = in_turns(src, 5_000);
    assert_eq!(number(&v), 17_711.0);
    assert!(turns > 5, "{turns} turns");
}

#[test]
fn a_coroutine_pauses_with_what_resumed_it() {
    let src = "
        local function work(n) local s = 0 for i = 1, n do s += i end return s end
        local inner = coroutine.create(function(a)
            local x = work(20000)
            local b = coroutine.yield(x + a)
            return work(20000) + b
        end)
        local outer = coroutine.wrap(function()
            local _, x = coroutine.resume(inner, 1)
            local _, y = coroutine.resume(inner, 2)
            assert(coroutine.status(inner) == 'dead')
            coroutine.yield(x)
            return y
        end)
        local x = outer()
        local y = outer()
        local n = 0
        for v in coroutine.wrap(function() for i = 1, 5 do work(5000) coroutine.yield(i) end end) do n += v end
        return x + y + n";
    let (v, turns) = in_turns(src, 3_000);
    assert_eq!(number(&v), 2.0 * 200_010_000.0 + 3.0 + 15.0);
    assert!(turns > 10, "{turns} turns");
}

#[test]
fn many_short_coroutines_pause_too() {
    let src = "local n = 0 for i = 1, 2000 do coroutine.wrap(function() for j = 1, 100 do n += 1 end end)() end return n";
    let (v, turns) = in_turns(src, 10_000);
    assert_eq!(number(&v), 200_000.0);
    assert!(turns > 10, "{turns} turns");
}

/// Each coroutine counts down to a poll of its own, so many of them could run far past the turn.
#[test]
fn coroutines_share_what_is_left_of_a_turn() {
    let scripts = [
        "while true do coroutine.wrap(function() for i = 1, 900 do end end)() end",
        "local k = {} for i = 1, 100 do k[i] = coroutine.wrap(function() while true do for i = 1, 900 do end coroutine.yield() end end) end
         while true do for i = 1, 100 do k[i]() end end",
        "local function deep(n)
             local c = n > 0 and coroutine.wrap(deep)
             while true do if c then c(n - 1) end for i = 1, 900 do end coroutine.yield() end
         end
         deep(50)",
    ];
    on_stack(lumen_common::stack::MAIN_THREAD_STACK_SIZE, move || {
        for src in scripts {
            let (mut rt, budget) = budgeted(10_000, WhenSpent::Pause);
            let script = Script::new(load(&mut rt, src));
            for _ in 0..300 {
                let (before, left) = (budget.used(), budget.left());
                script.resume(&mut rt, &[]).unwrap_or_else(|e| panic!("{}", e.message()));
                let over = (budget.used() - before) as i64 - left;
                assert!(over <= 1 << 14, "{over} ticks too many: {src}");
                budget.refill(10_000);
            }
        }
    });
}

#[test]
fn a_script_in_debt_waits_until_that_is_paid() {
    let (mut rt, budget) = budgeted(1_000, WhenSpent::Pause);
    let src = "
        local s, sum = string.rep('a', 100), ...
        while true do
            string.gsub(s, 'a', function() for i = 1, 900 do end end)
            sum += coroutine.yield(sum)
        end";
    let script = Script::new(load(&mut rt, src));
    let (mut given, mut sum) = (0.0, 0.0);
    let mut args = vec![Value::Num(1.0)];
    for _ in 0..500 {
        given += args.first().map_or(0.0, |_| 1.0);
        match script.resume(&mut rt, &std::mem::take(&mut args)) {
            Ok(Progress::Yielded(v)) => {
                sum = number(&v);
                assert_eq!(sum, given, "no value is lost");
                args.push(Value::Num(1.0));
            }
            Ok(Progress::Paused) => assert!(script.is_paused()),
            Ok(Progress::Finished(_)) => panic!("it does not end"),
            Err(e) => panic!("{}", e.message()),
        }
        budget.refill(1_000);
    }
    assert!((3.0..=7.0).contains(&sum), "{sum} rounds of about 90,000 ticks");
    within(budget.used(), 500_000);
}

#[test]
fn a_new_script_without_ticks_starts_later() {
    let (mut rt, budget) = budgeted(100, WhenSpent::Pause);
    budget.spend(250);
    let script = Script::new(load(&mut rt, "return ..."));
    let args = [Value::Num(7.0)];
    assert!(matches!(script.resume(&mut rt, &args), Ok(Progress::Paused)));
    assert!(script.resume(&mut rt, &args).is_err(), "it has values already");
    for _ in 0..2 {
        assert!(!script.is_finished());
        budget.refill(100);
        if let Ok(Progress::Finished(v)) = script.resume(&mut rt, &[]) {
            assert_eq!(number(&v), 7.0);
        }
    }
    assert!(script.is_finished());
    // The host's message does not wait for ticks.
    let script = Script::new(load(&mut rt, "while true do end"));
    budget.spend(1_000);
    budget.fail("stop it");
    assert!(script.resume(&mut rt, &[]).is_err_and(|e| e.message().contains("stop it")));
}

#[test]
fn a_callback_of_a_native_runs_on() {
    let src = "
        local t = {} for i = 1, 3000 do t[i] = (i * 7919) % 3001 end
        table.sort(t, function(a, b)
            local co = coroutine.wrap(function() for i = 1, 20 do end return a < b end)
            return co()
        end)
        for i = 2, #t do assert(t[i - 1] <= t[i]) end
        return #t";
    let (v, turns) = in_turns(src, 5_000);
    assert_eq!(number(&v), 3000.0);
    assert!(turns > 2, "{turns} turns");
}

#[test]
fn a_handler_that_does_not_end_fails() {
    let (mut rt, budget) = budgeted(1_000, WhenSpent::Pause);
    budget.set_overdraft(100_000);
    let f = load(&mut rt, "return xpcall(error, function() while true do end end)");
    let Ok(Progress::Finished(v)) = Script::new(f).resume(&mut rt, &[]) else { panic!() };
    assert!(matches!(&v[..], [Value::Bool(false), Value::Str(s)] if s.as_bytes() == b"error in error handling"), "{v:?}");
    assert!(budget.used() < 110_000, "{}", budget.used());
}

#[test]
fn events_reach_the_yield_and_not_the_pause() {
    let (mut rt, budget) = budgeted(1_000, WhenSpent::Pause);
    let f = load(&mut rt, "for i = 1, 20000 do end local e = coroutine.yield('key') return e");
    let script = Script::new(f);
    assert!(matches!(script.resume(&mut rt, &[]), Ok(Progress::Paused)));
    assert!(script.is_paused());
    assert!(script.resume(&mut rt, &[Value::Num(1.0)]).is_err());
    budget.refill(1_000_000);
    let Ok(Progress::Yielded(v)) = script.resume(&mut rt, &[]) else { panic!() };
    assert!(matches!(&v[..], [Value::Str(s)] if s.as_bytes() == b"key"));
    let Ok(Progress::Finished(v)) = script.resume(&mut rt, &[Value::Num(7.0)]) else { panic!() };
    assert_eq!(number(&v), 7.0);
}

#[test]
fn the_host_fails_a_script_that_can_catch_it() {
    let (mut rt, budget) = budgeted(1_000, WhenSpent::Pause);
    let f = load(&mut rt, "local ok, e = pcall(function() while true do end end) return e");
    let script = Script::new(f);
    assert!(matches!(script.resume(&mut rt, &[]), Ok(Progress::Paused)));
    budget.fail("Too long without yielding");
    budget.refill(10_000);
    let Ok(Progress::Finished(v)) = script.resume(&mut rt, &[]) else { panic!() };
    assert!(matches!(&v[..], [Value::Str(s)] if String::from_utf8_lossy(s).ends_with("Too long without yielding")), "{v:?}");
}

#[test]
fn fails_when_spent() {
    let (mut rt, budget) = budgeted(10_000, WhenSpent::Fail);
    let f = load(&mut rt, "while true do end");
    let e = rt.run_main(f, &[]).unwrap_err();
    assert!(e.message().contains("out of ticks"));
    within(budget.used(), 10_000);
    budget.refill(10_000);
    let f = load(&mut rt, "return 1");
    assert_eq!(number(&rt.run_main(f, &[]).unwrap()), 1.0);
}

#[test]
fn waits_for_another_thread() {
    let (mut rt, budget) = budgeted(1_000, WhenSpent::Wait);
    let host = budget.clone();
    let turns = std::thread::spawn(move || {
        while host.used() < 100_000 {
            std::thread::sleep(std::time::Duration::from_millis(1));
            host.refill(10_000);
        }
    });
    let f = load(&mut rt, "local n = 0 for i = 1, 100000 do n += 1 end return n");
    assert_eq!(number(&rt.run_main(f, &[]).unwrap()), 100_000.0);
    budget.spend(100_000);
    turns.join().unwrap();
}

thread_local! {
    static BUDGET: std::cell::RefCell<Option<TickBudget>> = const { std::cell::RefCell::new(None) };
}

#[lumen_bind::module(name = "nested")]
pub mod nested {
    use super::*;

    /// Runs `f` as a script of its own until its budget is spent; whether it paused.
    #[op]
    pub fn drive(rt: &mut LuauCtx, f: Value) -> LResult<bool> {
        let budget = BUDGET.with_borrow(|b| b.clone().expect("a budget"));
        budget.refill(100);
        let progress = Script::new(f).resume(rt, &[])?;
        budget.refill(1_000_000);
        Ok(matches!(progress, Progress::Paused))
    }
}

#[test]
fn a_script_that_another_one_paused_still_yields() {
    let (mut rt, budget) = budgeted(1_000_000, WhenSpent::Pause);
    BUDGET.set(Some(budget));
    install_module::<nested::Module>(&mut rt, None).unwrap();
    let f = load(&mut rt, "assert(drive(function() while true do end end)) return coroutine.yield('mine')");
    let script = Script::new(f);
    let progress = script.resume(&mut rt, &[]);
    let Ok(Progress::Yielded(v)) = progress else { panic!("{progress:?}") };
    assert!(matches!(&v[..], [Value::Str(s)] if s.as_bytes() == b"mine"));
    assert!(!script.is_paused());
    let Ok(Progress::Finished(v)) = script.resume(&mut rt, &[Value::Num(7.0)]) else { panic!() };
    assert_eq!(number(&v), 7.0);
}

#[test]
fn a_script_finds_its_own_thread() {
    let source = "local me = coroutine.running() return coroutine.status(me) == 'running' and me or nil";
    let (mut rt, _) = budgeted(1_000, WhenSpent::Pause);
    let f = load(&mut rt, source);
    let Ok(Progress::Finished(v)) = Script::new(f.clone()).resume(&mut rt, &[]) else { panic!() };
    assert!(matches!(&v[..], [Value::Thread(_)]), "{v:?}");
    let v = rt.run_main(f, &[]).unwrap();
    assert!(matches!(&v[..], [Value::Thread(_)]), "{v:?}");
}

/// One call of a native each, that would take minutes or never end.
const LONG_CALLS: [&str; 17] = [
    "return string.find(string.rep('a', 200000), '.-.-b')",
    "return string.find(string.rep('(', 1000000), '%b()')",
    "return string.gsub(string.rep('a', 200000), 'a*a*b', '')",
    "for x in string.gmatch(string.rep('a', 200000), '.-.-b') do end",
    "return string.find(string.rep('a', 1000000), '[' .. string.rep('b', 100000) .. 'a]*')",
    "return string.find(string.rep('a', 1000000), '%f[' .. string.rep('b', 1000000) .. ']')",
    "return string.gsub(string.rep('a', 10000000), string.rep('a', 4000) .. '%d', '')",
    "return string.gsub(string.rep('a', 1000000), '', string.rep('%0', 1000000))",
    "return string.gsub(string.rep('a', 10000000), string.rep('a', 4000) .. '%d?a', string.upper)",
    "return string.gsub(string.rep('a', 10000000), '.', {})",
    "return string.gsub(string.rep('a', 10000000), '.', setmetatable({}, {__index = {}}))",
    "return table.insert(setmetatable({}, { __len = function() return 2147483647 end }), 1, 0)",
    "return table.remove(setmetatable({}, { __len = function() return 2147483647 end }), 1)",
    "return table.sort(setmetatable({}, { __len = function() return 2147483647 end, __index = function() return 1 end }))",
    "return table.concat(setmetatable({}, { __len = function() return 2147483647 end, __index = string }), '', 1, 2147483647)",
    "return table.unpack({}, 1, 2147483647)",
    "return assert(load(function() return ' ' end))",
];

fn lua(ticks: u64, when: WhenSpent) -> (Runtime, TickBudget) {
    let (mut rt, budget) = budgeted(ticks, when);
    rt.open_lua();
    (rt, budget)
}

#[test]
fn long_calls_are_charged_and_fail() {
    for src in LONG_CALLS {
        for when in [WhenSpent::Fail, WhenSpent::Pause] {
            let (mut rt, budget) = lua(10_000, when);
            budget.set_overdraft(100_000);
            let f = load(&mut rt, src);
            let e = rt.call(&f, &[]).expect_err(src);
            assert!(["out of ticks", "too many results", "invalid value"].iter().any(|m| e.message().contains(m)), "{src}: {}", e.message());
            assert!(budget.used() < 2_000_000, "{src}: {}", budget.used());
        }
    }
    let (mut rt, budget) = budgeted(u64::MAX, WhenSpent::Fail);
    let f = load(&mut rt, "return (string.find(string.rep('a', 100000) .. 'b', 'a*b'))");
    assert_eq!(number(&rt.call(&f, &[]).unwrap()), 1.0);
    assert!((20_000..200_000).contains(&budget.used()), "{}", budget.used());
}

#[test]
fn an_interrupt_stops_a_long_call() {
    for src in LONG_CALLS {
        let mut rt = Runtime::new();
        rt.open_lua();
        let stop = InterruptHandle::new();
        rt.set_interrupt(stop.clone());
        let f = load(&mut rt, src);
        let watchdog = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(20));
            stop.interrupt();
        });
        let e = rt.call(&f, &[]).expect_err(src);
        assert!(["interrupted", "too many results", "invalid value"].iter().any(|m| e.message().contains(m)), "{src}: {}", e.message());
        watchdog.join().unwrap();
    }
}
