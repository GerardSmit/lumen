//! Binding and frame transitions for native-to-native JavaScript calls.

use super::*;

/// Site-word flags of [`bind_site`] (the high half of word 2; the low half is the caller's
/// site).
const SITE_FAST: u64 = 1 << 32;
const SITE_STRICT: u64 = 1 << 33;
const SITE_ARROW: u64 = 1 << 34;
/// An ordinary call (not a construct) of a callee whose entry builds nothing: its body may run
/// in place of the call (`FrameLeaves::inline`).
pub(super) const SITE_INLINE: u64 = 1 << 35;
/// The site is a `new`: only there can a `[[Construct]]` be pending.
const SITE_NEW: u64 = 1 << 36;
/// The callee reads `this`.
const SITE_THIS: u64 = 1 << 37;
/// The callee's `arguments` / rest parameter is virtual (`Chunk::virt_base`).
const SITE_VIRT: u64 = 1 << 38;
/// Where a `SITE_FAST` word holds the callee's parameter and slot counts (each below
/// `1 << SITE_COUNT_BITS`).
const SITE_PARAMS_SHIFT: u32 = 40;
const SITE_SLOTS_SHIFT: u32 = 52;
const SITE_COUNT_BITS: u32 = 12;

/// `Lang::jit_bind`: what [`enter_fast`] needs for calls of function `callee` from the `Call`
/// at `pc` of `caller`: `[environment, function, site | flags, chunk]`. Without `SITE_FAST`
/// (a class constructor, or a chunk whose entry builds an activation, `arguments`, a rest
/// array or resets slots) the leaf declines every call.
pub(super) fn bind_site(i: &Interp, callee: &Value, caller: &lumen_vm::bytecode::Proto<JsLang>, pc: usize) -> [u64; 4] {
    use crate::interpreter::frames::{NO_SITE, SITE_PC};
    let Value::Obj(o) = callee else { return [0; 4] };
    let fn_ptr = crate::value::Gc::as_ptr(o) as usize;
    let b = o.borrow();
    let crate::value::Callable::User(u) = &b.call else { return [0; 4] };
    let Some(Some(chunk)) = u.func.code.get() else { return [0; 4] };
    // A native-to-native first call can precede enter_direct. Establish
    // the same binding facts before considering a frame-free self call.
    if caller.data.fn_flags.get() == 0 && std::ptr::eq(caller.data.chunk(), &**chunk) {
        caller.data.fn_flags.set(fn_flags_of(u, chunk));
    }
    let site = caller.data.call_site(pc).map_or(NO_SITE, |p| SITE_PC | p as u32);
    let simple = chunk.activation_layout.is_none()
        && (chunk.virt_base.is_some() || (chunk.arguments_slot.is_none() && chunk.rest_slot.is_none()))
        && chunk.var_force_resets.is_empty()
        && !i.class_info.contains_key(&fn_ptr)
        && chunk.n_params < (1 << SITE_COUNT_BITS)
        && chunk.n_slots < (1 << SITE_COUNT_BITS);
    let mut w = site as u64;
    if simple {
        w |= SITE_FAST | (chunk.n_params as u64) << SITE_PARAMS_SHIFT | (chunk.n_slots as u64) << SITE_SLOTS_SHIFT;
    }
    let plain_call = caller.data.call_site(pc).is_some_and(|p| !matches!(caller.data.chunk().ops[p], crate::bytecode::Op::New(_)));
    if !plain_call {
        w |= SITE_NEW;
    }
    if chunk.uses_this() {
        w |= SITE_THIS;
    }
    if chunk.virt_base.is_some() {
        w |= SITE_VIRT;
    }
    if simple && plain_call && chunk.virt_base.is_none() {
        w |= SITE_INLINE;
    }
    if u.func.is_strict {
        w |= SITE_STRICT;
    }
    if u.func.is_arrow {
        w |= SITE_ARROW;
    }
    [Rc::as_ptr(&u.env) as u64, fn_ptr as u64, w, Rc::as_ptr(chunk) as u64]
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

/// `FrameLeaves::enter`: [`enter_direct`] for an ordinary call of a function bound by
/// [`bind_site`], when nothing unusual is due (a construct, the depth limit, a collector
/// poll, a call trace); it declines otherwise, having changed nothing.
///
/// # Safety
/// `lang` is the running interpreter, `words` a bound site's words, `regs` the callee
/// frame's register 0 with the function value one register below and the receiver two.
pub(super) unsafe extern "C" fn enter_fast(lang: *mut u8, words: *const u64, regs: *mut u8, nargs: u32) -> u32 {
    use crate::interpreter::frames::NO_SITE;
    let i = &mut *(lang as *mut Interp);
    let [envp, fn_ptr, w, chunkp] = *(words as *const [u64; 4]);
    if w & SITE_FAST == 0 {
        return 1;
    }
    let chunk = chunkp as *const Chunk;
    let nargs = nargs as usize;
    let count = (1usize << SITE_COUNT_BITS) - 1;
    let (np, ns) = ((w >> SITE_PARAMS_SHIFT) as usize & count, (w >> SITE_SLOTS_SHIFT) as usize & count);
    // Virtual `arguments` / rest: the count when every argument is in its slot.
    if w & SITE_VIRT != 0 && nargs > np {
        return 1;
    }
    let construct = w & SITE_NEW != 0 && i.vm_shared.construct_next;
    #[cfg(feature = "profiler")]
    if i.call_trace.is_some() {
        return 1;
    }
    let tick = i.gc_tick.wrapping_add(1);
    if i.depth + 1 >= i.depth_limit || tick & crate::interpreter::GC_CALL_POLL_MASK == 0 || i.terminating {
        return 1;
    }
    i.gc_tick = tick;
    i.depth += 1;
    let (strict, arrow) = (w & SITE_STRICT != 0, w & SITE_ARROW != 0);
    let regs = regs as *mut Value;
    let saved_ctor;
    let mut saved_nt = None;
    if construct {
        i.vm_shared.construct_next = false;
        saved_ctor = i.constructing;
        saved_nt = Some(std::mem::replace(&mut i.new_target, (*regs.sub(1)).clone()));
        drop(std::mem::take(&mut i.pending_new_target));
    } else {
        saved_ctor = std::mem::replace(&mut i.constructing, false);
        if !arrow && !matches!(i.new_target, Value::Undefined) {
            saved_nt = Some(std::mem::replace(&mut i.new_target, Value::Undefined));
        }
    }
    i.fn_frames.push(crate::interpreter::FnFrame {
        fn_ptr: fn_ptr as usize,
        coro: i.cur_coro,
        caller_site: w as u32,
        strict,
        construct,
        extra: None,
    });
    i.cur_site = NO_SITE;
    let this_in = std::mem::take(&mut *regs.sub(2));
    let this_val = if w & SITE_THIS == 0 {
        discard(this_in);
        Value::Undefined
    } else if strict || construct || matches!(this_in, Value::Obj(_)) {
        this_in
    } else {
        i.bind_compiled_this_flags(false, &*chunk, this_in, false)
    };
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
    for k in np.min(nargs)..nargs.max(ns) {
        put(regs.add(k), Value::Undefined);
    }
    if w & SITE_VIRT != 0 {
        let chunk = &*chunk;
        let base = chunk.virt_base.expect("a virtual site");
        let s = chunk.arguments_slot.or(chunk.rest_slot).expect("virtual object slot");
        put(regs.add(s as usize), Value::Num(nargs.saturating_sub(base as usize) as f64));
    }
    put(regs.add(ns), this_val);
    // SAFETY: the function in the callee slot owns the environment for the whole call; the
    // frame borrows it (no `F_OWNED`).
    let env = std::mem::ManuallyDrop::new(Env::from_raw(envp as *const std::cell::RefCell<crate::interpreter::Scope>));
    i.vm_shared.push_frame(Frame { chunk, env, bits, saved_nt });
    0
}

/// `FrameLeaves::leave`: [`leave_direct`] for a returning frame (a construct only when its
/// result is in a register).
///
/// # Safety
/// `lang` is the running interpreter, whose innermost shared-loop frame returns; `regs` is
/// that frame's register 0 and `ret` its result register or null.
pub(super) unsafe extern "C" fn leave_fast(lang: *mut u8, regs: *mut u8, ret: *mut u8) -> u32 {
    let i = &mut *(lang as *mut Interp);
    #[cfg(feature = "profiler")]
    if i.call_trace.is_some() {
        return 1;
    }
    let (construct, chunk) = match i.vm_shared.frames.last() {
        Some(f) if f.bits & F_DIRECT == 0 => return 0,
        Some(f) => (f.bits & F_CONSTRUCT != 0, f.chunk),
        None => return 1,
    };
    if construct {
        if ret.is_null() {
            return 1;
        }
        let (regs, ret) = (regs as *mut Value, ret as *mut Value);
        let inst = &*regs.add((*chunk).n_slots);
        if let (Value::Obj(ctor), Value::Obj(o)) = (&*regs.sub(1), inst) {
            i.observe_construct_capacity(ctor, o);
        }
        if !matches!(*ret, Value::Obj(_)) {
            *ret = inst.clone();
        }
    }
    let (bits, _, nt) = i.vm_shared.pop_direct().expect("a direct frame");
    leave_state(i, bits, nt);
    0
}
