//! Exceptions: raising them, reading the pending one, and the text of each kind.

#[cfg(feature = "aot-dynamic")]
use lumen_vm::aot_abi::dynamic as abi;
use lumen_vm::aot_abi::dynamic::Intrinsic;
#[cfg(feature = "aot-dynamic")]
use lumen_vm::aot_abi::{self as base};
use lumen_vm::ir::{Arith, Builder, Compare, Const, Op, Operand};

use crate::ir::emit::*;
use crate::ir::{CLOSE, EXCEPTION, JOINS, KINDS, OPEN, TEXTS, USER_BASE};
#[cfg(feature = "aot-dynamic")]
use crate::ops;
use crate::ops::exc;

#[cfg(feature = "aot-dynamic")]
const MARK: &str = "\u{1}";

pub(super) fn raise_exception(o: &mut Builder, _end: usize) -> Result<(), String> {
    raise_kind(o, 0, 1);
    Ok(())
}

pub(super) fn raise_last_exception(o: &mut Builder, end: usize) -> Result<(), String> {
    let pending = global(o, EXCEPTION);
    o.emit(Op::BranchNil { test: pending, when: true, empty: false, to: end });
    o.emit(Op::Throw { value: pending, keeps_frames: false });
    Ok(())
}

pub(super) fn exception_type(o: &mut Builder, end: usize) -> Result<(), String> {
    o.constant(0, Const::Int(i64::from(exc::NO_ERROR)));
    let pending = global(o, EXCEPTION);
    o.emit(Op::BranchNil { test: pending, when: true, empty: false, to: end });
    let code = o.reg();
    o.emit(Op::GetField { dst: code, on: pending, name: "code".into(), called: false });
    let kinds = global(o, KINDS);
    let fallback = int(o, i64::from(exc::INTERNAL_ERROR));
    o.library(0, Intrinsic::MapGetOr, [kinds, code, fallback]);
    Ok(())
}

pub(super) fn exception_param(o: &mut Builder, end: usize) -> Result<(), String> {
    o.constant(0, Const::text(""));
    let pending = global(o, EXCEPTION);
    o.emit(Op::BranchNil { test: pending, when: true, empty: false, to: end });
    let code = o.reg();
    o.emit(Op::GetField { dst: code, on: pending, name: "code".into(), called: false });
    let base = int(o, USER_BASE);
    let user = o.reg();
    o.emit(Op::Compare { dst: user, op: Compare::Ge, lhs: code, rhs: base });
    let user = as_int(o, user);
    let message = o.reg();
    o.emit(Op::GetField { dst: message, on: pending, name: "message".into(), called: false });
    o.library(0, Intrinsic::TextRepeat, [message, user]);
    Ok(())
}

pub(super) fn exception_to_string(o: &mut Builder, _end: usize) -> Result<(), String> {
    let empty = o.reg();
    o.constant(empty, Const::text(""));
    let (one, two) = (int(o, 1), int(o, 2));
    let mut looked = [0usize; 4];
    for (slot, (name, default)) in [(TEXTS, empty), (OPEN, empty), (CLOSE, empty), (JOINS, one)].into_iter().enumerate() {
        let table = global(o, name);
        looked[slot] = o.reg();
        o.library(looked[slot], Intrinsic::MapGetOr, [table, 0, default]);
    }
    let [prefix, open, close, mode] = looked;
    let len = o.reg();
    o.emit(Op::Length { dst: len, src: 1 });
    let given = o.reg();
    o.library(given, Intrinsic::Min, [len, one]);
    let (always, optional) = (o.reg(), o.reg());
    o.emit(Op::Compare { dst: always, op: Compare::Eq, lhs: mode, rhs: one });
    let always = as_int(o, always);
    o.emit(Op::Compare { dst: optional, op: Compare::Eq, lhs: mode, rhs: two });
    let optional = as_int(o, optional);
    o.emit(Op::Binary { dst: optional, op: Arith::Mul, lhs: optional, rhs: Operand::Reg(given), in_place: false });
    let joined = o.reg();
    o.emit(Op::Binary { dst: joined, op: Arith::Add, lhs: always, rhs: Operand::Reg(optional), in_place: false });
    let parts = o.regs(4);
    o.copy(parts, prefix);
    o.library(parts + 1, Intrinsic::TextRepeat, [open, joined]);
    o.library(parts + 2, Intrinsic::TextRepeat, [1, joined]);
    o.library(parts + 3, Intrinsic::TextRepeat, [close, joined]);
    o.emit(Op::Concat { dst: 0, parts: vec![parts, parts + 1, parts + 2, parts + 3] });
    Ok(())
}

pub(super) fn exception_proc(o: &mut Builder, _end: usize) -> Result<(), String> {
    o.constant(0, Const::Int(0));
    Ok(())
}

pub(super) fn var_is_empty(o: &mut Builder, _end: usize) -> Result<(), String> {
    let nil = o.reg();
    o.constant(nil, Const::Nil);
    o.emit(Op::Compare { dst: 0, op: Compare::Same, lhs: 0, rhs: nil });
    Ok(())
}

pub(super) fn var_is_null(o: &mut Builder, _end: usize) -> Result<(), String> {
    let null = o.reg();
    o.constant(null, Const::Null);
    o.emit(Op::Compare { dst: 0, op: Compare::Same, lhs: 0, rhs: null });
    Ok(())
}

pub(super) fn null(o: &mut Builder, _end: usize) -> Result<(), String> {
    o.constant(0, Const::Null);
    Ok(())
}

pub(super) fn unassigned(o: &mut Builder, _end: usize) -> Result<(), String> {
    o.constant(0, Const::Nil);
    Ok(())
}

#[cfg(feature = "aot-dynamic")]
pub(in crate::ir) fn runtime_kinds() -> Vec<(u32, u8)> {
    vec![
        (base::BOUNDS, exc::OUT_OF_RANGE),
        (base::MISSING, exc::OUT_OF_RANGE),
        (abi::OVERFLOW, exc::OUT_OF_RANGE),
        (base::TYPE, exc::TYPE_MISMATCH),
        (base::ENCODING, exc::TYPE_MISMATCH),
        (abi::MALFORMED, exc::TYPE_MISMATCH),
        (abi::ZERO_DIVISION, exc::DIVIDE_BY_ZERO),
        (abi::DOMAIN, exc::MATH_ERROR),
        (base::ALLOCATION, exc::OUT_OF_MEMORY),
        (abi::STACK_LIMIT, exc::OUT_OF_STACK_RANGE),
        (abi::NOT_CALLABLE, exc::COULD_NOT_CALL_PROC),
        (abi::ARITY, exc::COULD_NOT_CALL_PROC),
        (base::SIGNATURE, exc::COULD_NOT_CALL_PROC),
        (base::METHOD, exc::COULD_NOT_CALL_PROC),
    ]
}

#[cfg(feature = "aot-dynamic")]
pub(in crate::ir) struct Shape {
    pub prefix: String,
    pub open: String,
    pub close: String,
    pub mode: i64,
}

/// The text of an exception kind: `prefix`, then `open`, the parameter and `close` when `mode` is
/// 1 (always) or 2 (only for a non-empty parameter).
#[cfg(feature = "aot-dynamic")]
pub(in crate::ir) fn exception_text(kind: u8) -> Shape {
    let marked = ops::exc_text(kind, MARK);
    let Some((before, after)) = marked.split_once(MARK) else {
        return Shape { prefix: marked, open: String::new(), close: String::new(), mode: 0 };
    };
    let bare = ops::exc_text(kind, "");
    match before.strip_prefix(bare.as_str()) {
        Some(open) if format!("{before}{after}") != bare => {
            Shape { prefix: bare, open: open.to_string(), close: after.to_string(), mode: 2 }
        }
        _ => Shape { prefix: before.to_string(), open: String::new(), close: after.to_string(), mode: 1 },
    }
}

#[cfg(all(test, feature = "aot-dynamic"))]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    #[test]
    fn exception_texts_reproduce_the_hosted_ones() {
        for kind in 0..=exc::CUSTOM_ERROR {
            let shape = exception_text(kind);
            for param in ["", "param"] {
                let rebuilt = match (shape.mode, param.is_empty()) {
                    (0, _) | (2, true) => shape.prefix.clone(),
                    _ => format!("{}{}{param}{}", shape.prefix, shape.open, shape.close),
                };
                assert_eq!(rebuilt, ops::exc_text(kind, param), "kind {kind} param {param:?}");
            }
        }
    }

    #[test]
    fn every_runtime_error_has_a_kind() {
        let kinds = runtime_kinds();
        let codes: BTreeSet<u32> = kinds.iter().map(|(code, _)| *code).collect();
        assert_eq!(codes.len(), kinds.len());
    }
}
