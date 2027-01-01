//! One complete host fragment per output operation. A managed string is
//! already in the module spelling, including byte strings and embedded NULs.
//! Context::write converts the completed line to the host spelling once.
use super::*;

#[cfg_attr(feature = "aot-specialize", inline(always))]
pub(super) fn call(ctx: &Context, id: Intrinsic, args: &[Value]) -> Res<Value> {
    let (channel, bytes) = line(ctx, id, args)?;
    ctx.write(channel, &bytes);
    Ok(Value::NIL)
}

#[cfg_attr(feature = "aot-specialize", inline(always))]
fn line(ctx: &Context, id: Intrinsic, args: &[Value]) -> Res<(u32, Vec<u8>)> {
    if id == Intrinsic::PrintWith {
        let text = |i, default: &[u8]| match opt(args, i) {
            Some(v) => ctx.display_bytes(v, false),
            None => Ok(default.to_vec()),
        };
        let (separator, end) = (text(0, b" ")?, text(1, b"\n")?);
        return Ok((0, join(ctx, args.get(2..).unwrap_or_default(), &separator, &end, false)?));
    }
    let Some((separator, end, channel)) = id.output() else { return ctx.raise(UNSUPPORTED) };
    Ok((channel, join(ctx, args, separator.as_bytes(), end.as_bytes(), ctx.rules().has(Rules::INSPECTS_VALUES))?))
}

fn join(ctx: &Context, args: &[Value], separator: &[u8], end: &[u8], _inspect_values: bool) -> Res<Vec<u8>> {
    let mut line = Vec::new();
    for (i, v) in args.iter().enumerate() {
        let mut append = |piece: &[u8]| -> Res<()> {
            let prefix = if i == 0 { &[][..] } else { separator };
            reserve(ctx, &mut line, piece.len().saturating_add(prefix.len()))?;
            line.extend_from_slice(prefix);
            line.extend_from_slice(piece);
            Ok(())
        };
        if let Some(text) = ctx.text_of(v).filter(|t| !t.symbol) {
            if text.bytes().len() > ctx.text_budget() { return ctx.oversized("string length"); }
            append(text.bytes())?;
            continue;
        }
        #[cfg(feature = "aot-lib-display")]
        if _inspect_values {
            if let Some(shown) = inspect::inspect(ctx, v)? {
                append(shown.as_bytes())?;
                continue;
            }
        }
        #[cfg(feature = "aot-lib-numbers")]
        if _inspect_values {
            append(&ctx.inspected_scalar(v)?)?;
            continue;
        }
        append(&ctx.display_bytes(v, false)?)?;
    }
    reserve(ctx, &mut line, end.len())?;
    line.extend_from_slice(end);
    Ok(line)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::managed::dynamic::image::tests::with_names;

    #[test]
    fn managed_strings_keep_byte_boundaries_and_channels() {
        let rules = Rules::new(crate::aot_abi::ZERO_BASED, crate::aot_abi::BYTES, abi::NumberFormat::Plain);
        with_names(rules, &[], |ctx| {
            let args = [ctx.new_bytes(b"x\0\xff").unwrap(), ctx.new_text("a longer string").unwrap()];
            assert_eq!(line(ctx, Intrinsic::PrintError, &args).unwrap(), (1, b"x\0\xff a longer string\n".to_vec()));
            assert_eq!(line(ctx, Intrinsic::PrintTabs, &args).unwrap(), (0, b"x\0\xff\ta longer string\n".to_vec()));
            assert_eq!(line(ctx, Intrinsic::Write, &args).unwrap(), (0, b"x\0\xffa longer string".to_vec()));
            assert_eq!(line(ctx, Intrinsic::PrintWith, &args).unwrap(), (0, b"a longer string".to_vec()));
        });
    }

    #[cfg(feature = "aot-lib-numbers")]
    #[test]
    fn inspection_is_specific_to_console_output() {
        let rules = Rules::new(crate::aot_abi::ZERO_BASED, crate::aot_abi::UTF16, abi::NumberFormat::Shortest)
            .with(Rules::INSPECTS_VALUES);
        with_names(rules, &[], |ctx| {
            let args = [ctx.new_text(" / ").unwrap(), Value::NIL, Value::num(-0.0), Value::int(42)];
            assert_eq!(line(ctx, Intrinsic::Print, &args[2..]).unwrap().1, b"-0 42\n");
            assert_eq!(line(ctx, Intrinsic::PrintWith, &args).unwrap().1, b"0 / 42\n");
        });
    }
}
