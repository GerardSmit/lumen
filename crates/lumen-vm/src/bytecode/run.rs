//! The dispatch loop, monomorphized per language.
//!
//! The working state of the innermost frame (pc, register pointer, code and constant pointers)
//! lives in locals, written back to the frame only when control leaves it (calls, throws,
//! suspensions). Bytecode-to-bytecode calls and returns switch frames inside the loop: no native
//! recursion. Fast paths (number arithmetic and compares, the language's fast hooks) are
//! inline; every slow path goes through a `#[cold]` wrapper, after which the register pointer is
//! reloaded (a slow path may run code that grows the stack).

use std::ptr;

mod threaded;

use super::insn::{a_of, b_of, c_of, d_of, e_of, in_tail, op_of, Insn, DEFINES};
#[cfg(feature = "jit")]
use super::jit::{self, JitMode, Outcome};
use super::lang::{CallOther, Callee, ExtCtx, ExtFlow, IterStep, NativeCall, NativeRet, PassedArgs, PassedCall, Site, VmError};
use super::op::{ArithOp, CmpOp, Op, RegType, CMP_NEGATE, EXT_BASE, NIL_NULL};
use super::debug::{attn, on_break, poll, BreakFlow, BREAK};
use super::operator;
use super::step;
use super::thread::{Frame, Thread};
use super::{Closure, Lang, Proto};
use crate::exec::attention::Running;
use crate::exec::{over_depth, unwind, FrameOps, Handler, Suspend};
use crate::kind::Kinds;

/// How a run of the loop ended (errors are the `Err` side).
pub enum Exit<V> {
    /// The base frame returned `n` values: the top `n` slots of the thread.
    Return(usize),
    /// The thread suspended (`Yield`, a yielding native, or an extension op's `Await`).
    Suspend(Suspend<V>),
}

/// Push a frame for closure `c` whose window starts at slot `func` with `nargs` arguments.
/// Returns whether to run the callee's native code (see [`jit`]).
///
/// # Safety
/// `c` is the closure held by the value in slot `func`; the window is inside the stack.
#[inline(always)]
pub(super) unsafe fn enter<L: Lang>(
    lang: &mut L,
    th: &mut Thread<L>,
    c: *const Closure<L>,
    func: usize,
    nargs: usize,
    want: i32,
) -> Result<bool, L::Value> {
    enter_as(lang, th, c, func, nargs, want, false)
}

/// Whether some of `nargs` arguments are behind the registers of `p`, which has no variable arguments. It
/// does not read them and has to be entered without them: it would forget them when a call that it makes
/// lowers the top.
#[inline(always)]
fn behind<L: Lang>(p: &Proto<L>, nargs: usize) -> bool {
    !(L::BIND_ARGS || L::FRAME_HOOKS) && nargs > p.max_stack as usize
}

/// A call can skip the full entry checks only if it can count one more
/// entry without a stack limit refresh, a poll or debugger work.
#[inline(always)]
pub(super) fn ready_for_call<L: Lang>(th: &Thread<L>, depth: u32) -> bool {
    th.attention.get() == 0 && depth < th.limit && depth <= th.max_depth && (!L::SAFEPOINTS || th.poll_in > 1)
}

/// [`enter`] for the common kind of call: of the closure in `*slot` with fixed parameters, in a stack
/// that has room for its frame, with nothing due on the way. `caller` is the function that calls and
/// where its call ends (none for native code). False, with nothing changed, for another one. `CODE`: the
/// function has native code, which is to run in the frame; one without is not entered then.
///
/// # Safety
/// As for [`enter`].
#[inline(always)]
pub(super) unsafe fn enter_quick<L: Lang, const CODE: bool>(
    lang: &mut L,
    th: &mut Thread<L>,
    c: *const Closure<L>,
    slot: *mut L::Value,
    nargs: usize,
    want: i32,
    caller: Option<(&Proto<L>, usize)>,
    eager: bool,
) -> bool {
    let p = &(*c).proto;
    let (np, depth) = (p.nparams as usize, th.frames.len() as u32 + 1);
    // Let call_code try the entry on words before counting another call
    // towards a separate stack entry.
    #[cfg(feature = "jit")]
    if !CODE && jit::has_words(p) {
        return false;
    }
    if p.vararg || p.bind || (L::BIND_ARGS && nargs != np) || !ready_for_call(th, depth) {
        return false;
    }
    let mut tails = tails(lang, th);
    if L::TAIL_NEST != 0 && caller.is_some_and(|(p, pc)| in_tail(p.code[pc - 1], p.code[pc])) {
        if tails >= L::TAIL_NEST {
            return false;
        }
        tails += 1;
    }
    let to = slot.add(1);
    let base = to.offset_from(th.stack.as_ptr()) as usize;
    let extent = base + p.max_stack as usize;
    if extent > th.stack.len() || behind::<L>(p, nargs) || !(if CODE { starts_code(lang, p) } else { p.tier.entry_quiet(eager) }) {
        return false;
    }
    for i in nargs..np {
        step::put::<L>(to.add(i), Default::default());
    }
    if L::FRAME_HOOKS && !lang.frame_enter_quick(&*c, &*slot, to, nargs, caller) {
        return false;
    }
    if L::SAFEPOINTS {
        th.poll_in -= 1;
    }
    if let Some((_, pc)) = caller {
        th.frames.last_mut().unwrap_unchecked().pc = pc as u32;
    }
    th.frames.push(Frame {
        closure: c,
        func: base as u32 - 1,
        base: base as u32,
        extent: extent as u32,
        pc: 0,
        nvarargs: 0,
        handlers: th.handlers.len() as u32,
        want,
        tails,
    });
    true
}

/// [`enter_quick`] for a function with variable arguments: its registers begin behind its arguments.
///
/// # Safety
/// As for [`enter`].
#[inline(always)]
pub(super) unsafe fn enter_varargs<L: Lang, const CODE: bool>(
    lang: &mut L,
    th: &mut Thread<L>,
    c: *const Closure<L>,
    slot: *mut L::Value,
    nargs: usize,
    want: i32,
    caller: Option<(&Proto<L>, usize)>,
    eager: bool,
) -> bool {
    let p = &(*c).proto;
    let (np, depth) = (p.nparams as usize, th.frames.len() as u32 + 1);
    if L::FRAME_HOOKS || L::BIND_ARGS || p.bind || !ready_for_call(th, depth) {
        return false;
    }
    let mut tails = tails(lang, th);
    if L::TAIL_NEST != 0 && caller.is_some_and(|(p, pc)| in_tail(p.code[pc - 1], p.code[pc])) {
        if tails >= L::TAIL_NEST {
            return false;
        }
        tails += 1;
    }
    let func = slot.offset_from(th.stack.as_ptr()) as usize;
    let base = func + 1 + nargs;
    let extent = base + p.max_stack as usize;
    if extent.max(base + np) > th.stack.len()
        || !(if CODE { starts_code(lang, p) } else { p.tier.entry_quiet(eager) })
    {
        return false;
    }
    let first = slot.add(1);
    for i in 0..np {
        let given = if i < nargs { ptr::replace(first.add(i), Default::default()) } else { Default::default() };
        step::put::<L>(first.add(nargs + i), given);
    }
    if L::SAFEPOINTS {
        th.poll_in -= 1;
    }
    if let Some((_, pc)) = caller {
        th.frames.last_mut().unwrap_unchecked().pc = pc as u32;
    }
    th.frames.push(Frame {
        closure: c,
        func: func as u32,
        base: base as u32,
        extent: extent as u32,
        pc: 0,
        nvarargs: nargs.saturating_sub(np) as u32,
        handlers: th.handlers.len() as u32,
        want,
        tails,
    });
    true
}

/// [`Frame::tails`] of a frame about to be pushed, whose call the innermost frame counted if it is one
/// in tail position.
#[inline(always)]
fn tails<L: Lang>(lang: &L, th: &Thread<L>) -> u32 {
    if L::TAIL_NEST == 0 {
        return 0;
    }
    th.frames.last().map_or_else(|| lang.tail_start(), |f| f.tails)
}

/// Count the call of a closure that `frame`, one of `p`, makes at `pc`, if it is in tail
/// position: all that is left of the frame is to return.
#[cfg(feature = "jit")]
#[inline(always)]
pub(super) fn note_tail<L: Lang>(frame: &mut Frame<L>, p: &Proto<L>, pc: usize) {
    if L::TAIL_NEST != 0 && in_tail(p.code[pc], p.code[pc + 1]) {
        frame.tails += 1;
    }
}

/// Whether an entry of `p` runs its native code.
#[inline(always)]
fn starts_code<L: Lang>(lang: &L, p: &Proto<L>) -> bool {
    #[cfg(feature = "jit")]
    return L::JIT.is_some() && p.tier.fstate.get() == crate::exec::tier::FS_CODE && !p.debug.trapped() && lang.jit_mode() != JitMode::Off;
    #[cfg(not(feature = "jit"))]
    {
        let _ = (lang, p);
        false
    }
}

/// [`enter`], for a tail call (`tail`: see [`Lang::frame_tail`]).
#[inline(always)]
unsafe fn enter_as<L: Lang>(
    lang: &mut L,
    th: &mut Thread<L>,
    c: *const Closure<L>,
    func: usize,
    nargs: usize,
    want: i32,
    tail: bool,
) -> Result<bool, L::Value> {
    let p: &Proto<L> = &(*c).proto;
    let depth = th.frames.len() as u32 + 1;
    if over_depth(depth, th.max_depth, &mut th.limit) {
        return Err(overflow(lang));
    }
    if L::SAFEPOINTS {
        th.poll_in -= 1;
        if th.poll_in <= 0 || th.attention.get() & attn::ANY != 0 {
            entry_safepoint(lang, th, func + 1 + nargs)?;
        }
    } else if th.attention.get() & attn::ANY != 0 {
        entry_safepoint(lang, th, func + 1 + nargs)?;
    }
    let np = p.nparams as usize;
    let nargs = if L::BIND_ARGS && (p.bind || nargs != np) {
        if L::DEFAULTS && !p.bind && !p.vararg && nargs < np && fill_defaults(th, func, nargs, np, p.max_stack as usize) {
            np
        } else {
            bind_args(lang, th, &*c, func, nargs)?
        }
    } else {
        nargs
    };
    let (base, nvar) = if p.vararg {
        vararg_shift(th, func, nargs, np, p.max_stack as usize)
    } else {
        (func + 1, 0)
    };
    let extent = base + p.max_stack as usize;
    th.ensure(extent);
    if !p.vararg {
        th.clear(base + nargs, base + np);
        if behind::<L>(p, nargs) {
            th.clear(extent, base + nargs);
        }
    }
    let tails = tails(lang, th);
    th.frames.push(Frame {
        closure: c,
        func: func as u32,
        base: base as u32,
        extent: extent as u32,
        pc: 0,
        nvarargs: nvar as u32,
        handlers: th.handlers.len() as u32,
        want,
        tails,
    });
    if L::FRAME_HOOKS {
        frame_enter(lang, th, func, base, nargs, tail)?;
    }
    if p.tier.entry_due(|| eager(lang)) {
        return Ok(entry_hook(lang, th, p));
    }
    Ok(false)
}

/// Replace the current frame with its tail callee, preserving the result
/// destination, counted arguments, and any extra owner needed by byrefs.
/// The interpreter and native callers use the same entry polls and rollback.
///
/// # Safety
/// The innermost frame is live with its PC saved. `c` is held at `func`,
/// followed by `nargs` arguments. Nonzero `hold` names a register plus one. With
/// [`Lang::CALL_RECEIVER`] the receiver below the callee moves along, and nothing is held.
#[inline]
pub(super) unsafe fn enter_tail<L: Lang>(
    lang: &mut L,
    th: &mut Thread<L>,
    c: *const Closure<L>,
    func: usize,
    nargs: usize,
    hold: usize,
) -> Result<bool, L::Value> {
    // An argument may point into storage owned by this
    // activation. Reserve one hidden slot below the
    // function, independent of fixed/variadic argument count.
    let base = th.frames.last().unwrap_unchecked().base as usize;
    let owner = (hold != 0).then(|| th.stack[base + hold - 1].clone());
    let mut f = th.frames.pop().unwrap_unchecked();
    th.handlers.truncate(f.handlers as usize);
    let result = f.func as usize;
    let dst = result + if owner.is_some() { 2 } else { 0 };
    // Keep the old closure valid in case a safepoint
    // raises while the old frame still has to unwind.
    let previous = std::mem::take(&mut th.stack[result]);
    let s = th.stack.as_mut_ptr();
    let below = usize::from(L::CALL_RECEIVER);
    debug_assert!(below == 0 || owner.is_none(), "a call with a receiver holds no owner");
    if dst != func {
        for i in 0..=nargs + below {
            let v = ptr::replace(s.add(func - below + i), Default::default());
            *s.add(dst - below + i) = v;
        }
    }
    let hi = (f.extent as usize).max(func + 1 + nargs);
    th.clear(dst + 1 + nargs, hi);
    match enter_as(lang, th, c, dst, nargs, f.want, true) {
        Ok(native) => {
            if let Some(owner) = owner {
                // enter may have grown the stack. The function
                // is in the caller's result slot as well.
                th.stack[result] = th.stack[dst].clone();
                th.stack[result + 1] = owner;
                th.frames.last_mut().unwrap_unchecked().func = f.func;
            }
            drop(previous);
            Ok(native)
        }
        Err(e) => {
            th.stack[result] = previous;
            // Its registers are empty now, and none of them holds an owner.
            f.base = f.func + 1;
            th.frames.push(f);
            Err(e)
        }
    }
}

/// The call in tail position of the closure `c` that the innermost frame makes (its pc saved past
/// the call), when [`Lang::TAIL_NEST`] of them wait already: [`enter_tail`] after the frames of this
/// run, those from `stop` on, that only wait for the innermost one went. `None`, for a call like any
/// other, when that one has to stay: the language keeps it, or it is at the bottom of the stack, with
/// no slot for a receiver.
///
/// # Safety
/// As for [`enter_tail`]; the frames from `stop` on run no native code.
#[cold]
#[inline(never)]
unsafe fn replace<L: Lang>(
    lang: &mut L,
    th: &mut Thread<L>,
    stop: usize,
    c: *const Closure<L>,
    func: usize,
    nargs: usize,
) -> Result<Option<bool>, L::Value> {
    let bottom = |f: &Frame<L>| L::CALL_RECEIVER && f.func == 0;
    if th.frames.last().is_none_or(bottom) || !lang.tail_call_ok(th) {
        return Ok(None);
    }
    while th.frames.len() > stop + 1 {
        let n = th.frames.len();
        let (below, top) = (th.frames[n - 2], th.frames[n - 1]);
        let (code, at) = (&below.proto().code, below.pc as usize);
        let waits = at != 0 && in_tail(code[at - 1], code[at]);
        if !waits || bottom(&below) || below.handlers != top.handlers || (L::FRAME_HOOKS && !lang.frame_drop()) {
            break;
        }
        // The slot results go to also holds the function its frame runs.
        th.stack.swap(below.func as usize, top.func as usize);
        th.frames.pop();
        *th.frames.last_mut().unwrap_unchecked() = Frame { func: below.func, want: below.want, tails: below.tails, ..top };
    }
    enter_tail(lang, th, c, func, nargs, 0).map(Some)
}

/// [`Lang::frame_enter`] (or for a tail call [`Lang::frame_tail`]) for the frame just pushed; on
/// an error the frame is popped again.
#[inline]
pub(super) fn frame_enter<L: Lang>(
    lang: &mut L,
    th: &mut Thread<L>,
    func: usize,
    base: usize,
    nargs: usize,
    tail: bool,
) -> Result<(), L::Value> {
    let at = super::lang::FrameEntry { func, base, nargs };
    let r = if tail { lang.frame_tail(th, at) } else { lang.frame_enter(th, at) };
    if r.is_err() {
        th.frames.pop();
    }
    r
}

/// [`Lang::fill_defaults`] for the call at slot `func` (a prototype of `np` parameters and
/// `max_stack` registers whose frame starts at `func + 1`).
#[inline]
fn fill_defaults<L: Lang>(th: &mut Thread<L>, func: usize, nargs: usize, np: usize, max_stack: usize) -> bool {
    th.ensure(func + 1 + max_stack);
    let (f, rest) = th.stack[func..func + 1 + np].split_at_mut(1);
    L::fill_defaults(&f[0], &mut rest[nargs..])
}

#[cold]
#[inline(never)]
fn bind_args<L: Lang>(lang: &mut L, th: &mut Thread<L>, c: &Closure<L>, func: usize, nargs: usize) -> Result<usize, L::Value> {
    let floor = th.floor;
    th.floor = func + 1;
    th.top = func + 1 + nargs;
    let r = lang.bind_args(th, c, NativeCall { func, nargs });
    th.floor = floor;
    r?;
    Ok(c.proto.nparams as usize)
}

/// Whether prototypes compile at their first entry or backedge.
#[inline(always)]
pub(super) fn eager<L: Lang>(_lang: &L) -> bool {
    #[cfg(feature = "jit")]
    return L::JIT.is_some() && _lang.jit_mode() == JitMode::Eager;
    #[cfg(not(feature = "jit"))]
    false
}

#[inline(always)]
fn interpreter_only<L: Lang>(_lang: &L) -> bool {
    #[cfg(feature = "jit")]
    return L::JIT.is_none() || _lang.jit_mode() == JitMode::Off;
    #[cfg(not(feature = "jit"))]
    true
}

/// Maximum size of an outermost frame without loop entries that the trace policy leaves
/// interpreted.
#[cfg(feature = "jit")]
pub(super) const SHORT_ENTRY: usize = 32;

#[inline(always)]
fn entry_hook<L: Lang>(lang: &mut L, th: &mut Thread<L>, p: &Proto<L>) -> bool {
    if p.debug.trapped() {
        super::debug::enter_twin(lang, th);
        return false;
    }
    #[cfg(feature = "jit")]
    if L::JIT.is_some() && p.tier.fstate.get() == crate::exec::tier::FS_CODE {
        // Short functions too: a callback a native calls in a loop (an array method's) is the
        // outermost frame of its thread, and its native code still beats interpreting it.
        return lang.jit_mode() != JitMode::Off;
    }
    #[cfg(feature = "jit")]
    if L::JIT.is_some() {
        return jit::on_entry(lang, th, p);
    }
    hot_entry(lang, p);
    false
}

/// The native entry to take at loop header `pc` (0: none).
#[inline(always)]
fn backedge_hook<L: Lang>(lang: &mut L, th: &mut Thread<L>, p: &Proto<L>, pc: usize) -> u32 {
    #[cfg(feature = "jit")]
    if L::JIT.is_some() {
        return jit::on_backedge(lang, th, p, pc);
    }
    #[cfg(not(feature = "jit"))]
    let _ = th;
    hot_backedge(lang, p, pc);
    0
}

/// A vararg callee's frame starts above all its arguments; the fixed parameters move up and the
/// varargs stay below the new base.
#[cold]
#[inline(never)]
fn vararg_shift<L: Lang>(th: &mut Thread<L>, func: usize, nargs: usize, np: usize, max: usize) -> (usize, usize) {
    let base = func + 1 + nargs;
    th.ensure(base + max.max(np));
    for i in 0..np {
        th.stack[base + i] = if i < nargs {
            std::mem::take(&mut th.stack[func + 1 + i])
        } else {
            Default::default()
        };
    }
    (base, nargs.saturating_sub(np))
}

#[cold]
#[inline(never)]
fn overflow<L: Lang>(lang: &mut L) -> L::Value {
    lang.vm_error(VmError::StackOverflow)
}

#[cold]
#[inline(never)]
pub(super) fn safepoint<L: Lang>(lang: &mut L, th: &mut Thread<L>, pc: usize) -> Result<(), L::Value> {
    step::slow_entry(th, pc);
    th.attention.remove(attn::ANY);
    super::ticks::poll(lang, th)
}

/// The safepoint of a call about to enter a frame (the caller's pc saved past the call, its
/// arguments in place): recursion without loops polls here.
#[cold]
#[inline(never)]
fn entry_safepoint<L: Lang>(lang: &mut L, th: &mut Thread<L>, args_end: usize) -> Result<(), L::Value> {
    th.attention.remove(attn::ANY);
    // A reentrant call from the poll must leave the entire incoming
    // window alone. A tail transfer already popped the old frame and
    // can pass more arguments than the remaining caller reserved.
    let floor = th.floor;
    th.floor = floor.max(args_end);
    let result = super::ticks::poll(lang, th);
    th.floor = floor;
    result
}

#[cold]
#[inline(never)]
fn hot_entry<L: Lang>(lang: &mut L, p: &Proto<L>) {
    lang.hot_entry(p);
}

#[cold]
#[inline(never)]
fn hot_backedge<L: Lang>(lang: &mut L, p: &Proto<L>, pc: usize) {
    lang.hot_backedge(p, pc);
}

/// Move `n` results from slot `src` to `dst` as a caller wanting `want` of them sees them
/// (padding with `Default`), then clear `dst + count..clear_to`. Returns the count placed.
///
/// # Safety
/// `src..src + n`, `dst..dst + count` and `..clear_to` are in the stack; `dst <= src`.
#[inline(always)]
pub(super) unsafe fn ret_move<L: Lang>(
    th: &mut Thread<L>,
    src: usize,
    n: usize,
    dst: usize,
    want: i32,
    clear_to: usize,
) -> usize {
    let s = th.stack.as_mut_ptr();
    let count = if want < 0 { n } else { want as usize };
    if count == 1 && n != 0 {
        // The usual single result needs neither a move loop nor padding.
        if src != dst {
            step::shift::<L>(s.add(src), s.add(dst));
        }
    } else if count != 0 {
        let moved = n.min(count);
        if src != dst {
            for i in 0..moved {
                step::shift::<L>(s.add(src + i), s.add(dst + i));
            }
        }
        for i in moved..count {
            step::put::<L>(s.add(dst + i), Default::default());
        }
    }
    if dst + count < clear_to {
        step::clear_frame::<L>(std::slice::from_raw_parts_mut(s.add(dst + count), clear_to - dst - count));
    }
    count
}

/// Pop the innermost frame returning `n` values from slot `src`: the frame and the count placed
/// for its caller. `top` ends after the results: everything above is cleared, and a stale `top`
/// would make every later return clear up to it again.
///
/// # Safety
/// A frame is on the stack; `src..src + n` are in the stack.
#[inline(always)]
pub(super) unsafe fn pop_return<L: Lang>(lang: &mut L, th: &mut Thread<L>, src: usize, n: usize) -> (Frame<L>, usize) {
    if L::FRAME_HOOKS {
        lang.frame_leave(th, Some((src, n)));
    } else if let Some(owner) = th.tail_owner() {
        lang.tail_return(th.frames.last().unwrap_unchecked().proto(), owner);
    }
    let f = th.frames.pop().unwrap_unchecked();
    th.handlers.truncate(f.handlers as usize);
    let hi = (f.extent as usize).max(th.top.min(th.stack.len()));
    let count = ret_move(th, src, n, f.func as usize, f.want, hi);
    th.top = f.func as usize + count;
    (f, count)
}

#[cold]
#[inline(never)]
pub(super) fn native<L: Lang>(lang: &mut L, th: &mut Thread<L>, func: usize, nargs: usize) -> Result<NativeRet, L::Value> {
    th.floor = func + 1;
    th.top = func + 1 + nargs;
    lang.call_native(th, NativeCall { func, nargs })
}

/// A synchronous callback or native tail call has no instruction to
/// receive a suspended result. Hide the enclosing coroutine's yield
/// permission while scheduling decisions are made in that callback.
#[inline]
pub(super) fn native_sync<L: Lang>(lang: &mut L, th: &mut Thread<L>, func: usize, nargs: usize) -> Result<NativeRet, L::Value> {
    if !L::YIELD_AT_POLL {
        return native(lang, th, func, nargs);
    }
    let yieldable = std::mem::replace(&mut th.yieldable, false);
    let result = native(lang, th, func, nargs);
    th.yieldable = yieldable;
    result
}

#[cold]
#[inline(never)]
pub(super) fn other<L: Lang>(lang: &mut L, th: &mut Thread<L>, func: usize, nargs: usize) -> Result<CallOther, L::Value> {
    if let Some(nargs) = pass_on(lang, th, func, nargs, true) {
        return Ok(CallOther::Retry { nargs });
    }
    #[cfg(feature = "jit")]
    if let Some(f) = th.frames.last().filter(|_| L::CALL_FEEDBACK) {
        f.proto().jit.note_slow((f.pc as usize).wrapping_sub(1));
    }
    th.floor = func + 1;
    th.top = func + 1 + nargs;
    lang.call_other(th, NativeCall { func, nargs })
}

/// Make the call in the window at `func` the one it stands for, if what it calls passes it on
/// ([`Lang::passes_call`]): with how many arguments. `noted`: the innermost frame is past the instruction
/// that makes it.
pub(super) fn pass_on<L: Lang>(lang: &mut L, th: &mut Thread<L>, func: usize, nargs: usize, noted: bool) -> Option<usize> {
    let call = lang.passes_call(&th.stack[func])?;
    if call.how == PassedArgs::Held {
        return pass_held(lang, th, func, nargs, call, noted);
    }
    let place = |k: u8| match k {
        0 => (L::CALL_RECEIVER && func > 0).then(|| func - 1),
        k => (k as usize <= nargs).then_some(func + k as usize),
    };
    let callee = place(call.callee)?;
    let f = &th.stack[callee];
    if matches!(L::callee(f), Callee::Other) && !lang.takes_passed(f) {
        return None;
    }
    let list = match call.how {
        PassedArgs::Each | PassedArgs::Held => None,
        PassedArgs::List { optional } => {
            let mut list = std::mem::take(&mut th.passed);
            if !place(call.args).map_or(optional, |k| lang.passed_list(&th.stack[k], optional, &mut list)) {
                list.clear();
                th.passed = list;
                return None;
            }
            Some(list)
        }
    };
    let given = |k: u8| place(k).map(|k| th.stack[k].clone()).unwrap_or_default();
    if call.fills.is_some_and(|k| !lang.passes_fill(&given(call.callee), &given(call.receiver), &given(k))) {
        if let Some(mut list) = list {
            list.clear();
            th.passed = list;
        }
        return None;
    }
    let take = |th: &mut Thread<L>, k: u8| place(k).map(|k| std::mem::take(&mut th.stack[k])).unwrap_or_default();
    let receiver = take(th, call.receiver);
    let f = take(th, call.callee);
    let passes = std::mem::replace(&mut th.stack[func], f);
    if L::CALL_RECEIVER && func > 0 {
        th.stack[func - 1] = receiver;
    }
    let first = func + 1;
    let count = match list {
        None => {
            let from = call.args as usize;
            let count = (nargs + 1).saturating_sub(from);
            for k in 0..count {
                th.stack.swap(first + k, func + from + k);
            }
            count
        }
        Some(mut list) => {
            let count = list.len();
            th.ensure(first + count);
            for (k, v) in list.drain(..).enumerate() {
                th.stack[first + k] = v;
            }
            th.passed = list;
            count
        }
    };
    th.stack[first..first + nargs].iter_mut().skip(count).for_each(|v| *v = Default::default());
    note_passed(lang, th, call, &passes, count, noted);
    drop(passes);
    Some(count)
}

/// Keep that `passes` passed the call of the innermost frame on.
#[inline]
fn note_passed<L: Lang>(lang: &L, th: &Thread<L>, call: PassedCall, passes: &L::Value, count: usize, noted: bool) {
    #[cfg(feature = "jit")]
    if let Some(f) = th.frames.last().filter(|_| noted && L::CALL_FEEDBACK && jit_feedback(lang)) {
        f.proto().jit.note_passed::<L>((f.pc as usize).wrapping_sub(1), call, (passes, lang), count);
    }
    #[cfg(not(feature = "jit"))]
    let _ = (lang, th, call, passes, count, noted);
}

/// [`pass_on`] for [`PassedArgs::Held`].
fn pass_held<L: Lang>(lang: &mut L, th: &mut Thread<L>, func: usize, nargs: usize, call: PassedCall, noted: bool) -> Option<usize> {
    let mut held = std::mem::take(&mut th.passed);
    lang.held_call(&th.stack[func], &mut held);
    let made = match held.first() {
        Some(f) => (!L::CALL_RECEIVER || func > 0) && (!matches!(L::callee(f), Callee::Other) || lang.takes_passed(f)),
        None => false,
    };
    if !made {
        held.clear();
        th.passed = held;
        return None;
    }
    let (first, more) = (func + 1, held.len().saturating_sub(2));
    let count = nargs + more;
    th.ensure(first + count);
    for k in (0..nargs).rev() {
        th.stack.swap(first + k, first + more + k);
    }
    let mut parts = held.drain(..);
    let passes = std::mem::replace(&mut th.stack[func], parts.next().unwrap_or_default());
    let receiver = parts.next().unwrap_or_default();
    if L::CALL_RECEIVER {
        th.stack[func - 1] = receiver;
    }
    for (k, v) in parts.enumerate() {
        th.stack[first + k] = v;
    }
    th.passed = held;
    note_passed(lang, th, call, &passes, count, noted);
    Some(count)
}

/// Has the language write the function in slot `func`, which a call wants to run.
#[cold]
#[inline(never)]
pub(super) fn write_callee<L: Lang>(lang: &mut L, th: &mut Thread<L>, func: usize, nargs: usize) -> Result<(), L::Value> {
    th.floor = func + 1;
    th.top = func + 1 + nargs;
    let f = th.stack[func].clone();
    lang.write_callee(&f)
}

/// How [`builtin`] went.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum InPlace {
    /// Nothing happened: the call is made the ordinary way.
    No,
    Yes,
    /// The stack was made larger for the results, so it is in another place.
    Moved,
}

/// Run a non-closure call in place: whether it was, or the error of a
/// native that failed. Pure math can inform later native lowering. Other built-ins must recheck the
/// live callee every time, including in an AOT image.
///
/// # Safety
/// The call window is in the stack of `th`, and nothing lies above it.
#[inline]
pub(super) unsafe fn builtin<L: Lang>(
    lang: &mut L,
    th: &mut Thread<L>,
    p: &Proto<L>,
    last: usize,
    func: usize,
    nargs: usize,
    want: i32,
) -> Result<InPlace, L::Value> {
    if want != 1 && want != 0 {
        return if L::LEAF_RESULTS { several(lang, th, func, nargs, want) } else { Ok(InPlace::No) };
    }
    let w = th.stack.as_mut_ptr().add(func);
    let args = std::slice::from_raw_parts(w.add(1), nargs);
    #[cfg(not(feature = "jit"))]
    let _ = (p, last);
    let math = if L::MATH { lang.math_call(&*w, args) } else { None };
    #[cfg(feature = "jit")]
    if (L::EACH || L::RAW_ENTRIES) && math.is_none() && !p.jit.use_known::<L>(last, &*w) && jit_feedback(lang) {
        if let Some(at) = lang.native_called(&*w, args) {
            p.jit.note_use::<L>(last, lang, &*w.add(at), (at != 0).then(|| &*w));
        }
    }
    if let Some(m) = math {
        let Some(v) = args.get(m.at as usize..).and_then(|a| m.f.eval::<L>(a)) else {
            #[cfg(feature = "jit")]
            if L::EACH && m.at == 0 && jit_feedback(lang) {
                p.jit.note_no_math::<L>(last, lang, &*w);
            }
            return Ok(InPlace::No);
        };
        #[cfg(feature = "jit")]
        if jit_feedback(lang) {
            p.jit.note_math::<L>(last, &m, &*w, args);
        }
        answer(lang, p, last, w, nargs, want, v);
        return Ok(InPlace::Yes);
    }
    if L::NATIVE_LEAVES && th.attention.get() == 0 && (!L::CALL_RECEIVER || func != 0) {
        let receiver = L::CALL_RECEIVER.then(|| &*w.sub(1));
        match lang.native_leaf((p, last), &*w, receiver, args) {
            Some(Ok(v)) => answer(lang, p, last, w, nargs, want, v),
            Some(Err(e)) => return Err(e),
            None => return Ok(InPlace::No),
        }
        return Ok(InPlace::Yes);
    }
    Ok(InPlace::No)
}

/// [`builtin`] for a call that wants all results (`-1`) or a number of them.
#[inline(never)]
unsafe fn several<L: Lang>(lang: &mut L, th: &mut Thread<L>, func: usize, nargs: usize, want: i32) -> Result<InPlace, L::Value> {
    let w = th.stack.as_mut_ptr().add(func);
    let args = std::slice::from_raw_parts(w.add(1), nargs);
    let math = if L::MATH { lang.math_call(&*w, args) } else { None };
    let mut many = false;
    let result = match math.and_then(|m| args.get(m.at as usize..).and_then(|a| m.f.eval::<L>(a))) {
        Some(v) => Some(Ok(v)),
        None if th.attention.get() != 0 => None,
        None => lang.native_leaf_all(&*w, args, &mut th.several, &mut many),
    };
    let first = match result {
        Some(Ok(v)) => v,
        Some(Err(e)) => {
            th.several.clear();
            return Err(e);
        }
        None => return Ok(InPlace::No),
    };
    let n = if many { th.several.len() } else { 1 };
    let count = if want < 0 { n } else { want as usize };
    if want < 0 {
        th.top = func + count;
    }
    if !many {
        step::put_returned::<L>(w, first);
        for k in 1..count.max(nargs + 1) {
            step::put::<L>(w.add(k), Default::default());
        }
        return Ok(InPlace::Yes);
    }
    th.ensure(func + count);
    let to = th.stack.as_mut_ptr().add(func);
    let mut values = th.several.drain(..);
    for k in 0..count.max(nargs + 1) {
        let v = if k < count { values.next() } else { None };
        step::put::<L>(to.add(k), v.unwrap_or_default());
    }
    Ok(if to == w { InPlace::Yes } else { InPlace::Moved })
}

/// Put the result `v` of a call at `w` with `nargs` arguments in place.
#[inline(always)]
#[cfg_attr(not(feature = "jit"), allow(unused_variables))]
pub(super) unsafe fn answer<L: Lang>(
    lang: &L,
    p: &Proto<L>,
    last: usize,
    w: *mut L::Value,
    nargs: usize,
    want: i32,
    v: L::Value,
) {
    #[cfg(feature = "jit")]
    if L::KIND_FEEDBACK && want == 1 && jit_feedback(lang) {
        p.jit.note_kind::<L>(last, &v);
    }
    if want == 1 {
        step::put_returned::<L>(w, v);
    } else {
        step::put::<L>(w, Default::default());
    }
    for i in 1..=nargs {
        step::put::<L>(w.add(i), Default::default());
    }
}

/// Only dynamic compilation consumes call, branch and result samples.
/// These predictions never affect interpreter semantics or inline caches.
#[inline(always)]
#[cfg(feature = "jit")]
fn jit_feedback<L: Lang>(lang: &L) -> bool {
    jit::backend_available::<L>() && !matches!(lang.jit_mode(), JitMode::Off | JitMode::AotOnly)
}

/// Complete a pure leaf call without a frame. Normal entry
/// handles depth checks, pending polls, breakpoints and tier transitions.
///
/// # Safety
/// The closure is held by the callee slot, and the complete call window
/// (including the receiver, when present) is in the stack.
#[inline]
pub(super) unsafe fn direct_leaf<L: Lang>(
    lang: &mut L,
    th: &mut Thread<L>,
    closure: *const Closure<L>,
    func: usize,
    nargs: usize,
) -> bool {
    let c = &*closure;
    let p = &c.proto;
    let depth = th.frames.len() as u32 + 1;
    if (L::CALL_RECEIVER && func == 0) || !ready_for_call(th, depth)
        || p.bind || p.vararg || (L::BIND_ARGS && nargs != p.nparams as usize) || p.debug.locked()
    {
        return false;
    }
    let base = func + 1;
    let room = (th.limit - depth).min(th.max_depth - depth + 1);
    let entries = if L::SAFEPOINTS { th.poll_in as u32 - 1 } else { u32::MAX };
    let budget = super::CallBudget::new(entries, room);
    let Some((value, used)) = lang.direct_leaf(c, &th.stack[func], &th.stack[base..base + nargs], budget) else {
        return false;
    };
    debug_assert!((1..=entries).contains(&used));
    if L::SAFEPOINTS {
        th.poll_in -= used as i32;
    }
    let hi = (base + (p.max_stack as usize).max(nargs)).max(th.top).min(th.stack.len());
    let stack = th.stack.as_mut_ptr();
    if L::CALL_RECEIVER {
        step::put::<L>(stack.add(func - 1), Default::default());
    }
    step::put::<L>(stack.add(func), value);
    step::clear_frame::<L>(&mut th.stack[base..hi]);
    th.top = base;
    true
}

/// A native's results (the top `n` slots) placed at `func` for a caller wanting `want`.
#[inline]
pub(super) unsafe fn finish_native<L: Lang>(th: &mut Thread<L>, func: usize, n: usize, want: i32) {
    let top = th.top;
    let n = n.min(top - func);
    let count = ret_move(th, top - n, n, func, want, top);
    if want < 0 {
        th.top = func + count;
    }
}

/// Park the thread at the `Yield` `w` of its innermost frame, whose pc is behind it.
#[inline]
pub(super) fn yielded<L: Lang>(th: &mut Thread<L>, w: u32) -> L::Value {
    let first = th.frames.last().map_or(0, |f| f.base as usize) + a_of(w);
    let (b, want) = (b_of(w), c_of(w) as i32 - 1);
    if b == 2 {
        th.out.clear();
        th.resume = Some((first, want));
        return std::mem::take(&mut th.stack[first]);
    }
    let n = if b != 0 { b - 1 } else { th.top.saturating_sub(first) };
    suspend_values(th, first, n, first, want)
}

/// Park the thread at a suspension: the first value is the suspension's, the rest go to `out`.
#[cold]
#[inline(never)]
pub(super) fn suspend_values<L: Lang>(th: &mut Thread<L>, first: usize, n: usize, dst: usize, want: i32) -> L::Value {
    th.out.clear();
    let mut v = L::Value::default();
    for i in 0..n {
        let x = std::mem::take(&mut th.stack[first + i]);
        if i == 0 {
            v = x;
        } else {
            th.out.push(x);
        }
    }
    th.resume = Some((dst, want));
    v
}

/// Report a throw passing instruction `pc` of frame `f` ([`Lang::throw_at`]), in every function
/// whose code runs there.
fn passes<L: Lang>(lang: &mut L, exc: &mut L::Value, f: &Frame<L>, pc: usize, raised: bool) {
    // SAFETY: the closure lives while its frame does.
    let closure = unsafe { &*f.closure };
    let p = &closure.proto;
    #[cfg(feature = "jit")]
    if let Some(inlined) = &p.inlined {
        for (k, (func, pc)) in inlined.at(pc).enumerate() {
            let closure = match func.map(|k| L::callee(&p.consts[k])) {
                Some(Callee::Closure(c)) => c,
                _ => closure,
            };
            lang.throw_at(exc, Site { proto: &closure.proto.base(), closure, pc, raised: raised && k == 0 });
        }
        return;
    }
    lang.throw_at(exc, Site { proto: p, closure, pc, raised });
}

/// The frame stack during an unwind; the exception rides along so each caller frame left can
/// be shown it ([`Lang::throw_at`]).
struct Unwinder<'a, L: Lang> {
    lang: &'a mut L,
    th: &'a mut Thread<L>,
    stop: usize,
    exc: Option<L::Value>,
}

impl<L: Lang> FrameOps<()> for Unwinder<'_, L> {
    fn pop_handler(&mut self) -> Option<Handler> {
        self.th.settle();
        let f = self.th.frames.last()?;
        while self.th.handlers.len() > f.handlers as usize {
            let h = self.th.handlers.pop()?;
            if !self.exc.as_ref().is_some_and(|e| L::passes_handler(e, f.proto(), h.catch_pc)) {
                return Some(h);
            }
        }
        if L::FRAME_CATCH {
            let (catch_pc, reg) = L::frame_catch(f.proto())?;
            Some(Handler { catch_pc, stack_depth: f.base as usize + reg as usize })
        } else {
            None
        }
    }

    fn deliver(&mut self, h: Handler, _: ()) {
        let exc = self.exc.take().unwrap_or_default();
        self.th.stack[h.stack_depth] = exc;
        if let Some(f) = self.th.frames.last_mut() {
            f.pc = h.catch_pc as u32;
        }
    }

    fn leave_frame(&mut self) -> bool {
        if self.th.frames.len() <= self.stop + 1 {
            return false;
        }
        if L::UNWIND_HOOK {
            if let Some(exc) = self.exc.as_ref() {
                self.lang.frame_unwind(self.th, exc);
            }
        }
        self.th.pop_frame(self.lang);
        let f = *self.th.frames.last().expect("caller frame");
        if let Some(exc) = self.exc.as_mut() {
            passes(self.lang, exc, &f, (f.pc as usize).saturating_sub(1), false);
        }
        true
    }
}

/// A throw at instruction `pc` of the innermost frame: `Ok` once a handler of this run caught
/// it (the catching frame is innermost, its pc at the handler), `Err` with the stop frame
/// popped when none did. `raised`: the instruction raised it (else it came out of a callee
/// run outside this loop: native code's calls).
#[cold]
#[inline(never)]
fn throw<L: Lang>(
    lang: &mut L,
    th: &mut Thread<L>,
    stop: usize,
    mut exc: L::Value,
    pc: usize,
    raised: bool,
) -> Result<(), L::Value> {
    if raised {
        super::debug::on_throw(lang, th, &exc, pc);
    }
    let f = *th.frames.last().expect("frame");
    passes(lang, &mut exc, &f, pc, raised);
    if !lang.catchable(&exc) {
        while th.frames.len() > stop {
            if L::UNWIND_HOOK {
                lang.frame_unwind(th, &exc);
            }
            th.pop_frame(lang);
        }
        return Err(exc);
    }
    let mut u = Unwinder {
        lang: &mut *lang,
        th: &mut *th,
        stop,
        exc: Some(exc),
    };
    match unwind(&mut u, ()) {
        Ok(_) => Ok(()),
        Err(()) => {
            let exc = u.exc.take().unwrap_or_default();
            if L::UNWIND_HOOK {
                lang.frame_unwind(th, &exc);
            }
            th.pop_frame(lang);
            Err(exc)
        }
    }
}

/// Run the innermost frame of `th` until frame `stop` returns or the thread suspends, first
/// throwing `pending` `(exception, pc, raised)` there (see [`throw`]).
/// `jit_pc`: the pc at which its native code is to run, 0 when it was just entered (see [`enter`]).
#[inline]
pub(super) fn dispatch<L: Lang>(
    lang: &mut L,
    th: &mut Thread<L>,
    stop: usize,
    pending: Option<(L::Value, usize, bool)>,
    jit_pc: Option<u32>,
) -> Result<Exit<L::Value>, L::Value> {
    let outer = std::mem::replace(&mut th.loop_stop, stop as u32);
    // SAFETY: the thread stays in place while it runs.
    let _running = (th.nest <= 1).then(|| {
        let held = super::ticks::counts(lang);
        unsafe { Running::new(th.polls(held), held) }
    });
    debug_assert!(std::ptr::eq(lumen_common::work::counters().requests, &th.attention), "another thread runs in between");
    #[cfg(feature = "jit")]
    th.jit.arrive(th.nest);
    #[cfg(feature = "jit")]
    let r = match jit_pc.and_then(|pc| jit::run_parked(lang, th, pc)) {
        Some(Outcome::Suspend(v)) => Ok(Exit::Suspend(Suspend::Yield(v))),
        Some(Outcome::Returned(func, count)) if th.frames.len() == stop => {
            th.top = func + count;
            Ok(Exit::Return(count))
        }
        ran => dispatch_loop(lang, th, stop, pending, ran),
    };
    #[cfg(not(feature = "jit"))]
    let r = {
        debug_assert!(jit_pc.is_none());
        dispatch_loop(lang, th, stop, pending)
    };
    th.loop_stop = outer;
    match r {
        Ok(Exit::Suspend(Suspend::Yield(v))) if L::YIELD_AT_POLL && th.nest > 1 => Err(th.set_aside(stop, v)),
        r => r,
    }
}

#[inline(never)]
fn dispatch_loop<L: Lang>(
    lang: &mut L,
    th: &mut Thread<L>,
    stop: usize,
    mut pending: Option<(L::Value, usize, bool)>,
    #[cfg(feature = "jit")] mut ran: Option<Outcome<L::Value>>,
) -> Result<Exit<L::Value>, L::Value> {
    // A policy change during a callback may cost samples until the next
    // dispatch. Entry and backedge checks always use the current policy.
    #[cfg(feature = "jit")]
    let feedback = (L::CALL_FEEDBACK || L::KIND_FEEDBACK || L::BRANCH_FEEDBACK) && jit_feedback(lang);
    #[cfg(not(feature = "jit"))]
    let feedback = false;
    // Only the instruction pointer, registers, constants and closure live in locals (they stay
    // in machine registers); everything else is re-derived from the frame on slower paths.
    let mut cl: *const Closure<L>;
    let mut consts: *const L::Value;
    let mut ip: *const u32;
    let mut regs: *mut L::Value;
    let mut st = threaded::State::new(eager(lang), feedback, stop);

    macro_rules! proto {
        () => {
            (std::rc::Rc::as_ptr(&(&*cl).proto))
        };
    }
    macro_rules! ups {
        () => {
            (&*cl).upvals
        };
    }
    macro_rules! code {
        () => {
            (*proto!()).code.as_ptr()
        };
    }
    macro_rules! pc {
        () => {
            ip.offset_from(code!()) as usize
        };
    }
    macro_rules! frame {
        () => {
            th.frames.last().unwrap_unchecked()
        };
    }
    macro_rules! base {
        () => {
            frame!().base as usize
        };
    }
    macro_rules! load {
        () => {{
            let f = frame!();
            cl = f.closure;
            st.enter(&*cl);
            consts = (*proto!()).consts.as_ptr();
            ip = code!().add(f.pc as usize);
            regs = th.stack.as_mut_ptr().add(f.base as usize);
        }};
    }
    macro_rules! reload {
        () => {
            regs = th.stack.as_mut_ptr().add(base!())
        };
    }
    macro_rules! save {
        ($pc:expr) => {
            th.frames.last_mut().unwrap_unchecked().pc = $pc as u32
        };
    }
    macro_rules! r {
        ($i:expr) => {
            (*regs.add($i))
        };
    }
    macro_rules! set {
        ($i:expr, $v:expr) => {
            step::put::<L>(regs.add($i), $v)
        };
    }
    macro_rules! dup {
        ($e:expr) => {
            step::copy_val::<L>($e)
        };
    }
    macro_rules! k {
        ($i:expr) => {
            (*consts.add($i))
        };
    }
    macro_rules! jump {
        ($w:expr) => {
            ip = ip.offset(d_of($w))
        };
    }
    // SAFETY (whole loop): `Builder::finish` verified every register operand against
    // `max_stack`, every constant / upvalue / prototype / IC index, every branch target, and
    // that code cannot run past its end; `enter` sized the stack to the frame's extent, and
    // `regs` is reloaded after anything that may grow the stack. The closure of the innermost
    // frame is alive while its `func` slot holds it, which only the frame's own return, tail
    // call or unwind changes.
    unsafe {
        'outer: loop {
            // Return `$n` values from slot `$src` out of the innermost frame.
            // Back in a caller after its call returned: what the call gave it, for native code.
            macro_rules! note_result {
                () => {
                    #[cfg(feature = "jit")]
                    if L::KIND_FEEDBACK && feedback {
                        let cw = *ip.sub(1);
                        if op_of(cw) == Op::Call as u8 && c_of(cw) == 2 {
                            (*proto!()).jit.note_kind::<L>(pc!() - 1, &*regs.add(a_of(cw)));
                        }
                    }
                };
            }
            macro_rules! ret {
                ($src:expr, $n:expr) => {{
                    let (done, count) = pop_return(lang, th, $src, $n);
                    if th.frames.len() == stop {
                        return Ok(Exit::Return(count));
                    }
                    if operator::finishes::<L>(done.want) {
                        if let Err((e, at)) = operator::finish(lang, th, done, count) {
                            pending = Some((e, at, true));
                            continue 'outer;
                        }
                        load!();
                    } else {
                        load!();
                        note_result!();
                    }
                }};
            }
            // The complete continuation is now in the VM frames. Never
            // park midway through a tail transfer or across a nested call.
            macro_rules! yield_at_poll {
                () => {
                    if th.yield_pending() {
                        th.attention.remove(attn::YIELD);
                        return Ok(Exit::Suspend(Suspend::Yield(Default::default())));
                    }
                };
            }
            // Run the innermost frame's native code from entry `$k` (its pc saved).
            #[cfg(feature = "jit")]
            macro_rules! native {
                ($k:expr) => {
                    outcome!(jit::run(lang, th, $k))
                };
            }
            // Go on after a run of native code.
            #[cfg(feature = "jit")]
            macro_rules! outcome {
                ($out:expr) => {{
                    match $out {
                        Outcome::Resume => {
                            yield_at_poll!();
                            load!();
                        }
                        Outcome::Return(src, n) => ret!(src, n),
                        Outcome::Returned(func, count) => {
                            if th.frames.len() == stop {
                                th.top = func + count;
                                return Ok(Exit::Return(count));
                            }
                            load!();
                            note_result!();
                        }
                        Outcome::Throw(e, at, raised) => {
                            pending = Some((e, at, raised));
                            continue 'outer;
                        }
                        Outcome::Suspend(v) => return Ok(Exit::Suspend(Suspend::Yield(v))),
                    }
                }};
            }
            macro_rules! backedge {
                () => {
                    if (*proto!()).tier.backedge_due(|| eager(lang), || pc!()) {
                        save!(pc!());
                        if poll(lang, th) {
                            load!();
                            continue;
                        }
                        if L::SAFEPOINTS || th.attention.get() & attn::ANY != 0 {
                            th.turned((*proto!()).tier.turns_due());
                            // Already at the loop header, which may be pc 0: blame the header, not the
                            // instruction before the pc as `tri!` does.
                            if let Err(e) = safepoint(lang, th, pc!()) {
                                pending = Some((e, (*proto!()).insn_start(pc!()), true));
                                continue 'outer;
                            }
                        }
                        yield_at_poll!();
                        let k = backedge_hook(lang, th, &*proto!(), pc!());
                        if k != 0 {
                            #[cfg(feature = "jit")]
                            native!(k);
                        } else {
                            reload!();
                        }
                    } else if th.attention.get() != 0 {
                        save!(pc!());
                        if poll(lang, th) {
                            load!();
                            continue;
                        }
                        if th.attention.get() & attn::ANY != 0 {
                            if let Err(e) = safepoint(lang, th, pc!()) {
                                pending = Some((e, (*proto!()).insn_start(pc!()), true));
                                continue 'outer;
                            }
                        }
                        yield_at_poll!();
                        reload!();
                    }
                };
            }
            if let Some((e, at, raised)) = pending.take() {
                if L::YIELD_AT_POLL && th.aside.is_some() {
                    return Ok(Exit::Suspend(Suspend::Yield(th.put_back(at))));
                }
                throw(lang, th, stop, e, at, raised)?;
            }
            load!();
            #[cfg(feature = "jit")]
            if let Some(out) = ran.take() {
                outcome!(out);
            }
            'dispatch: loop {
                if threaded::ON {
                    ip = threaded::run(ip, regs, consts, &mut st, lang, th);
                    if let Some(frame) = st.entered() {
                        (cl, regs, consts) = frame;
                        if let Some(e) = st.failed() {
                            pending = Some((e, pc!(), true));
                            continue 'outer;
                        }
                    }
                    #[cfg(feature = "jit")]
                    if let Some(out) = st.outcome() {
                        outcome!(out);
                        continue;
                    }
                }
                let mut w = *ip;
                ip = ip.add(1);
                macro_rules! tri {
                    ($e:expr) => {
                        match $e {
                            Ok(v) => v,
                            Err(e) => {
                                let at = (*proto!()).insn_start(pc!() - 1);
                                // Past the instruction, as for calls: `throw_at` may walk the frames.
                                save!(pc!());
                                pending = Some((e, at, true));
                                continue 'outer;
                            }
                        }
                    };
                }
                // The pc a slow path saves: past the instruction (and its auxiliary words).
                macro_rules! at {
                    () => {
                        move || pc!()
                    };
                }
                macro_rules! truthy {
                    ($i:expr) => {
                        tri!(step::truthy(lang, th, &mut regs, $i, at!()))
                    };
                }
                // Keep adjacent reads of the same kind in one dispatch arm.
                // Each step still materializes its result, takes its own slow
                // path and reports feedback at the original pc. A patched
                // breakpoint never matches the next opcode.
                macro_rules! reads {
                    ($op:ident, $body:block) => {{
                        loop {
                            $body
                            #[cfg(feature = "jit")]
                            if L::KIND_FEEDBACK && feedback {
                                (*proto!()).jit.note_kind::<L>(pc!() - 1, &*regs.add(a_of(w)));
                            }
                            let next = *ip;
                            if op_of(next) != Op::$op as u8 {
                                break;
                            }
                            w = next;
                            ip = ip.add(1);
                        }
                    }};
                }
                macro_rules! arith {
                    ($aop:expr, $y:expr) => {{
                        let (x, y) = (regs.add(b_of(w)) as *const L::Value, $y);
                        // The fast path leaves the arm directly: merging it with the slow path's
                        // exit costs the whole loop (worse register allocation).
                        if let Some(v) = step::arith_fast::<L>($aop, &*x, &*y) {
                            set!(a_of(w), v);
                            continue;
                        }
                        tri!(step::arith_miss(lang, th, &mut regs, a_of(w), $aop, x, y, at!()));
                    }};
                }
                // Select the scalar representation in the opcode switch. Keep
                // the uncommon dynamic fallback separate from successful runs.
                macro_rules! typed {
                    ($kind:ident, $read:ident, $wrap:ident, $eval:path) => {{
                        if (RegType::$kind != RegType::I64 || L::HAS_INT)
                            && step::typed_run::<L, _>(w, &mut ip, regs, RegType::$kind, L::$read, L::$wrap, $eval)
                        {
                            continue;
                        }
                        let generic = ArithOp::of(Op::from_u8(op_of(w)).unwrap()).unwrap();
                        arith!(generic, regs.add(c_of(w)));
                    }};
                }
                macro_rules! cmp_val {
                    ($cop:expr) => {{
                        #[cfg(feature = "jit")]
                        if feedback && L::KIND_FEEDBACK && matches!($cop, CmpOp::Eq | CmpOp::Ne) {
                            (*proto!()).jit.note_compared::<L>(pc!() - 1, &r!(b_of(w)), &r!(c_of(w)));
                        }
                        tri!(step::compare(lang, th, &mut regs, a_of(w), $cop, b_of(w), c_of(w), at!()));
                    }};
                }
                macro_rules! jump_if {
                    ($taken:expr) => {{
                        let taken = $taken;
                        #[cfg(feature = "jit")]
                        if L::BRANCH_FEEDBACK && feedback {
                            (*proto!()).jit.note_branch(pc!() - 1, taken);
                        }
                        if taken {
                            jump!(w);
                        }
                    }};
                }
                macro_rules! cmp_jump {
                    ($cop:expr) => {{
                        let aux = *ip;
                        ip = ip.add(1);
                        let y = (aux & 0xff) as usize;
                        #[cfg(feature = "jit")]
                        if feedback && L::KIND_FEEDBACK && matches!($cop, CmpOp::Eq | CmpOp::Ne) {
                            (*proto!()).jit.note_compared::<L>(pc!() - 1, &r!(a_of(w)), &r!(y));
                        }
                        let t = match step::cmp_fast::<L>($cop, &r!(a_of(w)), &r!(y)) {
                            Some(t) => t,
                            None => tri!(step::compare_truth_miss(lang, th, &mut regs, $cop, a_of(w), y, at!())),
                        };
                        jump_if!(t != (aux & CMP_NEGATE != 0));
                    }};
                }
                macro_rules! keyic {
                    () => {{
                        if c_of(w) == 0 {
                            let x = *ip;
                            ip = ip.add(1);
                            ((x & 0xffff) as usize, (x >> 16) as usize)
                        } else {
                            let (x, y) = (*ip, *ip.add(1));
                            ip = ip.add(2);
                            (x as usize, y as usize)
                        }
                    }};
                }
                // A call of the value in slot `$func` with `$nargs` arguments, `$want` results.
                macro_rules! call {
                    ($func:expr, $nargs:expr, $want:expr) => {{
                        let func: usize = $func;
                        let mut nargs: usize = $nargs;
                        let want: i32 = $want;
                        save!(pc!());
                        loop {
                            match L::callee(&*th.stack.as_ptr().add(func)) {
                                Callee::Closure(c) => {
                                    let c = c as *const Closure<L>;
                                    #[cfg(feature = "jit")]
                                    if L::CALL_FEEDBACK && feedback {
                                        (*proto!()).jit.note_callee::<L>(pc!() - 1, &(*c).proto);
                                    }
                                    #[cfg(feature = "jit")]
                                    if L::INLINE_CALLS {
                                        let receiver = (nargs != 0).then(|| &*th.stack.as_ptr().add(func + 1));
                                        (*proto!()).note_call(pc!() - 1, receiver);
                                    }
                                    // A rejected numeric plan is permanent for this prototype.
                                    if L::DIRECT_LEAVES && !feedback && want == 1
                                        && (&*c).proto.numeric.get().is_none_or(Option::is_some)
                                        && interpreter_only(lang)
                                        && direct_leaf(lang, th, c, func, nargs)
                                    {
                                        break;
                                    }
                                    let mut entered = None;
                                    if L::TAIL_NEST != 0 && in_tail(w, *ip) {
                                        if frame!().tails >= L::TAIL_NEST {
                                            entered = tri!(replace(lang, th, stop, c, func, nargs));
                                        }
                                        if entered.is_none() {
                                            th.frames.last_mut().unwrap_unchecked().tails += 1;
                                        }
                                    }
                                    let _native = match entered {
                                        Some(native) => native,
                                        None => tri!(enter(lang, th, c, func, nargs, want)),
                                    };
                                    yield_at_poll!();
                                    load!();
                                    #[cfg(feature = "jit")]
                                    if _native {
                                        native!(0);
                                    }
                                    break;
                                }
                                Callee::Native | Callee::Other
                                    if (L::MATH || L::NATIVE_LEAVES || L::EACH || L::RAW_ENTRIES)
                                        && tri!(match st.tried() {
                                            Some(tried) => tried,
                                            None => builtin(lang, th, &*proto!(), pc!() - 1, func, nargs, want),
                                        }) != InPlace::No =>
                                {
                                    reload!();
                                    break;
                                }
                                Callee::Native => match tri!(native(lang, th, func, nargs)) {
                                    NativeRet::Return(n) => {
                                        finish_native(th, func, n, want);
                                        reload!();
                                        break;
                                    }
                                    NativeRet::Yield(n) => {
                                        if !th.may_suspend() {
                                            tri!(Err(lang.vm_error(VmError::YieldOutside)));
                                        }
                                        let top = th.top;
                                        let n = n.min(top - func);
                                        let v = suspend_values(th, top - n, n, func, want);
                                        th.clear(func, top);
                                        return Ok(Exit::Suspend(Suspend::Yield(v)));
                                    }
                                },
                                Callee::Shell => tri!(write_callee(lang, th, func, nargs)),
                                Callee::Other => match tri!(other(lang, th, func, nargs)) {
                                    CallOther::Return(n) => {
                                        finish_native(th, func, n, want);
                                        reload!();
                                        break;
                                    }
                                    CallOther::Retry { nargs: n } => {
                                        nargs = n;
                                        reload!();
                                    }
                                },
                            }
                        }
                    }};
                }
                let mut op = op_of(w);
                if op >= EXT_BASE
                    && op == BREAK {
                        let at = pc!() - 1;
                        save!(at);
                        match on_break(lang, th, at) {
                            Ok(BreakFlow::Run(o)) => {
                                w = o;
                                op = op_of(w);
                                reload!();
                            }
                            Ok(BreakFlow::Reload) => {
                                load!();
                                continue;
                            }
                            Ok(BreakFlow::Suspend) => return Ok(Exit::Suspend(Suspend::Yield(Default::default()))),
                            Err(e) => {
                                pending = Some((e, at, true));
                                continue 'outer;
                            }
                        }
                    }
                // Constants, moves and successful fast extensions all fall
                // through. Consume arbitrary mixtures in order, then dispatch
                // the already fetched word (including calls and all widths
                // of arithmetic). A patched instruction always stops the run.
                loop {
                    if op >= EXT_BASE {
                        let start = pc!() - 1;
                        let len = L::ext_len(op, w).max(1);
                        let insn = Insn {
                            word: w,
                            aux: if len > 1 { *ip } else { 0 },
                            aux2: if len > 2 { *ip.add(1) } else { 0 },
                            len: len as u8,
                        };
                        #[cfg(feature = "jit")]
                        if feedback && L::KIND_FEEDBACK {
                            if let Some((x, y)) = L::compares(&insn) {
                                (*proto!()).jit.note_compared::<L>(start + len - 1, &*regs.add(x), &*regs.add(y));
                            }
                        }
                        if (!L::EXT_FAST
                            || (!lang.ext_fast_for(&insn, regs, consts)
                                && !lang.ext_fast_state(th as *mut _ as usize, &insn, regs)))
                            && (!L::EXT_LEAF || !lang.ext_leaf(&*cl, start, &insn, regs))
                        {
                            save!(start + len);
                            step::frame_entry(th);
                            let cx = ExtCtx {
                                proto: &*proto!(),
                                closure: &*cl,
                                base: base!(),
                                pc: start,
                                insn,
                            };
                            match tri!(lang.ext(th, cx)) {
                                ExtFlow::Next => ip = code!().add(start + len),
                                ExtFlow::Jump(t) => {
                                    if !(*proto!()).is_start(t) {
                                        tri!(Err(lang.vm_error(VmError::BadOp(op))));
                                    }
                                    if t == start && th.yield_pending() {
                                        save!(t);
                                        yield_at_poll!();
                                    }
                                    ip = code!().add(t);
                                }
                                ExtFlow::Suspend { s, dst, want } => {
                                    if !(th.yieldable && th.nest == 1) {
                                        tri!(Err(lang.vm_error(VmError::YieldOutside)));
                                    }
                                    th.resume = Some((base!() + dst as usize, want));
                                    return Ok(Exit::Suspend(s));
                                }
                            }
                            reload!();
                            continue 'dispatch;
                        }
                        ip = ip.add(len - 1);
                    } else if op == Op::Move as u8 || op == Op::LoadK as u8 {
                        let src = if op == Op::LoadK as u8 {
                            consts.add((w >> 16) as usize)
                        } else {
                            regs.add(b_of(w)).cast_const()
                        };
                        step::copy_slot::<L>(regs.add(a_of(w)), src);
                    } else {
                        break;
                    }
                    w = *ip;
                    op = op_of(w);
                    if op == BREAK {
                        continue 'dispatch;
                    }
                    ip = ip.add(1);
                    if op == Op::JumpIf as u8 || op == Op::JumpIfNot as u8 {
                        jump_if!(truthy!(a_of(w)) == (op == Op::JumpIf as u8));
                        continue 'dispatch;
                    }
                }

                match std::mem::transmute::<u8, Op>(op) {
                    Op::Nop | Op::Capture => {}
                    Op::LoadNil => {
                        let a = a_of(w);
                        for i in a..=a + b_of(w) {
                            set!(i, Default::default());
                        }
                    }
                    Op::LoadBool => {
                        set!(a_of(w), L::from_bool(b_of(w) != 0));
                        ip = ip.add(c_of(w));
                    }
                    Op::LoadInt => set!(a_of(w), L::from_int(d_of(w) as i64)),
                    Op::LoadKX => {
                        let x = *ip as usize;
                        ip = ip.add(1);
                        set!(a_of(w), dup!(&k!(x)));
                    }
                    Op::MoveFrom => {
                        let x = *ip as usize;
                        ip = ip.add(1);
                        set!(a_of(w), dup!(&r!(x)));
                    }
                    Op::MoveTo => {
                        let x = *ip as usize;
                        ip = ip.add(1);
                        set!(x, dup!(&r!(a_of(w))));
                    }
                    Op::Raise => {
                        let by = *ip;
                        ip = ip.add(1);
                        th.raised.push((th.frames.len() as u32, by));
                        th.frames.last_mut().unwrap_unchecked().base += by;
                        reload!();
                    }
                    Op::Lower => {
                        let by = *ip;
                        ip = ip.add(1);
                        th.raised.pop();
                        th.frames.last_mut().unwrap_unchecked().base -= by;
                        reload!();
                    }
                    Op::GetUpval => set!(a_of(w), dup!(ups!().get_unchecked(b_of(w)))),
                    Op::GetUpvalCell => set!(a_of(w), L::cell_get(ups!().get_unchecked(b_of(w)))),
                    Op::Running => set!(a_of(w), th.running_function().clone()),
                    Op::SetUpvalCell => {
                        let v = dup!(&r!(a_of(w)));
                        L::cell_set(ups!().get_unchecked(b_of(w)), v);
                    }
                    Op::NewCell => {
                        let v = dup!(&r!(b_of(w)));
                        set!(a_of(w), lang.new_cell(v));
                    }
                    Op::GetCell => set!(a_of(w), L::cell_get(&r!(b_of(w)))),
                    Op::SetCell => {
                        let v = dup!(&r!(b_of(w)));
                        L::cell_set(&r!(a_of(w)), v);
                    }
                    Op::NewClosure => {
                        let child = (&*proto!()).protos.get_unchecked((w >> 16) as usize);
                        let v = step::new_closure(lang, regs, &*cl, child, ip);
                        ip = ip.add(child.nupvals as usize);
                        set!(a_of(w), v);
                        lang.gc_step();
                    }
                    Op::GetGlobal => {
                        let (ki, ic) = keyic!();
                        let (name, icc) = (&k!(ki), (*proto!()).ic(ic));
                        tri!(step::get_global(lang, th, &mut regs, a_of(w), &*cl, name, icc, at!()));
                    }
                    Op::SetGlobal => {
                        let (ki, ic) = keyic!();
                        let (name, icc) = (&k!(ki), (*proto!()).ic(ic));
                        tri!(step::set_global(lang, th, &mut regs, &*cl, name, icc, a_of(w), at!()));
                    }
                    Op::GetIndex => reads!(GetIndex, {
                        #[cfg(feature = "jit")]
                        if feedback && L::JIT_ELEM.is_some() {
                            (*proto!()).jit.note_elem(pc!() - 1, lang.jit_elem_class(&*regs.add(b_of(w))));
                            if L::num(&*regs.add(c_of(w))).is_none() {
                                (*proto!()).jit.note_named(pc!() - 1);
                            }
                        }
                        tri!(step::get_index(lang, th, &mut regs, a_of(w), b_of(w), c_of(w), at!()));
                    }),
                    Op::SetIndex => {
                        #[cfg(feature = "jit")]
                        if feedback && L::JIT_ELEM.is_some() {
                            let list = &*regs.add(b_of(w));
                            (*proto!()).jit.note_elem(pc!() - 1, lang.jit_elem_class(list));
                            let key = &*regs.add(c_of(w));
                            if L::num(key).is_none() {
                                (*proto!()).jit.note_named(pc!() - 1);
                            } else if lang.jit_elem_grows(list, key) {
                                (*proto!()).jit.note_grown(pc!() - 1);
                            }
                        }
                        tri!(step::set_index(lang, th, &mut regs, a_of(w), b_of(w), c_of(w), at!()))
                    }
                    Op::GetField => reads!(GetField, {
                        let (ki, ic) = keyic!();
                        #[cfg(feature = "jit")]
                        if feedback && L::JIT_FIELD.is_some() {
                            (*proto!()).jit.note_receiver(pc!() - 1, &*lang, &*regs.add(b_of(w)));
                        }
                        let (name, icc) = (&k!(ki), (*proto!()).ic(ic));
                        tri!(step::get_field(lang, th, &mut regs, a_of(w), b_of(w), name, icc, at!()));
                    }),
                    Op::SetField => {
                        let (ki, ic) = keyic!();
                        let (name, icc) = (&k!(ki), (*proto!()).ic(ic));
                        tri!(step::set_field(lang, th, &mut regs, a_of(w), b_of(w), name, icc, c_of(w) == DEFINES, at!()));
                    }
                    Op::Method => {
                        let (ki, ic) = keyic!();
                        let (name, icc) = (&k!(ki), (*proto!()).ic(ic));
                        tri!(step::method(lang, th, &mut regs, a_of(w), b_of(w), name, icc, at!()));
                    }
                    Op::AddI32 | Op::SubI32 | Op::MulI32 | Op::DivI32 | Op::RemI32 => {
                        typed!(I32, int32, from_int32, step::arith_i32);
                    }
                    Op::AddI64 | Op::SubI64 | Op::MulI64 | Op::DivI64 | Op::RemI64 => {
                        typed!(I64, int, from_int, step::arith_i64);
                    }
                    Op::AddF32 | Op::SubF32 | Op::MulF32 | Op::DivF32 | Op::RemF32 => {
                        typed!(F32, float32, from_float32, step::arith_f32);
                    }
                    Op::AddF64 | Op::SubF64 | Op::MulF64 | Op::DivF64 | Op::RemF64 => {
                        typed!(F64, num, from_num, L::arith_num);
                    }
                    Op::Add => arith!(ArithOp::Add, regs.add(c_of(w))),
                    Op::Sub => arith!(ArithOp::Sub, regs.add(c_of(w))),
                    Op::Mul => arith!(ArithOp::Mul, regs.add(c_of(w))),
                    Op::Div => arith!(ArithOp::Div, regs.add(c_of(w))),
                    Op::IDiv => arith!(ArithOp::IDiv, regs.add(c_of(w))),
                    Op::Mod => arith!(ArithOp::Mod, regs.add(c_of(w))),
                    Op::Pow => arith!(ArithOp::Pow, regs.add(c_of(w))),
                    Op::AddK => arith!(ArithOp::Add, consts.add(c_of(w))),
                    Op::SubK => arith!(ArithOp::Sub, consts.add(c_of(w))),
                    Op::MulK => arith!(ArithOp::Mul, consts.add(c_of(w))),
                    Op::DivK => arith!(ArithOp::Div, consts.add(c_of(w))),
                    Op::IDivK => arith!(ArithOp::IDiv, consts.add(c_of(w))),
                    Op::ModK => arith!(ArithOp::Mod, consts.add(c_of(w))),
                    Op::PowK => arith!(ArithOp::Pow, consts.add(c_of(w))),
                    Op::Neg => {
                        tri!(step::neg(lang, th, &mut regs, a_of(w), b_of(w), at!()));
                    }
                    Op::Not => {
                        let t = truthy!(b_of(w));
                        set!(a_of(w), L::from_bool(!t));
                    }
                    Op::IsKind => {
                        let kinds = Kinds(*ip);
                        ip = ip.add(1);
                        let is = kinds.has(lang.kind_of(&r!(b_of(w))));
                        set!(a_of(w), L::from_bool(is != (c_of(w) != 0)));
                    }
                    Op::Len => {
                        tri!(step::len(lang, th, &mut regs, a_of(w), b_of(w), at!()));
                    }
                    Op::Concat => {
                        tri!(step::concat(lang, th, &mut regs, a_of(w), b_of(w), c_of(w), at!()));
                        lang.gc_step();
                    }
                    Op::Eq => cmp_val!(CmpOp::Eq),
                    Op::Ne => cmp_val!(CmpOp::Ne),
                    Op::Lt => cmp_val!(CmpOp::Lt),
                    Op::Le => cmp_val!(CmpOp::Le),
                    Op::Gt => cmp_val!(CmpOp::Gt),
                    Op::Ge => cmp_val!(CmpOp::Ge),
                    Op::Jump => jump!(w),
                    Op::JumpBack => {
                        jump!(w);
                        backedge!();
                    }
                    Op::JumpX => ip = ip.offset(e_of(w)),
                    Op::JumpIf => jump_if!(truthy!(a_of(w))),
                    Op::JumpIfNot => jump_if!(!truthy!(a_of(w))),
                    Op::JumpIfEq => cmp_jump!(CmpOp::Eq),
                    Op::JumpIfNe => cmp_jump!(CmpOp::Ne),
                    Op::JumpIfLt => cmp_jump!(CmpOp::Lt),
                    Op::JumpIfLe => cmp_jump!(CmpOp::Le),
                    Op::JumpIfGt => cmp_jump!(CmpOp::Gt),
                    Op::JumpIfGe => cmp_jump!(CmpOp::Ge),
                    Op::IterNext => {
                        tri!(step::iter_next(lang, th, &mut regs, a_of(w), b_of(w), c_of(w), at!()));
                        #[cfg(feature = "jit")]
                        if L::JIT_SEQUENCE.is_some() {
                            (*proto!()).jit.note_step::<L>(pc!() - 1, &*regs.add(b_of(w)), &*regs.add(b_of(w) + 1));
                        }
                    }
                    Op::JumpIfNil => {
                        let aux = *ip;
                        ip = ip.add(1);
                        let v = &r!(a_of(w));
                        let nil = L::is_nil(v) || (aux & NIL_NULL != 0 && L::is_null(v));
                        jump_if!(nil != (aux & CMP_NEGATE != 0));
                    }
                    Op::LoadK | Op::Move => unreachable!("consumed in the fallthrough loop"),
                    Op::Call | Op::CallWide => {
                        let (a, b) = (a_of(w), b_of(w));
                        let func = base!() + a;
                        let nargs = if b != 0 {
                            b - 1
                        } else if op == Op::CallWide as u8 {
                            let n = *ip as usize;
                            ip = ip.add(1);
                            n
                        } else {
                            th.top.saturating_sub(func + 1)
                        };
                        if L::TAIL_NEST != 0 && in_tail(w, *ip) && th.frames.len() == 1 && lang.tail_leaves(&th.stack[func]) {
                            save!(pc!());
                            lang.tail_leave(th, func, nargs);
                            ret!(func, 0);
                        } else {
                            call!(func, nargs, c_of(w) as i32 - 1);
                        }
                    }
                    Op::TailCall => {
                        let (a, b) = (a_of(w), b_of(w));
                        let func = base!() + a;
                        let mut nargs = if b != 0 { b - 1 } else { th.top.saturating_sub(func + 1) };
                        save!(pc!());
                        loop {
                            match L::callee(&r!(a)) {
                                Callee::Closure(c) => {
                                    let c = c as *const Closure<L>;
                                    let _native = tri!(enter_tail(lang, th, c, func, nargs, c_of(w)));
                                    yield_at_poll!();
                                    load!();
                                    #[cfg(feature = "jit")]
                                    if _native {
                                        native!(0);
                                    }
                                    break;
                                }
                                Callee::Native => match tri!(native_sync(lang, th, func, nargs)) {
                                    NativeRet::Return(n) => {
                                        let top = th.top;
                                        let n = n.min(top - func);
                                        ret!(top - n, n);
                                        break;
                                    }
                                    NativeRet::Yield(_) => {
                                        tri!(Err(lang.vm_error(VmError::YieldOutside)));
                                    }
                                },
                                Callee::Shell => {
                                    tri!(write_callee(lang, th, func, nargs));
                                    reload!();
                                }
                                Callee::Other => match tri!(other(lang, th, func, nargs)) {
                                    CallOther::Return(n) => {
                                        let top = th.top;
                                        let n = n.min(top - func);
                                        ret!(top - n, n);
                                        break;
                                    }
                                    CallOther::Retry { nargs: n } => {
                                        nargs = n;
                                        reload!();
                                    }
                                },
                            }
                        }
                    }
                    Op::Return => {
                        let (a, b) = (a_of(w), b_of(w));
                        let src = base!() + a;
                        let n = if b != 0 { b - 1 } else { th.top.saturating_sub(src) };
                        ret!(src, n);
                    }
                    Op::Varargs => {
                        let (a, b) = (a_of(w), b_of(w));
                        if !step::varargs(th, regs, a, b) {
                            step::varargs_room(th, a);
                            reload!();
                            step::varargs(th, regs, a, b);
                        }
                    }
                    Op::ForNPrep => {
                        let a = a_of(w);
                        if L::HAS_INT {
                            if let (Some(lim), Some(step), Some(i)) =
                                (L::int(&r!(a)), L::int(&r!(a + 1)), L::int(&r!(a + 2)))
                            {
                                if !(if step > 0 { i <= lim } else { i >= lim }) {
                                    jump!(w);
                                }
                                continue;
                            }
                        }
                        let ops = std::slice::from_raw_parts_mut(regs.add(a), 3);
                        let (lim, step, i) = match step::for_nums::<L>(ops) {
                            Some(t) => t,
                            None => tri!(step::for_coerce(lang, ops)),
                        };
                        if !(if step > 0.0 { i <= lim } else { i >= lim }) {
                            jump!(w);
                        }
                    }
                    Op::ForNLoop => {
                        // Run a header Add after taking the backedge. Tiering, polling
                        // and frame reloads happen first, and a patched BREAK still
                        // returns to dispatch with the header unconsumed.
                        macro_rules! advance {
                            () => {{
                                jump!(w);
                                backedge!();
                                if op_of(*ip) == Op::Add as u8 {
                                    w = *ip;
                                    ip = ip.add(1);
                                    arith!(ArithOp::Add, regs.add(c_of(w)));
                                }
                            }};
                        }
                        let a = a_of(w);
                        if L::HAS_INT {
                            if let (Some(lim), Some(step), Some(i)) =
                                (L::int(&r!(a)), L::int(&r!(a + 1)), L::int(&r!(a + 2)))
                            {
                                if let Some(n) = i.checked_add(step) {
                                    if if step > 0 { n <= lim } else { n >= lim } {
                                        set!(a + 2, L::from_int(n));
                                        advance!();
                                    }
                                }
                                continue;
                            }
                        }
                        // The prologue checked the operands; one the body replaced ends the loop.
                        let Some((lim, step, i)) = step::for_nums::<L>(std::slice::from_raw_parts(regs.add(a), 3)) else {
                            continue;
                        };
                        let n = i + step;
                        if if step > 0.0 { n <= lim } else { n >= lim } {
                            set!(a + 2, L::from_num(n));
                            advance!();
                        }
                    }
                    Op::ForGenPrep => {
                        tri!(step::for_gen_prep(lang, th, &mut regs, a_of(w), pc!()));
                        jump!(w);
                    }
                    Op::ForGenCall => {
                        let (a, nv) = (a_of(w), c_of(w));
                        if tri!(step::for_gen_next(lang, th, &mut regs, a, nv, pc!())) == IterStep::Call {
                            call!(base!() + a + 3, 2, nv as i32);
                        }
                    }
                    Op::ForGenLoop => {
                        let a = a_of(w);
                        if !L::is_nil(&r!(a + 3)) {
                            set!(a + 2, dup!(&r!(a + 3)));
                            jump!(w);
                            backedge!();
                        }
                    }
                    Op::PushHandler => {
                        let target = (pc!() as isize + d_of(w)) as usize;
                        step::push_handler(th, target, base!() + a_of(w));
                    }
                    Op::PopHandler => step::pop_handler(th),
                    Op::Yield => {
                        if !(th.yieldable && th.nest == 1) {
                            tri!(Err(lang.vm_error(VmError::YieldOutside)));
                        }
                        save!(pc!());
                        return Ok(Exit::Suspend(Suspend::Yield(yielded(th, w))));
                    }
                }
            }
        }
    }
}
