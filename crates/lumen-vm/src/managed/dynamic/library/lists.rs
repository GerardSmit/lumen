use super::*;
use lumen_common::sort::try_sort_by;
use lumen_common::float::Neumaier;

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
        I::ListMap | I::ListFilter | I::ListReduce | I::ListReduceRight | I::ListForEach | I::ListFind
        | I::ListFindIndex | I::ListSome | I::ListEvery | I::ListFlatMap | I::ListFindLast
        | I::ListFindLastIndex => higher(ctx, id, args),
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
                None if args.len() > 1 => 0,
                None => items.len() - a,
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
            let items = snapshot(ctx, &arg(args, 0))?;
            let mut out = Vec::new();
            reserve(ctx, &mut out, items.len())?;
            for (i, v) in items.into_iter().enumerate() {
                let index = index_out(ctx, i);
                out.push(if id == I::ListKeys { index } else { sequence(ctx, vec![index, v])? });
            }
            sequence(ctx, out)
        }
        I::ListMove => move_range(ctx, args),
        I::ListCreate => create(ctx, args),
        I::ListConstruct => match args {
            [n] if n.as_num().is_some() => {
                let Some(count) = n.as_index().filter(|&c| c >= 0) else { return ctx.raise(BOUNDS) };
                let mut items = Vec::new();
                reserve(ctx, &mut items, count as usize)?;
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
            let delete = opt_int(ctx, args, 2)?;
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

#[inline(never)]
fn higher(ctx: &Context, id: Intrinsic, args: &[Value]) -> Res<Value> {
    use Intrinsic as I;
    let list = arg(args, 0);
    let sparse = ctx.rules().has(Rules::SPARSE_LISTS);
    let mut items = snapshot_holes(ctx, &list)?;
    if !sparse {
        for x in &mut items {
            if x.tag() == abi::HOLE { *x = Value::NIL; }
        }
    }
    let f = arg(args, 1);
    let hole = |v: &Value| sparse && v.tag() == abi::HOLE;
    let visit = |i: usize, v: &Value| call_with(ctx, &f, &[v.clone(), index_out(ctx, i), list.clone()]);
    match id {
        I::ListMap | I::ListFlatMap => {
            let mut out = Vec::new();
            for (i, v) in items.iter().enumerate() {
                if hole(v) {
                    if id == I::ListMap { ctx.push(&mut out, v.clone())?; }
                    continue;
                }
                let r = visit(i, v)?;
                if id == I::ListFlatMap && r.table_kind() == Some(abi::LIST) {
                    let inner = snapshot(ctx, &r)?;
                    reserve(ctx, &mut out, inner.len())?;
                    out.extend(inner);
                } else {
                    ctx.push(&mut out, r)?;
                }
            }
            sequence(ctx, out)
        }
        I::ListFilter => {
            let mut out = Vec::new();
            for (i, v) in items.iter().enumerate() {
                if !hole(v) && ctx.truthy(&visit(i, v)?)? { ctx.push(&mut out, v.clone())?; }
            }
            sequence(ctx, out)
        }
        I::ListForEach => {
            for (i, v) in items.iter().enumerate() {
                if !hole(v) { visit(i, v)?; }
            }
            Ok(Value::NIL)
        }
        I::ListFindLast | I::ListFindLastIndex => {
            for (i, v) in items.iter().enumerate().rev() {
                if ctx.truthy(&visit(i, v)?)? {
                    return if id == I::ListFindLast { Ok(v.clone()) } else { Ok(index_out(ctx, i)) };
                }
            }
            if id == I::ListFindLast { Ok(Value::NIL) } else { not_found_index(ctx) }
        }
        I::ListFind | I::ListFindIndex => {
            for (i, v) in items.iter().enumerate() {
                if ctx.truthy(&visit(i, v)?)? {
                    return if id == I::ListFind { Ok(v.clone()) } else { Ok(index_out(ctx, i)) };
                }
            }
            if id == I::ListFind { Ok(Value::NIL) } else { not_found_index(ctx) }
        }
        I::ListSome | I::ListEvery => {
            let want = id == I::ListSome;
            for (i, v) in items.iter().enumerate() {
                if !hole(v) && ctx.truthy(&visit(i, v)?)? == want { return Ok(Value::bool(want)); }
            }
            Ok(Value::bool(!want))
        }
        I::ListReduce | I::ListReduceRight => {
            let n = items.len();
            let forward = id == I::ListReduce;
            let mut order = (0..n).map(|k| if forward { k } else { n - 1 - k }).filter(|&i| !hole(&items[i]));
            let mut acc = match args.get(2) {
                Some(init) => init.clone(),
                None => match order.next() {
                    Some(i) => items[i].clone(),
                    None => return ctx.raise(TYPE),
                },
            };
            for i in order {
                acc = call_with(ctx, &f, &[acc, items[i].clone(), index_out(ctx, i), list.clone()])?;
            }
            Ok(acc)
        }
        _ => ctx.raise(UNSUPPORTED),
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
    let mut greater = |a: &(Value, Value), b: &(Value, Value)| -> Res<bool> {
        let (a, b) = if reverse { (b, a) } else { (a, b) };
        match comparator {
            Some(f) => {
                let r = call_with(ctx, f, &[b.1.clone(), a.1.clone()])?;
                match (r.as_bool(), r.as_num()) {
                    (Some(less), _) => Ok(less),
                    (None, Some(x)) => Ok(x < 0.0),
                    _ => ctx.truthy(&r),
                }
            }
            None if strict_calls(ctx) => ctx.compare(CMP_LT, &b.0, &a.0),
            None => ctx.compare(CMP_GT, &a.0, &b.0),
        }
    };
    try_sort_by(&mut keyed, &mut greater)?;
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
