//! The tokenizers of brace format strings over the shared core `lumen_common::braces`.
use super::*;
use lumen_common::braces::{self as core, Key};

fn key_value(ctx: &Context, key: Key) -> Res<Value> {
    match key {
        Key::Index(n) => Ok(int_out(ctx, n)),
        Key::Name(s) => ctx.new_text(&s),
    }
}

fn tuple(ctx: &Context, items: Vec<Value>) -> Res<Value> {
    ctx.new_list(abi::TUPLE, items)
}

#[cfg_attr(not(feature = "aot-specialize"), inline(never))]
#[cfg_attr(feature = "aot-specialize", inline(always))]
pub(super) fn call(ctx: &Context, id: Intrinsic, args: &[Value]) -> Res<Value> {
    let subject = arg(args, 0);
    let Some(text) = ctx.text_of(&subject) else { return ctx.raise(abi::TYPE) };
    let text = String::from_utf8_lossy(text.bytes()).into_owned();
    if id == Intrinsic::FormatPieces {
        let pieces = match core::parse_pieces(&text) {
            Ok(p) => p,
            Err(message) => return ctx.detail(abi::DOMAIN, message),
        };
        let mut out = Vec::new();
        reserve(ctx, &mut out, pieces.len())?;
        for p in pieces {
            let literal = ctx.new_text(&p.literal)?;
            let row = match p.field {
                None => vec![literal, Value::NIL, Value::NIL, Value::NIL],
                Some(f) => {
                    let conversion = match f.conversion {
                        Some(c) => ctx.new_text(c.encode_utf8(&mut [0u8; 4]))?,
                        None => Value::NIL,
                    };
                    vec![literal, ctx.new_text(&f.name)?, ctx.new_text(&f.spec)?, conversion]
                }
            };
            out.push(tuple(ctx, row)?);
        }
        return ctx.new_list(abi::LIST, out);
    }
    let (first, rest) = match core::split_field_name(&text) {
        Ok(parts) => parts,
        Err(message) => return ctx.detail(abi::DOMAIN, message),
    };
    let mut accesses = Vec::new();
    reserve(ctx, &mut accesses, rest.len())?;
    for (attribute, key) in rest {
        let row = vec![Value::bool(attribute), key_value(ctx, key)?];
        accesses.push(tuple(ctx, row)?);
    }
    let accesses = ctx.new_list(abi::LIST, accesses)?;
    let first = key_value(ctx, first)?;
    tuple(ctx, vec![first, accesses])
}
