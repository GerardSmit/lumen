//! Collections whose keys and searched values compare by the roles of their class or by callables of
//! the table, and the list, map and set operations that need them.
use super::*;

#[inline(never)]
pub(super) fn call(ctx: &Context, id: Intrinsic, args: &[Value]) -> Res<Value> {
    use Intrinsic as I;
    match id {
        I::TableKeying => keying(ctx, args),
        I::SetInsert => {
            let (set, value) = (arg(args, 0), arg(args, 1));
            let had = ctx.contains(&set, &value)?;
            if !had { ctx.raw_set(&set, value, Value::bool(true))?; }
            Ok(Value::bool(!had))
        }
        I::MapInsert => {
            let (map, key) = (arg(args, 0), arg(args, 1));
            let had = ctx.contains(&map, &key)?;
            if !had { ctx.set(&map, key, arg(args, 2))?; }
            Ok(Value::bool(!had))
        }
        I::ListSearch => search(ctx, args),
        I::ListReplace => replace(ctx, args),
        I::ListBinarySearch => binary_search(ctx, args),
        I::TableGet => ctx.get(&arg(args, 0), &arg(args, 1)),
        I::TableSet => {
            ctx.set(&arg(args, 0), arg(args, 1), arg(args, 2))?;
            Ok(Value::NIL)
        }
        I::SetModify => modify(ctx, args),
        I::SetRelation => relation(ctx, args),
        I::MapContainsValue => {
            let needle = arg(args, 1);
            for v in drain(ctx, &ctx.iterate(&arg(args, 0), 0)?)? {
                if ctx.key_equal(&v, &needle)? { return Ok(Value::bool(true)); }
            }
            Ok(Value::bool(false))
        }
        I::TableRemoveIf => remove_if(ctx, args),
        I::ListCapacity => capacity(ctx, args),
        I::KeyHash => {
            let v = arg(args, 0);
            Ok(Value::int(match v.tag() {
                abi::INT32 | abi::BOOL => v.word().bits as i64,
                abi::INT => {
                    let n = v.word().bits as i64;
                    i64::from(n as i32 ^ (n >> 32) as i32)
                }
                abi::NUM | abi::FLOAT32 => {
                    let n = v.word().bits;
                    i64::from(n as i32 ^ (n >> 32) as i32)
                }
                _ => i64::from(ctx.key_hash(&v)? as i32),
            }))
        }
        I::KeyEqual => Ok(Value::bool(ctx.key_equal(&arg(args, 0), &arg(args, 1))?)),
        I::ListClearRange => {
            let list = arg(args, 0);
            let items = snapshot(ctx, &list)?;
            let (start, end) = range(ctx, items.len(), Some(int_arg(ctx, args, 1)?), Some(int_arg(ctx, args, 2)?))?;
            on_list(ctx, &list, |held| {
                for slot in &mut held[start..end] {
                    *slot = match slot.tag() {
                        abi::INT32 => Value::plain(abi::Word::int32(0)),
                        abi::INT => Value::int(0),
                        abi::NUM => Value::num(0.0),
                        abi::FLOAT32 => Value::plain(abi::Word::float32(0.0)),
                        abi::BOOL => Value::bool(false),
                        _ => Value::NIL,
                    };
                }
                Ok(())
            })?;
            Ok(Value::NIL)
        }
        I::ListSortPaired => sort_paired(ctx, args),
        I::ReuseSlots => {
            let table = arg(args, 0);
            let _ = table.with_table(|t| t.reuse_entries());
            Ok(Value::NIL)
        }
        I::UnitsDifference => {
            let text = |v: Value| ctx.text_of(&v).and_then(|t| t.str().map(String::from));
            let (Some(a), Some(b)) = (text(arg(args, 0)), text(arg(args, 1))) else { return ctx.bad_argument(1, "string", args.first()) };
            let (mut x, mut y) = (a.encode_utf16(), b.encode_utf16());
            let difference = loop {
                match (x.next(), y.next()) {
                    (Some(p), Some(q)) if p != q => break i64::from(p) - i64::from(q),
                    (Some(_), Some(_)) => {}
                    (Some(_), None) => break x.count() as i64 + 1,
                    (None, Some(_)) => break -(y.count() as i64 + 1),
                    (None, None) => break 0,
                }
            };
            Ok(Value::plain(abi::Word::int32(difference as i32)))
        }
        I::MapGetOrEmpty => {
            let (map, key) = (arg(args, 0), arg(args, 1));
            if ctx.contains(&map, &key)? { ctx.get(&map, &key) } else { sequence(ctx, Vec::new()) }
        }
        _ => ctx.raise(UNSUPPORTED),
    }
}

fn keying(ctx: &Context, args: &[Value]) -> Res<Value> {
    let table = arg(args, 0);
    let (hash, equal) = (arg(args, 1), arg(args, 2));
    let pair = if hash.is_nil() && equal.is_nil() { Value::NIL } else { ctx.new_list(abi::LIST, alloc::vec![hash, equal])? };
    match table.with_table(|t| t.dictionary().then(|| core::mem::replace(&mut t.keys, pair))) {
        Some(Some(old)) => drop(old),
        Some(None) => return ctx.exhausted(),
        None => return ctx.bad_argument(1, "table", args.first()),
    }
    Ok(table)
}

/// The range `first` and `count` name inside `len` elements, `count` defaulting to the rest.
fn range(ctx: &Context, len: usize, first: Option<i64>, count: Option<i64>) -> Res<(usize, usize)> {
    let Some(start) = usize::try_from(first.unwrap_or(0)).ok().filter(|s| *s <= len) else { return ctx.raise(BOUNDS) };
    let end = match count {
        None => len,
        Some(c) => match usize::try_from(c).ok().and_then(|c| start.checked_add(c)).filter(|e| *e <= len) {
            Some(e) => e,
            None => return ctx.raise(BOUNDS),
        },
    };
    Ok((start, end))
}

fn search(ctx: &Context, args: &[Value]) -> Res<Value> {
    let items = snapshot(ctx, &arg(args, 0))?;
    let needle = arg(args, 1);
    let (start, end) = range(ctx, items.len(), opt_int(ctx, args, 2)?, opt_int(ctx, args, 3)?)?;
    let last = match opt(args, 4) { Some(v) => ctx.truthy(v)?, None => false };
    let mut found = -1i64;
    let mut visit = |p: usize| -> Res<bool> {
        let hit = ctx.key_equal(&items[p], &needle)?;
        if hit { found = p as i64; }
        Ok(hit)
    };
    if last {
        for p in (start..end).rev() { if visit(p)? { break; } }
    } else {
        for p in start..end { if visit(p)? { break; } }
    }
    Ok(int_out(ctx, found))
}

fn replace(ctx: &Context, args: &[Value]) -> Res<Value> {
    let list = arg(args, 0);
    let (index, delete) = (int_arg(ctx, args, 1)?, int_arg(ctx, args, 2)?);
    let more = match opt(args, 3) { Some(v) => snapshot(ctx, v)?, None => Vec::new() };
    let (Ok(index), Ok(delete)) = (usize::try_from(index), usize::try_from(delete)) else { return ctx.raise(BOUNDS) };
    let removed = on_list(ctx, &list, |items| {
        let Some(stop) = index.checked_add(delete).filter(|s| *s <= items.len()) else { return ctx.raise(BOUNDS) };
        let mut removed = Vec::new();
        reserve(ctx, &mut removed, delete)?;
        reserve(ctx, items, more.len())?;
        removed.extend(items.splice(index..stop, more));
        Ok(removed)
    })?;
    sequence(ctx, removed)
}

fn binary_search(ctx: &Context, args: &[Value]) -> Res<Value> {
    let items = snapshot(ctx, &arg(args, 0))?;
    let (start, end) = range(ctx, items.len(), Some(int_arg(ctx, args, 1)?), Some(int_arg(ctx, args, 2)?))?;
    let (needle, compare) = (arg(args, 3), arg(args, 4));
    let (mut low, mut high) = (start as i64, end as i64 - 1);
    while low <= high {
        let mid = low + ((high - low) >> 1);
        let item = &items[mid as usize];
        let order = if compare.is_nil() {
            if ctx.compare(CMP_LT, item, &needle)? { -1.0 } else if ctx.compare(CMP_GT, item, &needle)? { 1.0 } else { 0.0 }
        } else {
            let r = ctx.call_free(&compare, alloc::vec![item.clone(), needle.clone()])?;
            ctx.to_num(&r)?
        };
        if order == 0.0 { return Ok(int_out(ctx, mid)); }
        if order < 0.0 { low = mid + 1 } else { high = mid - 1 }
    }
    Ok(int_out(ctx, !low))
}

/// A set with the keying of `like` that holds `items`.
fn keyed_like(ctx: &Context, like: &Value, items: Vec<Value>) -> Res<Value> {
    let set = ctx.new_list(abi::SET, Vec::new())?;
    let keys = like.read_table(|t| t.keys.clone()).unwrap_or(Value::NIL);
    if !keys.is_nil() { drop(set.with_table(|t| core::mem::replace(&mut t.keys, keys))); }
    for v in items {
        if !ctx.contains(&set, &v)? { ctx.raw_set(&set, v, Value::bool(true))?; }
    }
    Ok(set)
}

fn modify(ctx: &Context, args: &[Value]) -> Res<Value> {
    let set = arg(args, 0);
    if set.table_kind() != Some(abi::SET) { return ctx.bad_argument(1, "set", args.first()); }
    let op = int_arg(ctx, args, 2)?;
    let other = keyed_like(ctx, &set, snapshot(ctx, &arg(args, 1))?)?;
    let theirs = snapshot(ctx, &other)?;
    match op {
        0 => {
            for v in theirs {
                if !ctx.contains(&set, &v)? { ctx.raw_set(&set, v, Value::bool(true))?; }
            }
        }
        1 | 2 => {
            for v in snapshot(ctx, &set)? {
                if ctx.contains(&other, &v)? != (op == 1) { ctx.remove(&set, &v)?; }
            }
        }
        3 => {
            let before = keyed_like(ctx, &set, snapshot(ctx, &set)?)?;
            for v in theirs {
                if ctx.contains(&before, &v)? {
                    ctx.remove(&set, &v)?;
                } else {
                    ctx.raw_set(&set, v, Value::bool(true))?;
                }
            }
        }
        _ => return ctx.raise(UNSUPPORTED),
    }
    Ok(Value::NIL)
}

fn relation(ctx: &Context, args: &[Value]) -> Res<Value> {
    let set = arg(args, 0);
    if set.table_kind() != Some(abi::SET) { return ctx.bad_argument(1, "set", args.first()); }
    let op = int_arg(ctx, args, 2)?;
    let other = keyed_like(ctx, &set, snapshot(ctx, &arg(args, 1))?)?;
    let (ours, theirs) = (snapshot(ctx, &set)?, snapshot(ctx, &other)?);
    let within = |side: &[Value], target: &Value| -> Res<bool> {
        for v in side {
            if !ctx.contains(target, v)? { return Ok(false); }
        }
        Ok(true)
    };
    let answer = match op {
        0 => within(&ours, &other)?,
        1 => ours.len() < theirs.len() && within(&ours, &other)?,
        2 => within(&theirs, &set)?,
        3 => theirs.len() < ours.len() && within(&theirs, &set)?,
        4 => {
            let mut any = false;
            for v in &ours {
                if ctx.contains(&other, v)? { any = true; break; }
            }
            any
        }
        5 => ours.len() == theirs.len() && within(&ours, &other)?,
        _ => return ctx.raise(UNSUPPORTED),
    };
    Ok(Value::bool(answer))
}

fn remove_if(ctx: &Context, args: &[Value]) -> Res<Value> {
    let (table, predicate) = (arg(args, 0), arg(args, 1));
    let items = snapshot(ctx, &table)?;
    let (mut keep, mut doomed) = (Vec::new(), Vec::new());
    for v in items {
        let verdict = ctx.call_free(&predicate, alloc::vec![v.clone()])?;
        if ctx.truthy(&verdict)? { ctx.push(&mut doomed, v)?; } else { ctx.push(&mut keep, v)?; }
    }
    let removed = doomed.len();
    if table.table_kind() == Some(abi::LIST) {
        let old = on_list(ctx, &table, |items| Ok(core::mem::replace(items, keep)))?;
        drop(old);
    } else {
        for v in doomed { ctx.remove(&table, &v)?; }
    }
    Ok(int_out(ctx, removed as i64))
}

fn capacity(ctx: &Context, args: &[Value]) -> Res<Value> {
    let list = arg(args, 0);
    let wanted = opt_int(ctx, args, 1)?;
    let outcome = list.with_table(|t| {
        if t.kind != abi::LIST { return None; }
        if let Some(c) = wanted {
            let len = t.items.len();
            let c = usize::try_from(c).ok().filter(|c| *c >= len)?;
            if c > t.items.capacity() {
                if t.items.try_reserve_exact(c - len).is_err() { return Some(Err(())); }
            } else {
                t.items.shrink_to(c);
            }
        }
        Some(Ok(t.items.capacity()))
    }).flatten();
    match outcome {
        Some(Ok(n)) => Ok(int_out(ctx, n as i64)),
        Some(Err(())) => ctx.exhausted(),
        None => ctx.raise(BOUNDS),
    }
}

fn sort_paired(ctx: &Context, args: &[Value]) -> Res<Value> {
    let (keys, items, compare) = (arg(args, 0), arg(args, 1), arg(args, 2));
    let mut pairs: Vec<(Value, Value)> = Vec::new();
    let key_list = snapshot(ctx, &keys)?;
    let item_list = if items.is_nil() { key_list.clone() } else { snapshot(ctx, &items)? };
    if item_list.len() < key_list.len() { return ctx.raise(BOUNDS); }
    reserve(ctx, &mut pairs, key_list.len())?;
    for (k, v) in key_list.into_iter().zip(item_list) { pairs.push((k, v)); }
    let before = |a: &Value, b: &Value| -> Res<bool> {
        if compare.is_nil() { return ctx.compare(CMP_LT, a, b); }
        let r = ctx.call_free(&compare, alloc::vec![a.clone(), b.clone()])?;
        Ok(ctx.to_num(&r)? < 0.0)
    };
    let mut width = 1;
    while width < pairs.len() {
        let mut merged: Vec<(Value, Value)> = Vec::new();
        reserve(ctx, &mut merged, pairs.len())?;
        let mut at = 0;
        while at < pairs.len() {
            let (mid, end) = ((at + width).min(pairs.len()), (at + 2 * width).min(pairs.len()));
            let (mut i, mut j) = (at, mid);
            while i < mid && j < end {
                if before(&pairs[j].0, &pairs[i].0)? { merged.push(pairs[j].clone()); j += 1 } else { merged.push(pairs[i].clone()); i += 1 }
            }
            merged.extend_from_slice(&pairs[i..mid]);
            merged.extend_from_slice(&pairs[j..end]);
            at = end;
        }
        pairs = merged;
        width *= 2;
    }
    let (sorted_keys, sorted_items): (Vec<Value>, Vec<Value>) = pairs.into_iter().unzip();
    on_list(ctx, &keys, |held| { for (slot, v) in held.iter_mut().zip(sorted_keys) { *slot = v; } Ok(()) })?;
    if !items.is_nil() {
        on_list(ctx, &items, |held| { for (slot, v) in held.iter_mut().zip(sorted_items) { *slot = v; } Ok(()) })?;
    }
    Ok(Value::NIL)
}
