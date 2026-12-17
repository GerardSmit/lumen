use super::super::typed::{elem_kind, Info, ORDER};
use super::*;
use lumen_common::buffer::{struct_code, ByteOrder, ElemKind, StructMode};
use lumen_common::codec;

#[inline(never)]
pub(super) fn call(ctx: &Context, id: Intrinsic, args: &[Value]) -> Res<Value> {
    use Intrinsic as I;
    match id {
        I::TypedNew => construct(ctx, args),
        I::TypedFrom => from(ctx, args),
        I::TypedSlice => slice(ctx, args, true),
        I::TypedSubarray => slice(ctx, args, false),
        I::TypedSet => set(ctx, args),
        I::TypedFill => fill(ctx, args),
        I::TypedToList => {
            let info = view(ctx, &arg(args, 0))?;
            ctx.new_list(abi::LIST, ctx.typed_values(&info)?)
        }
        I::TypedBuffer => Ok(view(ctx, &arg(args, 0))?.buffer),
        I::TypedByteOffset => Ok(int_out(ctx, view(ctx, &arg(args, 0))?.offset as i64)),
        I::TypedByteLength => {
            let info = view(ctx, &arg(args, 0))?;
            Ok(int_out(ctx, (ctx.typed_count(&info) * info.size()) as i64))
        }
        I::TypedElementSize => Ok(int_out(ctx, view(ctx, &arg(args, 0))?.size() as i64)),
        I::TypedSameBuffer => {
            let ((a, _), (b, _)) = (target(ctx, &arg(args, 0))?, target(ctx, &arg(args, 1))?);
            Ok(Value::bool(a.same(&b)))
        }
        I::TypedCompare => compare(ctx, args),
        I::TypedGet => get(ctx, args),
        I::TypedPut => put(ctx, args),
        I::TypedBufferSlice => buffer_slice(ctx, args),
        I::TypedAppend | I::TypedExtend | I::TypedPop | I::TypedInsert | I::TypedFromBytes => grow(ctx, id, args),
        I::TypedCast => cast(ctx, args),
        I::TypedRelease => {
            view(ctx, &arg(args, 0))?;
            ctx.typed_update(&arg(args, 0), |t| t.release());
            Ok(Value::NIL)
        }
        I::TypedToBytes => {
            let info = view(ctx, &arg(args, 0))?;
            let from = info.offset;
            ctx.new_frozen(bytes_of(ctx, &info.buffer, from, from + ctx.typed_count(&info) * info.size())?)
        }
        I::TypedFormat => {
            let info = view(ctx, &arg(args, 0))?;
            ctx.new_text(core::str::from_utf8(&[info.kind.struct_char()]).unwrap_or("B"))
        }
        I::TypedReadOnly => {
            let info = view(ctx, &arg(args, 0))?;
            Ok(Value::bool(ctx.bytes_mutable(&info.buffer) != Some(true)))
        }
        I::TypedCopyWithin => copy_within(ctx, args),
        I::BufferResize => resize(ctx, args),
        I::BufferTransfer => transfer(ctx, args),
        I::BufferEncode => encode(ctx, args),
        I::BufferDecode => decode(ctx, args),
        _ => ctx.raise(UNSUPPORTED),
    }
}

/// Run a list algorithm on a view's elements. None when the receiver is not a view.
pub(super) fn via_list(ctx: &Context, id: Intrinsic, args: &[Value]) -> Option<Res<Value>> {
    if !((160..=223).contains(&(id as u32)) || id == Intrinsic::TextJoin) { return None; }
    let info = ctx.typed_info(args.first()?)?;
    Some(on_elements(ctx, id, args, info))
}

fn on_elements(ctx: &Context, id: Intrinsic, args: &[Value], info: Info) -> Res<Value> {
    use Intrinsic as I;
    let elements = ctx.typed_values(&info)?;
    let info = Info { flags: info.flags & !abi::TYPED_TRACKING, ..info };
    if matches!(id, I::ListSort | I::ListSorted) && opt(args, 1).is_none() {
        let mut keyed = Vec::new();
        reserve(ctx, &mut keyed, elements.len())?;
        for v in elements {
            keyed.push((ctx.to_num(&v)?, v));
        }
        keyed.sort_by(|a, b| a.0.total_cmp(&b.0));
        let sorted: Vec<Value> = keyed.into_iter().map(|(_, v)| v).collect();
        if id == I::ListSorted { return build(ctx, &info, sorted); }
        return store_all(ctx, &info, &sorted, arg(args, 0));
    }
    let list = ctx.new_list(abi::LIST, elements)?;
    let mut forwarded = cloned(ctx, args)?;
    forwarded[0] = list.clone();
    let result = ctx.dispatch(id, forwarded)?;
    match id {
        I::ListSort | I::ListReverse => store_all(ctx, &info, &snapshot(ctx, &list)?, arg(args, 0)),
        I::ListMap | I::ListFilter | I::ListReversed | I::ListSorted => build(ctx, &info, snapshot(ctx, &result)?),
        _ => Ok(result),
    }
}

fn store_all(ctx: &Context, info: &Info, values: &[Value], result: Value) -> Res<Value> {
    for (i, v) in values.iter().enumerate() { ctx.typed_write(info, i, v)?; }
    Ok(result)
}

fn view(ctx: &Context, v: &Value) -> Res<Info> {
    match ctx.typed_info(v) {
        Some(info) => Ok(info),
        None => ctx.raise(TYPE),
    }
}

/// The buffer behind a view or a buffer, and the byte position its elements start at.
fn target(ctx: &Context, v: &Value) -> Res<(Value, usize)> {
    if let Some(info) = ctx.typed_info(v) { return Ok((info.buffer, info.offset)); }
    if ctx.with_frozen(v, <[u8]>::len).is_some() { return Ok((v.clone(), 0)); }
    ctx.raise(TYPE)
}

pub(super) fn kind_arg(ctx: &Context, v: &Value) -> Res<ElemKind> {
    if v.is_text() {
        let text = ctx.display(v, false)?;
        let kind = match text.as_bytes() {
            [c] => struct_code(*c, StructMode::Native).and_then(|code| code.kind),
            _ => None,
        };
        return match kind {
            Some(k) if k.is_int() || k.is_float() => Ok(k),
            _ => ctx.detail(TYPE, "memoryview: destination format must be a native single character format prefixed with an optional '@'"),
        };
    }
    match elem_kind(ctx.to_int(v)?) {
        Some(kind) => Ok(kind),
        None => ctx.raise(UNSUPPORTED),
    }
}

fn flag(v: &Value) -> bool {
    v.as_bool().unwrap_or_else(|| v.as_index().is_some_and(|n| n != 0))
}

fn count(ctx: &Context, n: i64) -> Res<usize> {
    match usize::try_from(n) {
        Ok(n) => Ok(n),
        Err(_) => ctx.raise(abi::BOUNDS),
    }
}

pub(super) fn zeroed(ctx: &Context, bytes: usize) -> Res<Value> {
    if bytes > ctx.text_budget() { return ctx.exhausted(); }
    let mut out = Vec::new();
    reserve(ctx, &mut out, bytes)?;
    out.resize(bytes, 0);
    ctx.object(Object::Bytes(out))
}

fn bytes_of(ctx: &Context, buffer: &Value, from: usize, to: usize) -> Res<Vec<u8>> {
    let piece = ctx.with_frozen(buffer, |b| b.get(from..to).map(<[u8]>::to_vec)).flatten();
    match piece {
        Some(piece) => Ok(piece),
        None => ctx.raise(abi::BOUNDS),
    }
}

/// A new view of the kind, flags and prototype of `like` over a new buffer holding `values`.
fn build(ctx: &Context, like: &Info, values: Vec<Value>) -> Res<Value> {
    let bytes = match values.len().checked_mul(like.size()) {
        Some(n) => n,
        None => return ctx.exhausted(),
    };
    let info = Info {
        buffer: zeroed(ctx, bytes)?, offset: 0, len: values.len(), kind: like.kind,
        flags: like.flags, proto: like.proto.clone(),
    };
    for (i, v) in values.iter().enumerate() { ctx.typed_write(&info, i, v)?; }
    ctx.typed_make(info)
}

fn elements_of(ctx: &Context, v: &Value) -> Res<Vec<Value>> {
    match ctx.typed_info(v) {
        Some(info) => ctx.typed_values(&info),
        None if v.is_nil() => Ok(Vec::new()),
        None => snapshot(ctx, v),
    }
}

fn construct(ctx: &Context, args: &[Value]) -> Res<Value> {
    let kind = kind_arg(ctx, &arg(args, 0))?;
    let flags = opt_int(ctx, args, 5)?.unwrap_or(0) as u32;
    let proto = arg(args, 4);
    let source = arg(args, 1);
    let size = kind.size();
    let shell = Info { buffer: Value::NIL, offset: 0, len: 0, kind, flags, proto };
    if source.as_num().is_some() {
        let n = count(ctx, ctx.to_int(&source)?)?;
        let Some(bytes) = n.checked_mul(size) else { return ctx.exhausted() };
        return ctx.typed_make(Info { buffer: zeroed(ctx, bytes)?, len: n, ..shell });
    }
    if let Some(total) = ctx.with_frozen(&source, <[u8]>::len) {
        let offset = count(ctx, opt_int(ctx, args, 2)?.unwrap_or(0))?;
        if offset > total { return ctx.raise(abi::BOUNDS); }
        if offset % size != 0 { return ctx.detail(abi::DOMAIN, "start offset must be a multiple of the element size"); }
        let len = match opt_int(ctx, args, 3)? {
            Some(n) => {
                let n = count(ctx, n)?;
                if n.checked_mul(size).and_then(|b| b.checked_add(offset)).is_none_or(|end| end > total) { return ctx.raise(abi::BOUNDS); }
                n
            }
            None if flags & abi::TYPED_TRACKING != 0 => 0,
            None if (total - offset) % size != 0 => return ctx.detail(abi::DOMAIN, "byte length must be a multiple of the element size"),
            None => (total - offset) / size,
        };
        return ctx.typed_make(Info { buffer: source, offset, len, ..shell });
    }
    build(ctx, &shell, elements_of(ctx, &source)?)
}

fn from(ctx: &Context, args: &[Value]) -> Res<Value> {
    let kind = kind_arg(ctx, &arg(args, 0))?;
    let flags = opt_int(ctx, args, 4)?.unwrap_or(0) as u32;
    let shell = Info { buffer: Value::NIL, offset: 0, len: 0, kind, flags, proto: arg(args, 3) };
    let mut items = elements_of(ctx, &arg(args, 1))?;
    if let Some(mapper) = opt(args, 2) {
        let mut mapped = Vec::new();
        reserve(ctx, &mut mapped, items.len())?;
        for (i, v) in items.into_iter().enumerate() {
            mapped.push(ctx.call_value(mapper, vec![v, int_out(ctx, i as i64)])?);
        }
        items = mapped;
    }
    build(ctx, &shell, items)
}

fn slice(ctx: &Context, args: &[Value], copy: bool) -> Res<Value> {
    let info = view(ctx, &arg(args, 0))?;
    let size = info.size();
    let (from, to) = span(ctx, ctx.typed_count(&info), opt_int(ctx, args, 1)?, opt_int(ctx, args, 2)?);
    let flags = info.flags & !abi::TYPED_TRACKING;
    if copy {
        let bytes = bytes_of(ctx, &info.buffer, info.offset + from * size, info.offset + to * size)?;
        let buffer = ctx.object(Object::Bytes(bytes))?;
        return ctx.typed_make(Info { buffer, offset: 0, len: to - from, flags, ..info });
    }
    ctx.typed_make(Info { offset: info.offset + from * size, len: to - from, flags, ..info })
}

fn set(ctx: &Context, args: &[Value]) -> Res<Value> {
    let info = view(ctx, &arg(args, 0))?;
    let at = count(ctx, opt_int(ctx, args, 2)?.unwrap_or(0))?;
    let values = elements_of(ctx, &arg(args, 1))?;
    if at.checked_add(values.len()).is_none_or(|end| end > ctx.typed_count(&info)) { return ctx.raise(abi::BOUNDS); }
    for (i, v) in values.iter().enumerate() { ctx.typed_write(&info, at + i, v)?; }
    Ok(Value::NIL)
}

fn fill(ctx: &Context, args: &[Value]) -> Res<Value> {
    let info = view(ctx, &arg(args, 0))?;
    let size = info.size();
    let (from, to) = span(ctx, ctx.typed_count(&info), opt_int(ctx, args, 2)?, opt_int(ctx, args, 3)?);
    let word = ctx.element_in(info.kind, info.lenient(), &arg(args, 1), ORDER)?;
    let mut data = Vec::new();
    reserve(ctx, &mut data, (to - from) * size)?;
    for _ in from..to { data.extend_from_slice(&word[..size]); }
    ctx.buffer_write(&info.buffer, info.offset + from * size, &data)?;
    Ok(arg(args, 0))
}

fn compare(ctx: &Context, args: &[Value]) -> Res<Value> {
    let (a, b) = (elements_of(ctx, &arg(args, 0))?, elements_of(ctx, &arg(args, 1))?);
    for (x, y) in a.iter().zip(&b) {
        let order = ctx.to_num(x)?.total_cmp(&ctx.to_num(y)?);
        if order.is_ne() { return Ok(int_out(ctx, order as i64)); }
    }
    Ok(int_out(ctx, a.len().cmp(&b.len()) as i64))
}

fn get(ctx: &Context, args: &[Value]) -> Res<Value> {
    let (buffer, base) = target(ctx, &arg(args, 0))?;
    let at = count(ctx, ctx.to_int(&arg(args, 1))?)?.saturating_add(base);
    let kind = kind_arg(ctx, &arg(args, 2))?;
    let order = ByteOrder::little_if(flag(&arg(args, 3)));
    let size = kind.size();
    let raw = ctx.with_frozen(&buffer, |b| {
        let slice = b.get(at..at.checked_add(size)?)?;
        let mut word = [0u8; 8];
        word[..size].copy_from_slice(slice);
        Some(word)
    });
    match raw.flatten() {
        Some(word) => ctx.element_out(kind, &word[..size], order),
        None => ctx.raise(abi::BOUNDS),
    }
}

fn put(ctx: &Context, args: &[Value]) -> Res<Value> {
    let (buffer, base) = target(ctx, &arg(args, 0))?;
    let at = count(ctx, ctx.to_int(&arg(args, 1))?)?.saturating_add(base);
    let kind = kind_arg(ctx, &arg(args, 2))?;
    let order = ByteOrder::little_if(flag(&arg(args, 3)));
    let word = ctx.element_in(kind, true, &arg(args, 4), order)?;
    if !ctx.buffer_write(&buffer, at, &word[..kind.size()])? { return ctx.raise(abi::BOUNDS); }
    Ok(Value::NIL)
}

fn buffer_slice(ctx: &Context, args: &[Value]) -> Res<Value> {
    let (buffer, _) = target(ctx, &arg(args, 0))?;
    let total = ctx.with_frozen(&buffer, <[u8]>::len).unwrap_or(0);
    let (from, to) = span(ctx, total, opt_int(ctx, args, 1)?, opt_int(ctx, args, 2)?);
    let bytes = bytes_of(ctx, &buffer, from, to)?;
    ctx.object(Object::Bytes(bytes))
}

fn grow(ctx: &Context, id: Intrinsic, args: &[Value]) -> Res<Value> {
    use Intrinsic as I;
    let info = view(ctx, &arg(args, 0))?;
    if info.flags & abi::TYPED_TRACKING == 0 { return ctx.detail(TYPE, "cannot resize this view"); }
    let (size, count) = (info.size(), ctx.typed_count(&info));
    let encode = |v: &Value| ctx.element_in(info.kind, info.lenient(), v, ORDER);
    match id {
        I::TypedAppend => {
            let word = encode(&arg(args, 1))?;
            ctx.edit_bytes(&info.buffer, |b| { b.try_reserve(size).ok()?; b.extend_from_slice(&word[..size]); Some(()) })?;
            Ok(Value::NIL)
        }
        I::TypedExtend => {
            let mut data = Vec::new();
            for v in elements_of(ctx, &arg(args, 1))? {
                let word = encode(&v)?;
                reserve(ctx, &mut data, size)?;
                data.extend_from_slice(&word[..size]);
            }
            ctx.edit_bytes(&info.buffer, |b| { b.try_reserve(data.len()).ok()?; b.extend_from_slice(&data); Some(()) })?;
            Ok(Value::NIL)
        }
        I::TypedFromBytes => {
            let Some(data) = ctx.with_frozen(&arg(args, 1), <[u8]>::to_vec) else { return ctx.raise(TYPE) };
            if data.len() % size != 0 { return ctx.detail(abi::DOMAIN, "bytes length not a multiple of item size"); }
            ctx.edit_bytes(&info.buffer, |b| { b.try_reserve(data.len()).ok()?; b.extend_from_slice(&data); Some(()) })?;
            Ok(Value::NIL)
        }
        I::TypedPop => {
            let n = count as i64;
            let at = opt_int(ctx, args, 1)?.unwrap_or(-1);
            let at = if at < 0 { at + n } else { at };
            if !(0..n).contains(&at) { return ctx.raise(abi::BOUNDS); }
            let value = ctx.typed_read(&info, at as usize)?;
            let from = info.offset + at as usize * size;
            ctx.edit_bytes(&info.buffer, |b| { b.drain(from..from + size); Some(()) })?;
            Ok(value)
        }
        _ => {
            let n = count as i64;
            let at = ctx.to_int(&arg(args, 1))?;
            let at = (if at < 0 { at.saturating_add(n) } else { at }).clamp(0, n) as usize;
            let word = encode(&arg(args, 2))?;
            let from = info.offset + at * size;
            ctx.edit_bytes(&info.buffer, |b| { b.try_reserve(size).ok()?; b.splice(from..from, word[..size].iter().copied()); Some(()) })?;
            Ok(Value::NIL)
        }
    }
}

fn cast(ctx: &Context, args: &[Value]) -> Res<Value> {
    let info = view(ctx, &arg(args, 0))?;
    let kind = match opt(args, 1) { Some(v) => kind_arg(ctx, v)?, None => info.kind };
    let (old, new) = (info.size(), kind.size());
    if old != 1 && new != 1 { return ctx.detail(TYPE, "memoryview: cannot cast between two non-byte formats"); }
    let bytes = ctx.typed_count(&info) * old;
    if bytes % new != 0 { return ctx.detail(TYPE, "memoryview: length is not a multiple of itemsize"); }
    let proto = if opt(args, 2).is_some() { arg(args, 2) } else { info.proto.clone() };
    ctx.typed_make(Info { kind, len: bytes / new, flags: info.flags & !abi::TYPED_TRACKING, proto, ..info })
}

fn copy_within(ctx: &Context, args: &[Value]) -> Res<Value> {
    let info = view(ctx, &arg(args, 0))?;
    let (size, n) = (info.size(), ctx.typed_count(&info));
    let target = span(ctx, n, Some(ctx.to_int(&arg(args, 1))?), None).0;
    let (from, to) = span(ctx, n, opt_int(ctx, args, 2)?, opt_int(ctx, args, 3)?);
    let moved = (to - from).min(n - target);
    let base = info.offset;
    ctx.edit_bytes(&info.buffer, |b| {
        b.copy_within(base + from * size..base + (from + moved) * size, base + target * size);
        Some(())
    })?;
    Ok(arg(args, 0))
}

fn resize(ctx: &Context, args: &[Value]) -> Res<Value> {
    let (buffer, _) = target(ctx, &arg(args, 0))?;
    let len = count(ctx, ctx.to_int(&arg(args, 1))?)?;
    if len > ctx.text_budget() { return ctx.exhausted(); }
    ctx.edit_bytes(&buffer, |b| {
        if len > b.len() { b.try_reserve(len - b.len()).ok()?; }
        b.resize(len, 0);
        Some(())
    })?;
    Ok(Value::NIL)
}

fn transfer(ctx: &Context, args: &[Value]) -> Res<Value> {
    let (buffer, _) = target(ctx, &arg(args, 0))?;
    let len = match opt_int(ctx, args, 1)? { Some(n) => Some(count(ctx, n)?), None => None };
    if len.is_some_and(|n| n > ctx.text_budget()) { return ctx.exhausted(); }
    let mut moved = ctx.edit_bytes(&buffer, |b| Some(core::mem::take(b)))?;
    if let Some(n) = len {
        let more = n.saturating_sub(moved.len());
        reserve(ctx, &mut moved, more)?;
        moved.resize(n, 0);
    }
    ctx.object(Object::Bytes(moved))
}

fn encode_text(bytes: &[u8], name: &str) -> Option<String> {
    Some(match name.to_ascii_lowercase().as_str() {
        "utf8" | "utf-8" => String::from_utf8_lossy(bytes).into_owned(),
        "hex" => codec::hex_encode(bytes),
        "base64" => codec::base64_encode(bytes, false, true),
        "base64url" => codec::base64_encode(bytes, true, false),
        "latin1" | "binary" => bytes.iter().map(|&b| char::from(b)).collect(),
        "ascii" => bytes.iter().map(|&b| char::from(b & 0x7f)).collect(),
        "utf16le" | "utf-16le" | "ucs2" | "ucs-2" => {
            let units: Vec<u16> = bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
            String::from_utf16_lossy(&units)
        }
        _ => return None,
    })
}

fn decode_text(text: &str, name: &str) -> Option<Vec<u8>> {
    Some(match name.to_ascii_lowercase().as_str() {
        "utf8" | "utf-8" => text.as_bytes().to_vec(),
        "hex" => codec::hex_decode_lenient(text.as_bytes()),
        "base64" | "base64url" => codec::base64_decode_lenient(text.as_bytes()),
        "latin1" | "binary" | "ascii" => text.chars().map(|c| c as u32 as u8).collect(),
        "utf16le" | "utf-16le" | "ucs2" | "ucs-2" => text.encode_utf16().flat_map(u16::to_le_bytes).collect(),
        _ => return None,
    })
}

fn encoding_name(ctx: &Context, args: &[Value]) -> Res<String> {
    match opt(args, 1) {
        Some(v) => ctx.display(v, false),
        None => Ok(String::from("utf8")),
    }
}

fn encode(ctx: &Context, args: &[Value]) -> Res<Value> {
    let (buffer, base) = target(ctx, &arg(args, 0))?;
    let total = match ctx.typed_info(&arg(args, 0)) {
        Some(info) => ctx.typed_count(&info) * info.size(),
        None => ctx.with_frozen(&buffer, <[u8]>::len).unwrap_or(0),
    };
    let (from, to) = span(ctx, total, opt_int(ctx, args, 2)?, opt_int(ctx, args, 3)?);
    let bytes = bytes_of(ctx, &buffer, base + from, base + to)?;
    let name = encoding_name(ctx, args)?;
    match encode_text(&bytes, &name) {
        Some(text) => ctx.new_text(&text),
        None => ctx.detail(TYPE, "unknown encoding"),
    }
}

fn decode(ctx: &Context, args: &[Value]) -> Res<Value> {
    let text = ctx.display(&arg(args, 0), false)?;
    let name = encoding_name(ctx, args)?;
    match decode_text(&text, &name) {
        Some(bytes) => ctx.object(Object::Bytes(bytes)),
        None => ctx.detail(TYPE, "unknown encoding"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn element_codes_map_to_the_shared_kinds() {
        assert_eq!(elem_kind(abi::ELEM_I8 as i64), Some(ElemKind::I8));
        assert_eq!(elem_kind(abi::ELEM_U8_CLAMPED as i64), Some(ElemKind::U8Clamped));
        assert_eq!(elem_kind(abi::ELEM_F32 as i64), Some(ElemKind::F32));
        assert_eq!(elem_kind(abi::ELEM_U64 as i64), Some(ElemKind::U64));
        assert_eq!(elem_kind(-1), None);
        assert_eq!(elem_kind(abi::ELEM_U64 as i64 + 1), None);
    }

    #[test]
    fn element_sizes_follow_the_kinds() {
        let sizes: Vec<usize> = (0..=abi::ELEM_U64 as i64).filter_map(elem_kind).map(ElemKind::size).collect();
        assert_eq!(sizes, [1, 1, 1, 2, 2, 4, 4, 2, 4, 8, 8, 8]);
    }

    #[test]
    fn format_characters_resolve_natively() {
        let kind = |c: u8| struct_code(c, StructMode::Native).and_then(|code| code.kind);
        assert_eq!(kind(b'B'), Some(ElemKind::U8));
        assert_eq!(kind(b'h'), Some(ElemKind::I16));
        assert_eq!(kind(b'd'), Some(ElemKind::F64));
        assert_eq!(kind(b'z'), None);
        assert_eq!(ElemKind::U8Clamped.struct_char(), b'B');
    }

    #[test]
    fn text_encodings_round_trip() {
        let bytes = [0u8, 1, 0xfe, 0xff, b'a'];
        for name in ["hex", "base64", "base64url", "latin1"] {
            let text = encode_text(&bytes, name).unwrap();
            assert_eq!(decode_text(&text, name).unwrap(), bytes, "{name}");
        }
        assert_eq!(encode_text(b"hi", "hex").unwrap(), "6869");
        assert_eq!(encode_text(b"hi", "base64").unwrap(), "aGk=");
        assert_eq!(decode_text("é", "latin1").unwrap(), [0xe9]);
        assert_eq!(decode_text("aé", "utf16le").unwrap(), [b'a', 0, 0xe9, 0]);
        assert_eq!(encode_text(&[b'a', 0, 0xe9, 0], "utf16le").unwrap(), "aé");
        assert_eq!(encode_text(&[0xff], "ascii").unwrap(), "");
        assert!(encode_text(b"", "rot13").is_none());
        assert!(decode_text("", "rot13").is_none());
    }

    #[test]
    fn element_conversions_wrap_or_refuse() {
        use lumen_common::buffer::{store_f64, store_int_checked, load_int};
        let mut word = [0u8; 8];
        store_f64(ElemKind::U8, 257.0, &mut word, ORDER);
        assert_eq!(word[0], 1);
        store_f64(ElemKind::U8Clamped, 300.0, &mut word, ORDER);
        assert_eq!(word[0], 255);
        store_f64(ElemKind::I16, -32769.0, &mut word, ORDER);
        assert_eq!(load_int(ElemKind::I16, &word, ORDER), 32767);
        assert!(store_int_checked(ElemKind::U8, 256, &mut word, ORDER).is_err());
        assert!(store_int_checked(ElemKind::I8, -128, &mut word, ORDER).is_ok());
    }
}
