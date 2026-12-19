//! Iterators: positions over lists, maps and text, ranges, functions and
//! hooks, and the adapters built on them. Iterating while the source changes
//! stays memory safe: a list cursor is a position, a map cursor a count of
//! insertions.
use alloc::vec;
use super::*;
use crate::aot_abi::ONE_BASED;

/// What an iterator yields for a source of keys and values.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Values,
    Keys,
    Pairs,
}

#[derive(Clone)]
pub enum Cursor {
    /// The elements of a list, tuple or value, by position.
    Items { source: Value, next: usize, mode: Mode },
    /// The array part, then the hashed entries, of a table.
    Entries { source: Value, array: usize, cursor: u64, mode: Mode, size: usize },
    /// The units of a text.
    Units { source: Value, next: usize, total: usize, mode: Mode },
    /// Integers, or doubles with the same values when `float` is set.
    Range { next: i64, stop: i64, step: i64, float: bool },
    /// Calls `function(state, control)` until its first result is NIL.
    Driven { function: Value, state: Value, control: Value },
    /// Calls the Next hook of `object`. `done` and `value` name the fields of
    /// its records when the language has them.
    Hooked { object: Value, done: Value, value: Value },
    /// Calls `function` with one value of each source.
    Mapped { function: Value, sources: Vec<Value> },
    /// Keeps the values `function` accepts. NIL tests the value itself.
    Filtered { function: Value, source: Value },
    Zipped { sources: Vec<Value> },
    Enumerated { source: Value, next: i64 },
    Buffer { items: Vec<Value>, next: usize },
    /// The keys of an object in the order of its language: index keys ascending, then the others.
    Ordered { source: Value, keys: Vec<Value>, next: usize, mode: Mode },
    Done,
}

impl Cursor {
    pub fn range(start: i64, stop: i64, step: i64) -> Self { Self::Range { next: start, stop, step, float: false } }
    pub fn enumerate(source: Value, start: i64) -> Self { Self::Enumerated { source, next: start } }
    pub fn zip(sources: Vec<Value>) -> Self { Self::Zipped { sources } }
    pub fn map(function: Value, sources: Vec<Value>) -> Self { Self::Mapped { function, sources } }
    pub fn filter(function: Option<Value>, source: Value) -> Self {
        Self::Filtered { function: function.unwrap_or(Value::NIL), source }
    }
    pub fn reversed(items: Vec<Value>) -> Self { Self::Buffer { items, next: 0 } }

    /// Reports the values this cursor holds, in the order of the paging protocol.
    pub fn trace<V: Visitor<Payload>>(&self, from: usize, limit: usize, visitor: &mut V) -> Option<usize> {
        let (fixed, rest): ([Option<&Value>; 3], &[Value]) = match self {
            Self::Items { source, .. } | Self::Entries { source, .. } | Self::Units { source, .. }
            | Self::Enumerated { source, .. } => ([Some(source), None, None], &[]),
            Self::Driven { function, state, control } => ([Some(function), Some(state), Some(control)], &[]),
            Self::Hooked { object, done, value } => ([Some(object), Some(done), Some(value)], &[]),
            Self::Mapped { function, sources } => ([Some(function), None, None], sources.as_slice()),
            Self::Filtered { function, source } => ([Some(function), Some(source), None], &[]),
            Self::Zipped { sources } => ([None, None, None], sources.as_slice()),
            Self::Buffer { items, .. } => ([None, None, None], items.as_slice()),
            Self::Ordered { source, keys, .. } => ([Some(source), None, None], keys.as_slice()),
            Self::Range { .. } | Self::Done => ([None, None, None], &[]),
        };
        trace(fixed.into_iter().flatten().chain(rest), from, limit, visitor)
    }
}

/// One step of an iterator.
pub(super) enum Yield {
    One(Value),
    Pair(Value, Value),
    Many(Vec<Value>),
}

fn on_cursor<T>(v: &Value, f: impl FnOnce(&mut Cursor) -> T) -> Option<T> {
    match &mut v.payload()?.try_borrow_mut().ok()?.kind {
        Kind::Dynamic(Object::Iterator(c)) => Some(f(c)),
        _ => None,
    }
}

impl Context {
    pub(super) fn t_new_cursor(&self, cursor: Cursor) -> Res<Value> {
        self.object(Object::Iterator(self.boxed(cursor)?))
    }

    pub(super) fn t_tuple(&self, values: &[Value]) -> Res<Value> {
        let mut items = Vec::new();
        if items.try_reserve_exact(values.len()).is_err() { return self.exhausted(); }
        items.extend(values.iter().cloned());
        self.new_list(abi::TUPLE, items)
    }

    fn t_mode(&self, kind: u32, mode: u32) -> Mode {
        match mode {
            0 => Mode::Values,
            1 => Mode::Keys,
            2 => Mode::Pairs,
            _ => {
                let rules = self.rules();
                match kind {
                    abi::LIST | abi::TUPLE | abi::VALUE if rules.has(Rules::ITERATES_PAIRS) => Mode::Pairs,
                    abi::LIST | abi::TUPLE | abi::VALUE | abi::SET => Mode::Values,
                    _ if rules.has(Rules::ITERATES_KEYS) => Mode::Keys,
                    _ => Mode::Pairs,
                }
            }
        }
    }

    /// An iterator over a value. `mode` is 0 values, 1 keys, 2 pairs, 3 the language default.
    pub fn iterate(&self, v: &Value, mode: u32) -> Res<Value> {
        self.t_iterate(v, mode, 0)
    }

    fn t_iterate(&self, v: &Value, mode: u32, depth: u32) -> Res<Value> {
        if depth > 16 { return self.raise(abi::STACK_LIMIT); }
        if on_cursor(v, |_| ()).is_some() { return Ok(v.clone()); }
        #[cfg(feature = "aot-fiber")]
        if fiber_receiver(v).is_some() { return Ok(v.clone()); }
        let rules = self.rules();
        if let Some((kind, _)) = self.t_shape(v) {
            if let Some(h) = self.hook(v, Hook::Iterate) {
                let made = self.call_value(&h, vec![v.clone()])?;
                if made.same(v) { return self.t_new_hooked(v); }
                return self.t_iterate(&made, 3, depth + 1);
            }
            if self.hook(v, Hook::Next).is_some() { return self.t_new_hooked(v); }
            if kind == abi::OBJECT && rules.has(Rules::FIELD_ROLES) && self.hook(v, Hook::GetIndex).is_some() {
                if let Some(made) = self.t_sequence_iterator(v)? { return self.t_iterate(&made, 3, depth + 1); }
            }
            if let Some(inner) = self.unboxed(v) { return self.t_iterate(&inner, mode, depth + 1); }
            return self.t_iterate_table(v, kind, mode);
        }
        #[cfg(feature = "aot-buffer")]
        if let Some(items) = self.typed_items(v) { return self.iterate(&items?, mode); }
        #[cfg(feature = "aot-buffer")]
        if let Some(items) = self.frozen_items(v) { return self.iterate(&items?, mode); }
        if v.is_text() {
            let mode = self.t_mode(abi::SET, mode);
            return self.t_new_cursor(Cursor::Units { source: v.clone(), next: 0, total: self.text_units(v), mode });
        }
        if self.t_is_function(v) {
            return self.t_new_cursor(Cursor::Driven { function: v.clone(), state: Value::NIL, control: Value::NIL });
        }
        if rules.has(Rules::ITERATES_INTEGERS) {
            if let Some(n) = v.as_num() {
                let stop = if n.is_nan() { 0 } else { libm::ceil(n) as i64 };
                let float = v.tag() == abi::NUM;
                return self.t_new_cursor(Cursor::Range { next: 0, stop, step: 1, float });
            }
        }
        if v.tag() <= abi::HOLE && rules.has(Rules::NIL_IS_EMPTY) {
            return self.t_new_cursor(Cursor::Done);
        }
        self.raise(abi::NOT_ITERABLE)
    }

    /// An iterator over the own elements of a value. An object's own way to iterate plays no part.
    pub(in crate::managed::dynamic) fn iterate_own(&self, v: &Value, mode: u32) -> Res<Value> {
        match self.t_shape(v) {
            Some((kind @ (abi::OBJECT | abi::CLASS), _)) if self.unboxed(v).is_none() => self.t_iterate_table(v, kind, mode),
            _ => self.iterate(v, mode),
        }
    }

    /// The entry after `key` in the order a cursor of pairs visits a map, found without walking
    /// the entries before it: `Some(None)` after the last one. `None` when this map is iterated
    /// another way, or holds an accessor there.
    pub(in crate::managed::dynamic) fn t_next_pair(&self, map: &Value, key: &Value) -> Res<Option<Option<(Value, Value)>>> {
        if map.table_kind() != Some(abi::MAP) || self.hook(map, Hook::Iterate).is_some() || self.hook(map, Hook::Next).is_some() {
            return Ok(None);
        }
        let rules = self.rules();
        let base = i64::from(rules.index() == ONE_BASED);
        let Some(me) = map.handle() else { return Ok(None) };
        let norm = if key.is_nil() { Value::NIL } else { self.t_normal(abi::MAP, key)? };
        let (hash, stored) = if key.is_nil() { (0, None) } else { self.t_hashing(map, &norm)? };
        let norm = stored.unwrap_or(norm);
        let step = map.read_table(|t| {
            let listed = |i: i64| usize::try_from(i - base).ok().filter(|&p| p < t.items.len());
            let (mut i, mut cursor) = if key.is_nil() {
                (0, 0)
            } else if let Some(p) = key.as_index().and_then(listed) {
                (p + 1, 0)
            } else {
                let at = t.find(hash, |k| self.t_same(me, k, &norm))?;
                (t.items.len(), t.cursor_after(at))
            };
            while let Some(v) = t.items.get(i) {
                if v.tag() != abi::HOLE { return Some(Some((Value::int(i as i64 + base), Prop::Plain(v.clone())))); }
                i += 1;
            }
            Some(t.entry_at(&mut cursor))
        });
        Ok(match step {
            None => None,
            Some(None) => return self.detail(abi::DOMAIN, "invalid key to 'next'"),
            Some(Some(None)) => Some(None),
            Some(Some(Some((k, Prop::Plain(v))))) => Some(Some((k, v))),
            Some(Some(Some((_, Prop::Getset(_))))) => None,
        })
    }

    fn t_iterate_table(&self, v: &Value, kind: u32, mode: u32) -> Res<Value> {
        let rules = self.rules();
        let mode = self.t_mode(kind, mode);
        if (kind == abi::OBJECT || kind == abi::CLASS) && rules.has(Rules::TEXT_KEYS) {
            let shown: Vec<Value> = v.with_table(|t| t.first_keys().cloned().collect()).unwrap_or_default();
            if let Some(keys) = self.t_ordered_keys(&shown)? {
                return self.t_new_cursor(Cursor::Ordered { source: v.clone(), keys, next: 0, mode });
            }
        }
        self.t_new_cursor(match kind {
            abi::LIST | abi::TUPLE => Cursor::Items { source: v.clone(), next: 0, mode },
            _ => {
                let watched = rules.has(Rules::MUTATION_CHECK) && matches!(kind, abi::MAP | abi::SET);
                let size = if watched { v.with_table(|t| t.items.len() + t.entries()).unwrap_or(usize::MAX) } else { usize::MAX };
                Cursor::Entries { source: v.clone(), array: 0, cursor: 0, mode, size }
            }
        })
    }

    /// The own keys of a value, also those that enumeration skips, in the order of the language.
    pub(in crate::managed::dynamic) fn every_key(&self, v: &Value) -> Res<Vec<Value>> {
        if !matches!(self.t_shape(v), Some((abi::OBJECT | abi::CLASS, _))) { return super::super::library::drain(self, &self.iterate(v, 1)?); }
        let all: Vec<Value> = v.with_table(|t| t.every_key().cloned().collect()).unwrap_or_default();
        Ok(self.t_ordered_keys(&all)?.unwrap_or(all))
    }

    /// An iterator over an object that only has an index hook: the global function `__sequence_iter` of the
    /// module makes it, as the language reads positions until the index is out of range.
    fn t_sequence_iterator(&self, v: &Value) -> Res<Option<Value>> {
        let name = self.new_text("__sequence_iter")?;
        let Some(f) = self.raw_get(&self.state().globals, &name)? else { return Ok(None) };
        if !self.is_callable(&f) { return Ok(None); }
        self.call_value(&f, alloc::vec![v.clone()]).map(Some)
    }

    /// Keys of an object when its language orders or hides some of them: index keys
    /// ascend first and keys starting with NUL are skipped.
    fn t_ordered_keys(&self, all: &[Value]) -> Res<Option<Vec<Value>>> {
        let mut indexed: Vec<(u32, Value)> = Vec::new();
        let mut rest = Vec::new();
        let mut changed = false;
        for key in all.iter().cloned() {
            let Some(text) = self.text_of(&key) else {
                self.push(&mut rest, key)?;
                continue;
            };
            let bytes = text.bytes();
            if bytes.first() == Some(&0) || super::super::text::is_symbol(&key) {
                changed = true;
            } else if let Some(n) = index_of(bytes) {
                changed = true;
                self.push(&mut indexed, (n, key))?;
            } else {
                self.push(&mut rest, key)?;
            }
        }
        if !changed { return Ok(None); }
        indexed.sort_by_key(|(n, _)| *n);
        let mut keys = Vec::new();
        reserve_keys(self, &mut keys, indexed.len() + rest.len())?;
        keys.extend(indexed.into_iter().map(|(_, k)| k));
        keys.extend(rest);
        Ok(Some(keys))
    }

    /// What the `Next` role of a hooked iterator answers, before it is read as a record. None for other iterators.
    pub(in crate::managed::dynamic) fn t_hook_step(&self, it: &Value) -> Res<Option<Value>> {
        let Some(object) = on_cursor(it, |c| match c { Cursor::Hooked { object, .. } => Some(object.clone()), _ => None }).flatten() else {
            return Ok(None);
        };
        let Some(next) = self.hook(&object, Hook::Next) else { return self.raise(abi::NOT_ITERABLE) };
        self.call_value(&next, vec![object]).map(Some)
    }

    pub(in crate::managed::dynamic) fn t_new_hooked(&self, object: &Value) -> Res<Value> {
        let (done, value) = if self.rules().has(Rules::ITERATOR_RECORDS) {
            (self.t_spelling(abi::NAME_DONE, "done")?, self.t_spelling(abi::NAME_VALUE, "value")?)
        } else {
            (Value::NIL, Value::NIL)
        };
        self.t_new_cursor(Cursor::Hooked { object: object.clone(), done, value })
    }

    fn t_spelling(&self, role: u8, default: &str) -> Res<Value> {
        match self.state().module.kind_names.iter().find(|(k, _)| *k == role) {
            Some(&(_, constant)) => Ok(self.constant(constant).clone()),
            None => self.new_text(default),
        }
    }

    /// The value a name is registered for among the global error classes.
    fn t_error_class(&self, code: u32) -> Res<Option<Value>> {
        let Some(&(_, name)) = self.state().module.errors.iter().find(|(c, _)| *c == code) else { return Ok(None) };
        self.raw_get(&self.state().globals, self.constant(name))
    }

    /// Whether a failed Next call finished the iteration. A finishing
    /// failure is consumed.
    fn t_stopped(&self, status: u32) -> Res<bool> {
        if status != EXCEPTION { return Ok(false); }
        let code = self.pending.get();
        let stopped = if code == abi::STOPPED {
            true
        } else if code == abi::THROWN_VALUE {
            match self.t_error_class(abi::STOPPED)? {
                Some(class) => {
                    let raised = self.state().raised.borrow().clone();
                    self.instance_of(&raised, &class)?
                }
                None => false,
            }
        } else {
            false
        };
        if stopped { self.caught()?; }
        Ok(stopped)
    }

    fn t_key(&self, position: usize, base: i64) -> Res<Value> {
        let key = Value::int(position as i64 + base);
        if self.rules().has(Rules::TEXT_KEYS) { self.t_normal(abi::OBJECT, &key) } else { Ok(key) }
    }

    /// Advance an iterator by one step.
    /// The next value, end and step of an integer range that only `it` refers to.
    pub(super) fn t_take_range(&self, it: &Value) -> Option<[i64; 3]> {
        if it.payload()?.strong() != 1 { return None; }
        on_cursor(it, |c| match *c {
            // Stepping past the end must not overflow.
            Cursor::Range { next, stop, step, float: false } if stop.checked_add(step).is_some() => Some([next, stop, step]),
            _ => None,
        })?
    }

    pub(super) fn t_step(&self, it: &Value) -> Res<Option<Yield>> {
        // The common cursors advance in place.
        let quick = on_cursor(it, |c| match c {
            Cursor::Range { next, stop, step, float } => {
                let v = *next;
                if !((*step > 0 && v < *stop) || (*step < 0 && v > *stop)) { return None; }
                *next = v.saturating_add(*step);
                Some(if *float { Value::num(v as f64) } else { Value::int(v) })
            }
            Cursor::Items { source, next, mode: Mode::Values } => {
                let v = source.with_table(|t| t.items.get(*next).filter(|v| v.tag() != abi::HOLE).cloned())??;
                *next += 1;
                Some(v)
            }
            _ => None,
        });
        if let Some(Some(v)) = quick { return Ok(Some(Yield::One(v))); }
        let Some(mut cur) = on_cursor(it, |c| c.clone()) else { return self.raise(abi::NOT_ITERABLE) };
        let out = self.t_step_cursor(&mut cur)?;
        if !matches!(cur, Cursor::Mapped { .. } | Cursor::Filtered { .. } | Cursor::Zipped { .. } | Cursor::Hooked { .. }) {
            let old = on_cursor(it, |c| core::mem::replace(c, cur));
            drop(old);
        }
        Ok(out)
    }

    fn t_step_cursor(&self, cur: &mut Cursor) -> Res<Option<Yield>> {
        let rules = self.rules();
        let base = i64::from(rules.index() == ONE_BASED);
        match cur {
            Cursor::Items { source, next, mode } => {
                let (from, mode) = (*next, *mode);
                let found = source.with_table(|t| {
                    let skip = mode != Mode::Values || t.kind != abi::LIST;
                    let mut i = from;
                    loop {
                        match t.items.get(i) {
                            None => return None,
                            Some(v) if v.tag() == abi::HOLE && skip => i += 1,
                            Some(v) => return Some((i, if v.tag() == abi::HOLE { Value::NIL } else { v.clone() })),
                        }
                    }
                }).flatten();
                let Some((i, value)) = found else {
                    *cur = Cursor::Done;
                    return Ok(None);
                };
                *next = i + 1;
                Ok(Some(match mode {
                    Mode::Values => Yield::One(value),
                    Mode::Keys => Yield::One(self.t_key(i, base)?),
                    Mode::Pairs => Yield::Pair(self.t_key(i, base)?, value),
                }))
            }
            Cursor::Entries { source, array, cursor, mode, size } => {
                if *size != usize::MAX && source.with_table(|t| t.items.len() + t.entries()) != Some(*size) {
                    let variant = if source.table_kind() == Some(abi::SET) { abi::MSG_CHANGED_UNIQUE } else { abi::MSG_CHANGED_KEYED };
                    return self.raise_with(abi::CHANGED, variant, Vec::new());
                }
                let (from, mut position, mode) = (*array, *cursor, *mode);
                let found = source.with_table(|t| {
                    let mut i = from;
                    while let Some(v) = t.items.get(i) {
                        if v.tag() != abi::HOLE {
                            return Some((i + 1, position, Value::int(i as i64 + base), Prop::Plain(v.clone())));
                        }
                        i += 1;
                    }
                    t.entry_at(&mut position).map(|(k, p)| (i, position, k, p))
                }).flatten();
                let Some((array_next, cursor_next, key, prop)) = found else {
                    *cur = Cursor::Done;
                    return Ok(None);
                };
                let set = source.table_kind() == Some(abi::SET);
                let source = source.clone();
                *array = array_next;
                *cursor = cursor_next;
                if mode == Mode::Keys || set {
                    return Ok(Some(if mode == Mode::Pairs { Yield::Pair(key.clone(), key) } else { Yield::One(key) }));
                }
                let value = match prop {
                    Prop::Plain(v) => v,
                    Prop::Getset(g) => self.t_call_getter(&source, &g.get)?,
                };
                Ok(Some(if mode == Mode::Values { Yield::One(value) } else { Yield::Pair(key, value) }))
            }
            Cursor::Units { source, next, total, mode } => {
                if *next >= *total {
                    *cur = Cursor::Done;
                    return Ok(None);
                }
                let i = *next;
                if *mode == Mode::Values && self.rules().units() == crate::aot_abi::UTF16 && i + 1 < *total {
                    if let Some(t) = self.text_of(source) {
                        let (high, low) = (u32::from(t.at(i)), u32::from(t.at(i + 1)));
                        if (0xD800..0xDC00).contains(&high) && (0xDC00..0xE000).contains(&low) {
                            *next += 2;
                            return Ok(Some(Yield::One(self.text_slice(source, i, i + 2)?)));
                        }
                    }
                }
                let unit = self.text_at(source, i)?;
                *next += 1;
                Ok(Some(match *mode {
                    Mode::Values => Yield::One(unit),
                    Mode::Keys => Yield::One(Value::int(i as i64 + base)),
                    Mode::Pairs => Yield::Pair(Value::int(i as i64 + base), unit),
                }))
            }
            Cursor::Range { next, stop, step, float } => {
                let v = *next;
                if !((*step > 0 && v < *stop) || (*step < 0 && v > *stop)) {
                    *cur = Cursor::Done;
                    return Ok(None);
                }
                *next = v.saturating_add(*step);
                Ok(Some(Yield::One(if *float { Value::num(v as f64) } else { Value::int(v) })))
            }
            Cursor::Driven { function, state, control } => {
                let results = self.call_values(function, vec![state.clone(), control.clone()])?;
                let first = results.first().cloned().unwrap_or(Value::NIL);
                if first.is_nil() {
                    *cur = Cursor::Done;
                    return Ok(None);
                }
                *control = first;
                Ok(Some(Yield::Many(results)))
            }
            Cursor::Hooked { object, done, value } => {
                let Some(next) = self.hook(object, Hook::Next) else { return self.raise(abi::NOT_ITERABLE) };
                let result = match self.call_value(&next, vec![object.clone()]) {
                    Ok(v) => v,
                    Err(status) => {
                        return if self.t_stopped(status)? { Ok(None) } else { Err(status) };
                    }
                };
                if !rules.has(Rules::ITERATOR_RECORDS) { return Ok(Some(Yield::One(result))); }
                let finished = self.field(&result, done)?;
                if self.truthy(&finished)? { return Ok(None); }
                Ok(Some(Yield::One(self.field(&result, value)?)))
            }
            Cursor::Mapped { function, sources } => {
                let mut args = Vec::new();
                for source in sources.iter() {
                    match self.advance(source)? {
                        Some(v) => self.push(&mut args, v)?,
                        None => return Ok(None),
                    }
                }
                Ok(Some(Yield::One(self.call_value(function, args)?)))
            }
            Cursor::Filtered { function, source } => loop {
                let Some(item) = self.advance(source)? else { return Ok(None) };
                let keep = if function.is_nil() {
                    self.truthy(&item)?
                } else {
                    let verdict = self.call_free(function, vec![item.clone()])?;
                    self.truthy(&verdict)?
                };
                if keep { return Ok(Some(Yield::One(item))); }
            },
            Cursor::Zipped { sources } => {
                if sources.is_empty() { return Ok(None); }
                let mut row = Vec::new();
                for source in sources.iter() {
                    match self.advance(source)? {
                        Some(v) => self.push(&mut row, v)?,
                        None => return Ok(None),
                    }
                }
                Ok(Some(Yield::Many(row)))
            }
            Cursor::Enumerated { source, next } => {
                let Some(item) = self.advance(source)? else { return Ok(None) };
                let index = *next;
                *next = index.saturating_add(1);
                Ok(Some(Yield::Pair(Value::int(index), item)))
            }
            Cursor::Buffer { items, next } => {
                let Some(item) = items.get(*next).cloned() else {
                    *cur = Cursor::Done;
                    return Ok(None);
                };
                *next += 1;
                Ok(Some(Yield::One(if item.tag() == abi::HOLE { Value::NIL } else { item })))
            }
            Cursor::Ordered { source, keys, next, mode } => loop {
                let Some(key) = keys.get(*next).cloned() else {
                    *cur = Cursor::Done;
                    return Ok(None);
                };
                *next += 1;
                if let Some(value) = self.lookup(source, &key)? {
                    return Ok(Some(match *mode {
                        Mode::Keys => Yield::One(key),
                        Mode::Values => Yield::One(value),
                        Mode::Pairs => Yield::Pair(key, value),
                    }));
                }
            },
            Cursor::Done => Ok(None),
        }
    }

    /// The next value of an iterator: a generator, a cursor or an object with a Next hook.
    pub fn advance(&self, it: &Value) -> Res<Option<Value>> {
        if on_cursor(it, |_| ()).is_some() {
            return match self.t_step(it)? {
                None => Ok(None),
                Some(Yield::One(v)) => Ok(Some(v)),
                Some(Yield::Pair(k, v)) => self.t_tuple(&[k, v]).map(Some),
                Some(Yield::Many(values)) => self.t_tuple(&values).map(Some),
            };
        }
        #[cfg(feature = "aot-fiber")]
        if fiber_receiver(it).is_some() { return self.advance_fiber(it); }
        if self.t_shape(it).is_some() && self.hook(it, Hook::Next).is_some() {
            let hooked = self.t_new_hooked(it)?;
            return self.advance(&hooked);
        }
        self.raise(abi::NOT_ITERABLE)
    }

    /// Every value of an iterable.
    pub fn collect(&self, v: &Value) -> Res<Vec<Value>> {
        if !self.rules().has(Rules::ITERATES_PAIRS) && self.hook(v, Hook::Iterate).is_none() {
            let direct = v.with_table(|t| {
                if !matches!(t.kind, abi::LIST | abi::TUPLE) { return None; }
                let mut out = Vec::new();
                if out.try_reserve_exact(t.items.len()).is_err() { return Some(Err(())); }
                out.extend(t.items.iter().map(|x| if x.tag() == abi::HOLE { Value::NIL } else { x.clone() }));
                Some(Ok(out))
            }).flatten();
            match direct {
                Some(Ok(out)) => return Ok(out),
                Some(Err(())) => return self.exhausted(),
                None => {}
            }
        }
        let it = self.iterate(v, 3)?;
        let mut out = Vec::new();
        while let Some(x) = self.advance(&it)? { self.push(&mut out, x)?; }
        Ok(out)
    }

    /// Abandon an unfinished iterator.
    pub(super) fn t_close(&self, it: &Value) -> Res<()> { self.t_close_result(it).map(drop) }

    /// Abandon an iterator and return what its closing function returned, and whether it had one.
    pub(super) fn t_close_result(&self, it: &Value) -> Res<(Value, bool)> {
        if let Some(old) = on_cursor(it, |c| core::mem::replace(c, Cursor::Done)) {
            if let Cursor::Hooked { object, .. } = &old {
                if let Some(close) = self.hook(object, Hook::Return) {
                    return self.call_value(&close, vec![object.clone()]).map(|v| (v, true));
                }
            }
            match &old {
                Cursor::Mapped { sources, .. } | Cursor::Zipped { sources } => {
                    for source in sources { self.t_close(source)?; }
                }
                Cursor::Filtered { source, .. } | Cursor::Enumerated { source, .. } => self.t_close(source)?,
                _ => {}
            }
            return Ok((Value::NIL, false));
        }
        #[cfg(feature = "aot-fiber")]
        if fiber_receiver(it).is_some() {
            return self.intrinsic(Intrinsic::IteratorReturn, vec![it.clone()]).map(|v| (v, true));
        }
        Ok((Value::NIL, false))
    }

    /// A step of a cursor, or of another iterator as a single value.
    pub(super) fn t_step_any(&self, it: &Value) -> Res<Option<Yield>> {
        if on_cursor(it, |_| ()).is_some() { return self.t_step(it); }
        Ok(self.advance(it)?.map(Yield::One))
    }

    pub(super) fn t_is_iterator(&self, v: &Value) -> bool {
        #[cfg(feature = "aot-fiber")]
        if fiber_receiver(v).is_some() { return true; }
        on_cursor(v, |_| ()).is_some()
    }
}

/// The value of a canonical array index spelled by `bytes`.
fn index_of(bytes: &[u8]) -> Option<u32> {
    if bytes.is_empty() || bytes.len() > 10 || !bytes.iter().all(u8::is_ascii_digit) { return None; }
    if bytes.len() > 1 && bytes[0] == b'0' { return None; }
    let n: u64 = bytes.iter().fold(0, |n, d| n * 10 + u64::from(d - b'0'));
    u32::try_from(n).ok().filter(|n| *n != u32::MAX)
}

fn reserve_keys(ctx: &Context, out: &mut Vec<Value>, n: usize) -> Res<()> {
    if out.try_reserve_exact(n).is_err() { return ctx.exhausted(); }
    Ok(())
}
