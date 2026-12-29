//! Upstream's debug API (`lua_breakpoint`, `lua_getlocal`, `lua_getargument`, `lua_break`, the
//! `debugbreak` / `debuginterrupt` callbacks) on the shared loop's debugger
//! (`lumen_vm::bytecode::debug`). Frame levels count bytecode frames, innermost first; the
//! built-ins written in bytecode (`pcall`, `coroutine.resume`) are frames as upstream's C
//! functions are.
//!
//! A breakpoint callback that calls [`lua_break`] suspends the running thread at the breakpoint
//! (it reports again when resumed). When the thread is a coroutine, the `coroutine.resume` /
//! `wrap` that ran it calls `debuginterrupt` with the coroutine and breaks its own thread; the
//! host may resume the interrupted coroutine before resuming that thread, and the interrupted
//! resume then returns what the coroutine produced.

use std::rc::Rc;

use lumen_vm::bytecode::debug::{self, Action, Debugger, Event};
use lumen_vm::bytecode::Proto;
use lumen_vm::heap::Gc;

use crate::error::LResult;
use crate::obj::{CoStatus, Obj, ObjKind};
use crate::runtime::{Runtime, VmThread};
use crate::value::Value;

/// `debuginterrupt`: called with the coroutine that stopped at a breakpoint.
pub type InterruptHook = Box<dyn FnMut(&mut Runtime, &Gc<Obj>)>;

/// `debugbreak`: installed as the runtime's debugger.
pub struct BreakCallback(pub Box<dyn FnMut(&mut Runtime, &mut VmThread)>);

impl Debugger<Runtime> for BreakCallback {
    fn event(&mut self, rt: &mut Runtime, th: &mut VmThread, ev: Event<'_, Value>) -> Action {
        if matches!(ev, Event::Breakpoint) {
            (self.0)(rt, th);
            if std::mem::take(&mut rt.break_req) {
                return Action::Suspend;
            }
        }
        Action::Continue
    }
}

/// Install `f` as the `debugbreak` callback.
pub fn set_debugbreak(rt: &mut Runtime, f: impl FnMut(&mut Runtime, &mut VmThread) + 'static) {
    rt.debug.attach(Box::new(BreakCallback(Box::new(f))));
}

/// `lua_break` from a debugger callback: the thread suspends at the breakpoint.
pub fn lua_break(rt: &mut Runtime) {
    rt.break_req = true;
}

/// The prototype of a Luau function value.
pub fn proto_of(f: &Value) -> Option<Rc<Proto<Runtime>>> {
    match f {
        Value::Function(g) => match &g.borrow().kind {
            ObjKind::Closure(c) => Some(c.cl.proto.clone()),
            _ => None,
        },
        _ => None,
    }
}

/// `lua_breakpoint(f, line, enabled)`: the first instruction of `line` in `f` and every
/// function nested in it. Returns whether any was found.
pub fn breakpoint(f: &Value, line: u32, enabled: bool) -> bool {
    match proto_of(f) {
        Some(p) => !debug::line_breakpoint(&p, line, enabled).is_empty(),
        None => false,
    }
}

/// `lua_getupvalue(f, n)` (1-based): the name and value.
pub fn getupvalue(f: &Value, n: usize) -> Option<(Rc<str>, Value)> {
    let Value::Function(g) = f else { return None };
    let o = g.borrow();
    match &o.kind {
        ObjKind::Closure(c) => debug::upvalue(&c.cl, n.checked_sub(1)?),
        _ => None,
    }
}

/// Set what [`getupvalue`] reads. False when no function assigns the variable: closures then have the
/// value itself, which stays the same.
pub fn setupvalue(f: &Value, n: usize, v: Value) -> bool {
    let Value::Function(g) = f else { return false };
    match (&g.borrow().kind, n.checked_sub(1)) {
        (ObjKind::Closure(c), Some(i)) => debug::set_upvalue(&c.cl, i, v),
        _ => false,
    }
}

/// The parked thread of coroutine `co`.
pub fn with_thread<R>(co: &Gc<Obj>, f: impl FnOnce(&mut VmThread) -> R) -> Option<R> {
    match &mut co.borrow_mut().kind {
        ObjKind::Thread(t) => t.th.as_deref_mut().map(f),
        _ => None,
    }
}

fn is_broken(co: &Gc<Obj>) -> bool {
    matches!(&co.borrow().kind, ObjKind::Thread(t) if t.broken)
}

/// Whether `co` stands still as the budget was spent.
pub(crate) fn is_paused(co: &Gc<Obj>) -> bool {
    matches!(&co.borrow().kind, ObjKind::Thread(t) if t.paused)
}

pub(crate) fn take_result(co: &Gc<Obj>) -> Option<Result<Vec<Value>, Value>> {
    match &mut co.borrow_mut().kind {
        ObjKind::Thread(t) => t.break_result.take(),
        _ => None,
    }
}

/// What a `coroutine.resume` / `wrap` does with the result of resuming `co`.
pub type Finish = fn(&mut Runtime, &Gc<Obj>, Result<Vec<Value>, Value>) -> LResult<Vec<Value>>;

/// After resuming `co`: when it stopped at a breakpoint, tell the host (`debuginterrupt`) and
/// break the resuming thread, finishing with `finish` once that thread is resumed. The same without
/// telling when it paused. False when `co` did not break.
pub fn interrupted(rt: &mut Runtime, co: &Gc<Obj>, finish: Finish) -> bool {
    if !is_broken(co) {
        return false;
    }
    if let Some(mut h) = rt.debug_interrupt.take_if(|_| !is_paused(co)) {
        h(rt, co);
        if rt.debug_interrupt.is_none() {
            rt.debug_interrupt = Some(h);
        }
    }
    rt.break_yield = true;
    let co = co.clone();
    rt.yield_with(Box::new(move |rt, _| {
        let r = match take_result(&co) {
            Some(r) => r,
            None if is_broken(&co) => {
                let pausable = rt.thread().pausable();
                let r = crate::lang::resume_pausable(rt, &co, &[], pausable);
                take_result(&co);
                r
            }
            None => Err(Value::str("cannot resume dead coroutine")),
        };
        if interrupted(rt, &co, finish) {
            return Ok(Vec::new());
        }
        finish(rt, &co, r)
    }));
    true
}

/// Whether coroutine `co` is suspended (at a yield or a breakpoint).
pub fn suspended(co: &Gc<Obj>) -> bool {
    crate::lang::co_status(co) == CoStatus::Suspended
}

/// A value as a debugger shows it.
pub fn repr(v: &Value) -> String {
    match v {
        Value::Str(s) => format!("{:?}", String::from_utf8_lossy(s.as_bytes())),
        v => crate::ops::default_tostring(v),
    }
}

/// The entries of a table (keys rendered), for a debugger's variables view.
pub fn children(v: &Value) -> Vec<(String, Value)> {
    match v {
        Value::Table(t) => {
            let mut out: Vec<(String, Value)> = crate::obj::table(t)
                .entries()
                .into_iter()
                .map(|(k, v)| {
                    let name = match &k {
                        Value::Str(s) => String::from_utf8_lossy(s.as_bytes()).into_owned(),
                        k => format!("[{}]", repr(k)),
                    };
                    (name, v)
                })
                .collect();
            out.sort_by(|a, b| a.0.cmp(&b.0));
            out
        }
        _ => Vec::new(),
    }
}

impl Runtime {
    /// The coroutine `run_main` runs the script on.
    pub fn main_coroutine(&self) -> Option<Gc<Obj>> {
        self.main_co.clone()
    }

    /// The coroutine that runs now. The main script is one as well.
    pub fn running_coroutine(&self) -> Option<Gc<Obj>> {
        self.co_stack.last().cloned()
    }

    /// The function of frame `level` of the running thread counted from the outermost
    /// (`lua_getinfo(L, lua_stackdepth(L) - 1 - level, "f")`).
    pub fn outer_function(&self, level: usize) -> Option<Value> {
        let th = self.thread();
        let frames = th.debug_frames();
        let f = frames.iter().rev().nth(level)?;
        Some(th.slot(f.func).clone())
    }
}
