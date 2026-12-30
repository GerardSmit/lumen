//! Scripts a host runs in turns: a [`Script`] gives control back when it yields, and when it is out
//! of ticks ([`Runtime::set_tick_budget`](crate::Runtime::set_tick_budget)).

use lumen_common::limits::{TickBudget, WhenSpent};
use lumen_vm::heap::Gc;

use crate::error::{LResult, LuauError};
use crate::lang::{co_status, new_coroutine, resume_pausable};
use crate::obj::{CoStatus, Obj, ObjKind};
use crate::runtime::Runtime;
use crate::value::Value;

/// How far a [`Script`] got.
#[derive(Clone, Debug)]
pub enum Progress {
    /// Its budget is spent: refill it and resume the script with no values. The script cannot tell
    /// that it stood still. One that overdrew more than a refill gives stands still until that is paid.
    Paused,
    /// It called `coroutine.yield` with these values, and gets the values it is resumed with.
    Yielded(Vec<Value>),
    /// It returned these values.
    Finished(Vec<Value>),
}

/// A function that runs as a thread of its own. Dropping it ends it wherever it is.
#[derive(Clone)]
pub struct Script(pub(crate) Gc<Obj>);

impl Script {
    pub fn new(f: Value) -> Script {
        let Value::Thread(co) = new_coroutine(f) else { unreachable!() };
        Script(co)
    }

    /// Run the script until it yields, pauses, returns or fails. The first `args` are those of its
    /// function, later ones what `coroutine.yield` returns; a paused script takes none.
    pub fn resume(&self, rt: &mut Runtime, args: &[Value]) -> LResult<Progress> {
        if !args.is_empty() && self.is_paused() {
            return Err(LuauError::thrown(Value::str("cannot pass values to a paused script")));
        }
        let in_debt = |budget: &TickBudget| budget.when_spent() == WhenSpent::Pause && budget.allowance() == 0;
        if rt.ticks.as_ref().is_some_and(in_debt) && self.wait_with(args) {
            return Ok(Progress::Paused);
        }
        let main = rt.main_co.replace(self.0.clone());
        // A native of another script may be the caller: its pause signal is not this one's.
        let paused = std::mem::take(&mut rt.paused);
        let result = resume_pausable(rt, &self.0, args, true);
        rt.paused = paused;
        rt.main_co = main;
        crate::debugger::take_result(&self.0);
        let values = result.map_err(LuauError::thrown)?;
        Ok(match co_status(&self.0) {
            CoStatus::Dead => Progress::Finished(values),
            _ if self.is_paused() => Progress::Paused,
            _ => Progress::Yielded(values),
        })
    }

    /// Have the script be paused, to take `args` when it goes on. `false`: it cannot go on.
    fn wait_with(&self, args: &[Value]) -> bool {
        let mut o = self.0.borrow_mut();
        let ObjKind::Thread(t) = &mut o.kind else { return false };
        if !matches!(t.status, CoStatus::Fresh | CoStatus::Suspended) {
            return false;
        }
        if !t.paused {
            (t.paused, t.given) = (true, Some(args.to_vec()));
        }
        true
    }

    /// Whether it stands still where its budget was spent.
    pub fn is_paused(&self) -> bool {
        crate::debugger::is_paused(&self.0)
    }

    /// Whether it returned or failed.
    pub fn is_finished(&self) -> bool {
        co_status(&self.0) == CoStatus::Dead
    }

    /// The script as the value `coroutine.running()` gives coroutines.
    pub fn thread(&self) -> Value {
        Value::Thread(self.0.clone())
    }

    /// The script whose [`Script::thread`] is `thread`, such as one that [`Runtime::restore_state`] gave.
    pub fn of_thread(thread: &Value) -> Option<Script> {
        match thread {
            Value::Thread(co) => Some(Script(co.clone())),
            _ => None,
        }
    }
}
