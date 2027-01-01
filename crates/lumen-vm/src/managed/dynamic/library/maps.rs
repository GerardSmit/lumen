use super::*;

#[cfg_attr(not(feature = "aot-specialize"), inline(never))]
#[cfg(feature = "aot-lib-maps")]
#[cfg_attr(feature = "aot-specialize", inline(always))]
pub(super) fn call(ctx: &Context, id: Intrinsic, args: &[Value]) -> Res<Value> {
    use Intrinsic as I;
    match id {
        I::SetAdd | I::SetFrom | I::FrozenSetFrom | I::SetUnion | I::SetIntersection | I::SetDifference
        | I::SetSymmetricDifference | I::SetIsSubset | I::SetIsSuperset | I::SetIsDisjoint => sets(ctx, id, args),
        I::MapGet | I::MapGetOr | I::MapTryGet | I::MapHas | I::MapSize | I::MapKeys | I::MapValues
        | I::MapEntries | I::MapCopy | I::MapFrom => read(ctx, id, args),
        I::MapSet | I::MapDelete | I::MapClear | I::MapForEach | I::MapPop | I::MapUpdate
        | I::MapSetDefault => write(ctx, id, args),
        I::MapVisit | I::MapVisitSequence | I::MapMaxIndex => visit(ctx, id, args),
        _ => ctx.raise(UNSUPPORTED),
    }
}

impl Context {
    /// Do what the method `id` of the map or set `on` does, when `on` is of `kinds`, finds the methods of the
    /// library and that calls nothing of the program: 2 when it answers yes, else 1. 0, with nothing changed,
    /// when the call has to do it.
    pub(in crate::managed::dynamic) fn entry_edit(&self, id: u32, kinds: crate::kind::Kinds, on: &Value, key: &Value, value: &Value) -> u32 {
        use Intrinsic as I;
        const HAS: u32 = I::MapHas as u32;
        const DELETE: u32 = I::MapDelete as u32;
        const SET: u32 = I::MapSet as u32;
        const ADD: u32 = I::SetAdd as u32;
        const CLEAR: u32 = I::MapClear as u32;
        match id {
            HAS => self.entry_has(kinds, on, key),
            SET => self.entry_store(I::MapSet, kinds, on, key, value),
            DELETE => self.entry_remove(kinds, on, key),
            ADD => self.entry_store(I::SetAdd, kinds, on, key, &Value::bool(true)),
            CLEAR => u32::from(self.t_finds_library(on, kinds, I::MapClear) && self.t_quick_clear(on)),
            _ => 0,
        }
    }

    // One function for each, so that none saves the registers that another needs.
    #[inline(never)]
    fn entry_has(&self, kinds: crate::kind::Kinds, on: &Value, key: &Value) -> u32 {
        #[cfg(target_pointer_width = "64")]
        if let Some(found) = self.t_probe(key).and_then(|k| self.t_ready_entry(on, k, kinds, key.is_text(), |v| v.is_some())) { return 1 + u32::from(found); }
        self.t_library_entry(on, key, (kinds, Intrinsic::MapHas), Some(Hook::Contains), |v| v.is_some()).map_or(0, |found| 1 + u32::from(found))
    }

    #[inline(never)]
    fn entry_store(&self, id: Intrinsic, kinds: crate::kind::Kinds, on: &Value, key: &Value, value: &Value) -> u32 {
        #[cfg(target_pointer_width = "64")]
        if let Some(old) = self.t_probe(key).and_then(|k| self.t_ready_store(on, k, value, kinds)) { drop(old); return 1; }
        let old = self.t_checked_store(on, key, value, Some((kinds, id)));
        // What was there goes when nothing looks at the arguments any more.
        u32::from(old.is_some())
    }

    #[inline(never)]
    fn entry_remove(&self, kinds: crate::kind::Kinds, on: &Value, key: &Value) -> u32 {
        #[cfg(target_pointer_width = "64")]
        if let Some(found) = self.t_probe(key).and_then(|k| self.t_ready_remove(on, k, kinds)) { return 1 + u32::from(found); }
        self.t_checked_remove(on, key, Some(kinds)).map_or(0, |found| 1 + u32::from(found))
    }

    /// Run the method of a map or set in register 1 on the receiver in register 0 and the arguments
    /// from register 2, when that calls nothing of the program. The caller matched the number of
    /// arguments. False, with nothing changed, when the general call has to do it.
    pub(in crate::managed::dynamic) fn entry_method(&self, r: &Regs, c: u32) -> bool {
        use Intrinsic as I;
        let want = c & (abi::RECEIVER - 1);
        let native = r.word(1);
        if native.tag != abi::NATIVE || c & abi::RECEIVER == 0 || !matches!(want, 1 | 2) { return false; }
        let is = |id: I| native.bits == abi::NATIVE_METHOD | id as u64;
        let changes = |old: Option<Value>| {
            // Letting go of what was there may run guest code, so no register is borrowed here.
            let on = old.is_some().then(|| r.get(0));
            drop(old);
            on
        };
        let value = if is(I::MapGet) {
            r.peek(0, |on| r.peek(2, |k| self.t_quick_entry(on, k, |v| v.cloned()))).map(|v| v.map_or(Value::NIL, unhole))
        } else if is(I::MapHas) {
            r.peek(0, |on| r.peek(2, |k| self.t_quick_has(on, k))).map(Value::bool)
        } else if is(I::MapSet) {
            changes(r.peek(0, |on| r.peek(2, |k| r.peek(3, |v| self.t_quick_set(on, k, v)))))
        } else if is(I::SetAdd) {
            changes(r.peek(0, |on| r.peek(2, |v| self.t_quick_store(on, v, &Value::bool(true)))))
                .map(|on| if self.rules().has(Rules::NIL_MUTATORS) { Value::NIL } else { on })
        } else if is(I::MapDelete) {
            r.peek(0, |on| r.peek(2, |k| self.t_quick_remove(on, k)))
                .map(|found| if self.rules().has(Rules::NIL_MUTATORS) { Value::NIL } else { Value::bool(found) })
        } else {
            None
        };
        let Some(value) = value else { return false };
        r.set(1, if want == 2 { value } else { Value::NIL });
        true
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
    if entries.len() > 1 {
        let all = ctx.repeated(&function, &Value::NIL, 2, |calls| {
            for (key, value) in &entries {
                let result = calls.call(&[key, value])?;
                if !result.is_nil() { return Ok(result); }
            }
            Ok(Value::NIL)
        });
        if let Some(done) = all { return done; }
    }
    for (key, value) in entries {
        let result = ctx.call_free(&function, alloc::vec![key, value])?;
        if !result.is_nil() { return Ok(result); }
    }
    Ok(Value::NIL)
}

/// The key and value of one entry as an iterator yields it.
pub(super) fn entry(ctx: &Context, v: &Value) -> Res<(Value, Value)> {
    let two = read_items(v, |items| (items.len() >= 2).then(|| (items[0].clone(), items[1].clone()))).flatten();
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
    if let Some(fields) = ctx.t_plain_fields(v) { return fields; }
    if let Some(pairs) = hashed_pairs(ctx, v)? { return Ok(pairs); }
    let items = match v.table_kind() {
        Some(abi::MAP) => drain(ctx, &ctx.iterate(v, 2)?)?,
        Some(abi::OBJECT) => drain(ctx, &ctx.iterate_own(v, 2)?)?,
        _ => members(ctx, v)?,
    };
    let mut out = Vec::new();
    reserve(ctx, &mut out, items.len())?;
    for item in &items { out.push(entry(ctx, item)?); }
    Ok(out)
}

/// The entries of a map without a sequence part, without making a pair of each. None when an iterator
/// has to give them.
fn hashed_pairs(ctx: &Context, map: &Value) -> Res<Option<Vec<(Value, Value)>>> {
    if map.read_table(|t| t.kind == abi::MAP && t.items.is_empty()) != Some(true) { return Ok(None); }
    let mut out: Vec<(Value, Value)> = Vec::new();
    let mut last = Value::NIL;
    loop {
        match ctx.t_next_pair(map, &last)? {
            // The search for the next entry starts over at NIL, so that as a key ends this.
            Some(Some((key, _))) if key.is_nil() => return Ok(None),
            Some(Some((key, value))) => {
                last = key.clone();
                ctx.push(&mut out, (key, value))?;
            }
            Some(None) => return Ok(Some(out)),
            None => return Ok(None),
        }
    }
}

/// Store an entry of a map or set by the default rules.
fn put(ctx: &Context, on: &Value, key: Value, value: Value) -> Res<()> {
    match ctx.t_quick_store(on, &key, &value) {
        Some(old) => { drop(old); Ok(()) }
        None => ctx.raw_set(on, key, value),
    }
}

fn holds(ctx: &Context, set: &Value, v: &Value) -> Res<bool> {
    match ctx.t_quick_has(set, v) { Some(found) => Ok(found), None => ctx.contains(set, v) }
}

pub(super) fn assign(ctx: &Context, on: &Value, key: Value, value: Value) -> Res<()> {
    if on.collection_fields().is_some() { put(ctx, on, key, value) } else { ctx.set(on, key, value) }
}

fn add(ctx: &Context, set: &Value, v: Value) -> Res<()> {
    put(ctx, set, v, Value::bool(true))
}

fn new_set(ctx: &Context, items: Vec<Value>) -> Res<Value> {
    let set = ctx.new_collection(abi::SET)?;
    let stored = add_all(ctx, &set, &items);
    for v in items.into_iter().skip(stored) { add(ctx, &set, v)?; }
    Ok(set)
}

/// Add elements to a new set as long as that needs nothing but the set: how many that are.
fn add_all(ctx: &Context, set: &Value, items: &[Value]) -> usize {
    let there = Value::bool(true);
    ctx.t_store_all(set, items.iter().map(|v| (v, &there)))
}

/// A set of what iterating `v` gives.
fn set_from(ctx: &Context, v: &Value) -> Res<Value> {
    if !ctx.steps_plainly(v) { return new_set(ctx, members(ctx, v)?); }
    if v.table_kind() == Some(abi::SET) {
        if let Some(copy) = ctx.t_copy_entries(v) { return copy; }
    }
    let set = ctx.new_collection(abi::SET)?;
    let stored = read_items(v, |items| add_all(ctx, &set, items)).unwrap_or(0);
    if read_items(v, |items| items.len()) == Some(stored) { return Ok(set); }
    for v in members(ctx, v)?.into_iter().skip(stored) { add(ctx, &set, v)?; }
    Ok(set)
}

/// The values of an iterable. A missing or empty argument has none.
fn members(ctx: &Context, v: &Value) -> Res<Vec<Value>> {
    if v.tag() <= abi::HOLE { Ok(Vec::new()) } else { iterated(ctx, v) }
}

fn as_set(ctx: &Context, v: &Value) -> Res<Value> {
    if v.table_kind() == Some(abi::SET) { Ok(v.clone()) } else { new_set(ctx, elements(ctx, v)?) }
}

/// The elements a set operation takes from its other operand: of a map its keys.
fn elements(ctx: &Context, v: &Value) -> Res<Vec<Value>> {
    if v.table_kind() == Some(abi::MAP) { drain(ctx, &ctx.iterate(v, 1)?) } else { snapshot(ctx, v) }
}

/// The keys, values or pairs of a map: a live iterator in a language whose iterators answer with
/// records, which also tells a program that steps one by hand when it ends, or else a list.
fn entries_of(ctx: &Context, map: &Value, mode: u32) -> Res<Value> {
    if ctx.rules().has(Rules::ITERATOR_RECORDS) {
        // What iterates the map can be a function that calls this one.
        return match ctx.iterate_entries(map, mode)? { Some(entries) => Ok(entries), None => ctx.iterate(map, mode) };
    }
    let entries = ctx.iterate(map, mode)?;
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
            let copy = ctx.new_collection(abi::MAP)?;
            for (k, v) in pairs(ctx, &m)? { put(ctx, &copy, k, v)?; }
            Ok(copy)
        }
        I::MapFrom => {
            if m.table_kind() == Some(abi::MAP) && ctx.steps_plainly(&m) {
                if let Some(copy) = ctx.t_copy_entries(&m) { return copy; }
            }
            let map = ctx.new_collection(abi::MAP)?;
            if args.is_empty() { return Ok(map); }
            let iterates = ctx.rules().has(Rules::ITERABLES_ONLY) && !m.is_empty() || ctx.hook(&m, Hook::Iterate).is_some();
            // Another map is iterated like anything else, where the entries that gives are pairs.
            let another = m.table_kind() == Some(abi::MAP) && ctx.rules().has(Rules::ITERABLES_ONLY) && !ctx.steps_plainly(&m);
            if another || m.table_kind() != Some(abi::MAP) && iterates {
                let pair = |item: &Value| read_items(item, |two| Some((two.first()?.clone(), two.get(1)?.clone()))).flatten();
                let stored = if ctx.steps_plainly(&m) { read_items(&m, |items| ctx.t_store_all(&map, items.iter().map_while(pair))) } else { None };
                if stored.is_some() && read_items(&m, |items| items.len()) == stored { return Ok(map); }
                for item in iterated(ctx, &m)?.into_iter().skip(stored.unwrap_or(0)) {
                    let (k, v) = entry(ctx, &item)?;
                    put(ctx, &map, k, v)?;
                }
            } else {
                let pairs = pairs(ctx, &m)?;
                let stored = ctx.t_store_all(&map, pairs.iter().map(|(k, v)| (k, v)));
                for (k, v) in pairs.into_iter().skip(stored) { put(ctx, &map, k, v)?; }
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
            assign(ctx, &m, arg(args, 1), arg(args, 2))?;
            Ok(m)
        }
        I::MapDelete => Ok(Value::bool(ctx.remove(&m, &arg(args, 1))?.is_some())),
        I::MapClear => {
            if ctx.t_quick_clear(&m) { return give(ctx, Vec::new()); }
            for k in drain(ctx, &ctx.iterate(&m, 1)?)? {
                if ctx.t_quick_remove(&m, &k).is_none() { ctx.remove(&m, &k)?; }
            }
            give(ctx, Vec::new())
        }
        I::MapForEach => {
            let f = arg(args, 1);
            // Entries that the function adds or removes meanwhile count.
            if ctx.rules().has(Rules::LIVE_CALLBACK_ITEMS) {
                if let Some(it) = ctx.iterate_entries(&m, 2)? {
                    let walk = |visit: &dyn Fn(&Value, &Value) -> Res<Value>| -> Res<Value> {
                        while let Some(item) = ctx.advance(&it)? {
                            let (k, v) = entry(ctx, &item)?;
                            visit(&k, &v)?;
                        }
                        Ok(Value::NIL)
                    };
                    let given = super::accepted(ctx, &f, 3);
                    let all = ctx.repeated(&f, &Value::NIL, given, |calls| walk(&|k, v| calls.call(&[v, k, &m][..given])));
                    if let Some(done) = all { return done; }
                    return walk(&|k, v| call_with(ctx, &f, &[v.clone(), k.clone(), m.clone()]));
                }
            }
            // The key of a member of a set is the member.
            let entries: Vec<(Value, Value)> = if m.table_kind() == Some(abi::SET) {
                snapshot(ctx, &m)?.into_iter().map(|v| (v.clone(), v)).collect()
            } else {
                pairs(ctx, &m)?
            };
            if entries.len() > 1 {
                let given = super::accepted(ctx, &f, 3);
                let all = ctx.repeated(&f, &Value::NIL, given, |calls| {
                    for (k, v) in &entries { calls.call(&[v, k, &m][..given])?; }
                    Ok(Value::NIL)
                });
                if let Some(done) = all { return done; }
            }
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
            for (k, v) in pairs(ctx, &arg(args, 1))? { assign(ctx, &m, k, v)?; }
            Ok(m)
        }
        I::MapSetDefault => {
            let key = arg(args, 1);
            if let Some(v) = ctx.raw_get(&m, &key)? { return Ok(unhole(v)); }
            let default = arg(args, 2);
            assign(ctx, &m, key, default.clone())?;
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
        I::SetFrom => set_from(ctx, &a),
        I::FrozenSetFrom => {
            let set = new_set(ctx, members(ctx, &a)?)?;
            set.with_table(|t| t.freeze());
            Ok(set)
        }
        I::SetUnion => {
            let out = new_set(ctx, snapshot(ctx, &a)?)?;
            for other in args.iter().skip(1) {
                for v in elements(ctx, other)? { add(ctx, &out, v)?; }
            }
            Ok(out)
        }
        I::SetIntersection | I::SetDifference => {
            let keep = id == I::SetIntersection;
            let mut items = snapshot(ctx, &a)?;
            for other in args.iter().skip(1) {
                let mut other = as_set(ctx, other)?;
                let theirs = snapshot(ctx, &other)?;
                // What two sets have in common comes in the order of the smaller one.
                if keep && theirs.len() < items.len() {
                    other = new_set(ctx, items)?;
                    items = theirs;
                }
                let mut kept = Vec::new();
                for v in items {
                    if holds(ctx, &other, &v)? == keep { ctx.push(&mut kept, v)?; }
                }
                items = kept;
            }
            new_set(ctx, items)
        }
        I::SetSymmetricDifference => {
            let b = arg(args, 1);
            let (left, right) = (as_set(ctx, &a)?, as_set(ctx, &b)?);
            let out = ctx.new_collection(abi::SET)?;
            for v in snapshot(ctx, &left)? {
                if !holds(ctx, &right, &v)? { add(ctx, &out, v)?; }
            }
            for v in snapshot(ctx, &right)? {
                if !holds(ctx, &left, &v)? { add(ctx, &out, v)?; }
            }
            Ok(out)
        }
        I::SetIsSubset | I::SetIsSuperset | I::SetIsDisjoint => {
            let b = as_set(ctx, &arg(args, 1))?;
            let (some, all) = if id == I::SetIsSuperset { (&b, &a) } else { (&a, &b) };
            for v in snapshot(ctx, some)? {
                if holds(ctx, all, &v)? == (id == I::SetIsDisjoint) { return Ok(Value::bool(false)); }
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
    fn properties_survive_entry_changes_under_the_same_key() {
        let rules = Rules::FIELDS_ARE_KEYS.with(Rules::COLLECTION_FIELDS).with(Rules::PROTOTYPE_FIELD);
        with_names(rules, &["get"], |ctx| {
            let key = ctx.constant(0);
            for kind in [abi::MAP, abi::SET] {
                let on = ctx.new_collection(kind).unwrap();
                put(ctx, &on, key.clone(), Value::int(1)).unwrap();
                assert!(!ctx.has_own(&on, key).unwrap());
                assert!(ctx.field(&on, key).unwrap().is_nil());
                ctx.set_field(&on, key, Value::int(2)).unwrap();
                assert!(ctx.has_own(&on, key).unwrap());
                assert_eq!(ctx.t_field_keys(&on, false).unwrap().len(), 1);
                assign(ctx, &on, key.clone(), Value::int(3)).unwrap();
                assert_eq!(ctx.get(&on, key).unwrap().as_index(), Some(2));
                assert_eq!(ctx.raw_get(&on, key).unwrap().unwrap().as_index(), Some(3));
                assert_eq!(ctx.length(&on).unwrap(), 1);
                call(ctx, Intrinsic::MapClear, core::slice::from_ref(&on)).unwrap();
                assert_eq!(ctx.length(&on).unwrap(), 0);
                assert_eq!(ctx.field(&on, key).unwrap().as_index(), Some(2));
                put(ctx, &on, key.clone(), Value::int(4)).unwrap();
                assert!(ctx.remove_property(&on, key).unwrap());
                assert!(!ctx.has_own(&on, key).unwrap());
                assert_eq!(ctx.raw_get(&on, key).unwrap().unwrap().as_index(), Some(4));
            }
        });
    }

    #[test]
    fn register_map_stores_keep_uncommon_keys_out_of_properties() {
        let rules = Rules::FIELDS_ARE_KEYS.with(Rules::COLLECTION_FIELDS).with(Rules::DISTINCT_BIGINTS);
        with_names(rules, &[], |ctx| {
            let map = ctx.new_collection(abi::MAP).unwrap();
            let keys = [
                Value::bool(false), Value::NIL,
                #[cfg(feature = "aot-bigint")]
                ctx.integer_value(u64::MAX.into()).unwrap(),
            ];
            for (i, key) in keys.iter().enumerate() {
                let mut cells = [map.clone(), key.clone(), Value::int(i as i64)];
                // SAFETY: the cells outlive both calls.
                let r = unsafe { Regs::new(cells.as_mut_ptr().cast()) };
                let stored = ctx.quick_intrinsic(Intrinsic::MapSet, &r, &[0, 1, 2], None).unwrap().unwrap();
                assert!(stored.same(&map));
                let got = ctx.quick_intrinsic(Intrinsic::MapGet, &r, &[0, 1], None).unwrap().unwrap();
                assert_eq!(got.as_index(), Some(i as i64));
                assert!(!ctx.has_own(&map, key).unwrap());
            }
            assert_eq!(ctx.length(&map).unwrap(), keys.len());
        });
    }

    #[test]
    fn entries_stored_together_are_those_stored_one_after_the_other() {
        let rules = Rules::new(crate::aot_abi::ZERO_BASED, crate::aot_abi::UTF16, abi::NumberFormat::Shortest)
            .with(Rules::DOUBLE_NUMBERS).with(Rules::NUMERIC_KEYS_UNIFY).with(Rules::FIELDS_ARE_KEYS).with(Rules::COLLECTION_FIELDS);
        with_names(rules, &["a"], |ctx| {
            let object = ctx.new_list(abi::OBJECT, Vec::new()).unwrap();
            let mut entries: Vec<_> = [
                ctx.constant(0).clone(), Value::num(1.0), Value::num(-0.0), object.clone(), ctx.constant(0).clone(),
                Value::num(0.0), ctx.new_text("long enough to lie in the heap").unwrap(), object,
            ].into_iter().enumerate().map(|(i, key)| (key, Value::int(i as i64))).collect();
            entries.extend((0..40).map(|i| (Value::num(f64::from(i)), Value::NIL)));
            for kind in [abi::MAP, abi::SET] {
                let (one, all) = (ctx.new_collection(kind).unwrap(), ctx.new_collection(kind).unwrap());
                for (k, v) in &entries { put(ctx, &one, k.clone(), v.clone()).unwrap(); }
                assert_eq!(ctx.t_store_all(&all, entries.iter().map(|(k, v)| (k, v))), entries.len());
                let words = |on: &Value| on.read_table(|t| t.plain_entries().unwrap().map(|(k, v)| {
                    let Prop::Plain(v) = v else { panic!() };
                    (k.word(), v.word())
                }).collect::<Vec<_>>()).unwrap();
                assert_eq!(words(&one), words(&all));
                assert_eq!(ctx.length(&all).unwrap(), 43);
                // What has to be decided elsewhere ends it.
                let some = ctx.new_collection(kind).unwrap();
                let holed = [(Value::int(1), Value::int(1)), (Value::NIL, Value::int(2)), (Value::int(3), Value::int(3))];
                assert_eq!(ctx.t_store_all(&some, holed.into_iter()), 1);
                assert_eq!(ctx.length(&some).unwrap(), 1);
                // A copy has the same entries, and none of the fields.
                ctx.set_field(&all, ctx.constant(0), Value::int(5)).unwrap();
                let copy = ctx.t_copy_entries(&all).unwrap().unwrap();
                assert_eq!(words(&copy), words(&all));
                assert!(ctx.field(&copy, ctx.constant(0)).unwrap().is_nil());
                assert!(ctx.remove(&all, &Value::int(1)).unwrap().is_some());
                assert!(ctx.t_copy_entries(&all).is_none());
                assert_eq!((ctx.length(&all).unwrap(), ctx.length(&copy).unwrap()), (42, 43));
            }
        });
        with_names(Rules::NIL_REMOVES, &[], |ctx| {
            let map = ctx.new_list(abi::MAP, Vec::new()).unwrap();
            let entries = [(Value::int(100), Value::int(1)), (Value::int(100), Value::NIL)];
            assert_eq!(ctx.t_store_all(&map, entries.iter().map(|(k, v)| (k, v))), 1);
        });
    }

    #[test]
    fn a_map_from_a_list_stores_the_pairs_before_and_after_others() {
        let rules = Rules::ITERABLES_ONLY.with(Rules::FIELDS_ARE_KEYS).with(Rules::COLLECTION_FIELDS).with(Rules::PRIMITIVE_KEYS);
        with_names(rules, &[], |ctx| {
            let list = |items: Vec<Value>| ctx.new_list(abi::LIST, items).unwrap();
            let pair = |k: i64, v: i64| list(vec![Value::int(k), Value::int(v)]);
            let from = |items: Vec<Value>| call(ctx, Intrinsic::MapFrom, &[list(items)]);
            let read = |map: &Value| pairs(ctx, map).unwrap().iter().map(|(k, v)| (k.as_index(), v.as_index())).collect::<Vec<_>>();
            assert_eq!(read(&from(vec![pair(1, 2), pair(3, 4), pair(1, 5)]).unwrap()), [(Some(1), Some(5)), (Some(3), Some(4))]);
            // An entry that is too short has no value.
            assert_eq!(read(&from(vec![pair(1, 2), list(vec![Value::int(7)]), pair(3, 4)]).unwrap()),
                [(Some(1), Some(2)), (Some(7), None), (Some(3), Some(4))]);
            assert!(from(vec![pair(1, 2), Value::int(3)]).is_err());
            assert_eq!(read(&from(Vec::new()).unwrap()), []);
        });
    }

    #[test]
    fn pairs_of_a_map_come_in_order_also_with_an_absent_key() {
        let rules = Rules::new(crate::aot_abi::ZERO_BASED, crate::aot_abi::UTF16, abi::NumberFormat::Shortest)
            .with(Rules::DOUBLE_NUMBERS).with(Rules::NUMERIC_KEYS_UNIFY);
        with_names(rules, &[], |ctx| {
            let map = ctx.new_collection(abi::MAP).unwrap();
            for i in [3, 1, 2] { put(ctx, &map, Value::num(f64::from(i)), Value::int(i64::from(i))).unwrap(); }
            let keys = |map: &Value| pairs(ctx, map).unwrap().iter().map(|(k, _)| k.word()).collect::<Vec<_>>();
            let expected = [3.0, 1.0, 2.0].map(Word::num);
            assert!(hashed_pairs(ctx, &map).unwrap().is_some());
            assert_eq!(keys(&map), expected);
            put(ctx, &map, Value::NIL, Value::int(9)).unwrap();
            assert!(hashed_pairs(ctx, &map).unwrap().is_none());
            assert_eq!(keys(&map).len(), 4);
            call(ctx, Intrinsic::MapClear, core::slice::from_ref(&map)).unwrap();
            assert_eq!(ctx.length(&map).unwrap(), 0);
        });
    }

    #[test]
    fn methods_of_entries_run_in_registers_or_change_nothing() {
        use Intrinsic as I;
        let rules = Rules::new(crate::aot_abi::ZERO_BASED, crate::aot_abi::UTF16, abi::NumberFormat::Shortest)
            .with(Rules::DOUBLE_NUMBERS).with(Rules::NUMERIC_KEYS_UNIFY);
        with_names(rules, &[], |ctx| {
            let run = |on: &Value, id: I, c: u32, args: [Value; 2]| {
                let [k, v] = args;
                let mut cells = [on.clone(), Value::native_method(id as u32), k, v];
                // SAFETY: the cells outlive the call.
                let r = unsafe { Regs::new(cells.as_mut_ptr().cast()) };
                let ran = ctx.entry_method(&r, c);
                let left = r.get(1);
                if ran { Some(left) } else { assert_eq!(left.word(), Value::native_method(id as u32).word()); None }
            };
            let c = abi::RECEIVER | 2;
            let (map, set) = (ctx.new_collection(abi::MAP).unwrap(), ctx.new_collection(abi::SET).unwrap());
            for i in 0..20 {
                let n = f64::from(i);
                assert!(run(&map, I::MapSet, c, [Value::num(n), Value::num(n + 0.5)]).unwrap().same(&map));
                assert!(run(&set, I::SetAdd, c, [Value::num(n), Value::NIL]).unwrap().same(&set));
            }
            assert_eq!(run(&map, I::MapGet, c, [Value::num(7.0), Value::NIL]).unwrap().word(), Word::num(7.5));
            assert!(run(&map, I::MapGet, c, [Value::num(7.5), Value::NIL]).unwrap().is_nil());
            assert_eq!(run(&map, I::MapHas, c, [Value::num(-0.0), Value::NIL]).unwrap().as_bool(), Some(true));
            for found in [true, false] {
                assert_eq!(run(&set, I::MapDelete, c, [Value::num(3.0), Value::NIL]).unwrap().as_bool(), Some(found));
            }
            assert!(run(&set, I::MapHas, abi::RECEIVER | 1, [Value::num(4.0), Value::NIL]).unwrap().is_nil());
            // Another convention, receiver, key or function is for the general call.
            assert!(run(&map, I::MapGet, 2, [Value::num(7.0), Value::NIL]).is_none());
            assert!(run(&map, I::MapGet, abi::RECEIVER, [Value::num(7.0), Value::NIL]).is_none());
            assert!(run(&Value::num(1.0), I::MapGet, c, [Value::num(7.0), Value::NIL]).is_none());
            assert!(run(&map, I::MapGet, c, [Value::HOLE, Value::NIL]).is_none());
            assert!(run(&map, I::MapSet, c, [Value::num(1.0), Value::HOLE]).is_none());
            assert!(run(&map, I::MapSize, c, [Value::NIL, Value::NIL]).is_none());
        });
    }

    #[test]
    fn sets_compare_by_what_they_have() {
        with_names(Rules::FIELDS_ARE_KEYS.with(Rules::PROTOTYPE_FIELD), &[], |ctx| {
            let set = |items: &[i64]| {
                let set = ctx.new_collection(abi::SET).unwrap();
                for &i in items { put(ctx, &set, Value::int(i), Value::NIL).unwrap(); }
                set
            };
            let (all, some, others) = (set(&[1, 2, 3]), set(&[3, 1]), set(&[4, 5]));
            let holds = |id, a: &Value, b: &Value| ctx.intrinsic(id, vec![a.clone(), b.clone()]).unwrap().as_bool().unwrap();
            assert!(holds(Intrinsic::SetIsSuperset, &all, &some) && !holds(Intrinsic::SetIsSuperset, &some, &all));
            assert!(holds(Intrinsic::SetIsDisjoint, &all, &others) && !holds(Intrinsic::SetIsDisjoint, &all, &some));
            let empty = set(&[]);
            assert!(holds(Intrinsic::SetIsSuperset, &empty, &empty) && holds(Intrinsic::SetIsDisjoint, &empty, &empty));
        });
    }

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
