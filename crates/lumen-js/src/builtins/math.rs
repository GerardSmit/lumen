//! Split out of builtins/mod.rs (behavior-preserving move).

#[cfg(feature = "compiler")]
use std::sync::OnceLock;

#[cfg(feature = "compiler")]
use lumen_vm::bytecode::{F64Op, MathFn, MathTable};
use lumen_vm::numeric::Extremum;

use super::*;
use lumen_common::ecma_math;

#[inline]
fn math_number(i: &mut Interp, v: &Value) -> Result<f64, Value> {
    match v {
        Value::Num(x) => Ok(*x),
        _ => ab(i.to_number(v)),
    }
}

#[inline]
fn math_arg(i: &mut Interp, a: &[Value], index: usize) -> Result<f64, Value> {
    match a.get(index) {
        Some(v) => math_number(i, v),
        None => Ok(f64::NAN),
    }
}

macro_rules! unary_fn {
    ($name:ident, $f:expr) => {
        fn $name(i: &mut Interp, _this: Value, a: &[Value]) -> Result<Value, Value> {
            let x = math_arg(i, a, 0)?;
            Ok(Value::Num($f(x)))
        }
    };
}

/// A function and its native (of `unary_fn`).
macro_rules! pure_fn {
    ($($name:ident, $native:ident, $f:expr;)*) => {$(
        extern "C" fn $name(x: f64) -> f64 {
            $f(x)
        }
        unary_fn!($native, $name);
    )*};
}
unary_fn!(nf_math_sqrt, f64::sqrt);
unary_fn!(nf_math_abs, f64::abs);
unary_fn!(nf_math_floor, f64::floor);
unary_fn!(nf_math_ceil, f64::ceil);
unary_fn!(nf_math_trunc, f64::trunc);
unary_fn!(nf_math_round, |x| ecma_math::round(x, f64::floor));
unary_fn!(nf_math_f16round, lumen_common::buffer::format::f16_round);
pure_fn! {
    sign, nf_math_sign, ecma_math::sign;
    clz32, nf_math_clz32, ecma_math::clz32;
    fround, nf_math_fround, |x: f64| x as f32 as f64;
    cbrt, nf_math_cbrt, f64::cbrt;
    expm1, nf_math_expm1, f64::exp_m1;
    log1p, nf_math_log1p, f64::ln_1p;
    sinh, nf_math_sinh, f64::sinh;
    cosh, nf_math_cosh, f64::cosh;
    tanh, nf_math_tanh, f64::tanh;
    asinh, nf_math_asinh, lumen_common::float::asinh;
    acosh, nf_math_acosh, lumen_common::float::acosh;
    atanh, nf_math_atanh, lumen_common::float::atanh;
    log, nf_math_log, f64::ln;
    log2, nf_math_log2, f64::log2;
    log10, nf_math_log10, f64::log10;
    exp, nf_math_exp, |x| ecma_math::exp(x, f64::exp);
    sin, nf_math_sin, f64::sin;
    cos, nf_math_cos, f64::cos;
    tan, nf_math_tan, f64::tan;
    asin, nf_math_asin, f64::asin;
    acos, nf_math_acos, f64::acos;
    atan, nf_math_atan, f64::atan;
}

#[cfg(feature = "compiler")]
extern "C" fn hypot(x: f64, y: f64) -> f64 {
    ecma_math::hypot(&[x, y], f64::sqrt)
}

macro_rules! pure_fn2 {
    ($($name:ident, $native:ident, $f:expr;)*) => {$(
        extern "C" fn $name(x: f64, y: f64) -> f64 {
            $f(x, y)
        }
        fn $native(i: &mut Interp, _this: Value, a: &[Value]) -> Result<Value, Value> {
            let x = math_arg(i, a, 0)?;
            let y = math_arg(i, a, 1)?;
            Ok(Value::Num($name(x, y)))
        }
    )*};
}
pure_fn2! {
    imul, nf_math_imul, ecma_math::imul;
    pow, nf_math_pow, |x, y| ecma_math::pow(x, y, f64::powf);
    atan2, nf_math_atan2, f64::atan2;
}

fn nf_math_hypot(i: &mut Interp, _this: Value, a: &[Value]) -> Result<Value, Value> {
    lumen_common::float::try_norm(a, |v| math_number(i, v), |xs| ecma_math::hypot(xs, f64::sqrt))
        .map(Value::Num)
}

/// The math operation of the native at address `f`, if it is one of the `Math` functions that
/// compute a Number from one or two Numbers and nothing else.
#[inline]
#[cfg(feature = "compiler")]
pub(crate) fn math_fn(f: usize) -> Option<&'static MathFn> {
    static TABLE: OnceLock<MathTable> = OnceLock::new();
    TABLE.get_or_init(math_table).get(f)
}

#[cfg(feature = "compiler")]
const PURE: &[(&str, NativeFn, F64Op)] = &[
    ("abs", nf_math_abs, F64Op::Abs),
    ("sqrt", nf_math_sqrt, F64Op::Sqrt),
    ("floor", nf_math_floor, F64Op::Floor),
    ("ceil", nf_math_ceil, F64Op::Ceil),
    ("trunc", nf_math_trunc, F64Op::Trunc),
    ("min", nf_math_min, F64Op::Min),
    ("max", nf_math_max, F64Op::Max),
    ("round", nf_math_round, F64Op::RoundHalfUp),
    ("sign", nf_math_sign, F64Op::Call(sign)),
    ("clz32", nf_math_clz32, F64Op::Call(clz32)),
    ("fround", nf_math_fround, F64Op::Call(fround)),
    ("cbrt", nf_math_cbrt, F64Op::Call(cbrt)),
    ("expm1", nf_math_expm1, F64Op::Call(expm1)),
    ("log1p", nf_math_log1p, F64Op::Call(log1p)),
    ("sinh", nf_math_sinh, F64Op::Call(sinh)),
    ("cosh", nf_math_cosh, F64Op::Call(cosh)),
    ("tanh", nf_math_tanh, F64Op::Call(tanh)),
    ("asinh", nf_math_asinh, F64Op::Call(asinh)),
    ("acosh", nf_math_acosh, F64Op::Call(acosh)),
    ("atanh", nf_math_atanh, F64Op::Call(atanh)),
    ("log", nf_math_log, F64Op::Call(log)),
    ("log2", nf_math_log2, F64Op::Call(log2)),
    ("log10", nf_math_log10, F64Op::Call(log10)),
    ("exp", nf_math_exp, F64Op::Call(exp)),
    ("sin", nf_math_sin, F64Op::Call(sin)),
    ("cos", nf_math_cos, F64Op::Call(cos)),
    ("tan", nf_math_tan, F64Op::Call(tan)),
    ("asin", nf_math_asin, F64Op::Call(asin)),
    ("acos", nf_math_acos, F64Op::Call(acos)),
    ("atan", nf_math_atan, F64Op::Call(atan)),
    ("imul", nf_math_imul, F64Op::WrapMul),
    ("pow", nf_math_pow, F64Op::Call2(pow)),
    ("atan2", nf_math_atan2, F64Op::Call2(atan2)),
    ("hypot", nf_math_hypot, F64Op::Call2(hypot)),
];

#[cfg(feature = "compiler")]
fn math_table() -> MathTable {
    let mut fns: Vec<(usize, MathFn)> = PURE
        .iter()
        .map(|&(_, f, op)| {
            let many = matches!(op, F64Op::Min | F64Op::Max);
            // `hypot` takes any number of them too, but is no fold of its form for two.
            let spare = !many && f as usize != nf_math_hypot as NativeFn as usize;
            (f as usize, MathFn { many, spare, ..MathFn::new(op) })
        })
        .collect();
    // Number(x) of a number is x; any other argument takes the call, which converts.
    fns.push((super::primitives::nf_number as NativeFn as usize, MathFn::new(F64Op::Copy).bools().spare()));
    fns.push((super::primitives::nf_number_is_integer as NativeFn as usize, MathFn::new(F64Op::Whole).boolean().spare()));
    MathTable::new(&fns)
}

#[inline]
fn math_extremum(i: &mut Interp, args: &[Value], op: Extremum) -> Result<Value, Value> {
    let result = match args {
        [] => op.identity_f64(),
        [Value::Num(x), Value::Num(y)] => op.ieee_f64(*x, *y),
        [Value::Num(x), Value::Num(y), Value::Num(z)] => op.ieee_f64(op.ieee_f64(*x, *y), *z),
        [first, rest @ ..] => {
            // ToNumber every argument in order, even after a NaN.
            let mut best = math_number(i, first)?;
            for v in rest {
                best = op.ieee_f64(best, math_number(i, v)?);
            }
            best
        }
    };
    Ok(Value::Num(if result.is_nan() { f64::NAN } else { result }))
}

fn nf_math_max(i: &mut Interp, _this: Value, a: &[Value]) -> Result<Value, Value> {
    math_extremum(i, a, Extremum::Max)
}

fn nf_math_min(i: &mut Interp, _this: Value, a: &[Value]) -> Result<Value, Value> {
    math_extremum(i, a, Extremum::Min)
}

pub(crate) const MATH_CONSTANTS: &[(&str, f64)] = &[
    ("E", std::f64::consts::E),
    ("LN10", std::f64::consts::LN_10),
    ("LN2", std::f64::consts::LN_2),
    ("LOG10E", std::f64::consts::LOG10_E),
    ("LOG2E", std::f64::consts::LOG2_E),
    ("PI", std::f64::consts::PI),
    ("SQRT1_2", std::f64::consts::FRAC_1_SQRT_2),
    ("SQRT2", std::f64::consts::SQRT_2),
];

pub(super) fn install_math(it: &mut Interp) {
    let math = it.new_object();
    // The Math constants are { writable:false, enumerable:false, configurable:false }.
    for &(name, val) in MATH_CONSTANTS {
        math.borrow_mut()
            .props
            .insert(name, Property::data(Value::Num(val), false, false, false));
    }
    // Math[@@toStringTag] = "Math" (non-writable, non-enumerable, configurable).
    if let Some(key) = well_known_key(it, "toStringTag") {
        math.borrow_mut()
            .props
            .insert(key, Property::data(Value::str("Math"), false, false, true));
    }
    it.def_method(&math, "abs", 1, nf_math_abs);
    it.def_method(&math, "floor", 1, nf_math_floor);
    it.def_method(&math, "ceil", 1, nf_math_ceil);
    it.def_method(&math, "round", 1, nf_math_round);
    it.def_method(&math, "trunc", 1, nf_math_trunc);
    it.def_method(&math, "sqrt", 1, nf_math_sqrt);
    it.def_method(&math, "cbrt", 1, nf_math_cbrt);
    it.def_method(&math, "sign", 1, nf_math_sign);
    it.def_method(&math, "expm1", 1, nf_math_expm1);
    it.def_method(&math, "log1p", 1, nf_math_log1p);
    it.def_method(&math, "sinh", 1, nf_math_sinh);
    it.def_method(&math, "cosh", 1, nf_math_cosh);
    it.def_method(&math, "tanh", 1, nf_math_tanh);
    it.def_method(&math, "asinh", 1, nf_math_asinh);
    it.def_method(&math, "acosh", 1, nf_math_acosh);
    it.def_method(&math, "atanh", 1, nf_math_atanh);
    it.def_method(&math, "fround", 1, nf_math_fround);
    it.def_method(&math, "f16round", 1, nf_math_f16round);
    it.def_method(&math, "clz32", 1, nf_math_clz32);
    it.def_method(&math, "sumPrecise", 1, |i, _t, a| {
        // Iterate the argument, requiring every element to be a Number; compute the correctly
        // rounded sum. Infinities dominate (mixed signs → NaN), any NaN → NaN, empty → -0.
        let (iter, next) = ab(i.get_iterator(&arg(a, 0)))?;
        let mut finite: Vec<f64> = Vec::new();
        let (mut pos_inf, mut neg_inf, mut nan) = (false, false, false);
        loop {
            let item = match ab(i.iterator_step(&iter, &next))? {
                Some(v) => v,
                None => break,
            };
            match item {
                Value::Num(n) => {
                    if n.is_nan() {
                        nan = true;
                    } else if n.is_infinite() {
                        if n > 0.0 {
                            pos_inf = true;
                        } else {
                            neg_inf = true;
                        }
                    } else {
                        finite.push(n);
                    }
                }
                _ => {
                    i.iterator_close(&iter);
                    return Err(i.make_error("TypeError", "Math.sumPrecise: not a number"));
                }
            }
        }
        let result = if pos_inf && neg_inf || nan {
            f64::NAN
        } else if pos_inf {
            f64::INFINITY
        } else if neg_inf {
            f64::NEG_INFINITY
        } else if finite.iter().all(|x| *x == 0.0 && x.is_sign_negative()) {
            -0.0
        } else {
            match lumen_common::float::fsum(&finite) {
                Ok(s) => s,
                Err(_) => {
                    // The exact-summation partials transiently overflowed. Retry on values scaled
                    // by a power of two (exact, so the correctly rounded result is unchanged)
                    // centred near 2^500, then scale back: a genuine overflow becomes ±Infinity.
                    let max_abs = finite.iter().map(|x| x.abs()).fold(0.0_f64, f64::max);
                    let scale_exp = max_abs.log2().floor() as i32 - 500;
                    let down = 2f64.powi(-scale_exp);
                    let up = 2f64.powi(scale_exp);
                    let scaled: Vec<f64> = finite.iter().map(|&x| x * down).collect();
                    lumen_common::float::fsum(&scaled).unwrap_or(f64::NAN) * up
                }
            }
        };
        Ok(Value::Num(result))
    });
    it.def_method(&math, "hypot", 2, nf_math_hypot);
    it.def_method(&math, "imul", 2, nf_math_imul);
    it.def_method(&math, "random", 0, nf_math_random);
    it.def_method(&math, "log", 1, nf_math_log);
    it.def_method(&math, "log2", 1, nf_math_log2);
    it.def_method(&math, "log10", 1, nf_math_log10);
    it.def_method(&math, "exp", 1, nf_math_exp);
    it.def_method(&math, "sin", 1, nf_math_sin);
    it.def_method(&math, "cos", 1, nf_math_cos);
    it.def_method(&math, "tan", 1, nf_math_tan);
    it.def_method(&math, "atan", 1, nf_math_atan);
    it.def_method(&math, "asin", 1, nf_math_asin);
    it.def_method(&math, "acos", 1, nf_math_acos);
    it.def_method(&math, "pow", 2, nf_math_pow);
    it.def_method(&math, "atan2", 2, nf_math_atan2);
    it.def_method(&math, "max", 2, nf_math_max);
    it.def_method(&math, "min", 2, nf_math_min);
    set_to_string_tag(it, &math, "Math");
    set_builtin(&it.global, "Math", Value::Obj(math));
}

pub(super) fn nf_math_random(_i: &mut Interp, _t: Value, _a: &[Value]) -> Result<Value, Value> {
    Ok(Value::Num(next_random()))
}
