use core::cmp::Ordering;
use super::super::table::Views;
use super::super::typed::{elem_kind, Info, ORDER};
use super::*;
use lumen_common::buffer::{struct_code, ByteOrder, ElemKind, StructMode};
use lumen_common::codec;

#[cfg_attr(not(feature = "aot-specialize"), inline(never))]
#[cfg_attr(feature = "aot-specialize", inline(always))]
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
        I::TypedByteOffset => {
            let info = view(ctx, &arg(args, 0))?;
            let invalid = ctx.rules().has(Rules::RESIZABLE_BUFFERS) && ctx.typed_span(&info).is_none();
            Ok(int_out(ctx, if invalid { 0 } else { info.offset as i64 }))
        }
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
        I::BufferResizable | I::BufferMaxLength => {
            let Some((bytes, limit)) = ctx.buffer_size(&arg(args, 0)) else { return ctx.raise(TYPE) };
            Ok(if id == I::BufferResizable { Value::bool(limit.is_some()) } else { int_out(ctx, limit.unwrap_or(bytes) as i64) })
        }
        I::BufferResize => resize(ctx, args),
        I::BufferTransfer => transfer(ctx, args),
        I::TypedConstructs => {
            let made = Views { kind: ctx.to_int(&arg(args, 1))?, flags: opt_int(ctx, args, 3)?.unwrap_or(0) as u32, proto: arg(args, 2) };
            if elem_kind(made.kind).is_none() { return ctx.raise(UNSUPPORTED); }
            let old = arg(args, 0).change_function(|f| f.views.replace(made));
            if old.is_none() { return ctx.raise(TYPE); }
            Ok(arg(args, 0))
        }
        I::BufferEncode => encode(ctx, args),
        I::BufferDecode => decode(ctx, args),
        _ => ctx.raise(UNSUPPORTED),
    }
}

/// Run a list algorithm on a view's elements. None when the receiver is not a view.
#[cfg_attr(feature = "aot-specialize", inline(always))]
pub(super) fn via_list(ctx: &Context, id: Intrinsic, args: &[Value]) -> Option<Res<Value>> {
    if !((160..=223).contains(&(id as u32)) || id == Intrinsic::TextJoin) { return None; }
    // The shared callback loop must receive the original view. A list
    // copy would hide writes through an alias and change the third argument.
    if ctx.rules().has(Rules::LIVE_CALLBACK_ITEMS) && lists::callback(id) { return None; }
    if ctx.rules().has(Rules::ARRAY_LIKE_INPUTS) && id == Intrinsic::ListFrom { return None; }
    let info = ctx.typed_info(args.first()?)?;
    Some(on_elements(ctx, id, args, info))
}

fn on_elements(ctx: &Context, id: Intrinsic, args: &[Value], info: Info) -> Res<Value> {
    use Intrinsic as I;
    let elements = ctx.typed_values(&info)?;
    let info = Info { flags: info.flags & !abi::TYPED_TRACKING, ..info };
    if matches!(id, I::ListSort | I::ListSorted) && opt(args, 1).is_none() {
        let mut sorted = elements;
        sorted.sort_by(|a, b| order(ctx, a, b));
        if id == I::ListSorted { return build(ctx, &info, sorted); }
        return store_all(ctx, &info, &sorted, arg(args, 0));
    }
    let list = ctx.new_list(abi::LIST, elements)?;
    let mut forwarded = cloned(ctx, args)?;
    forwarded[0] = list.clone();
    let result = ctx.dispatch(id, forwarded)?;
    match id {
        I::ListSort | I::ListReverse => store_all(ctx, &info, &snapshot(ctx, &list)?, arg(args, 0)),
        I::ListMap | I::ListFilter | I::ListReversed | I::ListSorted | I::ListWith => build(ctx, &info, snapshot(ctx, &result)?),
        _ => Ok(result),
    }
}

/// Store `values` from element `at` on. Converting one can run code.
fn write_values(ctx: &Context, info: &Info, at: usize, values: &[Value]) -> Res<()> {
    if values.iter().all(|v| v.tag() == abi::NUM) && at + values.len() <= ctx.typed_count(info) {
        let mut nums = Vec::new();
        reserve(ctx, &mut nums, values.len())?;
        nums.extend(values.iter().filter_map(Value::as_num));
        if ctx.typed_numbers(&nums, info, at)? { return Ok(()); }
    }
    for (i, v) in values.iter().enumerate() { ctx.typed_write(info, at + i, v)?; }
    Ok(())
}

fn store_all(ctx: &Context, info: &Info, values: &[Value], result: Value) -> Res<Value> {
    write_values(ctx, info, 0, values)?;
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

/// Backing vectors are external to the slab. Limit the number of elements
/// just as for a byte buffer, independent of the width of each element.
/// The byte length still has to fit both the allocator and the index ABI.
fn allocation_bytes(limit: usize, count: usize, width: usize) -> Option<usize> {
    if count > limit { return None; }
    count.checked_mul(width).filter(|&n| n <= isize::MAX as usize && n <= u32::MAX as usize)
}

pub(super) fn zeroed(ctx: &Context, count: usize, width: usize) -> Res<Vec<u8>> {
    let Some(bytes) = allocation_bytes(ctx.limits.1, count, width) else { return ctx.oversized("array buffer length") };
    if bytes == 0 { return Ok(Vec::new()); }
    let Ok(layout) = core::alloc::Layout::array::<u8>(bytes) else { return ctx.oversized("array buffer length") };
    // Memory that is new to the process is zero already, so a large buffer costs nothing until it is used.
    // SAFETY: the layout has a size, and is that of a vector of this capacity, all of it initialized.
    let out = unsafe {
        let data = alloc::alloc::alloc_zeroed(layout);
        if data.is_null() { return ctx.oversized("array buffer length"); }
        Vec::from_raw_parts(data, bytes, bytes)
    };
    Ok(out)
}

pub(super) fn new_buffer(ctx: &Context, size: usize, maximum: Option<usize>) -> Res<Value> {
    let bytes = zeroed(ctx, size, 1)?;
    ctx.object(Object::buffer(bytes, maximum))
}

pub(super) fn storage(ctx: &Context, count: usize, kind: ElemKind) -> Res<Value> {
    let bytes = zeroed(ctx, count, kind.size())?;
    ctx.object(Object::Bytes(bytes.into()))
}

fn bytes_of(ctx: &Context, buffer: &Value, from: usize, to: usize) -> Res<Vec<u8>> {
    let piece = ctx.with_frozen(buffer, |b| b.get(from..to).map(<[u8]>::to_vec)).flatten();
    match piece {
        Some(piece) => Ok(piece),
        None => ctx.raise(abi::BOUNDS),
    }
}

/// A new view of the kind, flags and prototype of `like` over a new buffer holding `values`.
pub(super) fn blank(ctx: &Context, like: &Info, len: usize) -> Res<Info> {
    Ok(Info {
        buffer: storage(ctx, len, like.kind)?, offset: 0, len, kind: like.kind,
        flags: like.flags, proto: like.proto.clone(),
    })
}

pub(super) fn build(ctx: &Context, like: &Info, values: Vec<Value>) -> Res<Value> {
    let info = blank(ctx, like, values.len())?;
    write_values(ctx, &info, 0, &values)?;
    ctx.typed_make(info)
}

fn elements_of(ctx: &Context, v: &Value) -> Res<Vec<Value>> {
    match ctx.typed_info(v) {
        Some(info) => ctx.typed_values(&info),
        None if v.is_nil() => Ok(Vec::new()),
        None => snapshot(ctx, v),
    }
}

/// The position argument `i`, any value where each of them stands for a number.
fn place(ctx: &Context, args: &[Value], i: usize) -> Res<Option<i64>> {
    match opt(args, i) {
        Some(v) if v.table_kind().is_some() && ctx.rules().has(Rules::COERCES_TO_NUMBER) => Ok(Some(ctx.to_num(v)? as i64)),
        _ => opt_int(ctx, args, i),
    }
}

#[cold]
fn oversized_view<T>(ctx: &Context, length: &Value) -> Res<T> {
    ctx.oversized(&alloc::format!("typed array length: {}", ctx.display_plain(length, false)?))
}

/// How many elements a new view gets for something that is no object.
fn view_length(ctx: &Context, v: &Value) -> Res<usize> {
    if matches!(kind_of(ctx, v), abi::ON_SYMBOL | abi::ON_BIGINT) {
        return ctx.raise_with(TYPE, abi::MSG_NUMBER_REQUIRED, vec![ctx.kind_name(v)]);
    }
    // The cast truncates, saturates and turns NaN into zero.
    match usize::try_from(ctx.to_num(v)? as i64) {
        Ok(n) => Ok(n),
        Err(_) if ctx.rules().has(Rules::IMPOSSIBLE_SIZES_THROW) => oversized_view(ctx, v),
        Err(_) => ctx.raise(abi::BOUNDS),
    }
}

fn construct(ctx: &Context, args: &[Value]) -> Res<Value> {
    let kind = kind_arg(ctx, &arg(args, 0))?;
    let flags = opt_int(ctx, args, 5)?.unwrap_or(0) as u32;
    make(ctx, kind, flags, arg(args, 4), args.get(1..args.len().min(4)).unwrap_or_default())
}

/// What a construction with `args` of a function that makes `views` gives.
pub(in crate::managed::dynamic) fn make_views(ctx: &Context, views: Views, args: &[Value]) -> Res<Value> {
    let Some(kind) = elem_kind(views.kind) else { return ctx.raise(UNSUPPORTED) };
    make(ctx, kind, views.flags, views.proto, args)
}

/// The view that `args` ask for: a source, an offset and a length.
fn make(ctx: &Context, kind: ElemKind, flags: u32, proto: Value, args: &[Value]) -> Res<Value> {
    let source = arg(args, 0);
    let size = kind.size();
    let shell = Info { buffer: Value::NIL, offset: 0, len: 0, kind, flags, proto };
    let converts = ctx.rules().has(Rules::ARRAY_LIKE_INPUTS) && !source.is_nil();
    if source.as_num().is_some() || converts && is_primitive(ctx, &source) {
        let n = if converts { view_length(ctx, &source)? } else { count(ctx, ctx.to_int(&source)?)? };
        if allocation_bytes(ctx.limits.1, n, size).is_none() { return oversized_view(ctx, &source); }
        return ctx.typed_make(Info { buffer: storage(ctx, n, kind)?, len: n, ..shell });
    }
    if let Some((total, maximum)) = ctx.buffer_size(&source) {
        let offset = count(ctx, opt_int(ctx, args, 1)?.unwrap_or(0))?;
        if offset > total { return ctx.raise(abi::BOUNDS); }
        if offset % size != 0 { return ctx.detail(abi::DOMAIN, "start offset must be a multiple of the element size"); }
        let length = opt_int(ctx, args, 2)?;
        let mut flags = flags;
        if maximum.is_some() && length.is_none() && ctx.rules().has(Rules::RESIZABLE_BUFFERS) {
            flags |= abi::TYPED_TRACKING;
        }
        let len = match length {
            Some(n) => {
                let n = count(ctx, n)?;
                if n.checked_mul(size).and_then(|b| b.checked_add(offset)).is_none_or(|end| end > total) { return ctx.raise(abi::BOUNDS); }
                n
            }
            None if flags & abi::TYPED_TRACKING != 0 => 0,
            None if (total - offset) % size != 0 => return ctx.detail(abi::DOMAIN, "byte length must be a multiple of the element size"),
            None => (total - offset) / size,
        };
        return ctx.typed_make(Info { buffer: source, offset, len, flags, ..shell });
    }
    if let Some(len) = lists::indexed_length(ctx, &source, true)? {
        let result = blank(ctx, &shell, len)?;
        if !write_numbers(ctx, &result, 0, &source, len)? {
            write_indexed(ctx, &result, 0, &source, len, &lists::Mapper::new(ctx, None, None)?)?;
        }
        return ctx.typed_make(result);
    }
    // A view is copied directly. Other iterable sources supply the elements through their iterator.
    let items = if converts && ctx.typed_info(&source).is_none() { iterated(ctx, &source)? } else { elements_of(ctx, &source)? };
    build(ctx, &shell, items)
}

/// Store the `len` elements of `source` in `out` at once, when they are numbers that no code can answer for:
/// those of another view, or of a list that holds nothing else. False otherwise.
fn write_numbers(ctx: &Context, out: &Info, start: usize, source: &Value, len: usize) -> Res<bool> {
    if let Some(from) = ctx.typed_info(source) {
        return if ctx.typed_count(&from) == len { ctx.typed_convert(&from, out, start, len) } else { Ok(false) };
    }
    let mut nums = Vec::new();
    reserve(ctx, &mut nums, len)?;
    let plain = source.read_table(|t| t.kind == abi::LIST && t.items.len() == len && t.items.iter().all(|v| {
        nums.extend(v.as_num().filter(|_| v.tag() == abi::NUM));
        v.tag() == abi::NUM
    }));
    if plain != Some(true) { return Ok(false); }
    ctx.typed_numbers(&nums, out, start)
}

/// Fetch, optionally map and convert before the next property read.
/// Keep no reference to the backing bytes across guest code.
fn write_indexed(
    ctx: &Context, out: &Info, start: usize, source: &Value, len: usize, mapper: &lists::Mapper<'_>,
) -> Res<()> {
    for i in 0..len {
        let item = ctx.get(source, &index_out(ctx, i))?;
        let value = mapper.apply(ctx, item, i)?;
        ctx.typed_write(out, start + i, &value)?;
    }
    Ok(())
}

fn from(ctx: &Context, args: &[Value]) -> Res<Value> {
    let kind = kind_arg(ctx, &arg(args, 0))?;
    let flags = opt_int(ctx, args, 4)?.unwrap_or(0) as u32;
    let shell = Info { buffer: Value::NIL, offset: 0, len: 0, kind, flags, proto: arg(args, 3) };
    let source = arg(args, 1);
    if ctx.rules().has(Rules::ARRAY_LIKE_INPUTS) {
        if source.is_empty() { return ctx.raise_with(TYPE, abi::MSG_NO_OBJECT, Vec::new()); }
        let mapper = lists::Mapper::new(ctx, opt(args, 2), args.get(5))?;
        if is_atom(ctx, &source) { return ctx.typed_make(blank(ctx, &shell, 0)?); }
        if let Some(len) = lists::indexed_length(ctx, &source, true)? {
            let result = blank(ctx, &shell, len)?;
            write_indexed(ctx, &result, 0, &source, len, &mapper)?;
            return ctx.typed_make(result);
        }
        // Typed constructors consume an iterable completely before
        // applying the mapper. Conversions themselves are immediate.
        let items = ctx.collect(&source)?;
        let result = blank(ctx, &shell, items.len())?;
        for (i, item) in items.into_iter().enumerate() {
            let value = mapper.apply(ctx, item, i)?;
            ctx.typed_write(&result, i, &value)?;
        }
        return ctx.typed_make(result);
    }
    let mut items = elements_of(ctx, &source)?;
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
    let (from, to) = span(ctx, ctx.typed_count(&info), place(ctx, args, 1)?, place(ctx, args, 2)?);
    let flags = info.flags & !abi::TYPED_TRACKING;
    if copy {
        let bytes = bytes_of(ctx, &info.buffer, info.offset + from * size, info.offset + to * size)?;
        let buffer = ctx.object(Object::Bytes(bytes.into()))?;
        return ctx.typed_make(Info { buffer, offset: 0, len: to - from, flags, ..info });
    }
    // An open-ended subarray of a tracking view keeps tracking its source.
    let flags = if opt(args, 2).is_none() && ctx.rules().has(Rules::RESIZABLE_BUFFERS) { info.flags } else { flags };
    ctx.typed_make(Info { offset: info.offset + from * size, len: to - from, flags, ..info })
}

/// The views have the same element representation and current bounds.
/// Copy the original bytes, preserving NaN payloads and signed zeros.
/// Two views into one buffer require memmove, even when their offsets
/// and lengths differ. Never hold a byte borrow across conversion.
fn copy_range(ctx: &Context, src: &Info, from: usize, dst: &Info, at: usize, count: usize) -> Res<()> {
    if count == 0 { return Ok(()); }
    let size = src.size();
    let start = src.offset + from * size;
    let end = start + count * size;
    let target = dst.offset + at * size;
    let done = if src.buffer.same(&dst.buffer) {
        let base = start.min(target);
        let len = end.max(target + count * size) - base;
        ctx.buffer_patch(&dst.buffer, base, len, |b| {
            b.copy_within(start - base..end - base, target - base);
        })?
    } else {
        let mut copied = false;
        ctx.buffer_patch(&dst.buffer, target, count * size, |out| {
            let _ = ctx.with_frozen(&src.buffer, |bytes| {
                if let Some(data) = bytes.get(start..end) {
                    out.copy_from_slice(data);
                    copied = true;
                }
            });
        })? && copied
    };
    if done { Ok(()) } else { ctx.raise(abi::BOUNDS) }
}

fn set(ctx: &Context, args: &[Value]) -> Res<Value> {
    let info = view(ctx, &arg(args, 0))?;
    let at = count(ctx, place(ctx, args, 2)?.unwrap_or(0))?;
    let source = arg(args, 1);
    if info.text_indices(ctx.rules()) {
        let whole = |s: &Info| s.kind == info.kind || !s.kind.is_64bit_int() && !info.kind.is_64bit_int();
        if let Some(src) = ctx.typed_info(&source).filter(|s| whole(s) && s.text_indices(ctx.rules())) {
            let n = ctx.typed_iterator_len(&src)?;
            let len = ctx.typed_iterator_len(&info)?;
            if at.checked_add(n).is_none_or(|end| end > len) { return ctx.raise(abi::BOUNDS); }
            if src.kind != info.kind { ctx.typed_convert(&src, &info, at, n)?; } else { copy_range(ctx, &src, 0, &info, at, n)?; }
            return Ok(Value::NIL);
        }
    }
    if let Some(len) = lists::indexed_length(ctx, &source, false)? {
        if at.checked_add(len).is_none_or(|end| end > ctx.typed_count(&info)) { return ctx.raise(abi::BOUNDS); }
        if write_numbers(ctx, &info, at, &source, len)? { return Ok(Value::NIL); }
        write_indexed(ctx, &info, at, &source, len, &lists::Mapper::new(ctx, None, None)?)?;
        return Ok(Value::NIL);
    }
    if ctx.rules().has(Rules::ARRAY_LIKE_INPUTS) && is_atom(ctx, &source) {
        return if source.is_empty() { ctx.raise_with(TYPE, abi::MSG_NO_OBJECT, Vec::new()) } else { Ok(Value::NIL) };
    }
    let values = elements_of(ctx, &source)?;
    if at.checked_add(values.len()).is_none_or(|end| end > ctx.typed_count(&info)) { return ctx.raise(abi::BOUNDS); }
    write_values(ctx, &info, at, &values)?;
    Ok(Value::NIL)
}

fn fill(ctx: &Context, args: &[Value]) -> Res<Value> {
    let info = view(ctx, &arg(args, 0))?;
    let size = info.size();
    let indexed = info.text_indices(ctx.rules());
    let initial = if indexed { ctx.typed_iterator_len(&info)? } else { ctx.typed_count(&info) };
    // The value converts before the two positions. They
    // are relative to the original length, although any of the three
    // conversions can resize the buffer before the store.
    let encode = || ctx.element_in(info.kind, info.flags, &arg(args, 1), ORDER);
    let word = if indexed { Some(encode()?) } else { None };
    let (from, to) = span(ctx, initial, place(ctx, args, 2)?, place(ctx, args, 3)?);
    let word = match word { Some(w) => w, None => encode()? };
    let current = if indexed { ctx.typed_iterator_len(&info)? } else { initial };
    let count = to.min(current).saturating_sub(from);
    if count != 0 || !indexed {
        ctx.buffer_patch(&info.buffer, info.offset + from * size, count * size,
            |bytes| lumen_common::scan::fill_pattern(bytes, &word[..size]))?;
    }
    Ok(arg(args, 0))
}

/// The order of two elements of typed lists: a zero with a sign before one without, NaN last.
fn order(ctx: &Context, a: &Value, b: &Value) -> Ordering {
    #[cfg(feature = "aot-bigint")]
    if let Some(Some(order)) = ctx.big_cmp(a, b) { return order; }
    let whole = |v: &Value| if v.tag() == abi::NUM { None } else { v.as_index() };
    match (whole(a), whole(b)) {
        (Some(x), Some(y)) => x.cmp(&y),
        _ => a.as_num().unwrap_or(f64::NAN).total_cmp(&b.as_num().unwrap_or(f64::NAN)),
    }
}

fn compare(ctx: &Context, args: &[Value]) -> Res<Value> {
    let (a, b) = (elements_of(ctx, &arg(args, 0))?, elements_of(ctx, &arg(args, 1))?);
    for (x, y) in a.iter().zip(&b) {
        let order = order(ctx, x, y);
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
    let word = ctx.element_in(kind, abi::TYPED_LENIENT, &arg(args, 4), order)?;
    if !ctx.buffer_write(&buffer, at, &word[..kind.size()])? { return ctx.raise(abi::BOUNDS); }
    Ok(Value::NIL)
}

fn buffer_slice(ctx: &Context, args: &[Value]) -> Res<Value> {
    let (buffer, _) = target(ctx, &arg(args, 0))?;
    let total = ctx.with_frozen(&buffer, <[u8]>::len).unwrap_or(0);
    let (from, to) = span(ctx, total, opt_int(ctx, args, 1)?, opt_int(ctx, args, 2)?);
    let bytes = bytes_of(ctx, &buffer, from, to)?;
    ctx.object(Object::Bytes(bytes.into()))
}

fn grow(ctx: &Context, id: Intrinsic, args: &[Value]) -> Res<Value> {
    use Intrinsic as I;
    let info = view(ctx, &arg(args, 0))?;
    if info.flags & abi::TYPED_TRACKING == 0 { return ctx.detail(TYPE, "cannot resize this view"); }
    let (size, count) = (info.size(), ctx.typed_count(&info));
    let encode = |v: &Value| ctx.element_in(info.kind, info.flags, v, ORDER);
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
    let indexed = info.text_indices(ctx.rules());
    let n = if indexed { ctx.typed_iterator_len(&info)? } else { ctx.typed_count(&info) };
    let target = span(ctx, n, Some(ctx.to_int(&arg(args, 1))?), None).0;
    let (from, to) = span(ctx, n, opt_int(ctx, args, 2)?, opt_int(ctx, args, 3)?);
    let moved = (to - from).min(n - target);
    if moved != 0 {
        let current = if indexed { ctx.typed_iterator_len(&info)? } else { ctx.typed_count(&info) };
        let moved = moved.min(current.saturating_sub(from.max(target)));
        copy_range(ctx, &info, from, &info, target, moved)?;
    } else if !indexed {
        ctx.buffer_write(&info.buffer, info.offset, &[])?;
    }
    Ok(arg(args, 0))
}

fn resize(ctx: &Context, args: &[Value]) -> Res<Value> {
    let (buffer, _) = target(ctx, &arg(args, 0))?;
    let limit = if ctx.rules().has(Rules::RESIZABLE_BUFFERS) {
        let Some((_, Some(limit))) = ctx.buffer_size(&buffer) else { return ctx.raise(TYPE) };
        Some(limit)
    } else { None };
    let len = count(ctx, ctx.to_int(&arg(args, 1))?)?;
    if limit.is_some_and(|max| len > max) { return ctx.raise(abi::BOUNDS); }
    if len > ctx.limits.1.max(ctx.frozen_len(&buffer).unwrap_or(0)) { return ctx.oversized("array buffer length"); }
    ctx.edit_bytes(&buffer, |b| {
        if len > b.len() { b.try_reserve_exact(len - b.len()).ok()?; }
        b.resize(len, 0);
        Some(())
    })?;
    Ok(Value::NIL)
}

fn transfer(ctx: &Context, args: &[Value]) -> Res<Value> {
    let (buffer, _) = target(ctx, &arg(args, 0))?;
    let len = match opt_int(ctx, args, 1)? { Some(n) => Some(count(ctx, n)?), None => None };
    if len.is_some_and(|n| n > ctx.limits.1.max(ctx.frozen_len(&buffer).unwrap_or(0))) { return ctx.oversized("array buffer length"); }
    // Reserve before detaching, so a failed growth leaves the source intact.
    let moved = ctx.edit_bytes(&buffer, |b| {
        if let Some(n) = len {
            if n > b.len() { b.try_reserve_exact(n - b.len()).ok()?; }
            b.resize(n, 0);
        }
        Some(core::mem::take(b))
    })?;
    ctx.object(Object::Bytes(moved.into()))
}

#[cfg(test)]
#[test]
fn typed_allocation_checks_elements_and_byte_addressability() {
    for width in [1, 2, 4, 8] {
        assert_eq!(allocation_bytes(32, 32, width), Some(32 * width));
        assert_eq!(allocation_bytes(32, 33, width), None);
        assert_eq!(allocation_bytes(32, 0, width), Some(0));
    }
    assert_eq!(allocation_bytes(usize::MAX, usize::MAX, 8), None);
    assert_eq!(allocation_bytes(usize::MAX, u32::MAX as usize / 4 + 1, 4), None);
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
        Some(bytes) => ctx.object(Object::Bytes(bytes.into())),
        None => ctx.detail(TYPE, "unknown encoding"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_bulk_ranges_keep_offsets_overlap_and_float_payloads() {
        use crate::managed::dynamic::image::tests::with_names;
        let rules = Rules::new(crate::aot_abi::ZERO_BASED, crate::aot_abi::UTF16, abi::NumberFormat::Shortest)
            .with(Rules::DOUBLE_NUMBERS).with(Rules::TEXT_KEYS);
        with_names(rules, &[], |ctx| {
            let buffer = ctx.object(Object::Bytes(vec![0u8; 24].into())).unwrap();
            let current = |offset, len| ctx.typed_make(Info { buffer: buffer.clone(), offset, len, kind: ElemKind::F32,
                flags: abi::TYPED_LENIENT, proto: Value::NIL }).unwrap();
            let source = current(4, 3);
            let dest = current(8, 3);
            let special = [1u8, 0, 128, 127, 0, 0, 0, 128, 3, 0, 192, 127];
            assert!(ctx.buffer_write(&buffer, 4, &special).unwrap());
            set(ctx, &[dest.clone(), source.clone()]).unwrap();
            assert_eq!(ctx.with_frozen(&buffer, |bytes| bytes[8..20] == special), Some(true));
            set(ctx, &[source.clone(), dest]).unwrap();
            assert_eq!(ctx.with_frozen(&buffer, |bytes| bytes[4..16] == special), Some(true));
            let other = ctx.object(Object::Bytes(vec![0u8; 20].into())).unwrap();
            let view = ctx.typed_make(Info { buffer: other.clone(), ..ctx.typed_info(&source).unwrap() }).unwrap();
            set(ctx, &[view.clone(), source]).unwrap();
            assert_eq!(ctx.with_frozen(&other, |bytes| bytes[4..16] == special), Some(true));
            assert!(fill(ctx, &[view.clone(), Value::num(-0.0), Value::int(1)]).unwrap().same(&view));
            let info = ctx.typed_info(&view).unwrap();
            assert_eq!(ctx.typed_read(&info, 2).unwrap().as_num().unwrap().to_bits(), (-0.0f64).to_bits());
            assert_eq!(ctx.with_frozen(&other, |bytes| bytes[..4] == [0; 4] && bytes[16..] == [0; 4]), Some(true));
            assert!(!ctx.buffer_patch(&other, usize::MAX, 1, |_| panic!()).unwrap());
        });
    }

    #[test]
    fn values_that_are_no_objects_size_a_view_and_give_it_no_elements() {
        use crate::managed::dynamic::image::tests::with_names;
        let rules = Rules::new(crate::aot_abi::ZERO_BASED, crate::aot_abi::UTF16, abi::NumberFormat::Shortest)
            .with(Rules::DOUBLE_NUMBERS).with(Rules::TEXT_KEYS).with(Rules::TEXT_TO_NUMBER).with(Rules::COERCES_TO_NUMBER)
            .with(Rules::ARRAY_LIKE_INPUTS).with(Rules::ITERABLES_ONLY).with(Rules::IMPOSSIBLE_SIZES_THROW);
        with_names(rules, &[], |ctx| {
            let made = |id: Intrinsic, v: Value| {
                let mut args = [Value::int(i64::from(abi::ELEM_U8)), v, Value::NIL, Value::NIL, Value::NIL, Value::NIL];
                args[if id == Intrinsic::TypedNew { 5 } else { 4 }] = Value::int(i64::from(abi::TYPED_LENIENT));
                call(ctx, id, &args).map(|view| ctx.typed_len(&view).unwrap())
            };
            let text = |s: &str| ctx.new_text(s).unwrap();
            for (v, n) in [(Value::NIL, 0), (Value::NULL, 0), (Value::bool(true), 1), (text("12px"), 0), (text(" 7 "), 7), (Value::num(1.5), 1)] {
                assert_eq!(made(Intrinsic::TypedNew, v), Ok(n));
            }
            for n in [-1.0, f64::INFINITY] {
                assert_eq!(made(Intrinsic::TypedNew, Value::num(n)), Err(EXCEPTION));
                assert_eq!(ctx.pending.take(), abi::DOMAIN);
            }
            for (v, n) in [(Value::bool(true), 0), (Value::num(3.0), 0), (text("12"), 2)] {
                assert_eq!(made(Intrinsic::TypedFrom, v), Ok(n));
            }
        });
    }

    #[test]
    fn constructing_a_function_that_makes_views_does_not_run_it() {
        use crate::managed::dynamic::image::tests::with_names;
        use crate::managed::dynamic::table::ExtrasBox;
        let rules = Rules::new(crate::aot_abi::ZERO_BASED, crate::aot_abi::UTF16, abi::NumberFormat::Shortest)
            .with(Rules::DOUBLE_NUMBERS).with(Rules::TEXT_KEYS).with(Rules::ARRAY_LIKE_INPUTS).with(Rules::IMPOSSIBLE_SIZES_THROW)
            .with(Rules::PROTOTYPE_FIELD).with(Rules::FIELDS_ARE_KEYS);
        with_names(rules, &[], |ctx| {
            // There is no function of this number, so running it would fail.
            let class = ctx.new_function(7, 0, ExtrasBox::default()).unwrap();
            let proto = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let kind = |code: u32| Value::int(i64::from(code));
            let lenient = Value::int(i64::from(abi::TYPED_LENIENT));
            let declare = |on: &Value, code: Value| call(ctx, Intrinsic::TypedConstructs, &[on.clone(), code, proto.clone(), lenient.clone()]);
            assert!(declare(&class, kind(abi::ELEM_F32)).unwrap().same(&class));
            assert!(class.with_function(|f| f.unbound() && f.direct_index() == Some(7)).unwrap());
            let info = |v: &Value| ctx.typed_info(v).unwrap();
            let view = ctx.construct_value(&class, vec![Value::num(5.0)]).unwrap();
            assert!(info(&view).kind == ElemKind::F32 && info(&view).len == 5 && info(&view).proto.same(&proto));
            let part = ctx.construct_value(&class, vec![info(&view).buffer, Value::num(8.0), Value::num(2.0), Value::num(9.0)]).unwrap();
            assert!((info(&part).offset, info(&part).len) == (8, 2) && info(&part).buffer.same(&info(&view).buffer));
            assert_eq!(info(&ctx.construct_value(&class, vec![]).unwrap()).len, 0);
            for (args, code) in [
                (vec![Value::num(-1.0)], abi::DOMAIN), (vec![info(&view).buffer, Value::num(2.0)], abi::DOMAIN),
                (vec![info(&view).buffer, Value::num(24.0)], abi::BOUNDS),
            ] {
                assert_eq!(ctx.construct_value(&class, args).err(), Some(EXCEPTION));
                assert_eq!(ctx.pending.take(), code);
            }
            // Another prototype, as for a class that extends it.
            let other = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            assert!(ctx.typed_inherit(&view, &other) && info(&view).proto.same(&other));
            assert!(!ctx.typed_inherit(&other, &proto));
            // What is no function, or no kind of elements, makes nothing.
            assert_eq!(declare(&proto, kind(abi::ELEM_U8)).err(), Some(EXCEPTION));
            assert_eq!(ctx.pending.take(), TYPE);
            assert!(declare(&class, Value::int(99)).is_err());
            ctx.pending.set(0);
        });
    }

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
