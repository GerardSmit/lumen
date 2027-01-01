//! URI component coding over the shared percent coder of `lumen_common::codec`.
use super::*;
use lumen_common::codec::{percent_decode_text, percent_encode};
use lumen_common::smuggle::Spelling;

#[cfg_attr(not(feature = "aot-specialize"), inline(never))]
#[cfg_attr(feature = "aot-specialize", inline(always))]
pub(super) fn call(ctx: &Context, id: Intrinsic, args: &[Value]) -> Res<Value> {
    use Intrinsic as I;
    match id {
        I::UriEncode => encode(ctx, args),
        I::UriDecode => decode(ctx, args),
        I::RegexGlobal | I::RegexIgnoreCase | I::RegexMultiline | I::RegexSticky | I::RegexUnicode
        | I::RegexDotAll | I::RegexHasIndices => {
            let flags = ctx.intrinsic(I::RegexFlags, vec![arg(args, 0)])?;
            let letter = match id {
                I::RegexGlobal => 'g',
                I::RegexIgnoreCase => 'i',
                I::RegexMultiline => 'm',
                I::RegexSticky => 'y',
                I::RegexUnicode => 'u',
                I::RegexDotAll => 's',
                _ => 'd',
            };
            Ok(Value::bool(ctx.display(&flags, false)?.contains(letter)))
        }
        I::TextNormalizeForm => {
            let form = match opt(args, 1) {
                Some(v) if !v.is_nil() => ctx.display(v, false)?,
                _ => String::from("NFC"),
            };
            let code = match form.as_str() {
                "NFC" => 1,
                "NFD" => 2,
                "NFKC" => 5,
                "NFKD" => 6,
                _ => return ctx.raise(BOUNDS),
            };
            ctx.intrinsic(I::TextNormalize, vec![arg(args, 0), Value::int(code)])
        }
        I::TextFromCodePoints => {
            let mut out = String::new();
            for a in args {
                let n = ctx.to_int(a)?;
                let Ok(cp) = u32::try_from(n).map(|n| n.min(0x11_0000)) else { return ctx.raise(BOUNDS) };
                if cp > 0x10_FFFF { return ctx.raise(BOUNDS); }
                match char::from_u32(cp) {
                    Some(c) => out.push(c),
                    None => out.push(lumen_common::smuggle::smuggle(cp as u16)),
                }
            }
            ctx.new_text(&out)
        }
        I::TextIsWellFormed | I::TextToWellFormed => {
            let text = argument(ctx, args, 0)?;
            let check = id == I::TextIsWellFormed;
            if !lumen_common::smuggle::may_contain(&text) {
                return if check { Ok(Value::bool(true)) } else { ctx.new_text(&text) };
            }
            // A real scalar in the reserved range is stored as two
            // surrogate units. Only an unpaired unit needs replacement.
            let units = ctx.try_storage(|| lumen_common::smuggle::try_utf16_units(&text))?;
            if check {
                return Ok(Value::bool(core::char::decode_utf16(units).all(|c| c.is_ok())));
            }
            ctx.new_text(&String::from_utf16_lossy(&units))
        }
        I::DefineAccessor => {
            let (target, key) = (arg(args, 0), arg(args, 1));
            ctx.t_accessors(&target, &key, opt(args, 2).cloned(), opt(args, 3).cloned())?;
            Ok(target)
        }
        I::NilToGlobals => {
            let v = arg(args, 0);
            Ok(if v.tag() <= abi::HOLE { ctx.state().globals.clone() } else { v })
        }
        _ => ctx.raise(UNSUPPORTED),
    }
}

fn argument(ctx: &Context, args: &[Value], i: usize) -> Res<String> {
    match opt(args, i) {
        Some(v) => ctx.display(v, false),
        None => Ok(String::new()),
    }
}

/// The text to code: also an absent one where arguments convert.
fn subject(ctx: &Context, args: &[Value]) -> Res<String> {
    let v = arg(args, 0);
    if !v.is_text() {
        if let Some(shown) = ctx.argument_text(&v)? { return ctx.display(&shown, false); }
    }
    argument(ctx, args, 0)
}

fn encode(ctx: &Context, args: &[Value]) -> Res<Value> {
    let text = subject(ctx, args)?;
    let keep = argument(ctx, args, 1)?;
    let text = if lumen_common::smuggle::may_contain(&text) {
        let units = ctx.try_storage(|| lumen_common::smuggle::try_utf16_units(&text))?;
        match String::from_utf16(&units) {
            Ok(text) => text,
            Err(_) => return ctx.detail(ENCODING, "URI malformed"),
        }
    } else { text };
    let kept = |b: u8| b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) || keep.as_bytes().contains(&b);
    ctx.new_text(&percent_encode(text.as_bytes(), |b| !kept(b)))
}

fn decode(ctx: &Context, args: &[Value]) -> Res<Value> {
    let text = subject(ctx, args)?;
    let reserved = argument(ctx, args, 1)?;
    match percent_decode_text(&text, |b| b < 0x80 && reserved.as_bytes().contains(&b), Spelling::Plain) {
        Some(s) => ctx.new_text(&s),
        None => ctx.detail(ENCODING, "URI malformed"),
    }
}
