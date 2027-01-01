use super::*;
use lumen_common::{bitfield, ecma_math};

#[derive(Clone, Copy, PartialEq)]
enum Shift {
    Left,
    Right,
    Arithmetic,
}

#[cfg_attr(not(feature = "aot-specialize"), inline(never))]
#[cfg_attr(feature = "aot-specialize", inline(always))]
pub(super) fn call(ctx: &Context, id: Intrinsic, args: &[Value]) -> Res<Value> {
    use Intrinsic as I;
    match id {
        I::BitAnd => fold(ctx, args, -1, |a, b| a & b).map(|(n, narrow)| wrap(ctx, narrow, n)),
        I::BitOr => fold(ctx, args, 0, |a, b| a | b).map(|(n, narrow)| wrap(ctx, narrow, n)),
        I::BitXor => fold(ctx, args, 0, |a, b| a ^ b).map(|(n, narrow)| wrap(ctx, narrow, n)),
        I::BitTest => {
            let (n, _) = fold(ctx, args, -1, |a, b| a & b)?;
            let n = if ctx.rules().has(Rules::UNSIGNED_BITS) { i64::from(n as u32) } else { n };
            Ok(Value::bool(n != 0))
        }
        I::BitNot => {
            let n = word(ctx, args, 0)?;
            let unsigned = ctx.rules().has(Rules::UNSIGNED_BITS);
            Ok(wrap(ctx, narrow(ctx, &args[..args.len().min(1)]), if unsigned { i64::from(!(n as u32)) } else { !n }))
        }
        I::BitShiftLeft => shift(ctx, args, Shift::Left),
        I::BitShiftRight => shift(ctx, args, Shift::Right),
        I::BitArithmeticShiftRight => shift(ctx, args, Shift::Arithmetic),
        I::BitCountLeadingZeros | I::BitCountTrailingZeros | I::BitPopCount => {
            let n = word(ctx, args, 0)?;
            let narrow = narrow(ctx, &args[..args.len().min(1)]);
            let count = match (id, narrow) {
                (I::BitCountLeadingZeros, true) => (n as u32).leading_zeros(),
                (I::BitCountLeadingZeros, false) => (n as u64).leading_zeros(),
                (I::BitCountTrailingZeros, true) => (n as u32).trailing_zeros(),
                (I::BitCountTrailingZeros, false) => (n as u64).trailing_zeros(),
                (_, true) => (n as u32).count_ones(),
                (_, false) => (n as u64).count_ones(),
            };
            Ok(int_out(ctx, i64::from(count)))
        }
        I::BitExtract | I::BitReplace => {
            let replacing = id == I::BitReplace;
            let n = word(ctx, args, 0)? as u32;
            let value = if replacing { word(ctx, args, 1)? as u32 } else { 0 };
            let at = usize::from(replacing) + 1;
            let width = if args.len() > at + 1 { word(ctx, args, at + 1)? } else { 1 };
            let Ok((position, width)) = bitfield::field(word(ctx, args, at)?, width) else { return ctx.raise(abi::DOMAIN) };
            let r = if replacing { bitfield::replace(n, value, position, width) } else { bitfield::extract(n, position, width) };
            Ok(int_out(ctx, i64::from(r)))
        }
        I::BitRotateLeft | I::BitRotateRight => {
            let n = word(ctx, args, 0)? as u32;
            let by = (word(ctx, args, 1)? as i32 & 31) as u32;
            let r = if id == I::BitRotateLeft { n.rotate_left(by) } else { n.rotate_right(by) };
            Ok(int_out(ctx, i64::from(r)))
        }
        I::BitByteSwap => Ok(int_out(ctx, i64::from((word(ctx, args, 0)? as u32).swap_bytes()))),
        I::MultiplyInt32 => {
            let r = ecma_math::imul(num_arg(ctx, args, 0)?, num_arg(ctx, args, 1)?);
            Ok(if ctx.rules().has(Rules::DOUBLE_NUMBERS) { Value::num(f64::from(r as i32)) }
                else { Value::plain(Word::int32(r as i32)) })
        }
        I::ToFloat32 => {
            let r = num_arg(ctx, args, 0)? as f32;
            Ok(if ctx.rules().has(Rules::DOUBLE_NUMBERS) { Value::num(f64::from(r)) }
                else { Value::plain(Word::float32(r)) })
        }
        I::BitCountLeadingZeros32 => Ok(int_out(ctx, ecma_math::clz32(num_arg(ctx, args, 0)?) as i64)),
        I::TagOf => {
            let v = arg(args, 0);
            let tag = if super::super::text::is_symbol(&v) {
                i64::from(abi::REF) + 1 + i64::from(abi::ON_SYMBOL)
            } else if abi::compound(v.tag()) {
                i64::from(abi::REF) + 1 + i64::from(receiver_kind(&v).unwrap_or(abi::ON_OBJECT))
            } else {
                i64::from(v.tag())
            };
            Ok(int_out(ctx, tag))
        }
        I::UnsignedDivide | I::UnsignedRemainder | I::UnsignedCompare | I::UnsignedToFloat => unsigned(ctx, id, args),
        _ => ctx.raise(UNSUPPORTED),
    }
}

fn unsigned(ctx: &Context, id: Intrinsic, args: &[Value]) -> Res<Value> {
    use Intrinsic as I;
    let a = ctx.to_int(&arg(args, 0))? as u64;
    if id == I::UnsignedToFloat { return Ok(Value::num(a as f64)); }
    let b = ctx.to_int(&arg(args, 1))? as u64;
    match id {
        I::UnsignedCompare => Ok(Value::int(match a.cmp(&b) {
            core::cmp::Ordering::Less => -1,
            core::cmp::Ordering::Equal => 0,
            core::cmp::Ordering::Greater => 1,
        })),
        _ if b == 0 => ctx.raise(abi::ZERO_DIVISION),
        I::UnsignedDivide => Ok(Value::int((a / b) as i64)),
        _ => Ok(Value::int((a % b) as i64)),
    }
}

/// An operand as a 64 bit pattern. Doubles truncate through a 64 bit integer, NaN is 0.
fn word(ctx: &Context, args: &[Value], i: usize) -> Res<i64> {
    let v = arg(args, i);
    if ctx.rules().has(Rules::UNSIGNED_BITS) {
        let x = ctx.to_num(&v)?;
        return Ok(if x.is_nan() { 0 } else { x as i64 });
    }
    ctx.to_int(&v)
}

/// Whether operations run on 32 bits: by rule, or because the operands are 32 bit integers.
fn narrow(ctx: &Context, operands: &[Value]) -> bool {
    ctx.rules().has(Rules::UNSIGNED_BITS)
        || (!operands.is_empty() && operands.iter().all(|v| v.tag() == abi::INT32))
}

fn wrap(ctx: &Context, narrow: bool, n: i64) -> Value {
    if ctx.rules().has(Rules::UNSIGNED_BITS) { int_out(ctx, i64::from(n as u32)) }
    else if narrow { Value::plain(Word::int32(n as i32)) }
    else { Value::int(n) }
}

fn fold(ctx: &Context, args: &[Value], identity: i64, op: fn(i64, i64) -> i64) -> Res<(i64, bool)> {
    let mut acc = identity;
    for i in 0..args.len() { acc = op(acc, word(ctx, args, i)?); }
    Ok((acc, narrow(ctx, args)))
}

fn shift(ctx: &Context, args: &[Value], kind: Shift) -> Res<Value> {
    let rules = ctx.rules();
    let x = word(ctx, args, 0)?;
    let mut n = word(ctx, args, 1)?;
    if rules.has(Rules::UNSIGNED_BITS) {
        let by = n.clamp(i64::from(i32::MIN) + 1, i64::from(i32::MAX)) as i32;
        let r = match kind {
            Shift::Left => bitfield::shift(x as u32, by),
            Shift::Right => bitfield::shift(x as u32, by.wrapping_neg()),
            Shift::Arithmetic => bitfield::arithmetic_shift(x as u32, by),
        };
        return Ok(wrap(ctx, true, i64::from(r)));
    }
    let mut kind = kind;
    if n < 0 {
        if rules.has(Rules::MATH_DOMAIN_ERRORS) { return ctx.raise(abi::DOMAIN); }
        n = n.saturating_neg();
        kind = if kind == Shift::Left { Shift::Right } else { Shift::Left };
    }
    let narrow = narrow(ctx, &args[..args.len().min(1)]);
    let width: i64 = if narrow { 32 } else { 64 };
    let n = n.min(width) as u32;
    let r = match kind {
        Shift::Left if i64::from(n) >= width => 0,
        Shift::Left if narrow => i64::from((x as u32) << n),
        Shift::Left => ((x as u64) << n) as i64,
        Shift::Right if i64::from(n) >= width => 0,
        Shift::Right if narrow => i64::from((x as u32) >> n),
        Shift::Right => ((x as u64) >> n) as i64,
        Shift::Arithmetic if narrow => i64::from((x as i32) >> n.min(31)),
        Shift::Arithmetic => x >> n.min(63),
    };
    Ok(wrap(ctx, narrow, r))
}
