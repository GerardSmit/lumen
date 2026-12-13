//! Fast paths native code tries before calling an extension op's helper (`ExtJit::Leaf`,
//! `ExtJit::LeafBranch`).

use lumen_vm::bytecode::insn::{a_of, b_of};
use lumen_vm::bytecode::Proto;

use crate::object::*;
use crate::vm::Interp;

/// `FOR_ITER` over a built-in list, tuple or range iterator that has an item left: the item into
/// `R(a)`. Declines (the helper runs) for anything else, including the exhausted case.
/// `ExtJit::Clear`'s poll: weakref callbacks or watcher events wait for the op's drain.
pub(super) unsafe extern "C" fn pending() -> u32 {
    (crate::weak::has_pending() || crate::watch::has_pending()) as u32
}

pub(super) unsafe extern "C" fn for_iter_leaf(_lang: *mut u8, proto: *const u8, pc: u32, regs: *mut u8) -> u32 {
    let p = &*(proto as *const Proto<Interp>);
    let w = p.code[pc as usize];
    let (a, b) = (a_of(w) as usize, b_of(w) as usize);
    let regs = regs as *mut Value;
    let Value::Obj(o) = &*regs.add(b) else { return 1 };
    let Kind::Iter(st) = &o.kind else { return 1 };
    if o.cls.is_some() {
        return 1;
    }
    let Ok(mut s) = st.try_borrow_mut() else { return 1 };
    let v = match &mut *s {
        IterState::Range { cur, stop, step } => {
            if (*step > 0 && *cur < *stop) || (*step < 0 && *cur > *stop) {
                let v = *cur;
                *cur = cur.checked_add(*step).unwrap_or(*stop);
                Value::Int(v)
            } else {
                return 1;
            }
        }
        IterState::List { list, idx } => {
            let Kind::List(l) = &list.kind else { return 1 };
            let Ok(l) = l.try_borrow() else { return 1 };
            match l.get(*idx) {
                Some(v) => {
                    *idx += 1;
                    v.clone()
                }
                None => return 1,
            }
        }
        IterState::Tuple { tup, idx } => {
            let Kind::Tuple(t) = &tup.kind else { return 1 };
            match t.get(*idx) {
                Some(v) => {
                    *idx += 1;
                    v.clone()
                }
                None => return 1,
            }
        }
        _ => return 1,
    };
    drop(s);
    *regs.add(a) = v;
    0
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
    let v = match super::translate::binop_of(k) {
        crate::ast::BinOp::BitAnd => x & y,
        crate::ast::BinOp::BitOr => x | y,
        crate::ast::BinOp::BitXor => x ^ y,
        crate::ast::BinOp::RShift if y >= 0 => x >> y.min(63),
        crate::ast::BinOp::LShift if (0..63).contains(&y) && (x << y) >> y == x => x << y,
        _ => return 1,
    };
    *regs.add(a_of(w) as usize) = Value::Int(v);
    0
}

/// Whether [`int_bits_leaf`] covers binary operator index `k`.
pub(super) fn is_bits(k: u8) -> bool {
    matches!(
        super::translate::binop_of(k),
        crate::ast::BinOp::BitAnd | crate::ast::BinOp::BitOr | crate::ast::BinOp::BitXor | crate::ast::BinOp::LShift | crate::ast::BinOp::RShift
    )
}
