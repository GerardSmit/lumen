//! JS on the shared register loop and JIT of `lumen_vm::bytecode`. See `docs/lumen-vm.md`
//! ("JS on the shared loop").
//!
//! The code of a [`Chunk`] is a shared prototype that Lumen IR wrote (`crate::ir`); the chunk
//! only describes its frame and names the caches its instructions refer to. Calls between JS
//! functions go through the engine's call path (`Interp::call`), which enters the callee's
//! prototype on a thread of its own ([`run_frame`]), or enter it directly on the caller's thread
//! ([`enter_direct`]).

#[cfg(feature = "jit")]
pub(crate) mod emit;
mod ext;
pub(crate) mod lang;
#[cfg_attr(not(feature = "jit"), allow(dead_code))]
mod native_call;
#[cfg(feature = "jit")]
mod suspended;
mod translate;

use std::rc::Rc;

use lumen_vm::bytecode::{call1_on, call_closure, Closure, FrameEntry, Proto};

pub use lang::JsLang;
pub(crate) use lang::JsThread;

use super::Chunk;
use crate::interpreter::{Abrupt, Env, Interp};
use crate::value::Value;


/// A JS frame running on the shared loop: what its extension ops need besides registers,
/// and for a frame entered by a direct call (see [`enter_direct`]) the engine state it saved.
pub(crate) struct Frame {
    chunk: *const Chunk,
    /// Owned when `F_OWNED`; else the callee's own environment, which the function object in
    /// the frame's callee slot keeps alive for the call.
    env: std::mem::ManuallyDrop<Env>,
    /// `F_*`.
    bits: u8,
    saved_nt: Option<Value>,
}

/// [`Frame::bits`]: the environment is owned, the frame was entered by a direct call, it is a
/// `[[Construct]]`, and the engine flags the entry saved (`constructing`, `strict`, `tco_ok`,
/// `in_field_init_code`, `in_async_gen_body`).
const F_OWNED: u8 = 1 << 0;
const F_DIRECT: u8 = 1 << 1;
const F_CONSTRUCT: u8 = 1 << 2;
const F_CTOR: u8 = 1 << 3;
const F_STRICT: u8 = 1 << 4;
const F_TCO: u8 = 1 << 5;
const F_FIELD_INIT: u8 = 1 << 6;
const F_AGB: u8 = 1 << 7;

#[inline(always)]
fn bit(on: bool, b: u8) -> u8 {
    if on {
        b
    } else {
        0
    }
}

impl Frame {
    fn root(chunk: &Chunk, env: Env) -> Frame {
        Frame {
            chunk: chunk as *const Chunk,
            env: std::mem::ManuallyDrop::new(env),
            bits: F_OWNED,
            saved_nt: None,
        }
    }
}

impl Drop for Frame {
    fn drop(&mut self) {
        if self.bits & F_OWNED != 0 {
            // SAFETY: an owned environment is dropped once, here.
            unsafe { std::mem::ManuallyDrop::drop(&mut self.env) };
        }
    }
}

thread_local! {
    /// Direct calls are off: a second realm exists (calls may switch realms).
    static NO_DIRECT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// A realm was registered (`live` realms now): from the second one on, JS calls on this thread take the engine's call path.
pub(crate) fn realms_changed(live: usize) {
    if live > 1 {
        NO_DIRECT.with(|c| c.set(true));
        #[cfg(feature = "jit")]
        invalidate_direct();
        ANY_NO_DIRECT.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Whether each call has to be seen (a call trace): then all take the engine's call path.
#[cfg(feature = "profiler")]
pub(crate) fn calls_watched(on: bool, realms: usize) {
    NO_DIRECT.with(|c| c.set(on || realms > 1));
    if on {
        ANY_NO_DIRECT.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    #[cfg(feature = "jit")]
    invalidate_direct();
}

/// Bumped whenever [`direct_closure`] may answer differently for a function it resolved
/// (`Lang::jit_call_epoch`: native call sites then resolve again).
#[cfg(feature = "jit")]
static CALL_EPOCH: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

#[cfg(feature = "jit")]
pub(crate) fn invalidate_direct() {
    CALL_EPOCH.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    lumen_vm::heap::changed_at(CALL_EPOCH.as_ptr() as usize);
}

#[cfg(feature = "jit")]
pub(super) fn call_epoch() -> *const u32 {
    CALL_EPOCH.as_ptr()
}

/// The interpreter's shared-loop state.
#[derive(Default)]
pub(crate) struct State {
    /// Idle threads (one per nested run).
    threads: Vec<Box<JsThread>>,
    /// The threads of generators and asynchronous functions that ended.
    ended: Vec<Box<JsThread>>,
    /// Consumed by prepare_closure while rebuilding a private iterator on a guard exit.
    #[cfg(feature = "jit")]
    pub(crate) parked: Option<(usize, Vec<Value>)>,
    frames: Vec<Frame>,
    /// A non-throw completion travelling as the uncatchable `Empty` (see `JsLang::abrupt`).
    abrupt: Option<Abrupt>,
    /// The code and the environment of the running function where `frames` has nothing of it (see
    /// `Lang::jit_unseen`).
    unseen: Option<(*const Chunk, std::mem::ManuallyDrop<Env>)>,
    /// The next direct frame is a `[[Construct]]` ([`Interp::constructs`]).
    construct_next: bool,
    /// See [`Interp::call_list`].
    call_list: std::cell::OnceCell<Value>,
    /// See [`Interp::construct_list`].
    #[cfg(feature = "compiler")]
    construct_list: std::cell::OnceCell<Value>,
    /// The callbacks the running native called so far (see `Thread::native_looped`).
    pub(crate) callbacks: u32,
    /// The walk that did the work of the native called last, and its callback.
    #[cfg(feature = "compiler")]
    pub(crate) walked: Option<(Value, Value)>,
    #[cfg(feature = "compiler")]
    pub(crate) walks: super::walk::Walks,
    /// Where native code leaves the elements of an array that a method will return (see
    /// `walk::LIST`).
    #[cfg(feature = "jit")]
    pub(crate) room: Vec<u64>,
    /// The debugger attached to JS on the shared loop (`debugger;` stops in it).
    pub(crate) debug: lumen_vm::bytecode::debug::DebugSlot<JsLang>,
}

impl Interp {
    /// The function that calls its first argument, on the receiver that the second one is, with what the
    /// array in the third one has. No script finds it.
    pub(crate) fn call_list(&self) -> &Value {
        self.vm_shared.call_list.get_or_init(|| Value::Obj(self.make_native("", 3, crate::builtins::nf_call_list)))
    }

    /// The function that has the constructor its first argument is run on the instance that the second one
    /// is, with what the array in the third one has, for the `new.target` that the fourth one is. No
    /// script finds it.
    #[cfg(feature = "compiler")]
    pub(crate) fn construct_list(&self) -> &Value {
        self.vm_shared.construct_list.get_or_init(|| Value::Obj(self.make_native("", 4, crate::builtins::nf_construct_list)))
    }

    /// The next direct frame is a `[[Construct]]` for `target`, or where that is undefined for what it
    /// runs.
    #[inline]
    fn constructs(&mut self, target: Value) {
        self.vm_shared.construct_next = true;
        discard(std::mem::replace(&mut self.pending_new_target, target));
    }

    /// What the `[[Construct]]` of `callee` that starts is for.
    #[inline]
    fn takes_target(&mut self, callee: &Value) -> Value {
        match std::mem::take(&mut self.pending_new_target) {
            Value::Undefined => callee.clone(),
            target => target,
        }
    }
}

impl State {
    #[inline]
    fn push_frame(&mut self, f: Frame) {
        self.frames.push(f);
    }

    #[inline]
    fn pop_frame(&mut self) {
        // A root has no return bookkeeping. Drop the frame in place. Its
        // environment stays with the suspended body when borrowed.
        self.frames.truncate(self.frames.len().saturating_sub(1));
    }

    /// [`pop_frame`](Self::pop_frame) of the innermost frame, handing out what the exit needs
    /// (bits, chunk, saved `new.target`) so a frame that owns nothing is discarded without
    /// running its drop glue.
    #[inline(always)]
    fn pop_direct(&mut self) -> Option<(u8, *const Chunk, Option<Value>)> {
        let n = self.frames.len();
        let top = self.frames.last_mut()?;
        let (bits, chunk, nt) = (top.bits, top.chunk, top.saved_nt.take());
        if bits & F_OWNED == 0 {
            // SAFETY: the frame's environment is borrowed (never dropped) and `saved_nt` was
            // taken, so nothing is left to drop.
            unsafe { self.frames.set_len(n - 1) };
        } else {
            self.frames.pop();
        }
        Some((bits, chunk, nt))
    }
}

/// Drop `v`, running its drop glue only when it holds a count.
#[inline(always)]
fn discard(v: Value) {
    if matches!(v, Value::Undefined | Value::Empty | Value::Null | Value::Bool(_) | Value::Num(_)) {
        std::mem::forget(v);
    } else {
        drop(v);
    }
}

/// Write `v` over register `p`, running the old value's drop glue only when it holds a count
/// (the glue dispatches on the tag through an indirect jump; registers mostly hold trivial
/// values here).
#[inline(always)]
unsafe fn put(p: *mut Value, v: Value) {
    if !matches!(*p, Value::Undefined | Value::Empty | Value::Null | Value::Bool(_) | Value::Num(_)) {
        std::ptr::drop_in_place(p);
    }
    std::ptr::write(p, v);
}

#[cfg(feature = "jit")]
pub(crate) fn env_bits(e: &Env) -> usize {
    const _: () = assert!(std::mem::size_of::<Env>() == std::mem::size_of::<usize>());
    // SAFETY: an `Env` is one pointer; its bits are copied, not the count.
    unsafe { std::mem::transmute_copy::<Env, usize>(e) }
}

/// The chunk's shared-loop function, once Lumen IR gave it one.
#[inline]
pub(crate) fn closure(chunk: &Chunk) -> Option<&Closure<JsLang>> {
    chunk.shared.get()?.as_deref()
}

/// Run `chunk`'s function `c`, the code of `callee`, with its slots already seeded (`slots`,
/// drained) and `this` bound, in run environment `env`.
#[inline(never)]
pub(crate) fn run_frame(
    i: &mut Interp,
    chunk: &Chunk,
    c: &Closure<JsLang>,
    callee: Value,
    env: &Env,
    slots: &mut Vec<Value>,
    this_val: Value,
) -> Result<Value, Abrupt> {
    let mut th = i.vm_shared.threads.pop().unwrap_or_default();
    i.vm_shared.push_frame(Frame::root(chunk, env.clone()));
    let args = slots.drain(..).chain(std::iter::once(this_val));
    let lang = JsLang::of(i);
    // SAFETY: the chunk owns `c` and outlives this call.
    let r = unsafe { call_closure(lang, &mut th, c, callee, ExactLen(args, chunk.n_slots + 1)) };
    let out = match r {
        Ok(rets) => {
            let v = th.rets(rets).first().cloned().unwrap_or_default();
            th.pop_rets(rets);
            Ok(v)
        }
        Err(Value::Empty) => Err(i
            .vm_shared
            .abrupt
            .take()
            .unwrap_or_else(|| Abrupt::Throw(Value::Undefined))),
        Err(e) => Err(Abrupt::Throw(e)),
    };
    i.vm_shared.pop_frame();
    i.vm_shared.threads.push(th);
    // The VM has returned past every handler in this body. A derived
    // constructor that returns a primitive or an uninitialized receiver
    // must raise its error in the caller, outside any body-local catch.
    if chunk.is_derived() {
        out.and_then(|v| derived_result(i, v))
    } else {
        out
    }
}

/// A thread for the body of a generator or an asynchronous function.
pub(crate) fn body_thread(i: &mut Interp) -> Box<JsThread> {
    i.vm_shared.ended.pop().unwrap_or_else(|| {
        let mut th = Box::<JsThread>::default();
        th.set_yieldable(true);
        th
    })
}

/// The body on `th`, which [`body_thread`] gave, ended.
pub(crate) fn body_ended(i: &mut Interp, mut th: Box<JsThread>) {
    // The most that are kept, and the most slots that one of them has.
    const MOST: usize = 64;
    const SLOTS: usize = 256;
    if i.vm_shared.ended.len() < MOST && th.slots() <= SLOTS {
        th.reset();
        i.vm_shared.ended.push(th);
    }
}

/// A call from native code of `callee`, a function object that Lumen IR wrote, as the bytecode
/// makes a direct call: [`enter_direct`] sets up what the call needs. The arguments are taken.
pub(crate) fn call_direct(i: &mut Interp, callee: &Value, this: &Value, args: &mut [Value]) -> Result<Value, Abrupt> {
    let mut th = i.vm_shared.threads.pop().unwrap_or_default();
    let lang = JsLang::of(i);
    let out = match call1_on(lang, &mut th, this.clone(), callee.clone(), args.iter_mut().map(std::mem::take)) {
        Ok(v) => Ok(v),
        Err(Value::Empty) => Err(i.vm_shared.abrupt.take().unwrap_or_else(|| Abrupt::Throw(Value::Undefined))),
        Err(e) => Err(Abrupt::Throw(e)),
    };
    i.vm_shared.threads.push(th);
    out
}

/// What a derived constructor that Lumen IR wrote returned: an object, or the hole of a `this` that
/// was never set.
fn derived_result(i: &mut Interp, v: Value) -> Result<Value, Abrupt> {
    match v {
        Value::Obj(_) => Ok(v),
        Value::Empty | Value::Undefined => {
            Err(i.throw("ReferenceError", "derived constructor returned without calling super()"))
        }
        _ => Err(i.throw("TypeError", "a derived constructor may only return an object or undefined")),
    }
}

/// The function object of `code`, which Lumen IR wrote, with the values of `captured` and over `env`: an
/// ordinary function of the interpreter whose calls run that.
#[inline]
pub(crate) fn function_object(
    i: &mut Interp,
    code: &Rc<Proto<JsLang>>,
    captured: impl ExactSizeIterator<Item = Value>,
    env: Env,
) -> Value {
    let Some(ir) = code.data.ir.as_ref() else { unreachable!("a closure of code that Lumen IR wrote") };
    if let Some((m, direct)) = mould_of(i, ir, code) {
        let (kind, proto) = ((m.plain, m.builds), function_proto(i, &ir.func).clone());
        return Value::Obj(crate::value::Object::new_closure(proto, m.props.clone(), kind, ir.func.clone(), env, code, captured, direct));
    }
    first_function(i, Closure::over(code.clone(), captured.collect()), env)
}

/// Whether a function of `func` is made like the one before it: a generator has a prototype object of its
/// own from the start.
#[inline]
fn has_mould(i: &Interp, func: &crate::ast::Function) -> bool {
    !func.is_generator && !i.multi_realm()
}

/// The prototype of the function objects of `func`, which [`has_mould`].
#[inline]
fn function_proto<'a>(i: &'a Interp, func: &crate::ast::Function) -> &'a crate::value::Gc {
    let own = if func.is_async { i.extra_protos.get("%AsyncFunction.prototype%") } else { None };
    own.unwrap_or(&i.function_proto)
}

/// What the functions of `code`, which has `ir`, are made after, if anything yet, and whether calls enter
/// it as it is.
#[inline]
fn mould_of<'a>(i: &Interp, ir: &'a IrFunction, code: &Proto<JsLang>) -> Option<(&'a Mould, bool)> {
    let m = ir.mould.get().filter(|_| has_mould(i, &ir.func))?;
    Some((m, m.direct && enters_directly(code)))
}

/// Whether native code can make the functions of `code` itself, and whether calls enter it as it is then.
#[cfg(feature = "jit")]
pub(crate) fn is_placed(i: &Interp, code: &Proto<JsLang>) -> Option<bool> {
    let ir = code.data.ir.as_ref().filter(|_| code.has_closures())?;
    mould_of(i, ir, code).map(|m| m.1)
}

/// What such functions are like.
#[cfg(feature = "jit")]
pub(crate) fn like_functions(i: &Interp, code: &Rc<Proto<JsLang>>) -> Option<crate::value::Specimen> {
    let direct = is_placed(i, code)?;
    let ir = code.data.ir.as_ref()?;
    let (m, proto) = (ir.mould.get()?, function_proto(i, &ir.func));
    crate::value::Specimen::of_function(proto, &m.props, (m.plain, m.builds), (&ir.func, &i.global_env), code, code.nupvals.into(), direct)
}

/// [`function_object`] of closure `c` for a kind of function that no mould is for, or that has none yet.
#[cold]
#[inline(never)]
fn first_function(i: &mut Interp, c: Closure<JsLang>, env: Env) -> Value {
    let Some(ir) = c.proto.data.ir.as_ref() else { unreachable!("a closure of code that Lumen IR wrote") };
    let func = ir.func.clone();
    // The properties of a sloppy one have functions of the realm in them, which is still to get those at
    // first. A mould may outlive it, but not what those functions refer to (`reflect::release_getters`).
    let usual = has_mould(i, &func) && (!super::reflect::is_legacy(&func) || super::reflect::own_props_ready(i));
    let name = c.proto.name.clone();
    let v = if name.is_empty() {
        i.make_function(func, env)
    } else {
        let (v, named) = i.make_function_named(func, env, Some(&*name));
        if !named {
            i.set_fn_name(&v, &name);
        }
        v
    };
    if let Value::Obj(o) = &v {
        let mut b = o.borrow_mut();
        if usual {
            let mut props = b.props.clone();
            props.share_entries();
            // Every environment that the code makes its functions in is within the same others.
            let direct = matches!(&b.call, crate::value::Callable::User(u) if u.env.try_borrow().is_ok_and(|e| !e.under_with()));
            let _ = ir.mould.set(Mould { props, plain: b.ic_plain.get(), builds: b.is_constructor, direct });
        }
        if let crate::value::Callable::User(u) = &mut b.call {
            u.body = Some(c);
            // Native code enters a function it made without a look at this.
            resolve_direct_slow(u);
        }
    }
    v
}

/// What a call runs: the body of a function object that Lumen IR wrote, or a closure made for the call.
pub(crate) enum FnBody {
    Of(crate::value::Gc),
    Own(Box<Closure<JsLang>>),
}

impl std::ops::Deref for FnBody {
    type Target = Closure<JsLang>;
    fn deref(&self) -> &Closure<JsLang> {
        match self {
            FnBody::Own(c) => c,
            FnBody::Of(o) => {
                // SAFETY: only an object without a body gets one, and it has it for as long as it is there.
                match unsafe { o.try_borrow_unguarded() }.map(|o| &o.call) {
                    Ok(crate::value::Callable::User(u)) => u.body.as_ref().expect("a function with a body"),
                    _ => unreachable!("a function with a body"),
                }
            }
        }
    }
}

/// The body of a function object that Lumen IR wrote.
pub(crate) fn body_of(o: &crate::value::Gc) -> Option<FnBody> {
    match &o.try_borrow().ok()?.call {
        crate::value::Callable::User(u) => u.body.as_ref().map(|_| FnBody::Of(o.clone())),
        _ => None,
    }
}

/// Whether `o` is a function that runs in a frame of its caller's thread once its code is written.
#[inline]
pub(crate) fn is_shell(o: &crate::value::Gc) -> bool {
    use translate::{FN_KNOWN, FN_SUSPENDS};
    // SAFETY: a pure read.
    let Ok(b) = (unsafe { o.try_borrow_unguarded() }) else { return false };
    let crate::value::Callable::User(u) = &b.call else { return false };
    u.body.as_ref().is_some_and(|b| b.proto.data.fn_flags.get() & (FN_KNOWN | FN_SUSPENDS) == 0)
}

/// Write the code of the function `callee` if nothing called it before.
#[inline]
pub(crate) fn ensure_written(i: &mut Interp, callee: &Value) -> Result<(), Abrupt> {
    let Value::Obj(o) = callee else { return Ok(()) };
    let code = match o.try_borrow().as_deref().map(|o| &o.call) {
        Ok(crate::value::Callable::User(u)) => match &u.body {
            Some(body) if body.proto.data.unwritten() => body.proto.clone(),
            _ => return Ok(()),
        },
        _ => return Ok(()),
    };
    crate::ir::write(i, &code)
}

/// Run the main function of a script or module that Lumen IR wrote, in the environment `env` with
/// `this` as its receiver.
#[inline(never)]
pub(crate) fn run_main(i: &mut Interp, c: &Closure<JsLang>, env: &Env, this: Value) -> Result<Value, Abrupt> {
    debug_assert!(!c.proto.shell);
    let chunk = c.proto.data.chunk();
    let mut slots = vec![Value::Undefined; chunk.n_slots];
    let saved_strict = std::mem::replace(&mut i.strict, c.proto.data.fn_flags.get() & translate::FN_STRICT != 0);
    let saved_tco = std::mem::replace(&mut i.tco_ok, false);
    let r = run_frame(i, chunk, c, Value::Undefined, env, &mut slots, this);
    i.strict = saved_strict;
    i.tco_ok = saved_tco;
    r
}

pub(crate) use lang::strict_equals;
pub(crate) use translate::{ext as extension, instance_site, receiver_fields, Data, IrFunction, Literal, Mark, Mould, OwnKey, Pattern, Spelled, Template, FN_ARROW, FN_DERIVED, FN_PLAIN, FN_PRIMED, FN_STRICT, FN_SUSPENDS};
#[cfg(feature = "embed")]
pub(crate) use translate::{FN_CLASS, FN_KNOWN};

impl State {
    /// The environment of the innermost frame.
    pub(crate) fn env(&self) -> Env {
        self.running().1.clone()
    }

    /// The code and the environment of the running function.
    #[inline(always)]
    fn running(&self) -> (&Chunk, &Env) {
        let (chunk, env) = match &self.unseen {
            Some((chunk, env)) => (*chunk, &**env),
            None => {
                let f = self.frames.last().expect("a JS frame runs");
                (f.chunk, &*f.env)
            }
        };
        // SAFETY: the chunk is alive while the function runs.
        (unsafe { &*chunk }, env)
    }
}

/// Give the code of `chunk` that runs outside any call of the shared loop (a suspended body that
/// resumes) the frame that names and environments are read from. [`leave_root`] removes it.
pub(crate) fn enter_root(i: &mut Interp, chunk: &Chunk, env: Env) {
    i.vm_shared.push_frame(Frame::root(chunk, env));
}

/// [`enter_root`] with an environment that outlives the frame.
///
/// # Safety
/// `env` stays as it is until [`leave_root`].
pub(crate) unsafe fn enter_root_in(i: &mut Interp, chunk: &Chunk, env: &Env) {
    i.vm_shared.push_frame(Frame { chunk, env: std::mem::ManuallyDrop::new(std::ptr::read(env)), bits: 0, saved_nt: None });
}

#[inline]
pub(crate) fn leave_root(i: &mut Interp) {
    i.vm_shared.pop_frame();
}

/// The completion that a run of the shared loop left behind when it answered with `Value::Empty`.
pub(crate) fn take_abrupt(i: &mut Interp) -> Option<Abrupt> {
    i.vm_shared.abrupt.take()
}

/// An iterator of a known length.
struct ExactLen<I>(I, usize);

impl<I: Iterator> Iterator for ExactLen<I> {
    type Item = I::Item;
    fn next(&mut self) -> Option<I::Item> {
        self.0.next()
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.1, Some(self.1))
    }
}

impl<I: Iterator> ExactSizeIterator for ExactLen<I> {}

/// The prototype a JS call of function object `o` enters directly on the shared loop (a new
/// frame on the caller's thread, see [`enter_direct`]): an ordinary compiled function whose
/// chunk translated. `None`: the call takes the engine's call path (`Interp::call`).
#[inline]
pub(crate) fn direct_closure(o: &crate::value::Gc) -> Option<&Closure<JsLang>> {
    // SAFETY: what a call runs changes only while nothing calls it.
    let b = unsafe { o.try_borrow_unguarded() }.ok()?;
    let crate::value::Callable::User(u) = &b.call else {
        return None;
    };
    let w = u.direct.get() as usize;
    let c = if w != 0 && !ANY_NO_DIRECT.load(std::sync::atomic::Ordering::Relaxed) {
        w as *const Closure<JsLang>
    } else {
        resolve_direct_slow(u)?
    };
    // SAFETY: the closure lives in the chunk the function object holds, alive while `o` is.
    Some(unsafe { &*c })
}

/// On once an [[IsHTMLDDA]] object exists, which is false and equals `null` and `undefined`
/// loosely, as no other object is.
#[cfg(feature = "jit")]
pub(crate) static HTML_DDA: lumen_vm::bytecode::jit::Switch = lumen_vm::bytecode::jit::Switch::new();

/// Some thread has more than one realm (see [`NO_DIRECT`]): the closures cached in function
/// objects are not trusted.
static ANY_NO_DIRECT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether an ordinary call runs the code of `p` on the caller's thread.
#[inline]
fn enters_directly(p: &lumen_vm::bytecode::Proto<JsLang>) -> bool {
    let flags = p.data.fn_flags.get();
    flags & (translate::FN_KNOWN | translate::FN_SUSPENDS) == translate::FN_KNOWN
}

/// [`direct_closure`] without the cache; caches a closure that stays valid for the function
/// object (its chunk never changes).
#[cold]
#[inline(never)]
fn resolve_direct_slow(u: &crate::value::UserCallable) -> Option<*const Closure<JsLang>> {
    if NO_DIRECT.with(|c| c.get()) {
        return None;
    }
    if let Some(body) = &u.body {
        if !enters_directly(&body.proto) || u.env.try_borrow().map_or(true, |e| e.under_with()) {
            return None;
        }
        let c = std::ptr::from_ref(body);
        u.direct.set(c.cast());
        return Some(c);
    }
    let Some(Some(chunk)) = u.func.code.get() else {
        return None;
    };
    // A derived constructor that Lumen IR did not write must enter through [[Construct]] and complete
    // in run_frame, never through an ordinary call or an inline allocation.
    // A suspending body needs its own thread.
    if chunk.is_derived() || u.func.is_generator || u.func.is_async {
        return None;
    }
    let c = chunk.shared.get()?.as_deref()?;
    if u.env.try_borrow().map_or(true, |e| e.under_with()) {
        return None;
    }
    if u.direct.get().is_null() {
        c.proto.note_function();
    }
    u.direct.set(std::ptr::from_ref(c).cast());
    Some(c)
}

/// [`Lang::frame_enter`](lumen_vm::bytecode::Lang::frame_enter) for JS: a frame pushed by a
/// direct call gets what `bytecode::enter_frame` gives an inline frame (recursion depth,
/// collector poll, `constructing` / `new.target`, the reflection frame, the bound `this`,
/// strictness flags, the activation environment, `arguments` and the rest parameter). The
/// receiver is the register below the callee. A root frame ([`run_frame`], whose callee slot
/// is empty) was set up by its caller.
pub(crate) fn enter_direct(i: &mut Interp, th: &mut JsThread, at: FrameEntry) -> Result<(), Abrupt> {
    use crate::interpreter::frames::{NO_SITE, SITE_PC};
    use translate::{FN_ARROW, FN_STRICT};
    let fo = match th.slot(at.func) {
        Value::Obj(o) => o as *const crate::value::Gc,
        _ => return Ok(()),
    };
    // SAFETY: the callee slot holds the function for the whole call; nothing below writes it.
    let fo = unsafe { &*fo };
    let fn_ptr = crate::value::Gc::as_ptr(fo) as usize;
    let (data, caller_site) = {
        let mut fr = th.frames();
        let me = fr.next().expect("the entered frame");
        // A frame with no caller on this thread was called from native code, whose site the
        // interpreter holds.
        let site = match fr.next() {
            Some(c) => c.proto.data.call_site(c.pc).map_or(NO_SITE, |p| SITE_PC | p as u32),
            None => i.cur_site,
        };
        (&me.proto.data as *const translate::Data, site)
    };
    // SAFETY: the chunk owns the callee's prototype, alive while its frame is.
    let data = unsafe { &*data };
    // A bitwise copy of the callee's environment, owning no count: the function object keeps it.
    let (env0, reflected) = {
        let b = fo.borrow();
        let crate::value::Callable::User(u) = &b.call else {
            unreachable!("a direct callee is a compiled function")
        };
        if data.fn_flags.get() == 0 {
            data.fn_flags.set(fn_flags_of(u, data.chunk()));
        }
        // SAFETY: see above; never dropped.
        (std::mem::ManuallyDrop::new(unsafe { std::ptr::read(&u.env) }), super::reflect::records(&u.func))
    };
    let flags = data.fn_flags.get();
    let (strict, arrow) = (flags & FN_STRICT != 0, flags & FN_ARROW != 0);
    let env0: Env = (*env0).clone();
    let construct = std::mem::take(&mut i.vm_shared.construct_next);
    if !construct && !i.class_info.is_empty() && i.class_info.contains_key(&fn_ptr) {
        let name = match fo.borrow().props.get("name").map(|p| p.value()) {
            Some(Value::Str(s)) => s.as_str().to_string(),
            _ => String::new(),
        };
        let msg = format!("Class constructor {name} cannot be invoked without 'new'");
        return Err(i.throw("TypeError", &msg));
    }
    i.depth += 1;
    if lumen_vm::exec::over_depth(i.depth, i.max_depth, &mut i.depth_limit) {
        i.depth -= 1;
        return Err(i.throw("RangeError", "Maximum call stack size exceeded"));
    }
    if let Err(e) = i.gc_check_amortized() {
        i.depth -= 1;
        return Err(e);
    }
    let chunk = data.chunk();
    let this_in = std::mem::take(&mut th.window_mut(at.func - 1, at.func)[0]);
    let saved_ctor;
    let mut saved_nt = None;
    if construct {
        // The instance stays below the callee for `leave_direct`.
        th.window_mut(at.func - 1, at.func)[0] = this_in.clone();
        saved_ctor = i.constructing;
        let target = i.takes_target(th.slot(at.func));
        saved_nt = Some(std::mem::replace(&mut i.new_target, target));
    } else {
        saved_ctor = std::mem::replace(&mut i.constructing, false);
        if !arrow && !matches!(i.new_target, Value::Undefined) {
            saved_nt = Some(std::mem::replace(&mut i.new_target, Value::Undefined));
        }
    }
    i.fn_frames.push(crate::interpreter::FnFrame {
        fn_ptr,
        coro: i.cur_coro,
        caller_site,
        strict,
        construct,
        extra: None,
    });
    i.cur_site = NO_SITE;
    #[cfg(feature = "profiler")]
    if i.call_trace.is_some() {
        i.trace_enter();
    }
    let this_val = if chunk.uses_this() {
        i.bind_compiled_this_flags(strict, chunk, this_in, construct)
    } else {
        drop(this_in);
        Value::Undefined
    };
    let saved_strict = std::mem::replace(&mut i.strict, strict);
    let saved_tco = std::mem::replace(&mut i.tco_ok, strict && !construct);
    let saved_field_init = i.in_field_init_code;
    let saved_agb = i.in_async_gen_body;
    if !arrow {
        i.in_field_init_code = false;
        i.in_async_gen_body = false;
    }
    let (base, nargs, np, ns) = (at.base, at.nargs, chunk.n_params, chunk.n_slots);
    let args = th.window_mut(base, base + nargs.max(ns + 1));
    let env = env0;
    if reflected {
        super::reflect::stash_arguments(i, &args[..nargs]);
    }
    // The parameters of code that Lumen IR wrote are no bindings that the object could alias.
    let args_obj = chunk.arguments_slot.map(|_| i.make_compiled_arguments_unaliased(&args[..nargs]));
    // Both reflection and the arguments object have taken their copies. Consume the surplus
    // arguments before writing either hidden slot, since those slots can overlap the tail.
    if let Some(s) = chunk.rest_slot {
        move_rest(i, args, nargs, np, s as usize);
    } else {
        args[np.min(nargs)..nargs].fill(Value::Undefined);
    }
    if let (Some(s), Some(ao)) = (chunk.arguments_slot, args_obj) {
        args[s as usize] = Value::Obj(ao);
    }
    args[ns] = this_val;
    i.vm_shared.push_frame(Frame {
        chunk: chunk as *const Chunk,
        env: std::mem::ManuallyDrop::new(env),
        bits: F_OWNED
            | F_DIRECT
            | bit(construct, F_CONSTRUCT)
            | bit(saved_ctor, F_CTOR)
            | bit(saved_strict, F_STRICT)
            | bit(saved_tco, F_TCO)
            | bit(saved_field_init, F_FIELD_INIT)
            | bit(saved_agb, F_AGB),
        saved_nt,
    });
    Ok(())
}

/// The caller has given up these registers. Move their counts straight into the packed array,
/// leaving undefined even in argument registers beyond the callee's parameter slots.
#[inline]
fn move_rest(i: &Interp, regs: &mut [Value], nargs: usize, np: usize, slot: usize) {
    let tail = &mut regs[np.min(nargs)..nargs];
    let list = i.make_array_iter(tail.iter_mut().map(std::mem::take));
    regs[slot] = list;
}


/// [`translate::Data::fn_flags`] of a function's chunk.
fn fn_flags_of(u: &crate::value::UserCallable, chunk: &Chunk) -> u8 {
    use translate::{FN_ARROW, FN_KNOWN, FN_PLAIN, FN_STRICT};
    let plain = chunk.arguments_slot.is_none() && chunk.rest_slot.is_none();
    FN_KNOWN
        | if u.func.is_strict { FN_STRICT } else { 0 }
        | if u.func.is_arrow { FN_ARROW } else { 0 }
        | if plain { FN_PLAIN } else { 0 }
}

/// [`Lang::frame_leave`](lumen_vm::bytecode::Lang::frame_leave) for JS: the exit half of
/// [`enter_direct`] (`bytecode::leave_frame`'s); a `[[Construct]]` frame returning a
/// non-object returns its instance, which [`enter_direct`] left below the callee.
pub(crate) fn leave_direct(i: &mut Interp, th: &mut JsThread, ret: Option<(usize, usize)>) {
    if !in_direct_frame(i) {
        return;
    }
    let (bits, _, nt) = i.vm_shared.pop_direct().expect("a direct frame");
    if bits & F_CONSTRUCT != 0 {
        if let Some((func, _)) = th.frame_func_base() {
            let inst = std::mem::take(&mut th.window_mut(func - 1, func)[0]);
            if let (Value::Obj(ctor), Value::Obj(o)) = (th.slot(func), &inst) {
                i.observe_construct_capacity(ctor, o);
            }
            if let Some((src, n)) = ret {
                if n >= 1 && !matches!(th.slot(src), Value::Obj(_)) {
                    th.window_mut(src, src + 1)[0] = inst;
                }
            }
        }
    }
    #[cfg(feature = "profiler")]
    if i.call_trace.is_some() {
        i.trace_exit(i.fn_frames.len());
    }
    leave_state(i, bits, nt);
}

/// [`Lang::TAIL_NEST`](lumen_vm::bytecode::Lang::TAIL_NEST) for JS: small enough for that many
/// native frames to fit the 2 MB stack of a Rust test thread.
pub(crate) const TAIL_NEST: u32 = 96;

/// [`Lang::tail_start`](lumen_vm::bytecode::Lang::tail_start) for JS: each callback from native code
/// runs on a thread of its own, so what may wait there is a share of the depth that is left.
#[inline]
pub(crate) fn tail_start(i: &Interp) -> u32 {
    TAIL_NEST.saturating_sub(i.max_depth.saturating_sub(i.depth) / 64)
}

/// [`Lang::tail_call_ok`](lumen_vm::bytecode::Lang::tail_call_ok) for JS: a `[[Construct]]`
/// frame keeps its instance to return, so a tail call does not replace it.
#[inline]
pub(crate) fn tail_call_ok(i: &Interp) -> bool {
    crate::tail_calls_enabled() && i.vm_shared.frames.last().is_none_or(|f| f.bits & F_CONSTRUCT == 0)
}

/// [`Lang::tail_leaves`](lumen_vm::bytecode::Lang::tail_leaves) for JS: whether `callee` is a
/// function that would otherwise nest another run. Only `Interp::call`, which runs root frames,
/// looks for a call that is left to it; a callback's frame ([`call_direct`]) is a direct one.
pub(crate) fn tail_leaves(i: &Interp, callee: &Value) -> bool {
    let Value::Obj(o) = callee else { return false };
    i.tco_ok
        && !in_direct_frame(i)
        && crate::tail_calls_enabled()
        && matches!(o.borrow().call, crate::value::Callable::User(_))
        && direct_closure(o).is_none()
}

/// [`Lang::tail_leave`](lumen_vm::bytecode::Lang::tail_leave) for JS: `Interp::call` makes the call once
/// this frame is gone.
pub(crate) fn tail_leave(i: &mut Interp, th: &mut JsThread, func: usize, nargs: usize) {
    let args = (func + 1..func + 1 + nargs).map(|k| th.slot(k).clone()).collect();
    i.pending_tail = Some(Box::new((th.slot(func).clone(), th.slot(func - 1).clone(), args)));
}

/// [`Lang::frame_tail`](lumen_vm::bytecode::Lang::frame_tail) for JS: [`enter_direct`], then the
/// replaced frame is dropped ([`drop_below`]).
pub(crate) fn tail_direct(i: &mut Interp, th: &mut JsThread, at: FrameEntry) -> Result<(), Abrupt> {
    enter_direct(i, th, at)?;
    drop_below(i);
    Ok(())
}

/// The innermost frame takes over what the direct frame below it saved of its caller, and that
/// frame's records go. A root frame keeps them: its caller set it up and takes it down. False,
/// with nothing changed, for the frame of a `[[Construct]]`, which returns its instance.
pub(crate) fn drop_below(i: &mut Interp) -> bool {
    let frames = &mut i.vm_shared.frames;
    let Some(below) = frames.len().checked_sub(2) else { return true };
    let bits = frames[below].bits;
    if bits & F_DIRECT == 0 || bits & F_CONSTRUCT != 0 {
        return bits & F_CONSTRUCT == 0;
    }
    let mut old = frames.remove(below);
    const SAVED: u8 = F_CTOR | F_STRICT | F_TCO | F_FIELD_INIT | F_AGB;
    let new = frames.last_mut().expect("the entered frame");
    new.bits = (new.bits & !SAVED) | (old.bits & SAVED);
    if let Some(nt) = old.saved_nt.take() {
        if let Some(v) = new.saved_nt.replace(nt) {
            discard(v);
        }
    }
    drop(old);
    let n = i.fn_frames.len();
    if n >= 2 {
        let gone = i.fn_frames.remove(n - 2);
        i.fn_frames[n - 2].caller_site = gone.caller_site;
    }
    i.depth -= 1;
    true
}

#[inline]
pub(crate) fn in_direct_frame(i: &Interp) -> bool {
    i.vm_shared.frames.last().is_some_and(|f| f.bits & F_DIRECT != 0)
}

/// Put back the engine state a direct frame (popped) saved when it was entered: its `bits` and
/// saved `new.target`.
#[inline(always)]
fn leave_state(i: &mut Interp, b: u8, nt: Option<Value>) {
    i.strict = b & F_STRICT != 0;
    i.tco_ok = b & F_TCO != 0;
    i.in_field_init_code = b & F_FIELD_INIT != 0;
    i.in_async_gen_body = b & F_AGB != 0;
    let top = i.fn_frames.pop().expect("the frame's call record");
    i.cur_site = top.caller_site;
    i.constructing = b & F_CTOR != 0;
    if let Some(nt) = nt {
        discard(std::mem::replace(&mut i.new_target, nt));
    }
    i.depth -= 1;
}

/// `ext::NEW_PREP` on a direct construct: the instance (`OrdinaryCreateFromConstructor` with
/// `new.target` the callee), when `callee` is entered directly as a constructor.
pub(crate) fn direct_instance(i: &mut Interp, callee: &Value) -> Result<Option<crate::value::Gc>, Abrupt> {
    let Value::Obj(o) = callee else { return Ok(None) };
    ensure_written(i, callee)?;
    if direct_closure(o).is_none() || !super::is_inline_ctor(i, callee) {
        return Ok(None);
    }
    i.materialize_fn(o);
    let own = super::class_fields::own_prototype(o);
    let proto = own.map_or_else(|| i.get_member(callee, "prototype"), Ok)?;
    Ok(Some(instance(i, o, proto)))
}

/// [`direct_instance`] when the constructor's `prototype` is an own data property (nothing
/// runs and nothing throws).
#[cfg(feature = "jit")]
pub(super) fn direct_instance_plain(i: &mut Interp, callee: &Value) -> Option<crate::value::Gc> {
    let Value::Obj(o) = callee else { return None };
    if direct_closure(o).is_none() || !super::is_inline_ctor(i, callee) {
        return None;
    }
    i.materialize_fn(o);
    let proto = super::class_fields::own_prototype(o)?;
    Some(instance(i, o, proto))
}

fn instance(i: &mut Interp, ctor: &crate::value::Gc, proto: Value) -> crate::value::Gc {
    let proto = match proto {
        Value::Obj(p) => p,
        _ => i.object_proto.clone(),
    };
    i.empty_instance(ctor, Some(proto))
}
