//! The helpers native code calls: `extern "C"` functions monomorphized per language, each taking
//! the frame first. They run the interpreter's semantics for one op through the language's
//! hooks (the same fast-then-slow sequence as the dispatch loop), write results to the frame's
//! slots, refresh `frame.slots` (a hook may grow the stack) and return a status.

use super::{Frame, STATUS_DEOPT};
use crate::bytecode::insn::{a_of, b_of};
use crate::bytecode::lang::{ExtCtx, ExtFlow, IterStep, VmError};
use crate::bytecode::op::{ArithOp, CmpOp, Op, CAPTURE_REG};
use crate::bytecode::thread::{call_at, Thread};
use crate::bytecode::{Closure, Lang, Proto};
use crate::exec::{Handler, STATUS_OK, STATUS_THROW};

/// Native-stack headroom below which calls from native code deopt (the interpreter then makes
/// them in its own loop, without recursing).
const CALL_HEADROOM: usize = 256 << 10;

/// The language and thread of a frame.
///
/// # Safety
/// `f` is a live frame of [`super::run`].
#[inline(always)]
unsafe fn parts<'a, L: Lang>(f: *mut Frame<L>) -> (&'a mut L, &'a mut Thread<L>) {
    let c = &*(*f).interp;
    (&mut *c.lang, &mut *c.th)
}

#[inline(always)]
unsafe fn proto<'a, L: Lang>(f: *mut Frame<L>) -> &'a Proto<L> {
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
unsafe fn refresh<L: Lang>(f: *mut Frame<L>, th: &mut Thread<L>) {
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

/// Before a slow hook: everything above the frame is free for reentrant calls.
#[inline(always)]
fn hook_floor<L: Lang>(th: &mut Thread<L>) {
    let (_, extent) = window(th);
    th.top = extent;
    th.floor = extent;
}

/// Before an extension op or iteration hook: it owns the frame's registers too.
#[inline(always)]
fn hook_frame<L: Lang>(th: &mut Thread<L>) {
    let (base, extent) = window(th);
    th.top = extent;
    th.floor = base;
}

fn calls_may_nest<L: Lang>(th: &Thread<L>) -> bool {
    !th.yieldable && lumen_common::stack::headroom().is_some_and(|r| r > CALL_HEADROOM)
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

/// Overwrite register `r` with the empty value, dropping what it held.
pub(super) unsafe extern "C" fn h_drop<L: Lang>(f: *mut Frame<L>, r: u32) {
    *(*f).slots.add(r as usize) = Default::default();
}

/// `R(dst) = R(src)` for values native code does not copy inline.
pub(super) unsafe extern "C" fn h_move<L: Lang>(f: *mut Frame<L>, dst: u32, src: u32) -> u32 {
    let s = (*f).slots;
    *s.add(dst as usize) = (*s.add(src as usize)).clone();
    STATUS_OK
}

/// Run the op at `pc` with the interpreter's semantics (ops native code leaves to the language:
/// tables, globals, cells, closures, generic arithmetic and comparisons, handlers, boxed moves).
pub(super) unsafe extern "C" fn h_op<L: Lang>(f: *mut Frame<L>, pc: u32) -> u32 {
    let (lang, th) = parts(f);
    let p = proto(f);
    let pc = pc as usize;
    let i = super::insn_at(p, pc);
    let (base, extent) = window(th);
    // SAFETY: helpers run with the native frame innermost; its closure lives while it does.
    let cl: &Closure<L> = &*th.frames.last().unwrap_unchecked().closure;
    let (a, b, c) = (base + i.a(), i.b(), i.c());
    macro_rules! r {
        ($x:expr) => {
            th.stack[base + $x]
        };
    }
    macro_rules! tri {
        ($e:expr) => {
            match $e {
                Ok(v) => v,
                Err(e) => return fail(f, th, e),
            }
        };
    }
    let op = i.op().expect("core op");
    match op {
        Op::Move => th.stack[a] = r!(b).clone(),
        Op::LoadK => th.stack[a] = p.consts[i.du()].clone(),
        Op::LoadKX => th.stack[a] = p.consts[i.aux as usize].clone(),
        Op::GetUpval => th.stack[a] = cl.upvals[b].clone(),
        Op::GetUpvalCell => th.stack[a] = L::cell_get(&cl.upvals[b]),
        Op::SetUpvalCell => L::cell_set(&cl.upvals[b], th.stack[a].clone()),
        Op::NewCell => {
            let v = r!(b).clone();
            th.stack[a] = lang.new_cell(v);
        }
        Op::GetCell => th.stack[a] = L::cell_get(&r!(b)),
        Op::SetCell => L::cell_set(&th.stack[a], r!(b).clone()),
        Op::NewClosure => {
            let child = &p.protos[i.du()];
            let n = child.nupvals as usize;
            let mut ups = Vec::with_capacity(n);
            for j in 0..n {
                let cw = p.code[pc + 1 + j];
                let x = b_of(cw);
                ups.push(if a_of(cw) as u8 == CAPTURE_REG {
                    r!(x).clone()
                } else {
                    cl.upvals[x].clone()
                });
            }
            let v = lang.new_closure(Closure {
                proto: child.clone(),
                upvals: ups.into_boxed_slice(),
            });
            th.stack[a] = v;
        }
        Op::GetGlobal => {
            let (name, icc) = (&p.consts[i.k()], p.ic(i.ic()));
            let v = match lang.get_global_fast(name, icc) {
                Some(v) => v,
                None => {
                    hook_floor(th);
                    tri!(lang.get_global_slow(th, name, icc))
                }
            };
            th.stack[a] = v;
        }
        Op::SetGlobal => {
            let (name, icc) = (&p.consts[i.k()], p.ic(i.ic()));
            if !lang.set_global_fast(name, &th.stack[a], icc) {
                let v = th.stack[a].clone();
                hook_floor(th);
                tri!(lang.set_global_slow(th, name, v, icc));
            }
        }
        Op::GetIndex => {
            let v = match lang.get_index_fast(&r!(b), &r!(c)) {
                Some(v) => v,
                None => {
                    let (x, y) = (r!(b).clone(), r!(c).clone());
                    hook_floor(th);
                    tri!(lang.get_index_slow(th, x, y))
                }
            };
            th.stack[base + i.a()] = v;
        }
        Op::SetIndex => {
            if !lang.set_index_fast(&r!(b), &r!(c), &th.stack[a]) {
                let (o, key, v) = (r!(b).clone(), r!(c).clone(), th.stack[a].clone());
                hook_floor(th);
                tri!(lang.set_index_slow(th, o, key, v));
            }
        }
        Op::GetField | Op::Method => {
            let (name, icc) = (&p.consts[i.k()], p.ic(i.ic()));
            let fast = if op == Op::GetField {
                lang.get_field_fast(&r!(b), name, icc)
            } else {
                lang.get_method_fast(&r!(b), name, icc)
            };
            let v = match fast {
                Some(v) => v,
                None => {
                    let o = r!(b).clone();
                    hook_floor(th);
                    if op == Op::GetField {
                        tri!(lang.get_field_slow(th, o, name, icc))
                    } else {
                        tri!(lang.get_method_slow(th, o, name, icc))
                    }
                }
            };
            if op == Op::Method {
                th.stack[a + 1] = r!(b).clone();
            }
            th.stack[base + i.a()] = v;
        }
        Op::SetField => {
            let (name, icc) = (&p.consts[i.k()], p.ic(i.ic()));
            if !lang.set_field_fast(&r!(b), name, &th.stack[a], icc) {
                let (o, v) = (r!(b).clone(), th.stack[a].clone());
                hook_floor(th);
                tri!(lang.set_field_slow(th, o, name, v, icc));
            }
        }
        Op::Add | Op::Sub | Op::Mul | Op::Div | Op::IDiv | Op::Mod | Op::Pow | Op::AddK | Op::SubK
        | Op::MulK | Op::DivK | Op::IDivK | Op::ModK | Op::PowK => {
            let aop = arith_of(op);
            let x = &r!(b);
            let y = if super::analyze::is_k(op) { &p.consts[c] } else { &r!(c) };
            let mut done = None;
            if let (Some(u), Some(v)) = (L::num(x), L::num(y)) {
                done = L::arith_num(aop, u, v).map(L::from_num);
            }
            if done.is_none() && L::HAS_INT {
                if let (Some(u), Some(v)) = (L::int(x), L::int(y)) {
                    done = L::arith_int(aop, u, v);
                }
            }
            let v = match done {
                Some(v) => v,
                None => {
                    let (x, y) = (x.clone(), y.clone());
                    hook_floor(th);
                    tri!(lang.arith_slow(th, aop, x, y))
                }
            };
            th.stack[base + i.a()] = v;
        }
        Op::Neg => {
            let v = match L::num(&r!(b)) {
                Some(n) => L::from_num(-n),
                None => {
                    let x = r!(b).clone();
                    hook_floor(th);
                    tri!(lang.neg_slow(th, x))
                }
            };
            th.stack[a] = v;
        }
        Op::Not => {
            let t = match L::truthy(&r!(b)) {
                Some(t) => t,
                None => {
                    let x = r!(b).clone();
                    hook_floor(th);
                    tri!(lang.truthy_slow(th, x))
                }
            };
            th.stack[base + i.a()] = L::from_bool(!t);
        }
        Op::Len => {
            let v = match lang.len_fast(&r!(b)) {
                Some(v) => v,
                None => {
                    let x = r!(b).clone();
                    hook_floor(th);
                    tri!(lang.len_slow(th, x))
                }
            };
            th.stack[a] = v;
        }
        Op::Concat => {
            hook_floor(th);
            let v = tri!(lang.concat(th, base + b, c - b + 1));
            th.stack[base + i.a()] = v;
        }
        Op::Eq | Op::Ne | Op::Lt | Op::Le | Op::Gt | Op::Ge => {
            let cop = CmpOp::of(op).expect("comparison");
            let v = match crate::bytecode::run::cmp_fast::<L>(cop, &r!(b), &r!(c)) {
                Some(t) => L::from_bool(t),
                None => {
                    let (x, y) = (r!(b).clone(), r!(c).clone());
                    hook_floor(th);
                    tri!(lang.compare_slow(th, cop, x, y))
                }
            };
            th.stack[base + i.a()] = v;
        }
        Op::ForGenPrep => {
            hook_frame(th);
            tri!(lang.iter_prep(th, a));
        }
        Op::PushHandler => {
            let target = i.target(pc).expect("handler target");
            th.handlers.push(Handler {
                catch_pc: target,
                stack_depth: a,
            });
        }
        Op::PopHandler => {
            if th.handlers.len() > th.frames.last().unwrap_unchecked().handlers as usize {
                th.handlers.pop();
            }
        }
        _ => {
            let e = lang.vm_error(VmError::BadOp(op as u8));
            return fail(f, th, e);
        }
    }
    let _ = extent;
    refresh(f, th);
    STATUS_OK
}

/// A compare-and-jump's condition without the inline number path: 0 / 1, or 2 when it threw.
pub(super) unsafe extern "C" fn h_cmp<L: Lang>(f: *mut Frame<L>, pc: u32) -> u32 {
    let (lang, th) = parts(f);
    let p = proto(f);
    let i = super::insn_at(p, pc as usize);
    let (base, _) = window(th);
    let cop = CmpOp::of(i.op().expect("core op")).expect("comparison");
    let (x, y) = (base + i.a(), base + (i.aux & 0xff) as usize);
    let t = match crate::bytecode::run::cmp_fast::<L>(cop, &th.stack[x], &th.stack[y]) {
        Some(t) => t,
        None => {
            let (x, y) = (th.stack[x].clone(), th.stack[y].clone());
            hook_floor(th);
            match lang.compare_truth_slow(th, cop, x, y) {
                Ok(t) => t,
                Err(e) => {
                    fail(f, th, e);
                    return 2;
                }
            }
        }
    };
    refresh(f, th);
    t as u32
}

/// Truthiness of register `r` for the op at `pc`: 0 / 1, or 2 when it threw.
pub(super) unsafe extern "C" fn h_truthy<L: Lang>(f: *mut Frame<L>, pc: u32, r: u32) -> u32 {
    let (lang, th) = parts(f);
    let _ = pc;
    let (base, _) = window(th);
    let v = &th.stack[base + r as usize];
    let t = match L::truthy(v) {
        Some(t) => t,
        None => {
            let v = v.clone();
            hook_floor(th);
            match lang.truthy_slow(th, v) {
                Ok(t) => t,
                Err(e) => {
                    fail(f, th, e);
                    return 2;
                }
            }
        }
    };
    refresh(f, th);
    t as u32
}

/// The `Call` at `pc`: the callee runs to completion (a bytecode callee in a nested dispatch
/// loop, its native code if it has some), results placed as the interpreter places them.
pub(super) unsafe extern "C" fn h_call<L: Lang>(f: *mut Frame<L>, pc: u32) -> u32 {
    let (lang, th) = parts(f);
    if !calls_may_nest(th) {
        return STATUS_DEOPT;
    }
    let p = proto(f);
    let w = p.code[pc as usize];
    let (base, _) = window(th);
    let (a, b, c) = (a_of(w), b_of(w), crate::bytecode::insn::c_of(w));
    let func = base + a;
    let nargs = if b != 0 { b - 1 } else { th.top.saturating_sub(func + 1) };
    th.frames.last_mut().unwrap_unchecked().pc = pc + 1;
    let r = call_at(lang, th, func, nargs, c as i32 - 1);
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

/// The `ForGenCall` at `pc`: the language's iteration step, or a call of the generator.
pub(super) unsafe extern "C" fn h_forgen<L: Lang>(f: *mut Frame<L>, pc: u32) -> u32 {
    let (lang, th) = parts(f);
    let p = proto(f);
    let i = super::insn_at(p, pc as usize);
    let (base, _) = window(th);
    let (a, nv) = (base + i.a(), i.c());
    hook_frame(th);
    match lang.iter_next(th, a, nv) {
        Err(e) => return fail(f, th, e),
        Ok(IterStep::Values) => {}
        Ok(IterStep::Done) => th.stack[a + 3] = Default::default(),
        Ok(IterStep::Call) => {
            if !calls_may_nest(th) {
                refresh(f, th);
                return STATUS_DEOPT;
            }
            th.stack[a + 3] = th.stack[a].clone();
            th.stack[a + 4] = th.stack[a + 1].clone();
            th.stack[a + 5] = th.stack[a + 2].clone();
            th.top = a + 6;
            th.frames.last_mut().unwrap_unchecked().pc = pc + 1;
            if let Err((e, raised)) = call_at(lang, th, a + 3, 2, nv as i32) {
                let s = fail(f, th, e);
                (*f).tail.raised = raised as u64;
                return s;
            }
        }
    }
    refresh(f, th);
    STATUS_OK
}

/// An extension op lowered to a call (`ExtJit::Call`): 0 next, 3 its branch, or a throw.
pub(super) unsafe extern "C" fn h_ext<L: Lang>(f: *mut Frame<L>, pc: u32) -> u32 {
    let (lang, th) = parts(f);
    let p = proto(f);
    let pc = pc as usize;
    let insn = super::insn_at(p, pc);
    let (base, _) = window(th);
    let fr = th.frames.last_mut().unwrap_unchecked();
    fr.pc = (pc + insn.len as usize) as u32;
    let cl: &Closure<L> = &*fr.closure;
    hook_frame(th);
    let cx = ExtCtx {
        proto: p,
        closure: cl,
        base,
        pc,
        insn,
    };
    let branch = match L::jit_ext(&insn) {
        super::ExtJit::Call { branch, .. } => branch,
        super::ExtJit::Deopt => None,
    };
    let r = match lang.ext(th, cx) {
        Ok(ExtFlow::Next) => 0,
        Ok(ExtFlow::Jump(t)) if Some(t) == branch => 3,
        Ok(_) => {
            let e = lang.vm_error(VmError::BadOp(insn.opcode()));
            return fail(f, th, e);
        }
        Err(e) => return fail(f, th, e),
    };
    refresh(f, th);
    r
}

/// `helper(frame, x) -> status`.
pub(super) type H1<L> = unsafe extern "C" fn(*mut Frame<L>, u32) -> u32;
/// `helper(frame, x, y) -> status`.
pub(super) type H2<L> = unsafe extern "C" fn(*mut Frame<L>, u32, u32) -> u32;
/// `h_drop`.
pub(super) type HDrop<L> = unsafe extern "C" fn(*mut Frame<L>, u32);
