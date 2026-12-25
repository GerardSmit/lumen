use super::*;

#[inline(never)]
pub(super) fn call(ctx: &Context, id: Intrinsic, args: &[Value]) -> Res<Value> {
    use Intrinsic as I;
    match id {
        I::SetAdd | I::SetFrom | I::FrozenSetFrom | I::SetUnion | I::SetIntersection | I::SetDifference
        | I::SetSymmetricDifference | I::SetIsSubset => sets(ctx, id, args),
        I::MapGet | I::MapGetOr | I::MapTryGet | I::MapHas | I::MapSize | I::MapKeys | I::MapValues
        | I::MapEntries | I::MapCopy | I::MapFrom => read(ctx, id, args),
        I::MapSet | I::MapDelete | I::MapClear | I::MapForEach | I::MapPop | I::MapUpdate
        | I::MapSetDefault => write(ctx, id, args),
        I::MapVisit | I::MapVisitSequence | I::MapMaxIndex => visit(ctx, id, args),
        _ => ctx.raise(UNSUPPORTED),
    }
}

fn visit(ctx: &Context, id: Intrinsic, args: &[Value]) -> Res<Value> {
    use Intrinsic as I;
    let m = arg(args, 0);
    if id == I::MapMaxIndex {
        let mut best = 0i64;
        for (key, _) in pairs(ctx, &m)? {
            if let Some(n) = key.as_index() { best = best.max(n); }
        }
        return Ok(int_out(ctx, best));
    }
    let entries = if id == I::MapVisit {
        pairs(ctx, &m)?
    } else {
        let mut out = Vec::new();
        for i in 1..=border(ctx, &m)? {
            let key = int_out(ctx, i as i64);
            let value = ctx.get(&m, &key)?;
            ctx.push(&mut out, (key, value))?;
        }
        out
    };
    let function = arg(args, 1);
    for (key, value) in entries {
        let result = ctx.call_free(&function, alloc::vec![key, value])?;
        if !result.is_nil() { return Ok(result); }
    }
    Ok(Value::NIL)
}

/// The key and value of one entry as an iterator yields it.
pub(super) fn entry(ctx: &Context, v: &Value) -> Res<(Value, Value)> {
    let two = with_items(v, |items| (items.len() >= 2).then(|| (items[0].clone(), items[1].clone()))).flatten();
    match two {
        Some(pair) => Ok(pair),
        None if ctx.rules().has(Rules::ITERABLES_ONLY) => {
            if is_primitive(ctx, v) { return ctx.raise_with(TYPE, abi::MSG_ENTRY, alloc::vec![ctx.display_plain(v, false).unwrap_or_default()]); }
            Ok((ctx.get(v, &index_out(ctx, 0))?, ctx.get(v, &index_out(ctx, 1))?))
        }
        None => {
            let mut values = ctx.collect(v)?.into_iter();
            match (values.next(), values.next()) {
                (Some(k), Some(v)) => Ok((k, v)),
                _ => ctx.raise(TYPE),
            }
        }
    }
}

/// The entries of a map, or the pairs of any other iterable.
pub(super) fn pairs(ctx: &Context, v: &Value) -> Res<Vec<(Value, Value)>> {
    let items = if matches!(v.table_kind(), Some(abi::MAP | abi::OBJECT)) {
        drain(ctx, &ctx.iterate_own(v, 2)?)?
    } else {
        members(ctx, v)?
    };
    let mut out = Vec::new();
    reserve(ctx, &mut out, items.len())?;
    for item in &items { out.push(entry(ctx, item)?); }
    Ok(out)
}

fn new_empty(ctx: &Context, kind: u32) -> Res<Value> {
    ctx.new_list(kind, Vec::new())
}

fn add(ctx: &Context, set: &Value, v: Value) -> Res<()> {
    ctx.raw_set(set, v, Value::bool(true))
}

fn new_set(ctx: &Context, items: Vec<Value>) -> Res<Value> {
    let set = new_empty(ctx, abi::SET)?;
    for v in items { add(ctx, &set, v)?; }
    Ok(set)
}

/// The values of an iterable. A missing or empty argument has none.
fn members(ctx: &Context, v: &Value) -> Res<Vec<Value>> {
    if v.tag() <= abi::HOLE { Ok(Vec::new()) } else { snapshot(ctx, v) }
}

fn as_set(ctx: &Context, v: &Value) -> Res<Value> {
    if v.table_kind() == Some(abi::SET) { Ok(v.clone()) } else { new_set(ctx, snapshot(ctx, v)?) }
}

/// The keys, values or pairs of a map: a live iterator in a language whose iterators answer with
/// records, which also tells a program that steps one by hand when it ends, or else a list.
fn entries_of(ctx: &Context, map: &Value, mode: u32) -> Res<Value> {
    let entries = ctx.iterate(map, mode)?;
    if ctx.rules().has(Rules::ITERATOR_RECORDS) { return Ok(entries); }
    sequence(ctx, drain(ctx, &entries)?)
}

#[inline(never)]
fn read(ctx: &Context, id: Intrinsic, args: &[Value]) -> Res<Value> {
    use Intrinsic as I;
    let m = arg(args, 0);
    match id {
        I::MapGet | I::MapGetOr => match ctx.raw_get(&m, &arg(args, 1))? {
            Some(v) => Ok(unhole(v)),
            None => Ok(arg(args, 2)),
        },
        I::MapTryGet => {
            let found = ctx.raw_get(&m, &arg(args, 1))?;
            give_all(ctx, [Value::bool(found.is_some()), found.map_or(Value::NIL, unhole)])
        }
        I::MapHas => Ok(Value::bool(ctx.contains(&m, &arg(args, 1))?)),
        I::MapSize => Ok(int_out(ctx, ctx.length(&m)? as i64)),
        I::MapKeys => entries_of(ctx, &m, 1),
        I::MapValues => entries_of(ctx, &m, 0),
        I::MapEntries => entries_of(ctx, &m, 2),
        I::MapCopy => {
            if m.table_kind() == Some(abi::SET) { return new_set(ctx, snapshot(ctx, &m)?); }
            let copy = new_empty(ctx, abi::MAP)?;
            for (k, v) in pairs(ctx, &m)? { ctx.raw_set(&copy, k, v)?; }
            Ok(copy)
        }
        I::MapFrom => {
            let map = new_empty(ctx, abi::MAP)?;
            if args.is_empty() { return Ok(map); }
            let iterates = ctx.rules().has(Rules::ITERABLES_ONLY) && !m.is_empty() || ctx.hook(&m, Hook::Iterate).is_some();
            if m.table_kind() != Some(abi::MAP) && iterates {
                for item in snapshot(ctx, &m)? {
                    let (k, v) = entry(ctx, &item)?;
                    ctx.raw_set(&map, k, v)?;
                }
            } else {
                for (k, v) in pairs(ctx, &m)? { ctx.raw_set(&map, k, v)?; }
            }
            Ok(map)
        }
        _ => ctx.raise(UNSUPPORTED),
    }
}

#[inline(never)]
fn write(ctx: &Context, id: Intrinsic, args: &[Value]) -> Res<Value> {
    use Intrinsic as I;
    let m = arg(args, 0);
    if m.table_kind().is_none() { return ctx.bad_argument(1, "table", args.first()); }
    match id {
        I::MapSet => {
            ctx.set(&m, arg(args, 1), arg(args, 2))?;
            Ok(m)
        }
        I::MapDelete => Ok(Value::bool(ctx.remove(&m, &arg(args, 1))?.is_some())),
        I::MapClear => {
            for k in drain(ctx, &ctx.iterate(&m, 1)?)? { ctx.remove(&m, &k)?; }
            give(ctx, Vec::new())
        }
        I::MapForEach => {
            let f = arg(args, 1);
            // The key of a member of a set is the member.
            let entries: Vec<(Value, Value)> = if m.table_kind() == Some(abi::SET) {
                snapshot(ctx, &m)?.into_iter().map(|v| (v.clone(), v)).collect()
            } else {
                pairs(ctx, &m)?
            };
            for (k, v) in entries { call_with(ctx, &f, &[v, k, m.clone()])?; }
            Ok(Value::NIL)
        }
        I::MapPop => match ctx.remove(&m, &arg(args, 1))? {
            Some(v) => Ok(unhole(v)),
            None => match args.get(2) {
                Some(d) => Ok(d.clone()),
                None if ctx.rules().has(Rules::MISSING_THROWS) => ctx.raise(MISSING),
                None => Ok(Value::NIL),
            },
        },
        I::MapUpdate => {
            for (k, v) in pairs(ctx, &arg(args, 1))? { ctx.set(&m, k, v)?; }
            Ok(m)
        }
        I::MapSetDefault => {
            let key = arg(args, 1);
            if let Some(v) = ctx.raw_get(&m, &key)? { return Ok(unhole(v)); }
            let default = arg(args, 2);
            ctx.set(&m, key, default.clone())?;
            Ok(default)
        }
        _ => ctx.raise(UNSUPPORTED),
    }
}

#[inline(never)]
fn sets(ctx: &Context, id: Intrinsic, args: &[Value]) -> Res<Value> {
    use Intrinsic as I;
    let a = arg(args, 0);
    match id {
        I::SetAdd => {
            for v in args.iter().skip(1) { add(ctx, &a, v.clone())?; }
            Ok(a)
        }
        I::SetFrom => new_set(ctx, members(ctx, &a)?),
        I::FrozenSetFrom => {
            let set = new_set(ctx, members(ctx, &a)?)?;
            set.with_table(|t| t.freeze());
            Ok(set)
        }
        I::SetUnion => {
            let out = new_set(ctx, snapshot(ctx, &a)?)?;
            for other in args.iter().skip(1) {
                for v in snapshot(ctx, other)? { add(ctx, &out, v)?; }
            }
            Ok(out)
        }
        I::SetIntersection | I::SetDifference => {
            let keep = id == I::SetIntersection;
            let mut items = snapshot(ctx, &a)?;
            for other in args.iter().skip(1) {
                let other = as_set(ctx, other)?;
                let mut kept = Vec::new();
                for v in items {
                    if ctx.contains(&other, &v)? == keep { ctx.push(&mut kept, v)?; }
                }
                items = kept;
            }
            new_set(ctx, items)
        }
        I::SetSymmetricDifference => {
            let b = arg(args, 1);
            let (left, right) = (as_set(ctx, &a)?, as_set(ctx, &b)?);
            let out = new_empty(ctx, abi::SET)?;
            for v in snapshot(ctx, &left)? {
                if !ctx.contains(&right, &v)? { add(ctx, &out, v)?; }
            }
            for v in snapshot(ctx, &right)? {
                if !ctx.contains(&left, &v)? { add(ctx, &out, v)?; }
            }
            Ok(out)
        }
        I::SetIsSubset => {
            let other = as_set(ctx, &arg(args, 1))?;
            for v in snapshot(ctx, &a)? {
                if !ctx.contains(&other, &v)? { return Ok(Value::bool(false)); }
            }
            Ok(Value::bool(true))
        }
        _ => ctx.raise(UNSUPPORTED),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::managed::dynamic::image::tests::with_names;

    #[test]
    fn maps_are_made_from_iterables_of_objects() {
        let rules = Rules::new(crate::aot_abi::ZERO_BASED, crate::aot_abi::UTF16, abi::NumberFormat::Shortest)
            .with(Rules::TEXT_KEYS).with(Rules::FIELDS_ARE_KEYS).with(Rules::PROTOTYPE_FIELD).with(Rules::DOUBLE_NUMBERS)
            .with(Rules::SPARSE_LISTS).with(Rules::ITERABLES_ONLY);
        with_names(rules, &[], |ctx| {
            let make = |id: Intrinsic, v: &Value| call(ctx, id, core::slice::from_ref(v));
            let object = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            for v in [object.clone(), Value::num(1.0), Value::bool(true)] {
                for id in [Intrinsic::MapFrom, Intrinsic::SetFrom] {
                    assert!(make(id, &v).is_err());
                    assert_eq!(ctx.pending.take(), abi::NOT_ITERABLE);
                }
            }
            for v in [Value::NIL, Value::NULL] { assert_eq!(ctx.length(&make(Intrinsic::MapFrom, &v).unwrap()).unwrap(), 0); }
            let short = ctx.new_list(abi::LIST, alloc::vec![Value::num(7.0)]).unwrap();
            ctx.set_field(&object, &ctx.new_text("0").unwrap(), Value::num(8.0)).unwrap();
            ctx.set_field(&object, &ctx.new_text("1").unwrap(), Value::num(9.0)).unwrap();
            let entries = ctx.new_list(abi::LIST, alloc::vec![short, object]).unwrap();
            let map = make(Intrinsic::MapFrom, &entries).unwrap();
            assert!(ctx.raw_get(&map, &Value::num(7.0)).unwrap().unwrap().is_nil());
            assert_eq!(ctx.raw_get(&map, &Value::num(8.0)).unwrap().unwrap().as_num(), Some(9.0));
            let numbers = ctx.new_list(abi::LIST, alloc::vec![Value::num(1.0)]).unwrap();
            assert!(make(Intrinsic::MapFrom, &numbers).is_err());
            assert_eq!(ctx.pending.take(), TYPE);
        });
    }
}
