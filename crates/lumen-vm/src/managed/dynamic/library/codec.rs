use super::*;
use lumen_common::{
    binary_format::{self, Item, Out, Want},
    utf8_ops::{self, Length, Utf8Error},
};

#[cfg_attr(not(feature = "aot-specialize"), inline(never))]
#[cfg_attr(feature = "aot-specialize", inline(always))]
pub(super) fn call(ctx: &Context, id: Intrinsic, args: &[Value]) -> Res<Value> {
    use Intrinsic as I;
    match id {
        I::Utf8Char | I::Utf8CodePoint | I::Utf8Length | I::Utf8Offset | I::Utf8Next => utf8(ctx, id, args),
        I::BinaryPack | I::BinaryUnpack | I::BinarySize => binary(ctx, id, args),
        I::Utf8Codes => give_all(ctx, [Value::plain(Word::native(I::Utf8Next as u32)), arg(args, 0), int_out(ctx, 0)]),
        _ => ctx.raise(UNSUPPORTED),
    }
}

/// The bytes of a text. Text units are bytes in the modules that use these functions.
fn bytes(ctx: &Context, v: &Value) -> Res<Vec<u8>> {
    let Some(t) = ctx.text_of(v) else { return ctx.raise(TYPE) };
    cloned_bytes(ctx, t.bytes())
}

fn cloned_bytes(ctx: &Context, b: &[u8]) -> Res<Vec<u8>> {
    let mut out = Vec::new();
    reserve(ctx, &mut out, b.len())?;
    out.extend_from_slice(b);
    Ok(out)
}

fn failure<T>(ctx: &Context, e: Utf8Error) -> Res<T> {
    let position = match e {
        Utf8Error::InitialOutOfString | Utf8Error::StartOutOfRange => Some(2),
        Utf8Error::FinalOutOfString | Utf8Error::EndOutOfRange | Utf8Error::OffsetOutOfRange => Some(3),
        _ => None,
    };
    match position {
        Some(p) => ctx.argument_error(abi::DOMAIN, p, e.message()),
        None => ctx.detail(abi::DOMAIN, e.message()),
    }
}

#[inline(never)]
fn utf8(ctx: &Context, id: Intrinsic, args: &[Value]) -> Res<Value> {
    use Intrinsic as I;
    if id == I::Utf8Char {
        let mut out = Vec::new();
        for i in 0..args.len() {
            let c = ctx.to_num(&args[i])?;
            let c = libm::trunc(c).clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i64;
            if !(0..=utf8_ops::MAX_CODE_POINT).contains(&c) { return ctx.detail(abi::DOMAIN, "value out of range"); }
            reserve(ctx, &mut out, 4)?;
            utf8_ops::encode(&mut out, c as u32);
        }
        return ctx.new_bytes(&out);
    }
    let s = bytes(ctx, &arg(args, 0))?;
    match id {
        I::Utf8Length => {
            let (i, j) = (opt_int(ctx, args, 1)?.unwrap_or(1), opt_int(ctx, args, 2)?.unwrap_or(-1));
            match utf8_ops::length(&s, i, j) {
                Ok(Length::Count(n)) => Ok(int_out(ctx, n as i64)),
                Ok(Length::Invalid(at)) => give_all(ctx, [Value::NIL, int_out(ctx, at as i64)]),
                Err(e) => failure(ctx, e),
            }
        }
        I::Utf8CodePoint => {
            let i = opt_int(ctx, args, 1)?.unwrap_or(1);
            let j = opt_int(ctx, args, 2)?.unwrap_or(i);
            match utf8_ops::code_points(&s, i, j) {
                Ok(points) => {
                    let mut out = Vec::new();
                    reserve(ctx, &mut out, points.len())?;
                    out.extend(points.into_iter().map(|c| int_out(ctx, i64::from(c))));
                    give(ctx, out)
                }
                Err(e) => failure(ctx, e),
            }
        }
        I::Utf8Offset => {
            let n = int_arg(ctx, args, 1)?;
            match utf8_ops::offset(&s, n, opt_int(ctx, args, 2)?) {
                Ok(Some(at)) => Ok(int_out(ctx, at as i64)),
                Ok(None) => Ok(Value::NIL),
                Err(e) => failure(ctx, e),
            }
        }
        _ => match utf8_ops::next_character(&s, opt_int(ctx, args, 1)?.unwrap_or(0)) {
            Ok(Some((at, code))) => give_all(ctx, [int_out(ctx, at as i64), int_out(ctx, i64::from(code))]),
            Ok(None) => give_all(ctx, [Value::NIL]),
            Err(e) => failure(ctx, e),
        },
    }
}

fn failed<T>(ctx: &Context, e: binary_format::Error) -> Res<T> {
    let text = match e.argument {
        Some(n) => alloc::format!("invalid argument #{n} to '{}' ({})", ctx.native_name(), e.message),
        None => e.message,
    };
    ctx.detail(abi::DOMAIN, &text)
}


#[inline(never)]
fn binary(ctx: &Context, id: Intrinsic, args: &[Value]) -> Res<Value> {
    use Intrinsic as I;
    let format = bytes(ctx, &arg(args, 0))?;
    match id {
        I::BinarySize => match binary_format::size(&format, binary_format::MAX_SIZE) {
            Ok(n) => Ok(int_out(ctx, n as i64)),
            Err(e) => failed(ctx, e),
        },
        I::BinaryPack => {
            let packed = binary_format::pack(&format, binary_format::MAX_SIZE, |n, want| {
                let v = args.get(n - 1).cloned().unwrap_or(Value::NIL);
                match want {
                    Want::Number => match ctx.to_num(&v) {
                        Ok(x) => Ok(Item::Number(x)),
                        Err(_) => Err(alloc::string::String::from("number expected")),
                    },
                    Want::Bytes if v.is_text() => match bytes(ctx, &v) {
                        Ok(b) => Ok(Item::Bytes(b)),
                        Err(_) => Err(alloc::string::String::from("string expected")),
                    },
                    Want::Bytes => match ctx.to_num(&v) {
                        Ok(_) => match ctx.display_bytes(&v, false) {
                            Ok(s) => Ok(Item::Bytes(s)),
                            Err(_) => Err(alloc::string::String::from("string expected")),
                        },
                        Err(_) => Err(alloc::string::String::from("string expected")),
                    },
                }
            });
            match packed {
                Ok(b) => ctx.new_bytes(&b),
                Err(e) => failed(ctx, e),
            }
        }
        _ => {
            let data = bytes(ctx, &arg(args, 1))?;
            let start = match opt_int(ctx, args, 2)? {
                Some(i) => utf8_ops::relative(i, data.len()).max(1) as usize - 1,
                None => 0,
            };
            match binary_format::unpack(&format, binary_format::MAX_SIZE, &data, start) {
                Ok((values, next)) => {
                    let mut out = Vec::new();
                    reserve(ctx, &mut out, values.len() + 1)?;
                    for v in values {
                        out.push(match v {
                            Out::Number(n) => Value::num(n),
                            Out::Integer(n) => int_out(ctx, n as i64),
                            Out::Bytes(b) => ctx.new_bytes(&b)?,
                        });
                    }
                    out.push(int_out(ctx, next as i64 + 1));
                    give(ctx, out)
                }
                Err(e) => failed(ctx, e),
            }
        }
    }
}
