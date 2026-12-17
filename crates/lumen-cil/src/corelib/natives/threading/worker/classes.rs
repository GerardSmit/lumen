//! A type initializer owns its closed type until it returns or throws.
//! A worker that needs to run one leaves the triggering instruction on
//! its original VM stack. The initializer can then block on a different
//! stack without borrowing the dispatcher or exposing unfinished fields.

use super::*;
use crate::exceptions::{EhTables, ThreadUnwind};
use crate::heap::{alloc, NativeFn, ObjData, NO_TYPE};
use crate::objects::ReturnState;
use crate::runtime::{RtExc, MAX_DEPTH};
use crate::translate::CilProto;
use crate::types::{InitState, MethodId};
use lumen_vm::bytecode::{call1, Builder, Callee, Closure, Lang, Op};
use lumen_vm::init::{Failure, Guard};

/// A separate VM stack needs a private exception search and return
/// buffer. Thread identity and ThreadStatic storage remain shared.
pub(super) struct Activation {
    co: Box<Coroutine<VmThread>>,
    scope: Scope,
    below: usize,
    call: bool,
}

struct Scope {
    ty: TypeId,
    guard: Option<Rc<Guard>>,
    outer: bool,
    unwind: ThreadUnwind,
    returned: ReturnState,
}

impl Scope {
    /// Both synchronous and resumable activations use the VM's guard.
    /// The caller has either waited for a foreign owner or found a cycle.
    fn claim(rt: &mut Runtime, ty: TypeId) -> R<Option<Self>> {
        let Some(guard) = rt.ts.ty(ty).init.guard() else { return Ok(None) };
        match guard.begin(Failure::Sticky) {
            Ok(None) => {}
            Ok(Some(access)) => return rt.finish_class_init(ty, Ok(access), None).map(|()| None),
            Err(error) => return rt.finish_class_init(ty, Err(error), None).map(|()| None),
        }
        let me = current(rt);
        rt.threads.class_owners.insert(ty, me);
        let mut returned = ReturnState::default();
        returned.swap(rt);
        Ok(Some(Self {
            ty,
            guard: Some(guard),
            outer: std::mem::replace(&mut rt.threads.initializing, true),
            unwind: std::mem::take(&mut rt.eh.thread),
            returned,
        }))
    }

    fn function(&self, rt: &mut Runtime) -> Value {
        let method = rt.ts.ty(self.ty).cctor.expect("initializer guard requires a .cctor");
        rt.method_value(method)
    }

    fn finish(mut self, rt: &mut Runtime, thrown: Option<Value>) -> R<()> {
        let status = self.guard.take().unwrap().finish(u32::from(thrown.is_some()));
        rt.threads.class_owners.remove(&self.ty);
        rt.threads.initializing = self.outer;
        std::mem::swap(&mut self.unwind, &mut rt.eh.thread);
        self.returned.swap(rt);
        rt.finish_class_init(self.ty, status, thrown)
    }
}

impl Drop for Scope {
    fn drop(&mut self) {
        // A runtime can be destroyed with a parked background worker.
        // Never leave its outstanding claim in the Running state.
        if let Some(guard) = self.guard.take() {
            let _ = guard.finish(lumen_vm::init::INVALID);
        }
    }
}

impl Runtime {
    /// Only class-initialization dependencies participate in cycle breaking.
    /// An unrelated event, sleep or timed Join must not give a foreign
    /// reader permission to use a still-running type.
    pub(super) fn class_blocked(&self, ty: TypeId) -> bool {
        let owners = &self.threads.class_owners;
        let Some(mut owner) = owners.get(&ty).copied() else { return false };
        let me = current(self);
        for _ in 0..=owners.len() {
            if owner == me {
                // Recursive access, or the edge that would close a cycle.
                return false;
            }
            let Some(&next) = self.threads.class_waits.get(&owner).and_then(|t| owners.get(t)) else {
                break;
            };
            owner = next;
        }
        true
    }

    pub(crate) fn run_class_initializer(&mut self, th: &mut VmThread, ty: TypeId) -> R<()> {
        // A native callback cannot suspend its Rust stack. Drive the same
        // queue until the active owner publishes, including timed wakeups.
        if self.class_blocked(ty) {
            let me = current(self);
            let outer = self.threads.class_waits.insert(me, ty);
            let released = self.run_until(|rt| !rt.class_blocked(ty));
            self.threads.class_waits.remove(&me);
            if let Some(other) = outer {
                self.threads.class_waits.insert(me, other);
            }
            if !released? {
                return Err(throw(self, "System.Threading.SynchronizationLockException",
                    "No runnable thread can complete type initialization."));
            }
        }
        let Some(scope) = Scope::claim(self, ty)? else { return Ok(()) };
        let f = scope.function(self);
        let mark = self.frame_stack_mark();
        let result = call1(self, th, f, &[]);
        if result.is_err() { self.frame_stack_restore(mark); }
        scope.finish(self, result.err())
    }

    fn class_pending(&self, ty: TypeId) -> bool {
        match self.ts.ty(ty).init.get() {
            InitState::Pending => true,
            InitState::Running => self.class_blocked(ty),
            _ => false,
        }
    }

    pub(crate) fn needs_class_pause(&self, th: &VmThread, ty: TypeId) -> bool {
        self.threads.active.as_ref().is_some_and(|a| a.key == th as *const _ as usize)
            && th.nest() == 1 && th.yieldable() && self.class_pending(ty)
    }

    /// A retry must happen before the load, store or address promotion.
    /// The caller leaves all source registers untouched and saves this PC.
    pub(crate) fn static_ready(&mut self, th: &mut VmThread, field: FieldId) -> R<bool> {
        let ty = self.ts.field(field).owner;
        if self.ts.ty(ty).init.get() == InitState::Done {
            return Ok(true);
        }
        if self.needs_class_pause(th, ty) && th.yield_at_poll() {
            self.threads.active.as_mut().unwrap().park = Some(Ready::Class { ty, call: false });
            return Ok(false);
        }
        self.ensure_class_init(th, ty)?;
        Ok(true)
    }

    /// Only a native whose entire remaining operation is initialization
    /// can return a suspended result. Richer callbacks use ensure_class_init.
    pub(crate) fn class_call(&mut self, ty: TypeId) -> R<()> {
        if self.class_pending(ty) && self.park_managed_thread(Ready::Class { ty, call: true }) {
            return Ok(());
        }
        let th = self.th;
        // SAFETY: this native has exclusive use of its caller's idle VM stack.
        self.ensure_class_init(unsafe { &mut *th }, ty)
    }

    /// An indirect call may already have retargeted a delegate and
    /// changed the argument count. Preserve that exact window below a
    /// short-lived managed call frame while the native guard parks. An
    /// ordinary call also retains any incoming tail owner through return.
    pub(crate) fn class_call_gate(&mut self, method: MethodId, ty: TypeId, target: Value, nargs: usize) -> R<Value> {
        fn prepare(rt: &mut Runtime, args: &[Value]) -> R<Value> {
            let [Value::NInt(id)] = args else { return rt.bad_program("invalid class guard") };
            rt.class_call(TypeId(*id as u32))?;
            Ok(Value::Null)
        }

        // All TailCall windows fit fixed arity. This lets tail_owner()
        // distinguish an incoming owner slot from a variable argument.
        // A wide ordinary call uses the VM's variable argument area.
        let wide = nargs >= usize::from(u8::MAX);
        let top = if wide { 0 } else { nargs as u8 };
        let mut b = Builder::<Runtime>::new("<class initialization>", top, wide);
        let native = Value::Func(alloc(NO_TYPE, ObjData::Native(NativeFn {
            name: "ClassInitialization.Enter".into(), f: prepare,
        })));
        let guard = b.konst(native);
        let arg = b.konst(Value::NInt(i64::from(ty.0)));
        let callee = b.konst(target);
        b.load_k(top, guard);
        b.load_k(top + 1, arg);
        b.abc(Op::Call, top, 2, 1);
        for i in (0..top).rev() {
            b.abc(Op::Move, i + 1, i, 0);
        }
        b.load_k(0, callee);
        if wide { b.abc(Op::Varargs, 1, 0, 0); }
        let results = 1 + u8::from(self.ts.method(method).sig().returns_value());
        b.abc(Op::Call, 0, if wide { 0 } else { top + 1 }, results);
        b.abc(Op::Return, 0, results, 0);
        let eh = EhTables { transparent_adapter: true, ..EhTables::default() };
        let proto = b.finish(CilProto { method, lookups: Vec::new(), eh })
            .map_err(|e| self.exc(RtExc::InvalidProgram(e.to_string())))?;
        Ok(self.new_closure(Closure { proto: Rc::new(proto), upvals: Vec::new().into() }))
    }
}

/// Field instructions retry in place so a catchable error is raised at
/// the precise instruction. Native calls resume at their saved return
/// point. A VM stop aborts this stack and all enclosing activations.
fn delivery(outcome: R<()>, call: bool) -> Resume<Value> {
    match outcome {
        Err(e) if call || !crate::exceptions::catchable(&e) => Resume::Throw(e),
        _ => Resume::Next(Value::Null),
    }
}

impl Worker {
    pub(super) fn running_coroutine(&mut self) -> &mut Coroutine<VmThread> {
        match self.initializers.last_mut() {
            Some(frame) => &mut frame.co,
            None => self.co.as_mut().expect("started worker"),
        }
    }

    pub(super) fn begin_initializer(&mut self, rt: &mut Runtime, ty: TypeId, call: bool) -> Resume<Value> {
        let scope = match Scope::claim(rt, ty) {
            Ok(Some(scope)) => scope,
            Ok(None) => return Resume::Next(Value::Null),
            Err(e) => return delivery(Err(e), call),
        };
        let before = self.initializers.last().map_or(0, |frame| frame.below);
        let parent = self.running_coroutine().frame_mut().expect("suspended access");
        let below = before.saturating_add(parent.depth());
        let saved = std::mem::replace(&mut rt.th, parent as *mut VmThread);
        let f = scope.function(rt);
        let prepared = if below >= MAX_DEPTH as usize {
            Err(rt.exc(RtExc::StackOverflow))
        } else if matches!(Runtime::callee(&f), Callee::Native) {
            // Host replacements have no managed continuation.
            call1(rt, parent, f, &[]).map(|_| None)
        } else {
            async_rt::coroutine(rt, f, &[]).map(Some)
        };
        let signal = match prepared {
            Ok(Some(mut co)) => {
                co.frame_mut().unwrap().set_max_depth(MAX_DEPTH - below as u32);
                self.initializers.push(Activation { co: Box::new(co), scope, below, call });
                Resume::Next(Value::Null)
            }
            other => delivery(scope.finish(rt, other.err()), call),
        };
        rt.th = saved;
        signal
    }

    pub(super) fn end_initializer(&mut self, rt: &mut Runtime, frame: Activation, thrown: Option<Value>) -> Resume<Value> {
        let parent = self.running_coroutine().frame_mut().expect("suspended access");
        let saved = std::mem::replace(&mut rt.th, parent);
        let signal = delivery(frame.scope.finish(rt, thrown), frame.call);
        rt.th = saved;
        signal
    }
}
