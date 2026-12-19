//! Byte strings as a language sees them: construction, spelling, text encodings, integers and search.
use super::*;

const STRICT: u8 = 0;
const IGNORE: u8 = 1;
const REPLACE: u8 = 2;
const BACKSLASH: u8 = 3;
const XML: u8 = 4;

#[derive(Clone, Copy, PartialEq)]
enum Codec {
    Utf8,
    Ascii,
    Latin1,
    Utf16 { big: bool, mark: bool },
    Utf32 { big: bool, mark: bool },
}

#[inline(never)]
pub(super) fn call(ctx: &Context, id: Intrinsic, args: &[Value]) -> Res<Value> {
    use Intrinsic as I;
    match id {
        I::BytesMake => make(ctx, args),
        I::Crc32 => {
            let seed = opt_int(ctx, args, 1)?.unwrap_or(0) as u32;
            let body = bytes_of(ctx, &arg(args, 0))?;
            Ok(Value::int(i64::from(lumen_common::crc32::crc32_from(seed, &body))))
        }
        I::BytesRepr => {
            let subject = arg(args, 0);
            let Some(mutable) = ctx.bytes_mutable(&subject) else { return ctx.raise(TYPE) };
            let body = bytes_of(ctx, &subject)?;
            let text = ctx.spell_bytes(&body);
            ctx.new_text(&if mutable { alloc::format!("bytearray({text})") } else { text })
        }
        I::BytesKind => Ok(int_out(ctx, match ctx.bytes_mutable(&arg(args, 0)) {
            None => 0,
            Some(false) => 1,
            Some(true) => 2,
        })),
        I::TextEncode => encode(ctx, args),
        I::BytesDecode => decode(ctx, args),
        I::BytesSplice => splice(ctx, args),
        I::IntToBytes => int_to_bytes(ctx, args),
        I::IntFromBytes => int_from_bytes(ctx, args),
        I::BytesFind => find(ctx, args),
        I::BytesPack => pack(ctx, args),
        #[cfg(feature = "aot-compress")]
        I::Zlib => zlib(ctx, args),
        #[cfg(feature = "aot-compress")]
        I::Adler32 => {
            let seed = opt_int(ctx, args, 1)?.unwrap_or(1) as u32;
            let body = bytes_of(ctx, &arg(args, 0))?;
            Ok(Value::int(i64::from(lumen_common::portable_deflate::adler32_from(seed, &body))))
        }
        #[cfg(feature = "aot-digest")]
        I::Digest => digest(ctx, args),
        I::BytesCodec => codec_op(ctx, args),
        I::BytesUnpack => unpack(ctx, args),
        _ => ctx.raise(UNSUPPORTED),
    }
}

fn bytes_of(ctx: &Context, v: &Value) -> Res<Vec<u8>> {
    match ctx.with_frozen(v, <[u8]>::to_vec) {
        Some(b) => Ok(b),
        None => ctx.raise(TYPE),
    }
}

fn make(ctx: &Context, args: &[Value]) -> Res<Value> {
    let source = arg(args, 0);
    let mutable = ctx.truthy(&arg(args, 1))?;
    let bytes = if let Some(b) = ctx.with_frozen(&source, <[u8]>::to_vec) {
        b
    } else if let Some(n) = source.as_index() {
        let n = usize::try_from(n).or_else(|_| ctx.detail(abi::DOMAIN, "negative count"))?;
        if n > ctx.text_budget() { return ctx.exhausted(); }
        let mut out = Vec::new();
        reserve(ctx, &mut out, n)?;
        out.resize(n, 0);
        out
    } else if source.is_text() {
        return ctx.raise(TYPE);
    } else {
        let mut out = Vec::new();
        let it = ctx.iterate(&source, 3)?;
        while let Some(v) = ctx.advance(&it)? {
            let Some(n) = v.as_index() else { return ctx.raise(TYPE) };
            let Ok(byte) = u8::try_from(n) else { return ctx.detail(abi::DOMAIN, "bytes must be in range(0, 256)") };
            reserve(ctx, &mut out, 1)?;
            out.push(byte);
        }
        out
    };
    if mutable { ctx.object(Object::Bytes(bytes)) } else { ctx.new_frozen(bytes) }
}

fn codec(name: &str) -> Option<Codec> {
    let n: String = name.chars().map(|c| if c == '_' { '-' } else { c.to_ascii_lowercase() }).collect();
    Some(match n.as_str() {
        "utf-8" | "utf8" | "u8" | "utf" | "utf8-ucs2" | "utf8-ucs4" | "cp65001" => Codec::Utf8,
        "ascii" | "us-ascii" | "646" => Codec::Ascii,
        "latin-1" | "latin1" | "latin" | "l1" | "iso-8859-1" | "iso8859-1" | "8859" | "cp819" => Codec::Latin1,
        "utf-16" | "utf16" | "u16" => Codec::Utf16 { big: false, mark: true },
        "utf-16-le" | "utf-16le" => Codec::Utf16 { big: false, mark: false },
        "utf-16-be" | "utf-16be" => Codec::Utf16 { big: true, mark: false },
        "utf-32" | "utf32" | "u32" => Codec::Utf32 { big: false, mark: true },
        "utf-32-le" | "utf-32le" => Codec::Utf32 { big: false, mark: false },
        "utf-32-be" | "utf-32be" => Codec::Utf32 { big: true, mark: false },
        _ => return None,
    })
}

fn errors_of(ctx: &Context, args: &[Value], at: usize) -> Res<u8> {
    let Some(v) = opt(args, at) else { return Ok(STRICT) };
    let Some(t) = ctx.text_of(v) else { return ctx.raise(TYPE) };
    Ok(match t.bytes() {
        b"strict" => STRICT,
        b"ignore" => IGNORE,
        b"replace" => REPLACE,
        b"backslashreplace" => BACKSLASH,
        b"xmlcharrefreplace" => XML,
        _ => return ctx.detail(abi::DOMAIN, "unknown error handler name"),
    })
}

fn codec_of(ctx: &Context, args: &[Value], at: usize) -> Res<(Codec, String)> {
    let name = match opt(args, at) {
        Some(v) => match ctx.text_of(v) {
            Some(t) => String::from_utf8_lossy(t.bytes()).into_owned(),
            None => return ctx.raise(TYPE),
        },
        None => String::from("utf-8"),
    };
    match codec(&name) {
        Some(c) => Ok((c, name)),
        None => ctx.detail(abi::DOMAIN, &alloc::format!("unknown encoding: {name}")),
    }
}

fn encode(ctx: &Context, args: &[Value]) -> Res<Value> {
    let Some(text) = ctx.text_of(&arg(args, 0)) else { return ctx.raise(TYPE) };
    let (codec, name) = codec_of(ctx, args, 1)?;
    let errors = errors_of(ctx, args, 2)?;
    let Ok(s) = core::str::from_utf8(text.bytes()) else {
        return ctx.detail(ENCODING, &alloc::format!("'{name}' codec can't encode character: surrogates not allowed"));
    };
    let mut out = Vec::new();
    reserve(ctx, &mut out, s.len())?;
    let limit = match codec {
        Codec::Ascii => Some(0x80),
        Codec::Latin1 => Some(0x100),
        _ => None,
    };
    match codec {
        Codec::Utf8 => out.extend_from_slice(s.as_bytes()),
        Codec::Ascii | Codec::Latin1 => {
            let max = limit.unwrap_or(0x100);
            for (at, c) in s.chars().enumerate() {
                if (c as u32) < max {
                    out.push(c as u32 as u8);
                    continue;
                }
                match errors {
                    IGNORE => {}
                    REPLACE => out.push(b'?'),
                    BACKSLASH => out.extend_from_slice(escape(c).as_bytes()),
                    XML => out.extend_from_slice(alloc::format!("&#{};", c as u32).as_bytes()),
                    _ => {
                        let msg = alloc::format!("'{name}' codec can't encode character '{}' in position {at}: ordinal not in range({max})", escape(c));
                        return ctx.detail(ENCODING, &msg);
                    }
                }
            }
        }
        Codec::Utf16 { big, mark } => {
            if mark { out.extend_from_slice(&if big { 0xfeffu16.to_be_bytes() } else { 0xfeffu16.to_le_bytes() }); }
            for unit in s.encode_utf16() {
                out.extend_from_slice(&if big { unit.to_be_bytes() } else { unit.to_le_bytes() });
            }
        }
        Codec::Utf32 { big, mark } => {
            if mark { out.extend_from_slice(&if big { 0xfeffu32.to_be_bytes() } else { 0xfeffu32.to_le_bytes() }); }
            for c in s.chars() {
                out.extend_from_slice(&if big { (c as u32).to_be_bytes() } else { (c as u32).to_le_bytes() });
            }
        }
    }
    ctx.new_frozen(out)
}

fn escape(c: char) -> String {
    let n = c as u32;
    if n < 0x100 { alloc::format!("\\x{n:02x}") } else if n < 0x10000 { alloc::format!("\\u{n:04x}") } else { alloc::format!("\\U{n:08x}") }
}

fn decode(ctx: &Context, args: &[Value]) -> Res<Value> {
    let bytes = bytes_of(ctx, &arg(args, 0))?;
    let (codec, name) = codec_of(ctx, args, 1)?;
    let errors = errors_of(ctx, args, 2)?;
    let mut out = String::new();
    let bad = |at: usize, why: &str| -> Res<Value> {
        ctx.detail(ENCODING, &alloc::format!("'{name}' codec can't decode byte 0x{:02x} in position {at}: {why}", bytes.get(at).copied().unwrap_or(0)))
    };
    match codec {
        Codec::Utf8 => {
            let mut at = 0;
            for chunk in bytes.utf8_chunks() {
                out.push_str(chunk.valid());
                at += chunk.valid().len();
                let broken = chunk.invalid();
                if broken.is_empty() { continue; }
                match errors {
                    STRICT => return bad(at, "invalid start byte"),
                    IGNORE => {}
                    BACKSLASH => broken.iter().for_each(|b| out.push_str(&alloc::format!("\\x{b:02x}"))),
                    _ => out.push('\u{fffd}'),
                }
                at += broken.len();
            }
        }
        Codec::Ascii | Codec::Latin1 => {
            let max = if codec == Codec::Ascii { 0x80 } else { 0x100 };
            for (at, &b) in bytes.iter().enumerate() {
                if u32::from(b) < max {
                    out.push(b as char);
                    continue;
                }
                match errors {
                    STRICT => return bad(at, "ordinal not in range(128)"),
                    IGNORE => {}
                    BACKSLASH => out.push_str(&alloc::format!("\\x{b:02x}")),
                    _ => out.push('\u{fffd}'),
                }
            }
        }
        Codec::Utf16 { big, mark } => {
            let mut big = big;
            let mut body = bytes.as_slice();
            if mark {
                match body.get(..2) {
                    Some([0xff, 0xfe]) => body = &body[2..],
                    Some([0xfe, 0xff]) => { big = true; body = &body[2..]; }
                    _ => {}
                }
            }
            if body.len() % 2 != 0 && errors == STRICT { return bad(bytes.len() - 1, "truncated data"); }
            let units = body.chunks_exact(2).map(|p| if big { u16::from_be_bytes([p[0], p[1]]) } else { u16::from_le_bytes([p[0], p[1]]) });
            for r in char::decode_utf16(units) {
                match r {
                    Ok(c) => out.push(c),
                    Err(_) if errors == STRICT => return bad(0, "illegal UTF-16 surrogate"),
                    Err(_) if errors == IGNORE => {}
                    Err(_) => out.push('\u{fffd}'),
                }
            }
        }
        Codec::Utf32 { big, mark } => {
            let mut big = big;
            let mut body = bytes.as_slice();
            if mark {
                match body.get(..4) {
                    Some([0xff, 0xfe, 0, 0]) => body = &body[4..],
                    Some([0, 0, 0xfe, 0xff]) => { big = true; body = &body[4..]; }
                    _ => {}
                }
            }
            if body.len() % 4 != 0 && errors == STRICT { return bad(bytes.len() - 1, "truncated data"); }
            for p in body.chunks_exact(4) {
                let n = if big { u32::from_be_bytes([p[0], p[1], p[2], p[3]]) } else { u32::from_le_bytes([p[0], p[1], p[2], p[3]]) };
                match char::from_u32(n) {
                    Some(c) => out.push(c),
                    None if errors == STRICT => return bad(0, "code point not in range(0x110000)"),
                    None if errors == IGNORE => {}
                    None => out.push('\u{fffd}'),
                }
            }
        }
    }
    ctx.new_text(&out)
}

fn clamp(n: i64, len: usize) -> usize {
    if n < 0 { (n + len as i64).max(0) as usize } else { (n as usize).min(len) }
}

fn splice(ctx: &Context, args: &[Value]) -> Res<Value> {
    let target = arg(args, 0);
    if ctx.bytes_mutable(&target) != Some(true) { return ctx.raise(TYPE); }
    let source = bytes_of(ctx, &arg(args, 3))?;
    let (start, stop) = (opt_int(ctx, args, 1)?, opt_int(ctx, args, 2)?);
    let done = target.payload().and_then(|p| match &mut p.try_borrow_mut().ok()?.kind {
        Kind::Dynamic(Object::Bytes(b)) => {
            let from = start.map_or(0, |n| clamp(n, b.len()));
            let to = stop.map_or(b.len(), |n| clamp(n, b.len())).max(from);
            b.try_reserve(source.len()).ok()?;
            b.splice(from..to, source.iter().copied());
            Some(())
        }
        _ => None,
    });
    match done {
        Some(()) => Ok(Value::NIL),
        None => ctx.exhausted(),
    }
}

fn find(ctx: &Context, args: &[Value]) -> Res<Value> {
    let hay = bytes_of(ctx, &arg(args, 0))?;
    let needle = match arg(args, 1).as_index() {
        Some(n) => match u8::try_from(n) {
            Ok(b) => alloc::vec![b],
            Err(_) => return ctx.detail(abi::DOMAIN, "byte must be in range(0, 256)"),
        },
        None => bytes_of(ctx, &arg(args, 1))?,
    };
    let from = opt_int(ctx, args, 2)?.map_or(0, |n| clamp(n, hay.len()));
    let to = opt_int(ctx, args, 3)?.map_or(hay.len(), |n| clamp(n, hay.len()));
    let last = ctx.truthy(&arg(args, 4))?;
    if to < from || needle.len() > to - from { return Ok(int_out(ctx, -1)); }
    let window = &hay[from..to];
    let mut positions = (0..=window.len() - needle.len()).filter(|&i| window[i..i + needle.len()] == needle[..]);
    let found = if last { positions.next_back() } else { positions.next() };
    Ok(int_out(ctx, found.map_or(-1, |i| (from + i) as i64)))
}

/// The magnitude of an integer value as little endian bytes, and whether it is negative.
fn magnitude(ctx: &Context, v: &Value) -> Res<(bool, Vec<u8>)> {
    #[cfg(feature = "aot-bigint")]
    if let Some(n) = ctx.big_operand(v) {
        let (negative, words) = n.words();
        let mut out: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        while out.last() == Some(&0) { out.pop(); }
        return Ok((negative, out));
    }
    let n = ctx.to_int(v)?;
    let mut out: Vec<u8> = n.unsigned_abs().to_le_bytes().to_vec();
    while out.last() == Some(&0) { out.pop(); }
    Ok((n < 0, out))
}

fn int_to_bytes(ctx: &Context, args: &[Value]) -> Res<Value> {
    let (negative, mut mag) = magnitude(ctx, &arg(args, 0))?;
    let length = usize::try_from(ctx.to_int(&arg(args, 1))?).or_else(|_| ctx.detail(abi::DOMAIN, "length argument must be non-negative"))?;
    if length > ctx.text_budget() { return ctx.exhausted(); }
    let little = ctx.truthy(&arg(args, 2))?;
    let signed = ctx.truthy(&arg(args, 3))?;
    if negative && !signed { return ctx.detail(abi::OVERFLOW, "can't convert negative int to unsigned"); }
    let overflow = || ctx.detail(abi::OVERFLOW, "int too big to convert");
    if mag.len() > length { return overflow(); }
    mag.resize(length, 0);
    if negative {
        let mut carry = true;
        for b in mag.iter_mut() {
            *b = !*b;
            if carry {
                let (v, c) = b.overflowing_add(1);
                *b = v;
                carry = c;
            }
        }
    }
    if signed {
        let top = mag.last().is_some_and(|b| b & 0x80 != 0);
        let zero_value = mag.iter().all(|&b| b == 0) && !negative;
        if length == 0 && negative { return overflow(); }
        if length > 0 && top != negative && !zero_value { return overflow(); }
    }
    if !little { mag.reverse(); }
    ctx.new_frozen(mag)
}

fn int_from_bytes(ctx: &Context, args: &[Value]) -> Res<Value> {
    let mut bytes = bytes_of(ctx, &arg(args, 0))?;
    let little = ctx.truthy(&arg(args, 1))?;
    let signed = ctx.truthy(&arg(args, 2))?;
    if !little { bytes.reverse(); }
    let negative = signed && bytes.last().is_some_and(|b| b & 0x80 != 0);
    if negative {
        let mut carry = true;
        for b in bytes.iter_mut() {
            *b = !*b;
            if carry {
                let (v, c) = b.overflowing_add(1);
                *b = v;
                carry = c;
            }
        }
    }
    #[cfg(feature = "aot-bigint")]
    {
        let words: Vec<u64> = bytes.chunks(8).map(|c| {
            let mut w = [0u8; 8];
            w[..c.len()].copy_from_slice(c);
            u64::from_le_bytes(w)
        }).collect();
        return ctx.integer_value(lumen_common::bigint::BigInt::from_words(negative, words));
    }
    #[cfg(not(feature = "aot-bigint"))]
    {
        if bytes.iter().skip(8).any(|&b| b != 0) { return ctx.raise(abi::OVERFLOW); }
        let mut w = [0u8; 8];
        let n = bytes.len().min(8);
        w[..n].copy_from_slice(&bytes[..n]);
        let value = u64::from_le_bytes(w);
        match i64::try_from(value) {
            Ok(v) => Ok(int_out(ctx, if negative { -v } else { v })),
            Err(_) => ctx.raise(abi::OVERFLOW),
        }
    }
}

fn format_of(ctx: &Context, v: &Value) -> Res<Vec<u8>> {
    match ctx.text_of(v) {
        Some(t) => Ok(t.bytes().to_vec()),
        None => ctx.raise(TYPE),
    }
}

fn pack(ctx: &Context, args: &[Value]) -> Res<Value> {
    use lumen_common::binary_format::{self as format, Item, Want};
    let fmt = format_of(ctx, &arg(args, 0))?;
    let values = snapshot(ctx, &arg(args, 1))?;
    let packed = format::pack(&fmt, format::MAX_SIZE, |n, want| {
        let Some(v) = values.get(n - 2) else { return Err(alloc::string::String::from("not enough arguments")) };
        match want {
            Want::Bytes => ctx
                .with_frozen(v, |b| Item::Bytes(b.to_vec()))
                .ok_or_else(|| alloc::string::String::from("bytes expected")),
            Want::Number => {
                if let Some(i) = v.as_index() { return Ok(Item::Integer(i128::from(i))); }
                if v.tag() == abi::BOOL { return Ok(Item::Integer(i128::from(v.as_bool() == Some(true)))); }
                #[cfg(feature = "aot-bigint")]
                if ctx.big_value(v).is_some() { return Err(alloc::string::String::from("argument out of range")); }
                match v.as_num() {
                    Some(x) => Ok(Item::Number(x)),
                    None => Err(alloc::string::String::from("number expected")),
                }
            }
        }
    });
    match packed {
        Ok(b) => ctx.new_frozen(b),
        Err(e) => ctx.detail(abi::DOMAIN, &e.message),
    }
}

fn unpack(ctx: &Context, args: &[Value]) -> Res<Value> {
    use lumen_common::binary_format::{self as format, Out};
    let fmt = format_of(ctx, &arg(args, 0))?;
    let data = bytes_of(ctx, &arg(args, 1))?;
    let start = opt_int(ctx, args, 2)?.unwrap_or(0);
    let Ok(start) = usize::try_from(start) else { return ctx.detail(abi::DOMAIN, "offset out of range") };
    match format::unpack_exact(&fmt, format::MAX_SIZE, &data, start) {
        Ok((values, _)) => {
            let mut out = Vec::new();
            reserve(ctx, &mut out, values.len())?;
            for v in values {
                out.push(match v {
                    Out::Integer(n) => match i64::try_from(n) {
                        Ok(small) => int_out(ctx, small),
                        Err(_) => big_out(ctx, n as u64)?,
                    },
                    Out::Number(x) => Value::num(x),
                    Out::Bytes(b) => ctx.new_frozen(b)?,
                });
            }
            ctx.new_list(abi::TUPLE, out)
        }
        Err(e) => ctx.detail(abi::DOMAIN, &e.message),
    }
}

#[cfg(feature = "aot-bigint")]
fn big_out(ctx: &Context, n: u64) -> Res<Value> {
    ctx.integer_value(lumen_common::bigint::BigInt::from_u64(n))
}

#[cfg(not(feature = "aot-bigint"))]
fn big_out(ctx: &Context, _n: u64) -> Res<Value> {
    ctx.raise(abi::OVERFLOW)
}

#[cfg(feature = "aot-compress")]
fn zlib(ctx: &Context, args: &[Value]) -> Res<Value> {
    use lumen_common::portable_deflate as z;
    let mode = int_arg(ctx, args, 0)?;
    let data = bytes_of(ctx, &arg(args, 1))?;
    let result = if mode % 2 == 0 {
        let level = opt_int(ctx, args, 2)?.unwrap_or(-1) as i32;
        match mode {
            0 => z::zlib_compress(&data, level),
            2 => z::deflate(&data, level),
            _ => z::gzip_compress(&data, level),
        }
    } else {
        let limit = opt_int(ctx, args, 2)?.and_then(|n| usize::try_from(n).ok()).unwrap_or(ctx.text_budget());
        match mode {
            1 => z::zlib_decompress(&data, limit),
            3 => z::inflate(&data, limit),
            _ => z::gzip_decompress(&data, limit),
        }
    };
    match result {
        Ok(out) => ctx.new_frozen(out),
        Err(message) => ctx.detail(abi::DOMAIN, &message),
    }
}

fn codec_op(ctx: &Context, args: &[Value]) -> Res<Value> {
    use lumen_common::codec;
    let operation = int_arg(ctx, args, 0)?;
    let data = bytes_of(ctx, &arg(args, 1))?;
    let a = opt_int(ctx, args, 2)?.unwrap_or(0);
    let b = opt_int(ctx, args, 3)?.unwrap_or(0);
    let failed = |message: alloc::string::String| ctx.detail::<Value>(abi::DOMAIN, &message);
    let out = match operation {
        0 => codec::hex_encode(&data).into_bytes(),
        1 => match codec::hex_decode_strict(&data) {
            Ok(v) => v,
            Err(e) => return failed(alloc::format!("{e}")),
        },
        2 => codec::base64_encode(&data, a != 0, b != 0).into_bytes(),
        3 => match codec::base64_decode_binascii(&data, a != 0) {
            Ok(v) => v,
            Err(e) => return failed(alloc::format!("{e}")),
        },
        4 => match codec::uu_encode_line(&data, a != 0) {
            Ok(v) => v,
            Err(e) => return failed(alloc::string::String::from(e)),
        },
        5 => match codec::uu_decode_line(&data) {
            Ok(v) => v,
            Err(e) => return failed(alloc::string::String::from(e)),
        },
        6 => return Ok(Value::int(i64::from(codec::crc_hqx(&data, a as u32)))),
        7 => codec::qp_encode(&data, a & 1 != 0, a & 2 != 0, a & 4 != 0),
        8 => codec::qp_decode(&data, a != 0),
        _ => return ctx.raise(UNSUPPORTED),
    };
    ctx.new_frozen(out)
}

#[cfg(feature = "aot-digest")]
fn digest(ctx: &Context, args: &[Value]) -> Res<Value> {
    use lumen_common::hash::{self, Algo, Blake2, Hasher};
    let Some(name) = ctx.text_of(&arg(args, 0)) else { return ctx.raise(TYPE) };
    let name = core::str::from_utf8(name.bytes()).unwrap_or("").to_ascii_lowercase();
    let source = arg(args, 1);
    let chunks = match ctx.with_frozen(&source, <[u8]>::to_vec) {
        Some(one) => alloc::vec![one],
        None => {
            let mut out = Vec::new();
            for item in snapshot(ctx, &source)? { out.push(bytes_of(ctx, &item)?); }
            out
        }
    };
    let optional = |i: usize| -> Res<Vec<u8>> {
        match opt(args, i) {
            Some(v) => bytes_of(ctx, v),
            None => Ok(Vec::new()),
        }
    };
    let key = optional(2)?;
    let size = opt_int(ctx, args, 3)?;
    let wide = match name.as_str() {
        "blake2b" => Some(true),
        "blake2s" => Some(false),
        _ => None,
    };
    if let Some(wide) = wide {
        let size = size.unwrap_or(Blake2::max_size(wide) as i64);
        let (salt, person) = (optional(4)?, optional(5)?);
        let in_range = |n: usize, max: usize| n <= max;
        if size < 1 || !in_range(size as usize, Blake2::max_size(wide)) {
            return ctx.detail(abi::DOMAIN, "digest_size for blake2 is out of range");
        }
        if !in_range(key.len(), Blake2::max_size(wide)) {
            return ctx.detail(abi::DOMAIN, "maximum key length is exceeded");
        }
        if !in_range(salt.len(), Blake2::salt_size(wide)) || !in_range(person.len(), Blake2::salt_size(wide)) {
            return ctx.detail(abi::DOMAIN, "maximum salt or person length is exceeded");
        }
        let mut hasher = Blake2::new(wide, size as usize, &key, &salt, &person);
        for c in &chunks { hasher.update(c); }
        return ctx.new_frozen(hasher.finish());
    }
    let Some(algo) = Algo::from_name(&name) else { return ctx.detail(abi::DOMAIN, "unsupported hash type") };
    let out = if opt(args, 2).is_some() {
        let Some(mut mac) = hash::Hmac::new(algo, &key) else { return ctx.detail(abi::DOMAIN, "unsupported hash type") };
        for c in &chunks { mac.update(c); }
        mac.finish()
    } else {
        let mut hasher = Hasher::new(algo);
        for c in &chunks { hasher.update(c); }
        match size {
            Some(n) if algo.is_xof() => {
                let Ok(n) = usize::try_from(n) else { return ctx.detail(abi::DOMAIN, "negative length") };
                if n > ctx.text_budget() { return ctx.exhausted(); }
                hasher.finish_len(n)
            }
            _ => hasher.finish(),
        }
    };
    ctx.new_frozen(out)
}
