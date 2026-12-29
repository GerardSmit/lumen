//! Slices, appends, merges, value copies and runs of stores.
use super::*;

/// Largest element count a fill or slice may reserve in one step.
const MAX_ELEMENTS: usize = 1 << 26;

/// Start and stop of a slice over `len` elements, clamped like a negative-aware range.
fn slice_bounds(len: i64, start: Option<i64>, stop: Option<i64>, step: i64) -> (i64, i64) {
    let (lo, hi) = if step > 0 { (0, len) } else { (-1, len - 1) };
    let adjust = |v: i64| (if v < 0 { v.saturating_add(len) } else { v }).clamp(lo, hi);
    let from = start.map_or(if step > 0 { lo } else { hi }, adjust);
    let to = stop.map_or(if step > 0 { hi } else { lo }, adjust);
    (from, to)
}

fn slice_count(from: i64, to: i64, step: i64) -> usize {
    let n = if step > 0 {
        to.saturating_sub(from).saturating_add(step - 1) / step
    } else {
        from.saturating_sub(to).saturating_add(-step - 1) / -step
    };
    usize::try_from(n.max(0)).unwrap_or(0)
}

fn safe_step(step: i64) -> i64 { if step == i64::MIN { i64::MIN + 1 } else { step } }

enum Shortfall {
    Full,
    Size,
}

impl Context {
    /// A slice of an object that takes indexes: its index role gets the key the language builds for the slice.
    pub(super) fn t_slice_by_hook(&self, on: &Value, r: &Regs, first: u32, assign: Option<Value>) -> Res<Option<Value>> {
        if on.table_kind() != Some(abi::OBJECT) { return Ok(None); }
        let role = if assign.is_some() { Hook::SetIndex } else { Hook::GetIndex };
        let Some(handler) = self.hook(on, role) else { return Ok(None) };
        let Some(builder) = self.global_by_role(Hook::SliceKey)? else { return Ok(None) };
        let key = self.call_value(&builder, vec![r.get(first), r.get(first + 1), r.get(first + 2)])?;
        let mut args = vec![on.clone(), key];
        args.extend(assign);
        self.call_value(&handler, args).map(Some)
    }

    /// `on[start:stop:step]` for text and sequences.
    pub(super) fn t_slice(&self, on: &Value, start: Option<i64>, stop: Option<i64>, step: i64) -> Res<Value> {
        let step = safe_step(step);
        #[cfg(feature = "aot-buffer")]
        if let Some(len) = self.typed_len(on) {
            let (from, to) = slice_bounds(len as i64, start, stop, step);
            if let Some(view) = self.typed_slice(on, from, to, step) { return view; }
        }
        #[cfg(feature = "aot-buffer")]
        if let Some(len) = self.frozen_len(on) {
            let (from, to) = slice_bounds(len as i64, start, stop, step);
            let count = slice_count(from, to, step);
            let mut out = Vec::new();
            self.try_storage(|| out.try_reserve_exact(count).ok())?;
            let mut at = from;
            for _ in 0..count {
                out.push(self.with_frozen(on, |b| b.get(at as usize).copied()).flatten().unwrap_or(0));
                at += step;
            }
            return self.new_like(on, out);
        }
        if on.is_text() {
            let len = i64::try_from(self.text_units(on)).unwrap_or(i64::MAX);
            let (from, to) = slice_bounds(len, start, stop, step);
            let count = slice_count(from, to, step);
            if count == 0 { return self.text_slice(on, 0, 0); }
            if step == 1 { return self.text_slice(on, from as usize, to as usize); }
            let mut parts = Vec::new();
            self.try_storage(|| parts.try_reserve_exact(count).ok())?;
            let mut at = from;
            for _ in 0..count {
                parts.push(self.text_at(on, at as usize)?);
                at += step;
            }
            return self.concat(&parts);
        }
        let Some((kind, len)) = on.read_table(|t| (t.kind, t.items.len())) else {
            if on.tag() <= abi::HOLE && self.rules().has(Rules::NIL_IS_EMPTY) { return self.new_list(abi::LIST, Vec::new()); }
            return self.raise(abi::TYPE);
        };
        if !matches!(kind, abi::LIST | abi::TUPLE) { return self.raise(abi::TYPE); }
        // Reserve between the two reads so a retry can collect. Weak sweeping
        // can leave holes but preserves the length and indices.
        let (from, to) = slice_bounds(len as i64, start, stop, step);
        if step == 1 {
            return copies::joined(self, kind, |f| f(copies::Source::Part(on, from as usize, to.max(from) as usize)));
        }
        let count = slice_count(from, to, step);
        let mut out = Vec::new();
        self.try_storage(|| out.try_reserve_exact(count).ok())?;
        let picked = on.read_table(|t| {
            let mut at = from;
            for _ in 0..count {
                out.push(match t.items.get(at as usize) {
                    Some(v) if v.tag() != abi::HOLE => v.clone(),
                    _ => Value::NIL,
                });
                at += step;
            }
        });
        match picked {
            Some(()) => self.new_list(kind, out),
            None => self.raise(abi::TYPE),
        }
    }

    /// `on[start:stop:step] = values` for lists.
    pub(super) fn t_set_slice(
        &self, on: &Value, values: Vec<Value>, start: Option<i64>, stop: Option<i64>, step: i64,
    ) -> Res<()> {
        #[cfg(feature = "aot-buffer")]
        if self.bytes_mutable(on) == Some(true) { return self.t_set_byte_slice(on, values, start, stop, safe_step(step)); }
        let step = safe_step(step);
        let Some((kind, locked)) = self.t_shape(on) else { return self.raise(abi::TYPE) };
        if locked || kind != abi::LIST { return self.raise(abi::TYPE); }
        if step == 1 {
            let removed = on.with_elements(|_| true, |items| {
                let (from, to) = slice_bounds(items.len() as i64, start, stop, step);
                let range = from as usize..to.max(from) as usize;
                super::super::library::splice_values(self, items, range, values.into_iter())
            });
            return match removed { Some(old) => old.map(drop), None => self.raise(abi::TYPE) };
        }
        let removed = on.with_table(|t| -> Result<Vec<Value>, Shortfall> {
            let (from, to) = slice_bounds(t.items.len() as i64, start, stop, step);
            if slice_count(from, to, step) != values.len() { return Err(Shortfall::Size); }
            let mut out = Vec::new();
            out.try_reserve_exact(values.len()).map_err(|_| Shortfall::Full)?;
            let mut at = from;
            for v in values {
                if let Some(slot) = t.items.get_mut(at as usize) { out.push(core::mem::replace(slot, v)); }
                at += step;
            }
            Ok(out)
        });
        match removed {
            Some(Ok(old)) => {
                drop(old);
                Ok(())
            }
            Some(Err(Shortfall::Full)) => self.exhausted(),
            Some(Err(Shortfall::Size)) => self.raise(abi::UNPACK_COUNT),
            None => self.raise(abi::TYPE),
        }
    }

    /// Add values to the end of a list, an array part or a set.
    pub(super) fn t_append(&self, on: &Value, values: Vec<Value>) -> Res<()> {
        let Some((kind, locked)) = self.t_shape(on) else { return self.raise(abi::TYPE) };
        if locked { return self.raise(abi::TYPE); }
        match kind {
            abi::LIST => on.with_elements(|_| true, |items| super::super::library::append_owned(self, items, values))
                .unwrap_or_else(|| self.exhausted()),
            abi::SET => {
                for v in values { self.raw_set(on, v, Value::bool(true))?; }
                Ok(())
            }
            abi::MAP => {
                for v in values {
                    let next = i64::try_from(self.length(on)?).unwrap_or(i64::MAX).saturating_add(1);
                    self.raw_set(on, Value::int(next), v)?;
                }
                Ok(())
            }
            _ => self.raise(abi::TYPE),
        }
    }

    /// Take a list or tuple apart by position. Decline a different iterator,
    /// an inherited position or an exact length mismatch before any writes.
    pub(super) fn t_unpack_items(&self, r: &Regs, first: u32, src: u32, count: usize, exact: bool) -> bool {
        const BLOCK: usize = 8;
        if self.rules().has(Rules::ITERATES_PAIRS) { return false; }
        // Keep the source alive even if the first write replaces its only register.
        let on = r.get(src);
        if !matches!(on.table_kind(), Some(abi::LIST | abi::TUPLE)) || !self.steps_plainly(&on) { return false; }
        let sparse = self.rules().has(Rules::SPARSE_LISTS);
        let mut start = 0;
        loop {
            let n = (count - start).min(BLOCK);
            let mut values: [Value; BLOCK] = core::array::from_fn(|_| Value::NIL);
            let read = on.read_table(|t| {
                if start == 0 {
                    if exact && t.items.len() != count { return false; }
                    // Check later blocks now. A getter there must see the
                    // original activation, including the earlier registers.
                    if sparse && t.items.iter().take(count).skip(BLOCK).any(|v| v.tag() == abi::HOLE) { return false; }
                }
                for (to, from) in values[..n].iter_mut().zip(t.items.iter().skip(start)) {
                    if from.tag() != abi::HOLE { *to = from.clone(); } else if sparse { return false; }
                }
                true
            });
            if read != Some(true) { return false; }
            // No borrow across a release. No guest code or collection can
            // intervene between blocks of an ordinary positional read.
            for (i, v) in values.into_iter().take(n).enumerate() { r.set(first + (start + i) as u32, v); }
            start += n;
            if start == count { return true; }
        }
    }

    fn t_pair(&self, pair: &Value) -> Res<(Value, Value)> {
        let found = pair.with_table(|t| match (t.items.first(), t.items.get(1), t.items.len()) {
            (Some(k), Some(v), 2) => Some((k.clone(), v.clone())),
            _ => None,
        }).flatten();
        match found {
            Some(pair) => Ok(pair),
            None => self.raise(abi::TYPE),
        }
    }

    /// Append the values of an iterable, or merge the entries of a map.
    pub(super) fn t_extend(&self, on: &Value, source: &Value) -> Res<()> {
        let Some((kind, locked)) = self.t_shape(on) else { return self.raise(abi::TYPE) };
        if locked { return self.raise(abi::TYPE); }
        match kind {
            abi::LIST | abi::SET => {
                if kind == abi::LIST && !self.rules().has(Rules::ITERATES_PAIRS) && self.steps_plainly(source)
                    && super::super::library::extend_items(self, on, source, 0, self.rules().has(Rules::SPARSE_LISTS))?
                {
                    return Ok(());
                }
                let values = self.collect(source)?;
                self.t_append(on, values)
            }
            abi::MAP | abi::OBJECT | abi::CLASS | abi::VALUE => {
                let keyed = matches!(source.table_kind(), Some(abi::MAP | abi::OBJECT | abi::CLASS));
                let it = self.iterate(source, if keyed { 2 } else { 3 })?;
                while let Some(entry) = self.advance(&it)? {
                    let (k, v) = self.t_pair(&entry)?;
                    self.raw_set(on, k, v)?;
                }
                Ok(())
            }
            _ => self.raise(abi::TYPE),
        }
    }

    /// [`Context::t_extend`] from what the register `b` holds, which can be an iterator that has its position in the words
    /// from `scratch - 1` on, see [`Context::t_iterate_reg`]. That is at its end after.
    pub(super) fn t_extend_reg(&self, r: &Regs, a: u32, b: u32, scratch: u32) -> Res<()> {
        let to = r.get(a);
        let Some(more) = self.t_held_rest(r, b, scratch, |source, from| {
            Ok(to.table_kind() == Some(abi::LIST)
                && super::super::library::extend_items(self, &to, source, from, self.rules().has(Rules::SPARSE_LISTS))?)
        })? else { return self.t_extend(&to, &r.get(b)) };
        if more.is_empty() { return Ok(()); }
        self.t_extend(&to, &self.new_list(abi::LIST, more)?)
    }

    /// A copy of a value table whose nested value tables are copied too.
    pub(super) fn t_copy_value(&self, v: &Value, depth: u32) -> Res<Value> {
        if depth > 64 { return self.raise(abi::STACK_LIMIT); }
        let Some(Some(mut copy)) = v.with_table(|t| (t.kind == abi::VALUE || t.labels.0 & abi::LABEL_COPIED != 0).then(|| t.copy())) else { return Ok(v.clone()) };
        copy.map_values(|inner| {
            if inner.table_kind() == Some(abi::VALUE) { self.t_copy_value(inner, depth + 1).map(Some) } else { Ok(None) }
        })?;
        self.new_table(copy)
    }

    /// `count` copies of a constant as a list.
    pub(super) fn t_filled(&self, kind: u32, count: i64, element: &Value) -> Res<Value> {
        let Ok(count) = usize::try_from(count) else { return self.raise(abi::BOUNDS) };
        if count > MAX_ELEMENTS { return self.exhausted(); }
        let mut items = Vec::new();
        self.try_storage(|| items.try_reserve_exact(count).ok())?;
        for _ in 0..count { items.push(self.t_copy_value(element, 0)?); }
        self.new_list(kind, items)
    }

    /// Raw stores of consecutive keys from `first`.
    pub(super) fn t_set_run(&self, on: &Value, first: i64, values: Vec<Value>) -> Res<()> {
        let Some((kind, locked)) = self.t_shape(on) else { return self.raise(abi::TYPE) };
        if locked { return self.raise(abi::TYPE); }
        let rules = self.rules();
        let skips = rules.has(Rules::NIL_REMOVES);
        let array = layout(kind, rules) == Layout::Array;
        for (i, v) in values.into_iter().enumerate() {
            let key = first.saturating_add(i as i64);
            if skips && v.is_nil() {
                if array && on.with_table(|t| t.array_skip(key)) == Some(false) { return self.exhausted(); }
                continue;
            }
            self.raw_set(on, Value::int(key), v)?;
        }
        if array { on.with_table(|t| t.trim()); }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_lists_are_taken_apart_in_place_of_their_own_register() {
        crate::managed::dynamic::image::tests::with_module(|ctx| {
            let list = ctx.new_list(abi::LIST, vec![Value::int(4), Value::HOLE, Value::int(6)]).unwrap();
            let owners = list.payload().unwrap().strong();
            let mut words: [Value; 4] = core::array::from_fn(|_| Value::NIL);
            // SAFETY: four live registers that outlive the view.
            let r = unsafe { Regs::new(words.as_mut_ptr().cast()) };
            r.set(1, list.clone());
            assert!(!ctx.t_unpack_items(&r, 0, 1, 2, true));
            assert!(r.get(1).same(&list) && r.get(0).is_nil());
            assert!(ctx.t_unpack_items(&r, 0, 1, 4, false));
            assert_eq!(r.get(0).as_index(), Some(4));
            assert!(r.get(1).is_nil() && r.get(3).is_nil());
            assert_eq!(r.get(2).as_index(), Some(6));
            assert_eq!(list.payload().unwrap().strong(), owners);
            r.set(1, Value::int(3));
            assert!(!ctx.t_unpack_items(&r, 0, 1, 1, false));
        });
    }

    #[test]
    fn wide_unpack_keeps_its_source_and_declines_a_late_hole_before_writing() {
        crate::managed::dynamic::image::tests::with_names(Rules::SPARSE_LISTS, &[], |ctx| {
            let held = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let mut items: Vec<_> = (0..100).map(Value::int).collect();
            items[8] = held.clone();
            items[16] = Value::HOLE;
            let list = ctx.new_list(abi::LIST, items).unwrap();
            let mut words: [Value; 18] = core::array::from_fn(|_| Value::NULL);
            // SAFETY: all eighteen registers stay live for the duration of this view.
            let r = unsafe { Regs::new(words.as_mut_ptr().cast()) };
            r.set(1, list.clone());
            assert!(!ctx.t_unpack_items(&r, 0, 1, 17, false));
            assert!(!ctx.t_unpack_items(&r, 0, 1, 16, true));
            assert!(r.get(1).same(&list) && r.get(0).tag() == abi::NULL && r.get(8).tag() == abi::NULL);
            drop(list);
            assert!(ctx.t_unpack_items(&r, 0, 1, 16, false));
            assert_eq!(ctx.poll(), crate::aot_abi::OK);
            assert!(r.get(8).same(&held));
            assert_eq!(r.get(15).as_index(), Some(15));
            assert_eq!(held.payload().unwrap().strong(), 2);

            let short = ctx.new_list(abi::TUPLE, vec![Value::int(9)]).unwrap();
            r.set(0, short);
            assert!(ctx.t_unpack_items(&r, 0, 0, 9, false));
            assert_eq!(r.get(0).as_index(), Some(9));
            assert!((1..9).all(|i| r.get(i).is_nil()));
            assert_eq!(held.payload().unwrap().strong(), 1);
        });
    }

    #[test]
    fn an_empty_list_takes_the_buffer_and_slices_are_independent() {
        crate::managed::dynamic::image::tests::with_module(|ctx| {
            let list = ctx.new_list(abi::LIST, Vec::new()).unwrap();
            let items: Vec<_> = (0..40).map(Value::int).collect();
            let storage = items.as_ptr();
            ctx.t_append(&list, items).unwrap();
            assert_eq!(list.read_table(|t| t.items.as_ptr()), Some(storage));
            assert_eq!(list.read_table(|t| t.direct.data), Some(storage as usize as u64));
            let part = ctx.t_slice(&list, Some(2), Some(-2), 1).unwrap();
            let empty = ctx.t_slice(&list, Some(20), Some(10), 1).unwrap();
            assert_eq!(empty.read_table(|t| t.items.len()), Some(0));
            list.with_table(|t| t.items[2] = Value::HOLE);
            assert_eq!(part.read_table(|t| (t.items.len(), t.items[0].as_index())), Some((36, Some(2))));
            let again = ctx.t_slice(&list, Some(2), Some(-2), 1).unwrap();
            assert_eq!(again.read_table(|t| t.items[0].is_nil()), Some(true));
            ctx.t_extend(&list, &list).unwrap();
            assert_eq!(list.read_table(|t| (t.items.len(), t.items[42].is_nil(), t.items[79].as_index())), Some((80, true, Some(39))));
        });
    }

    #[test]
    fn contiguous_replacement_uses_the_gap_and_publishes_any_growth() {
        crate::managed::dynamic::image::tests::with_module(|ctx| {
            let list = ctx.new_list(abi::LIST, vec![Value::int(1), Value::int(2)]).unwrap();
            let at = list.read_table(|t| t.items.as_ptr()).unwrap();
            ctx.t_set_slice(&list, vec![list.clone()], Some(0), Some(1), 1).unwrap();
            assert_eq!(list.read_table(|t| t.items.as_ptr()), Some(at));
            assert_eq!(ctx.poll(), crate::aot_abi::OK);
            ctx.t_set_slice(&list, vec![Value::int(3), Value::int(4)], Some(0), Some(1), 1).unwrap();
            assert_eq!(list.payload().unwrap().strong(), 1);
            list.read_table(|t| {
                assert_eq!(t.direct.data, t.items.as_ptr() as usize as u64);
                assert_eq!(t.direct.readable, 3);
                assert_eq!(t.items.iter().filter_map(Value::as_index).collect::<Vec<_>>(), [3, 4, 2]);
            }).unwrap();
        });
    }

    #[test]
    fn a_strided_slice_keeps_its_values_across_collection() {
        crate::managed::dynamic::image::tests::with_module(|ctx| {
            let held = ctx.new_list(abi::LIST, Vec::new()).unwrap();
            let source = ctx.new_list(abi::LIST, vec![
                held.clone(), Value::NIL, Value::HOLE, Value::NIL, Value::int(7),
            ]).unwrap();
            let live = ctx.heap.live_objects();
            let cycle = ctx.new_list(abi::LIST, vec![Value::NIL]).unwrap();
            ctx.raw_set(&cycle, Value::int(0), cycle.clone()).unwrap();
            drop(cycle);
            ctx.heap.set_due(0);
            let part = ctx.t_slice(&source, None, None, -2).unwrap();
            assert_eq!(ctx.heap.live_objects(), live + 1);
            assert_eq!(part.read_table(|t| {
                t.items.len() == 3 && t.items[0].as_index() == Some(7) && t.items[1].is_nil() && t.items[2].same(&held)
            }), Some(true));
        });
    }

    #[test]
    fn slices_clamp_like_ranges() {
        assert_eq!(slice_bounds(5, Some(-2), None, 1), (3, 5));
        assert_eq!(slice_bounds(5, Some(10), Some(-10), 1), (5, 0));
        assert_eq!(slice_bounds(5, None, None, -1), (4, -1));
        assert_eq!(slice_count(0, 5, 2), 3);
        assert_eq!(slice_count(4, -1, -2), 3);
        assert_eq!(slice_count(5, 0, 1), 0);
    }
}

#[cfg(feature = "aot-buffer")]
impl Context {
    /// `on[start:stop:step] = values` for changeable bytes.
    fn t_set_byte_slice(&self, on: &Value, values: Vec<Value>, start: Option<i64>, stop: Option<i64>, step: i64) -> Res<()> {
        let mut bytes = Vec::new();
        self.try_storage(|| bytes.try_reserve_exact(values.len()).ok())?;
        for v in &values {
            let Some(n) = v.as_index() else { return self.raise(abi::TYPE) };
            let Ok(b) = u8::try_from(n) else { return self.detail(abi::DOMAIN, "byte must be in range(0, 256)") };
            bytes.push(b);
        }
        let done = on.payload().and_then(|p| match &mut p.try_borrow_mut().ok()?.kind {
            Kind::Dynamic(Object::Bytes(b)) => b.vec(|b| {
                let (from, to) = slice_bounds(b.len() as i64, start, stop, step);
                if step == 1 {
                    let to = to.max(from);
                    if b.try_reserve(bytes.len().saturating_sub((to - from) as usize)).is_err() { return Some(Err(false)); }
                    b.splice(from as usize..to as usize, bytes.iter().copied());
                    return Some(Ok(()));
                }
                if slice_count(from, to, step) != bytes.len() { return Some(Err(true)); }
                let mut at = from;
                for v in &bytes {
                    if let Some(slot) = b.get_mut(at as usize) { *slot = *v; }
                    at += step;
                }
                Some(Ok(()))
            }),
            _ => None,
        });
        match done {
            Some(Ok(())) => Ok(()),
            Some(Err(true)) => self.raise(abi::UNPACK_COUNT),
            Some(Err(false)) => self.exhausted(),
            None => self.raise(abi::TYPE),
        }
    }
}
