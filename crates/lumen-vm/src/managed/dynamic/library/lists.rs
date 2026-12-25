use super::*;
use lumen_common::sort::try_sort_by;
use lumen_common::float::Neumaier;

pub(super) fn callback(id: Intrinsic) -> bool {
    use Intrinsic as I;
    matches!(id,
        I::ListMap | I::ListFilter | I::ListReduce | I::ListReduceRight | I::ListForEach | I::ListFind
        | I::ListFindIndex | I::ListSome | I::ListEvery | I::ListFlatMap | I::ListFindLast
        | I::ListFindLastIndex)
}

#[inline(never)]
pub(super) fn call(ctx: &Context, id: Intrinsic, args: &[Value]) -> Res<Value> {
    use Intrinsic as I;
    match id {
        I::ListPush | I::ListUnshift | I::ListInsert | I::ListRemoveAt | I::ListPop | I::ListShift
        | I::ListRemoveValue | I::ListClear | I::ListFill | I::ListResize | I::ListSplice
        | I::ListExtend | I::ListReverse | I::ListSort => mutate(ctx, id, args),
        I::ListIndexOf | I::ListLastIndexOf | I::ListContains | I::ListCount | I::ListFirst
        | I::ListLast | I::ListSlice | I::ListConcat | I::ListCopy | I::ListFrom | I::ListOf
        | I::ListPack | I::ListUnpack | I::ListReversed | I::ListSorted | I::ListFlat => query(ctx, id, args),
        _ if callback(id) => higher(ctx, id, args),
        I::ListCopyWithin => {
            let list = arg(args, 0);
            let (target, from, to) = (opt_int(ctx, args, 1)?, opt_int(ctx, args, 2)?, opt_int(ctx, args, 3)?);
            on_list(ctx, &list, |items| {
                let (a, b) = span(ctx, items.len(), from, to);
                let at = span(ctx, items.len(), Some(target.unwrap_or(0)), None).0;
                let chunk: Vec<Value> = items[a..b].to_vec();
                for (k, v) in chunk.into_iter().enumerate() {
                    if let Some(slot) = items.get_mut(at + k) { *slot = v; }
                }
                Ok(())
            })?;
            Ok(list)
        }
        I::ListWith => {
            let mut items = snapshot_holes(ctx, &arg(args, 0))?;
            let n = items.len() as i64;
            let i = ctx.to_int(&arg(args, 1))?;
            let i = if i < 0 { i + n } else { i };
            let Some(slot) = usize::try_from(i).ok().and_then(|i| items.get_mut(i)) else { return ctx.raise(BOUNDS) };
            *slot = arg(args, 2);
            sequence(ctx, items)
        }
        I::ListToSpliced => {
            let items = snapshot_holes(ctx, &arg(args, 0))?;
            let (a, _) = span(ctx, items.len(), Some(opt_int(ctx, args, 1)?.unwrap_or(0)), None);
            let count = match opt_int(ctx, args, 2)? {
                Some(c) => usize::try_from(c).unwrap_or(0).min(items.len() - a),
                None if args.len() == 2 => items.len() - a,
                None => 0,
            };
            let mut out = Vec::new();
            reserve(ctx, &mut out, items.len() + args.len())?;
            out.extend(items[..a].iter().cloned());
            out.extend(args.iter().skip(3).cloned());
            out.extend(items[a + count..].iter().cloned());
            sequence(ctx, out)
        }
        I::ListAt => {
            let items = snapshot(ctx, &arg(args, 0))?;
            let n = items.len() as i64;
            let i = ctx.to_int(&arg(args, 1))?;
            let i = if i < 0 { i + n } else { i };
            Ok(usize::try_from(i).ok().and_then(|i| items.get(i)).cloned().map_or(Value::NIL, |v| {
                if v.tag() == abi::HOLE { Value::NIL } else { v }
            }))
        }
        I::ListKeys | I::ListEntries => {
            let list = arg(args, 0);
            // A program that steps through a list sees what happens to it meanwhile.
            if ctx.rules().has(Rules::ITERATOR_RECORDS) && list.table_kind() == Some(abi::LIST) {
                return new_cursor(ctx, super::super::table::Cursor::Indexed { source: list, next: 0, pairs: id == I::ListEntries });
            }
            let items = snapshot(ctx, &list)?;
            let mut out = Vec::new();
            reserve(ctx, &mut out, items.len())?;
            for (i, v) in items.into_iter().enumerate() {
                let index = index_out(ctx, i);
                out.push(if id == I::ListKeys { index } else { sequence(ctx, vec![index, v])? });
            }
            if ctx.rules().has(Rules::ITERATOR_RECORDS) { return new_cursor(ctx, super::super::table::Cursor::reversed(out)); }
            sequence(ctx, out)
        }
        I::ListMove => move_range(ctx, args),
        I::ListCreate => create(ctx, args),
        I::ListConstruct => match args {
            [n] if n.as_num().is_some() => {
                let count = n.as_index().filter(|&c| c >= 0);
                if ctx.rules().has(Rules::IMPOSSIBLE_SIZES_THROW) && count.is_none_or(|c| c > i64::from(u32::MAX)) { return ctx.oversized("array length"); }
                let Some(count) = count else { return ctx.raise(BOUNDS) };
                let mut items = Vec::new();
                if items.try_reserve(count as usize).is_err() { return ctx.oversized("array length"); }
                items.extend((0..count).map(|_| Value::HOLE));
                sequence(ctx, items)
            }
            _ => sequence(ctx, cloned(ctx, args)?),
        },
        I::ListSum => sum(ctx, &snapshot(ctx, &arg(args, 0))?, args.get(1)),
        I::ListAverage => average(ctx, args),
        _ => ctx.raise(UNSUPPORTED),
    }
}

#[inline(never)]
fn mutate(ctx: &Context, id: Intrinsic, args: &[Value]) -> Res<Value> {
    use Intrinsic as I;
    let list = arg(args, 0);
    let rest = args.get(1..).unwrap_or(&[]);
    if is_keyed(ctx, &list) && !is_frozen(&list) {
        match id {
            I::ListPush => {
                let n = border(ctx, &list)?;
                for (k, v) in rest.iter().enumerate() {
                    ctx.raw_set(&list, Value::int((n + k + 1) as i64), v.clone())?;
                }
                return Ok(int_out(ctx, (n + rest.len()) as i64));
            }
            I::ListInsert if args.len() == 2 => {
                let n = border(ctx, &list)?;
                ctx.raw_set(&list, Value::int((n + 1) as i64), args[1].clone())?;
                return give(ctx, Vec::new());
            }
            I::ListPop | I::ListRemoveAt if opt(args, 1).is_none() => {
                let n = border(ctx, &list)?;
                if n == 0 { return missing(ctx, None); }
                let key = Value::int(n as i64);
                let last = ctx.raw_get(&list, &key)?;
                ctx.remove(&list, &key)?;
                return missing(ctx, last);
            }
            _ => {}
        }
    }
    match id {
        I::ListPush => {
            let n = on_list(ctx, &list, |items| {
                reserve(ctx, items, rest.len())?;
                items.extend(rest.iter().cloned());
                Ok(items.len())
            })?;
            Ok(int_out(ctx, n as i64))
        }
        I::ListUnshift => {
            let n = on_list(ctx, &list, |items| {
                insert_all(ctx, items, 0, rest)?;
                Ok(items.len())
            })?;
            Ok(int_out(ctx, n as i64))
        }
        I::ListInsert => {
            let (index, values) = if args.len() == 2 {
                (None, &args[1..])
            } else {
                (Some(int_arg(ctx, args, 1)?), args.get(2..).unwrap_or(&[]))
            };
            on_list(ctx, &list, |items| {
                let at = index.map_or(items.len(), |i| gap(ctx, items.len(), i));
                insert_all(ctx, items, at, values)
            })?;
            give(ctx, Vec::new())
        }
        I::ListPop => {
            let at = opt_int(ctx, args, 1)?;
            let removed = on_list(ctx, &list, |items| {
                let pos = match at {
                    None => items.len().checked_sub(1),
                    Some(i) => position(ctx, i, items.len()),
                };
                Ok(pos.map(|p| items.remove(p)))
            })?;
            missing(ctx, removed)
        }
        I::ListShift => {
            let removed = on_list(ctx, &list, |items| Ok((!items.is_empty()).then(|| items.remove(0))))?;
            missing(ctx, removed)
        }
        I::ListRemoveAt => {
            let index = opt_int(ctx, args, 1)?;
            let removed = on_list(ctx, &list, |items| {
                let pos = match index {
                    None => items.len().checked_sub(1),
                    Some(i) => position(ctx, i, items.len()),
                };
                Ok(pos.map(|p| items.remove(p)))
            })?;
            missing(ctx, removed)
        }
        I::ListRemoveValue => {
            let found = find(ctx, &snapshot(ctx, &list)?, &arg(args, 1), 0)?;
            let Some(at) = found else {
                if ctx.rules().has(Rules::MISSING_THROWS) { return ctx.raise(abi::DOMAIN); }
                return Ok(Value::bool(false));
            };
            let removed = on_list(ctx, &list, |items| Ok((at < items.len()).then(|| items.remove(at))))?;
            Ok(Value::bool(removed.is_some()))
        }
        I::ListClear => {
            let old = on_list(ctx, &list, |items| Ok(core::mem::take(items)))?;
            drop(old);
            Ok(list)
        }
        I::ListFill => {
            let value = arg(args, 1);
            let (from, to) = (opt_int(ctx, args, 2)?, opt_int(ctx, args, 3)?);
            let old = on_list(ctx, &list, |items| {
                let (a, b) = span(ctx, items.len(), from, to);
                let mut old = Vec::new();
                reserve(ctx, &mut old, b - a)?;
                for slot in &mut items[a..b] { old.push(core::mem::replace(slot, value.clone())); }
                Ok(old)
            })?;
            drop(old);
            Ok(list)
        }
        I::ListResize => {
            let n = int_arg(ctx, args, 1)?.max(0) as usize;
            let fill = arg(args, 2);
            let old = on_list(ctx, &list, |items| {
                let mut old = Vec::new();
                if n < items.len() {
                    reserve(ctx, &mut old, items.len() - n)?;
                    old.extend(items.drain(n..));
                } else {
                    reserve(ctx, items, n - items.len())?;
                    let more = n - items.len();
                    items.extend((0..more).map(|_| fill.clone()));
                }
                Ok(old)
            })?;
            drop(old);
            Ok(list)
        }
        I::ListSplice => {
            let from = opt_int(ctx, args, 1)?;
            let delete = match opt_int(ctx, args, 2)? {
                None if args.len() != 2 && ctx.rules().has(Rules::CONVERTS_ARGUMENTS) => Some(0),
                given => given,
            };
            let values = args.get(3..).unwrap_or(&[]);
            let removed = on_list(ctx, &list, |items| {
                let (start, end) = span(ctx, items.len(), from, None);
                let stop = match delete {
                    Some(d) => start.saturating_add(d.max(0) as usize).min(end),
                    None => end,
                };
                let mut removed = Vec::new();
                reserve(ctx, &mut removed, stop - start)?;
                reserve(ctx, items, values.len())?;
                removed.extend(items.splice(start..stop, values.iter().cloned()));
                Ok(removed)
            })?;
            sequence(ctx, removed)
        }
        I::ListExtend => {
            let more = snapshot(ctx, &arg(args, 1))?;
            on_list(ctx, &list, |items| {
                reserve(ctx, items, more.len())?;
                items.extend(more);
                Ok(())
            })?;
            Ok(list)
        }
        I::ListReverse => {
            on_list(ctx, &list, |items| Ok(items.reverse()))?;
            Ok(list)
        }
        I::ListSort => {
            if list.table_kind().is_none() { return ctx.bad_argument(1, "table", args.first()); }
            if let Some(c) = opt(args, 1) {
                if !ctx.is_callable(c) { return ctx.bad_argument(2, "function", Some(c)); }
            }
            let sorted = sorted_values(ctx, snapshot(ctx, &list)?, args.get(1), args.get(2), args.get(3))?;
            let old = on_list(ctx, &list, |items| Ok(core::mem::replace(items, sorted)))?;
            drop(old);
            Ok(list)
        }
        _ => ctx.raise(UNSUPPORTED),
    }
}

fn insert_all(ctx: &Context, items: &mut Vec<Value>, at: usize, values: &[Value]) -> Res<()> {
    reserve(ctx, items, values.len())?;
    items.splice(at..at, values.iter().cloned());
    Ok(())
}

/// A removed element, or the language's answer to an absent one.
fn missing(ctx: &Context, removed: Option<Value>) -> Res<Value> {
    match removed {
        Some(v) => Ok(unhole(v)),
        None if ctx.rules().has(Rules::MISSING_THROWS) => ctx.raise(BOUNDS),
        None => Ok(Value::NIL),
    }
}

fn find(ctx: &Context, items: &[Value], needle: &Value, from: usize) -> Res<Option<usize>> {
    for (i, v) in items.iter().enumerate().skip(from) {
        if same(ctx, v, needle)? { return Ok(Some(i)); }
    }
    Ok(None)
}

/// The result of a search that found nothing.
fn not_found(ctx: &Context) -> Res<Value> {
    let rules = ctx.rules();
    if rules.has(Rules::MISSING_THROWS) && !rules.has(Rules::SEARCH_MISS_IS_ABSENT) { ctx.raise(abi::DOMAIN) }
    else if rules.index() == crate::aot_abi::ONE_BASED { Ok(Value::NIL) }
    else { Ok(int_out(ctx, -1)) }
}

fn found(ctx: &Context, at: Option<usize>) -> Res<Value> {
    match at {
        Some(p) => Ok(index_out(ctx, p)),
        None => not_found(ctx),
    }
}

#[inline(never)]
fn query(ctx: &Context, id: Intrinsic, args: &[Value]) -> Res<Value> {
    use Intrinsic as I;
    let subject = arg(args, 0);
    match id {
        I::ListOf => sequence(ctx, cloned(ctx, args)?),
        I::ListPack => {
            let packed = sequence(ctx, cloned(ctx, args)?)?;
            if keyed_sequences(ctx) {
                ctx.set_field(&packed, &ctx.new_text("n")?, int_out(ctx, args.len() as i64))?;
            }
            Ok(packed)
        }
        I::ListFrom if ctx.rules().has(Rules::ARRAY_LIKE_INPUTS) => from_source(ctx, &subject, args),
        I::ListFrom if args.is_empty() => sequence(ctx, Vec::new()),
        I::ListFrom => sequence(ctx, snapshot(ctx, &subject)?),
        I::ListSorted => {
            let sorted = sorted_values(ctx, snapshot(ctx, &subject)?, args.get(1), args.get(2), args.get(3))?;
            sequence(ctx, sorted)
        }
        I::ListIndexOf => {
            let items = snapshot(ctx, &subject)?;
            let from = opt_int(ctx, args, 2)?.map_or(0, |i| span(ctx, items.len(), Some(i), None).0);
            found(ctx, find(ctx, &items, &arg(args, 1), from)?)
        }
        I::ListLastIndexOf => {
            let items = snapshot(ctx, &subject)?;
            let needle = arg(args, 1);
            let end = opt_int(ctx, args, 2)?.map_or(items.len(), |i| span(ctx, items.len(), None, Some(i)).1);
            for p in (0..end.min(items.len())).rev() {
                if same(ctx, &items[p], &needle)? { return found(ctx, Some(p)); }
            }
            found(ctx, None)
        }
        I::ListContains => {
            let items = snapshot(ctx, &subject)?;
            let needle = arg(args, 1);
            let from = opt_int(ctx, args, 2)?.map_or(0, |i| span(ctx, items.len(), Some(i), None).0);
            let nan = |v: &Value| matches!(v.tag(), abi::NUM | abi::FLOAT32) && v.as_num().is_some_and(f64::is_nan);
            if nan(&needle) { return Ok(Value::bool(items.iter().skip(from).any(nan))); }
            Ok(Value::bool(find(ctx, &items, &needle, from)?.is_some()))
        }
        I::ListCount => {
            let items = snapshot(ctx, &subject)?;
            let Some(needle) = args.get(1) else { return Ok(int_out(ctx, items.len() as i64)) };
            let mut n = 0;
            for v in &items { n += i64::from(same(ctx, v, needle)?); }
            Ok(int_out(ctx, n))
        }
        I::ListFirst | I::ListLast => {
            let items = snapshot(ctx, &subject)?;
            let v = if id == I::ListFirst { items.first() } else { items.last() };
            match v {
                Some(v) => Ok(v.clone()),
                None if ctx.rules().has(Rules::MISSING_THROWS) => ctx.raise(BOUNDS),
                None => Ok(Value::NIL),
            }
        }
        I::ListSlice => {
            let items = snapshot(ctx, &subject)?;
            let (a, b) = span(ctx, items.len(), opt_int(ctx, args, 1)?, opt_int(ctx, args, 2)?);
            let part = cloned(ctx, &items[a..b])?;
            if subject.table_kind() == Some(abi::TUPLE) { ctx.new_list(abi::TUPLE, part) } else { sequence(ctx, part) }
        }
        I::ListConcat => {
            let mut out = snapshot(ctx, &subject)?;
            for other in args.iter().skip(1) {
                if matches!(other.table_kind(), Some(abi::LIST | abi::TUPLE)) {
                    let more = snapshot(ctx, other)?;
                    reserve(ctx, &mut out, more.len())?;
                    out.extend(more);
                } else {
                    ctx.push(&mut out, other.clone())?;
                }
            }
            sequence(ctx, out)
        }
        I::ListCopy => {
            let copy = snapshot(ctx, &subject)?;
            if subject.table_kind() == Some(abi::TUPLE) { ctx.new_list(abi::TUPLE, copy) } else { sequence(ctx, copy) }
        }
        I::ListReversed => {
            let mut items = snapshot(ctx, &subject)?;
            items.reverse();
            sequence(ctx, items)
        }
        I::ListUnpack if strict_calls(ctx) => {
            let len = ctx.length(&subject)? as i64;
            let (low, high) = (opt_int(ctx, args, 1)?.unwrap_or(1), opt_int(ctx, args, 2)?.unwrap_or(len));
            if high < low { return give(ctx, Vec::new()); }
            if high - low >= 1 << 24 { return ctx.detail(TYPE, "too many results to unpack"); }
            let mut out = Vec::new();
            reserve(ctx, &mut out, (high - low + 1) as usize)?;
            for k in low..=high {
                out.push(ctx.raw_get(&subject, &Value::int(k))?.map_or(Value::NIL, unhole));
            }
            give(ctx, out)
        }
        I::ListUnpack => {
            let items = snapshot(ctx, &subject)?;
            let (a, b) = span(ctx, items.len(), opt_int(ctx, args, 1)?, opt_int(ctx, args, 2)?);
            let mut out = Vec::new();
            reserve(ctx, &mut out, b - a)?;
            out.extend(items[a..b].iter().cloned());
            give(ctx, out)
        }
        I::ListFlat => {
            let depth = opt_int(ctx, args, 1)?.unwrap_or(1).clamp(0, 64);
            let mut out = Vec::new();
            flatten(ctx, snapshot(ctx, &subject)?, depth, &mut out)?;
            sequence(ctx, out)
        }
        _ => ctx.raise(UNSUPPORTED),
    }
}

fn flatten(ctx: &Context, items: Vec<Value>, depth: i64, out: &mut Vec<Value>) -> Res<()> {
    for v in items {
        if depth > 0 && v.table_kind() == Some(abi::LIST) {
            flatten(ctx, snapshot(ctx, &v)?, depth - 1, out)?;
        } else {
            ctx.push(out, v)?;
        }
    }
    Ok(())
}

/// Only non-iterable records take this path. A mapper, getter or
/// numeric conversion may change every remaining element, but the
/// original length is read and converted just once.
pub(super) fn indexed_length(ctx: &Context, source: &Value, iterate: bool) -> Res<Option<usize>> {
    if !ctx.rules().has(Rules::ARRAY_LIKE_INPUTS)
        || !matches!(source.table_kind(), Some(abi::OBJECT | abi::CLASS))
        || (iterate && ctx.hook(source, abi::Hook::Iterate).is_some()) { return Ok(None); }
    let size = ctx.get(source, &ctx.new_text("length")?)?;
    let n = ctx.to_num(&size)?;
    if n > 9_007_199_254_740_991.0 || n > usize::MAX as f64 { return ctx.oversized("array length"); }
    // A cast truncates positive fractions and saturates negative or NaN to zero.
    Ok(Some(n as usize))
}

pub(super) struct Mapper<'a> {
    function: Option<&'a Value>,
    receiver: Option<&'a Value>,
}

impl<'a> Mapper<'a> {
    pub(super) fn new(ctx: &Context, function: Option<&'a Value>, receiver: Option<&'a Value>) -> Res<Self> {
        if function.is_some_and(|f| !ctx.is_callable(f)) { return ctx.raise(TYPE); }
        let receiver = receiver.filter(|_| function.is_some_and(|f| ctx.wants_receiver(f)));
        Ok(Self { function, receiver })
    }

    pub(super) fn apply(&self, ctx: &Context, value: Value, i: usize) -> Res<Value> {
        let Some(f) = self.function else { return Ok(value) };
        let index = index_out(ctx, i);
        match self.receiver {
            Some(receiver) => ctx.call_value(f, vec![receiver.clone(), value, index]),
            None => call_with(ctx, f, &[value, index]),
        }
    }
}

fn from_source(ctx: &Context, source: &Value, args: &[Value]) -> Res<Value> {
    if source.is_empty() { return ctx.raise_with(TYPE, abi::MSG_NO_OBJECT, Vec::new()); }
    let mapper = Mapper::new(ctx, opt(args, 1), args.get(2))?;
    let mut out = Vec::new();
    if let Some(n) = indexed_length(ctx, source, true)? {
        if out.try_reserve(n).is_err() { return ctx.oversized("array length"); }
        for i in 0..n {
            let item = ctx.get(source, &index_out(ctx, i))?;
            out.push(mapper.apply(ctx, item, i)?);
        }
    } else if is_atom(ctx, source) {
        return sequence(ctx, out);
    } else if mapper.function.is_none() {
        out = ctx.collect(source)?;
    } else {
        // List construction interleaves mapping and iterator advancement.
        let it = ctx.iterate(source, 3)?;
        while let Some(item) = ctx.advance(&it)? {
            let next = mapper.apply(ctx, item, out.len()).and_then(|v| ctx.push(&mut out, v));
            if let Err(e) = next {
                let _ = ctx.t_close(&it);
                return Err(e);
            }
        }
    }
    sequence(ctx, out)
}

/// The callback may replace an item, resize the array or detach a
/// backing buffer. Retain the receiver, never a borrow into its storage.
enum CallbackItems {
    Snapshot(Vec<Value>),
    List(usize),
    #[cfg(feature = "aot-buffer")]
    View(usize, super::super::typed::Info),
}

impl CallbackItems {
    fn new(ctx: &Context, list: &Value) -> Res<Self> {
        if ctx.rules().has(Rules::LIVE_CALLBACK_ITEMS) {
            if let Some(n) = list.read_table(|t| (t.kind == abi::LIST).then_some(t.items.len())).flatten() {
                return Ok(Self::List(n));
            }
            #[cfg(feature = "aot-buffer")]
            if let Some(mut info) = ctx.typed_info(list) {
                let n = ctx.typed_iterator_len(&info)?;
                // A result owns a fresh fixed-length buffer. The source
                // keeps its original tracking policy for subsequent reads.
                info.flags &= !abi::TYPED_TRACKING;
                return Ok(Self::View(n, info));
            }
        }
        let mut items = snapshot_holes(ctx, list)?;
        if !ctx.rules().has(Rules::SPARSE_LISTS) {
            for x in &mut items {
                if x.tag() == abi::HOLE { *x = Value::NIL; }
            }
        }
        Ok(Self::Snapshot(items))
    }

    fn len(&self) -> usize {
        match self {
            Self::Snapshot(items) => items.len(),
            Self::List(n) => *n,
            #[cfg(feature = "aot-buffer")]
            Self::View(n, _) => *n,
        }
    }

    fn item(&self, ctx: &Context, list: &Value, i: usize, search: bool) -> Res<Value> {
        match self {
            Self::Snapshot(items) => Ok(items[i].clone()),
            Self::List(_) => {
                // A plain present element needs neither a descriptor nor
                // a prototype search. Recheck after every callback.
                let current = list.read_table(|t| {
                    if !t.bare() || !t.proto.is_nil() || !t.linear.is_empty() { return None; }
                    t.items.get(i).filter(|v| v.tag() != abi::HOLE).cloned()
                }).flatten();
                if let Some(v) = current { return Ok(v); }
                let key = index_out(ctx, i);
                // Find uses Get even for a missing index. The other
                // operations perform HasProperty first and skip a hole.
                if !search && !ctx.has_attribute(list, &key)? { return Ok(Value::HOLE); }
                ctx.get(list, &key)
            }
            #[cfg(feature = "aot-buffer")]
            Self::View(..) => {
                let Some(info) = ctx.typed_info(list) else { return ctx.raise(TYPE) };
                if i < ctx.typed_count(&info) { ctx.typed_read(&info, i) } else { Ok(Value::NIL) }
            }
        }
    }
}

#[inline(never)]
fn higher(ctx: &Context, id: Intrinsic, args: &[Value]) -> Res<Value> {
    use Intrinsic as I;
    let list = arg(args, 0);
    let items = CallbackItems::new(ctx, &list)?;
    let n = items.len();
    let f = arg(args, 1);
    let live = !matches!(items, CallbackItems::Snapshot(_));
    if live && !ctx.is_callable(&f) { return ctx.raise(TYPE); }
    let receiver = args.get(2).filter(|_| live && !matches!(id, I::ListReduce | I::ListReduceRight) && ctx.wants_receiver(&f));
    let walk = Walk { ctx, id, args, list: &list, items: &items, n };
    if receiver.is_none() && n > 1 {
        // One activation serves all calls.
        let given = super::accepted(ctx, &f, if matches!(id, I::ListReduce | I::ListReduceRight) { 4 } else { 3 });
        let all = ctx.repeated(&f, given, |calls| walk.run(
            &|i, v| calls.call(&[&v, &index_out(ctx, i), &list][..given.min(3)]),
            &|previous, v, i| calls.call(&[&previous, &v, &index_out(ctx, i), &list][..given]),
        ));
        if let Some(result) = all { return result; }
    }
    walk.run(
        &|i, v| {
            let index = index_out(ctx, i);
            match receiver {
                Some(this) => ctx.call_value(&f, vec![this.clone(), v, index, list.clone()]),
                None => call_with(ctx, &f, &[v, index, list.clone()]),
            }
        },
        &|previous, v, i| call_with(ctx, &f, &[previous, v, index_out(ctx, i), list.clone()]),
    )
}

/// A list method that calls a function for each of `n` elements.
struct Walk<'a> {
    ctx: &'a Context,
    id: Intrinsic,
    args: &'a [Value],
    list: &'a Value,
    items: &'a CallbackItems,
    n: usize,
}

impl Walk<'_> {
    /// `visit` calls the function with an element and its position, `fold` also with what the last call gave.
    fn run(&self, visit: &dyn Fn(usize, Value) -> Res<Value>, fold: &dyn Fn(Value, Value, usize) -> Res<Value>) -> Res<Value> {
    use Intrinsic as I;
    let &Walk { ctx, id, args, list, items, n } = self;
    let hole = |v: &Value| v.tag() == abi::HOLE;
    match id {
        I::ListMap | I::ListFlatMap => {
            let mut out = Vec::new();
            #[cfg(feature = "aot-buffer")]
            let mapped = match items {
                CallbackItems::View(_, info) if id == I::ListMap => Some(typed_ops::blank(ctx, info, n)?),
                _ => None,
            };
            for i in 0..n {
                let v = items.item(ctx, list, i, false)?;
                if hole(&v) {
                    if id == I::ListMap { ctx.push(&mut out, v)?; }
                    continue;
                }
                let r = visit(i, v)?;
                #[cfg(feature = "aot-buffer")]
                if let Some(info) = &mapped {
                    // Converting an element can run guest code. Finish
                    // this store before reading the next source element.
                    ctx.typed_write(info, i, &r)?;
                    continue;
                }
                if id == I::ListFlatMap && r.table_kind() == Some(abi::LIST) {
                    let inner = snapshot(ctx, &r)?;
                    reserve(ctx, &mut out, inner.len())?;
                    out.extend(inner);
                } else {
                    ctx.push(&mut out, r)?;
                }
            }
            #[cfg(feature = "aot-buffer")]
            if let Some(info) = mapped { return ctx.typed_make(info); }
            sequence(ctx, out)
        }
        I::ListFilter => {
            let mut out = Vec::new();
            for i in 0..n {
                let v = items.item(ctx, list, i, false)?;
                if !hole(&v) && ctx.truthy(&visit(i, v.clone())?)? { ctx.push(&mut out, v)?; }
            }
            #[cfg(feature = "aot-buffer")]
            if let CallbackItems::View(_, info) = items { return typed_ops::build(ctx, info, out); }
            sequence(ctx, out)
        }
        I::ListForEach => {
            for i in 0..n {
                let v = items.item(ctx, list, i, false)?;
                if !hole(&v) { visit(i, v)?; }
            }
            Ok(Value::NIL)
        }
        I::ListFind | I::ListFindIndex | I::ListFindLast | I::ListFindLastIndex => {
            let forward = matches!(id, I::ListFind | I::ListFindIndex);
            let value = matches!(id, I::ListFind | I::ListFindLast);
            for k in 0..n {
                let i = if forward { k } else { n - 1 - k };
                let v = items.item(ctx, list, i, true)?;
                if ctx.truthy(&visit(i, v.clone())?)? {
                    return if value { Ok(v) } else { Ok(index_out(ctx, i)) };
                }
            }
            if value { Ok(Value::NIL) } else { not_found_index(ctx) }
        }
        I::ListSome | I::ListEvery => {
            let want = id == I::ListSome;
            for i in 0..n {
                let v = items.item(ctx, list, i, false)?;
                if !hole(&v) && ctx.truthy(&visit(i, v)?)? == want { return Ok(Value::bool(want)); }
            }
            Ok(Value::bool(!want))
        }
        I::ListReduce | I::ListReduceRight => {
            let mut acc = args.get(2).cloned();
            for k in 0..n {
                let i = if id == I::ListReduce { k } else { n - 1 - k };
                let v = items.item(ctx, list, i, false)?;
                if hole(&v) { continue; }
                acc = Some(match acc {
                    None => v,
                    Some(previous) => fold(previous, v, i)?,
                });
            }
            match acc { Some(value) => Ok(value), None => ctx.raise(TYPE) }
        }
        _ => ctx.raise(UNSUPPORTED),
    }
    }
}

fn not_found_index(ctx: &Context) -> Res<Value> {
    if ctx.rules().index() == crate::aot_abi::ONE_BASED { Ok(Value::NIL) } else { Ok(int_out(ctx, -1)) }
}

/// Add every value to `start` (0 by default) with the language's addition.
pub(super) fn sum(ctx: &Context, items: &[Value], start: Option<&Value>) -> Res<Value> {
    let mut acc = start.cloned().unwrap_or(int_out(ctx, 0));
    let compensated = ctx.rules().has(Rules::COMPENSATED_SUM);
    let mut run: Option<Neumaier> = None;
    for v in items {
        if compensated {
            if let Some(n) = run.as_mut() {
                if let Some(x) = plain_float(v) {
                    n.push(x);
                    continue;
                }
                acc = Value::num(n.result());
                run = None;
            } else if acc.tag() == abi::NUM {
                if let Some(x) = plain_float(v) {
                    let mut n = Neumaier::new(acc.as_num().unwrap_or(0.0));
                    n.push(x);
                    run = Some(n);
                    continue;
                }
            }
        }
        acc = ctx.arith(0, &acc, v)?;
    }
    if let Some(n) = run { acc = Value::num(n.result()); }
    Ok(acc)
}

fn plain_float(v: &Value) -> Option<f64> {
    match v.tag() {
        abi::NUM => v.as_num(),
        abi::INT => Some(v.word().bits as i64 as f64),
        _ => None,
    }
}

fn average(ctx: &Context, args: &[Value]) -> Res<Value> {
    let items = snapshot(ctx, &arg(args, 0))?;
    if items.is_empty() { return ctx.raise(abi::DOMAIN); }
    let total = sum(ctx, &items, None)?;
    ctx.arith(super::ARITH_DIV, &total, &Value::num(items.len() as f64))
}

/// The values in order. The comparator returns a number (negative, zero or
/// positive) or whether its first argument comes first. Equal elements keep
/// their order, also when reversed. An inconsistent or failing comparator
/// leaves the input unchanged.
pub(super) fn sorted_values(
    ctx: &Context, items: Vec<Value>, comparator: Option<&Value>, key: Option<&Value>, reverse: Option<&Value>,
) -> Res<Vec<Value>> {
    let comparator = comparator.filter(|c| !c.is_nil());
    let key = key.filter(|k| !k.is_nil());
    let reverse = match reverse { Some(r) => ctx.truthy(r)?, None => false };
    let nil_last = ctx.rules().has(Rules::DISTINCT_NULL);
    let textual = ctx.rules().has(Rules::ORDERS_BY_TEXT) && comparator.is_none() && key.is_none();
    let mut absent = 0usize;
    let mut keyed: Vec<(Value, Value)> = Vec::new();
    reserve(ctx, &mut keyed, items.len())?;
    for item in items {
        if nil_last && item.is_nil() { absent += 1; continue; }
        let k = match key {
            Some(f) => call_with(ctx, f, core::slice::from_ref(&item))?,
            None if textual => {
                let s = ctx.display(&item, false)?;
                ctx.new_text(&s)?
            }
            None => item.clone(),
        };
        keyed.push((k, item));
    }
    let less = |r: Value| match (r.as_bool(), r.as_num()) {
        (Some(less), _) => Ok(less),
        (None, Some(x)) => Ok(x < 0.0),
        _ => ctx.truthy(&r),
    };
    let done = comparator.filter(|f| accepted(ctx, f, 2) == 2).and_then(|f| {
        ctx.repeated(f, 2, |calls| {
            try_sort_by(&mut keyed, |a, b| {
                let (a, b) = if reverse { (b, a) } else { (a, b) };
                less(calls.call(&[&b.1, &a.1])?)
            })
        })
    });
    let mut greater = |a: &(Value, Value), b: &(Value, Value)| -> Res<bool> {
        let (a, b) = if reverse { (b, a) } else { (a, b) };
        match comparator {
            Some(f) => less(call_with(ctx, f, &[b.1.clone(), a.1.clone()])?),
            None if strict_calls(ctx) => ctx.compare(CMP_LT, &b.0, &a.0),
            None => ctx.compare(CMP_GT, &a.0, &b.0),
        }
    };
    match done {
        Some(done) => done?,
        None => try_sort_by(&mut keyed, &mut greater)?,
    }
    let mut out = Vec::new();
    reserve(ctx, &mut out, keyed.len() + absent)?;
    out.extend(keyed.into_iter().map(|(_, v)| v));
    out.extend((0..absent).map(|_| Value::NIL));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use lumen_common::sort::try_sort_by;

    #[test]
    fn reversed_order_keeps_equal_elements_in_place() {
        let mut items = [(1, 'a'), (2, 'b'), (1, 'c'), (2, 'd')];
        try_sort_by(&mut items, |a, b| Ok::<_, ()>(b.0 > a.0)).unwrap();
        assert_eq!(items.map(|p| p.1), ['b', 'd', 'a', 'c']);
    }
}

/// `(source, first, last, to, into)`: copy a range of positions, also overlapping ones.
fn move_range(ctx: &Context, args: &[Value]) -> Res<Value> {
    const LIMIT: i64 = i32::MAX as i64;
    const TABLE_MAX: i64 = 1 << 26;
    let from = arg(args, 0);
    if from.table_kind().is_none() { return ctx.bad_argument(1, "table", args.first()); }
    let (first, last, to) = (int_arg(ctx, args, 1)?, int_arg(ctx, args, 2)?, int_arg(ctx, args, 3)?);
    let into = opt(args, 4).cloned().unwrap_or_else(|| from.clone());
    if into.table_kind().is_none() { return ctx.bad_argument(5, "table", Some(&into)); }
    if is_frozen(&into) { return ctx.detail(abi::TYPE, READONLY); }
    if last >= first {
        if !(first > 0 || last < LIMIT + first) { return ctx.argument_error(abi::OVERFLOW, 3, "too many elements to move"); }
        let count = last - first + 1;
        if to > LIMIT - count + 1 { return ctx.argument_error(abi::OVERFLOW, 4, "destination wrap around"); }
        if to > 0 && count > TABLE_MAX { return ctx.detail(abi::OVERFLOW, "table overflow"); }
        let dense = count <= 1 << 20;
        let mut moved = Vec::new();
        if dense { reserve(ctx, &mut moved, count as usize)?; }
        if dense {
            for i in 0..count {
                let found = ctx.raw_get(&from, &Value::int(first + i))?.map_or(Value::NIL, unhole);
                ctx.push(&mut moved, (i, found))?;
            }
        } else {
            for (k, v) in super::maps::pairs(ctx, &from)? {
                let Some(n) = k.as_index().filter(|n| (first..=last).contains(n)) else { continue };
                if !v.is_nil() { ctx.push(&mut moved, (n - first, unhole(v)))?; }
            }
        }
        for (i, v) in moved {
            ctx.raw_set(&into, Value::int(to + i), v)?;
        }
    }
    Ok(into)
}

/// `(count, value)`: a sequence of `count` copies.
fn create(ctx: &Context, args: &[Value]) -> Res<Value> {
    let count = int_arg(ctx, args, 0)?.max(0) as usize;
    let value = arg(args, 1);
    let mut items = Vec::new();
    reserve(ctx, &mut items, count)?;
    items.extend((0..count).map(|_| value.clone()));
    sequence(ctx, items)
}

#[cfg(test)]
mod callback_item_tests {
    use super::*;
    use crate::managed::dynamic::image::tests::with_names;

    #[cfg(feature = "aot-buffer")]
    #[test]
    fn typed_callbacks_keep_receiver_identity_and_observe_alias_writes() {
        use crate::managed::dynamic::typed::Info;
        use lumen_common::buffer::ElemKind;
        let rules = Rules::new(crate::aot_abi::ZERO_BASED, crate::aot_abi::UTF16, abi::NumberFormat::Shortest)
            .with(Rules::LIVE_CALLBACK_ITEMS).with(Rules::DOUBLE_NUMBERS);
        with_names(rules, &[], |ctx| {
            let model = Info { buffer: Value::NIL, offset: 0, len: 0, kind: ElemKind::U16,
                flags: 0, proto: Value::NIL };
            let view = typed_ops::build(ctx, &model, vec![Value::num(4.0), Value::num(8.0)]).unwrap();
            let alias = ctx.typed_info(&view).unwrap();
            for id in [Intrinsic::ListForEach, Intrinsic::ListFind, Intrinsic::ListMap, Intrinsic::ListReduceRight] {
                assert!(typed_ops::via_list(ctx, id, std::slice::from_ref(&view)).is_none());
            }
            let items = CallbackItems::new(ctx, &view).unwrap();
            assert_eq!(items.len(), 2);
            ctx.typed_write(&alias, 1, &Value::num(27.0)).unwrap();
            assert_eq!(items.item(ctx, &view, 1, false).unwrap().as_index(), Some(27));
            assert_eq!(items.item(ctx, &view, 1, true).unwrap().as_index(), Some(27));
        });
    }

    #[cfg(feature = "aot-buffer")]
    #[test]
    fn tracking_and_fixed_callbacks_keep_the_bound_but_see_current_bytes() {
        let rules = Rules::new(crate::aot_abi::ZERO_BASED, crate::aot_abi::UTF16, abi::NumberFormat::Shortest)
            .with(Rules::LIVE_CALLBACK_ITEMS).with(Rules::TEXT_KEYS).with(Rules::RESIZABLE_BUFFERS);
        with_names(rules, &[], |ctx| {
            let buffer = buffer::call(ctx, Intrinsic::BufferNew, &[Value::int(4), Value::int(8)]).unwrap();
            let make = |length| typed_ops::call(ctx, Intrinsic::TypedNew, &[
                Value::int(i64::from(abi::ELEM_U8)), buffer.clone(), Value::int(0), length,
                Value::NIL, Value::int(i64::from(abi::TYPED_LENIENT)),
            ]).unwrap();
            let tracking = make(Value::NIL);
            let fixed = make(Value::int(4));
            let a = CallbackItems::new(ctx, &tracking).unwrap();
            let b = CallbackItems::new(ctx, &fixed).unwrap();
            ctx.typed_write(&ctx.typed_info(&fixed).unwrap(), 1, &Value::int(17)).unwrap();
            let resize = |n| typed_ops::call(ctx, Intrinsic::BufferResize, &[buffer.clone(), Value::int(n)]);
            resize(2).unwrap();
            assert_eq!(a.item(ctx, &tracking, 1, false).unwrap().as_index(), Some(17));
            assert!(b.item(ctx, &fixed, 1, false).unwrap().is_nil());
            assert!(a.item(ctx, &tracking, 2, false).unwrap().is_nil());
            resize(8).unwrap();
            assert_eq!((a.len(), b.len()), (4, 4));
            assert_eq!((ctx.typed_len(&tracking), ctx.typed_len(&fixed)), (Some(8), Some(4)));
            assert_eq!(b.item(ctx, &fixed, 3, false).unwrap().as_index(), Some(0));
            assert!(resize(9).is_err());
            assert_eq!(ctx.buffer_size(&buffer), Some((8, Some(8))));
        });
    }

    #[test]
    fn array_like_inputs_read_length_and_normal_properties() {
        let rules = Rules::new(crate::aot_abi::ZERO_BASED, crate::aot_abi::UTF16, abi::NumberFormat::Shortest)
            .with(Rules::FIELDS_ARE_KEYS).with(Rules::TEXT_KEYS).with(Rules::PROTOTYPE_FIELD)
            .with(Rules::COERCES_TO_NUMBER).with(Rules::ARRAY_LIKE_INPUTS);
        with_names(rules, &["length", "0", "2"], |ctx| {
            let base = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let input = ctx.new_object_with(abi::OBJECT, &base).unwrap();
            ctx.raw_set(&base, ctx.constant(2).clone(), Value::int(31)).unwrap();
            ctx.raw_set(&input, ctx.constant(0).clone(), Value::num(3.75)).unwrap();
            ctx.raw_set(&input, ctx.constant(1).clone(), Value::int(17)).unwrap();
            assert_eq!(indexed_length(ctx, &input, true).unwrap(), Some(3));
            let out = call(ctx, Intrinsic::ListFrom, core::slice::from_ref(&input)).unwrap();
            let items = snapshot(ctx, &out).unwrap();
            assert_eq!(items.len(), 3);
            assert_eq!(items[0].as_index(), Some(17));
            assert!(items[1].is_nil());
            assert_eq!(items[2].as_index(), Some(31));
            #[cfg(feature = "aot-buffer")]
            {
                let kind = Value::int(i64::from(abi::ELEM_U8));
                for id in [Intrinsic::TypedFrom, Intrinsic::TypedNew] {
                    let mut args = [kind.clone(), input.clone(), Value::NIL, Value::NIL, Value::NIL, Value::NIL];
                    args[if id == Intrinsic::TypedNew { 5 } else { 4 }] = Value::int(i64::from(abi::TYPED_LENIENT));
                    let result = typed_ops::call(ctx, id, &args).unwrap();
                    let view = ctx.typed_info(&result).unwrap();
                    assert_eq!(ctx.typed_count(&view), 3);
                    assert_eq!(ctx.typed_read(&view, 2).unwrap().as_index(), Some(31));
                }
            }
            ctx.raw_set(&input, ctx.constant(0).clone(), Value::num(-4.25)).unwrap();
            assert_eq!(indexed_length(ctx, &input, true).unwrap(), Some(0));
        });
        with_names(Rules::default(), &["length"], |ctx| {
            let obj = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            ctx.raw_set(&obj, ctx.constant(0).clone(), Value::int(4)).unwrap();
            assert_eq!(indexed_length(ctx, &obj, true).unwrap(), None);
        });
    }

    #[test]
    fn impossible_sizes_raise_only_where_the_language_catches_them() {
        for throws in [false, true] {
            let base = Rules::DOUBLE_NUMBERS.with(Rules::COERCES_TO_NUMBER).with(Rules::ARRAY_LIKE_INPUTS);
            with_names(if throws { base.with(Rules::IMPOSSIBLE_SIZES_THROW) } else { base }, &[], |ctx| {
                let failed = |made: Res<Value>| (made.err(), ctx.pending.take());
                let expected = if throws { (Some(EXCEPTION), abi::DOMAIN) } else { (Some(RESOURCE), ALLOCATION) };
                let huge = Value::num(f64::INFINITY);
                let text = ctx.new_text("a").unwrap();
                assert_eq!(failed(ctx.intrinsic(Intrinsic::TextPadStart, vec![text.clone(), huge.clone()])), expected);
                #[cfg(feature = "aot-buffer")]
                assert_eq!(failed(typed_ops::call(ctx, Intrinsic::TypedNew, &[Value::int(i64::from(abi::ELEM_U8)), huge.clone()])), expected);
                let repeated = ctx.intrinsic(Intrinsic::TextRepeat, vec![text, huge]);
                assert_eq!(failed(repeated), (Some(EXCEPTION), if throws { abi::DOMAIN } else { abi::OVERFLOW }));
                let negative = call(ctx, Intrinsic::ListConstruct, &[Value::num(-1.0)]);
                assert_eq!(failed(negative), (Some(EXCEPTION), if throws { abi::DOMAIN } else { BOUNDS }));
            });
        }
    }

    #[test]
    fn callback_items_keep_the_initial_bound_and_honor_the_host_read_policy() {
        let base = Rules::new(crate::aot_abi::ZERO_BASED, crate::aot_abi::UTF16, abi::NumberFormat::Shortest)
            .with(Rules::SPARSE_LISTS).with(Rules::FIELDS_ARE_KEYS).with(Rules::PROTOTYPE_FIELD);
        for live in [false, true] {
            let rules = if live { base.with(Rules::LIVE_CALLBACK_ITEMS) } else { base };
            with_names(rules, &[], |ctx| {
                let list = sequence(ctx, vec![Value::int(4), Value::int(7), Value::HOLE]).unwrap();
                let items = CallbackItems::new(ctx, &list).unwrap();
                ctx.set(&list, Value::int(1), Value::int(11)).unwrap();
                ctx.set(&list, Value::int(3), Value::int(12)).unwrap();
                assert_eq!(items.len(), 3);
                assert_eq!(items.item(ctx, &list, 1, false).unwrap().as_index(), Some(if live { 11 } else { 7 }));
                assert_eq!(items.item(ctx, &list, 2, false).unwrap().tag(), abi::HOLE);
                assert_eq!(items.item(ctx, &list, 2, true).unwrap().tag(), if live { abi::NIL } else { abi::HOLE });
            });
        }
    }

    #[test]
    fn callback_items_hold_only_the_current_element_during_a_live_visit() {
        let rules = Rules::new(crate::aot_abi::ZERO_BASED, crate::aot_abi::UTF16, abi::NumberFormat::Shortest)
            .with(Rules::LIVE_CALLBACK_ITEMS);
        with_names(rules, &[], |ctx| {
            let item = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let list = sequence(ctx, vec![item.clone(), item.clone()]).unwrap();
            let owners = || item.payload().unwrap().strong();
            let initial = owners();
            let items = CallbackItems::new(ctx, &list).unwrap();
            assert_eq!(owners(), initial);
            let held = items.item(ctx, &list, 1, false).unwrap();
            assert_eq!(owners(), initial + 1);
            drop(held);
            assert_eq!(owners(), initial);
        });
    }
}
