use crate::math::functions as libm;
use super::*;
use crate::numeric::Extremum;
use lumen_common::ecma_math;

#[cfg_attr(not(feature = "aot-specialize"), inline(never))]
#[cfg_attr(feature = "aot-specialize", inline(always))]
pub(in crate::managed::dynamic) fn call(ctx: &Context, id: Intrinsic, args: &[Value]) -> Res<Value> {
    use Intrinsic as I;
    match id {
        I::Floor => integral(ctx, args, libm::floor),
        I::Ceil => integral(ctx, args, libm::ceil),
        I::Truncate => integral(ctx, args, libm::trunc),
        I::Round => round(ctx, args, false),
        I::RoundAway => integral(ctx, args, libm::round),
        I::Degrees => scaled(ctx, args, 180.0 / core::f64::consts::PI),
        I::Radians => scaled(ctx, args, core::f64::consts::PI / 180.0),
        I::RandomNext => random(ctx, args),
        I::RandomSeed => {
            let seed = small_int(num_arg(ctx, args, 0)?);
            ctx.state().random.set(lumen_common::pcg::seeded(i64::from(seed) as u64));
            Ok(Value::NIL)
        }
        I::RoundEven => round(ctx, args, true),
        I::Abs => abs(ctx, args),
        I::Min => extremum(ctx, args, Extremum::Min),
        I::Max => extremum(ctx, args, Extremum::Max),
        I::Sign => sign(ctx, args),
        I::IsNan => Ok(Value::bool(arg(args, 0).as_num().is_some_and(f64::is_nan))),
        I::IsFinite => Ok(Value::bool(arg(args, 0).as_num().is_some_and(f64::is_finite))),
        I::IsInfinite => Ok(Value::bool(arg(args, 0).as_num().is_some_and(f64::is_infinite))),
        I::Remap => {
            let n: Res<Vec<f64>> = (0..5).map(|i| num_arg(ctx, args, i)).collect();
            let n = n?;
            real(ctx, &n, n[3] + (n[0] - n[1]) * (n[4] - n[3]) / (n[2] - n[1]))
        }
        I::IsInteger => Ok(Value::bool(is_integer(&arg(args, 0)))),
        I::IsSafeInteger => {
            let v = arg(args, 0);
            let magnitude = match v.tag() {
                abi::INT | abi::INT32 => ctx.to_int(&v)?.unsigned_abs() as f64,
                _ => v.as_num().map_or(f64::INFINITY, libm::fabs),
            };
            Ok(Value::bool(is_integer(&v) && magnitude < 9_007_199_254_740_992.0))
        }
        I::DivMod => div_mod(ctx, args),
        I::Modf => modf(ctx, args),
        I::SplitWhole => {
            let x = num_arg(ctx, args, 0)?;
            let whole = libm::trunc(x);
            let fraction = if x.is_infinite() { libm::copysign(0.0, x) } else { x - whole };
            give_all(ctx, [Value::num(whole), Value::num(fraction)])
        }
        I::Frexp => frexp(ctx, args),
        I::Ldexp => {
            let n = int_arg(ctx, args, 1)?.clamp(-5000, 5000) as i32;
            real(ctx, &[num_arg(ctx, args, 0)?], libm::ldexp(num_arg(ctx, args, 0)?, n))
        }
        I::Clamp => clamp(ctx, args),
        I::Lerp => {
            let (a, b, t) = (num_arg(ctx, args, 0)?, num_arg(ctx, args, 1)?, num_arg(ctx, args, 2)?);
            real(ctx, &[a, b, t], a + (b - a) * t)
        }
        I::Log => log(ctx, args),
        I::Log2 => log_with(ctx, args, libm::log2),
        I::Log10 => log_with(ctx, args, libm::log10),
        I::Pow => pow(ctx, args),
        I::Hypot => hypot(ctx, args),
        I::Atan2 => binary(ctx, args, libm::atan2),
        I::Fmod => binary(ctx, args, lumen_common::arithmetic::fmod),
        I::Sqrt => unary(ctx, args, libm::sqrt),
        I::Sin => unary(ctx, args, libm::sin),
        I::Cos => unary(ctx, args, libm::cos),
        I::Tan => unary(ctx, args, libm::tan),
        I::Asin => unary(ctx, args, libm::asin),
        I::Acos => unary(ctx, args, libm::acos),
        I::Atan => unary(ctx, args, libm::atan),
        I::Exp => unary(ctx, args, |x| ecma_math::exp(x, libm::exp)),
        I::Cbrt => unary(ctx, args, libm::cbrt),
        I::Sinh => unary(ctx, args, libm::sinh),
        I::Cosh => unary(ctx, args, libm::cosh),
        I::Tanh => unary(ctx, args, libm::tanh),
        I::Expm1 => unary(ctx, args, libm::expm1),
        I::Log1p => log_domain(ctx, args, libm::log1p, -1.0),
        I::Asinh => unary(ctx, args, libm::asinh),
        I::Acosh => unary(ctx, args, libm::acosh),
        I::Atanh => unary(ctx, args, libm::atanh),
        I::Copysign => Ok(Value::num(libm::copysign(num_arg(ctx, args, 0)?, num_arg(ctx, args, 1)?))),
        I::Nextafter => Ok(Value::num(next_toward(num_arg(ctx, args, 0)?, num_arg(ctx, args, 1)?))),
        I::Remainder => binary(ctx, args, lumen_common::float::remainder),
        I::FloatHex => ctx.new_text(&lumen_common::float::hexfloat::format(num_arg(ctx, args, 0)?)),
        I::FloatFromHex => {
            let text = ctx.display(&arg(args, 0), false)?;
            Ok(lumen_common::float::hexfloat::parse(&text).map_or(Value::NIL, Value::num))
        }
        I::Exp2 => unary(ctx, args, libm::exp2),
        I::Fma => Ok(Value::num(libm::fma(num_arg(ctx, args, 0)?, num_arg(ctx, args, 1)?, num_arg(ctx, args, 2)?))),
        I::Erf => unary(ctx, args, lumen_common::float::erf),
        I::Erfc => unary(ctx, args, lumen_common::float::erfc),
        I::Gamma => special(ctx, args, lumen_common::float::tgamma),
        I::Lgamma => special(ctx, args, lumen_common::float::lgamma),
        I::Fsum => fsum(ctx, args),
        _ => ctx.raise(UNSUPPORTED),
    }
}

/// A result, checked against the rules for NaN and infinite results.
fn real(ctx: &Context, inputs: &[f64], r: f64) -> Res<Value> {
    if ctx.rules().has(Rules::MATH_DOMAIN_ERRORS) {
        if r.is_nan() && !inputs.iter().any(|x| x.is_nan()) { return ctx.raise(abi::DOMAIN); }
        if r.is_infinite() && inputs.iter().all(|x| x.is_finite()) { return ctx.raise(abi::OVERFLOW); }
    }
    Ok(Value::num(r))
}

fn unary(ctx: &Context, args: &[Value], f: fn(f64) -> f64) -> Res<Value> {
    let x = num_arg(ctx, args, 0)?;
    real(ctx, &[x], f(x))
}

fn special(ctx: &Context, args: &[Value], f: fn(f64) -> Result<f64, lumen_common::float::MathError>) -> Res<Value> {
    use lumen_common::float::MathError;
    match f(num_arg(ctx, args, 0)?) {
        Ok(r) => Ok(Value::num(r)),
        Err(e) if ctx.rules().has(Rules::MATH_DOMAIN_ERRORS) => {
            ctx.raise(if e == MathError::Domain { abi::DOMAIN } else { abi::OVERFLOW })
        }
        Err(e) => Ok(Value::num(if e == MathError::Domain { f64::NAN } else { f64::INFINITY })),
    }
}

fn binary(ctx: &Context, args: &[Value], f: fn(f64, f64) -> f64) -> Res<Value> {
    let (x, y) = (num_arg(ctx, args, 0)?, num_arg(ctx, args, 1)?);
    real(ctx, &[x, y], f(x, y))
}

fn scaled(ctx: &Context, args: &[Value], factor: f64) -> Res<Value> {
    let x = num_arg(ctx, args, 0)?;
    real(ctx, &[x], x * factor)
}

fn small_int(x: f64) -> i32 {
    libm::trunc(x).clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32
}

fn random(ctx: &Context, args: &[Value]) -> Res<Value> {
    use lumen_common::pcg;
    let cell = &ctx.state().random;
    let mut state = cell.get();
    let value = match args.len() {
        0 => Value::num(pcg::unit(&mut state)),
        1 => {
            let n = small_int(num_arg(ctx, args, 0)?);
            if n < 1 { return ctx.raise(abi::DOMAIN); }
            int_out(ctx, pcg::up_to(&mut state, n as u32))
        }
        2 => {
            let (low, high) = (small_int(num_arg(ctx, args, 0)?), small_int(num_arg(ctx, args, 1)?));
            match pcg::between(&mut state, low, high) {
                Some(n) => int_out(ctx, i64::from(n)),
                None => return ctx.raise(abi::DOMAIN),
            }
        }
        _ => return ctx.raise(abi::ARITY),
    };
    cell.set(state);
    Ok(value)
}

fn domain_checked(ctx: &Context, bad: bool) -> Res<()> {
    if bad && ctx.rules().has(Rules::MATH_DOMAIN_ERRORS) { ctx.raise(abi::DOMAIN) } else { Ok(()) }
}

fn log_with(ctx: &Context, args: &[Value], f: fn(f64) -> f64) -> Res<Value> {
    let x = num_arg(ctx, args, 0)?;
    domain_checked(ctx, x <= 0.0)?;
    real(ctx, &[x], f(x))
}

fn log(ctx: &Context, args: &[Value]) -> Res<Value> {
    let x = num_arg(ctx, args, 0)?;
    domain_checked(ctx, x <= 0.0)?;
    let Some(base) = opt(args, 1) else { return real(ctx, &[x], libm::log(x)) };
    let base = ctx.to_num(base)?;
    domain_checked(ctx, base <= 0.0 || base == 1.0)?;
    real(ctx, &[x, base], libm::log(x) / libm::log(base))
}

fn pow(ctx: &Context, args: &[Value]) -> Res<Value> {
    let (x, y) = (num_arg(ctx, args, 0)?, num_arg(ctx, args, 1)?);
    domain_checked(ctx, x == 0.0 && y < 0.0)?;
    if ctx.rules().has(Rules::INDEFINITE_POWER) {
        return real(ctx, &[x, y], ecma_math::pow(x, y, libm::pow));
    }
    real(ctx, &[x, y], libm::pow(x, y))
}

fn hypot(ctx: &Context, args: &[Value]) -> Res<Value> {
    if ctx.rules().has(Rules::SCALED_HYPOT) {
        let mut stack = [0.0; 3];
        let mut extra;
        let xs = if args.len() <= stack.len() {
            &mut stack[..args.len()]
        } else {
            extra = alloc::vec![0.0; args.len()];
            extra.as_mut_slice()
        };
        for (i, x) in xs.iter_mut().enumerate() { *x = num_arg(ctx, args, i)?; }
        let result = ecma_math::hypot(xs, libm::sqrt);
        return real(ctx, xs, result);
    }
    let mut acc = 0.0;
    let mut finite = true;
    for i in 0..args.len() {
        let x = num_arg(ctx, args, i)?;
        finite &= x.is_finite();
        acc = libm::hypot(acc, x);
    }
    if finite && acc.is_infinite() { return real(ctx, &[0.0], acc); }
    Ok(Value::num(acc))
}

fn is_integer(v: &Value) -> bool {
    match v.tag() {
        abi::INT | abi::INT32 => true,
        _ => v.as_num().is_some_and(|x| x.is_finite() && libm::trunc(x) == x),
    }
}

/// A rounded double as the language returns it.
fn rounded(ctx: &Context, original: &Value, r: f64) -> Res<Value> {
    if matches!(original.tag(), abi::INT | abi::INT32) { return Ok(original.clone()); }
    let rules = ctx.rules();
    if rules.has(Rules::INTEGRAL_ROUNDING) {
        if r.is_nan() { return ctx.raise(abi::DOMAIN); }
        if r.is_infinite() { return ctx.raise(abi::OVERFLOW); }
        if let Some(i) = fits_int(r) { return Ok(Value::int(i)); }
    }
    Ok(Value::num(r))
}

fn integral(ctx: &Context, args: &[Value], f: fn(f64) -> f64) -> Res<Value> {
    let v = arg(args, 0);
    if matches!(v.tag(), abi::INT | abi::INT32) { return Ok(v); }
    let x = ctx.to_num(&v)?;
    rounded(ctx, &v, f(x))
}

fn round(ctx: &Context, args: &[Value], even: bool) -> Res<Value> {
    let v = arg(args, 0);
    if let Some(digits) = opt_int(ctx, args, 1)? { return round_digits(ctx, &v, digits); }
    if matches!(v.tag(), abi::INT | abi::INT32) { return Ok(v); }
    let x = ctx.to_num(&v)?;
    let r = if even { libm::roundeven(x) } else { ecma_math::round(x, libm::floor) };
    rounded(ctx, &v, r)
}

/// Round half to even at a decimal position, from the exact value of the number.
fn round_digits(ctx: &Context, v: &Value, digits: i64) -> Res<Value> {
    if let Some(n) = int_value(v) {
        if digits >= 0 { return Ok(v.clone()); }
        let Some(unit) = u32::try_from(digits.unsigned_abs()).ok().and_then(|d| 10i128.checked_pow(d)) else {
            return Ok(Value::int(0));
        };
        let n = i128::from(n);
        let (q, r) = (n.div_euclid(unit), n.rem_euclid(unit));
        let up = r * 2 > unit || (r * 2 == unit && q % 2 != 0);
        let out = (q + i128::from(up)) * unit;
        return match i64::try_from(out) {
            Ok(i) => Ok(Value::int(i)),
            Err(_) => ctx.raise(abi::OVERFLOW),
        };
    }
    let x = ctx.to_num(v)?;
    if !x.is_finite() || digits > 340 { return Ok(Value::num(x)); }
    if digits >= 0 {
        let text = alloc::format!("{:.*}", digits as usize, x);
        return Ok(Value::num(text.parse::<f64>().unwrap_or(x)));
    }
    let unit = libm::pow(10.0, -digits as f64);
    if !unit.is_finite() { return Ok(Value::num(0.0 * x)); }
    Ok(Value::num(libm::roundeven(x / unit) * unit))
}

fn int_value(v: &Value) -> Option<i64> {
    matches!(v.tag(), abi::INT | abi::INT32).then(|| v.word().bits as i64)
}

/// An integer with the representation of the original operand.
fn like(original: &Value, n: i64) -> Value {
    if original.tag() == abi::INT32 { Value::plain(Word::int32(n as i32)) } else { Value::int(n) }
}

fn abs(ctx: &Context, args: &[Value]) -> Res<Value> {
    let v = arg(args, 0);
    if v.table_kind() == Some(abi::OBJECT) {
        if let Some(role) = ctx.hook(&v, Hook::Abs) { return ctx.call_value(&role, vec![v]); }
    }
    if let Some(n) = int_value(&v) {
        if n == i64::MIN && ctx.rules().has(Rules::CHECKED_INTEGERS) { return ctx.raise(abi::OVERFLOW); }
        return Ok(like(&v, n.wrapping_abs()));
    }
    Ok(Value::num(libm::fabs(ctx.to_num(&v)?)))
}

fn sign(ctx: &Context, args: &[Value]) -> Res<Value> {
    let v = arg(args, 0);
    if let Some(n) = int_value(&v) { return Ok(Value::int(n.signum())); }
    Ok(Value::num(ecma_math::sign(ctx.to_num(&v)?)))
}

/// Whether `candidate` replaces `best`: strictly better, NaN first, and
/// negative zero before positive zero.
fn better(ctx: &Context, op: Extremum, best: &Value, candidate: &Value) -> Res<bool> {
    if let (Some(a), Some(b)) = (int_value(best), int_value(candidate)) {
        return Ok(op.ordered(a, b) == b && a != b);
    }
    if let (Some(a), Some(b)) = (best.as_num(), candidate.as_num()) {
        let r = op.ieee_f64(a, b);
        return Ok(r.to_bits() == b.to_bits() && r.to_bits() != a.to_bits());
    }
    ctx.compare(if op == Extremum::Min { CMP_LT } else { CMP_GT }, candidate, best)
}

fn extremum(ctx: &Context, args: &[Value], op: Extremum) -> Res<Value> {
    let only_elements = args.len() == 1 && args[0].table_kind().is_some() && !ctx.rules().has(Rules::OBJECT_PRIMITIVES);
    if ctx.rules().has(Rules::COERCES_TO_NUMBER) && !only_elements
        && (args.is_empty() || args.iter().any(|v| v.as_num().is_none() && int_value(v).is_none()))
    {
        let mut best = if op == Extremum::Min { f64::INFINITY } else { f64::NEG_INFINITY };
        for v in args { best = op.ieee_f64(best, ctx.to_num(v)?); }
        return Ok(Value::num(best));
    }
    // The argument slice already owns a stable view. Only the single
    // iterable form needs to snapshot its elements before comparisons.
    let elements;
    let items = match args {
        [only] if only.table_kind().is_some() || only.is_text() => {
            elements = snapshot(ctx, only)?;
            elements.as_slice()
        }
        _ => args,
    };
    let Some((mut best, rest)) = items.split_first() else { return ctx.raise(abi::DOMAIN) };
    for v in rest {
        if better(ctx, op, best, v)? { best = v; }
    }
    Ok(best.clone())
}

fn clamp(ctx: &Context, args: &[Value]) -> Res<Value> {
    let (x, lo, hi) = (arg(args, 0), arg(args, 1), arg(args, 2));
    if let (Some(v), Some(l), Some(h)) = (int_value(&x), int_value(&lo), int_value(&hi)) {
        return Ok(like(&x, if v < l { l } else if v > h { h } else { v }));
    }
    let (v, l, h) = (ctx.to_num(&x)?, ctx.to_num(&lo)?, ctx.to_num(&hi)?);
    Ok(Value::num(if v < l { l } else if v > h { h } else { v }))
}

fn div_mod(ctx: &Context, args: &[Value]) -> Res<Value> {
    let (a, b) = (arg(args, 0), arg(args, 1));
    let q = ctx.arith(ARITH_IDIV, &a, &b)?;
    let r = ctx.arith(ARITH_MOD, &a, &b)?;
    give_all(ctx, [q, r])
}

fn modf(ctx: &Context, args: &[Value]) -> Res<Value> {
    let x = num_arg(ctx, args, 0)?;
    let whole = libm::trunc(x);
    let fraction = if x.is_infinite() { libm::copysign(0.0, x) } else { x - whole };
    give_all(ctx, [Value::num(fraction), Value::num(whole)])
}

fn frexp(ctx: &Context, args: &[Value]) -> Res<Value> {
    let (m, e) = libm::frexp(num_arg(ctx, args, 0)?);
    give_all(ctx, [Value::num(m), int_out(ctx, i64::from(e))])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extremum_prefers_the_first_on_ties_and_orders_zeros() {
        assert!(Extremum::Min.ieee_f64(0.0, -0.0).is_sign_negative());
        assert_eq!(Extremum::Max.ordered(3i64, 3), 3);
    }
}

fn log_domain(ctx: &Context, args: &[Value], f: fn(f64) -> f64, lowest: f64) -> Res<Value> {
    let x = num_arg(ctx, args, 0)?;
    if ctx.rules().has(Rules::MATH_DOMAIN_ERRORS) && x <= lowest { return ctx.raise(abi::DOMAIN); }
    real(ctx, &[x], f(x))
}

fn fsum(ctx: &Context, args: &[Value]) -> Res<Value> {
    let mut numbers = Vec::new();
    for v in snapshot(ctx, &arg(args, 0))? { numbers.push(ctx.to_num(&v)?); }
    match lumen_common::float::fsum(&numbers) {
        Ok(sum) => Ok(Value::num(sum)),
        Err(lumen_common::float::FsumError::Overflow) => ctx.raise(abi::OVERFLOW),
        Err(lumen_common::float::FsumError::InfMinusInf) => ctx.raise(abi::DOMAIN),
    }
}

fn next_toward(x: f64, y: f64) -> f64 {
    if x.is_nan() || y.is_nan() { return f64::NAN; }
    if x == y { return y; }
    if x == 0.0 { return f64::from_bits(1).copysign(y); }
    let bits = x.to_bits();
    let up = (y > x) == (x > 0.0);
    f64::from_bits(if up { bits + 1 } else { bits - 1 })
}
