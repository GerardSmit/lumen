//! The dispatch loop, monomorphized per language.
//!
//! The working state of the innermost frame (pc, register pointer, code and constant pointers)
//! lives in locals, written back to the frame only when control leaves it (calls, throws,
//! suspensions). Bytecode-to-bytecode calls and returns switch frames inside the loop: no native
//! recursion. Fast paths (number arithmetic and compares, the language's fast hooks) are
//! inline; every slow path goes through a `#[cold]` wrapper, after which the register pointer is
//! reloaded (a slow path may run code that grows the stack).

use std::ptr;

use super::insn::{a_of, b_of, c_of, d_of, e_of, op_of, Insn};
use super::jit::{self, JitMode, Outcome};
use super::lang::{CallOther, Callee, ExtCtx, ExtFlow, ForPart, IterStep, NativeCall, NativeRet, Site, VmError};
use super::op::{ArithOp, CmpOp, Op, CAPTURE_REG, CMP_NEGATE, EXT_BASE};
use super::thread::{Frame, Thread};
use super::{Closure, Lang, Proto};
use crate::exec::{over_depth, unwind, FrameOps, Handler, Suspend};

/// How a run of the loop ended (errors are the `Err` side).
pub enum Exit<V> {
    /// The base frame returned `n` values: the top `n` slots of the thread.
    Return(usize),
    /// The thread suspended (`Yield`, a yielding native, or an extension op's `Await`).
    Suspend(Suspend<V>),
}

/// Push a frame for closure `c` whose window starts at slot `func` with `nargs` arguments.
/// Returns whether to run the callee.s native code (see [`jit`]).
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
    let p: &Proto<L> = &(*c).proto;
    let depth = th.frames.len() as u32 + 1;
    if over_depth(depth, th.max_depth, &mut th.limit) {
        return Err(overflow(lang));
    }
    let np = p.nparams as usize;
    let (base, nvar) = if p.vararg {
        vararg_shift(th, func, nargs, np, p.max_stack as usize)
    } else {
        (func + 1, 0)
    };
    let extent = base + p.max_stack as usize;
    th.ensure(extent);
    if !p.vararg && nargs < np {
        let s = th.stack.as_mut_ptr();
        for i in nargs..np {
            *s.add(base + i) = Default::default();
        }
    }
    th.frames.push(Frame {
        closure: c,
        func: func as u32,
        base: base as u32,
        extent: extent as u32,
        pc: 0,
        nvarargs: nvar as u32,
        handlers: th.handlers.len() as u32,
        want,
    });
    if p.tier.entry_due(|| eager(lang)) {
        return Ok(entry_hook(lang, th, p));
    }
    Ok(false)
}

/// Whether prototypes compile at their first entry or backedge.
#[inline(always)]
fn eager<L: Lang>(lang: &L) -> bool {
    L::JIT.is_some() && lang.jit_mode() == JitMode::Eager
}

#[inline(always)]
fn entry_hook<L: Lang>(lang: &mut L, th: &mut Thread<L>, p: &Proto<L>) -> bool {
    if L::JIT.is_some() && p.tier.fstate.get() == crate::exec::tier::FS_CODE {
        return true;
    }
    if L::JIT.is_none() {
        hot_entry(lang, p);
        false
    } else {
        jit::on_entry(lang, th, p)
    }
}

/// The native entry to take at loop header `pc` (0: none).
#[inline(always)]
fn backedge_hook<L: Lang>(lang: &mut L, th: &mut Thread<L>, p: &Proto<L>, pc: usize) -> u32 {
    if L::JIT.is_none() {
        hot_backedge(lang, p, pc);
        0
    } else {
        jit::on_backedge(lang, th, p, pc)
    }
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
    let moved = n.min(count);
    for i in 0..moved {
        if src + i != dst + i {
            let v = ptr::replace(s.add(src + i), Default::default());
            *s.add(dst + i) = v;
        }
    }
    for i in moved..count {
        *s.add(dst + i) = Default::default();
    }
    for i in dst + count..clear_to {
        *s.add(i) = Default::default();
    }
    count
}

/// Pop the innermost frame returning `n` values from slot `src`: the frame and the count placed
/// for its caller (the caller sets `top`).
///
/// # Safety
/// A frame is on the stack; `src..src + n` are in the stack.
#[inline(always)]
pub(super) unsafe fn pop_return<L: Lang>(th: &mut Thread<L>, src: usize, n: usize) -> (Frame<L>, usize) {
    let f = th.frames.pop().unwrap_unchecked();
    th.handlers.truncate(f.handlers as usize);
    let hi = (f.extent as usize).max(th.top.min(th.stack.len()));
    let count = ret_move(th, src, n, f.func as usize, f.want, hi);
    (f, count)
}

/// Overwrite `*slot`, skipping drop glue for a trivial old value.
#[inline(always)]
unsafe fn put<L: Lang>(slot: *mut L::Value, v: L::Value) {
    if L::trivial(&*slot) {
        ptr::write(slot, v);
    } else {
        *slot = v;
    }
}

/// Clone `v`, as a bit copy when it is trivial.
#[inline(always)]
fn copy_val<L: Lang>(v: &L::Value) -> L::Value {
    if L::trivial(v) {
        // SAFETY: a trivial value has no drop glue and clones by copying its bits.
        unsafe { ptr::read(v) }
    } else {
        v.clone()
    }
}

/// Before a slow hook: everything above the frame is free for reentrant calls.
#[inline(always)]
fn hook_floor<L: Lang>(th: &mut Thread<L>, extent: usize) {
    th.top = extent;
    th.floor = extent;
}

/// Before an extension op or iteration hook: it owns the frame's registers too. The top stays
/// where a multi-result op left it (an extension op may consume `B == 0` / `C == 0` windows);
/// one below the frame is stale and moves to its extent.
#[inline(always)]
fn hook_frame<L: Lang>(th: &mut Thread<L>) {
    // SAFETY: called with a frame on the stack.
    let f = unsafe { th.frames.last().unwrap_unchecked() };
    if th.top < f.base as usize {
        th.top = f.extent as usize;
    }
    th.floor = f.base as usize;
}

#[cold]
#[inline(never)]
fn arith_slow<L: Lang>(
    lang: &mut L,
    th: &mut Thread<L>,
    extent: usize,
    op: ArithOp,
    a: L::Value,
    b: L::Value,
) -> Result<L::Value, L::Value> {
    hook_floor(th, extent);
    lang.arith_slow(th, op, a, b)
}

#[cold]
#[inline(never)]
fn cmp_slow<L: Lang>(
    lang: &mut L,
    th: &mut Thread<L>,
    extent: usize,
    op: CmpOp,
    a: L::Value,
    b: L::Value,
) -> Result<L::Value, L::Value> {
    hook_floor(th, extent);
    lang.compare_slow(th, op, a, b)
}

#[cold]
#[inline(never)]
fn cmp_truth_slow<L: Lang>(
    lang: &mut L,
    th: &mut Thread<L>,
    extent: usize,
    op: CmpOp,
    a: L::Value,
    b: L::Value,
) -> Result<bool, L::Value> {
    hook_floor(th, extent);
    lang.compare_truth_slow(th, op, a, b)
}

#[cold]
#[inline(never)]
fn truthy_slow<L: Lang>(lang: &mut L, th: &mut Thread<L>, extent: usize, v: L::Value) -> Result<bool, L::Value> {
    hook_floor(th, extent);
    lang.truthy_slow(th, v)
}

#[inline(always)]
fn num_or_int<L: Lang>(v: &L::Value) -> Option<f64> {
    match L::num(v) {
        Some(n) => Some(n),
        None if L::HAS_INT => L::int(v).map(|i| i as f64),
        None => None,
    }
}

/// A comparison without calling back: numbers, integers, then the language's fast hook.
#[inline(always)]
pub(super) fn cmp_fast<L: Lang>(op: CmpOp, x: &L::Value, y: &L::Value) -> Option<bool> {
    if let (Some(p), Some(q)) = (L::num(x), L::num(y)) {
        return Some(op.num(p, q));
    }
    if L::HAS_INT {
        if let (Some(p), Some(q)) = (L::int(x), L::int(y)) {
            return Some(op.int(p, q));
        }
    }
    L::compare_fast(op, x, y)
}

#[cold]
#[inline(never)]
/// Numeric `for` operands that are not all numbers: each converted through [`Lang::for_coerce`]
/// (and written back), in the order initial value, limit, step; the first that does not convert
/// raises [`VmError::ForLoop`].
fn for_coerce<L: Lang>(lang: &mut L, regs: &mut [L::Value]) -> Result<(f64, f64, f64), L::Value> {
    let mut out = [0.0; 3];
    for (i, part) in [(2, ForPart::Initial), (0, ForPart::Limit), (1, ForPart::Step)] {
        out[i] = match num_or_int::<L>(&regs[i]) {
            Some(n) => n,
            None => match lang.for_coerce(&regs[i]) {
                Some(n) => {
                    regs[i] = L::from_num(n);
                    n
                }
                None => {
                    let v = regs[i].clone();
                    return Err(lang.vm_error(VmError::ForLoop(part, &v)));
                }
            },
        };
    }
    Ok((out[0], out[1], out[2]))
}

#[cold]
#[inline(never)]
pub(super) fn native<L: Lang>(lang: &mut L, th: &mut Thread<L>, func: usize, nargs: usize) -> Result<NativeRet, L::Value> {
    th.floor = func + 1;
    th.top = func + 1 + nargs;
    lang.call_native(th, NativeCall { func, nargs })
}

#[cold]
#[inline(never)]
pub(super) fn other<L: Lang>(lang: &mut L, th: &mut Thread<L>, func: usize, nargs: usize) -> Result<CallOther, L::Value> {
    th.floor = func + 1;
    th.top = func + 1 + nargs;
    lang.call_other(th, NativeCall { func, nargs })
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

/// Park the thread at a suspension: the first value is the suspension's, the rest go to `out`.
#[cold]
#[inline(never)]
fn suspend_values<L: Lang>(th: &mut Thread<L>, first: usize, n: usize, dst: usize, want: i32) -> L::Value {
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
        let f = self.th.frames.last()?;
        if self.th.handlers.len() > f.handlers as usize {
            self.th.handlers.pop()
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
        self.th.pop_frame();
        let f = *self.th.frames.last().expect("caller frame");
        if let Some(exc) = self.exc.as_mut() {
            self.lang.throw_at(
                exc,
                Site {
                    proto: f.proto(),
                    pc: (f.pc as usize).saturating_sub(1),
                    raised: false,
                },
            );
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
    let f = *th.frames.last().expect("frame");
    lang.throw_at(
        &mut exc,
        Site {
            proto: f.proto(),
            pc,
            raised,
        },
    );
    if !L::catchable(&exc) {
        while th.frames.len() > stop {
            th.pop_frame();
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
            th.pop_frame();
            Err(exc)
        }
    }
}

/// Run the innermost frame of `th` until frame `stop` returns or the thread suspends, first
/// throwing `pending` `(exception, pc, raised)` there (see [`throw`]). `jit_entry`:
/// the frame was just entered and its native code is to run (see [`enter`]).
#[inline(never)]
pub(super) fn dispatch<L: Lang>(
    lang: &mut L,
    th: &mut Thread<L>,
    stop: usize,
    mut pending: Option<(L::Value, usize, bool)>,
    jit_entry: bool,
) -> Result<Exit<L::Value>, L::Value> {
    let mut start_native = jit_entry;
    // Only the instruction pointer, registers, constants and closure live in locals (they stay
    // in machine registers); everything else is re-derived from the frame on slower paths.
    let mut cl: *const Closure<L>;
    let mut consts: *const L::Value;
    let mut ip: *const u32;
    let mut regs: *mut L::Value;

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
    macro_rules! extent {
        () => {
            frame!().extent as usize
        };
    }
    macro_rules! load {
        () => {{
            let f = frame!();
            cl = f.closure;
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
            put::<L>(regs.add($i), $v)
        };
    }
    macro_rules! dup {
        ($e:expr) => {
            copy_val::<L>($e)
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
    // Before a slow hook: the frame's pc names the instruction (stack walkers, positions).
    macro_rules! slow_floor {
        () => {{
            save!(pc!());
            hook_floor(th, extent!());
        }};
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
            macro_rules! ret {
                ($src:expr, $n:expr) => {{
                    let (f, count) = pop_return(th, $src, $n);
                    if th.frames.len() == stop {
                        th.top = f.func as usize + count;
                        return Ok(Exit::Return(count));
                    }
                    if f.want < 0 {
                        th.top = f.func as usize + count;
                    }
                    load!();
                }};
            }
            // Run the innermost frame's native code from entry `$k` (its pc saved).
            macro_rules! native {
                ($k:expr) => {{
                    match jit::run(lang, th, $k) {
                        Outcome::Resume => load!(),
                        Outcome::Return(src, n) => ret!(src, n),
                        Outcome::Throw(e, at, raised) => {
                            pending = Some((e, at, raised));
                            continue 'outer;
                        }
                    }
                }};
            }
            macro_rules! backedge {
                () => {
                    if (*proto!()).tier.backedge_due(|| eager(lang)) {
                        save!(pc!());
                        let k = backedge_hook(lang, th, &*proto!(), pc!());
                        if k != 0 {
                            native!(k);
                        } else {
                            reload!();
                        }
                    }
                };
            }
            if let Some((e, at, raised)) = pending.take() {
                throw(lang, th, stop, e, at, raised)?;
            }
            load!();
            if start_native {
                start_native = false;
                native!(0);
            }
            loop {
                let w = *ip;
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
                macro_rules! truthy {
                    ($i:expr) => {
                        match L::truthy(&r!($i)) {
                            Some(t) => t,
                            None => {
                                let v = dup!(&r!($i));
                                save!(pc!());
                                let t = tri!(truthy_slow(lang, th, extent!(), v));
                                reload!();
                                t
                            }
                        }
                    };
                }
                macro_rules! arith {
                    ($aop:expr, $y:expr) => {{
                        let a = a_of(w);
                        let x = &r!(b_of(w));
                        let y = $y;
                        if let (Some(p), Some(q)) = (L::num(x), L::num(y)) {
                            if let Some(z) = L::arith_num($aop, p, q) {
                                set!(a, L::from_num(z));
                                continue;
                            }
                        }
                        if L::HAS_INT {
                            if let (Some(p), Some(q)) = (L::int(x), L::int(y)) {
                                if let Some(v) = L::arith_int($aop, p, q) {
                                    set!(a, v);
                                    continue;
                                }
                            }
                        }
                        let (x, y) = (x.clone(), y.clone());
                        save!(pc!());
                        let v = tri!(arith_slow(lang, th, extent!(), $aop, x, y));
                        reload!();
                        set!(a, v);
                    }};
                }
                macro_rules! cmp_val {
                    ($cop:expr) => {{
                        let a = a_of(w);
                        let (x, y) = (&r!(b_of(w)), &r!(c_of(w)));
                        match cmp_fast::<L>($cop, x, y) {
                            Some(t) => set!(a, L::from_bool(t)),
                            None => {
                                let (x, y) = (x.clone(), y.clone());
                                save!(pc!());
                                let v = tri!(cmp_slow(lang, th, extent!(), $cop, x, y));
                                reload!();
                                set!(a, v);
                            }
                        }
                    }};
                }
                macro_rules! cmp_jump {
                    ($cop:expr) => {{
                        let aux = *ip;
                        ip = ip.add(1);
                        let (x, y) = (&r!(a_of(w)), &r!((aux & 0xff) as usize));
                        let t = match cmp_fast::<L>($cop, x, y) {
                            Some(t) => t,
                            None => {
                                let (x, y) = (x.clone(), y.clone());
                                save!(pc!());
                                let t = tri!(cmp_truth_slow(lang, th, extent!(), $cop, x, y));
                                reload!();
                                t
                            }
                        };
                        if t != (aux & CMP_NEGATE != 0) {
                            jump!(w);
                        }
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
                                    let nat = tri!(enter(lang, th, c, func, nargs, want));
                                    load!();
                                    if nat {
                                        native!(0);
                                    }
                                    break;
                                }
                                Callee::Native => match tri!(native(lang, th, func, nargs)) {
                                    NativeRet::Return(n) => {
                                        finish_native(th, func, n, want);
                                        reload!();
                                        break;
                                    }
                                    NativeRet::Yield(n) => {
                                        if !(th.yieldable && th.nest == 1) {
                                            tri!(Err(lang.vm_error(VmError::YieldOutside)));
                                        }
                                        let top = th.top;
                                        let n = n.min(top - func);
                                        let v = suspend_values(th, top - n, n, func, want);
                                        th.clear(func, top);
                                        return Ok(Exit::Suspend(Suspend::Yield(v)));
                                    }
                                },
                                Callee::Other => match tri!(other(lang, th, func, nargs)) {
                                    CallOther::Return(n) => {
                                        finish_native(th, func, n, want);
                                        reload!();
                                        break;
                                    }
                                    CallOther::Retry { nargs: n } => nargs = n,
                                },
                            }
                        }
                    }};
                }
                let op = op_of(w);
                if op >= EXT_BASE {
                    let start = pc!() - 1;
                    let len = L::ext_len(op, w).max(1);
                    let insn = Insn {
                        word: w,
                        aux: if len > 1 { *ip } else { 0 },
                        aux2: if len > 2 { *ip.add(1) } else { 0 },
                        len: len as u8,
                    };
                    save!(start + len);
                    hook_frame(th);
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
                    continue;
                }

                match std::mem::transmute::<u8, Op>(op) {
                    Op::Nop | Op::Capture => {}
                    Op::Move => set!(a_of(w), dup!(&r!(b_of(w)))),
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
                    Op::LoadK => set!(a_of(w), dup!(&k!((w >> 16) as usize))),
                    Op::LoadKX => {
                        let x = *ip as usize;
                        ip = ip.add(1);
                        set!(a_of(w), dup!(&k!(x)));
                    }
                    Op::GetUpval => set!(a_of(w), dup!(ups!().get_unchecked(b_of(w)))),
                    Op::GetUpvalCell => set!(a_of(w), L::cell_get(ups!().get_unchecked(b_of(w)))),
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
                        let n = child.nupvals as usize;
                        let mut ups = Vec::with_capacity(n);
                        for j in 0..n {
                            let cw = *ip.add(j);
                            let i = b_of(cw);
                            ups.push(if a_of(cw) as u8 == CAPTURE_REG {
                                dup!(&r!(i))
                            } else {
                                dup!(ups!().get_unchecked(i))
                            });
                        }
                        ip = ip.add(n);
                        let v = lang.new_closure_in(&*cl, Closure {
                            proto: child.clone(),
                            upvals: ups.into_boxed_slice(),
                        });
                        set!(a_of(w), v);
                        lang.gc_step();
                    }
                    Op::GetGlobal => {
                        let (ki, ic) = keyic!();
                        let (name, icc) = (&k!(ki), (*proto!()).ic(ic));
                        let v = match lang.get_global_fast_in(&*cl, name, icc) {
                            Some(v) => v,
                            None => {
                                slow_floor!();
                                let v = tri!(lang.get_global_slow_in(th, &*cl, name, icc));
                                reload!();
                                v
                            }
                        };
                        set!(a_of(w), v);
                    }
                    Op::SetGlobal => {
                        let (ki, ic) = keyic!();
                        let (name, icc) = (&k!(ki), (*proto!()).ic(ic));
                        if !lang.set_global_fast_in(&*cl, name, &r!(a_of(w)), icc) {
                            let v = dup!(&r!(a_of(w)));
                            slow_floor!();
                            tri!(lang.set_global_slow_in(th, &*cl, name, v, icc));
                            reload!();
                        }
                    }
                    Op::GetIndex => {
                        let (x, y) = (&r!(b_of(w)), &r!(c_of(w)));
                        let v = match lang.get_index_fast(x, y) {
                            Some(v) => v,
                            None => {
                                let (x, y) = (x.clone(), y.clone());
                                slow_floor!();
                                let v = tri!(lang.get_index_slow(th, x, y));
                                reload!();
                                v
                            }
                        };
                        set!(a_of(w), v);
                    }
                    Op::SetIndex => {
                        let (o, key, v) = (&r!(b_of(w)), &r!(c_of(w)), &r!(a_of(w)));
                        if !lang.set_index_fast(o, key, v) {
                            let (o, key, v) = (o.clone(), key.clone(), v.clone());
                            slow_floor!();
                            tri!(lang.set_index_slow(th, o, key, v));
                            reload!();
                        }
                    }
                    Op::GetField => {
                        let (ki, ic) = keyic!();
                        let (name, icc) = (&k!(ki), (*proto!()).ic(ic));
                        let o = &r!(b_of(w));
                        let v = match lang.get_field_fast(o, name, icc) {
                            Some(v) => v,
                            None => {
                                let o = o.clone();
                                slow_floor!();
                                let v = tri!(lang.get_field_slow(th, o, name, icc));
                                reload!();
                                v
                            }
                        };
                        set!(a_of(w), v);
                    }
                    Op::SetField => {
                        let (ki, ic) = keyic!();
                        let (name, icc) = (&k!(ki), (*proto!()).ic(ic));
                        let (o, v) = (&r!(b_of(w)), &r!(a_of(w)));
                        if !lang.set_field_fast(o, name, v, icc) {
                            let (o, v) = (o.clone(), v.clone());
                            slow_floor!();
                            tri!(lang.set_field_slow(th, o, name, v, icc));
                            reload!();
                        }
                    }
                    Op::Method => {
                        let (ki, ic) = keyic!();
                        let (name, icc) = (&k!(ki), (*proto!()).ic(ic));
                        let o = &r!(b_of(w));
                        let m = match lang.get_method_fast(o, name, icc) {
                            Some(m) => m,
                            None => {
                                let o = o.clone();
                                slow_floor!();
                                let m = tri!(lang.get_method_slow(th, o, name, icc));
                                reload!();
                                m
                            }
                        };
                        let a = a_of(w);
                        set!(a + 1, dup!(&r!(b_of(w))));
                        set!(a, m);
                    }
                    Op::Add => arith!(ArithOp::Add, &r!(c_of(w))),
                    Op::Sub => arith!(ArithOp::Sub, &r!(c_of(w))),
                    Op::Mul => arith!(ArithOp::Mul, &r!(c_of(w))),
                    Op::Div => arith!(ArithOp::Div, &r!(c_of(w))),
                    Op::IDiv => arith!(ArithOp::IDiv, &r!(c_of(w))),
                    Op::Mod => arith!(ArithOp::Mod, &r!(c_of(w))),
                    Op::Pow => arith!(ArithOp::Pow, &r!(c_of(w))),
                    Op::AddK => arith!(ArithOp::Add, &k!(c_of(w))),
                    Op::SubK => arith!(ArithOp::Sub, &k!(c_of(w))),
                    Op::MulK => arith!(ArithOp::Mul, &k!(c_of(w))),
                    Op::DivK => arith!(ArithOp::Div, &k!(c_of(w))),
                    Op::IDivK => arith!(ArithOp::IDiv, &k!(c_of(w))),
                    Op::ModK => arith!(ArithOp::Mod, &k!(c_of(w))),
                    Op::PowK => arith!(ArithOp::Pow, &k!(c_of(w))),
                    Op::Neg => {
                        let x = &r!(b_of(w));
                        let v = match L::num(x) {
                            Some(n) => L::from_num(-n),
                            None => {
                                let x = x.clone();
                                slow_floor!();
                                let v = tri!(lang.neg_slow(th, x));
                                reload!();
                                v
                            }
                        };
                        set!(a_of(w), v);
                    }
                    Op::Not => {
                        let t = truthy!(b_of(w));
                        set!(a_of(w), L::from_bool(!t));
                    }
                    Op::Len => {
                        let x = &r!(b_of(w));
                        let v = match lang.len_fast(x) {
                            Some(v) => v,
                            None => {
                                let x = x.clone();
                                slow_floor!();
                                let v = tri!(lang.len_slow(th, x));
                                reload!();
                                v
                            }
                        };
                        set!(a_of(w), v);
                    }
                    Op::Concat => {
                        let (b, c) = (b_of(w), c_of(w));
                        slow_floor!();
                        let v = tri!(lang.concat(th, base!() + b, c - b + 1));
                        reload!();
                        set!(a_of(w), v);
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
                    Op::JumpIf => {
                        if truthy!(a_of(w)) {
                            jump!(w);
                        }
                    }
                    Op::JumpIfNot => {
                        if !truthy!(a_of(w)) {
                            jump!(w);
                        }
                    }
                    Op::JumpIfEq => cmp_jump!(CmpOp::Eq),
                    Op::JumpIfNe => cmp_jump!(CmpOp::Ne),
                    Op::JumpIfLt => cmp_jump!(CmpOp::Lt),
                    Op::JumpIfLe => cmp_jump!(CmpOp::Le),
                    Op::JumpIfGt => cmp_jump!(CmpOp::Gt),
                    Op::JumpIfGe => cmp_jump!(CmpOp::Ge),
                    Op::Call => {
                        let (a, b) = (a_of(w), b_of(w));
                        let func = base!() + a;
                        let nargs = if b != 0 { b - 1 } else { th.top.saturating_sub(func + 1) };
                        call!(func, nargs, c_of(w) as i32 - 1);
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
                                    let f = th.frames.pop().unwrap_unchecked();
                                    th.handlers.truncate(f.handlers as usize);
                                    let dst = f.func as usize;
                                    let s = th.stack.as_mut_ptr();
                                    if dst != func {
                                        for i in 0..=nargs {
                                            let v = ptr::replace(s.add(func + i), Default::default());
                                            *s.add(dst + i) = v;
                                        }
                                    }
                                    let hi = (f.extent as usize).max(func + 1 + nargs);
                                    th.clear(dst + 1 + nargs, hi);
                                    match enter(lang, th, c, dst, nargs, f.want) {
                                        Ok(nat) => {
                                            load!();
                                            if nat {
                                                native!(0);
                                            }
                                        }
                                        Err(e) => {
                                            th.frames.push(f);
                                            tri!(Err::<(), _>(e));
                                        }
                                    }
                                    break;
                                }
                                Callee::Native => match tri!(native(lang, th, func, nargs)) {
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
                        let nvar = th.frames.last().unwrap_unchecked().nvarargs as usize;
                        let n = if b == 0 { nvar } else { b - 1 };
                        if b == 0 {
                            th.ensure(base!() + a + n);
                            reload!();
                            th.top = base!() + a + n;
                        }
                        let s = th.stack.as_mut_ptr();
                        for i in 0..n {
                            *s.add(base!() + a + i) = if i < nvar {
                                (*s.add(base!() - nvar + i)).clone()
                            } else {
                                Default::default()
                            };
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
                        let (lim, step, i) =
                            match (num_or_int::<L>(&r!(a)), num_or_int::<L>(&r!(a + 1)), num_or_int::<L>(&r!(a + 2))) {
                                (Some(l), Some(s), Some(i)) => (l, s, i),
                                _ => {
                                    let regs = std::slice::from_raw_parts_mut(regs.add(a), 3);
                                    tri!(for_coerce(lang, regs))
                                }
                            };
                        if !(if step > 0.0 { i <= lim } else { i >= lim }) {
                            jump!(w);
                        }
                    }
                    Op::ForNLoop => {
                        let a = a_of(w);
                        if L::HAS_INT {
                            if let (Some(lim), Some(step), Some(i)) =
                                (L::int(&r!(a)), L::int(&r!(a + 1)), L::int(&r!(a + 2)))
                            {
                                if let Some(n) = i.checked_add(step) {
                                    if if step > 0 { n <= lim } else { n >= lim } {
                                        set!(a + 2, L::from_int(n));
                                        jump!(w);
                                        backedge!();
                                    }
                                }
                                continue;
                            }
                        }
                        // The prologue checked the operands; one the body replaced ends the loop.
                        let (Some(lim), Some(step), Some(i)) =
                            (num_or_int::<L>(&r!(a)), num_or_int::<L>(&r!(a + 1)), num_or_int::<L>(&r!(a + 2)))
                        else {
                            continue;
                        };
                        let n = i + step;
                        if if step > 0.0 { n <= lim } else { n >= lim } {
                            set!(a + 2, L::from_num(n));
                            jump!(w);
                            backedge!();
                        }
                    }
                    Op::ForGenPrep => {
                        save!(pc!());
                        hook_frame(th);
                        tri!(lang.iter_prep(th, base!() + a_of(w)));
                        reload!();
                        jump!(w);
                    }
                    Op::ForGenCall => {
                        let (a, nv) = (a_of(w), c_of(w));
                        save!(pc!());
                        hook_frame(th);
                        match tri!(lang.iter_next(th, base!() + a, nv)) {
                            IterStep::Values => reload!(),
                            IterStep::Done => {
                                reload!();
                                set!(a + 3, Default::default());
                            }
                            IterStep::Call => {
                                reload!();
                                set!(a + 3, dup!(&r!(a)));
                                set!(a + 4, dup!(&r!(a + 1)));
                                set!(a + 5, dup!(&r!(a + 2)));
                                th.top = base!() + a + 6;
                                call!(base!() + a + 3, 2, nv as i32);
                            }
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
                        th.handlers.push(Handler {
                            catch_pc: target,
                            stack_depth: base!() + a_of(w),
                        });
                    }
                    Op::PopHandler => {
                        if th.handlers.len() > th.frames.last().unwrap_unchecked().handlers as usize {
                            th.handlers.pop();
                        }
                    }
                    Op::Yield => {
                        if !(th.yieldable && th.nest == 1) {
                            tri!(Err(lang.vm_error(VmError::YieldOutside)));
                        }
                        let (a, b) = (a_of(w), b_of(w));
                        let n = if b != 0 { b - 1 } else { th.top.saturating_sub(base!() + a) };
                        save!(pc!());
                        let v = suspend_values(th, base!() + a, n, base!() + a, c_of(w) as i32 - 1);
                        return Ok(Exit::Suspend(Suspend::Yield(v)));
                    }
                }
            }
        }
    }
}
