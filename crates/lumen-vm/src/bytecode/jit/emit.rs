//! `lumen-codegen` IR for operations on values that are already unboxed.
//!
//! The functions here know nothing of registers, frames, guards or runtime services. What the
//! two translators do differently when an operation cannot finish (leave for the interpreter,
//! call a service, give up) stays with them: a function either returns a flag (I32, 0 or 1)
//! that the caller branches on, or takes the block to continue at.
#![cfg_attr(not(feature = "llvm"), allow(dead_code))]

use crate::bytecode::op::{ArithOp, CmpOp};
use lumen_codegen::{BinaryOp, Block, CheckedOp, ConvOp, FloatCC, FunctionBuilder, IntCC, Type, UnaryOp, Value};

/// Integers up to this magnitude are exact as doubles.
pub const EXACT: i64 = 1 << 53;

#[cfg(test)]
mod tests;

pub fn icc(c: CmpOp) -> IntCC {
    match c {
        CmpOp::Eq => IntCC::Eq,
        CmpOp::Ne => IntCC::Ne,
        CmpOp::Lt => IntCC::Slt,
        CmpOp::Le => IntCC::Sle,
        CmpOp::Gt => IntCC::Sgt,
        CmpOp::Ge => IntCC::Sge,
    }
}

pub fn fcc(c: CmpOp) -> FloatCC {
    match c {
        CmpOp::Eq => FloatCC::Eq,
        CmpOp::Ne => FloatCC::Ne,
        CmpOp::Lt => FloatCC::Lt,
        CmpOp::Le => FloatCC::Le,
        CmpOp::Gt => FloatCC::Gt,
        CmpOp::Ge => FloatCC::Ge,
    }
}

/// `x op y` as I32 0 / 1, on integers or floats by the type of `x`.
// Only the lowering of Lumen IR uses it.
#[cfg_attr(not(feature = "aot-dynamic-lowering"), allow(dead_code))]
pub fn compare(fb: &mut FunctionBuilder<'_>, op: CmpOp, x: Value, y: Value) -> Value {
    if fb.func.value_type(x).is_float() { fb.fcmp(fcc(op), x, y) } else { fb.icmp(icc(op), x, y) }
}

/// The IEEE operation of `op`, for the four that have one.
pub fn float_op(op: ArithOp) -> Option<BinaryOp> {
    Some(match op {
        ArithOp::Add => BinaryOp::Fadd,
        ArithOp::Sub => BinaryOp::Fsub,
        ArithOp::Mul => BinaryOp::Fmul,
        ArithOp::Div => BinaryOp::Fdiv,
        _ => return None,
    })
}

/// The wrapping integer operation of `op`.
pub fn wrapping_op(op: ArithOp) -> Option<BinaryOp> {
    Some(match op {
        ArithOp::Add => BinaryOp::Iadd,
        ArithOp::Sub => BinaryOp::Isub,
        ArithOp::Mul => BinaryOp::Imul,
        _ => return None,
    })
}

/// The operation of `op` that reports an overflow.
// Only the lowering of Lumen IR uses it.
#[cfg_attr(not(feature = "aot-dynamic-lowering"), allow(dead_code))]
pub fn checked_op(op: ArithOp) -> Option<CheckedOp> {
    Some(match op {
        ArithOp::Add => CheckedOp::IaddOv,
        ArithOp::Sub => CheckedOp::IsubOv,
        ArithOp::Mul => CheckedOp::ImulOv,
        _ => return None,
    })
}

/// A zero of any type.
pub fn zero(fb: &mut FunctionBuilder<'_>, ty: Type) -> Value {
    match ty {
        Type::F32 => fb.f32const(0.0),
        Type::F64 => fb.f64const(0.0),
        _ => fb.iconst(ty, 0),
    }
}

/// The opposite of the flag.
pub fn not(fb: &mut FunctionBuilder<'_>, flag: Value) -> Value {
    fb.unary(UnaryOp::Eqz, flag)
}

/// Whether every one of `tests` holds. There must be at least one.
pub fn all(fb: &mut FunctionBuilder<'_>, tests: &[Value]) -> Value {
    tests[1..].iter().fold(tests[0], |a, &t| fb.binary(BinaryOp::Band, a, t))
}

// ---- checked arithmetic -------------------------------------------------------------------

/// `x op y` wrapped, and whether it overflowed (I32 0 / 1), on I32 or I64. A 64-bit product
/// counts as overflowing unless both operands fit in 32 bits, which keeps it exact without a
/// 128-bit multiply.
pub fn checked(fb: &mut FunctionBuilder<'_>, op: CheckedOp, x: Value, y: Value) -> (Value, Value) {
    if op != CheckedOp::ImulOv || fb.func.value_type(x) != Type::I64 {
        return fb.checked_binary(op, x, y);
    }
    let product = fb.binary(BinaryOp::Imul, x, y);
    let bias = fb.iconst(Type::I64, 1 << 31);
    let max = fb.iconst(Type::I64, u32::MAX as i64);
    let mut wide = None;
    for v in [x, y] {
        let biased = fb.binary(BinaryOp::Iadd, v, bias);
        let outside = fb.icmp(IntCC::Ugt, biased, max);
        wide = Some(match wide {
            None => outside,
            Some(w) => fb.binary(BinaryOp::Bor, w, outside),
        });
    }
    (product, wide.expect("two operands"))
}

// ---- division -----------------------------------------------------------------------------

/// How an integer quotient or remainder rounds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Round {
    /// Toward zero, as the machine does.
    Trunc,
    /// Toward minus infinity: a remainder takes the sign of the divisor.
    Floor,
}

/// Whether a signed division of `x` by `y` is defined (I32 0 / 1): `y` is not zero and, when
/// `overflow` is asked, it is not `MIN / -1`.
pub fn division_defined(fb: &mut FunctionBuilder<'_>, x: Value, y: Value, overflow: bool) -> Value {
    let ty = fb.func.value_type(y);
    let zero = fb.iconst(ty, 0);
    let ok = fb.icmp(IntCC::Ne, y, zero);
    if !overflow {
        return ok;
    }
    let min = fb.iconst(ty, if ty == Type::I32 { i32::MIN as i64 } else { i64::MIN });
    let minus_one = fb.iconst(ty, -1);
    let is_min = fb.icmp(IntCC::Eq, x, min);
    let is_minus_one = fb.icmp(IntCC::Eq, y, minus_one);
    let both = fb.binary(BinaryOp::Band, is_min, is_minus_one);
    let fine = not(fb, both);
    fb.binary(BinaryOp::Band, ok, fine)
}

/// Whether `y` is 0 or -1, the two divisors that can trap or overflow (I32 0 / 1), in one
/// unsigned comparison.
// Only the lowering of Lumen IR uses it.
#[cfg_attr(not(feature = "aot-dynamic-lowering"), allow(dead_code))]
pub fn divisor_is_special(fb: &mut FunctionBuilder<'_>, y: Value) -> Value {
    let ty = fb.func.value_type(y);
    let (one, two) = (fb.iconst(ty, 1), fb.iconst(ty, 2));
    let shifted = fb.binary(BinaryOp::Iadd, y, one);
    fb.icmp(IntCC::Ult, shifted, two)
}

/// The quotient (`quotient`) or the remainder of `x` by `y`. The division must be defined
/// (see [`division_defined`]), except that `MIN % -1` is 0.
pub fn int_divide(fb: &mut FunctionBuilder<'_>, x: Value, y: Value, quotient: bool, round: Round) -> Value {
    let ty = fb.func.value_type(y);
    let rem = fb.binary(BinaryOp::Srem, x, y);
    let plain = if quotient { fb.binary(BinaryOp::Sdiv, x, y) } else { rem };
    if round == Round::Trunc {
        return plain;
    }
    // A remainder that is not zero and has the sign opposite to the divisor rounds down.
    let zero = fb.iconst(ty, 0);
    let signs = fb.binary(BinaryOp::Bxor, rem, y);
    let inexact = fb.icmp(IntCC::Ne, rem, zero);
    let apart = fb.icmp(IntCC::Slt, signs, zero);
    let adjust = fb.binary(BinaryOp::Band, inexact, apart);
    let moved = if quotient {
        let one = fb.iconst(ty, 1);
        fb.binary(BinaryOp::Isub, plain, one)
    } else {
        fb.binary(BinaryOp::Iadd, rem, y)
    };
    fb.select(adjust, moved, plain)
}

/// `x - floor(x / y) * y` on floats.
pub fn float_floor_mod(fb: &mut FunctionBuilder<'_>, x: Value, y: Value) -> Value {
    let q = fb.binary(BinaryOp::Fdiv, x, y);
    let f = fb.unary(UnaryOp::Floor, q);
    let p = fb.binary(BinaryOp::Fmul, f, y);
    fb.binary(BinaryOp::Fsub, x, p)
}

/// The remainder of two doubles that are whole numbers within [`EXACT`], the divisor not zero,
/// as the integer remainder does it (a zero result has the sign of the dividend). Anything
/// else continues at `miss`.
pub fn float_rem_whole(fb: &mut FunctionBuilder<'_>, x: Value, y: Value, miss: Block) -> Value {
    let xi = fb.convert(ConvOp::ToSintSat, Type::I64, x);
    let yi = fb.convert(ConvOp::ToSintSat, Type::I64, y);
    let xb = fb.convert(ConvOp::FromSint, Type::F64, xi);
    let yb = fb.convert(ConvOp::FromSint, Type::F64, yi);
    let zero = fb.iconst(Type::I64, 0);
    let xexact = fb.fcmp(FloatCC::Eq, xb, x);
    let yexact = fb.fcmp(FloatCC::Eq, yb, y);
    let xr = exact_range(fb, xi);
    let yr = exact_range(fb, yi);
    let ynz = fb.icmp(IntCC::Ne, yi, zero);
    let ok = all(fb, &[xexact, yexact, xr, yr, ynz]);
    fb.guard(ok, miss);
    let r = fb.binary(BinaryOp::Srem, xi, yi);
    let rf = fb.convert(ConvOp::FromSint, Type::F64, r);
    let z0 = fb.f64const(0.0);
    let signed_zero = fb.binary(BinaryOp::Fcopysign, z0, x);
    let is_zero = fb.icmp(IntCC::Eq, r, zero);
    fb.select(is_zero, signed_zero, rf)
}

// ---- numbers and integers -----------------------------------------------------------------

/// Whether the I64 `i` is within `lo..=hi`.
pub fn within(fb: &mut FunctionBuilder<'_>, i: Value, lo: i64, hi: i64) -> Value {
    let ty = fb.func.value_type(i);
    let base = fb.iconst(ty, lo);
    let offset = fb.binary(BinaryOp::Isub, i, base);
    let span = fb.iconst(ty, hi.wrapping_sub(lo));
    fb.icmp(IntCC::Ule, offset, span)
}

/// Whether the I64 `i` is a magnitude that a double keeps exact ([`EXACT`]).
pub fn exact_range(fb: &mut FunctionBuilder<'_>, i: Value) -> Value {
    within(fb, i, -EXACT, EXACT)
}

/// The integer within `lo..=hi` that the double `f` is, else continue at `miss`. Negative zero
/// is the integer zero.
pub fn integer_within(fb: &mut FunctionBuilder<'_>, f: Value, lo: i64, hi: i64, miss: Block) -> Value {
    let i = fb.index_from_f64(f, Type::I64, miss);
    let ok = within(fb, i, lo, hi);
    fb.guard(ok, miss);
    i
}

/// Whether the magnitude of the double `v` is below `limit` (false for NaN).
pub fn magnitude_below(fb: &mut FunctionBuilder<'_>, v: Value, limit: f64) -> Value {
    let size = fb.unary(UnaryOp::Fabs, v);
    let limit = fb.f64const(limit);
    fb.fcmp(FloatCC::Lt, size, limit)
}

/// The double `v` truncated to the integer type `to`, else continue at `miss` where it does not
/// fit (or is NaN).
// Only the lowering of Lumen IR uses it.
#[cfg_attr(not(feature = "aot-dynamic-lowering"), allow(dead_code))]
pub fn float_to_int(fb: &mut FunctionBuilder<'_>, v: Value, to: Type, miss: Block) -> Value {
    let limit = if to == Type::I64 { 9.2e18 } else { 2147483648.0 };
    let fits = magnitude_below(fb, v, limit);
    fb.guard(fits, miss);
    fb.convert(ConvOp::ToSint, to, v)
}

// ---- truth --------------------------------------------------------------------------------

/// Whether an integer is not zero (I32 0 / 1).
pub fn int_truth(fb: &mut FunctionBuilder<'_>, x: Value) -> Value {
    let ty = fb.func.value_type(x);
    let zero = fb.iconst(ty, 0);
    fb.icmp(IntCC::Ne, x, zero)
}

/// Whether a float is not zero, and with `nan_is_false` not NaN either (I32 0 / 1).
pub fn float_truth(fb: &mut FunctionBuilder<'_>, x: Value, nan_is_false: bool) -> Value {
    let ty = fb.func.value_type(x);
    let zero = zero(fb, ty);
    if nan_is_false {
        let size = fb.unary(UnaryOp::Fabs, x);
        fb.fcmp(FloatCC::Gt, size, zero)
    } else {
        fb.fcmp(FloatCC::Ne, x, zero)
    }
}

// ---- shifts -------------------------------------------------------------------------------

/// Whether a shift count is below the width of the shifted type `ty` (I32 0 / 1). Machine
/// shifts reduce the count modulo the width; a language that does not needs this test.
pub fn shift_count_in_range(fb: &mut FunctionBuilder<'_>, ty: Type, count: Value) -> Value {
    let counted = fb.func.value_type(count);
    let max = fb.iconst(counted, i64::from(ty.bits() - 1));
    fb.icmp(IntCC::Ule, count, max)
}

// ---- counting loops -----------------------------------------------------------------------

/// Whether a loop with this step counts up (I32 0 / 1), on integers or floats.
pub fn counts_up(fb: &mut FunctionBuilder<'_>, step: Value) -> Value {
    let ty = fb.func.value_type(step);
    let zero = zero(fb, ty);
    if ty.is_float() { fb.fcmp(FloatCC::Gt, step, zero) } else { fb.icmp(IntCC::Sgt, step, zero) }
}

/// Whether a loop with this step counts down.
// Only the lowering of Lumen IR uses it.
#[cfg_attr(not(feature = "aot-dynamic-lowering"), allow(dead_code))]
pub fn counts_down(fb: &mut FunctionBuilder<'_>, step: Value) -> Value {
    let ty = fb.func.value_type(step);
    let zero = zero(fb, ty);
    if ty.is_float() { fb.fcmp(FloatCC::Lt, step, zero) } else { fb.icmp(IntCC::Slt, step, zero) }
}

/// Whether the index `i` has not passed `limit` in the direction of the step: `i <= limit`
/// when counting `up`, else `i >= limit` (`<` and `>` unless `inclusive`).
pub fn before_limit(fb: &mut FunctionBuilder<'_>, up: Value, i: Value, limit: Value, inclusive: bool) -> Value {
    let [below, above] = if fb.func.value_type(i).is_float() {
        let cc = if inclusive { [FloatCC::Le, FloatCC::Ge] } else { [FloatCC::Lt, FloatCC::Gt] };
        cc.map(|cc| fb.fcmp(cc, i, limit))
    } else {
        let cc = if inclusive { [IntCC::Sle, IntCC::Sge] } else { [IntCC::Slt, IntCC::Sgt] };
        cc.map(|cc| fb.icmp(cc, i, limit))
    };
    fb.select(up, below, above)
}

/// [`before_limit`] for the direction of `step`.
pub fn within_limit(fb: &mut FunctionBuilder<'_>, step: Value, i: Value, limit: Value, inclusive: bool) -> Value {
    let up = counts_up(fb, step);
    before_limit(fb, up, i, limit, inclusive)
}

// ---- elements -----------------------------------------------------------------------------

/// The address of element `index` of `stride`-byte elements at `data`, where `data` is the
/// address `data` loads: continue at `miss` unless `index < count` (unsigned, so a negative
/// index misses too). `index` and `count` have one type; `data` is a pointer, which may be
/// narrower.
pub fn element_address(
    fb: &mut FunctionBuilder<'_>, index: Value, count: Value, stride: i64, miss: Block,
    data: impl FnOnce(&mut FunctionBuilder<'_>) -> Value,
) -> Value {
    fb.guard_in_bounds(index, count, miss);
    let data = data(fb);
    let pointer = fb.func.value_type(data);
    let index = if fb.func.value_type(index) == pointer { index } else { fb.convert(ConvOp::Wrap, pointer, index) };
    fb.scaled_addr(data, index, stride)
}
