//! Scalar math, random draws and character-position text operations over the shared cores of
//! `lumen_common::{scalar, pcg, textops}`.
use super::*;
use alloc::string::String;
use lumen_common::{pcg, scalar, textops};

#[cfg_attr(not(feature = "aot-specialize"), inline(never))]
#[cfg_attr(feature = "aot-specialize", inline(always))]
pub(super) fn call(ctx: &Context, id: Intrinsic, args: &[Value]) -> Res<Value> {
    use Intrinsic as I;
    match id {
        I::TextSplitMax => super::super::text::text_intrinsic(ctx, id, args).unwrap_or_else(|| ctx.raise(crate::aot_abi::UNSUPPORTED)),
        I::FloorModInt => match scalar::floor_mod_int(int_arg(ctx, args, 0)?, int_arg(ctx, args, 1)?) {
            Some(n) => Ok(Value::int(n)),
            None => ctx.raise(abi::DOMAIN),
        },
        I::FloorModFloat => Ok(Value::num(scalar::floor_mod(num_arg(ctx, args, 0)?, num_arg(ctx, args, 1)?))),
        I::Wrap | I::WrapFloat => {
            if id == I::Wrap && args.iter().take(3).all(is_int) {
                let n = (int_arg(ctx, args, 0)?, int_arg(ctx, args, 1)?, int_arg(ctx, args, 2)?);
                return Ok(Value::int(scalar::wrap_int(n.0, n.1, n.2)));
            }
            Ok(Value::num(scalar::wrap(num_arg(ctx, args, 0)?, num_arg(ctx, args, 1)?, num_arg(ctx, args, 2)?)))
        }
        I::Snap | I::SnapFloat | I::SnapInt => {
            let snapped = scalar::snap(num_arg(ctx, args, 0)?, num_arg(ctx, args, 1)?);
            let integer = match id {
                I::Snap => args.iter().take(2).all(is_int),
                I::SnapInt => true,
                _ => false,
            };
            Ok(if integer { Value::int(snapped as i64) } else { Value::num(snapped) })
        }
        I::InverseLerp => triple(ctx, args, scalar::inverse_lerp),
        I::SmoothStep => triple(ctx, args, scalar::smooth_step),
        I::MoveToward => triple(ctx, args, scalar::move_toward),
        I::Ease => Ok(Value::num(scalar::ease(num_arg(ctx, args, 0)?, num_arg(ctx, args, 1)?))),
        I::PingPong => Ok(Value::num(scalar::ping_pong(num_arg(ctx, args, 0)?, num_arg(ctx, args, 1)?))),
        I::CubicInterpolate => {
            let n: Res<Vec<f64>> = (0..5).map(|i| num_arg(ctx, args, i)).collect();
            let n = n?;
            Ok(Value::num(scalar::cubic_interpolate(n[0], n[1], n[2], n[3], n[4])))
        }
        I::NearestPowerOfTwo => Ok(Value::int(scalar::nearest_power_of_two(int_arg(ctx, args, 0)?))),
        I::StepDecimals => Ok(Value::int(scalar::step_decimals(num_arg(ctx, args, 0)?))),
        I::RandomBits => draw(ctx, |s| Value::int(i64::from(pcg::next(s)))),
        I::RandomSpan => {
            let (from, to) = (num_arg(ctx, args, 0)?, num_arg(ctx, args, 1)?);
            draw(ctx, |s| Value::num(from + (to - from) * pcg::unit(s)))
        }
        I::RandomIntBetween => {
            let (a, b) = (int_arg(ctx, args, 0)?, int_arg(ctx, args, 1)?);
            draw(ctx, |s| Value::int(pcg::between_any(s, a, b)))
        }
        I::ListShuffle => {
            let list = arg(args, 0);
            if list.table_kind().is_none() { return ctx.bad_argument(1, "table", args.first()); }
            on_list(ctx, &list, |items| {
                let cell = &ctx.state().random;
                let mut state = cell.get();
                pcg::shuffle(&mut state, items);
                cell.set(state);
                Ok(())
            })?;
            Ok(Value::NIL)
        }
        I::ListPickRandom => {
            let items = snapshot(ctx, &arg(args, 0))?;
            let cell = &ctx.state().random;
            let mut state = cell.get();
            let picked = pcg::pick(&mut state, items.len());
            cell.set(state);
            Ok(picked.map_or(Value::NIL, |i| items[i].clone()))
        }
        I::ListBisect => {
            let items = snapshot(ctx, &arg(args, 0))?;
            let value = arg(args, 1);
            let before = match opt(args, 2) { Some(b) => ctx.truthy(b)?, None => true };
            let (mut low, mut high) = (0usize, items.len());
            while low < high {
                let mid = (low + high) / 2;
                let right = if before {
                    ctx.compare(CMP_LT, &items[mid], &value)?
                } else {
                    !ctx.compare(CMP_LT, &value, &items[mid])?
                };
                if right { low = mid + 1 } else { high = mid }
            }
            Ok(Value::int(low as i64))
        }
        I::IsEmpty => {
            let v = arg(args, 0);
            let empty = if v.is_text() {
                ctx.text_units(&v) == 0
            } else if v.table_kind() == Some(abi::MAP) {
                ctx.intrinsic(Intrinsic::MapSize, vec![v])?.as_num() == Some(0.0)
            } else {
                snapshot(ctx, &v)?.is_empty()
            };
            Ok(Value::bool(empty))
        }
        I::Duplicate => {
            let deep = match opt(args, 1) { Some(d) => ctx.truthy(d)?, None => false };
            duplicate(ctx, &arg(args, 0), deep, 0)
        }
        I::MapMerge => {
            let map = arg(args, 0);
            let overwrite = match opt(args, 2) { Some(o) => ctx.truthy(o)?, None => false };
            for (k, v) in super::maps::pairs(ctx, &arg(args, 1))? {
                if overwrite || ctx.raw_get(&map, &k)?.is_none() { ctx.raw_set(&map, k, v)?; }
            }
            Ok(Value::NIL)
        }
        I::TextSplitFiltered => {
            let (whole, delimiter) = (string(ctx, args, 0)?, string(ctx, args, 1)?);
            let keep_empty = match opt(args, 2) { Some(k) => ctx.truthy(k)?, None => true };
            let limit = opt_int(ctx, args, 3)?.unwrap_or(0);
            let pieces: Vec<&str> = if delimiter.is_empty() {
                whole.char_indices().map(|(i, c)| &whole[i..i + c.len_utf8()]).collect()
            } else if limit > 0 {
                whole.splitn(limit as usize + 1, delimiter.as_str()).collect()
            } else {
                whole.split(delimiter.as_str()).collect()
            };
            let mut items = Vec::new();
            for piece in pieces.into_iter().filter(|p| keep_empty || !p.is_empty()) {
                items.push(ctx.new_text(piece)?);
            }
            ctx.new_list(abi::LIST, items)
        }
        I::ShapeOp => shape(ctx, args),
        I::NumberText => {
            let decimals = opt_int(ctx, args, 1)?.filter(|d| *d >= 0).map(|d| d as usize);
            ctx.new_text(&lumen_common::float::text::format_trimmed(num_arg(ctx, args, 0)?, decimals))
        }
        I::TextFromCode => ctx.new_text(&textops::from_code_point(int_arg(ctx, args, 0)?)),
        I::TextTitleWords => mapped(ctx, args, textops::capitalize),
        I::TextJoined => {
            if args.len() == 1 { return super::text_of(ctx, args, false); }
            let mut joined = String::new();
            for v in args { joined.push_str(&ctx.display(v, false)?); }
            ctx.new_text(&joined)
        }
        I::PrintListError => {
            let mut line: Vec<u8> = ctx.display_bytes(&arg(args, 0), false)?;
            for v in snapshot(ctx, &arg(args, 1))? {
                let piece = ctx.display_bytes(&v, false)?;
                reserve(ctx, &mut line, piece.len() + 1)?;
                line.extend_from_slice(&piece);
            }
            line.push(b'\n');
            ctx.write(1, &line);
            ctx.state().failed.set(true);
            Ok(Value::NIL)
        }
        _ => text(ctx, id, args),
    }
}

fn duplicate(ctx: &Context, v: &Value, deep: bool, depth: u32) -> Res<Value> {
    let kind = v.table_kind();
    let copy = match kind {
        Some(abi::LIST) => ctx.intrinsic(Intrinsic::ListCopy, vec![v.clone()])?,
        Some(abi::MAP) => ctx.intrinsic(Intrinsic::MapCopy, vec![v.clone()])?,
        _ => return Ok(v.clone()),
    };
    if let Some((labels, name)) = v.with_table(|t| (t.labels, t.name.clone())) {
        if labels != (0, 0) || !name.is_nil() {
            copy.with_table(|t| {
                t.labels = labels;
                t.name = name;
            });
        }
    }
    if deep && depth < 64 {
        if kind == Some(abi::LIST) {
            let mut items = Vec::new();
            for item in snapshot(ctx, &copy)? {
                items.push(duplicate(ctx, &item, true, depth + 1)?);
            }
            let old = on_list(ctx, &copy, |xs| Ok(core::mem::replace(xs, items)))?;
            drop(old);
        } else {
            for (k, x) in super::maps::pairs(ctx, &copy)? {
                if matches!(x.table_kind(), Some(abi::LIST | abi::MAP)) {
                    ctx.raw_set(&copy, k, duplicate(ctx, &x, true, depth + 1)?)?;
                }
            }
        }
    }
    Ok(copy)
}

fn is_int(v: &Value) -> bool {
    matches!(v.tag(), abi::INT | abi::INT32)
}

fn triple(ctx: &Context, args: &[Value], f: fn(f64, f64, f64) -> f64) -> Res<Value> {
    Ok(Value::num(f(num_arg(ctx, args, 0)?, num_arg(ctx, args, 1)?, num_arg(ctx, args, 2)?)))
}

fn draw(ctx: &Context, f: impl FnOnce(&mut u64) -> Value) -> Res<Value> {
    let cell = &ctx.state().random;
    let mut state = cell.get();
    let value = f(&mut state);
    cell.set(state);
    Ok(value)
}

fn string(ctx: &Context, args: &[Value], i: usize) -> Res<String> {
    ctx.display(&arg(args, i), false)
}

fn opt_string(ctx: &Context, args: &[Value], i: usize) -> Res<Option<String>> {
    match opt(args, i) {
        Some(v) => ctx.display(v, false).map(Some),
        None => Ok(None),
    }
}

fn mapped(ctx: &Context, args: &[Value], f: impl FnOnce(&str) -> String) -> Res<Value> {
    ctx.new_text(&f(&string(ctx, args, 0)?))
}

fn test(ctx: &Context, args: &[Value], f: impl FnOnce(&str) -> bool) -> Res<Value> {
    Ok(Value::bool(f(&string(ctx, args, 0)?)))
}

fn pair(ctx: &Context, args: &[Value], f: impl FnOnce(&str, &str) -> String) -> Res<Value> {
    ctx.new_text(&f(&string(ctx, args, 0)?, &string(ctx, args, 1)?))
}

fn text(ctx: &Context, id: Intrinsic, args: &[Value]) -> Res<Value> {
    use Intrinsic as I;
    match id {
        I::TextLeft => {
            let n = int_arg(ctx, args, 1)?;
            mapped(ctx, args, |s| textops::left(s, n))
        }
        I::TextRight => {
            let n = int_arg(ctx, args, 1)?;
            mapped(ctx, args, |s| textops::right(s, n))
        }
        I::TextCompareCodes => Ok(Value::int(textops::compare(&string(ctx, args, 0)?, &string(ctx, args, 1)?))),
        I::TextCompareFolded => Ok(Value::int(textops::compare_ignoring_case(&string(ctx, args, 0)?, &string(ctx, args, 1)?))),
        I::TextIsInteger => test(ctx, args, textops::is_integer),
        I::TextIsReal => test(ctx, args, textops::is_real),
        I::TextIsIdentifier => test(ctx, args, textops::is_identifier),
        I::TextIsHexNumber => {
            let prefixed = match opt(args, 1) { Some(v) => ctx.truthy(v)?, None => false };
            test(ctx, args, |s| textops::is_hex_number(s, prefixed))
        }
        I::TextHexValue => Ok(Value::int(textops::hex_value(&string(ctx, args, 0)?))),
        I::TextBinaryValue => Ok(Value::int(textops::binary_value(&string(ctx, args, 0)?))),
        I::TextSnakeCase => mapped(ctx, args, textops::snake_case),
        I::TextCamelCase => mapped(ctx, args, textops::camel_case),
        I::TextPascalCase => mapped(ctx, args, textops::pascal_case),
        I::TextPadZeros => {
            let n = int_arg(ctx, args, 1)?;
            mapped(ctx, args, |s| textops::pad_zeros(s, n))
        }
        I::TextPadDecimals => {
            let n = int_arg(ctx, args, 1)?;
            mapped(ctx, args, |s| textops::pad_decimals(s, n))
        }
        I::TextPadFront | I::TextPadBack => {
            let n = int_arg(ctx, args, 1)?;
            let fill = opt_string(ctx, args, 2)?.unwrap_or_else(|| String::from(" "));
            mapped(ctx, args, |s| if id == I::TextPadFront { textops::pad_start(s, n, &fill) } else { textops::pad_end(s, n, &fill) })
        }
        I::TextErase => {
            let at = int_arg(ctx, args, 1)?;
            let count = opt_int(ctx, args, 2)?.unwrap_or(1);
            mapped(ctx, args, |s| textops::erase(s, at, count))
        }
        I::TextPieceAt => {
            let index = int_arg(ctx, args, 2)?;
            let delimiter = string(ctx, args, 1)?;
            mapped(ctx, args, |s| textops::slice_at(s, &delimiter, index))
        }
        I::TextPieceCount => Ok(Value::int(textops::slice_count(&string(ctx, args, 0)?, &string(ctx, args, 1)?))),
        I::TextQuote => {
            let mark = opt_string(ctx, args, 1)?.unwrap_or_else(|| String::from("\""));
            mapped(ctx, args, |s| textops::quote(s, &mark))
        }
        I::TextUnquote => mapped(ctx, args, textops::unquote),
        I::TextStripControls => mapped(ctx, args, textops::strip_controls),
        I::TextIsSubsequence => Ok(Value::bool(textops::is_subsequence(&string(ctx, args, 0)?, &string(ctx, args, 1)?))),
        I::TextHashCodes => Ok(Value::int(textops::hash(&string(ctx, args, 0)?))),
        I::TextWildcard => {
            let case = match opt(args, 2) { Some(v) => ctx.truthy(v)?, None => true };
            Ok(Value::bool(textops::wildcard_match(&string(ctx, args, 1)?, &string(ctx, args, 0)?, case)))
        }
        I::TextWildcardFolded => Ok(Value::bool(textops::wildcard_match(&string(ctx, args, 1)?, &string(ctx, args, 0)?, false))),
        I::MapHasAll => {
            let map = arg(args, 0);
            for k in snapshot(ctx, &arg(args, 1))? {
                if ctx.raw_get(&map, &k)?.is_none() { return Ok(Value::bool(false)); }
            }
            Ok(Value::bool(true))
        }
        I::MapFindKey => {
            let want = arg(args, 1);
            for (k, v) in super::maps::pairs(ctx, &arg(args, 0))? {
                if same(ctx, &v, &want)? { return Ok(k); }
            }
            Ok(Value::NIL)
        }
        I::MapMerged => {
            let copy = duplicate(ctx, &arg(args, 0), false, 0)?;
            let overwrite = match opt(args, 2) { Some(o) => ctx.truthy(o)?, None => false };
            for (k, v) in super::maps::pairs(ctx, &arg(args, 1))? {
                if overwrite || ctx.raw_get(&copy, &k)?.is_none() { ctx.raw_set(&copy, k, v)?; }
            }
            Ok(copy)
        }
        I::TextSplitReverse => {
            let (whole, delimiter) = (string(ctx, args, 0)?, string(ctx, args, 1)?);
            let keep_empty = match opt(args, 2) { Some(k) => ctx.truthy(k)?, None => true };
            let limit = opt_int(ctx, args, 3)?.unwrap_or(0);
            let pieces: Vec<&str> = if delimiter.is_empty() {
                whole.char_indices().map(|(i, c)| &whole[i..i + c.len_utf8()]).collect()
            } else if limit > 0 {
                let mut p: Vec<&str> = whole.rsplitn(limit as usize + 1, delimiter.as_str()).collect();
                p.reverse();
                p
            } else {
                whole.split(delimiter.as_str()).collect()
            };
            let mut items = Vec::new();
            for piece in pieces.into_iter().filter(|p| keep_empty || !p.is_empty()) {
                items.push(ctx.new_text(piece)?);
            }
            ctx.new_list(abi::LIST, items)
        }
        I::TextSimilarity => Ok(Value::num(textops::similarity(&string(ctx, args, 0)?, &string(ctx, args, 1)?))),
        I::PathExtension => mapped(ctx, args, textops::path_extension),
        I::PathStem => mapped(ctx, args, textops::path_stem),
        I::PathFile => mapped(ctx, args, textops::path_file),
        I::PathDirectory => mapped(ctx, args, textops::path_directory),
        I::PathJoin => pair(ctx, args, textops::path_join),
        I::PathIsAbsolute => test(ctx, args, textops::is_absolute_path),
        I::TextIndent => pair(ctx, args, textops::indent),
        I::TextContainsFolded => {
            let part = string(ctx, args, 1)?.to_lowercase();
            test(ctx, args, |s| s.to_lowercase().contains(&part))
        }
        I::TextCountFolded => {
            let part = string(ctx, args, 1)?.to_lowercase();
            if part.is_empty() { return Ok(Value::int(0)); }
            Ok(Value::int(string(ctx, args, 0)?.to_lowercase().matches(part.as_str()).count() as i64))
        }
        I::TextFindFolded => {
            let hay = string(ctx, args, 0)?.to_lowercase();
            let part = string(ctx, args, 1)?.to_lowercase();
            let total = hay.chars().count() as i64;
            let from = opt_int(ctx, args, 2)?.unwrap_or(0);
            let from = if from < 0 { (from + total).max(0) } else { from };
            if from > total { return Ok(Value::int(-1)); }
            let at = hay.char_indices().nth(from as usize).map_or(hay.len(), |(b, _)| b);
            Ok(Value::int(hay[at..].find(part.as_str()).map_or(-1, |i| hay[..at + i].chars().count() as i64)))
        }
        _ => ctx.raise(UNSUPPORTED),
    }
}

fn segment(ctx: &Context, v: &Value) -> Res<Vec<f64>> {
    if v.is_nil() { return Ok(Vec::new()); }
    if v.table_kind().is_some() {
        let mut out = Vec::new();
        for x in snapshot(ctx, v)? { out.push(ctx.to_num(&x)?); }
        return Ok(out);
    }
    if let Some(b) = v.as_bool() { return Ok(vec![f64::from(u8::from(b))]); }
    Ok(vec![ctx.to_num(v)?])
}

fn shape(ctx: &Context, args: &[Value]) -> Res<Value> {
    use lumen_common::geometry::{apply, Op, Out};
    let code = int_arg(ctx, args, 0)? as u32;
    let Some(op) = Op::from_u16((code & 0xffff) as u16) else { return ctx.raise(UNSUPPORTED) };
    let integers = code & 0x1_0000 != 0;
    let mut parts = Vec::new();
    for v in args.iter().skip(1) { parts.push(segment(ctx, v)?); }
    let number = |n: f64| if integers { Value::int(n as i64) } else { Value::num(n) };
    match apply(op, &parts) {
        None => ctx.raise(TYPE),
        Some(Out::Float(n)) => Ok(number(n)),
        Some(Out::Bool(b)) => Ok(Value::bool(b)),
        Some(Out::Text(s)) => ctx.new_text(&s),
        Some(Out::Floats(f)) => ctx.new_list(abi::LIST, f.into_iter().map(number).collect()),
    }
}
