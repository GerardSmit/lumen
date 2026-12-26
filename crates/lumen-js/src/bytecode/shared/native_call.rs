//! The common way into and out of a JavaScript frame, for the interpreter and for native code, and
//! the binding of native call sites.

use super::*;
use translate::{FN_ARROW, FN_CLASS, FN_DERIVED, FN_KNOWN, FN_PLAIN, FN_STRICT, FN_SUSPENDS};

/// Site-word flags of [`bind_site`] (the high half of word 2; the low half is the caller's
/// site).
const SITE_FAST: u64 = 1 << 32;
const SITE_STRICT: u64 = 1 << 33;
const SITE_ARROW: u64 = 1 << 34;
/// An ordinary call (not a construct) of a callee whose entry builds nothing but lists of its
/// arguments: its body may run in place of the call (`FrameLeaves::inline`).
pub(super) const SITE_INLINE: u64 = 1 << 35;
/// The site is a `new`: only there can a `[[Construct]]` be pending.
const SITE_NEW: u64 = 1 << 36;
/// The callee reads `this`.
const SITE_THIS: u64 = 1 << 37;
/// The callee is a class constructor, which only a `[[Construct]]` may enter.
const SITE_CLASS: u64 = 1 << 38;
/// A construct of a callee whose entry builds nothing but the instance and lists of its arguments: its
/// body may run in place (`FrameLeaves::fills`).
pub(super) const SITE_FILLS: u64 = 1 << 39;
/// Where a `SITE_FAST` word holds the callee's parameter and slot counts (each below
/// `1 << SITE_COUNT_BITS`).
const SITE_PARAMS_SHIFT: u32 = 40;
const SITE_SLOTS_SHIFT: u32 = 52;
const SITE_COUNT_BITS: u32 = 12;

/// The entry leaf uses the two counts it already has. Either there are no hidden slots or
/// the sole one, immediately after the positional parameters, is the rest array.
#[inline]
fn quick_parameters(chunk: &Chunk) -> bool {
    chunk.arguments_slot.is_none() && match chunk.rest_slot {
        None => chunk.n_slots == chunk.n_params,
        Some(s) => s as usize == chunk.n_params && chunk.n_slots == chunk.n_params + 1,
    }
}

/// `Lang::jit_bind`: what [`enter_fast`] needs for calls of function `callee` from the `Call`
/// at `pc` of `caller`: `[environment, function, site | flags, chunk]`. Without `SITE_FAST`
/// (for example a chunk whose entry builds `arguments`) the leaf declines every call.
pub(super) fn bind_site(i: &Interp, callee: &Value, caller: &lumen_vm::bytecode::Proto<JsLang>, pc: usize) -> [u64; 4] {
    use crate::interpreter::frames::{NO_SITE, SITE_PC};
    let Value::Obj(o) = callee else { return [0; 4] };
    let fn_ptr = crate::value::Gc::as_ptr(o) as usize;
    let b = o.borrow();
    let crate::value::Callable::User(u) = &b.call else { return [0; 4] };
    let Some(Some(chunk)) = u.func.code.get() else { return [0; 4] };
    // Native code enters the closure that `JIT_RESOLVE` gave it for this function.
    if u.func.is_generator
        || u.func.is_async
        || u.body.as_ref().is_some_and(|b| b.proto.data.fn_flags.get() & FN_SUSPENDS != 0)
    {
        return [0; 4];
    }
    // A native-to-native first call can precede enter_direct. Establish
    // the same binding facts before considering a frame-free self call.
    if caller.data.fn_flags.get() == 0 && std::ptr::eq(caller.data.chunk(), &**chunk) {
        caller.data.fn_flags.set(fn_flags_of(u, chunk));
    }
    let site = caller.data.call_site(pc).map_or(NO_SITE, |p| SITE_PC | p as u32);
    let in_place = !crate::bytecode::reflect::records(&u.func);
    let simple = in_place
        && quick_parameters(chunk)
        && chunk.n_params < (1 << SITE_COUNT_BITS)
        && chunk.n_slots < (1 << SITE_COUNT_BITS);
    let mut w = site as u64;
    if simple {
        w |= SITE_FAST | (chunk.n_params as u64) << SITE_PARAMS_SHIFT | (chunk.n_slots as u64) << SITE_SLOTS_SHIFT;
    }
    let plain_call = plain_call(caller, pc);
    if !plain_call {
        w |= SITE_NEW;
    }
    if chunk.uses_this() {
        w |= SITE_THIS;
    }
    let class = i.class_info.get(&fn_ptr);
    if class.is_some() {
        w |= SITE_CLASS;
    }
    if in_place && plain_call && class.is_none() {
        w |= SITE_INLINE;
    }
    if in_place && !plain_call && class.is_none_or(crate::bytecode::is_bare) {
        w |= SITE_FILLS;
    }
    if u.func.is_strict {
        w |= SITE_STRICT;
    }
    if u.func.is_arrow {
        w |= SITE_ARROW;
    }
    [Rc::as_ptr(&u.env) as u64, fn_ptr as u64, w, Rc::as_ptr(chunk) as u64]
}

/// Whether the instruction at `pc` of `caller` is an ordinary call, not a `new`.
pub(super) fn plain_call(caller: &lumen_vm::bytecode::Proto<JsLang>, pc: usize) -> bool {
    match caller.data.call_site(pc) {
        Some(p) => !matches!(caller.data.chunk().ops[p], crate::bytecode::Op::New(_)),
        // Reading a field calls its getter, writing one its setter.
        None => {
            use lumen_vm::bytecode::Op;
            matches!(caller.insn(pc).and_then(|i| i.op()), Some(Op::GetField | Op::SetField))
        }
    }
}

/// `LateFrames::plain`: a function whose entry builds nothing but lists of its arguments.
pub(super) fn plain_callee(callee: &lumen_vm::bytecode::Proto<JsLang>) -> bool {
    let written = callee.data.ir.as_ref().is_some_and(|f| f.later.is_none() && !crate::bytecode::reflect::records(&f.func));
    written && callee.data.fn_flags.get() & (FN_SUSPENDS | FN_DERIVED | FN_CLASS) == 0
}

/// `LateFrames::callee`.
pub(super) fn late_callee(callee: &lumen_vm::bytecode::Proto<JsLang>) -> Option<bool> {
    plain_callee(callee).then(|| callee.data.chunk().uses_this())
}

/// `LateFrames::enter`: what [`enter`] does of a call but for its registers and the count of calls.
///
/// # Safety
/// `callee` is the function of the innermost frame, whose code is `p`, called at `pc` of `caller`.
pub(super) unsafe fn enter_late(
    l: &mut JsLang,
    callee: &Value,
    p: &lumen_vm::bytecode::Proto<JsLang>,
    caller: &lumen_vm::bytecode::Proto<JsLang>,
    pc: usize,
) {
    use crate::interpreter::frames::{NO_SITE, SITE_PC};
    let Value::Obj(o) = callee else { unreachable!("a function was called") };
    let b = o.borrow();
    let crate::value::Callable::User(u) = &b.call else { unreachable!("a direct callee is a compiled function") };
    let (flags, chunk) = (p.data.fn_flags.get(), p.data.chunk());
    let call = Entry {
        env: Rc::as_ptr(&u.env),
        chunk,
        fn_ptr: crate::value::Gc::as_ptr(o) as usize,
        site: caller.data.call_site(pc).map_or(NO_SITE, |p| SITE_PC | p as u32),
        np: chunk.n_params,
        ns: chunk.n_slots,
        strict: flags & FN_STRICT != 0,
        arrow: flags & FN_ARROW != 0,
        this: chunk.uses_this(),
        construct: false,
    };
    record(&mut l.0, &call, callee);
}

/// Move `words` ([`bind_site`]) on to another function of the same code.
#[inline]
pub(super) fn rebind_site(callee: &Value, words: &mut [u64; 4]) {
    let Value::Obj(o) = callee else { return };
    if let crate::value::Callable::User(u) = &o.borrow().call {
        words[0] = Rc::as_ptr(&u.env) as u64;
        words[1] = crate::value::Gc::as_ptr(o) as u64;
    }
}

/// What [`enter`] needs to know of a call.
struct Entry {
    /// The callee's environment, which the function object in the callee slot owns for the whole call.
    env: *const std::cell::RefCell<crate::interpreter::Scope>,
    chunk: *const Chunk,
    fn_ptr: usize,
    site: u32,
    /// The callee's parameters and slots.
    np: usize,
    ns: usize,
    strict: bool,
    arrow: bool,
    /// The callee reads `this`.
    this: bool,
    construct: bool,
}

/// [`enter_direct`] of a function with [`quick_parameters`], when
/// nothing unusual is due (the depth limit, a collector poll, a call trace); it declines otherwise,
/// having changed nothing. `FILL`: the caller has not filled in missing parameters yet.
///
/// # Safety
/// `regs` is the callee frame's register 0 with the function value one register below and the
/// receiver two.
#[inline(always)]
unsafe fn enter<const FILL: bool>(i: &mut Interp, call: Entry, regs: *mut Value, nargs: usize) -> bool {
    let Entry { chunk, np, ns, strict, this, construct, .. } = call;
    #[cfg(feature = "profiler")]
    if i.call_trace.is_some() {
        return false;
    }
    let tick = i.gc_tick.wrapping_add(1);
    if i.depth + 1 >= i.depth_limit || i.depth >= i.max_depth || tick & crate::interpreter::GC_CALL_POLL_MASK == 0 || i.terminating {
        return false;
    }
    i.gc_tick = tick;
    record(i, &call, &*regs.sub(1));
    let this_in = std::mem::take(&mut *regs.sub(2));
    if construct {
        // The instance stays below the callee for the return.
        put(regs.sub(2), this_in.clone());
    }
    let this_val = if !this {
        discard(this_in);
        Value::Undefined
    } else if strict || construct || matches!(this_in, Value::Obj(_)) {
        this_in
    } else {
        i.bind_compiled_this_flags(false, &*chunk, this_in, false)
    };
    if FILL {
        for k in nargs..np {
            put(regs.add(k), Value::Undefined);
        }
    }
    if ns == np {
        for k in np.min(nargs)..nargs {
            put(regs.add(k), Value::Undefined);
        }
    } else {
        // The frame holds the arguments and all parameter slots, including the rest slot.
        move_rest(i, std::slice::from_raw_parts_mut(regs, ns.max(nargs)), nargs, np, np);
    }
    put(regs.add(ns), this_val);
    true
}

/// What the interpreter keeps of `call`, one of the function `callee`.
///
/// # Safety
/// The callee slot of the frame owns `callee` for the whole call.
#[inline(always)]
unsafe fn record(i: &mut Interp, call: &Entry, callee: &Value) {
    let &Entry { env, chunk, fn_ptr, site, strict, arrow, construct, .. } = call;
    i.depth += 1;
    let saved_ctor;
    let mut saved_nt = None;
    if construct {
        i.vm_shared.construct_next = false;
        saved_ctor = i.constructing;
        let target = i.takes_target(callee);
        saved_nt = Some(std::mem::replace(&mut i.new_target, target));
    } else {
        saved_ctor = std::mem::replace(&mut i.constructing, false);
        if !arrow && !matches!(i.new_target, Value::Undefined) {
            saved_nt = Some(std::mem::replace(&mut i.new_target, Value::Undefined));
        }
    }
    i.fn_frames.push(crate::interpreter::FnFrame { fn_ptr, coro: i.cur_coro, caller_site: site, strict, construct, extra: None });
    i.cur_site = crate::interpreter::frames::NO_SITE;
    let bits = F_DIRECT
        | bit(construct, F_CONSTRUCT)
        | bit(saved_ctor, F_CTOR)
        | bit(i.strict, F_STRICT)
        | bit(i.tco_ok, F_TCO)
        | bit(i.in_field_init_code, F_FIELD_INIT)
        | bit(i.in_async_gen_body, F_AGB);
    i.strict = strict;
    i.tco_ok = strict && !construct;
    if !arrow {
        i.in_field_init_code = false;
        i.in_async_gen_body = false;
    }
    // SAFETY: see [`Entry::env`]; the frame borrows it (no `F_OWNED`).
    let env = std::mem::ManuallyDrop::new(Env::from_raw(env));
    i.vm_shared.push_frame(Frame { chunk, env, bits, saved_nt });
}

/// [`enter`] for a call of `callee`, a function whose code is `data`: `caller` is the code that calls it
/// and where, none for native code (whose site the interpreter holds).
///
/// # Safety
/// As for [`enter`].
#[inline(always)]
pub(super) unsafe fn enter_quick(
    i: &mut Interp,
    data: &Data,
    callee: &Value,
    regs: *mut Value,
    nargs: usize,
    caller: Option<(&Data, usize)>,
) -> bool {
    use crate::interpreter::frames::{NO_SITE, SITE_PC};
    let (flags, construct) = (data.fn_flags.get(), i.vm_shared.construct_next);
    if flags & FN_CLASS != 0 && !construct {
        return false;
    }
    if flags & FN_PLAIN == 0 && (flags & (FN_KNOWN | FN_SUSPENDS) != FN_KNOWN || !quick_parameters(data.chunk())) {
        return false;
    }
    let Value::Obj(o) = callee else { return false };
    let Ok(b) = o.try_borrow_unguarded() else { return false };
    let crate::value::Callable::User(u) = &b.call else { return false };
    let fn_ptr = crate::value::Gc::as_ptr(o) as usize;
    // Only the code of Lumen IR is marked as that of a class constructor.
    if u.body.is_none() && !construct && i.class_info.contains_key(&fn_ptr) {
        return false;
    }
    if crate::bytecode::reflect::records(&u.func) {
        return false;
    }
    let call = Entry {
        env: Rc::as_ptr(&u.env),
        chunk: data.chunk,
        fn_ptr,
        site: match caller {
            Some((code, pc)) => code.call_site(pc).map_or(NO_SITE, |p| SITE_PC | p as u32),
            None => i.cur_site,
        },
        np: data.params as usize,
        ns: data.slots as usize,
        strict: flags & FN_STRICT != 0,
        arrow: flags & FN_ARROW != 0,
        this: data.this,
        construct,
    };
    enter::<false>(i, call, regs, nargs)
}

/// `FrameLeaves::enter`: [`enter`] for a function bound by [`bind_site`].
///
/// # Safety
/// `lang` is the running interpreter, `words` a bound site's words, `regs` as for [`enter`].
pub(super) unsafe extern "C" fn enter_fast(lang: *mut u8, words: *const u64, regs: *mut u8, nargs: u32) -> u32 {
    let i = &mut *(lang as *mut Interp);
    let [env, fn_ptr, w, chunk] = *(words as *const [u64; 4]);
    let construct = w & SITE_NEW != 0 && i.vm_shared.construct_next;
    if w & SITE_FAST == 0 || (w & SITE_CLASS != 0 && !construct) {
        return 1;
    }
    let count = (1usize << SITE_COUNT_BITS) - 1;
    let (nargs, regs) = (nargs as usize, regs as *mut Value);
    let call = Entry {
        env: env as *const _,
        chunk: chunk as *const Chunk,
        fn_ptr: fn_ptr as usize,
        site: w as u32,
        np: (w >> SITE_PARAMS_SHIFT) as usize & count,
        ns: (w >> SITE_SLOTS_SHIFT) as usize & count,
        strict: w & SITE_STRICT != 0,
        arrow: w & SITE_ARROW != 0,
        this: w & SITE_THIS != 0,
        construct,
    };
    u32::from(!enter::<true>(i, call, regs, nargs))
}

/// `FrameLeaves::leave`: [`leave_quick`].
///
/// # Safety
/// `lang` is the running interpreter, the rest as for [`leave_quick`].
pub(super) unsafe extern "C" fn leave_fast(lang: *mut u8, regs: *mut u8, ret: *mut u8) -> u32 {
    !leave_quick(&mut *(lang as *mut Interp), regs as *mut Value, ret as *mut Value) as u32
}

/// [`leave_direct`] for a returning frame (a construct only when its result is in a register).
///
/// # Safety
/// The innermost shared-loop frame returns; `regs` is that frame's register 0 and `ret` its result
/// register or null.
#[inline(always)]
pub(super) unsafe fn leave_quick(i: &mut Interp, regs: *mut Value, ret: *mut Value) -> bool {
    #[cfg(feature = "profiler")]
    if i.call_trace.is_some() {
        return false;
    }
    let construct = match i.vm_shared.frames.last() {
        Some(f) if f.bits & F_DIRECT == 0 => return true,
        Some(f) => f.bits & F_CONSTRUCT != 0,
        None => return false,
    };
    if construct {
        if ret.is_null() {
            return false;
        }
        let inst = std::mem::take(&mut *regs.sub(2));
        if let (Value::Obj(ctor), Value::Obj(o)) = (&*regs.sub(1), &inst) {
            i.observe_construct_capacity(ctor, o);
        }
        if !matches!(*ret, Value::Obj(_)) {
            put(ret, inst);
        }
    }
    let (bits, _, nt) = i.vm_shared.pop_direct().expect("a direct frame");
    leave_state(i, bits, nt);
    true
}
