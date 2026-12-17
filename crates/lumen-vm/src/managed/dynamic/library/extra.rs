//! URI component coding over the shared percent coder of `lumen_common::codec`.
use super::*;
use lumen_common::codec::{percent_decode_except, percent_encode};

#[inline(never)]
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
            let lone = lumen_common::smuggle::may_contain(&text);
            if id == I::TextIsWellFormed { return Ok(Value::bool(!lone)); }
            let fixed: String = text.chars().map(|c| if lumen_common::smuggle::smuggled(c).is_some() { '\u{FFFD}' } else { c }).collect();
            ctx.new_text(&fixed)
        }
        I::DefineAccessor => {
            let (target, key) = (arg(args, 0), arg(args, 1));
            for (at, setter) in [(2, false), (3, true)] {
                if let Some(f) = opt(args, at) { ctx.t_accessor(&target, &key, f.clone(), setter)?; }
            }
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

fn encode(ctx: &Context, args: &[Value]) -> Res<Value> {
    let text = argument(ctx, args, 0)?;
    let keep = argument(ctx, args, 1)?;
    let kept = |b: u8| b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) || keep.as_bytes().contains(&b);
    ctx.new_text(&percent_encode(text.as_bytes(), |b| !kept(b)))
}

fn decode(ctx: &Context, args: &[Value]) -> Res<Value> {
    let text = argument(ctx, args, 0)?;
    let reserved = argument(ctx, args, 1)?;
    let bytes = percent_decode_except(text.as_bytes(), |b| b < 0x80 && reserved.as_bytes().contains(&b));
    match bytes.and_then(|b| String::from_utf8(b).ok()) {
        Some(s) => ctx.new_text(&s),
        None => ctx.raise(abi::MALFORMED),
    }
}
