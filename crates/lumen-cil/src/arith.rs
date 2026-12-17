//! The numeric semantics of CIL (ECMA-335 III.1.5, III.3): binary and unary arithmetic, shifts,
//! conversions and comparisons on `int32`, `int64`, `native int`, `float32` and `float64`
//! values. The interpreter's extension ops, the slow paths of the core ops and the JIT's helpers
//! all run these.

use lumen_vm::numeric::Extremum;

use crate::corelib::math;
use crate::extops::{conv, math_fn, AOp, Cond};
use crate::value::{Value, W};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArithError {
    DivideByZero,
    Overflow,
    NonFinite,
    /// The operand types are not valid for the operation (invalid IL).
    Invalid,
}

type R = Result<Value, ArithError>;

#[derive(Clone, Copy)]
enum Dom {
    I4,
    I8,
    N,
    R8,
}

fn domain(a: &Value, b: &Value) -> Option<Dom> {
    use Value::*;
    Some(match (a, b) {
        (I4(_), I4(_)) => Dom::I4,
        (I8(_), I8(_)) => Dom::I8,
        // A managed pointer may be represented by its native integer bits.
        // An IL address offset can be an int64 on this 64-bit CIL host.
        (NInt(_), NInt(_) | I4(_) | I8(_)) | (I4(_) | I8(_), NInt(_)) => Dom::N,
        (R4(_) | R8(_), R4(_) | R8(_)) => Dom::R8,
        _ => return None,
    })
}

#[inline]
fn bits(v: &Value) -> i64 {
    v.as_integer().unwrap_or(0)
}

/// `op` on two values of one domain.
pub fn binary(op: AOp, a: &Value, b: &Value) -> R {
    use AOp::*;
    if let (Value::R4(W(x)), Value::R4(W(y))) = (a, b) {
        return Ok(Value::r4(match op {
            Add => x + y,
            Sub => x - y,
            Mul => x * y,
            Div => x / y,
            Rem => x % y,
            Min => Extremum::Min.ieee_f32(*x, *y),
            Max => Extremum::Max.ieee_f32(*x, *y),
            _ => return Err(ArithError::Invalid),
        }));
    }
    if let (Min | Max, Value::R8(x), Value::R8(y)) = (op, a, b) {
        let which = if op == Min { Extremum::Min } else { Extremum::Max };
        return Ok(Value::R8(which.ieee_f64(*x, *y)));
    }
    if matches!(op, Shl | Shr | ShrUn) {
        return shift(op, a, b);
    }
    if let Some(r) = pointer_op(op, a, b) {
        return r;
    }
    // Arithmetic borrows its operands. Only pointer coercion needs a temporary.
    let (left, right);
    let a = if let Value::Ptr(p) = a { left = Value::NInt(*p as i64); &left } else { a };
    let b = if let Value::Ptr(p) = b { right = Value::NInt(*p as i64); &right } else { b };
    let dom = domain(a, b).ok_or(ArithError::Invalid)?;
    match dom {
        Dom::I4 => int_op::<32>(op, bits(a), bits(b)).map(|v| Value::i4(v as i32)),
        Dom::I8 => int_op::<64>(op, bits(a), bits(b)).map(Value::I8),
        Dom::N => int_op::<64>(op, bits(a), bits(b)).map(Value::NInt),
        Dom::R8 => {
            let (x, y) = (a.as_float().unwrap_or(0.0), b.as_float().unwrap_or(0.0));
            float_op(op, x, y).map(Value::R8)
        }
    }
}

/// `ptr + n`, `n + ptr`, `ptr - n` (a pointer) and `ptr - ptr` (a `native int`).
fn pointer_op(op: AOp, a: &Value, b: &Value) -> Option<R> {
    let n = |v: &Value| match v {
        Value::I4(W(x)) => Some(*x as i64),
        Value::NInt(x) | Value::I8(x) => Some(*x),
        _ => None,
    };
    let offset = |p: usize, k: i64| Some(int_op::<64>(op, p as i64, k).map(|r| Value::Ptr(r as usize)));
    match (op, a, b) {
        (AOp::Add | AOp::AddOvfUn, Value::Ptr(p), k) => offset(*p, n(k)?),
        (AOp::Add | AOp::AddOvfUn, k, Value::Ptr(p)) => offset(*p, n(k)?),
        (AOp::Sub | AOp::SubOvfUn, Value::Ptr(p), Value::Ptr(q)) => {
            Some(int_op::<64>(op, *p as i64, *q as i64).map(Value::NInt))
        }
        (AOp::Sub | AOp::SubOvfUn, Value::Ptr(p), k) => offset(*p, n(k)?),
        (AOp::RemUn, Value::Ptr(p), k) => Some(int_op::<64>(op, *p as i64, n(k)?).map(Value::NInt)),
        (AOp::And | AOp::Or | AOp::Xor, Value::Ptr(p), k) => {
            let (x, y) = (*p as i64, n(k)?);
            Some(Ok(Value::NInt(match op {
                AOp::And => x & y,
                AOp::Or => x | y,
                _ => x ^ y,
            })))
        }
        _ => None,
    }
}

fn float_op(op: AOp, x: f64, y: f64) -> Result<f64, ArithError> {
    Ok(match op {
        AOp::Add => x + y,
        AOp::Sub => x - y,
        AOp::Mul => x * y,
        AOp::Div => x / y,
        AOp::Rem => x % y,
        _ => return Err(ArithError::Invalid),
    })
}

/// Integer arithmetic on `W`-bit values held sign-extended in an `i64`; the result is
/// sign-extended likewise.
fn int_op<const W: u32>(op: AOp, x: i64, y: i64) -> Result<i64, ArithError> {
    use AOp::*;
    let wrap = |v: i64| if W == 32 { v as i32 as i64 } else { v };
    let un = |v: i64| if W == 32 { v as u32 as u64 } else { v as u64 };
    let min = if W == 32 { i32::MIN as i64 } else { i64::MIN };
    Ok(match op {
        Add => wrap(x.wrapping_add(y)),
        Sub => wrap(x.wrapping_sub(y)),
        Mul => wrap(x.wrapping_mul(y)),
        Div => {
            if y == 0 {
                return Err(ArithError::DivideByZero);
            }
            if x == min && y == -1 {
                return Err(ArithError::Overflow);
            }
            x / y
        }
        Rem => {
            if y == 0 {
                return Err(ArithError::DivideByZero);
            }
            if x == min && y == -1 {
                return Err(ArithError::Overflow);
            }
            x % y
        }
        DivUn => {
            if y == 0 {
                return Err(ArithError::DivideByZero);
            }
            wrap((un(x) / un(y)) as i64)
        }
        RemUn => {
            if y == 0 {
                return Err(ArithError::DivideByZero);
            }
            wrap((un(x) % un(y)) as i64)
        }
        And => x & y,
        Or => x | y,
        Xor => x ^ y,
        Neg => wrap(x.wrapping_neg()),
        Not => !x,
        AddOvf => {
            let r = x.checked_add(y).ok_or(ArithError::Overflow)?;
            if wrap(r) != r {
                return Err(ArithError::Overflow);
            }
            r
        }
        SubOvf => {
            let r = x.checked_sub(y).ok_or(ArithError::Overflow)?;
            if wrap(r) != r {
                return Err(ArithError::Overflow);
            }
            r
        }
        MulOvf => {
            let r = x.checked_mul(y).ok_or(ArithError::Overflow)?;
            if wrap(r) != r {
                return Err(ArithError::Overflow);
            }
            r
        }
        AddOvfUn => {
            let r = un(x).checked_add(un(y)).ok_or(ArithError::Overflow)?;
            if W == 32 && r > u32::MAX as u64 {
                return Err(ArithError::Overflow);
            }
            wrap(r as i64)
        }
        SubOvfUn => {
            let r = un(x).checked_sub(un(y)).ok_or(ArithError::Overflow)?;
            wrap(r as i64)
        }
        MulOvfUn => {
            let r = un(x).checked_mul(un(y)).ok_or(ArithError::Overflow)?;
            if W == 32 && r > u32::MAX as u64 {
                return Err(ArithError::Overflow);
            }
            wrap(r as i64)
        }
        Min => x.min(y),
        Max => x.max(y),
        Abs | IsNaN | ToBits | FromBits | Math | CkFinite | Shl | Shr | ShrUn => return Err(ArithError::Invalid),
    })
}

fn shift(op: AOp, a: &Value, count: &Value) -> R {
    let n = count.as_integer().ok_or(ArithError::Invalid)?;
    match a {
        Value::I4(W(x)) => {
            let n = (n & 31) as u32;
            Ok(Value::i4(match op {
                AOp::Shl => x.wrapping_shl(n),
                AOp::Shr => x.wrapping_shr(n),
                _ => ((*x as u32) >> n) as i32,
            }))
        }
        Value::I8(x) | Value::NInt(x) => {
            let n = (n & 63) as u32;
            let r = match op {
                AOp::Shl => x.wrapping_shl(n),
                AOp::Shr => x.wrapping_shr(n),
                _ => ((*x as u64) >> n) as i64,
            };
            Ok(if matches!(a, Value::I8(_)) { Value::I8(r) } else { Value::NInt(r) })
        }
        Value::Ptr(p) => shift(op, &Value::NInt(*p as i64), count),
        _ => Err(ArithError::Invalid),
    }
}

pub fn unary(op: AOp, a: &Value) -> R {
    match (op, a) {
        (AOp::CkFinite, Value::R4(W(x))) if x.is_finite() => return Ok(Value::r4(*x)),
        (AOp::CkFinite, Value::R8(x)) if x.is_finite() => return Ok(Value::R8(*x)),
        (AOp::CkFinite, Value::R4(_) | Value::R8(_)) => return Err(ArithError::NonFinite),
        (AOp::Abs, Value::R4(W(x))) => return Ok(Value::r4(x.abs())),
        (AOp::Abs, Value::R8(x)) => return Ok(Value::R8(x.abs())),
        (AOp::IsNaN, Value::R4(W(x))) => return Ok(Value::bool(x.is_nan())),
        (AOp::IsNaN, Value::R8(x)) => return Ok(Value::bool(x.is_nan())),
        (AOp::ToBits, Value::R4(W(x))) => return Ok(Value::i4(x.to_bits() as i32)),
        (AOp::ToBits, Value::R8(x)) => return Ok(Value::I8(x.to_bits() as i64)),
        (AOp::FromBits, Value::I4(W(x))) => return Ok(Value::r4(f32::from_bits(*x as u32))),
        (AOp::FromBits, Value::I8(x)) => return Ok(Value::R8(f64::from_bits(*x as u64))),
        _ => {}
    }
    match a {
        Value::I4(W(x)) => int_op::<32>(op, *x as i64, 0).map(|v| Value::i4(v as i32)),
        Value::I8(x) => int_op::<64>(op, *x, 0).map(Value::I8),
        Value::NInt(x) => int_op::<64>(op, *x, 0).map(Value::NInt),
        Value::R4(W(x)) if op == AOp::Neg => Ok(Value::r4(-*x)),
        Value::R8(x) if op == AOp::Neg => Ok(Value::R8(-*x)),
        Value::Ptr(p) => unary(op, &Value::NInt(*p as i64)),
        _ => Err(ArithError::Invalid),
    }
}

/// A function of one float, as `System.MathF` and `System.Math` name it.
pub struct MathFn {
    pub name: &'static str,
    pub single: fn(f32) -> f32,
    pub double: fn(f64) -> f64,
    /// [`MathFn::single`] on the bits of its operand and result, for native code.
    pub bits: extern "C" fn(u32) -> u32,
}

macro_rules! math {
    ($($name:literal $single:ident $double:ident,)*) => {
        /// The functions of [`AOp::Math`].
        pub const MATH: &[MathFn] = &[$(MathFn {
            name: $name,
            single: math::$single,
            double: math::$double,
            bits: {
                extern "C" fn bits(x: u32) -> u32 {
                    math::$single(f32::from_bits(x)).to_bits()
                }
                bits
            },
        },)*];
    };
}

math! {
    "Sqrt" sqrtf sqrt,
    "Floor" floorf floor,
    "Ceiling" ceilf ceil,
    "Sin" sinf sin,
    "Cos" cosf cos,
    "Tan" tanf tan,
    "Asin" asinf asin,
    "Acos" acosf acos,
    "Atan" atanf atan,
    "Exp" expf exp,
    "Log" logf log,
    "Log2" log2f log2,
    "Log10" log10f log10,
}

/// Run an [`ARITH`](crate::extops::ARITH) op.
pub fn arith(op: AOp, aux: u32, a: &Value, b: &Value) -> R {
    if op == AOp::Math {
        let f = MATH.get(math_fn(aux)).ok_or(ArithError::Invalid)?;
        return match a {
            Value::R4(W(x)) => Ok(Value::r4((f.single)(*x))),
            Value::R8(x) => Ok(Value::R8((f.double)(*x))),
            _ => Err(ArithError::Invalid),
        };
    }
    if op.is_unary() {
        unary(op, a)
    } else {
        binary(op, a, b)
    }
}

/// The source as an exact integer (`un`: unsigned interpretation of its width) or a float.
enum Src {
    Int(i128),
    Float(f64),
}

fn source(v: &Value, un: bool) -> Result<Src, ArithError> {
    Ok(match v {
        Value::I4(W(x)) => Src::Int(if un { *x as u32 as i128 } else { *x as i128 }),
        Value::I8(x) | Value::NInt(x) => Src::Int(if un { *x as u64 as i128 } else { *x as i128 }),
        Value::R4(W(x)) => Src::Float(*x as f64),
        Value::R8(x) => Src::Float(*x),
        Value::Ptr(p) => Src::Int(if un { *p as i128 } else { *p as i64 as i128 }),
        _ => return Err(ArithError::Invalid),
    })
}

/// Only a conversion that pinned its reference operand may expose the managed
/// address. In particular a mismatched numeric input must still fail.
pub(crate) const REF_SOURCE: u32 = 1 << 10;
/// An implicit ref-to-byref store preserves the pointer tag. An explicit
/// conv.i of the same reference produces a native integer instead.
pub(crate) const REF_AS_PTR: u32 = 1 << 11;

/// The `conv.*` family. `flags` is the aux word of [`CONV`](crate::extops::CONV).
#[inline]
pub fn convert(flags: u32, v: &Value) -> R {
    let target = flags & 0xff;
    // Narrow stores and ordinary integer casts in the interpreter need
    // only the source bits. Keep checked casts on the full range path.
    if target <= conv::U && flags & (conv::OVF | REF_SOURCE) == 0 {
        let bits = match v {
            Value::I4(W(x)) if flags & conv::UN != 0 || matches!(target, conv::U8 | conv::U) => *x as u32 as i64,
            Value::I4(W(x)) => *x as i64,
            Value::I8(x) | Value::NInt(x) => *x,
            Value::Ptr(p) => *p as i64,
            _ => return convert_general(flags, v),
        };
        return Ok(integer_result(target, bits));
    }
    convert_general(flags, v)
}

#[inline(always)]
fn integer_result(target: u32, n: i64) -> Value {
    match target {
        conv::I1 => Value::i4(n as i8 as i32),
        conv::I2 => Value::i4(n as i16 as i32),
        conv::U1 => Value::i4(n as u8 as i32),
        conv::U2 => Value::i4(n as u16 as i32),
        conv::I4 | conv::U4 => Value::i4(n as i32),
        conv::I8 | conv::U8 => Value::I8(n),
        _ => Value::NInt(n),
    }
}

fn convert_general(flags: u32, v: &Value) -> R {
    let target = flags & 0xff;
    let (ovf, un) = (flags & conv::OVF != 0, flags & conv::UN != 0);
    if target == conv::R4 || target == conv::R8 || target == conv::R_UN {
        // Keep the original f32 bits, including the signaling NaN bit,
        // when there is no change in width.
        if let Value::R4(W(x)) = v {
            if target != conv::R8 {
                return Ok(Value::r4(*x));
            }
        }
        let src = source(v, un || target == conv::R_UN)?;
        return Ok(match (target, src) {
            (conv::R4, Src::Int(i)) => Value::r4(i as f32),
            (conv::R4, Src::Float(f)) => Value::r4(f as f32),
            (_, Src::Int(i)) => Value::R8(i as f64),
            (_, Src::Float(f)) => Value::R8(f),
        });
    }
    let (lo, hi): (i128, i128) = match target {
        conv::I1 => (i8::MIN as i128, i8::MAX as i128),
        conv::I2 => (i16::MIN as i128, i16::MAX as i128),
        conv::I4 => (i32::MIN as i128, i32::MAX as i128),
        conv::U1 => (0, u8::MAX as i128),
        conv::U2 => (0, u16::MAX as i128),
        conv::U4 => (0, u32::MAX as i128),
        conv::I8 | conv::I => (i64::MIN as i128, i64::MAX as i128),
        conv::U8 | conv::U => (0, u64::MAX as i128),
        _ => return Err(ArithError::Invalid),
    };
    let addr;
    let v = if flags & REF_SOURCE != 0 {
        if !matches!(v, Value::Null | Value::Obj(_)) {
            return Err(ArithError::Invalid);
        }
        // The managed word points at the method table, unlike the address
        // of the GC allocation that holds the reference count.
        addr = Value::Ptr(crate::heap::ref_word(v));
        if flags & REF_AS_PTR != 0 {
            return Ok(addr);
        }
        &addr
    } else {
        v
    };
    let n: i128 = match source(v, un)? {
        Src::Int(i) => {
            if ovf {
                if i < lo || i > hi {
                    return Err(ArithError::Overflow);
                }
                i
            } else {
                i
            }
        }
        Src::Float(f) => {
            if ovf {
                // i64::MAX and u64::MAX round up in f64. The exclusive
                // upper bound is a power of two and exactly representable.
                let integral = f.trunc();
                if !(lo as f64..(hi + 1) as f64).contains(&integral) {
                    return Err(ArithError::Overflow);
                }
                integral as i128
            } else {
                match target {
                    conv::U8 | conv::U => f as u64 as i128,
                    conv::I8 | conv::I => f as i64 as i128,
                    conv::U4 => f as u32 as i128,
                    conv::I4 => f as i32 as i128,
                    conv::U2 => f as u16 as i128,
                    conv::I2 => f as i16 as i128,
                    conv::U1 => f as u8 as i128,
                    _ => f as i8 as i128,
                }
            }
        }
    };
    Ok(integer_result(target, n as i64))
}

/// [`compare`] of two `int32` values.
#[inline(always)]
pub fn compare_i4(c: Cond, x: i32, y: i32) -> bool {
    let (ux, uy) = (x as u32, y as u32);
    match c {
        Cond::Eq => x == y,
        Cond::Ne => x != y,
        Cond::Lt => x < y,
        Cond::LtUn => ux < uy,
        Cond::Le => x <= y,
        Cond::LeUn => ux <= uy,
        Cond::Gt => x > y,
        Cond::GtUn => ux > uy,
        Cond::Ge => x >= y,
        Cond::GeUn => ux >= uy,
    }
}

/// A comparison for `ceq` / `clt` / `cgt` (and the branches that have no core form).
pub fn compare(c: Cond, a: &Value, b: &Value) -> Result<bool, ArithError> {
    use std::cmp::Ordering::*;
    let un = matches!(c, Cond::LtUn | Cond::LeUn | Cond::GtUn | Cond::GeUn);
    let ord: Option<std::cmp::Ordering> = match (a, b) {
        (Value::R4(_) | Value::R8(_), Value::R4(_) | Value::R8(_)) => {
            a.as_float().and_then(|x| b.as_float().and_then(|y| x.partial_cmp(&y)))
        }
        (Value::I4(_) | Value::I8(_) | Value::NInt(_), Value::I4(_) | Value::I8(_) | Value::NInt(_)) => {
            let (x, y) = (bits(a), bits(b));
            let both32 = matches!((a, b), (Value::I4(_), Value::I4(_)));
            Some(if un {
                if both32 {
                    (x as u32).cmp(&(y as u32))
                } else {
                    (x as u64).cmp(&(y as u64))
                }
            } else {
                x.cmp(&y)
            })
        }
        (Value::Ptr(x), Value::Ptr(y)) => Some(x.cmp(y)),
        (Value::Ptr(x), Value::I4(W(y))) => Some(x.cmp(&(*y as usize))),
        (Value::I4(W(x)), Value::Ptr(y)) => Some((*x as usize).cmp(y)),
        (Value::Ptr(x), Value::NInt(y) | Value::I8(y)) => Some(x.cmp(&(*y as usize))),
        (Value::NInt(x) | Value::I8(x), Value::Ptr(y)) => Some((*x as usize).cmp(y)),
        _ if a.tag() >= crate::value::T_STR || b.tag() >= crate::value::T_STR || a.is_null() || b.is_null() => {
            Some(a.identity().cmp(&b.identity()))
        }
        _ => return Err(ArithError::Invalid),
    };
    let float = matches!(a, Value::R4(_) | Value::R8(_));
    Ok(match ord {
        None => matches!(c, Cond::Ne | Cond::LtUn | Cond::LeUn | Cond::GtUn | Cond::GeUn) && float,
        Some(o) => match c {
            Cond::Eq => o == Equal,
            Cond::Ne => o != Equal,
            Cond::Lt | Cond::LtUn => o == Less,
            Cond::Le | Cond::LeUn => o != Greater,
            Cond::Gt | Cond::GtUn => o == Greater,
            Cond::Ge | Cond::GeUn => o != Less,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn integer_casts_distinguish_sign_extension_from_unsigned_widening() {
        let value = Value::i4(-1);
        assert!(matches!(convert(conv::I8, &value), Ok(Value::I8(-1))));
        assert!(matches!(convert(conv::U8, &value), Ok(Value::I8(0xffff_ffff))));
        assert!(matches!(convert(conv::U, &value), Ok(Value::NInt(0xffff_ffff))));
        assert!(matches!(convert(conv::U8 | conv::OVF, &value), Err(ArithError::Overflow)));
        assert!(matches!(convert(conv::U8 | conv::OVF | conv::UN, &value), Ok(Value::I8(0xffff_ffff))));
        for n in [i32::MIN, -257, -128, -1, 0, 127, 256, 65535, i32::MAX] {
            let v = Value::i4(n);
            assert_eq!(convert(conv::U1, &v).unwrap().as_i4(), Some(n as u8 as i32));
            assert_eq!(convert(conv::I1, &v).unwrap().as_i4(), Some(n as i8 as i32));
            assert_eq!(convert(conv::U2, &v).unwrap().as_i4(), Some(n as u16 as i32));
            assert_eq!(convert(conv::I2, &v).unwrap().as_i4(), Some(n as i16 as i32));
        }
    }

    #[test]
    fn checked_float_conversions_have_exact_exclusive_endpoints() {
        for target in [conv::I8, conv::I, conv::U8, conv::U] {
            let signed = matches!(target, conv::I8 | conv::I);
            let upper = if signed { 9223372036854775808.0_f64 } else { 18446744073709551616.0_f64 };
            let lower = if signed { -upper } else { 0.0 };
            let flags = target | conv::OVF;
            let below = f64::from_bits(upper.to_bits() - 1);
            assert_eq!(convert(flags, &Value::R8(below)).unwrap().as_integer(), Some(below as i128 as i64));
            assert_eq!(convert(flags, &Value::R8(lower)).unwrap().as_integer(), Some(lower as i64));
            assert_eq!(convert(flags, &Value::R8(-0.75)).unwrap().as_integer(), Some(0));
            for f in [upper, lower - 2_199_023_255_552.0, f64::INFINITY, f64::NEG_INFINITY, f64::NAN] {
                assert!(matches!(convert(flags, &Value::R8(f)), Err(ArithError::Overflow)));
                assert!(matches!(convert(flags, &Value::r4(f as f32)), Err(ArithError::Overflow)));
            }
        }
    }

    #[test]
    fn byref_offsets_check_unsigned_overflow_and_accept_wide_counts() {
        let p = Value::Ptr(16);
        assert!(matches!(binary(AOp::Add, &p, &Value::I8(-4)), Ok(Value::Ptr(12))));
        assert!(matches!(binary(AOp::Sub, &p, &Value::Ptr(24)), Ok(Value::NInt(-8))));
        assert!(matches!(binary(AOp::SubOvfUn, &p, &Value::Ptr(24)), Err(ArithError::Overflow)));
        assert!(matches!(binary(AOp::AddOvfUn, &p, &Value::NInt(-1)), Err(ArithError::Overflow)));
        assert!(matches!(binary(AOp::SubOvfUn, &p, &Value::i4(17)), Err(ArithError::Overflow)));
        assert!(compare(Cond::Eq, &Value::Ptr(0), &Value::i4(0)).unwrap());
        assert!(matches!(convert(conv::I, &Value::Null), Err(ArithError::Invalid)));
        assert!(matches!(convert(conv::I | REF_SOURCE, &Value::Null), Ok(Value::NInt(0))));
        assert!(matches!(convert(conv::I | REF_SOURCE | REF_AS_PTR, &Value::Null), Ok(Value::Ptr(0))));
    }

    #[test]
    fn intrinsic_min_max_keep_nan_payloads_and_order_zero() {
        let nan = f32::from_bits(0xffc0_1234);
        for op in [AOp::Min, AOp::Max] {
            for (x, y) in [(nan, 2.0), (2.0, nan), (nan, f32::NAN)] {
                let Value::R4(W(v)) = binary(op, &Value::r4(x), &Value::r4(y)).unwrap() else { panic!() };
                assert_eq!(v.to_bits(), nan.to_bits());
            }
            for (x, y) in [(-0.0, 0.0), (0.0, -0.0)] {
                let Value::R8(v) = binary(op, &Value::R8(x), &Value::R8(y)).unwrap() else { panic!() };
                assert_eq!(v.is_sign_negative(), op == AOp::Min);
            }
        }
        assert_eq!(binary(AOp::Min, &Value::i4(-1), &Value::i4(2)).unwrap().as_i4(), Some(-1));
    }

    #[test]
    fn bit_conversions_preserve_payloads() {
        for bits in [0x8000_0000, 0xffc0_4321, 0x7f80_4321, 0x7f80_0000, 1u32] {
            let f = unary(AOp::FromBits, &Value::i4(bits as i32)).unwrap();
            assert_eq!(unary(AOp::ToBits, &f).unwrap().as_i4(), Some(bits as i32));
            let same = convert(conv::R4, &f).unwrap();
            assert_eq!(unary(AOp::ToBits, &same).unwrap().as_i4(), Some(bits as i32));
            assert_eq!(unary(AOp::IsNaN, &f).unwrap().as_i4(), Some(f32::from_bits(bits).is_nan() as i32));
        }
        let bits = 0xfff8_0000_0000_1234u64 as i64;
        let f = unary(AOp::FromBits, &Value::I8(bits)).unwrap();
        assert_eq!(unary(AOp::ToBits, &f).unwrap().as_integer(), Some(bits));
        assert_eq!(unary(AOp::Abs, &Value::r4(-1.25)).unwrap().as_float(), Some(1.25));
    }
}
