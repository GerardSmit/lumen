//! The subtractive generator of .NET's seeded `Random`, over the shared core of `lumen_common::random`.
use super::*;
use lumen_common::mt19937::{Mt19937, N};
use lumen_common::random::{self as core, STATE};

#[cfg_attr(not(feature = "aot-specialize"), inline(never))]
#[cfg_attr(feature = "aot-specialize", inline(always))]
pub(super) fn call(ctx: &Context, id: Intrinsic, args: &[Value]) -> Res<Value> {
    use Intrinsic as I;
    match id {
        I::SubtractiveSeed => {
            let seed = int_arg(ctx, args, 0)? as i32;
            let items = core::seeded(seed).iter().map(|&n| int32_value(n)).collect();
            ctx.new_list(abi::LIST, items)
        }
        I::SubtractiveNext | I::SubtractiveDouble => step(ctx, id, args),
        I::TwisterSeed | I::TwisterNext | I::TwisterDouble | I::TwisterBits => twister(ctx, id, args),
        _ => ctx.raise(UNSUPPORTED),
    }
}

fn step(ctx: &Context, id: Intrinsic, args: &[Value]) -> Res<Value> {
    let state = arg(args, 0);
    let mut s = [0i32; STATE];
    for (i, slot) in s.iter_mut().enumerate() {
        let v = ctx.raw_get(&state, &Value::int(i as i64))?.unwrap_or(Value::NIL);
        *slot = ctx.to_int(&v)? as i32;
    }
    let out = if id == Intrinsic::SubtractiveDouble {
        Value::num(core::sample(&mut s))
    } else {
        match args.len() {
            1 => int32_value(core::internal_sample(&mut s)),
            2 => {
                let max = int_arg(ctx, args, 1)? as i32;
                if max < 0 { return ctx.raise(abi::DOMAIN); }
                int32_value((core::sample(&mut s) * f64::from(max)) as i32)
            }
            _ => {
                let (min, max) = (int_arg(ctx, args, 1)? as i32, int_arg(ctx, args, 2)? as i32);
                if min > max { return ctx.raise(abi::DOMAIN); }
                int32_value(core::between(&mut s, min, max))
            }
        }
    };
    for (i, slot) in s.iter().enumerate() {
        ctx.raw_set(&state, Value::int(i as i64), int32_value(*slot))?;
    }
    Ok(out)
}

fn int32_value(n: i32) -> Value {
    Value::plain(Word::int32(n))
}

fn twister_load(list: &Value) -> Option<Mt19937> {
    with_items(list, |items| {
        if items.len() != N + 1 { return None; }
        let mut state = [0u32; N];
        for (slot, v) in state.iter_mut().zip(items.iter()) { *slot = v.as_index()? as u32; }
        Some(Mt19937::from_state(state, items[N].as_index()? as usize))
    }).flatten()
}

fn twister_store(list: &Value, mt: &Mt19937) {
    let (state, index) = mt.state();
    let _ = with_items(list, |items| {
        for (slot, w) in items.iter_mut().zip(state.iter()) { *slot = Value::int(i64::from(*w)); }
        items[N] = Value::int(index as i64);
    });
}

fn twister(ctx: &Context, id: Intrinsic, args: &[Value]) -> Res<Value> {
    use Intrinsic as I;
    if id == I::TwisterSeed {
        let words = ctx.collect(&arg(args, 0))?;
        let mut key = Vec::new();
        reserve(ctx, &mut key, words.len().max(1))?;
        for w in &words { key.push(ctx.to_int(w)? as u32); }
        if key.is_empty() { key.push(0); }
        let mut mt = Mt19937::new();
        mt.init_by_array(&key);
        let (state, index) = mt.state();
        let mut items = Vec::new();
        reserve(ctx, &mut items, N + 1)?;
        items.extend(state.iter().map(|&w| Value::int(i64::from(w))));
        items.push(Value::int(index as i64));
        return ctx.new_list(abi::LIST, items);
    }
    let list = arg(args, 0);
    let Some(mut mt) = twister_load(&list) else { return ctx.raise(abi::DOMAIN) };
    let out = match id {
        I::TwisterNext => Value::int(i64::from(mt.next_u32())),
        I::TwisterDouble => Value::num(mt.next_f64()),
        _ => {
            let k = ctx.to_int(&arg(args, 1))?;
            if k <= 0 { return ctx.raise(abi::DOMAIN); }
            let words = mt.random_bits(k as u64);
            let items = words.iter().map(|&w| Value::int(i64::from(w))).collect();
            ctx.new_list(abi::LIST, items)?
        }
    };
    twister_store(&list, &mt);
    Ok(out)
}
