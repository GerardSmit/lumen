use super::*;

/// Little-endian reads and writes over a byte buffer. Offsets are zero based byte positions.
#[cfg_attr(not(feature = "aot-specialize"), inline(never))]
#[cfg_attr(feature = "aot-specialize", inline(always))]
pub(super) fn call(ctx: &Context, id: Intrinsic, args: &[Value]) -> Res<Value> {
    use Intrinsic as I;
    match id {
        I::BufferNew => {
            let size = count(ctx, &arg(args, 0))?;
            let limit = if ctx.rules().has(Rules::RESIZABLE_BUFFERS) {
                opt(args, 1).map(|v| count(ctx, v)).transpose()?
            } else { None };
            if limit.is_some_and(|n| n < size || n > isize::MAX as usize || n as u64 > 9_007_199_254_740_991) {
                return ctx.raise(abi::BOUNDS);
            }
            typed_ops::new_buffer(ctx, size, limit)
        }
        I::BufferFromText => {
            let Some(t) = ctx.text_of(&arg(args, 0)) else { return ctx.raise(TYPE) };
            let mut bytes = Vec::new();
            reserve(ctx, &mut bytes, t.bytes().len())?;
            bytes.extend_from_slice(t.bytes());
            ctx.object(Object::Bytes(bytes.into()))
        }
        I::BufferLength => with(ctx, &arg(args, 0), |b| b.len()).map(|n| int_out(ctx, n as i64)),
        I::BufferToText => {
            let (offset, size) = span_args(ctx, args, 1, 2, &arg(args, 0))?;
            let piece = with(ctx, &arg(args, 0), |b| b[offset..offset + size].to_vec())?;
            ctx.new_bytes(&piece)
        }
        I::BufferCopy => {
            let target = arg(args, 0);
            let at = offset(ctx, &arg(args, 1))?;
            let source = arg(args, 2);
            let from = opt_int(ctx, args, 3)?.unwrap_or(0);
            let from = usize::try_from(from).or_else(|_| ctx.detail(abi::BOUNDS, "buffer access out of bounds"))?;
            let size = match opt_int(ctx, args, 4)? {
                Some(n) => usize::try_from(n).or_else(|_| ctx.detail(abi::BOUNDS, "buffer access out of bounds"))?,
                None => with(ctx, &source, |b| b.len())?.saturating_sub(from),
            };
            let piece = with(ctx, &source, |b| from.checked_add(size).and_then(|end| b.get(from..end)).map(<[u8]>::to_vec))?;
            let Some(piece) = piece else { return ctx.detail(abi::BOUNDS, "buffer access out of bounds") };
            within(ctx, &target, |b| match at.checked_add(size).and_then(|end| b.get_mut(at..end)) {
                Some(dest) => { dest.copy_from_slice(&piece); true }
                None => false,
            })?;
            Ok(Value::NIL)
        }
        I::BufferFill => {
            let buffer = arg(args, 0);
            let at = offset(ctx, &arg(args, 1))?;
            let byte = ctx.to_int(&arg(args, 2))? as u8;
            let size = match opt_int(ctx, args, 3)? {
                Some(n) => usize::try_from(n).or_else(|_| ctx.detail(abi::BOUNDS, "buffer access out of bounds"))?,
                None => with(ctx, &buffer, |b| b.len())?.saturating_sub(at),
            };
            within(ctx, &buffer, |b| match at.checked_add(size).and_then(|end| b.get_mut(at..end)) {
                Some(dest) => { dest.fill(byte); true }
                None => false,
            })?;
            Ok(Value::NIL)
        }
        I::BufferWriteText => {
            let buffer = arg(args, 0);
            let at = offset(ctx, &arg(args, 1))?;
            let Some(t) = ctx.text_of(&arg(args, 2)) else { return ctx.raise(TYPE) };
            let all = t.bytes();
            let size = match opt_int(ctx, args, 3)? {
                Some(n) => usize::try_from(n).or_else(|_| ctx.detail(abi::BOUNDS, "buffer access out of bounds"))?.min(all.len()),
                None => all.len(),
            };
            let piece = all[..size].to_vec();
            within(ctx, &buffer, |b| match at.checked_add(size).and_then(|end| b.get_mut(at..end)) {
                Some(dest) => { dest.copy_from_slice(&piece); true }
                None => false,
            })?;
            Ok(Value::NIL)
        }
        I::BufferReadBits => {
            let (first, width) = (offset(ctx, &arg(args, 1))?, count(ctx, &arg(args, 2))?);
            if width > 32 { return ctx.detail(abi::BOUNDS, "buffer access out of bounds"); }
            let bits = with(ctx, &arg(args, 0), |b| {
                if first.checked_add(width).is_none_or(|end| end > b.len() * 8) { return None; }
                Some((0..width).fold(0u64, |n, i| {
                    let at = first + i;
                    n | u64::from((b[at / 8] >> (at % 8)) & 1) << i
                }))
            })?;
            match bits {
                Some(n) => Ok(int_out(ctx, n as i64)),
                None => ctx.detail(abi::BOUNDS, "buffer access out of bounds"),
            }
        }
        I::BufferWriteBits => {
            let buffer = arg(args, 0);
            let (first, width) = (offset(ctx, &arg(args, 1))?, count(ctx, &arg(args, 2))?);
            if width > 32 { return ctx.detail(abi::BOUNDS, "buffer access out of bounds"); }
            let value = integer(ctx, &arg(args, 3))? as u64;
            within(ctx, &buffer, |b| {
                if first.checked_add(width).is_none_or(|end| end > b.len() * 8) { return false; }
                for i in 0..width {
                    let at = first + i;
                    let bit = ((value >> i) & 1) as u8;
                    b[at / 8] = b[at / 8] & !(1 << (at % 8)) | bit << (at % 8);
                }
                true
            })?;
            Ok(Value::NIL)
        }
        _ => typed(ctx, id, args),
    }
}

/// The element of a typed access: its size in bytes, whether it is signed, whether a float.
fn shape(id: Intrinsic) -> Option<(usize, bool, bool, bool)> {
    use Intrinsic as I;
    Some(match id {
        I::BufferReadI8 => (1, true, false, false),
        I::BufferReadU8 => (1, false, false, false),
        I::BufferReadI16 => (2, true, false, false),
        I::BufferReadU16 => (2, false, false, false),
        I::BufferReadI32 => (4, true, false, false),
        I::BufferReadU32 => (4, false, false, false),
        I::BufferReadF32 => (4, true, true, false),
        I::BufferReadF64 => (8, true, true, false),
        I::BufferWriteI8 => (1, true, false, true),
        I::BufferWriteU8 => (1, false, false, true),
        I::BufferWriteI16 => (2, true, false, true),
        I::BufferWriteU16 => (2, false, false, true),
        I::BufferWriteI32 => (4, true, false, true),
        I::BufferWriteU32 => (4, false, false, true),
        I::BufferWriteF32 => (4, true, true, true),
        I::BufferWriteF64 => (8, true, true, true),
        _ => return None,
    })
}

fn typed(ctx: &Context, id: Intrinsic, args: &[Value]) -> Res<Value> {
    let Some((size, signed, float, write)) = shape(id) else { return ctx.raise(UNSUPPORTED) };
    let buffer = arg(args, 0);
    let at = offset(ctx, &arg(args, 1))?;
    if write {
        let n = ctx.to_num(&arg(args, 2))?;
        let bytes: [u8; 8] = if float {
            if size == 4 { let mut b = [0; 8]; b[..4].copy_from_slice(&(n as f32).to_le_bytes()); b } else { n.to_le_bytes() }
        } else {
            (if n.is_nan() { 0 } else { n as i64 }).to_le_bytes()
        };
        within(ctx, &buffer, |b| match at.checked_add(size).and_then(|end| b.get_mut(at..end)) {
            Some(dest) => { dest.copy_from_slice(&bytes[..size]); true }
            None => false,
        })?;
        return Ok(Value::NIL);
    }
    let raw = with(ctx, &buffer, |b| {
        let slice = at.checked_add(size).and_then(|end| b.get(at..end))?;
        let mut word = [0u8; 8];
        word[..size].copy_from_slice(slice);
        Some(word)
    })?;
    let Some(word) = raw else { return ctx.detail(abi::BOUNDS, "buffer access out of bounds") };
    let number = if float {
        if size == 4 { f64::from(f32::from_le_bytes([word[0], word[1], word[2], word[3]])) } else { f64::from_le_bytes(word) }
    } else {
        let unsigned = u64::from_le_bytes(word);
        let shift = 64 - 8 * size as u32;
        (if signed { (((unsigned << shift) as i64) >> shift) as f64 } else { unsigned as f64 })
    };
    Ok(Value::num(number))
}

fn integer(ctx: &Context, v: &Value) -> Res<i64> {
    let n = ctx.to_num(v)?;
    Ok(if n.is_nan() { 0 } else { n as i64 })
}

fn count(ctx: &Context, v: &Value) -> Res<usize> {
    usize::try_from(integer(ctx, v)?).or_else(|_| ctx.detail(abi::BOUNDS, "buffer access out of bounds"))
}

fn offset(ctx: &Context, v: &Value) -> Res<usize> {
    count(ctx, v)
}

fn span_args(ctx: &Context, args: &[Value], first: usize, last: usize, buffer: &Value) -> Res<(usize, usize)> {
    let start = match opt(args, first) { Some(v) => count(ctx, v)?, None => 0 };
    let length = with(ctx, buffer, |b| b.len())?;
    let size = match opt(args, last) { Some(v) => count(ctx, v)?, None => length.saturating_sub(start) };
    if start.checked_add(size).is_none_or(|end| end > length) { return ctx.detail(abi::BOUNDS, "buffer access out of bounds"); }
    Ok((start, size))
}

fn with<T>(ctx: &Context, v: &Value, f: impl FnOnce(&[u8]) -> T) -> Res<T> {
    let found = v.payload().and_then(|p| match &p.try_borrow().ok()?.kind {
        Kind::Dynamic(Object::Frozen(b)) => Some(f(b)),
        kind => kind.bytes().map(|b| f(b)),
    });
    match found {
        Some(t) => Ok(t),
        None => ctx.raise(TYPE),
    }
}

/// Mutate the bytes. The closure answers whether the range was in bounds.
fn within(ctx: &Context, v: &Value, f: impl FnOnce(&mut [u8]) -> bool) -> Res<()> {
    let ok = v.payload().and_then(|p| p.try_borrow_mut().ok()?.kind.bytes_mut().map(|b| f(b)));
    match ok {
        Some(true) => Ok(()),
        Some(false) => ctx.detail(abi::BOUNDS, "buffer access out of bounds"),
        None => ctx.raise(TYPE),
    }
}
