//! The fast ways of the core ops, threaded: each op is a function that ends in a jump to the next
//! one's, with the state of the running frame in argument registers all along. An op that cannot take
//! its fast way (a breakpoint, a slow path) returns its own address, and the dispatch loop runs it from
//! the start: until then it changed nothing. A call or a return goes on in the other frame, which
//! [`State::entered`] tells the dispatch loop.
//!
//! The common way of an op makes no calls, so that it needs no stack frame; what does is in a `#[cold]`
//! twin that is jumped to.
//!
//! The jumps are calls in tail position, which the compiler makes jumps of in every optimized build but
//! does not promise to. So a backward jump looks whether the stack grew, and builds that are not
//! optimized return to [`run`] after each op instead.

#[cfg(feature = "jit")]
use std::cell::Cell;

use super::super::insn::{a_of, b_of, c_of, d_of, e_of, op_of, Insn};
#[cfg(feature = "jit")]
use super::super::jit::Outcome;
#[cfg(feature = "jit")]
use super::super::jit::profile::{note_access, note_compared, note_elem, note_kind, note_plain, note_receiver, note_step, note_way};
use super::super::lang::Callee;
use super::super::op::{ArithOp, CmpOp, Op, CMP_NEGATE, EXT_BASE, NIL_NULL};
use super::super::operator::finishes;
use super::InPlace;
use super::super::thread::Thread;
use super::super::{step, Closure, Lang, Proto};
use crate::kind::Kinds;

type Ip = *const u32;
/// The convention with the most registers that a function need not save.
#[cfg(target_arch = "x86_64")]
type Handler<L> = unsafe extern "sysv64" fn(Ip, *mut <L as Lang>::Value, *const <L as Lang>::Value, *mut State<L>) -> Ip;
#[cfg(not(target_arch = "x86_64"))]
type Handler<L> = unsafe extern "C" fn(Ip, *mut <L as Lang>::Value, *const <L as Lang>::Value, *mut State<L>) -> Ip;

/// Whether ops are worth a function each: in the browser that is a call and a return more.
pub(super) const ON: bool = cfg!(not(target_family = "wasm"));
/// Whether an op jumps to the next one.
const CHAINED: bool = ON && cfg!(all(not(debug_assertions), any(target_arch = "x86_64", target_arch = "aarch64")));
/// The most stack a run of chained ops takes, if each of them has its return address left there.
const SLACK: usize = 4096;

/// What the ops need besides the instruction, the registers and the constants.
pub(super) struct State<L: Lang> {
    lang: *mut L,
    th: *mut Thread<L>,
    cl: *const Closure<L>,
    proto: *const Proto<L>,
    upvals: *const L::Value,
    /// Where the samples taken for native code would start, by the last word of an instruction, if the
    /// code started at address 0, plus one; 0 for none.
    samples: usize,
    eager: bool,
    feedback: bool,
    stack: usize,
    /// The number of frames at which the dispatch loop returns.
    stop: usize,
    /// The registers and the constants of the frame that a call or a return went on in, until the
    /// dispatch loop takes them.
    regs: *mut L::Value,
    consts: *const L::Value,
    entered: bool,
    /// How native code ended that a call ran, when it did not return to the caller.
    #[cfg(feature = "jit")]
    out: Option<Outcome<L::Value>>,
    /// What [`builtin`](super::builtin) said of the call to run next, which it did not do: that it is
    /// none of its own, or what that threw.
    tried: Option<Result<InPlace, L::Value>>,
    /// What an op threw that was run to its end.
    failed: Option<L::Value>,
}

impl<L: Lang> State<L> {
    pub fn new(eager: bool, feedback: bool, stop: usize) -> Self {
        use std::ptr::{null, null_mut};
        State {
            lang: null_mut(),
            th: null_mut(),
            cl: null(),
            proto: null(),
            upvals: null(),
            samples: 0,
            eager,
            feedback,
            stack: 0,
            stop,
            regs: null_mut(),
            consts: null(),
            entered: false,
            #[cfg(feature = "jit")]
            out: None,
            tried: None,
            failed: None,
        }
    }

    /// The innermost frame is now one of `cl`.
    #[inline(always)]
    pub fn enter(&mut self, cl: &Closure<L>) {
        if !ON {
            return;
        }
        self.cl = cl;
        self.proto = std::rc::Rc::as_ptr(&cl.proto);
        self.upvals = cl.upvals.as_ptr();
        #[cfg(feature = "jit")]
        if self.feedback {
            const { assert!(size_of::<super::super::jit::Sample>() == size_of::<u32>()) };
            self.samples = cl.proto.jit.samples().expose_provenance().wrapping_sub(cl.proto.code.as_ptr().addr()) + 1;
        }
    }

    /// The closure, registers and constants of the innermost frame, if it is another one than before.
    #[inline(always)]
    pub fn entered(&mut self) -> Option<(*const Closure<L>, *mut L::Value, *const L::Value)> {
        std::mem::take(&mut self.entered).then_some((self.cl, self.regs, self.consts))
    }

    /// What the op threw that the dispatch loop is at. Only with [`State::entered`].
    #[inline(always)]
    pub fn failed(&mut self) -> Option<L::Value> {
        self.failed.take()
    }

    /// The registers are at `regs` now, of the same frame.
    #[inline(always)]
    fn moved(&mut self, regs: *mut L::Value, consts: *const L::Value) {
        (self.regs, self.consts, self.entered) = (regs, consts, true);
    }

    /// The op at `ip` threw `e`, with the pc behind it saved.
    #[inline(always)]
    fn fail(&mut self, ip: Ip, regs: *mut L::Value, consts: *const L::Value, e: L::Value) -> Ip {
        self.moved(regs, consts);
        self.failed = Some(e);
        ip
    }

    /// How the native code ended that the call run last entered, unless it returned.
    #[cfg(feature = "jit")]
    #[inline(always)]
    pub fn outcome(&mut self) -> Option<Outcome<L::Value>> {
        self.out.take()
    }

    /// How the call that the dispatch loop is to run ended as a built-in, if it was tried as one.
    #[inline(always)]
    pub fn tried(&mut self) -> Option<Result<InPlace, L::Value>> {
        self.tried.take()
    }

    /// The sample of the instruction whose last word is before `next`.
    #[cfg(feature = "jit")]
    #[inline(always)]
    unsafe fn sample(&self, next: Ip) -> Option<&Cell<super::super::jit::Sample>> {
        let at = self.samples.wrapping_add(next.addr()).wrapping_sub(1 + size_of::<super::super::jit::Sample>());
        (self.samples != 0).then(|| &*std::ptr::with_exposed_provenance(at))
    }
}

/// Run ops from `ip` on until one needs the dispatch loop: its address.
///
/// # Safety
/// As for the dispatch loop, whose state these are.
#[inline(always)]
pub(super) unsafe fn run<L: Lang>(
    mut ip: Ip,
    mut regs: *mut L::Value,
    mut consts: *const L::Value,
    st: &mut State<L>,
    lang: *mut L,
    th: *mut Thread<L>,
) -> Ip {
    (st.lang, st.th) = (lang, th);
    if CHAINED {
        st.stack = stack_pointer();
    }
    loop {
        ip = Table::<L>::OPS[op_of(*ip) as usize](ip, regs, consts, st);
        if ip.addr() & 1 == 0 {
            return ip;
        }
        ip = ip.byte_sub(1);
        if st.entered {
            (regs, consts) = (st.regs, st.consts);
        }
    }
}

/// Go on at `ip`.
#[inline(always)]
unsafe fn next<L: Lang>(ip: Ip, regs: *mut L::Value, consts: *const L::Value, st: *mut State<L>) -> Ip {
    if CHAINED {
        Table::<L>::OPS[op_of(*ip) as usize](ip, regs, consts, st)
    } else {
        ip.byte_add(1)
    }
}

/// Do `f`, which captures nothing, in a frame of its own: a handler that has values with destructors in
/// its frame does not end in a tail call.
#[inline(never)]
unsafe fn apart<L: Lang, R: Copy>(
    ip: Ip,
    regs: *mut L::Value,
    consts: *const L::Value,
    st: *mut State<L>,
    f: impl Fn(Ip, *mut L::Value, *const L::Value, *mut State<L>, u32) -> R,
) -> R {
    f(ip, regs, consts, st, *ip)
}

#[inline(always)]
fn stack_pointer() -> usize {
    let sp: usize;
    // SAFETY: only reads the register.
    #[cfg(target_arch = "x86_64")]
    unsafe {
        std::arch::asm!("mov {}, rsp", out(reg) sp, options(nomem, nostack, preserves_flags))
    };
    #[cfg(target_arch = "aarch64")]
    unsafe {
        std::arch::asm!("mov {}, sp", out(reg) sp, options(nomem, nostack, preserves_flags))
    };
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    {
        sp = 0;
    }
    sp
}

/// `ops! { name(ip, regs, consts, st, w) { .. } }`: the function of an op at `ip`, whose first word is
/// `w`.
macro_rules! ops {
    ($($ops:tt)*) => {
        #[cfg(target_arch = "x86_64")]
        handlers! { "sysv64" $($ops)* }
        #[cfg(not(target_arch = "x86_64"))]
        handlers! { "C" $($ops)* }
    };
}
macro_rules! handlers {
    ($abi:literal $($ops:tt)*) => { handlers! { @ [$abi] $($ops)* } };
    (@ $abi:tt $($(#[$m:meta])* $name:ident $(<$(const $c:ident: $t:ty),*>)? ($ip:ident, $regs:ident, $consts:ident, $st:ident, $w:ident) $body:block)*) => {
        $( handler! { $abi [$(#[$m])*] $name [$($(const $c: $t),*)?] ($ip, $regs, $consts, $st, $w) $body } )*
    };
}
macro_rules! handler {
    ([$abi:literal] [$($m:tt)*] $name:ident [$(const $c:ident: $t:ty),*] ($ip:ident, $regs:ident, $consts:ident, $st:ident, $w:ident) $body:block) => {
        $($m)*
        unsafe extern $abi fn $name<L: Lang $(, const $c: $t)*>($ip: Ip, $regs: *mut L::Value, $consts: *const L::Value, $st: *mut State<L>) -> Ip {
            let $w = *$ip;
            $body
        }
    };
}

/// Go on at `ip` in the innermost frame, one of `cl`, whose registers are at `regs`.
#[inline(always)]
unsafe fn go<L: Lang>(cl: *const Closure<L>, ip: Ip, regs: *mut L::Value, st: *mut State<L>) -> Ip {
    let s = &mut *st;
    s.enter(&*cl);
    let consts = (*s.proto).consts.as_ptr();
    (s.regs, s.consts, s.entered) = (regs, consts, true);
    if CHAINED && s.stack.wrapping_sub(stack_pointer()) > SLACK {
        return ip.byte_add(1);
    }
    next(ip, regs, consts, st)
}

/// Go on in the innermost frame, whose call returned.
#[inline(always)]
unsafe fn go_back<L: Lang>(st: *mut State<L>) -> Ip {
    let th = &mut *(*st).th;
    let g = th.frames.last().unwrap_unchecked();
    let (cl, to) = (g.closure, th.stack.as_mut_ptr().add(g.base as usize));
    let p = &(*cl).proto;
    let back = p.code.as_ptr().add(g.pc as usize);
    #[cfg(feature = "jit")]
    if L::KIND_FEEDBACK && (*st).feedback {
        let call = *back.sub(1);
        if op_of(call) == Op::Call as u8 && c_of(call) == 2 {
            p.jit.note_kind::<L>(g.pc as usize - 1, &*to.add(a_of(call)));
        }
    }
    go(cl, back, to, st)
}

/// `*dst = *src` where that calls nothing: false, with nothing changed, elsewhere.
#[inline(always)]
unsafe fn quick_copy<L: Lang>(dst: *mut L::Value, src: *const L::Value) -> bool {
    if !L::loose(&*dst) || !L::share(&*src) {
        return false;
    }
    L::give_back(&*dst);
    crate::value::copy_words(src, dst);
    true
}

/// `*dst = v` for a [loose](Lang::loose) old value.
#[inline(always)]
unsafe fn quick_put<L: Lang>(dst: *mut L::Value, v: L::Value) {
    L::give_back(&*dst);
    dst.write(v);
}

/// The arguments that the call `w` of the function in `*slot` passes.
#[inline(always)]
unsafe fn passed<L: Lang>(th: &Thread<L>, slot: *mut L::Value, w: u32) -> usize {
    match b_of(w) {
        0 => th.top.saturating_sub(slot.offset_from(th.stack.as_ptr()) as usize + 1),
        b => b - 1,
    }
}

/// Whether nothing is due at a backward jump to `to`, which is counted then.
#[inline(always)]
unsafe fn quiet<L: Lang>(st: *mut State<L>, to: Ip) -> bool {
    let s = &*st;
    let header = || to.offset_from((*s.proto).code.as_ptr()) as usize;
    (*s.th).attention.get() == 0 && (*s.proto).tier.backedge_quiet(s.eager, header)
}

/// The index of a numeric `for`. (Not a value: one that needs dropping keeps a handler from ending in a
/// tail call.)
#[derive(Clone, Copy)]
enum Index {
    Int(i64),
    Num(f64),
}

/// The index of the numeric `for` at `(limit, step, index)`, or the next one, and whether the loop runs
/// with it. `None` when they are not all numbers.
#[inline(always)]
unsafe fn for_n<L: Lang>(at: *const L::Value, step: bool) -> Option<(Index, bool)> {
    if L::HAS_INT {
        if let (Some(lim), Some(by), Some(i)) = (L::int(&*at), L::int(&*at.add(1)), L::int(&*at.add(2))) {
            let i = if step { i.checked_add(by) } else { Some(i) };
            return Some(i.map_or((Index::Int(0), false), |i| (Index::Int(i), if by > 0 { i <= lim } else { i >= lim })));
        }
    }
    let (lim, by, i) = step::for_nums::<L>(std::slice::from_raw_parts(at, 3))?;
    let i = if step { i + by } else { i };
    Some((Index::Num(i), if by > 0.0 { i <= lim } else { i >= lim }))
}

/// Go on at `to`, a backward jump away.
#[inline(always)]
unsafe fn turn<L: Lang>(to: Ip, regs: *mut L::Value, consts: *const L::Value, st: *mut State<L>) -> Ip {
    if CHAINED && (*st).stack.wrapping_sub(stack_pointer()) > SLACK {
        return to.byte_add(1);
    }
    next(to, regs, consts, st)
}

/// The key and the inline cache of an op with both, and where the next one starts.
#[inline(always)]
unsafe fn key_ic(ip: Ip, w: u32) -> (usize, usize, Ip) {
    let x = *ip.add(1);
    if c_of(w) == 0 {
        ((x & 0xffff) as usize, (x >> 16) as usize, ip.add(2))
    } else {
        (x as usize, *ip.add(2) as usize, ip.add(3))
    }
}

// Evaluate these conversions in const blocks in the handlers. Separate codegen
// units can otherwise leave a call and a second operator dispatch in each one.
const fn arith_op(op: u8) -> ArithOp {
    match op {
        0 => ArithOp::Add,
        1 => ArithOp::Sub,
        2 => ArithOp::Mul,
        3 => ArithOp::Div,
        4 => ArithOp::IDiv,
        5 => ArithOp::Mod,
        _ => ArithOp::Pow,
    }
}

const fn cmp_op(op: u8) -> CmpOp {
    match op {
        0 => CmpOp::Eq,
        1 => CmpOp::Ne,
        2 => CmpOp::Lt,
        3 => CmpOp::Le,
        4 => CmpOp::Gt,
        _ => CmpOp::Ge,
    }
}

/// Take a branch or not, from the instruction before `ip`.
#[inline(always)]
unsafe fn branch<L: Lang>(taken: bool, by: isize, ip: Ip, regs: *mut L::Value, consts: *const L::Value, st: *mut State<L>) -> Ip {
    if taken {
        #[cfg(feature = "jit")]
        if let Some(s) = (*st).sample(ip).filter(|_| L::BRANCH_FEEDBACK) {
            note_way::<8>(s);
        }
        next::<L>(ip.offset(by), regs, consts, st)
    } else {
        #[cfg(feature = "jit")]
        if let Some(s) = (*st).sample(ip).filter(|_| L::BRANCH_FEEDBACK) {
            note_way::<0>(s);
        }
        next::<L>(ip, regs, consts, st)
    }
}

/// The instruction before `ip` compares `x` and `y` for equality.
#[inline(always)]
unsafe fn compared<L: Lang>(st: *mut State<L>, ip: Ip, x: &L::Value, y: &L::Value) {
    #[cfg(feature = "jit")]
    if L::KIND_FEEDBACK {
        if let Some(s) = (*st).sample(ip) {
            note_compared::<L>(s, x, y);
        }
    }
    let _ = (st, ip, x, y);
}

/// What a read of an element or a field gave, for native code.
#[inline(always)]
unsafe fn note<L: Lang>(st: *mut State<L>, ip: Ip, v: &L::Value) {
    #[cfg(feature = "jit")]
    if L::KIND_FEEDBACK {
        if let Some(s) = (*st).sample(ip) {
            note_kind::<L>(s, v);
        }
    }
    let _ = (st, ip, v);
}

ops! {
    /// Left to the dispatch loop.
    other(ip, _regs, _consts, _st, _w) { ip }

    nop(ip, regs, consts, st, _w) { next(ip.add(1), regs, consts, st) }

    copy(ip, regs, consts, st, w) {
        if quick_copy::<L>(regs.add(a_of(w)), regs.add(b_of(w))) {
            return next(ip.add(1), regs, consts, st);
        }
        copy_held(ip, regs, consts, st)
    }
    #[cold]
    copy_held(ip, regs, consts, st, w) {
        step::copy_slot::<L>(regs.add(a_of(w)), regs.add(b_of(w)));
        next(ip.add(1), regs, consts, st)
    }

    load_k(ip, regs, consts, st, w) {
        if quick_copy::<L>(regs.add(a_of(w)), consts.add((w >> 16) as usize)) {
            return next(ip.add(1), regs, consts, st);
        }
        load_k_held(ip, regs, consts, st)
    }
    #[cold]
    load_k_held(ip, regs, consts, st, w) {
        step::copy_slot::<L>(regs.add(a_of(w)), consts.add((w >> 16) as usize));
        next(ip.add(1), regs, consts, st)
    }

    get_upval(ip, regs, consts, st, w) {
        if quick_copy::<L>(regs.add(a_of(w)), (*st).upvals.add(b_of(w))) {
            return next(ip.add(1), regs, consts, st);
        }
        get_upval_held(ip, regs, consts, st)
    }
    #[cold]
    get_upval_held(ip, regs, consts, st, w) {
        step::copy_slot::<L>(regs.add(a_of(w)), (*st).upvals.add(b_of(w)));
        next(ip.add(1), regs, consts, st)
    }
    running(ip, regs, consts, st, w) {
        let th = &*(*st).th;
        if quick_copy::<L>(regs.add(a_of(w)), th.stack.as_ptr().add(th.frames.last().unwrap_unchecked().func as usize)) {
            return next(ip.add(1), regs, consts, st);
        }
        ip
    }
    /// The content of the cell in an upvalue (`UP`) or a register.
    get_cell<const UP: bool>(ip, regs, consts, st, w) {
        let dst = regs.add(a_of(w));
        if L::loose(&*dst) {
            let cell = if UP { (*st).upvals.add(b_of(w)) } else { regs.add(b_of(w)).cast_const() };
            if let Some(v) = L::cell_quick(&*cell) {
                quick_put::<L>(dst, v);
                return next(ip.add(1), regs, consts, st);
            }
        }
        get_cell_rest::<L, UP>(ip, regs, consts, st)
    }
    #[cold]
    get_cell_rest<const UP: bool>(ip, regs, consts, st, w) {
        let cell = if UP { (*st).upvals.add(b_of(w)) } else { regs.add(b_of(w)).cast_const() };
        step::put::<L>(regs.add(a_of(w)), L::cell_get(&*cell));
        next(ip.add(1), regs, consts, st)
    }
    set_upval_cell(ip, regs, consts, st, _w) {
        apart(ip, regs, consts, st, |_, regs, _, st, w| {
            L::cell_set(&*(*st).upvals.add(b_of(w)), step::copy_val::<L>(&*regs.add(a_of(w))));
            true
        });
        next(ip.add(1), regs, consts, st)
    }
    set_cell(ip, regs, consts, st, _w) {
        apart(ip, regs, consts, st, |_, regs, _, _, w| {
            L::cell_set(&*regs.add(a_of(w)), step::copy_val::<L>(&*regs.add(b_of(w))));
            true
        });
        next(ip.add(1), regs, consts, st)
    }

    new_cell(ip, regs, consts, st, w) {
        let v = step::copy_val::<L>(&*regs.add(b_of(w)));
        step::put::<L>(regs.add(a_of(w)), (*(*st).lang).new_cell(v));
        next(ip.add(1), regs, consts, st)
    }
    new_closure(ip, regs, consts, st, w) {
        apart(ip, regs, consts, st, |ip, regs, _, st, w| {
            let s = &*st;
            let child = (&*s.proto).protos.get_unchecked((w >> 16) as usize);
            let v = step::new_closure(&mut *s.lang, regs, &*s.cl, child, ip.add(1));
            step::put::<L>(regs.add(a_of(w)), v);
            (*s.lang).gc_step();
            true
        });
        let (caps, child) = (ip.add(1), (&(*(*st).proto).protos).get_unchecked((w >> 16) as usize));
        next(caps.add(child.nupvals as usize), regs, consts, st)
    }

    load_k_far(ip, regs, consts, st, w) {
        step::copy_slot::<L>(regs.add(a_of(w)), consts.add(*ip.add(1) as usize));
        next(ip.add(2), regs, consts, st)
    }
    /// Between a register and one of a number that needs a word (`TO`: into that one).
    copy_far<const TO: bool>(ip, regs, consts, st, w) {
        let (near, far) = (regs.add(a_of(w)), regs.add(*ip.add(1) as usize));
        let (dst, src) = if TO { (far, near) } else { (near, far) };
        step::copy_slot::<L>(dst, src);
        next(ip.add(2), regs, consts, st)
    }

    load_int(ip, regs, consts, st, w) {
        let dst = regs.add(a_of(w));
        if L::trivial(&*dst) {
            dst.write(L::from_int(d_of(w) as i64));
            return next(ip.add(1), regs, consts, st);
        }
        load_int_held(ip, regs, consts, st)
    }
    #[cold]
    load_int_held(ip, regs, consts, st, w) {
        *regs.add(a_of(w)) = L::from_int(d_of(w) as i64);
        next(ip.add(1), regs, consts, st)
    }

    load_bool(ip, regs, consts, st, w) {
        step::put::<L>(regs.add(a_of(w)), L::from_bool(b_of(w) != 0));
        next(ip.add(1 + c_of(w)), regs, consts, st)
    }

    load_nil(ip, regs, consts, st, w) {
        let dst = regs.add(a_of(w));
        if b_of(w) == 0 && L::trivial(&*dst) {
            dst.write(Default::default());
            return next(ip.add(1), regs, consts, st);
        }
        load_nils(ip, regs, consts, st)
    }
    #[cold]
    load_nils(ip, regs, consts, st, w) {
        for i in a_of(w)..=a_of(w) + b_of(w) {
            step::put::<L>(regs.add(i), Default::default());
        }
        next(ip.add(1), regs, consts, st)
    }

    arith<const OP: u8, const K: bool>(ip, regs, consts, st, w) {
        let y = if K { consts.add(c_of(w)) } else { regs.add(c_of(w)).cast_const() };
        let dst = regs.add(a_of(w));
        if let (Some(p), Some(q), true) = (L::num(&*regs.add(b_of(w))), L::num(&*y), L::trivial(&*dst)) {
            if let Some(z) = L::arith_num(const { arith_op(OP) }, p, q) {
                dst.write(L::from_num(z));
                return next(ip.add(1), regs, consts, st);
            }
        }
        arith_rest::<L, OP, K>(ip, regs, consts, st)
    }
    #[cold]
    arith_rest<const OP: u8, const K: bool>(ip, regs, consts, st, w) {
        let y = if K { consts.add(c_of(w)) } else { regs.add(c_of(w)).cast_const() };
        let Some(v) = step::arith_fast::<L>(const { arith_op(OP) }, &*regs.add(b_of(w)), &*y) else { return ip };
        step::put::<L>(regs.add(a_of(w)), v);
        next(ip.add(1), regs, consts, st)
    }

    neg(ip, regs, consts, st, w) {
        let Some(n) = L::num(&*regs.add(b_of(w))) else { return ip };
        step::put::<L>(regs.add(a_of(w)), L::from_num(-n));
        next(ip.add(1), regs, consts, st)
    }
    not(ip, regs, consts, st, w) {
        let Some(t) = L::truthy(&*regs.add(b_of(w))) else { return ip };
        step::put::<L>(regs.add(a_of(w)), L::from_bool(!t));
        next(ip.add(1), regs, consts, st)
    }
    len(ip, regs, consts, st, w) {
        let Some(n) = (*(*st).lang).len_fast(&*regs.add(b_of(w))) else { return ip };
        step::put::<L>(regs.add(a_of(w)), n);
        next(ip.add(1), regs, consts, st)
    }
    concat(ip, regs, consts, st, _w) {
        let (to, now) = apart(ip, regs, consts, st, |ip, regs, consts, st, w| {
            let s = &mut *st;
            let (lang, th, mut now) = (&mut *s.lang, &mut *s.th, regs);
            let pc = ip.add(1).offset_from((*s.proto).code.as_ptr()) as usize;
            if let Err(e) = step::concat(lang, th, &mut now, a_of(w), b_of(w), c_of(w), || pc) {
                return (s.fail(ip, now, consts, e), std::ptr::null_mut());
            }
            lang.gc_step();
            if now != regs {
                s.moved(now, consts);
            }
            (ip.add(1), now)
        });
        if now.is_null() { to } else { next(to, now, consts, st) }
    }
    is_kind(ip, regs, consts, st, w) {
        let is = Kinds(*ip.add(1)).has((*(*st).lang).kind_of(&*regs.add(b_of(w))));
        step::put::<L>(regs.add(a_of(w)), L::from_bool(is != (c_of(w) != 0)));
        next(ip.add(2), regs, consts, st)
    }

    compare<const OP: u8>(ip, regs, consts, st, w) {
        let dst = regs.add(a_of(w));
        if OP < 2 {
            compared::<L>(st, ip.add(1), &*regs.add(b_of(w)), &*regs.add(c_of(w)));
        }
        if let (Some(p), Some(q), true) = (L::num(&*regs.add(b_of(w))), L::num(&*regs.add(c_of(w))), L::trivial(&*dst)) {
            dst.write(L::from_bool(const { cmp_op(OP) }.num(p, q)));
            return next(ip.add(1), regs, consts, st);
        }
        if OP < 2 && L::trivial(&*dst) {
            if let Some(same) = L::same_quick(&*regs.add(b_of(w)), &*regs.add(c_of(w))) {
                dst.write(L::from_bool(same != (OP == 1)));
                return next(ip.add(1), regs, consts, st);
            }
        }
        compare_rest::<L, OP>(ip, regs, consts, st)
    }
    #[cold]
    compare_rest<const OP: u8>(ip, regs, consts, st, w) {
        let Some(t) = step::cmp_fast::<L>(const { cmp_op(OP) }, &*regs.add(b_of(w)), &*regs.add(c_of(w))) else { return ip };
        step::put::<L>(regs.add(a_of(w)), L::from_bool(t));
        next(ip.add(1), regs, consts, st)
    }

    jump(ip, regs, consts, st, w) { next(ip.offset(1 + d_of(w)), regs, consts, st) }
    jump_far(ip, regs, consts, st, w) { next(ip.offset(1 + e_of(w)), regs, consts, st) }

    jump_if<const WANT: bool>(ip, regs, consts, st, w) {
        let Some(t) = L::truthy(&*regs.add(a_of(w))) else { return ip };
        branch(t == WANT, d_of(w), ip.add(1), regs, consts, st)
    }

    jump_if_nil(ip, regs, consts, st, w) {
        let (aux, v) = (*ip.add(1), &*regs.add(a_of(w)));
        let nil = L::is_nil(v) || (aux & NIL_NULL != 0 && L::is_null(v));
        branch(nil != (aux & CMP_NEGATE != 0), d_of(w), ip.add(2), regs, consts, st)
    }

    jump_cmp<const OP: u8>(ip, regs, consts, st, w) {
        let aux = *ip.add(1);
        if OP < 2 {
            compared::<L>(st, ip.add(2), &*regs.add(a_of(w)), &*regs.add((aux & 0xff) as usize));
        }
        if let (Some(p), Some(q)) = (L::num(&*regs.add(a_of(w))), L::num(&*regs.add((aux & 0xff) as usize))) {
            let t = const { cmp_op(OP) }.num(p, q);
            return branch(t != (aux & CMP_NEGATE != 0), d_of(w), ip.add(2), regs, consts, st);
        }
        if OP < 2 {
            if let Some(same) = L::same_quick(&*regs.add(a_of(w)), &*regs.add((aux & 0xff) as usize)) {
                return branch((same != (OP == 1)) != (aux & CMP_NEGATE != 0), d_of(w), ip.add(2), regs, consts, st);
            }
        }
        jump_cmp_rest::<L, OP>(ip, regs, consts, st)
    }
    #[cold]
    jump_cmp_rest<const OP: u8>(ip, regs, consts, st, w) {
        let aux = *ip.add(1);
        let Some(t) = step::cmp_fast::<L>(const { cmp_op(OP) }, &*regs.add(a_of(w)), &*regs.add((aux & 0xff) as usize)) else { return ip };
        branch(t != (aux & CMP_NEGATE != 0), d_of(w), ip.add(2), regs, consts, st)
    }

    jump_back(ip, regs, consts, st, w) {
        let to = ip.offset(1 + d_of(w));
        if quiet(st, to) { turn(to, regs, consts, st) } else { ip }
    }

    get_index(ip, regs, consts, st, w) {
        let dst = regs.add(a_of(w));
        if L::loose(&*dst) {
            if let Some(v) = (*(*st).lang).index_quick(&*regs.add(b_of(w)), &*regs.add(c_of(w))) {
                #[cfg(feature = "jit")]
                if let Some(s) = (*st).sample(ip.add(1)) {
                    note_plain::<L>(s, &v);
                }
                quick_put::<L>(dst, v);
                return next(ip.add(1), regs, consts, st);
            }
        }
        get_view(ip, regs, consts, st)
    }
    #[inline(never)]
    get_view(ip, regs, consts, st, w) {
        let dst = regs.add(a_of(w));
        if L::trivial(&*dst) {
            if let Some((v, kind)) = (*(*st).lang).view_quick(&*regs.add(b_of(w)), &*regs.add(c_of(w))) {
                #[cfg(feature = "jit")]
                if let Some(s) = (*st).sample(ip.add(1)).filter(|_| L::JIT_ELEM.is_some()) {
                    note_elem(s, super::super::jit::ElemClass::View(kind));
                }
                note(st, ip.add(1), &v);
                let _ = kind;
                dst.write(v);
                return next(ip.add(1), regs, consts, st);
            }
        }
        get_index_rest(ip, regs, consts, st)
    }
    #[inline(never)]
    get_index_rest(ip, regs, consts, st, _w) {
        let done = apart(ip, regs, consts, st, |ip, regs, _, st, w| {
            let (list, key) = (&*regs.add(b_of(w)), &*regs.add(c_of(w)));
            let lang = &mut *(*st).lang;
            let Some(v) = lang.get_index_fast(list, key) else { return false };
            #[cfg(feature = "jit")]
            if let Some(s) = (*st).sample(ip.add(1)) {
                note_access(s, lang, list, key);
            }
            note(st, ip.add(1), &v);
            step::put::<L>(regs.add(a_of(w)), v);
            true
        });
        if done { next(ip.add(1), regs, consts, st) } else { ip }
    }

    get_field(ip, regs, consts, st, w) {
        let (key, ic, to) = key_ic(ip, w);
        let dst = regs.add(a_of(w));
        if L::loose(&*dst) {
            let (of, name) = (&*regs.add(b_of(w)), &*consts.add(key));
            if let Some(v) = (*(*st).proto).known_ic(ic).and_then(|ic| L::field_quick(of, name, ic)) {
                note(st, to, &v);
                quick_put::<L>(dst, v);
                return next(to, regs, consts, st);
            }
        }
        get_field_rest(ip, regs, consts, st)
    }
    #[inline(never)]
    get_field_rest(ip, regs, consts, st, _w) {
        let to = apart(ip, regs, consts, st, |ip, regs, consts, st, w| {
            let (key, ic, to) = key_ic(ip, w);
            let of = &*regs.add(b_of(w));
            let lang = &mut *(*st).lang;
            let Some(v) = lang.get_field_fast(of, &*consts.add(key), (*(*st).proto).ic(ic)) else { return ip };
            #[cfg(feature = "jit")]
            if let Some(s) = (*st).sample(to) {
                note_receiver(s, &*lang, of);
            }
            note(st, to, &v);
            step::put::<L>(regs.add(a_of(w)), v);
            to
        });
        if to == ip { ip } else { next(to, regs, consts, st) }
    }

    set_field(ip, regs, consts, st, w) {
        let (key, ic, to) = key_ic(ip, w);
        let (of, name, v) = (&*regs.add(b_of(w)), &*consts.add(key), &*regs.add(a_of(w)));
        if (*(*st).proto).known_ic(ic).is_some_and(|ic| L::set_field_quick(of, name, v, ic)) {
            #[cfg(feature = "jit")]
            if L::JIT_FIELD.is_some() {
                note(st, to, v);
            }
            return next(to, regs, consts, st);
        }
        set_field_rest(ip, regs, consts, st)
    }
    #[inline(never)]
    set_field_rest(ip, regs, consts, st, w) {
        let (key, ic, to) = key_ic(ip, w);
        let (of, v) = (&*regs.add(b_of(w)), &*regs.add(a_of(w)));
        if !(*(*st).lang).set_field_fast(of, &*consts.add(key), v, (*(*st).proto).ic(ic)) {
            return ip;
        }
        #[cfg(feature = "jit")]
        if L::JIT_FIELD.is_some() {
            note(st, to, v);
        }
        next(to, regs, consts, st)
    }

    set_index(ip, regs, consts, st, w) {
        let (list, key, v) = (&*regs.add(b_of(w)), &*regs.add(c_of(w)), &*regs.add(a_of(w)));
        let lang = &mut *(*st).lang;
        if lang.set_index_quick(list, key, v) {
            #[cfg(feature = "jit")]
            if let Some(s) = (*st).sample(ip.add(1)).filter(|_| L::JIT_ELEM.is_some()) {
                note_elem(s, super::super::jit::ElemClass::Ordinary);
            }
            return next(ip.add(1), regs, consts, st);
        }
        set_index_rest(ip, regs, consts, st)
    }
    #[inline(never)]
    set_index_rest(ip, regs, consts, st, _w) {
        let done = apart(ip, regs, consts, st, |ip, regs, _, st, w| {
            let (list, key, v) = (&*regs.add(b_of(w)), &*regs.add(c_of(w)), &*regs.add(a_of(w)));
            let lang = &mut *(*st).lang;
            #[cfg(feature = "jit")]
            if let Some(s) = (*st).sample(ip.add(1)).filter(|_| L::JIT_ELEM.is_some()) {
                if L::num(key).is_some() && lang.jit_elem_grows(list, key) {
                    // (With a sample of its own.)
                    return false;
                }
                note_access(s, lang, list, key);
            }
            lang.set_index_fast(list, key, v)
        });
        if done { next(ip.add(1), regs, consts, st) } else { ip }
    }

    method(ip, regs, consts, st, w) {
        let done = apart(ip, regs, consts, st, |ip, regs, consts, st, w| {
            let (key, ic, _) = key_ic(ip, w);
            (*(*st).lang).method_into(regs.add(b_of(w)), &*consts.add(key), (*(*st).proto).ic(ic), regs.add(a_of(w)))
        });
        if done { next(key_ic(ip, w).2, regs, consts, st) } else { ip }
    }

    set_global(ip, regs, consts, st, w) {
        let (key, ic, to) = key_ic(ip, w);
        let (s, v) = (&*st, &*regs.add(a_of(w)));
        if !(*s.lang).set_global_fast_in(&*s.cl, &*consts.add(key), v, (*s.proto).ic(ic)) {
            return ip;
        }
        next(to, regs, consts, st)
    }
    get_global(ip, regs, consts, st, w) {
        let (key, ic, to) = key_ic(ip, w);
        let dst = regs.add(a_of(w));
        if L::loose(&*dst) {
            if let Some(v) = (*(*st).proto).known_ic(ic).and_then(|ic| L::global_quick(&*(*st).cl, &*consts.add(key), ic)) {
                quick_put::<L>(dst, v);
                return next(to, regs, consts, st);
            }
        }
        get_global_rest(ip, regs, consts, st)
    }
    #[inline(never)]
    get_global_rest(ip, regs, consts, st, w) {
        let (key, ic, to) = key_ic(ip, w);
        let Some(v) = (*(*st).lang).get_global_fast_in(&*(*st).cl, &*consts.add(key), (*(*st).proto).ic(ic)) else { return ip };
        step::put::<L>(regs.add(a_of(w)), v);
        next(to, regs, consts, st)
    }

    iter_next(ip, regs, consts, st, w) {
        let b = b_of(w);
        let Some(step) = (*(*st).lang).next_value_fast(&*regs.add(b), &mut *regs.add(b + 1)) else {
            if !L::asks(&*regs.add(b + 1)) {
                return ip;
            }
            #[cfg(feature = "jit")]
            if let Some(s) = (*st).sample(ip.add(1)) {
                note_step::<L>(s, &*regs.add(b), &*regs.add(b + 1));
            }
            step::put::<L>(regs.add(a_of(w)), L::Value::default());
            step::put::<L>(regs.add(c_of(w)), L::Value::default());
            return next(ip.add(1), regs, consts, st);
        };
        #[cfg(feature = "jit")]
        if let Some(s) = (*st).sample(ip.add(1)) {
            note_step::<L>(s, &*regs.add(b), &*regs.add(b + 1));
        }
        let has = step.is_some();
        step::put::<L>(regs.add(a_of(w)), step.unwrap_or_default());
        step::put::<L>(regs.add(c_of(w)), L::from_bool(has));
        next(ip.add(1), regs, consts, st)
    }

    for_gen_prep(ip, regs, consts, st, w) {
        let s = &mut *st;
        let (lang, th, mut now) = (&mut *s.lang, &mut *s.th, regs);
        let pc = ip.add(1).offset_from((*s.proto).code.as_ptr()) as usize;
        if let Err(e) = step::for_gen_prep(lang, th, &mut now, a_of(w), pc) {
            return s.fail(ip, now, consts, e);
        }
        if now != regs {
            s.moved(now, consts);
        }
        next(ip.offset(1 + d_of(w)), now, consts, st)
    }
    for_gen_call(ip, regs, consts, st, _w) {
        let done = apart(ip, regs, consts, st, |_, regs, _, st, w| {
            let r = regs.add(a_of(w));
            let more = (*(*st).lang).iter_quick(r, c_of(w));
            if more == Some(false) {
                step::put::<L>(r.add(3), Default::default());
            }
            more.is_some()
        });
        if done { next(ip.add(1), regs, consts, st) } else { ip }
    }
    for_n_prep(ip, regs, consts, st, w) {
        let Some((_, runs)) = for_n::<L>(regs.add(a_of(w)), false) else { return ip };
        next(if runs { ip.add(1) } else { ip.offset(1 + d_of(w)) }, regs, consts, st)
    }
    for_n_loop(ip, regs, consts, st, w) {
        let at = regs.add(a_of(w));
        let Some((i, true)) = for_n::<L>(at, true) else { return next(ip.add(1), regs, consts, st) };
        let to = ip.offset(1 + d_of(w));
        if !quiet(st, to) {
            return ip;
        }
        // The old index is a number.
        at.add(2).write(match i {
            Index::Int(i) => L::from_int(i),
            Index::Num(i) => L::from_num(i),
        });
        turn(to, regs, consts, st)
    }

    for_gen_loop(ip, regs, consts, st, w) {
        let r = regs.add(a_of(w));
        if L::is_nil(&*r.add(3)) {
            return next(ip.add(1), regs, consts, st);
        }
        let to = ip.offset(1 + d_of(w));
        if !quick_copy::<L>(r.add(2), r.add(3)) {
            return for_gen_turn(ip, regs, consts, st);
        }
        if quiet(st, to) { turn(to, regs, consts, st) } else { ip }
    }
    #[cold]
    for_gen_turn(ip, regs, consts, st, w) {
        let (r, to) = (regs.add(a_of(w)), ip.offset(1 + d_of(w)));
        step::copy_slot::<L>(r.add(2), r.add(3));
        if quiet(st, to) { turn(to, regs, consts, st) } else { ip }
    }

    varargs(ip, regs, consts, st, w) {
        if !step::varargs(&mut *(*st).th, regs, a_of(w), b_of(w)) {
            return ip;
        }
        next(ip.add(1), regs, consts, st)
    }

    call(ip, regs, consts, st, w) {
        let (s, slot, b) = (&mut *st, regs.add(a_of(w)), b_of(w));
        if b == 0 {
            return call_open(ip, regs, consts, st);
        }
        let nargs = b - 1;
        let c = match L::callee(&*slot) {
            Callee::Closure(c) => c,
            Callee::Shell => return ip,
            _ => return call_native(ip, regs, consts, st),
        };
        let (c, caller) = (c as *const Closure<L>, &*s.proto);
        let pc = ip.add(1).offset_from(caller.code.as_ptr()) as usize;
        #[cfg(feature = "jit")]
        {
            if L::CALL_FEEDBACK && s.feedback {
                caller.jit.note_callee::<L>(pc - 1, &(*c).proto);
            }
            if L::INLINE_CALLS {
                caller.note_call(pc - 1, (nargs != 0).then(|| &*slot.add(1)));
            }
        }
        let want = c_of(w) as i32 - 1;
        if !super::enter_quick::<L, false>(&mut *s.lang, &mut *s.th, c, slot, nargs, want, Some((caller, pc)), s.eager) {
            return call_code(ip, regs, consts, st);
        }
        let p = &(*c).proto;
        go(c, p.code.as_ptr(), slot.add(1), st)
    }
    /// A call with the arguments up to the top, or of a function that takes any number of them.
    #[inline(never)]
    call_open(ip, regs, consts, st, w) {
        let (s, slot) = (&mut *st, regs.add(a_of(w)));
        let c = match L::callee(&*slot) {
            Callee::Closure(c) => c as *const Closure<L>,
            Callee::Shell => return ip,
            _ => return call_native(ip, regs, consts, st),
        };
        let (caller, p) = (&*s.proto, &(*c).proto);
        let pc = ip.add(1).offset_from(caller.code.as_ptr()) as usize;
        let nargs = passed(&*s.th, slot, w);
        #[cfg(feature = "jit")]
        if b_of(w) == 0 {
            if L::CALL_FEEDBACK && s.feedback {
                caller.jit.note_callee::<L>(pc - 1, p);
            }
            if L::INLINE_CALLS {
                caller.note_call(pc - 1, (nargs != 0).then(|| &*slot.add(1)));
            }
        }
        let (want, at) = (c_of(w) as i32 - 1, Some((caller, pc)));
        if p.vararg {
            return match super::enter_varargs::<L, false>(&mut *s.lang, &mut *s.th, c, slot, nargs, want, at, s.eager) {
                true => go(c, p.code.as_ptr(), slot.add(1 + nargs), st),
                false => call_varargs(ip, regs, consts, st),
            };
        }
        if !super::enter_quick::<L, false>(&mut *s.lang, &mut *s.th, c, slot, nargs, want, at, s.eager) {
            return call_code(ip, regs, consts, st);
        }
        go(c, p.code.as_ptr(), slot.add(1), st)
    }
    /// A call of a function with variable arguments that has native code.
    #[inline(never)]
    call_varargs(ip, regs, _consts, st, w) {
        #[cfg(feature = "jit")]
        if L::JIT.is_some() {
            let (s, slot, want) = (&mut *st, regs.add(a_of(w)), c_of(w) as i32 - 1);
            let Callee::Closure(c) = L::callee(&*slot) else { return ip };
            let (c, caller) = (c as *const Closure<L>, &*s.proto);
            let pc = ip.add(1).offset_from(caller.code.as_ptr()) as usize;
            let nargs = passed(&*s.th, slot, w);
            // The dispatch loop goes on with what comes out: such a function never pops its own frame.
            if super::enter_varargs::<L, true>(&mut *s.lang, &mut *s.th, c, slot, nargs, want, Some((caller, pc)), s.eager) {
                s.out = Some(super::super::jit::run(&mut *s.lang, &mut *s.th, 0));
            }
        }
        let _ = (regs, st, w);
        ip
    }
    /// A call of a function that has native code.
    #[inline(never)]
    call_code(ip, regs, consts, st, w) {
        #[cfg(feature = "jit")]
        {
            let (s, slot, want) = (&mut *st, regs.add(a_of(w)), c_of(w) as i32 - 1);
            let Callee::Closure(c) = L::callee(&*slot) else { return ip };
            if c.proto.vararg {
                return if b_of(w) != 0 { call_open(ip, regs, consts, st) } else { ip };
            }
            let (c, caller) = (c as *const Closure<L>, &*s.proto);
            let pc = ip.add(1).offset_from(caller.code.as_ptr()) as usize;
            let nargs = passed(&*s.th, slot, w);
            match super::super::jit::call_given(&mut *s.lang, &mut *s.th, c, slot, nargs, want, (caller, pc)) {
                None => {}
                Some(Ok(())) => return go_back(st),
                Some(Err((e, raised))) => {
                    s.out = Some(Outcome::Throw(e, pc - 1, raised));
                    return ip;
                }
            }
            let at = Some((caller, pc));
            if super::enter_quick::<L, true>(&mut *s.lang, &mut *s.th, c, slot, nargs, want, at, s.eager) {
                return match super::super::jit::run(&mut *s.lang, &mut *s.th, 0) {
                    Outcome::Returned(..) if (&(*s.th).frames).len() != s.stop => go_back(st),
                    out => {
                        s.out = Some(out);
                        ip
                    }
                };
            }
        }
        #[cfg(not(feature = "jit"))]
        if b_of(w) != 0 {
            if let Callee::Closure(c) = L::callee(&*regs.add(a_of(w))) {
                if c.proto.vararg {
                    return call_open(ip, regs, consts, st);
                }
            }
        }
        let _ = (regs, consts, st, w);
        ip
    }
    call_native(ip, regs, consts, st, _w) {
        if L::MATH || L::NATIVE_LEAVES || L::EACH || L::RAW_ENTRIES {
            let done = apart(ip, regs, consts, st, |ip, regs, _, st, w| {
                let (s, slot) = (&mut *st, regs.add(a_of(w)));
                let (th, p) = (&mut *s.th, &*s.proto);
                let last = ip.offset_from(p.code.as_ptr()) as usize;
                th.frames.last_mut().unwrap_unchecked().pc = last as u32 + 1;
                let func = slot.offset_from(th.stack.as_ptr()) as usize;
                let nargs = passed(th, slot, w);
                match super::builtin(&mut *s.lang, th, p, last, func, nargs, c_of(w) as i32 - 1) {
                    Ok(InPlace::Yes) => true,
                    other => {
                        s.tried = Some(other);
                        false
                    }
                }
            });
            if done {
                return next(ip.add(1), regs, consts, st);
            }
        }
        ip
    }

    /// A return of one value or none.
    ret(ip, regs, consts, st, w) {
        let (s, src, n) = (&mut *st, regs.add(a_of(w)), b_of(w).wrapping_sub(1));
        let (lang, th) = (&mut *s.lang, &mut *s.th);
        if n > 1 {
            return ret_many(ip, regs, consts, st);
        }
        if th.frames.len() - 1 == s.stop || finishes::<L>(th.frames.last().unwrap_unchecked().want) {
            return ip;
        }
        if L::FRAME_HOOKS {
            if !lang.frame_leave_quick(regs, if n != 0 { src } else { std::ptr::null_mut() }) {
                return ip;
            }
        } else if th.tail_owner().is_some() {
            return ip;
        }
        let f = th.frames.pop().unwrap_unchecked();
        if th.handlers.len() != f.handlers as usize {
            th.handlers.truncate(f.handlers as usize);
        }
        let hi = (f.extent as usize).max(th.top.min(th.stack.len()));
        let from = src.offset_from(th.stack.as_ptr()) as usize;
        th.top = f.func as usize + super::ret_move(th, from, n, f.func as usize, f.want, hi);
        go_back(st)
    }

    /// A return of more values, or of those up to the top.
    #[inline(never)]
    ret_many(ip, regs, _consts, st, w) {
        let (s, src) = (&mut *st, regs.add(a_of(w)));
        let th = &mut *s.th;
        if th.frames.len() - 1 == s.stop || finishes::<L>(th.frames.last().unwrap_unchecked().want) {
            return ip;
        }
        let from = src.offset_from(th.stack.as_ptr()) as usize;
        let n = match b_of(w) {
            0 => th.top.saturating_sub(from),
            b => b - 1,
        };
        super::pop_return(&mut *s.lang, th, from, n);
        go_back(st)
    }

    /// An extension op that needs no frame.
    ext(ip, regs, consts, st, w) {
        if !L::EXT_FAST && !L::EXT_LEAF {
            return ip;
        }
        let s = &mut *st;
        let (lang, len) = (&mut *s.lang, L::ext_len(op_of(w), w).max(1));
        let insn = Insn {
            word: w,
            aux: if len > 1 { *ip.add(1) } else { 0 },
            aux2: if len > 2 { *ip.add(2) } else { 0 },
            len: len as u8,
        };
        #[cfg(feature = "jit")]
        if L::KIND_FEEDBACK {
            if let Some(((x, y), sample)) = L::compares(&insn).zip(s.sample(ip.add(len))) {
                note_compared::<L>(sample, &*regs.add(x), &*regs.add(y));
            }
        }
        let fast = L::EXT_FAST && (lang.ext_fast_for(&insn, regs, consts) || lang.ext_fast_state(s.th as usize, &insn, regs));
        if !fast && !(L::EXT_LEAF && lang.ext_leaf(&*s.cl, ip.offset_from((*s.proto).code.as_ptr()) as usize, &insn, regs)) {
            return ip;
        }
        next(ip.add(len), regs, consts, st)
    }

    push_handler(ip, regs, consts, st, w) {
        let th = &mut *(*st).th;
        let to = ip.offset(1 + d_of(w)).offset_from((*(*st).proto).code.as_ptr());
        let base = th.frames.last().unwrap_unchecked().base as usize;
        step::push_handler(th, to as usize, base + a_of(w));
        next(ip.add(1), regs, consts, st)
    }
    pop_handler(ip, regs, consts, st, _w) {
        step::pop_handler(&mut *(*st).th);
        next(ip.add(1), regs, consts, st)
    }
}

struct Table<L>(std::marker::PhantomData<L>);

impl<L: Lang> Table<L> {
    /// By the first byte of an instruction.
    const OPS: &'static [Handler<L>; 256] = &{
        let mut t: [Handler<L>; 256] = [other::<L>; 256];
        t[Op::Nop as usize] = nop::<L>;
        t[Op::Capture as usize] = nop::<L>;
        t[Op::Move as usize] = copy::<L>;
        t[Op::LoadK as usize] = load_k::<L>;
        t[Op::LoadKX as usize] = load_k_far::<L>;
        t[Op::MoveFrom as usize] = copy_far::<L, false>;
        t[Op::MoveTo as usize] = copy_far::<L, true>;
        t[Op::LoadInt as usize] = load_int::<L>;
        t[Op::LoadBool as usize] = load_bool::<L>;
        t[Op::LoadNil as usize] = load_nil::<L>;
        t[Op::GetUpval as usize] = get_upval::<L>;
        t[Op::Running as usize] = running::<L>;
        t[Op::GetUpvalCell as usize] = get_cell::<L, true>;
        t[Op::GetCell as usize] = get_cell::<L, false>;
        t[Op::SetUpvalCell as usize] = set_upval_cell::<L>;
        t[Op::SetCell as usize] = set_cell::<L>;
        t[Op::NewCell as usize] = new_cell::<L>;
        t[Op::NewClosure as usize] = new_closure::<L>;
        t[Op::Add as usize] = arith::<L, 0, false>;
        t[Op::Sub as usize] = arith::<L, 1, false>;
        t[Op::Mul as usize] = arith::<L, 2, false>;
        t[Op::Div as usize] = arith::<L, 3, false>;
        t[Op::IDiv as usize] = arith_rest::<L, 4, false>;
        t[Op::Mod as usize] = arith_rest::<L, 5, false>;
        t[Op::Pow as usize] = arith_rest::<L, 6, false>;
        t[Op::AddK as usize] = arith::<L, 0, true>;
        t[Op::SubK as usize] = arith::<L, 1, true>;
        t[Op::MulK as usize] = arith::<L, 2, true>;
        t[Op::DivK as usize] = arith::<L, 3, true>;
        t[Op::IDivK as usize] = arith_rest::<L, 4, true>;
        t[Op::ModK as usize] = arith_rest::<L, 5, true>;
        t[Op::PowK as usize] = arith_rest::<L, 6, true>;
        t[Op::Neg as usize] = neg::<L>;
        t[Op::Not as usize] = not::<L>;
        t[Op::Len as usize] = len::<L>;
        t[Op::Concat as usize] = concat::<L>;
        t[Op::IsKind as usize] = is_kind::<L>;
        t[Op::Eq as usize] = compare::<L, 0>;
        t[Op::Ne as usize] = compare::<L, 1>;
        t[Op::Lt as usize] = compare::<L, 2>;
        t[Op::Le as usize] = compare::<L, 3>;
        t[Op::Gt as usize] = compare::<L, 4>;
        t[Op::Ge as usize] = compare::<L, 5>;
        t[Op::Jump as usize] = jump::<L>;
        t[Op::JumpX as usize] = jump_far::<L>;
        t[Op::JumpBack as usize] = jump_back::<L>;
        t[Op::JumpIf as usize] = jump_if::<L, true>;
        t[Op::JumpIfNot as usize] = jump_if::<L, false>;
        t[Op::JumpIfNil as usize] = jump_if_nil::<L>;
        t[Op::JumpIfEq as usize] = jump_cmp::<L, 0>;
        t[Op::JumpIfNe as usize] = jump_cmp::<L, 1>;
        t[Op::JumpIfLt as usize] = jump_cmp::<L, 2>;
        t[Op::JumpIfLe as usize] = jump_cmp::<L, 3>;
        t[Op::JumpIfGt as usize] = jump_cmp::<L, 4>;
        t[Op::JumpIfGe as usize] = jump_cmp::<L, 5>;
        t[Op::GetIndex as usize] = get_index::<L>;
        t[Op::SetIndex as usize] = set_index::<L>;
        t[Op::GetField as usize] = get_field::<L>;
        t[Op::SetField as usize] = set_field::<L>;
        t[Op::Method as usize] = method::<L>;
        t[Op::GetGlobal as usize] = get_global::<L>;
        t[Op::SetGlobal as usize] = set_global::<L>;
        t[Op::IterNext as usize] = iter_next::<L>;
        t[Op::ForNPrep as usize] = for_n_prep::<L>;
        t[Op::ForNLoop as usize] = for_n_loop::<L>;
        t[Op::ForGenPrep as usize] = for_gen_prep::<L>;
        t[Op::ForGenCall as usize] = for_gen_call::<L>;
        t[Op::ForGenLoop as usize] = for_gen_loop::<L>;
        t[Op::Varargs as usize] = varargs::<L>;
        t[Op::Call as usize] = call::<L>;
        t[Op::Return as usize] = ret::<L>;
        t[Op::PushHandler as usize] = push_handler::<L>;
        t[Op::PopHandler as usize] = pop_handler::<L>;
        let mut op = EXT_BASE as usize;
        while op < 256 {
            t[op] = ext::<L>;
            op += 1;
        }
        t
    };
}
