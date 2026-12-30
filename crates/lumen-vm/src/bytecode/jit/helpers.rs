//! The helpers native code calls: `extern "C"` functions monomorphized per language, each taking
//! the frame first. They run the interpreter's semantics for one op through the language's
//! hooks (the same fast-then-slow sequence as the dispatch loop), write results to the frame's
//! slots, refresh `frame.slots` (a hook may grow the stack) and return a status.

use std::rc::Rc;

use super::{Frame, STATUS_DEOPT, STATUS_LEFT, STATUS_SUSPEND};
use crate::bytecode::insn::{a_of, b_of, c_of, Insn};
use crate::bytecode::step;
use crate::bytecode::lang::{Callee, ExtCtx, ExtFlow, IterStep, NativeRet, VmError};
use crate::bytecode::op::{ArithOp, Aux, CmpOp, Op};
use crate::bytecode::run::{answer, builtin, InPlace, finish_native, native, pop_return, suspend_values};
use crate::bytecode::thread::{call_at, land, Thread};
use crate::bytecode::{Closure, Lang, Proto};
use crate::exec::{STATUS_OK, STATUS_THROW};
use crate::kind::Kinds;
use crate::value::VALUE_LAYOUT;

/// Native-stack headroom below which calls from native code deopt (the interpreter then makes
/// them in its own loop, without recursing).
pub(super) const CALL_HEADROOM: usize = 256 << 10;

/// The language and thread of a frame.
///
/// # Safety
/// `f` is a live frame of [`super::run`].
#[inline(always)]
pub(super) unsafe fn parts<'a, L: Lang>(f: *mut Frame<L>) -> (&'a mut L, &'a mut Thread<L>) {
    if L::JIT_LATE.is_some() && (*f).tail.late != 0 {
        tell(f);
    }
    context(f)
}

/// [`parts`] for what does not go by the frames, of which `f`'s may be missing.
#[inline(always)]
pub(super) unsafe fn context<'a, L: Lang>(f: *mut Frame<L>) -> (&'a mut L, &'a mut Thread<L>) {
    let c = &*(*f).interp;
    (&mut *c.lang, &mut *c.th)
}

/// Make the frames of the calls up to `f`'s that only native code knows of ([`Lang::JIT_LATE`]),
/// and tell the language of them. Such calls are the innermost ones, their native frames in a row.
///
/// # Safety
/// `f` is a live native frame of the thread's buffer that is `late`.
#[inline(never)]
unsafe fn tell<L: Lang>(f: *mut Frame<L>) {
    let (lang, th) = context(f);
    let late = L::JIT_LATE.unwrap_unchecked();
    let first = th.jit.first();
    let mut at = f;
    while !std::ptr::eq(at, first) && (*at.sub(1)).tail.late != 0 {
        at = at.sub(1);
    }
    // A function without handlers of its own was entered with those there are after it. The stack may
    // move once frames are made.
    let (mut k, mut hands) = (f, th.handlers.len());
    loop {
        let slots = (*k).slots;
        let t = &mut (*k).tail;
        if t.call().is_none() {
            t.base = slots.offset_from(th.stack.as_ptr()) as usize;
        }
        if t.call().is_none() && proto(k).jit.catches.get() {
            hands = t.hands;
        }
        t.hands = hands;
        if std::ptr::eq(k, at) {
            break;
        }
        k = k.sub(1);
    }
    let outer = at;
    loop {
        if super::words::tell(lang, th, at) {
            if at == f {
                break;
            }
            at = at.add(1);
            continue;
        }
        let t = &mut (*at).tail;
        let caller = th.frames.last_mut().unwrap_unchecked();
        caller.pc = t.at;
        let from: *const Proto<L> = caller.proto();
        crate::bytecode::run::note_tail(caller, &*from, t.at as usize - 1);
        let tails = th.frames.last().unwrap_unchecked().tails;
        let closure = t.closure as *const Closure<L>;
        let p: *const Proto<L> = &*(*closure).proto;
        let (handlers, base) = (t.hands as u32, t.base);
        th.frames.push(crate::bytecode::thread::Frame {
            closure,
            func: base as u32 - 1,
            base: base as u32,
            extent: base as u32 + (*p).max_stack as u32,
            pc: 0,
            nvarargs: 0,
            handlers,
            want: t.late as i32 - 1,
            tails,
        });
        (late.enter)(lang, &th.stack[base - 1], &*p, &*from, t.at as usize - 1);
        t.late = 0;
        if at == f {
            break;
        }
        at = at.add(1);
    }
    let all = th.stack.as_mut_ptr();
    for k in 0..=f.offset_from(outer) as usize {
        let k = outer.add(k);
        (*k).slots = all.add((*k).tail.base);
    }
}

/// [`tell`] of `f`, if that was not done.
pub(super) unsafe extern "C" fn h_tell<L: Lang>(f: *mut Frame<L>) {
    parts(f);
}

pub(super) type HTell<L> = unsafe extern "C" fn(*mut Frame<L>);

#[inline(always)]
pub(super) unsafe fn proto<'a, L: Lang>(f: *mut Frame<L>) -> &'a Proto<L> {
    if L::JIT_LATE.is_some() {
        return &(*(*f).tail.closure.cast::<Closure<L>>()).proto;
    }
    &*(*f).chunk
}

/// The running frame's register 0 and extent.
#[inline(always)]
fn window<L: Lang>(th: &Thread<L>) -> (usize, usize) {
    // SAFETY: helpers run with the native frame innermost.
    let fr = unsafe { th.frames.last().unwrap_unchecked() };
    (fr.base as usize, fr.extent as usize)
}

#[inline(always)]
pub(super) unsafe fn refresh<L: Lang>(f: *mut Frame<L>, th: &mut Thread<L>) {
    let (base, _) = window(th);
    (*f).slots = th.stack.as_mut_ptr().add(base);
}

#[cold]
unsafe fn fail<L: Lang>(f: *mut Frame<L>, th: &mut Thread<L>, e: L::Value) -> u32 {
    refresh(f, th);
    (*f).exception = e;
    (*f).tail.raised = 1;
    STATUS_THROW
}

pub(super) fn calls_may_nest<L: Lang>(th: &Thread<L>) -> bool {
    // Wasm has no native stack headroom probe. Beyond a bounded number
    // of nested calls the interpreter can continue without host recursion.
    !(L::YIELD_ANYWHERE && th.yieldable)
        && (!cfg!(target_arch = "wasm32") || th.nest < 16)
        && th.jit.headroom().is_some_and(|r| r > CALL_HEADROOM)
}

fn arith_of(op: Op) -> ArithOp {
    ArithOp::of(op).expect("arithmetic op")
}

const ARITH: [ArithOp; 7] = [
    ArithOp::Add,
    ArithOp::Sub,
    ArithOp::Mul,
    ArithOp::Div,
    ArithOp::IDiv,
    ArithOp::Mod,
    ArithOp::Pow,
];

/// The index `h_num` takes for `op`.
pub(super) fn arith_index(op: ArithOp) -> u32 {
    ARITH.iter().position(|&o| o == op).expect("arithmetic op") as u32
}

/// `Lang::arith_num` on `frame.tail.scratch[0..2]`, the result in `scratch[0]`: 1, or 0 when
/// the language defers to its slow path.
pub(super) unsafe extern "C" fn h_num<L: Lang>(f: *mut Frame<L>, op: u32) -> u32 {
    let s = &mut (*f).tail.scratch;
    match L::arith_num(ARITH[op as usize], s[0], s[1]) {
        Some(z) => {
            s[0] = z;
            1
        }
        None => 0,
    }
}

/// Write the empty value's tag over a value that holds nothing: the whole word, so that a load of
/// it forwards.
#[inline(always)]
unsafe fn put_nil(v: *mut u8, nil: u8) {
    v.add(VALUE_LAYOUT.tag_offset).cast::<u64>().write((nil as u64).to_le());
}

/// Reset `v` to the empty value; a trivial value only gets the nil tag (no drop glue call).
#[inline(always)]
fn clear_slot<L: Lang>(v: &mut L::Value) {
    if let Some(s) = L::JIT {
        // SAFETY: the tag byte lies inside the value.
        let tag = unsafe { (v as *mut L::Value as *mut u8).add(VALUE_LAYOUT.tag_offset) };
        // SAFETY: as above.
        if s.trivial >> (unsafe { *tag } & 63) & 1 != 0 {
            unsafe { put_nil((v as *mut L::Value).cast(), s.nil_tag) };
            return;
        }
    }
    *v = Default::default();
}

/// Overwrite the slots `base + i` of a frame's `slots` for each bit `i` set in `mask` with the empty value,
/// dropping what they held. As native code releases inline: a trivial value only gets the nil tag, and a counted handle that is neither the last
/// reference nor sticky a decrement; only the rest run the value's drop.
pub(super) unsafe extern "C" fn h_drop_mask<L: Lang>(slots: *mut L::Value, base: u32, mask: u64) {
    let (trivial, rc, nil) = match L::JIT {
        Some(s) => (s.trivial, s.rc, s.nil_tag),
        None => (0, None, 0),
    };
    let slots = slots.add(base as usize);
    let mut m = mask;
    while m != 0 {
        let i = m.trailing_zeros();
        m &= m - 1;
        let v = slots.add(i as usize);
        let t = *(v as *mut u8).add(VALUE_LAYOUT.tag_offset) & 63;
        if trivial >> t & 1 != 0 {
            put_nil(v.cast(), nil);
            continue;
        }
        if let Some(rc) = rc {
            if rc.tags >> t & 1 != 0 && release_shared(v as *const u8, rc) {
                put_nil(v.cast(), nil);
                continue;
            }
        }
        *v = Default::default();
    }
}

/// Drop what the slots `base + i` of `slots` hold for each bit `i` set in `mask`. The slots keep
/// their words, for native code to overwrite at once ([`super::RcSpec::quiet`]).
pub(super) unsafe extern "C" fn h_release_mask<L: Lang>(slots: *mut L::Value, base: u32, mask: u64) {
    let slots = slots.add(base as usize).cast::<[u64; 2]>();
    let mut m = mask;
    while m != 0 {
        let [w0, w1] = *slots.add(m.trailing_zeros() as usize);
        m &= m - 1;
        h_drop_words::<L>(w0, w1);
    }
}

/// Drop one reference of the counted handle in value `v` when that leaves it alive and not
/// sticky (the inline release of `Tr::drop_slot`); false, changing nothing, otherwise.
#[inline(always)]
unsafe fn release_shared(v: *const u8, rc: super::RcSpec) -> bool {
    let at = (*(v.add(VALUE_LAYOUT.payload_offset) as *const *mut u8)).offset(rc.offset as isize);
    if rc.wide {
        let n = *(at as *const u64);
        if n <= 1 || (rc.sticky && n == u64::MAX) {
            return false;
        }
        *(at as *mut u64) = n - 1;
    } else {
        let n = *(at as *const u32);
        if n <= 1 || (rc.sticky && n == u32::MAX) {
            return false;
        }
        *(at as *mut u32) = n - 1;
    }
    true
}

/// Continue a native tail transfer without recursing on the host stack.
/// Each iteration starts *after* the previous machine body has returned.
/// On a miss the VM resumes at the unchanged TailCall instruction. Return
/// whether the entry frame was replaced, for the guard accounting in run.
///
/// # Safety
/// `f` is the frame that returned `word`, still reserved by its caller.
/// An exit propagated by a direct callee may name a deeper VM frame.
pub(super) unsafe fn follow_tails<L: Lang>(f: *mut Frame<L>, mut word: u64) -> (u64, bool) {
    use crate::exec::tier::{exit, exit_kind, exit_pc, EXIT_RESUME, EXIT_THROW};
    let mut replaced = false;
    while !L::FRAME_HOOKS && exit_kind(word) == EXIT_RESUME {
        let (lang, th) = parts(f);
        let frame = *th.frames.last().unwrap_unchecked();
        let base = frame.base as usize;
        // A direct caller reconstructs its slots from this exact window
        // after any stack growth. Leave varargs, hidden owners, pending
        // debugger requests and a nested callee's exit to normal dispatch.
        if frame.base != frame.func + 1 || th.attention.get() != 0 || (L::CALL_RECEIVER && frame.func == 0)
            || (*f).slots != th.stack.as_mut_ptr().add(base)
            || !std::ptr::eq(proto(f), frame.proto())
        {
            break;
        }
        let pc = exit_pc(word);
        let Some(i) = frame.proto().insn(pc) else { break };
        if i.op() != Some(Op::TailCall) || i.c() != 0 || i.b() == 0 {
            break;
        }
        let func = base + i.a();
        let nargs = i.b() - 1;
        let Callee::Closure(c) = L::callee(&th.stack[func]) else { break };
        if c.proto.jit.dentry.get() == 0 || c.proto.nparams as usize != nargs {
            break;
        }
        let c = c as *const Closure<L>;
        th.frames.last_mut().unwrap_unchecked().pc = (pc + 1) as u32;
        // Keep the normal entry budget, activation limit, safepoint and
        // ownership rules. An entry callback can retire the target code.
        let entered = crate::bytecode::run::enter_tail(lang, th, c, func, nargs, 0);
        refresh(f, th);
        match entered {
            Err(e) => {
                (*f).exception = e;
                (*f).tail.raised = 1;
                return (exit(pc, EXIT_THROW), replaced);
            }
            Ok(false) => return (exit(0, EXIT_RESUME), true),
            Ok(true) if th.yield_pending() => return (exit(0, EXIT_RESUME), true),
            Ok(true) => {}
        }
        let current = th.frames.last().unwrap_unchecked().proto();
        let body = current.jit.native.borrow().clone();
        let Some(body) = body.filter(|n| !n.trace).map(|n| n.at_start().clone()) else { return (exit(0, EXIT_RESUME), true) };
        replaced = true;
        word = super::invoke::<L>(f, &body, 0);
    }
    (word, replaced)
}

/// A direct caller holds the callee's slot in the native slab through
/// the entire chain, and consumes the final body's regular exit word.
pub(super) unsafe extern "C" fn h_tail<L: Lang>(f: *mut Frame<L>, word: u64) -> u64 {
    follow_tails::<L>(f, word).0
}

pub(super) type HTail<L> = unsafe extern "C" fn(*mut Frame<L>, u64) -> u64;

/// The callee that the native code of `f` called directly, `jf` its native frame, exited with `word`
/// before it was done with its frame: finish its return, or let the interpreter run what is left of
/// it. Then `f` goes on, unless that needs the callee to be innermost (`STATUS_LEFT`): it exits with
/// `word` too, and has the callee's exception.
pub(super) unsafe extern "C" fn h_land<L: Lang>(f: *mut Frame<L>, jf: *mut Frame<L>, word: u64) -> u32 {
    use crate::exec::tier::{exit_kind, EXIT_RETURN};
    let (lang, th) = parts(jf);
    if exit_kind(word) == EXIT_RETURN {
        finish(lang, th, word);
        refresh(f, th);
        return STATUS_OK;
    }
    let above = std::mem::take(&mut th.jit.above);
    let callee = th.frames.len() - 1 - above as usize;
    if th.yield_pending() || super::super::debug::wanted(lang, th) || !calls_may_nest(th) {
        th.jit.above = above + 1;
        let base = th.frames[callee - 1].base as usize;
        (*f).slots = th.stack.as_mut_ptr().add(base);
        (*f).exception = std::mem::take(&mut (*jf).exception);
        (*f).tail.raised = (*jf).tail.raised;
        return STATUS_LEFT;
    }
    let mark = std::mem::replace(&mut th.native_caller, callee as u32);
    let r = land(lang, th, &mut *jf, word, callee);
    super::hint::unmark(th, mark);
    match r {
        Ok(()) => {
            refresh(f, th);
            STATUS_OK
        }
        Err((e, raised)) => {
            let s = fail(f, th, e);
            (*f).tail.raised = raised as u64;
            s
        }
    }
}

pub(super) type HLand<L> = unsafe extern "C" fn(*mut Frame<L>, *mut Frame<L>, u64) -> u32;

/// Finish the return of the innermost frame, whose native code exited with `word` (`EXIT_RETURN`):
/// its results placed as the caller wants them, the frame popped.
unsafe fn finish<L: Lang>(lang: &mut L, th: &mut Thread<L>, word: u64) {
    let fr = *th.frames.last().unwrap_unchecked();
    let p = fr.proto();
    let w = p.code[crate::exec::tier::exit_pc(word)];
    let src = fr.base as usize + a_of(w);
    let b = b_of(w);
    let n = if b != 0 { b - 1 } else { th.top.saturating_sub(src) };
    let (fr, count) = pop_return(lang, th, src, n);
    if fr.want < 0 {
        th.top = fr.func as usize + count;
    }
}

/// `Lang::frame_leave` of the innermost frame returning `n` values from its register `src`
/// (written to their slots), before native code pops it (a fast return).
pub(super) unsafe extern "C" fn h_leave<L: Lang>(f: *mut Frame<L>, src: u32, n: u32) {
    let (lang, th) = parts(f);
    let (base, _) = window(th);
    lang.frame_leave(th, Some((base + src as usize, n as usize)));
    refresh(f, th);
}

pub(super) type HLeave<L> = unsafe extern "C" fn(*mut Frame<L>, u32, u32);

/// A direct call from native code pushed the callee's frame (innermost) with `nargs`
/// arguments: fill its missing parameters and run `Lang::frame_enter`, pointing the callee's
/// native frame `jf` at its registers. On an error the callee's frame is popped and the error
/// is the caller's (`STATUS_THROW`).
pub(super) unsafe extern "C" fn h_enter<L: Lang>(f: *mut Frame<L>, jf: *mut Frame<L>, nargs: u32) -> u32 {
    let (lang, th) = parts(f);
    let fr = th.frames.last().unwrap_unchecked();
    let (base, func, nargs) = (fr.base as usize, fr.func as usize, nargs as usize);
    let np = fr.proto().nparams as usize;
    if nargs < np {
        for v in th.window_mut(base + nargs, base + np) {
            clear_slot::<L>(v);
        }
    }
    match crate::bytecode::run::frame_enter(lang, th, func, base, nargs, false) {
        Ok(()) => {
            (*jf).slots = th.stack.as_mut_ptr().add(base);
            (*jf).tail.scope = lang.jit_scope();
            STATUS_OK
        }
        Err(e) => fail(f, th, e),
    }
}

/// `Lang::fill_defaults` for a direct call from native code: the function value at `func`,
/// `nargs` arguments after it, `np` parameters. 0 when the defaults filled the rest, 1 when
/// the call takes `h_call` (nothing written).
pub(super) unsafe extern "C" fn h_defaults<L: Lang>(func: *mut L::Value, nargs: u32, np: u32) -> u32 {
    let params = std::slice::from_raw_parts_mut(func.add(1 + nargs as usize), (np - nargs) as usize);
    !L::fill_defaults(&*func, params) as u32
}

pub(super) type HDefaults<L> = unsafe extern "C" fn(*mut <L as Lang>::Value, u32, u32) -> u32;

/// Bind a way of the call site cache `site` to the callee in register `reg` (the `Call` at
/// `pc`): the closure native code calls directly for it, or null when the call takes the
/// generic path. The bound way's address is left in the frame's scratch word, 0 when the site
/// has stopped rebinding (the call only resolves).
pub(super) unsafe extern "C" fn h_bind<L: Lang>(f: *mut Frame<L>, site: *mut super::CallCell<L>, reg: u32, pc: u32) -> *const u8 {
    bind_way(f, site, &*(*f).slots.add(reg as usize), proto(f), pc)
}

/// [`h_bind`] for the value at `v`, called by the instruction at `pc` of `p`: a callee native
/// code runs in place.
pub(super) unsafe extern "C" fn h_bind_at<L: Lang>(
    f: *mut Frame<L>,
    site: *mut super::CallCell<L>,
    v: *const L::Value,
    p: *const Proto<L>,
    pc: u32,
) -> *const u8 {
    bind_way(f, site, &*v, &*p, pc)
}

unsafe fn bind_way<L: Lang>(f: *mut Frame<L>, site: *mut super::CallCell<L>, v: &L::Value, p: &Proto<L>, pc: u32) -> *const u8 {
    let (lang, _) = context(f);
    let (closure, way) = bind(lang, site, v, p, pc);
    let scratch = &mut (*f).tail.scratch as *mut [f64; 2] as *mut usize;
    *scratch = way as usize;
    closure.cast()
}

/// [`h_bind`] for the function whose handle word is `word`, called by the instruction at `pc` of
/// `p`. No harm is done when it is not called after all.
pub(super) unsafe extern "C" fn h_bind_early<L: Lang>(
    f: *mut Frame<L>, site: *mut super::CallCell<L>, word: u64, p: *const Proto<L>, pc: u32,
) {
    let (lang, _) = context(f);
    let Some(cs) = L::JIT.and_then(|spec| spec.call) else { return };
    // The payload of a live value, which keeps its handle.
    let v = std::mem::ManuallyDrop::new(crate::value::from_words::<L::Value>(cs.tag.into(), word));
    bind(lang, site, &v, &*p, pc);
}

pub(super) type HBindEarly<L> = unsafe extern "C" fn(*mut Frame<L>, *mut super::CallCell<L>, u64, *const Proto<L>, u32);

/// Bind a way of `site` to the callee `v` of the instruction at `pc` of `p`: its closure (null for
/// one native code does not enter) and the way (null when the site has stopped rebinding).
///
/// # Safety
/// `site` points to a site's ways that nothing else refers to now.
pub(super) unsafe fn bind<L: Lang>(
    lang: &mut L, site: *mut super::CallCell<L>, v: &L::Value, p: &Proto<L>, pc: u32,
) -> (*const Closure<L>, *const super::CallCell<L>) {
    let cl = match L::callee(v) {
        Callee::Closure(c) => c as *const Closure<L>,
        _ => return (std::ptr::null(), std::ptr::null()),
    };
    let ways = std::slice::from_raw_parts_mut(site, super::CALL_WAYS);
    let e = lang.jit_call_epoch();
    let epoch = if e.is_null() { 0 } else { *e };
    let binds = ways[0].rebinds;
    // Pointer-wide: on 32-bit hosts the payload's upper half is padding.
    let word = *((v as *const L::Value as *const u8).add(crate::value::VALUE_LAYOUT.payload_offset) as *const usize) as u64;
    // Native code looks at the first way itself: one found often in a row takes its place.
    if let Some(mut k) = ways.iter().position(|w| w.key == word && w.epoch == epoch) {
        let run = ways[3].rebinds;
        let times = if (run >> 8) as usize == k { (run & 0xff) + 1 } else { 1 };
        ways[3].rebinds = (k as u32) << 8 | times;
        if k != 0 && times >= super::CALL_TURNS {
            ways[3].rebinds = 0;
            let (first, rest) = ways.split_at_mut(1);
            first[0].trade(&mut rest[k - 1]);
            k = 0;
        }
        return (ways[k].closure, &ways[k]);
    }
    // The first way where it can be: a function made anew for a loop around the call is called again.
    // SAFETY: a bound way pins its callee, which holds the closure.
    let twin = (0..super::CALL_WAYS).find(|&k| {
        ways[k].key != 0 && ways[k].epoch == epoch && Rc::ptr_eq(&(*ways[k].closure).proto, &(*cl).proto)
    });
    let free = ways.iter().position(|w| w.key == 0);
    let alternates = binds < super::CALL_REBINDS && free.is_some() && ways.iter().any(|w| w.left == word);
    let way = match twin {
        Some(k) if !alternates => {
            let oldest = ways[2].rebinds as usize;
            ways[oldest].left = ways[k].key;
            ways[2].rebinds = (oldest as u32 + 1) % super::CALL_WAYS as u32;
            lang.jit_rebind(v, &mut ways[k].words, p, pc as usize);
            k
        }
        _ if binds >= super::CALL_REBINDS => {
            return (cl, std::ptr::null());
        }
        _ => {
            ways[0].rebinds = binds + 1;
            let k = free.unwrap_or(binds as usize % super::CALL_WAYS);
            ways[k].words = lang.jit_bind(v, p, pc as usize);
            k
        }
    };
    let c = &mut ways[way];
    c.key = 0;
    c.pin = v.clone();
    c.closure = cl;
    c.epoch = epoch;
    c.key = word;
    (cl, c)
}

/// Run the safepoint that was asked for, if any, where the innermost frame is about to make a call.
#[inline(always)]
pub(super) fn asked<L: Lang>(lang: &mut L, th: &mut Thread<L>) -> Result<(), L::Value> {
    if L::YIELD_AT_POLL || th.attention.get() & super::super::debug::attn::ANY == 0 {
        return Ok(());
    }
    th.attention.remove(super::super::debug::attn::ANY);
    super::super::ticks::poll(lang, th)
}

/// A loop header's poll (the thread's attention word nonzero, or the safepoint budget spent),
/// the frame's pc at the header. A debugger's pause or step-into exits to the interpreter at the
/// header (status 2: `EXIT_RESUME`), its next backedge moving the frames onto their twins;
/// otherwise `Lang::safepoint` runs when the language polls or one of `attn::ANY` is raised.
pub(super) unsafe extern "C" fn h_poll<L: Lang>(f: *mut Frame<L>, pc: u32) -> u32 {
    let (lang, th) = parts(f);
    step::slow_entry(th, pc as usize);
    if super::super::debug::wanted(lang, th) {
        th.attention.add(super::super::debug::attn::DEBUG);
        return 2;
    }
    super::warm(lang, th, proto(f));
    if super::replaced(proto(f)) {
        return STATUS_DEOPT;
    }
    if !L::SAFEPOINTS && th.attention.get() & super::super::debug::attn::ANY == 0 {
        return STATUS_OK;
    }
    th.attention.remove(super::super::debug::attn::ANY);
    match super::super::ticks::poll(lang, th) {
        Ok(()) => {
            refresh(f, th);
            // Reconstruct every direct caller before the scheduler can
            // resume this thread. The dispatch loop consumes the request.
            if th.yield_pending() { STATUS_DEOPT } else { STATUS_OK }
        }
        Err(e) => fail(f, th, e),
    }
}

/// `R(dst) = R(src)` for values native code does not copy inline.
pub(super) unsafe extern "C" fn h_move<L: Lang>(f: *mut Frame<L>, dst: u32, src: u32) -> u32 {
    let s = (*f).slots;
    *s.add(dst as usize) = (*s.add(src as usize)).clone();
    STATUS_OK
}

/// Handler changes cannot call the language, move the register stack or
/// throw. Only the handler vector itself may grow. The native caller has
/// already decoded the catch target and the frame-relative exception slot.
pub(super) unsafe extern "C" fn h_push_handler<L: Lang>(th: *mut Thread<L>, target: u32, reg: u32) {
    // SAFETY: the active VM frame is the native caller's frame.
    let th = &mut *th;
    let (base, _) = window(th);
    step::push_handler(th, target as usize, base + reg as usize);
}

pub(super) type HPushHandler<L> = unsafe extern "C" fn(*mut Thread<L>, u32, u32);

/// Have memory for `n` handlers in the thread.
pub(super) unsafe extern "C" fn h_handler_room<L: Lang>(th: *mut Thread<L>, n: usize) {
    (*th).handlers.have_room(n);
}

pub(super) type HHandlerRoom<L> = unsafe extern "C" fn(*mut Thread<L>, usize);

/// Run the op at `pc` with the interpreter's semantics (ops native code leaves to the language:
/// tables, globals, cells, closures, generic arithmetic and comparisons, handlers, boxed moves).
pub(super) unsafe extern "C" fn h_op<L: Lang>(f: *mut Frame<L>, pc: u32) -> u32 {
    let i = super::insn_at(proto(f), pc as usize);
    run_op(f, pc as usize, i.op().expect("core op").untyped(), i)
}

/// [`h_op`] for one op, `OP` (the hot ones get their own small helper).
pub(super) unsafe extern "C" fn h_one<L: Lang, const OP: u8>(f: *mut Frame<L>, pc: u32) -> u32 {
    let op = Op::from_u8(OP).expect("core op");
    let i = insn_of(proto(f), pc as usize, op);
    run_op(f, pc as usize, op, i)
}

/// The leaf already declined both alternatives, or a loop that usually resumes a body
/// came straight here. In the latter case check the saved method before skipping them.
pub(super) unsafe extern "C" fn h_next_slow<L: Lang, const DIRECT: bool>(f: *mut Frame<L>, pc: u32) -> u32 {
    let i = insn_of(proto(f), pc as usize, Op::IterNext);
    let (lang, th) = parts(f);
    let mut regs = step::regs_of(th);
    let after = pc as usize + i.len as usize;
    let r = if DIRECT && !L::resumes_body(&*regs.add(i.b() + 1)) {
        step::iter_next(lang, th, &mut regs, i.a(), i.b(), i.c(), || after)
    } else {
        step::iter_next_slow(lang, th, &mut regs, i.a(), i.b(), i.c(), after)
    };
    op_status(f, th, r)
}

#[inline(always)]
unsafe fn insn_of<L: Lang>(p: &Proto<L>, pc: usize, op: Op) -> Insn {
    let len = match op.info().aux {
        Aux::None => 1,
        Aux::One => 2,
        Aux::KeyIc => 2 + (c_of(p.code[pc]) != 0) as usize,
    };
    let code = p.code.as_ptr().add(pc);
    Insn {
        word: *code,
        aux: if len > 1 { *code.add(1) } else { 0 },
        aux2: if len > 2 { *code.add(2) } else { 0 },
        len: len as u8,
    }
}

/// The fast hook of op `OP` at `pc` alone ([`Lang::JIT_FAST_HOOKS`]): 0 when it did the op,
/// 1 when the op needs its helper (nothing changed). Only the op's operands are in their slots.
pub(super) unsafe extern "C" fn h_fast<L: Lang, const OP: u8>(f: *mut Frame<L>, pc: u32) -> u32 {
    let op = Op::from_u8(OP).expect("core op");
    if matches!(op, Op::GetIndex | Op::SetIndex | Op::Add | Op::AddK) {
        return fast_op(f, pc, op);
    }
    unseen(f, || fast_op(f, pc, op))
}

/// Run `op`, which runs no code of the language, where the language may not know of the running
/// function.
#[inline(always)]
unsafe fn unseen<L: Lang>(f: *mut Frame<L>, op: impl FnOnce() -> u32) -> u32 {
    if L::JIT_LATE.is_none() || (*f).tail.late == 0 {
        return op();
    }
    context(f).0.jit_unseen(Some((proto(f), (*f).tail.scope)));
    let r = op();
    context(f).0.jit_unseen(None);
    r
}

/// The running closure.
#[inline(always)]
unsafe fn running<'a, L: Lang>(f: *mut Frame<L>, th: &Thread<L>) -> &'a Closure<L> {
    if L::JIT_LATE.is_some() && (*f).tail.late != 0 {
        return &*(*f).tail.closure.cast();
    }
    // SAFETY: helpers run with the native frame innermost; its closure lives while it does.
    &*th.frames.last().unwrap_unchecked().closure
}

/// `NewClosure` for [`Lang::JIT_CLOSURE_LEAF`]: always done.
pub(super) unsafe extern "C" fn h_closure<L: Lang>(f: *mut Frame<L>, pc: u32) -> u32 {
    unseen(f, || {
        let (lang, th) = context(f);
        let (p, pc) = (proto(f), pc as usize);
        let i = insn_of(p, pc, Op::NewClosure);
        let v = step::new_closure(lang, (*f).slots, running(f, th), &p.protos[i.du()], p.code.as_ptr().add(pc + 1));
        step::put::<L>((*f).slots.add(i.a()), v);
        lang.gc_step();
        0
    })
}

#[inline(always)]
unsafe fn fast_op<L: Lang>(f: *mut Frame<L>, pc: u32, op: Op) -> u32 {
    let (lang, th) = context(f);
    let p = proto(f);
    let i = insn_of(p, pc as usize, op);
    let regs = (*f).slots;
    if op == Op::GetGlobal {
        let Some(v) = lang.get_global_fast_in(running(f, th), &p.consts[i.k()], p.ic(i.ic())) else { return 1 };
        step::put::<L>(regs.add(i.a()), v);
        return 0;
    }
    if matches!(op, Op::Add | Op::AddK) {
        let after = pc as usize + i.len as usize;
        let y = if op == Op::AddK { &p.consts[i.c()] } else { &*regs.add(i.c()) };
        let Some(v) = lang.add_quick(p, after, &*regs.add(i.b()), y) else { return 1 };
        if L::KIND_FEEDBACK {
            p.jit.note_kind::<L>(after - 1, &v);
        }
        step::put::<L>(regs.add(i.a()), v);
        return 0;
    }
    !fast(lang, p, op, &i, regs) as u32
}

/// Whether the fast hook of the instruction `i` of `p` did it, one that needs no frame, with `regs` for
/// its registers. Otherwise nothing changed.
#[inline(always)]
pub(super) unsafe fn fast<L: Lang>(lang: &mut L, p: &Proto<L>, op: Op, i: &Insn, regs: *mut L::Value) -> bool {
    let (a, b, c) = (i.a(), i.b(), i.c());
    let r = |x: usize| &*regs.add(x);
    let v = match op {
        Op::GetField => lang.get_field_fast(r(b), &p.consts[i.k()], p.ic(i.ic())),
        Op::GetIndex => lang.index_quick(r(b), r(c)).or_else(|| lang.get_index_fast(r(b), r(c))),
        Op::SetField => return lang.set_field_fast(r(b), &p.consts[i.k()], r(a), p.ic(i.ic())),
        Op::SetIndex => return lang.set_index_quick(r(b), r(c), r(a)) || lang.set_index_fast(r(b), r(c), r(a)),
        Op::Method => {
            return lang.method_into(r(b), &p.consts[i.k()], p.ic(i.ic()), regs.add(a));
        }
        Op::IterNext => {
            let Some(step) = lang.next_value_fast(r(b), &mut *regs.add(b + 1)) else { return false };
            step::put_step::<L>(regs, a, c, step);
            return true;
        }
        _ => None,
    };
    let Some(from) = &v else { return false };
    step::put_from::<L>(regs.add(a), from);
    std::mem::forget(v);
    true
}

#[inline(always)]
unsafe fn run_op<L: Lang>(f: *mut Frame<L>, pc: usize, op: Op, i: Insn) -> u32 {
    let (lang, th) = parts(f);
    let r = one_op(lang, th, proto(f), pc, op, i);
    op_status(f, th, r)
}

#[inline(always)]
unsafe fn op_status<L: Lang>(f: *mut Frame<L>, th: &mut Thread<L>, r: Result<(), L::Value>) -> u32 {
    match r {
        Ok(()) => {
            refresh(f, th);
            STATUS_OK
        }
        Err(e) => fail(f, th, e),
    }
}

/// How an instruction that ran by itself went.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Ran {
    On,
    /// The condition it jumps by holds, or it took its one branch.
    Held,
    /// It did nothing: the interpreter has to run it.
    Again,
}

/// Run the instruction `i` at `pc` of `p`, the running function of the innermost frame, whose registers
/// have what it reads. No register is written by one that jumps on a condition.
pub(super) unsafe fn one<L: Lang>(lang: &mut L, th: &mut Thread<L>, p: &Proto<L>, pc: usize, i: Insn) -> Result<Ran, L::Value> {
    let Some(op) = i.op() else { return one_ext(lang, th, p, pc, i) };
    let mut regs = step::regs_of(th);
    let next = pc + i.len as usize;
    let held = match op {
        Op::JumpIf | Op::JumpIfNot => step::truthy(lang, th, &mut regs, i.a(), || next)?,
        Op::JumpIfEq | Op::JumpIfNe | Op::JumpIfLt | Op::JumpIfLe | Op::JumpIfGt | Op::JumpIfGe => {
            let cop = CmpOp::of(op).expect("comparison");
            step::compare_truth(lang, th, &mut regs, cop, i.a(), (i.aux & 0xff) as usize, || next)?
        }
        op => {
            one_op(lang, th, p, pc, op.untyped(), i)?;
            false
        }
    };
    Ok(if held { Ran::Held } else { Ran::On })
}

#[inline(always)]
unsafe fn one_op<L: Lang>(lang: &mut L, th: &mut Thread<L>, p: &Proto<L>, pc: usize, op: Op, i: Insn) -> Result<(), L::Value> {
    let next = pc + i.len as usize;
    let at = || next;
    // SAFETY: helpers run with the native frame innermost; its closure lives while it does.
    let cl: &Closure<L> = &*th.frames.last().unwrap_unchecked().closure;
    let mut regs = step::regs_of(th);
    let (a, b, c) = (i.a(), i.b(), i.c());
    macro_rules! tri {
        ($e:expr) => {
            match $e {
                Ok(v) => v,
                Err(e) => return Err(e),
            }
        };
    }
    macro_rules! set {
        ($r:expr, $v:expr) => {{
            let v = $v;
            *regs.add($r) = v;
        }};
    }
    match op {
        Op::Move => set!(a, (*regs.add(b)).clone()),
        Op::LoadK => set!(a, p.consts[i.du()].clone()),
        Op::LoadKX => set!(a, p.consts[i.aux as usize].clone()),
        Op::GetUpval => set!(a, cl.upvals[b].clone()),
        Op::GetUpvalCell => set!(a, L::cell_get(&cl.upvals[b])),
        Op::Running => set!(a, th.running_function().clone()),
        Op::SetUpvalCell => L::cell_set(&cl.upvals[b], (*regs.add(a)).clone()),
        Op::NewCell => {
            let v = (*regs.add(b)).clone();
            set!(a, lang.new_cell(v));
        }
        Op::GetCell => set!(a, L::cell_get(&*regs.add(b))),
        Op::SetCell => L::cell_set(&*regs.add(a), (*regs.add(b)).clone()),
        Op::NewClosure => {
            let v = step::new_closure(lang, regs, cl, &p.protos[i.du()], p.code.as_ptr().add(pc + 1));
            set!(a, v);
            lang.gc_step();
        }
        Op::GetGlobal => {
            tri!(step::get_global(lang, th, &mut regs, a, cl, &p.consts[i.k()], p.ic(i.ic()), at));
        }
        Op::SetGlobal => tri!(step::set_global(lang, th, &mut regs, cl, &p.consts[i.k()], p.ic(i.ic()), a, at)),
        Op::GetIndex => {
            tri!(step::get_index(lang, th, &mut regs, a, b, c, at));
        }
        Op::SetIndex => tri!(step::set_index(lang, th, &mut regs, a, b, c, at)),
        Op::GetField => {
            tri!(step::get_field(lang, th, &mut regs, a, b, &p.consts[i.k()], p.ic(i.ic()), at));
        }
        Op::Method => {
            tri!(step::method(lang, th, &mut regs, a, b, &p.consts[i.k()], p.ic(i.ic()), at));
        }
        Op::SetField => tri!(step::set_field(lang, th, &mut regs, a, b, &p.consts[i.k()], p.ic(i.ic()), i.defines(), at)),
        Op::Add | Op::Sub | Op::Mul | Op::Div | Op::IDiv | Op::Mod | Op::Pow | Op::AddK | Op::SubK
        | Op::MulK | Op::DivK | Op::IDivK | Op::ModK | Op::PowK => {
            let x = regs.add(b);
            let y = if super::analyze::is_k(op) { p.consts.as_ptr().add(c) } else { regs.add(c) };
            tri!(step::arith(lang, th, &mut regs, a, arith_of(op), x, y, at));
        }
        Op::Neg => {
            tri!(step::neg(lang, th, &mut regs, a, b, at));
        }
        Op::Not => {
            let t = tri!(step::truthy(lang, th, &mut regs, b, at));
            set!(a, L::from_bool(!t));
        }
        Op::IsKind => {
            let is = Kinds(i.aux).has(lang.kind_of(&*regs.add(b)));
            set!(a, L::from_bool(is != (c != 0)));
        }
        Op::Len => {
            tri!(step::len(lang, th, &mut regs, a, b, at));
        }
        Op::IterNext => {
            tri!(step::iter_next(lang, th, &mut regs, a, b, c, at));
        }
        Op::Concat => {
            tri!(step::concat(lang, th, &mut regs, a, b, c, at));
            lang.gc_step();
        }
        Op::Eq | Op::Ne | Op::Lt | Op::Le | Op::Gt | Op::Ge => {
            let cop = CmpOp::of(op).expect("comparison");
            tri!(step::compare(lang, th, &mut regs, a, cop, b, c, at));
        }
        Op::ForGenPrep => tri!(step::for_gen_prep(lang, th, &mut regs, a, next)),
        Op::PushHandler => {
            let (base, _) = window(th);
            step::push_handler(th, i.target(pc).expect("handler target"), base + a);
        }
        Op::PopHandler => step::pop_handler(th),
        _ => return Err(lang.vm_error(VmError::BadOp(op as u8))),
    }
    Ok(())
}

/// A compare-and-jump's condition without the inline number path: 0 / 1, or 2 when it threw.
pub(super) unsafe extern "C" fn h_cmp<L: Lang>(f: *mut Frame<L>, pc: u32) -> u32 {
    let (lang, th) = parts(f);
    let p = proto(f);
    let i = super::insn_at(p, pc as usize);
    let cop = CmpOp::of(i.op().expect("core op")).expect("comparison");
    let mut regs = step::regs_of(th);
    let next = pc as usize + i.len as usize;
    match step::compare_truth(lang, th, &mut regs, cop, i.a(), (i.aux & 0xff) as usize, || next) {
        Ok(t) => {
            refresh(f, th);
            t as u32
        }
        Err(e) => {
            fail(f, th, e);
            2
        }
    }
}

/// Whether the value at `v` is of one of `kinds` ([`Op::IsKind`]): 0 / 1.
pub(super) unsafe extern "C" fn h_is_kind<L: Lang>(lang: *const L, v: *const L::Value, kinds: u32) -> u32 {
    Kinds(kinds).has((*lang).kind_of(&*v)) as u32
}

/// Truthiness of register `r` for the op at `pc`: 0 / 1, or 2 when it threw.
pub(super) unsafe extern "C" fn h_truthy<L: Lang>(f: *mut Frame<L>, pc: u32, r: u32) -> u32 {
    let (lang, th) = parts(f);
    let next = pc as usize + super::insn_at(proto(f), pc as usize).len as usize;
    let mut regs = step::regs_of(th);
    match step::truthy(lang, th, &mut regs, r as usize, || next) {
        Ok(t) => {
            refresh(f, th);
            t as u32
        }
        Err(e) => {
            fail(f, th, e);
            2
        }
    }
}

/// Attempt a fixed-arity self call in a bounded numeric expression.
/// Only a hit consumes the call window. All missed guards, polls and
/// depth checks fall through to ordinary native entry at the same pc.
pub(super) unsafe extern "C" fn h_self_call<L: Lang>(f: *mut Frame<L>, pc: u32) -> u32 {
    let (lang, th) = parts(f);
    let p = proto(f);
    let w = p.code[pc as usize];
    let func = window(th).0 + a_of(w);
    let cl = match L::callee(&th.stack[func]) {
        Callee::Closure(c) if std::ptr::eq(&*c.proto, p) => c as *const Closure<L>,
        _ => return 0,
    };
    // SAFETY: translation checked the Call's arity and synchronized its
    // arguments. The live function slot owns cl until direct_leaf succeeds.
    crate::bytecode::run::direct_leaf(lang, th, cl, func, b_of(w) - 1) as u32
}

/// The call that ends at `pc` of `p`, of the window at `func`, when it is of the native it is known for
/// ([`Lang::call_known`]). The innermost frame is past it, and calls may nest.
#[inline(always)]
pub(super) unsafe fn known_native<L: Lang>(
    lang: &mut L, th: &mut Thread<L>, p: &Proto<L>, pc: usize, func: usize, nargs: usize, want: i32,
) -> Option<Result<(), L::Value>> {
    (th.floor, th.top) = (func + 1, func + 1 + nargs);
    let mark = super::hint::mark(th);
    let r = lang.call_known(th, crate::bytecode::NativeCall { func, nargs });
    super::hint::unmark(th, mark);
    Some(r?.map(|v| answer(lang, p, pc, th.stack.as_mut_ptr().add(func), nargs, want, v)))
}

/// The `Call` at `pc`: the callee runs to completion (a bytecode callee in a nested dispatch
/// loop, its native code if it has some), results placed as the interpreter places them. On a
/// coroutine thread only natives run here, and only from the coroutine's own loop: a native
/// that yields suspends the thread ([`STATUS_SUSPEND`], the first value in `frame.exception`).
pub(super) unsafe extern "C" fn h_call<L: Lang>(f: *mut Frame<L>, pc: u32) -> u32 {
    let (lang, th) = parts(f);
    let p = proto(f);
    if let Some(counts) = &mut th.jit.exits {
        counts.helper(p, pc as usize, "dispatch");
    }
    let w = p.code[pc as usize];
    let (base, _) = window(th);
    let (a, b, c) = (a_of(w), b_of(w), c_of(w));
    let func = base + a;
    let nargs = if b != 0 { b - 1 } else { th.top.saturating_sub(func + 1) };
    let want = c as i32 - 1;
    if matches!(want, 0 | 1) && p.jit.is_plain::<L>(pc as usize, &th.stack[func]) && calls_may_nest(th) {
        th.frames.last_mut().unwrap_unchecked().pc = pc + 1;
        match known_native(lang, th, p, pc as usize, func, nargs, want) {
            Some(Ok(())) => {
                if p.jit.told.get() != p.jit.noted.get() {
                    super::slow_call(lang, th, None);
                }
                refresh(f, th);
                return STATUS_OK;
            }
            Some(Err(e)) => return fail(f, th, e),
            None => {}
        }
    }
    if L::INLINE_CALLS {
        p.note_call(pc as usize, (nargs != 0).then(|| &th.stack[func + 1]));
    }
    if (L::MATH || L::NATIVE_LEAVES)
        && matches!(L::callee(&th.stack[func]), Callee::Native | Callee::Other)
    {
        th.frames.last_mut().unwrap_unchecked().pc = pc + 1;
        match builtin(lang, th, p, pc as usize, func, nargs, want) {
            Ok(InPlace::Yes) => return STATUS_OK,
            Ok(InPlace::Moved) => {
                refresh(f, th);
                return STATUS_OK;
            }
            Ok(InPlace::No) => {}
            Err(e) => return fail(f, th, e),
        }
    }
    if L::TAIL_NEST != 0 && crate::bytecode::insn::in_tail(w, p.code[pc as usize + 1]) {
        // The interpreter replaces frames, once no native code runs in them any more.
        let full = th.frames.last().unwrap_unchecked().tails >= L::TAIL_NEST;
        let leaves = match L::callee(&th.stack[func]) {
            Callee::Closure(_) | Callee::Shell => full,
            Callee::Native => false,
            // One that stands for a closure may get to it only on the call.
            Callee::Other => full || th.frames.len() == 1 && lang.tail_leaves(&th.stack[func]),
        };
        if leaves {
            return STATUS_DEOPT;
        }
    }
    if !calls_may_nest(th) {
        let native_here = th.may_suspend()
            && matches!(L::callee(&th.stack[func]), Callee::Native)
            && th.jit.headroom().is_some_and(|r| r > CALL_HEADROOM);
        if !native_here {
            return STATUS_DEOPT;
        }
        th.frames.last_mut().unwrap_unchecked().pc = pc + 1;
        let mark = super::hint::mark(th);
        let r = native(lang, th, func, nargs);
        super::hint::unmark(th, mark);
        return match r {
            Ok(NativeRet::Return(n)) => {
                finish_native(th, func, n, want);
                refresh(f, th);
                STATUS_OK
            }
            Ok(NativeRet::Yield(n)) => {
                let top = th.top;
                let n = n.min(top - func);
                let v = suspend_values(th, top - n, n, func, want);
                th.clear(func, top);
                refresh(f, th);
                (*f).exception = v;
                STATUS_SUSPEND
            }
            Err(e) => fail(f, th, e),
        };
    }
    th.frames.last_mut().unwrap_unchecked().pc = pc + 1;
    let mark = super::hint::mark(th);
    th.jit.turns.set(0);
    let r = call_at(lang, th, func, nargs, want, Some((p, pc as usize)));
    super::hint::unmark(th, mark);
    if p.jit.told.get() != p.jit.noted.get() {
        super::slow_call(lang, th, None);
    }
    match r {
        Ok(()) => {
            refresh(f, th);
            STATUS_OK
        }
        Err((e, raised)) => {
            let s = fail(f, th, e);
            (*f).tail.raised = raised as u64;
            s
        }
    }
}

/// The raw entry called by the `Call` at `pc` returned while [`Lang::RAW_FLAG`]'s byte was set.
pub(super) unsafe extern "C" fn h_raw_after<L: Lang>(f: *mut Frame<L>, pc: u32) -> u32 {
    let (lang, th) = parts(f);
    let word = th.raw[0];
    th.frames.last_mut().unwrap_unchecked().pc = pc + 1;
    match lang.raw_after(th) {
        Ok(()) => {
            th.raw[0] = word;
            refresh(f, th);
            STATUS_OK
        }
        Err(e) => fail(f, th, e),
    }
}

/// What the raw entry called by the `Call` at `pc` left that native code makes no value of: an error
/// when it `failed`, or a wide integer, which becomes the result.
pub(super) unsafe extern "C" fn h_raw_end<L: Lang>(f: *mut Frame<L>, pc: u32, failed: u32) -> u32 {
    use crate::bytecode::NativeCall;
    use lumen_common::native::raw::{raw_error, Raw};
    let (lang, th) = parts(f);
    let p = proto(f);
    let w = p.code[pc as usize];
    let call = NativeCall { func: window(th).0 + a_of(w), nargs: b_of(w) - 1 };
    let word = th.raw[0];
    th.frames.last_mut().unwrap_unchecked().pc = pc + 1;
    if failed != 0 {
        // SAFETY: the entry failed just now.
        let e = lang.raw_error(th, call, raw_error(word));
        return fail(f, th, e);
    }
    let unsigned = p.jit.native_at(pc as usize).is_some_and(|s| matches!(s.what, super::NativeUse::Raw(e) if e.ret == Raw::U64));
    match lang.raw_wide(th, call, if unsigned { word as i128 } else { word as i64 as i128 }) {
        Ok(v) => {
            th.clear(call.func, call.func + call.nargs + 1);
            th.stack[call.func] = v;
            STATUS_OK
        }
        Err(e) => fail(f, th, e),
    }
}

/// The `ForGenCall` at `pc`: the language's iteration step, or a call of the generator.
pub(super) unsafe extern "C" fn h_forgen<L: Lang>(f: *mut Frame<L>, pc: u32) -> u32 {
    let (lang, th) = parts(f);
    let w = proto(f).code[pc as usize];
    let (a, nv) = (a_of(w), c_of(w));
    let mut regs = step::regs_of(th);
    if let Some(more) = lang.iter_quick(regs.add(a), nv) {
        if !more {
            step::put::<L>(regs.add(a + 3), Default::default());
        }
        return STATUS_OK;
    }
    let (base, _) = window(th);
    match step::for_gen_next(lang, th, &mut regs, a, nv, pc as usize + 1) {
        Err(e) => return fail(f, th, e),
        Ok(IterStep::Call) => {
            if !calls_may_nest(th) {
                refresh(f, th);
                return STATUS_DEOPT;
            }
            if let Err((e, raised)) = call_at(lang, th, base + a + 3, 2, nv as i32, None) {
                let s = fail(f, th, e);
                (*f).tail.raised = raised as u64;
                return s;
            }
        }
        Ok(_) => {}
    }
    refresh(f, th);
    STATUS_OK
}

/// The `Varargs` at `pc`, which is always done.
pub(super) unsafe extern "C" fn h_varargs<L: Lang>(f: *mut Frame<L>, pc: u32) -> u32 {
    let (_, th) = parts(f);
    let w = proto(f).code[pc as usize];
    let (a, b) = (a_of(w), b_of(w));
    if !step::varargs(th, (*f).slots, a, b) {
        step::varargs_room(th, a);
        refresh(f, th);
        step::varargs(th, (*f).slots, a, b);
    }
    STATUS_OK
}

/// Run a straight-line group of verified extensions. A precise exit word
/// lets the caller retry a blocked operation without replaying earlier
/// effects. Each operation uses the refreshed slots after stack growth.
pub(super) unsafe extern "C" fn h_ext_run<L: Lang>(f: *mut Frame<L>, start: u32, end: u32) -> u64 {
    use crate::exec::tier::{exit, EXIT_RESUME, EXIT_THROW};
    let p = proto(f);
    let mut pc = start as usize;
    while pc < end as usize {
        let i = ext_at(p, pc);
        let lang = (*(*f).interp).lang;
        if !(L::EXT_FAST && ((*lang).ext_fast_for(&i, (*f).slots, p.consts.as_ptr())
            || (*lang).ext_fast_state((*(*f).interp).th as usize, &i, (*f).slots)))
        {
            match run_ext(f, p, pc, i) {
                STATUS_OK => {}
                STATUS_DEOPT => return exit(pc, EXIT_RESUME),
                _ => return exit(pc, EXIT_THROW),
            }
        }
        pc += i.len as usize;
    }
    super::EXIT_DONE
}

/// An [`ExtJit::State`](super::ExtJit::State) op of these words: 0 when `Lang::ext_fast_state` did it.
pub(super) unsafe extern "C" fn h_state<L: Lang>(lang: *mut L, th: *mut Thread<L>, word: u32, aux: u32, regs: *mut L::Value) -> u32 {
    let i = Insn { word, aux, aux2: 0, len: 2 };
    !(*lang).ext_fast_state(th as usize, &i, regs) as u32
}

pub(super) type HState<L> = unsafe extern "C" fn(*mut L, *mut Thread<L>, u32, u32, *mut <L as Lang>::Value) -> u32;

/// The extension instruction at `pc`.
#[inline(always)]
fn ext_at<L: Lang>(p: &Proto<L>, pc: usize) -> Insn {
    let word = p.code[pc];
    // A newly installed breakpoint keeps the original opcode and length
    // in debug metadata. Native frames go on with the original code.
    if word as u8 == crate::bytecode::debug::BREAK {
        return super::insn_at(p, pc);
    }
    let len = L::ext_len(word as u8, word).max(1);
    Insn {
        word,
        aux: if len > 1 { p.code[pc + 1] } else { 0 },
        aux2: if len > 2 { p.code[pc + 2] } else { 0 },
        len: len as u8,
    }
}

/// A non-branching extension uses the usual next, throw and retry statuses.
/// Branching extensions additionally use 3 for their one declared branch.
pub(super) unsafe extern "C" fn h_ext<L: Lang>(f: *mut Frame<L>, pc: u32) -> u32 {
    let p = proto(f);
    let pc = pc as usize;
    let insn = ext_at(p, pc);
    let ctx = &*(*f).interp;
    if L::EXT_FAST && (*ctx.lang).ext_fast_state(ctx.th as usize, &insn, (*f).slots) {
        return STATUS_OK;
    }
    run_ext(f, p, pc, insn)
}

unsafe fn run_ext<L: Lang>(f: *mut Frame<L>, p: &Proto<L>, pc: usize, insn: Insn) -> u32 {
    let (lang, th) = parts(f);
    let r = match one_ext(lang, th, p, pc, insn) {
        Ok(Ran::On) => STATUS_OK,
        Ok(Ran::Held) => 3,
        Ok(Ran::Again) => STATUS_DEOPT,
        Err(e) => return fail(f, th, e),
    };
    refresh(f, th);
    r
}

unsafe fn one_ext<L: Lang>(lang: &mut L, th: &mut Thread<L>, p: &Proto<L>, pc: usize, insn: Insn) -> Result<Ran, L::Value> {
    let (base, _) = window(th);
    let fr = th.frames.last_mut().unwrap_unchecked();
    fr.pc = (pc + insn.len as usize) as u32;
    let cl: &Closure<L> = &*fr.closure;
    step::frame_entry(th);
    let cx = ExtCtx {
        proto: p,
        closure: cl,
        base,
        pc,
        insn,
    };
    let mark = super::hint::mark(th);
    let flow = lang.ext(th, cx);
    super::hint::unmark(th, mark);
    let branch = || match L::jit_ext(&insn) {
        super::ExtJit::Call { branch, .. } => branch,
        super::ExtJit::LeafBranch { branch, .. } => Some(branch),
        _ => None,
    };
    match flow? {
        ExtFlow::Next => Ok(Ran::On),
        ExtFlow::Jump(t) if t == pc && th.yield_pending() && branch().is_none() => Ok(Ran::Again),
        ExtFlow::Jump(t) if Some(t) == branch() => Ok(Ran::Held),
        _ => Err(lang.vm_error(VmError::BadOp(insn.opcode()))),
    }
}

/// `helper(frame, x) -> status`.
pub(super) type H1<L> = unsafe extern "C" fn(*mut Frame<L>, u32) -> u32;
/// `helper(frame, x, y) -> status`.
pub(super) type H2<L> = unsafe extern "C" fn(*mut Frame<L>, u32, u32) -> u32;
/// `h_ext_run`.
pub(super) type HExtRun<L> = unsafe extern "C" fn(*mut Frame<L>, u32, u32) -> u64;
/// `h_drop_mask` and `h_release_mask`.
pub(super) type HDropMask<L> = unsafe extern "C" fn(*mut <L as Lang>::Value, u32, u64);

/// Drop the value whose two words native code moved out of memory it overwrote.
pub(super) unsafe extern "C" fn h_drop_words<L: Lang>(w0: u64, w1: u64) {
    if let Some((s, rc)) = L::JIT.and_then(|s| Some((s, s.rc?))) {
        let words = [w0, w1];
        let v = words.as_ptr().cast::<u8>();
        let t = *v.add(VALUE_LAYOUT.tag_offset) & 63;
        if s.trivial >> t & 1 != 0 || (rc.tags >> t & 1 != 0 && release_shared(v, rc)) {
            return;
        }
    }
    drop(std::mem::transmute_copy::<[u64; 2], L::Value>(&[w0, w1]));
}

/// `h_drop_words`.
pub(super) type HDropWords = unsafe extern "C" fn(u64, u64);

/// `h_enter`.
pub(super) type HBind<L> = unsafe extern "C" fn(*mut Frame<L>, *mut super::CallCell<L>, u32, u32) -> *const u8;
pub(super) type HBindAt<L> =
    unsafe extern "C" fn(*mut Frame<L>, *mut super::CallCell<L>, *const <L as Lang>::Value, *const Proto<L>, u32) -> *const u8;
pub(super) type HEnter<L> = unsafe extern "C" fn(*mut Frame<L>, *mut Frame<L>, u32) -> u32;

