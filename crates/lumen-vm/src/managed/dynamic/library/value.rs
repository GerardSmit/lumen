use crate::math::functions as libm;
use super::*;

const NAMES: [&str; 4] = ["x", "y", "z", "w"];

#[cfg_attr(not(feature = "aot-specialize"), inline(never))]
#[cfg_attr(feature = "aot-specialize", inline(always))]
pub(super) fn call(ctx: &Context, id: Intrinsic, args: &[Value]) -> Res<Value> {
    use Intrinsic as I;
    match id {
        I::ValueNew => create(ctx, args),
        I::ValueJoin => {
            let parts = components(ctx, &arg(args, 0))?;
            let mut out = String::new();
            for (i, n) in parts.iter().enumerate() {
                if i > 0 { out.push_str(", "); }
                out.push_str(&ctx.display(&Value::num(*n), false)?);
            }
            ctx.new_spelled(&out)
        }
        I::ValueDot => {
            let (a, b) = (components(ctx, &arg(args, 0))?, components(ctx, &arg(args, 1))?);
            if a.len() != b.len() { return ctx.raise(TYPE); }
            Ok(Value::num(a.iter().zip(&b).map(|(p, q)| p * q).sum()))
        }
        I::ValueCross => {
            let (a, b) = (components(ctx, &arg(args, 0))?, components(ctx, &arg(args, 1))?);
            if a.len() != 3 || b.len() != 3 { return ctx.raise(TYPE); }
            make(ctx, &[
                a[1] * b[2] - a[2] * b[1],
                a[2] * b[0] - a[0] * b[2],
                a[0] * b[1] - a[1] * b[0],
            ])
        }
        I::ValueMagnitude => Ok(Value::num(magnitude(&components(ctx, &arg(args, 0))?))),
        I::ValueNormalize => {
            let parts = components(ctx, &arg(args, 0))?;
            let length = magnitude(&parts);
            let scaled: Vec<f64> = parts.iter().map(|n| n / length).collect();
            make(ctx, &scaled)
        }
        I::ValueFloor | I::ValueCeil | I::ValueAbs | I::ValueSign => {
            let parts = components(ctx, &arg(args, 0))?;
            let mapped: Vec<f64> = parts.iter().map(|&n| match id {
                I::ValueFloor => libm::floor(n),
                I::ValueCeil => libm::ceil(n),
                I::ValueAbs => libm::fabs(n),
                _ => if n > 0.0 { 1.0 } else if n < 0.0 { -1.0 } else { 0.0 },
            }).collect();
            make(ctx, &mapped)
        }
        I::ValueMin | I::ValueMax => {
            let mut best = components(ctx, &arg(args, 0))?;
            for i in 1..args.len() {
                let next = components(ctx, &args[i])?;
                if next.len() != best.len() { return ctx.raise(TYPE); }
                for (b, n) in best.iter_mut().zip(next) {
                    *b = if id == I::ValueMin { if n < *b { n } else { *b } } else if n > *b { n } else { *b };
                }
            }
            make(ctx, &best)
        }
        I::ValueClamp => {
            let (v, low, high) = (components(ctx, &arg(args, 0))?, components(ctx, &arg(args, 1))?, components(ctx, &arg(args, 2))?);
            if v.len() != low.len() || v.len() != high.len() { return ctx.raise(TYPE); }
            let clamped: Vec<f64> = v.iter().zip(low.iter().zip(&high)).map(|(&n, (&l, &h))| n.max(l).min(h)).collect();
            make(ctx, &clamped)
        }
        I::ValueAngle => {
            let (a, b) = (components(ctx, &arg(args, 0))?, components(ctx, &arg(args, 1))?);
            if a.len() != 3 || b.len() != 3 { return ctx.raise(TYPE); }
            let cross = [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]];
            let dot: f64 = a.iter().zip(&b).map(|(p, q)| p * q).sum();
            let angle = libm::atan2(magnitude(&cross), dot);
            let signed = match opt(args, 2) {
                Some(axis) => {
                    let axis = components(ctx, axis)?;
                    if axis.len() != 3 { return ctx.raise(TYPE); }
                    if cross.iter().zip(&axis).map(|(p, q)| p * q).sum::<f64>() < 0.0 { -angle } else { angle }
                }
                None => angle,
            };
            Ok(Value::num(signed))
        }
        _ => ctx.raise(UNSUPPORTED),
    }
}

fn narrow(ctx: &Context, n: f64) -> f64 {
    if ctx.rules().has(Rules::FLOAT32_VALUES) { f64::from(n as f32) } else { n }
}

fn magnitude(parts: &[f64]) -> f64 {
    libm::sqrt(parts.iter().map(|n| n * n).sum())
}

fn create(ctx: &Context, args: &[Value]) -> Res<Value> {
    if args.len() > NAMES.len() { return ctx.raise(TYPE); }
    let mut parts = Vec::new();
    reserve(ctx, &mut parts, args.len())?;
    for i in 0..args.len() { parts.push(num_arg(ctx, args, i)?); }
    make(ctx, &parts)
}

fn make(ctx: &Context, parts: &[f64]) -> Res<Value> {
    let key = ctx.new_text("@value")?;
    let globals = ctx.state().globals.clone();
    let proto = ctx.raw_get(&globals, &key)?.unwrap_or(Value::NIL);
    let out = ctx.new_object_with(abi::VALUE, &proto)?;
    for (name, n) in NAMES.iter().zip(parts) {
        let field = ctx.new_text(name)?;
        ctx.set_field(&out, &field, Value::num(narrow(ctx, *n)))?;
    }
    Ok(out)
}

fn components(ctx: &Context, v: &Value) -> Res<Vec<f64>> {
    if v.table_kind() != Some(abi::VALUE) { return ctx.raise(TYPE); }
    let mut out = Vec::new();
    for name in NAMES {
        let key = ctx.new_text(name)?;
        match ctx.raw_get(v, &key)? {
            Some(n) => { reserve(ctx, &mut out, 1)?; out.push(ctx.to_num(&n)?); }
            None => break,
        }
    }
    Ok(out)
}
