//! Decimal arithmetic over the shared `lumen_common::decimal` core. A value crosses the boundary as its
//! scientific text, which keeps the sign, coefficient, exponent and NaN payload exactly.
use super::*;
use lumen_common::decimal::{self as dec, Decimal, Rounding};

type Un = fn(&Decimal, &dec::Context, &mut u32) -> Decimal;
type Bin = fn(&Decimal, &Decimal, &dec::Context, &mut u32) -> Decimal;

#[cfg_attr(not(feature = "aot-specialize"), inline(never))]
#[cfg_attr(feature = "aot-specialize", inline(always))]
pub(super) fn call(ctx: &Context, id: Intrinsic, args: &[Value]) -> Res<Value> {
    match id {
        Intrinsic::DecimalOp => operate(ctx, args),
        _ => ctx.raise(UNSUPPORTED),
    }
}

fn operand(ctx: &Context, args: &[Value], i: usize) -> Res<Decimal> {
    let Some(text) = ctx.text_of(&arg(args, i)) else { return ctx.raise(TYPE) };
    let Ok(text) = core::str::from_utf8(text.bytes()) else { return ctx.raise(TYPE) };
    match Decimal::parse(text) {
        Ok(d) => Ok(d),
        Err(_) => ctx.detail(abi::DOMAIN, "invalid decimal text"),
    }
}

fn arithmetic_context(ctx: &Context, v: &Value) -> Res<dec::Context> {
    if v.is_nil() { return Ok(dec::Context::max()); }
    let fields = snapshot(ctx, v)?;
    let int = |i: usize| -> Res<i64> { ctx.to_int(fields.get(i).unwrap_or(&Value::NIL)) };
    let mut out = dec::Context::max();
    out.prec = int(0)?;
    out.emax = int(1)?;
    out.emin = int(2)?;
    let Some(round) = usize::try_from(int(3)?).ok().and_then(|n| Rounding::ALL.get(n).copied()) else {
        return ctx.detail(abi::DOMAIN, "invalid rounding");
    };
    out.round = round;
    out.clamp = int(4)? != 0;
    out.capitals = int(5)? != 0;
    Ok(out)
}

fn text_of_decimal(ctx: &Context, d: &Decimal, capitals: bool) -> Res<Value> {
    ctx.new_text(&d.to_sci_string(capitals))
}

fn texts_of_integer(ctx: &Context, text: alloc::string::String) -> Res<Value> {
    ctx.new_text(&text)
}

fn pair(ctx: &Context, first: Value, second: Value) -> Res<Value> {
    ctx.new_list(abi::TUPLE, alloc::vec![first, second])
}

fn operate(ctx: &Context, args: &[Value]) -> Res<Value> {
    let op = int_arg(ctx, args, 0)?;
    let dctx = arithmetic_context(ctx, &arg(args, 1))?;
    let capitals = dctx.capitals;
    let mut status = 0u32;
    let unary: Option<Un> = match op {
        10 => Some(Decimal::plus),
        11 => Some(Decimal::minus),
        12 => Some(Decimal::abs),
        13 => Some(Decimal::sqrt),
        14 => Some(Decimal::exp),
        15 => Some(Decimal::ln),
        16 => Some(Decimal::log10),
        20 => Some(Decimal::normalize),
        21 => Some(Decimal::logb),
        23 => Some(Decimal::next_minus),
        24 => Some(Decimal::next_plus),
        37 => Some(Decimal::logical_invert),
        41 => Some(Decimal::fit),
        _ => None,
    };
    let binary: Option<Bin> = match op {
        0 => Some(Decimal::add),
        1 => Some(Decimal::sub),
        2 => Some(Decimal::mul),
        3 => Some(Decimal::div),
        4 => Some(Decimal::divint),
        5 => Some(Decimal::rem),
        6 => Some(Decimal::rem_near),
        8 => Some(Decimal::pow),
        22 => Some(Decimal::scaleb),
        25 => Some(Decimal::next_toward),
        26 => Some(Decimal::compare),
        27 => Some(Decimal::compare_signal),
        28 => Some(Decimal::max),
        29 => Some(Decimal::min),
        30 => Some(Decimal::max_mag),
        31 => Some(Decimal::min_mag),
        34 => Some(Decimal::logical_and),
        35 => Some(Decimal::logical_or),
        36 => Some(Decimal::logical_xor),
        38 => Some(Decimal::rotate),
        39 => Some(Decimal::shift),
        _ => None,
    };
    let result = if let Some(f) = unary {
        f(&operand(ctx, args, 2)?, &dctx, &mut status)
    } else if let Some(f) = binary {
        f(&operand(ctx, args, 2)?, &operand(ctx, args, 3)?, &dctx, &mut status)
    } else {
        match op {
            7 => operand(ctx, args, 2)?.fma(&operand(ctx, args, 3)?, &operand(ctx, args, 4)?, &dctx, &mut status),
            9 => operand(ctx, args, 2)?.pow_mod(&operand(ctx, args, 3)?, &operand(ctx, args, 4)?, &dctx, &mut status),
            17 => operand(ctx, args, 2)?.quantize(&operand(ctx, args, 3)?, dctx.round, &dctx, &mut status),
            18 => operand(ctx, args, 2)?.to_integral_exact(dctx.round, &dctx, &mut status),
            19 => operand(ctx, args, 2)?.to_integral_value(dctx.round, &dctx, &mut status),
            32 => operand(ctx, args, 2)?.compare_total(&operand(ctx, args, 3)?),
            33 => operand(ctx, args, 2)?.compare_total_mag(&operand(ctx, args, 3)?),
            40 => {
                let (q, r) = operand(ctx, args, 2)?.divmod(&operand(ctx, args, 3)?, &dctx, &mut status);
                let (q, r) = (text_of_decimal(ctx, &q, capitals)?, text_of_decimal(ctx, &r, capitals)?);
                return pair(ctx, ctx.new_list(abi::TUPLE, alloc::vec![q, r])?, Value::int(i64::from(status)));
            }
            _ => return query(ctx, op, args, &dctx),
        }
    };
    if status & dec::flag::MALLOC_ERROR != 0 { return ctx.exhausted(); }
    pair(ctx, text_of_decimal(ctx, &result, capitals)?, Value::int(i64::from(status)))
}

fn flags_of(d: &Decimal) -> i64 {
    i64::from(d.is_negative())
        | i64::from(d.is_infinite()) << 1
        | i64::from(d.is_qnan()) << 2
        | i64::from(d.is_snan()) << 3
        | i64::from(d.is_zero()) << 4
        | i64::from(d.is_integer()) << 5
        | i64::from(d.is_even()) << 6
}

fn query(ctx: &Context, op: i64, args: &[Value], dctx: &dec::Context) -> Res<Value> {
    use lumen_common::decimal::Kind;
    if op == 55 {
        let x = num_arg(ctx, args, 2)?;
        return match Decimal::from_f64(x) {
            Ok(d) => text_of_decimal(ctx, &d, dctx.capitals),
            Err(_) => ctx.exhausted(),
        };
    }
    if op == 59 {
        let Some(text) = ctx.text_of(&arg(args, 2)) else { return ctx.raise(TYPE) };
        let Ok(text) = core::str::from_utf8(text.bytes()) else { return Ok(Value::NIL) };
        return match Decimal::parse(text) {
            Ok(d) => text_of_decimal(ctx, &d, dctx.capitals),
            Err(_) => Ok(Value::NIL),
        };
    }
    if op == 60 {
        let Some(spec) = ctx.text_of(&arg(args, 3)) else { return ctx.raise(TYPE) };
        let spec = core::str::from_utf8(spec.bytes()).unwrap_or("");
        let d = operand(ctx, args, 2)?;
        let out = dec::parse_format_spec(spec).and_then(|s| d.format(&s, None, dctx));
        return match out {
            Ok(text) => ctx.new_text(&text),
            Err(dec::FormatError::Overflow) => ctx.detail(abi::OVERFLOW, "format width or precision is too large"),
            Err(dec::FormatError::Invalid) => ctx.detail(abi::DOMAIN, "invalid format specifier"),
            Err(_) => ctx.detail(abi::DOMAIN, "invalid locale grouping"),
        };
    }
    let a = operand(ctx, args, 2)?;
    match op {
        50 => ctx.new_text(dec::class_name(a.number_class(dctx))),
        51 => Ok(Value::bool(a.is_normal(dctx))),
        52 => Ok(Value::bool(a.is_subnormal(dctx))),
        53 => Ok(a.numeric_hash().map_or(Value::NIL, Value::int)),
        54 => Ok(a.to_f64().map_or(Value::NIL, Value::num)),
        56 => match a.as_integer_ratio() {
            Ok((n, d)) => {
                let (n, d) = (texts_of_integer(ctx, n.to_string_radix(10))?, texts_of_integer(ctx, d.to_string_radix(10))?);
                pair(ctx, n, d)
            }
            Err(_) => ctx.exhausted(),
        },
        57 => match a.to_bigint_trunc() {
            Ok(n) => texts_of_integer(ctx, n.to_string_radix(10)),
            Err(_) => ctx.exhausted(),
        },
        58 => match a.to_bigint_rounded(dctx.round) {
            Ok(n) => texts_of_integer(ctx, n.to_string_radix(10)),
            Err(_) => ctx.exhausted(),
        },
        61 => {
            let exponent = match a.kind() {
                Kind::Finite => Value::int(a.exponent()),
                Kind::Infinity => ctx.new_text("F")?,
                Kind::NaN => ctx.new_text("n")?,
                Kind::SNaN => ctx.new_text("N")?,
            };
            let digits = texts_of_integer(ctx, a.coefficient().to_string_radix(10))?;
            ctx.new_list(abi::TUPLE, alloc::vec![Value::int(i64::from(a.is_negative())), digits, exponent])
        }
        62 => Ok(Value::int(flags_of(&a))),
        63 => Ok(Value::int(i64::try_from(a.adjusted()).unwrap_or(i64::MAX))),
        64 => Ok(Value::bool(a.same_quantum(&operand(ctx, args, 3)?))),
        65 => Ok(match a.compare_numeric(&operand(ctx, args, 3)?) {
            Some(order) => Value::int(order as i64),
            None => Value::NIL,
        }),
        66 => ctx.new_text(&a.to_eng_string(dctx.capitals)),
        67 => Ok(Value::int(a.digits() as i64)),
        _ => ctx.raise(UNSUPPORTED),
    }
}
