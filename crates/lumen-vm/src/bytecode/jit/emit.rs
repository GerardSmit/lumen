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

/// `x op y` on floats, for the operations that [`float_op`] has. Less zero, a number stays what it is: that is
/// how a language without a conversion of its own writes one.
pub fn float_arith(fb: &mut FunctionBuilder<'_>, op: ArithOp, x: Value, y: Value) -> Option<Value> {
    let operation = float_op(op)?;
    if op == ArithOp::Sub && fb.func.const_bits(y) == Some(0) {
        return Some(x);
    }
    Some(fb.binary(operation, x, y))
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

/// The remainder of two doubles with the sign of the dividend, the divisor a whole number other than
/// zero, both within [`EXACT`]. Anything else continues at `miss`.
pub fn float_rem_whole(fb: &mut FunctionBuilder<'_>, x: Value, y: Value, miss: Block) -> Value {
    let known = fb.func.const_bits(y).map(f64::from_bits);
    let known = known.map(f64::abs).filter(|k| *k >= 1.0 && *k <= REM_EXACT && k.fract() == 0.0);
    let whole = |fb: &FunctionBuilder<'_>, v: Value| fb.func.exact_i32_source(v).is_some() || fb.func.is_rounded(v);
    if whole(fb, x) && (known.is_some() || whole(fb, y)) {
        return whole_rem(fb, x, y, miss);
    }
    let a = fb.unary(UnaryOp::Fabs, x);
    // The multiple of a whole divisor up to the dividend and what is left of that are exact. The
    // quotient may have been rounded up to the next whole number, or down by an inexact reciprocal.
    let r = match known {
        Some(k) if k.to_bits() << 12 == 0 => {
            let part = fb.f64const(k.recip());
            let q = fb.binary(BinaryOp::Fmul, a, part);
            rem_after(fb, a, q, k)
        }
        Some(k) => {
            let limit = fb.f64const(REM_EXACT);
            let safe = fb.fcmp(FloatCC::Le, a, limit);
            fb.guard(safe, miss);
            let part = fb.f64const(k.recip());
            let q = fb.binary(BinaryOp::Fmul, a, part);
            let r = rem_after(fb, a, q, k);
            let (zero, size) = (fb.f64const(0.0), fb.f64const(k));
            let (below, above) = (fb.fcmp(FloatCC::Lt, r, zero), fb.fcmp(FloatCC::Ge, r, size));
            let (more, less) = (fb.binary(BinaryOp::Fadd, r, size), fb.binary(BinaryOp::Fsub, r, size));
            let r = fb.select(below, more, r);
            fb.select(above, less, r)
        }
        None => {
            let b = fb.unary(UnaryOp::Fabs, y);
            let (zero, limit) = (fb.f64const(0.0), fb.f64const(REM_EXACT));
            let mut tests = vec![fb.fcmp(FloatCC::Le, a, limit), fb.fcmp(FloatCC::Le, b, limit), fb.fcmp(FloatCC::Ne, b, zero)];
            if !whole(fb, y) {
                let integer = fb.unary(UnaryOp::Trunc, b);
                tests.push(fb.fcmp(FloatCC::Eq, b, integer));
            }
            let safe = all(fb, &tests);
            fb.guard(safe, miss);
            let q = fb.binary(BinaryOp::Fdiv, a, b);
            let n = fb.unary(UnaryOp::Trunc, q);
            let up = fb.binary(BinaryOp::Fmul, n, b);
            let r = fb.binary(BinaryOp::Fsub, a, up);
            let below = fb.fcmp(FloatCC::Lt, r, zero);
            let more = fb.binary(BinaryOp::Fadd, r, b);
            fb.select(below, more, r)
        }
    };
    fb.binary(BinaryOp::Fcopysign, r, x)
}

/// Up to this the quotient of a double and a whole number is less than one from the exact one.
const REM_EXACT: f64 = (1u64 << 51) as f64;

/// `a - trunc(q) * k`.
fn rem_after(fb: &mut FunctionBuilder<'_>, a: Value, q: Value, k: f64) -> Value {
    let n = fb.unary(UnaryOp::Trunc, q);
    let k = fb.f64const(k);
    let up = fb.binary(BinaryOp::Fmul, n, k);
    fb.binary(BinaryOp::Fsub, a, up)
}

/// [`float_rem_whole`] of two whole numbers, as the integer remainder does it.
fn whole_rem(fb: &mut FunctionBuilder<'_>, x: Value, y: Value, miss: Block) -> Value {
    // Prove the conversion safe before issuing it. This avoids two
    // saturating conversions and their NaN and overflow fixups.
    let limit = fb.f64const(EXACT as f64);
    let zero = fb.f64const(0.0);
    let mut tests = vec![fb.fcmp(FloatCC::Ne, y, zero)];
    let pair = [x, y].map(|v| (v, fb.func.exact_i32_source(v)));
    for (v, source) in pair {
        if source.is_none() {
            let magnitude = fb.unary(UnaryOp::Fabs, v);
            tests.push(fb.fcmp(FloatCC::Le, magnitude, limit));
        }
    }
    let safe = all(fb, &tests);
    fb.guard(safe, miss);
    let [xi, yi] = pair.map(|(v, source)| match source {
        Some(i) => fb.convert(ConvOp::Sext, Type::I64, i),
        None => fb.convert(ConvOp::ToSint, Type::I64, v),
    });
    let r = fb.binary(BinaryOp::Srem, xi, yi);
    let rf = fb.convert(ConvOp::FromSint, Type::F64, r);
    // Srem already takes the dividend's sign except for exact multiples.
    fb.binary(BinaryOp::Fcopysign, rf, x)
}

/// `x % y` as C's `fmod` has it.
pub extern "C" fn float_rem(x: f64, y: f64) -> f64 {
    x % y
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
    let i = if hi == i64::MAX { fb.integer_from_f64(f, Type::I64, miss) } else { fb.index_from_f64(f, Type::I64, miss) };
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

/// The value of `ToInt32Modulo` of `v` that is plain from where `v` comes from.
fn plain_i32(fb: &mut FunctionBuilder<'_>, v: Value) -> Option<Value> {
    use lumen_codegen::{eval, InstData, ValueDef};
    if let Some(bits) = fb.func.i32_roundtrip(v, ConvOp::ToInt32Modulo) { return Some(bits); }
    let ValueDef::Result(inst, 0) = fb.func.values[fb.func.resolve(v).index()].def else { return None };
    let InstData::F64const { bits } = *fb.func.inst(inst) else { return None };
    let n = eval::convert(ConvOp::ToInt32Modulo, Type::F64, Type::I32, bits)?;
    Some(fb.iconst(Type::I32, n as i32 as i64))
}

/// Truncate a double modulo 2^32 in one instruction, whose usual case every backend makes short.
pub fn to_int32(fb: &mut FunctionBuilder<'_>, v: Value) -> Value {
    plain_i32(fb, v).unwrap_or_else(|| fb.convert(ConvOp::ToInt32Modulo, Type::I32, v))
}

/// The number the low 32 bits of the product of two doubles taken as 32-bit integers are.
pub fn wrapping_mul(fb: &mut FunctionBuilder<'_>, x: Value, y: Value) -> Value {
    let z = fb.binary(BinaryOp::Imul, x, y);
    fb.convert(ConvOp::FromSint, Type::F64, z)
}

/// [`to_int32`] with the usual case apart. In range a single signed conversion
/// followed by the low word suffices. Keep the full reduction for large
/// magnitudes, infinities and NaNs off the hot path.
pub fn wrapping_i32(fb: &mut FunctionBuilder<'_>, v: Value) -> Value {
    if let Some(known) = plain_i32(fb, v) {
        return known;
    }
    let fits = magnitude_below(fb, v, 9223372036854775808.0);
    let (fast, slow, join) = (fb.create_block(), fb.create_block(), fb.create_block());
    let result = fb.append_block_param(join, Type::I32);
    fb.brif(fits, fast, &[], slow, &[]);
    fb.switch_to_block(fast);
    let i = fb.convert(ConvOp::ToSint, Type::I64, v);
    let low = fb.convert(ConvOp::Wrap, Type::I32, i);
    fb.jump(join, &[low]);
    fb.switch_to_block(slow);
    fb.mark_cold();
    let wrapped = fb.convert(ConvOp::ToInt32Modulo, Type::I32, v);
    fb.jump(join, &[wrapped]);
    fb.switch_to_block(join);
    result
}

/// The corresponding bit operation on unboxed words of either width.
pub fn bits_op(op: super::Int32Op) -> BinaryOp {
    use super::Int32Op;
    match op {
        Int32Op::And => BinaryOp::Band,
        Int32Op::Or => BinaryOp::Bor,
        Int32Op::Xor => BinaryOp::Bxor,
        Int32Op::Shl => BinaryOp::Ishl,
        Int32Op::Shr => BinaryOp::Sshr,
        Int32Op::UShr => BinaryOp::Ushr,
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
