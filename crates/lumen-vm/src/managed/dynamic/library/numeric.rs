//! Number text under format specifications and style flags, and the float primitives the platform
//! libraries need, over `lumen_common::numtext`.
use super::*;
use lumen_common::codec;
use lumen_common::numtext::{self, ParseError, Source, INVARIANT};

const WIDTH_MASK: i64 = 255;
const UNSIGNED: i64 = 1 << 8;
const FLOAT: i64 = 1 << 9;
const ENUM_PAD: i64 = 1 << 12;
const PICTURE: i64 = 1 << 13;
const TRY: i64 = 1 << 10;
const BIG_ENDIAN: i64 = 1 << 11;
const ROUND_LIMIT: f64 = 1e16;
const POWERS: [f64; 16] = [
    1e0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10, 1e11, 1e12, 1e13, 1e14, 1e15,
];

#[cfg_attr(not(feature = "aot-specialize"), inline(never))]
#[cfg_attr(feature = "aot-specialize", inline(always))]
pub(super) fn call(ctx: &Context, id: Intrinsic, args: &[Value]) -> Res<Value> {
    use Intrinsic as I;
    match id {
        I::NumberFormatPicture => format(ctx, args),
        I::NumberParse => parse(ctx, args),
        I::FloatBits => {
            let x = num_arg(ctx, args, 0)?;
            if int_arg(ctx, args, 1)? == 32 {
                Ok(Value::plain(Word::int32((x as f32).to_bits() as i32)))
            } else {
                Ok(Value::int(x.to_bits() as i64))
            }
        }
        I::FloatFromBits => {
            let bits = int_arg(ctx, args, 0)?;
            if int_arg(ctx, args, 1)? == 32 {
                Ok(Value::plain(Word::float32(f32::from_bits(bits as u32))))
            } else {
                Ok(Value::num(f64::from_bits(bits as u64)))
            }
        }
        I::RoundDigits => round_digits(ctx, args),
        I::WideNumberFormat => wide_format(ctx, args),
        I::TimeSpanFormat => time_span_format(ctx, args),
        I::DateTimeFormat => date_time_format(ctx, args),
        I::TextNormalize => text_normalize(ctx, args),
        I::CharClass => char_class(ctx, args),
        I::CharNumericValue => char_numeric_value(ctx, args),
        I::DecimalParse => decimal_parse(ctx, args),
        I::TextToBytes => text_to_bytes(ctx, args),
        I::TextFromBytes => text_from_bytes(ctx, args),
        I::BytesToText => bytes_to_text(ctx, args),
        I::BytesFromText => bytes_from_text(ctx, args),
        I::NumberToBytes => number_to_bytes(ctx, args),
        I::NumberFromBytes => number_from_bytes(ctx, args),
        I::ReverseBytes => reverse_bytes(ctx, args),
        _ => ctx.raise(UNSUPPORTED),
    }
}

fn format(ctx: &Context, args: &[Value]) -> Res<Value> {
    let v = arg(args, 0);
    let spec = match opt(args, 1) {
        Some(s) => ctx.display(s, false)?,
        None => String::new(),
    };
    let kind = opt_int(ctx, args, 2)?;
    let spec = match (&spec[..], kind) {
        ("x" | "X", Some(k)) if k & ENUM_PAD != 0 => alloc::format!("{spec}{}", (k & WIDTH_MASK) / 4),
        _ => spec,
    };
    if kind.is_some_and(|k| k & PICTURE != 0) {
        let x = ctx.to_num(&v)?;
        let laid = lumen_common::delphi_format::format_float(&spec, x, &lumen_common::delphi_format::Locale::default());
        return ctx.new_text(&laid);
    }
    let source = match v.tag() {
        abi::INT32 | abi::INT if kind.is_some_and(|k| k & FLOAT != 0 && k & WIDTH_MASK == 16) => Source::Half(v.word().bits as u16),
        abi::INT32 | abi::INT => {
            let default_bits = if v.tag() == abi::INT32 { 32 } else { 64 };
            let bits = match kind {
                Some(k) if k & WIDTH_MASK != 0 => (k & WIDTH_MASK) as u32,
                _ => default_bits,
            };
            Source::Integer { raw: v.word().bits as i64, bits, unsigned: kind.is_some_and(|k| k & UNSIGNED != 0) }
        }
        abi::NUM => Source::Double(f64::from_bits(v.word().bits)),
        abi::FLOAT32 => Source::Single(f32::from_bits(v.word().bits as u32)),
        _ => {
            let shown = ctx.display(&v, false)?;
            return ctx.new_text(&shown);
        }
    };
    match numtext::format(source, &spec, &INVARIANT) {
        Ok(text) => ctx.new_text(&text),
        Err(_) => ctx.raise(abi::MALFORMED),
    }
}

fn parse(ctx: &Context, args: &[Value]) -> Res<Value> {
    let styles = opt_int(ctx, args, 1)?.unwrap_or(7) as u32;
    let kind = opt_int(ctx, args, 2)?.unwrap_or(32);
    let (bits, unsigned, float, attempt) = ((kind & WIDTH_MASK) as u32, kind & UNSIGNED != 0, kind & FLOAT != 0, kind & TRY != 0);
    let spelled = match opt(args, 0) {
        Some(v) => ctx.display(v, false)?,
        None if attempt => return Ok(Value::NIL),
        None => return ctx.raise(abi::MALFORMED),
    };
    let parsed = if float {
        numtext::parse_float(&spelled, styles, bits == 32, &INVARIANT)
            .map(|f| if bits == 32 { Value::plain(Word::float32(f as f32)) } else { Value::num(f) })
    } else {
        numtext::parse_integer(&spelled, styles, bits, unsigned, &INVARIANT)
            .map(|raw| if bits <= 32 { Value::plain(Word::int32(raw as i32)) } else { Value::int(raw) })
    };
    match parsed {
        Ok(v) => Ok(v),
        Err(_) if attempt => Ok(Value::NIL),
        Err(ParseError::Overflow) => ctx.raise(abi::OVERFLOW),
        Err(ParseError::Malformed) => ctx.raise(abi::MALFORMED),
    }
}

fn round_digits(ctx: &Context, args: &[Value]) -> Res<Value> {
    let x = num_arg(ctx, args, 0)?;
    let digits = int_arg(ctx, args, 1)?;
    let mode = int_arg(ctx, args, 2)?;
    if !(0..=15).contains(&digits) { return ctx.raise(abi::BOUNDS); }
    if !x.is_finite() || libm::fabs(x) >= ROUND_LIMIT { return Ok(Value::num(x)); }
    let power = POWERS[digits as usize];
    let scaled = x * power;
    let rounded = match mode {
        0 => libm::rint(scaled),
        1 => libm::trunc(scaled + libm::copysign(0.499_999_999_999_999_94, scaled)),
        2 => libm::trunc(scaled),
        3 => libm::floor(scaled),
        4 => libm::ceil(scaled),
        _ => return ctx.raise(abi::BOUNDS),
    };
    Ok(Value::num(rounded / power))
}

fn byte_list(ctx: &Context, bytes: &[u8]) -> Res<Value> {
    let mut items = Vec::new();
    ctx.try_storage(|| items.try_reserve(bytes.len()).ok())?;
    items.extend(bytes.iter().map(|&b| Value::plain(Word::int32(i32::from(b)))));
    ctx.new_list(abi::LIST, items)
}

fn bytes_of(ctx: &Context, args: &[Value], from: usize) -> Res<Vec<u8>> {
    let all = snapshot(ctx, &arg(args, 0))?;
    let start = opt_int(ctx, args, from)?.unwrap_or(0);
    let count = opt_int(ctx, args, from + 1)?.unwrap_or(all.len() as i64 - start);
    if start < 0 || count < 0 || start.checked_add(count).is_none_or(|end| end > all.len() as i64) { return ctx.raise(abi::BOUNDS); }
    let mut out = Vec::new();
    ctx.try_storage(|| out.try_reserve(count as usize).ok())?;
    for v in &all[start as usize..(start + count) as usize] { out.push(ctx.to_int(v)? as u8); }
    Ok(out)
}

fn text_to_bytes(ctx: &Context, args: &[Value]) -> Res<Value> {
    let s = ctx.display(&arg(args, 0), false)?;
    let narrow = |limit: u16| s.encode_utf16().map(|u| if u < limit { u as u8 } else { b'?' }).collect::<Vec<u8>>();
    let bytes = match int_arg(ctx, args, 1)? {
        0 => s.clone().into_bytes(),
        1 => narrow(128),
        2 => s.encode_utf16().flat_map(u16::to_le_bytes).collect(),
        3 => s.encode_utf16().flat_map(u16::to_be_bytes).collect(),
        4 => s.chars().flat_map(|c| (c as u32).to_le_bytes()).collect(),
        5 => s.chars().flat_map(|c| (c as u32).to_be_bytes()).collect(),
        6 => narrow(256),
        _ => return ctx.raise(abi::BOUNDS),
    };
    byte_list(ctx, &bytes)
}

fn text_from_bytes(ctx: &Context, args: &[Value]) -> Res<Value> {
    let bytes = bytes_of(ctx, args, 2)?;
    let units = |f: fn([u8; 2]) -> u16| bytes.chunks_exact(2).map(|c| f([c[0], c[1]])).collect::<Vec<u16>>();
    let text = match int_arg(ctx, args, 1)? {
        0 => String::from_utf8_lossy(&bytes).into_owned(),
        1 => bytes.iter().map(|&b| if b < 128 { b as char } else { char::REPLACEMENT_CHARACTER }).collect(),
        2 => String::from_utf16_lossy(&units(u16::from_le_bytes)),
        3 => String::from_utf16_lossy(&units(u16::from_be_bytes)),
        4 => bytes.chunks_exact(4).map(|c| char::from_u32(u32::from_le_bytes([c[0], c[1], c[2], c[3]])).unwrap_or(char::REPLACEMENT_CHARACTER)).collect(),
        5 => bytes.chunks_exact(4).map(|c| char::from_u32(u32::from_be_bytes([c[0], c[1], c[2], c[3]])).unwrap_or(char::REPLACEMENT_CHARACTER)).collect(),
        6 => bytes.iter().map(|&b| b as char).collect(),
        _ => return ctx.raise(abi::BOUNDS),
    };
    ctx.new_text(&text)
}

fn bytes_to_text(ctx: &Context, args: &[Value]) -> Res<Value> {
    let bytes = bytes_of(ctx, args, 2)?;
    let text = match int_arg(ctx, args, 1)? {
        0 => codec::hex_encode_upper(&bytes),
        1 => codec::base64_encode(&bytes, false, true),
        2 => codec::hex_encode_sep(&bytes, Some('-'), 1).to_ascii_uppercase(),
        3 => codec::hex_encode(&bytes),
        _ => return ctx.raise(abi::BOUNDS),
    };
    ctx.new_text(&text)
}

fn bytes_from_text(ctx: &Context, args: &[Value]) -> Res<Value> {
    let text = ctx.display(&arg(args, 0), false)?;
    let bytes = match int_arg(ctx, args, 1)? {
        0 => codec::hex_decode_strict(text.as_bytes()).ok(),
        1 => codec::base64_decode_forgiving(text.as_bytes()),
        _ => return ctx.raise(abi::BOUNDS),
    };
    match bytes {
        Some(b) => byte_list(ctx, &b),
        None => ctx.raise(abi::MALFORMED),
    }
}

fn kind_bits(kind: i64) -> u32 { ((kind & WIDTH_MASK) as u32).clamp(8, 64) }

fn number_to_bytes(ctx: &Context, args: &[Value]) -> Res<Value> {
    let kind = int_arg(ctx, args, 1)?;
    let bits = kind_bits(kind);
    let raw: u64 = if kind & FLOAT != 0 {
        let x = num_arg(ctx, args, 0)?;
        if bits == 32 { u64::from((x as f32).to_bits()) } else { x.to_bits() }
    } else {
        int_arg(ctx, args, 0)? as u64
    };
    let mut bytes = raw.to_le_bytes()[..(bits / 8) as usize].to_vec();
    if kind & BIG_ENDIAN != 0 { bytes.reverse(); }
    byte_list(ctx, &bytes)
}

fn from_raw(raw: u64, kind: i64) -> Value {
    let bits = kind_bits(kind);
    if kind & FLOAT != 0 {
        return if bits == 32 { Value::plain(Word::float32(f32::from_bits(raw as u32))) } else { Value::num(f64::from_bits(raw)) };
    }
    let value = if kind & UNSIGNED != 0 || bits == 64 { raw as i64 } else { ((raw << (64 - bits)) as i64) >> (64 - bits) };
    if bits <= 32 { Value::plain(Word::int32(value as i32)) } else { Value::int(value) }
}

fn number_from_bytes(ctx: &Context, args: &[Value]) -> Res<Value> {
    let kind = int_arg(ctx, args, 2)?;
    let size = (kind_bits(kind) / 8) as i64;
    let start = opt_int(ctx, args, 1)?.unwrap_or(0);
    let all = snapshot(ctx, &arg(args, 0))?;
    if start < 0 || start + size > all.len() as i64 { return ctx.raise(abi::BOUNDS); }
    let mut raw = 0u64;
    for i in 0..size {
        let b = ctx.to_int(&all[(start + i) as usize])? as u64 & 0xff;
        let shift = if kind & BIG_ENDIAN != 0 { size - 1 - i } else { i };
        raw |= b << (8 * shift);
    }
    Ok(from_raw(raw, kind))
}

fn reverse_bytes(ctx: &Context, args: &[Value]) -> Res<Value> {
    let kind = int_arg(ctx, args, 1)?;
    let bits = kind_bits(kind);
    let raw = int_arg(ctx, args, 0)? as u64;
    Ok(from_raw(raw.swap_bytes() >> (64 - bits), kind))
}

fn wide_format(ctx: &Context, args: &[Value]) -> Res<Value> {
    let kind = int_arg(ctx, args, 0)?;
    let (flags, high, low) = (int_arg(ctx, args, 1)?, int_arg(ctx, args, 2)? as u64, int_arg(ctx, args, 3)? as u64);
    let spec = match opt(args, 4) {
        Some(s) => ctx.display(s, false)?,
        None => String::new(),
    };
    let source = match kind {
        1 => Source::Wide {
            negative: (flags as i32) < 0,
            magnitude: (u128::from(high & 0xffff_ffff) << 64) | u128::from(low),
            scale: ((flags >> 16) & 0xff) as u32,
            keep_scale: true,
        },
        2 | 3 => {
            let raw = (u128::from(high) << 64) | u128::from(low);
            let negative = kind == 2 && (raw as i128) < 0;
            let magnitude = if negative { (raw as i128).unsigned_abs() } else { raw };
            Source::Wide { negative, magnitude, scale: 0, keep_scale: false }
        }
        _ => return ctx.raise(abi::BOUNDS),
    };
    match numtext::format(source, &spec, &INVARIANT) {
        Ok(text) => ctx.new_text(&text),
        Err(_) => ctx.raise(abi::MALFORMED),
    }
}

fn time_span_format(ctx: &Context, args: &[Value]) -> Res<Value> {
    const TICKS_PER_SECOND: u64 = 10_000_000;
    let ticks = int_arg(ctx, args, 0)?;
    let t = ticks.unsigned_abs();
    let (days, rest) = (t / (86_400 * TICKS_PER_SECOND), t % (86_400 * TICKS_PER_SECOND));
    let (hours, rest) = (rest / (3_600 * TICKS_PER_SECOND), rest % (3_600 * TICKS_PER_SECOND));
    let (minutes, rest) = (rest / (60 * TICKS_PER_SECOND), rest % (60 * TICKS_PER_SECOND));
    let (seconds, fraction) = (rest / TICKS_PER_SECOND, rest % TICKS_PER_SECOND);
    let mut out = String::new();
    if ticks < 0 { out.push('-'); }
    if days > 0 { out.push_str(&alloc::format!("{days}.")); }
    out.push_str(&alloc::format!("{hours:02}:{minutes:02}:{seconds:02}"));
    if fraction > 0 { out.push_str(&alloc::format!(".{fraction:07}")); }
    ctx.new_text(&out)
}

fn date_time_format(ctx: &Context, args: &[Value]) -> Res<Value> {
    let ticks = int_arg(ctx, args, 0)? & 0x3fff_ffff_ffff_ffff;
    let spec = match opt(args, 1) {
        Some(s) => ctx.display(s, false)?,
        None => String::new(),
    };
    match lumen_common::datetext::format(ticks, &spec) {
        Ok(text) => ctx.new_text(&text),
        Err(_) => ctx.raise(abi::MALFORMED),
    }
}

#[cfg(not(feature = "aot-normalize"))]
fn text_normalize(ctx: &Context, args: &[Value]) -> Res<Value> {
    let text = ctx.display(&arg(args, 0), false)?;
    // Every normalization form leaves ASCII as it is.
    if text.is_ascii() { return ctx.new_text(&text); }
    ctx.detail(UNSUPPORTED, "normalizing text beyond ASCII needs the aot-normalize runtime feature")
}

#[cfg(feature = "aot-normalize")]
fn text_normalize(ctx: &Context, args: &[Value]) -> Res<Value> {
    let text = ctx.display(&arg(args, 0), false)?;
    let form = match int_arg(ctx, args, 1)? {
        1 => "NFC",
        2 => "NFD",
        5 => "NFKC",
        6 => "NFKD",
        _ => return ctx.raise(abi::BOUNDS),
    };
    let points: Vec<u32> = text.chars().map(u32::from).collect();
    let mut out = String::new();
    for cp in lumen_common::unicode_norm_impl::normalize(&points, form) {
        match char::from_u32(cp) {
            Some(c) => out.push(c),
            None => return ctx.raise(abi::MALFORMED),
        }
    }
    ctx.new_text(&out)
}

#[cfg(feature = "aot-regex")]
fn general_category(ctx: &Context, cp: u32, punctuation: bool) -> Res<bool> {
    let value = if punctuation { "Punctuation" } else { "Symbol" };
    let Some(ranges) = lumen_common::unicode_props::lookup("General_Category", Some(value)) else { return ctx.raise(UNSUPPORTED) };
    Ok(ranges.binary_search_by(|&(lo, hi)| if hi < cp { core::cmp::Ordering::Less } else if lo > cp { core::cmp::Ordering::Greater } else { core::cmp::Ordering::Equal }).is_ok())
}

#[cfg(not(feature = "aot-regex"))]
fn general_category(ctx: &Context, _cp: u32, _punctuation: bool) -> Res<bool> {
    ctx.detail(UNSUPPORTED, "character categories beyond Latin-1 need the aot-regex runtime feature")
}

fn char_class(ctx: &Context, args: &[Value]) -> Res<Value> {
    let (unit, class) = (int_arg(ctx, args, 0)?, int_arg(ctx, args, 1)?);
    let hit = match class {
        5 => (0xd800..=0xdfff).contains(&unit),
        6 => (0xd800..=0xdbff).contains(&unit),
        7 => (0xdc00..=0xdfff).contains(&unit),
        _ => {
            let Some(c) = u32::try_from(unit).ok().and_then(char::from_u32) else { return Ok(Value::plain(Word::int32(0))) };
            match class {
                3 => c.is_numeric(),
                4 => c.is_control(),
                2 => matches!(c, ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}'),
                0 | 1 => {
                    if unit > 0xff { return general_category(ctx, unit as u32, class == 0).map(|hit| Value::plain(Word::int32(i32::from(hit)))); }
                    let punctuation = matches!(c, '!' | '\\' | '"' | '#' | '%' | '&' | '\'' | '(' | ')' | '*' | ',' | '-' | '.' | '/' | ':' | ';' | '?' | '@' | '[' | ']' | '_' | '{' | '}' | '\u{a1}' | '\u{a7}' | '\u{ab}' | '\u{b6}' | '\u{b7}' | '\u{bb}' | '\u{bf}');
                    let symbol = matches!(c, '$' | '+' | '<' | '=' | '>' | '^' | '`' | '|' | '~' | '\u{a2}'..='\u{a6}' | '\u{a8}' | '\u{a9}' | '\u{ac}' | '\u{ae}'..='\u{b1}' | '\u{b4}' | '\u{b8}' | '\u{d7}' | '\u{f7}');
                    if class == 0 { punctuation } else { symbol }
                }
                _ => return ctx.raise(abi::BOUNDS),
            }
        }
    };
    Ok(Value::plain(Word::int32(i32::from(hit))))
}

fn char_numeric_value(ctx: &Context, args: &[Value]) -> Res<Value> {
    let unit = int_arg(ctx, args, 0)?;
    let value = match unit {
        0x30..=0x39 => (unit - 0x30) as f64,
        0xb2 => 2.0,
        0xb3 => 3.0,
        0xb9 => 1.0,
        0xbc => 0.25,
        0xbd => 0.5,
        0xbe => 0.75,
        _ if unit > 0x7f && u32::try_from(unit).ok().and_then(char::from_u32).is_some_and(char::is_numeric) => {
            return ctx.detail(UNSUPPORTED, "numeric values beyond Latin-1");
        }
        _ => -1.0,
    };
    Ok(Value::num(value))
}

fn decimal_parse(ctx: &Context, args: &[Value]) -> Res<Value> {
    let (styles, attempt) = (int_arg(ctx, args, 1)? as u32, int_arg(ctx, args, 2)? != 0);
    let text = ctx.display(&arg(args, 0), false)?;
    match numtext::parse_decimal(&text, styles, &INVARIANT) {
        Ok((negative, magnitude, scale)) => {
            let flags = (scale << 16) | if negative { 1 << 31 } else { 0 };
            let items = [
                Value::plain(Word::int32(flags as i32)),
                Value::plain(Word::int32((magnitude >> 64) as u32 as i32)),
                Value::int(magnitude as u64 as i64),
            ];
            ctx.new_list(abi::LIST, items.to_vec())
        }
        Err(_) if attempt => Ok(Value::NIL),
        Err(ParseError::Overflow) => ctx.raise(abi::OVERFLOW),
        Err(_) => ctx.raise(abi::MALFORMED),
    }
}
