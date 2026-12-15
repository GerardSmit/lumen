//! Fast paths native code tries before calling an extension op's helper (`ExtJit::Leaf`,
//! `ExtJit::LeafBranch`).

use lumen_vm::bytecode::insn::{a_of, b_of};
use lumen_vm::bytecode::Proto;

use crate::object::*;
use crate::vm::Interp;

/// `ExtJit::Clear`'s poll: weakref callbacks or watcher events wait for the op's drain.
pub(super) unsafe extern "C" fn pending() -> u32 {
    (crate::weak::has_pending() || crate::watch::has_pending()) as u32
}

/// `FOR_ITER`: the next item into `R(a)` (0), or at the end `R(b)` cleared and the exit taken
/// (2). A built-in list, tuple or range iterator with an item left steps inline; any other
/// iterator object steps through [`Interp::iter_step`], as the op's helper would, but without
/// the helper's entry (generators, `map`, `zip`, `enumerate`, user iterators). That step may
/// run Python code, which runs on threads of its own and leaves this frame's registers alone
/// (the op's operands and the frame's locals are written back before the leaf); this frame's
/// pc is saved first for stack walkers. An error is parked in `State::leaf_err` and the leaf
/// declines (1): the helper then raises it from the op.
pub(super) unsafe extern "C" fn for_iter_leaf(lang: *mut u8, proto: *const u8, pc: u32, regs: *mut u8) -> u32 {
    let p = &*(proto as *const Proto<Interp>);
    let w = p.code[pc as usize];
    let (a, b) = (a_of(w) as usize, b_of(w) as usize);
    let regs = regs as *mut Value;
    let Value::Obj(o) = &*regs.add(b) else { return 1 };
    if let Kind::Iter(st) = &o.kind {
        if o.cls.is_none() {
            if let Some(v) = builtin_next(st) {
                *regs.add(a) = v;
                return 0;
            }
        }
    }
    let it = &mut *(lang as *mut Interp);
    if it.mon.active || super::debugged() || !save_pc(it, p, pc as usize) {
        return 1;
    }
    let iter = Value::Obj(o.clone());
    match it.iter_step(&iter) {
        Ok(Some(v)) => {
            *regs.add(a) = v;
            0
        }
        Ok(None) => {
            *regs.add(b) = Value::Unbound;
            2
        }
        Err(e) => {
            it.sh.leaf_err = Some(Value::Obj(e));
            1
        }
    }
}

/// Save `pc` (the leaf's `FOR_ITER`) as the position of the innermost frame of the running
/// thread, as the op's helper does; false when that frame is not the leaf's.
unsafe fn save_pc(it: &mut Interp, p: &Proto<Interp>, pc: usize) -> bool {
    let Some(seg) = it.sh.segs.last() else { return false };
    let th = seg.th as *mut super::PyThread;
    if !(*th).frames().next().is_some_and(|f| std::ptr::eq(f.proto, p)) {
        return false;
    }
    (*th).swap_top_pc(pc + super::ext::ext_len(super::ext::FOR_ITER));
    true
}

/// The next item of a built-in list, tuple or range iterator; `None` when it has none left
/// or is another kind (nothing changed).
fn builtin_next(st: &std::cell::RefCell<IterState>) -> Option<Value> {
    let Ok(mut s) = st.try_borrow_mut() else { return None };
    match &mut *s {
        IterState::Range { cur, stop, step } => {
            if (*step > 0 && *cur < *stop) || (*step < 0 && *cur > *stop) {
                let v = *cur;
                *cur = cur.checked_add(*step).unwrap_or(*stop);
                Some(Value::Int(v))
            } else {
                None
            }
        }
        IterState::List { list, idx } => {
            let Kind::List(l) = &list.kind else { return None };
            let Ok(l) = l.try_borrow() else { return None };
            let v = l.get(*idx)?.clone();
            *idx += 1;
            Some(v)
        }
        IterState::Tuple { tup, idx } => {
            let Kind::Tuple(t) = &tup.kind else { return None };
            let v = t.get(*idx)?.clone();
            *idx += 1;
            Some(v)
        }
        _ => None,
    }
}

/// `BIN_BASE + k` / `INPLACE_BASE + k` for the bitwise operators on two `int`s that fit `i64`.
pub(super) unsafe extern "C" fn int_bits_leaf(_lang: *mut u8, proto: *const u8, pc: u32, regs: *mut u8) -> u32 {
    use lumen_vm::bytecode::insn::{c_of, op_of};
    let p = &*(proto as *const Proto<Interp>);
    let w = p.code[pc as usize];
    let regs = regs as *mut Value;
    let (Value::Int(x), Value::Int(y)) = (&*regs.add(b_of(w) as usize), &*regs.add(c_of(w) as usize)) else { return 1 };
    let (x, y) = (*x, *y);
    let op = op_of(w);
    let k = if op >= super::ext::INPLACE_BASE { op - super::ext::INPLACE_BASE } else { op - super::ext::BIN_BASE };
    let Some(v) = int_bits(k, x, y) else { return 1 };
    *regs.add(a_of(w) as usize) = Value::Int(v);
    0
}

/// `x op y` for the bitwise binary operator of index `k`, when there is nothing to raise and the
/// result fits.
pub(super) fn int_bits(k: u8, x: i64, y: i64) -> Option<i64> {
    Some(match super::translate::binop_of(k) {
        crate::ast::BinOp::BitAnd => x & y,
        crate::ast::BinOp::BitOr => x | y,
        crate::ast::BinOp::BitXor => x ^ y,
        crate::ast::BinOp::RShift if y >= 0 => x >> y.min(63),
        crate::ast::BinOp::LShift if (0..63).contains(&y) && (x << y) >> y == x => x << y,
        _ => return None,
    })
}

/// Whether [`int_bits_leaf`] covers binary operator index `k`.
pub(super) fn is_bits(k: u8) -> bool {
    matches!(
        super::translate::binop_of(k),
        crate::ast::BinOp::BitAnd | crate::ast::BinOp::BitOr | crate::ast::BinOp::BitXor | crate::ast::BinOp::LShift | crate::ast::BinOp::RShift
    )
}
