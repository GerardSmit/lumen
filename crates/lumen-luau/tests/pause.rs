//! Scripts that pause, or yield, in a function that a metamethod or a function of the library called: what
//! called it goes on afterwards as if nothing had happened.

mod common;
#[path = "common/turns.rs"]
mod turns;

use common::on_stack;
use lumen_common::limits::{TickBudget, WhenSpent};
use lumen_luau::obj::new_native;
use lumen_luau::stdlib::string::format;
use lumen_luau::{LResult, Progress, Runtime, Script, Value};
use turns::{same, How, LUA, LUAU, LUAU_NATIVES, LUA_NATIVES, NATIVES, PARTS};

fn same_in_turns(lua: bool, parts: &[&str]) {
    same(lua, parts, &[40, 1_000, 7_777].map(|turn| How { rounds: 1500, turn: Some(turn), moved: None }));
}

#[test]
fn a_native_goes_on_after_a_pause() {
    on_stack(64 << 20, || same_in_turns(false, NATIVES));
}

#[test]
fn a_native_of_luau_goes_on_after_a_pause() {
    on_stack(64 << 20, || same_in_turns(false, LUAU_NATIVES));
}

#[test]
fn a_native_of_lua_goes_on_after_a_pause() {
    on_stack(64 << 20, || same_in_turns(true, NATIVES));
}

#[test]
fn a_native_of_lua_goes_on_after_a_yield() {
    on_stack(64 << 20, || same_in_turns(true, LUA_NATIVES));
}

#[test]
fn an_operator_goes_on_after_a_pause() {
    on_stack(64 << 20, || same_in_turns(false, PARTS));
}

#[test]
fn an_operator_of_luau_goes_on_after_a_pause() {
    on_stack(64 << 20, || same_in_turns(false, LUAU));
}

#[test]
fn an_operator_of_lua_goes_on_after_a_pause() {
    on_stack(64 << 20, || same_in_turns(true, PARTS));
}

#[test]
fn an_operator_of_lua_goes_on_after_a_yield() {
    on_stack(64 << 20, || same_in_turns(true, LUA));
}

/// Only the host knows what is left to do in a native of its own, so the script is not paused in there.
#[test]
fn a_native_of_the_host_that_uses_the_library_is_done_in_one_turn() {
    fn say(rt: &mut Runtime, args: &[Value], out: &mut Vec<Value>) -> LResult<()> {
        let text = format(rt, b"%*, %*", args)?;
        let said = rt.get_global("said");
        let Value::Num(n) = said else { panic!("{said:?}") };
        rt.set_global("said", Value::Num(n + 1.0));
        out.extend([Value::Str(text), Value::Num(n)]);
        Ok(())
    }
    on_stack(64 << 20, || {
        let mut rt = Runtime::new();
        rt.set_global("say", new_native("say", say, Vec::new()));
        rt.set_global("said", Value::Num(0.0));
        let budget = TickBudget::new(100, WhenSpent::Pause);
        rt.set_tick_budget(Some(budget.clone()));
        let src = "
            local slow = setmetatable({}, {__tostring = function() for i = 1, 500 do end return 'slow' end})
            for i = 1, 3000 do
                local text, before = say(slow, i)
                assert(text == 'slow, ' .. i and before == i - 1)
            end
            return said";
        let script = Script::new(rt.load(src.as_bytes(), "=test").unwrap());
        let mut turns = 0;
        let said = loop {
            match script.resume(&mut rt, &[]).unwrap_or_else(|e| panic!("{}", e.message())) {
                Progress::Paused => budget.refill(100),
                Progress::Finished(values) => break values,
                Progress::Yielded(values) => panic!("{values:?}"),
            }
            turns += 1;
        };
        assert!(matches!(said[..], [Value::Num(3000.0)]), "{said:?}");
        assert!(turns >= 3000, "{turns} turns");
    });
}

/// A script that does little itself between functions that cannot be paused, which are too short to fail.
#[test]
fn a_script_pauses_between_the_callbacks_of_natives() {
    fn twice(rt: &mut Runtime, args: &[Value], _: &mut Vec<Value>) -> LResult<()> {
        rt.call(&args[0], &[])?;
        rt.call(&args[0], &[]).map(drop)
    }
    on_stack(64 << 20, || {
        for body in ["twice(f)", "xpcall(error, f)", "coroutine.wrap(function() twice(f) end)()", "twice(function() twice(f) end)"] {
            let mut rt = Runtime::new();
            rt.set_global("twice", new_native("twice", twice, Vec::new()));
            let budget = TickBudget::new(1000, WhenSpent::Pause);
            budget.count_time(false);
            budget.set_overdraft(20_000);
            rt.set_tick_budget(Some(budget.clone()));
            let src = format!("local n = 0 local function f() for i = 1, 1000 do n += 1 end end for i = 1, 3000 do {body} end return n");
            let script = Script::new(rt.load(src.as_bytes(), "=test").unwrap());
            let mut turns = 0;
            while let Progress::Paused = script.resume(&mut rt, &[]).unwrap_or_else(|e| panic!("{}: {body}", e.message())) {
                budget.refill(1000);
                turns += 1;
            }
            assert!(turns >= 3000, "{turns} turns: {body}");
        }
    });
}
