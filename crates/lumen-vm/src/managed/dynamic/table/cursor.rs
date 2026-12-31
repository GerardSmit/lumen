//! Iterators: positions over lists, maps and text, ranges, functions and
//! hooks, and the adapters built on them. Iterating while the source changes
//! stays memory safe: a list cursor is a position, a map cursor a count of
//! insertions.
use alloc::vec;
use super::*;
use super::keys::Shown;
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
    /// A live typed view. Only the owner and position survive a callback.
    #[cfg(feature = "aot-buffer")]
    TypedValues { source: Value, next: usize },
    /// The array part, then the hashed entries, of a table. The size is what [`Table::walked`] tells.
    Entries { source: Value, array: usize, cursor: u64, mode: Mode, size: usize },
    /// Positions in text units, or bytes for a value walk of ordinary text.
    Units { source: Value, next: usize, total: usize, mode: Mode },
    /// The positions of a list as the language counts them, holes too, or with `pairs` those and the elements.
    Indexed { source: Value, next: usize, pairs: bool },
    /// Integers, or doubles with the same values when `float` is set.
    Range { next: i64, stop: i64, step: i64, float: bool },
    /// Calls `function(state, control)` until its first result is NIL.
    Driven { function: Value, state: Value, control: Value },
    /// Calls the Next hook of `object`. `done` and `value` name the fields of
    /// its records when the language has them. What the hook of a `deferred` one
    /// answers is awaited before it is read. A `next` that is not NIL is called in place of the hook.
    Hooked { object: Value, done: Value, value: Value, next: Value, deferred: bool },
    /// Calls `function` with one value of each source.
    Mapped { function: Value, sources: Vec<Value> },
    /// Keeps the values `function` accepts. NIL tests the value itself.
    Filtered { function: Value, source: Value },
    Zipped { sources: Vec<Value> },
    Enumerated { source: Value, next: i64 },
    Buffer { items: Vec<Value>, next: usize },
    /// Own fields captured before the first step, with no intermediate pair lists.
    Pairs { items: Vec<(Value, Value)>, next: usize },
    #[cfg(feature = "aot-regex")]
    Matches(alloc::boxed::Box<super::super::library::regex::Matches>),
    /// The keys of an object in the order of its language: index keys ascending, then the others.
    Ordered { source: Value, keys: Vec<Value>, next: usize, mode: Mode },
    /// Fixed text positions, then a cursor over added fields. Stepping a position
    /// never copies the snapshot of those fields or consults the object again.
    TextFields { text: Value, next: usize, units: usize, mode: Mode, fields: Value },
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

    /// Whether its steps are those of other iterators or calls.
    fn asks_others(&self) -> bool {
        matches!(self, Self::Driven { .. } | Self::Hooked { .. } | Self::Mapped { .. } | Self::Filtered { .. } | Self::Zipped { .. }
            | Self::Enumerated { .. })
    }

    /// Reports the values this cursor holds, in the order of the paging protocol.
    pub fn trace<V: Visitor<Payload>>(&self, from: usize, limit: usize, visitor: &mut V) -> Option<usize> {
        let (fixed, rest): ([Option<&Value>; 4], &[Value]) = match self {
            Self::Items { source, .. } | Self::Entries { source, .. } | Self::Units { source, .. }
            | Self::Enumerated { source, .. } | Self::Indexed { source, .. } => ([Some(source), None, None, None], &[]),
            #[cfg(feature = "aot-buffer")]
            Self::TypedValues { source, .. } => ([Some(source), None, None, None], &[]),
            Self::Driven { function, state, control } => ([Some(function), Some(state), Some(control), None], &[]),
            Self::Hooked { object, done, value, next, .. } => ([Some(object), Some(done), Some(value), Some(next)], &[]),
            Self::Mapped { function, sources } => ([Some(function), None, None, None], sources.as_slice()),
            Self::Filtered { function, source } => ([Some(function), Some(source), None, None], &[]),
            Self::Zipped { sources } => ([None; 4], sources.as_slice()),
            Self::Buffer { items, .. } => ([None; 4], items.as_slice()),
            Self::Pairs { items, .. } => {
                // A page can start at the value of a pair. Seek before
                // flattening so later pages never walk earlier entries.
                let tail = items.get(from / 2..)?;
                return trace(tail.iter().flat_map(|(k, v)| [k, v]), from % 2, limit, visitor)
                    .map(|next| from / 2 * 2 + next);
            }
            #[cfg(feature = "aot-regex")]
            Self::Matches(matches) => {
                let [regex, text] = matches.owners();
                ([Some(regex), Some(text), None, None], &[])
            }
            Self::Ordered { source, keys, .. } => ([Some(source), None, None, None], keys.as_slice()),
            Self::TextFields { text, fields, .. } => ([Some(text), Some(fields), None, None], &[]),
            Self::Range { .. } | Self::Done => ([None; 4], &[]),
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

/// A private cursor owns its source in the iterator register. Closing or
/// exhausting it releases that owner even if the register is never reused.
const ITEMS_DONE: Value = Value::plain(Word { tag: abi::NIL, aux: abi::FRAME_ITEMS, bits: 0 });

/// The low bytes of the aux of a private cursor that is no [`Held::Items`]. The high one tells which.
const STEPS: u32 = u32::from_le_bytes(*b"STP\0");
const _: () = assert!(STEPS | 4 << 24 == abi::FRAME_POSITIONS);

/// What a private cursor goes over, in the aux of the iterator register. The first scratch word is the
/// position in the elements. Entries have the cursor of [`Table::entry_at`] in the second one and in
/// the third the size to watch, or -1. For the characters of a text in a unit mode see [`abi::FRAME_CHARACTERS`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Held {
    Items,
    Entries(Mode),
    Indexed(bool),
    Characters(u32),
}

impl Held {
    fn aux(self) -> u32 {
        let which = match self {
            Self::Items => return abi::FRAME_ITEMS,
            Self::Entries(Mode::Values) => 0,
            Self::Entries(Mode::Keys) => 1,
            Self::Entries(Mode::Pairs) => 2,
            Self::Indexed(false) => 3,
            Self::Indexed(true) => 4,
            Self::Characters(mode) => 5 + mode,
        };
        STEPS | which << 24
    }

    fn of(word: Word) -> Option<Self> {
        let text = matches!(word.tag, abi::TEXT | abi::SHORT);
        if !text && !matches!(word.tag, abi::REF | abi::NIL) { return None; }
        if word.aux == abi::FRAME_ITEMS { return Some(Self::Items); }
        if word.aux & 0xff_ffff != STEPS { return None; }
        Some(match word.aux >> 24 {
            which @ 5..=7 if text => Self::Characters(which - 5),
            _ if text => return None,
            0 => Self::Entries(Mode::Values),
            1 => Self::Entries(Mode::Keys),
            2 => Self::Entries(Mode::Pairs),
            3 => Self::Indexed(false),
            4 => Self::Indexed(true),
            _ => return None,
        })
    }

    /// The source, owned by the register of its cursor.
    fn owner(self, v: &Value) -> Value {
        let mut pinned = v.clone();
        pinned.0.aux = self.aux();
        pinned
    }
}

/// The text of a [`Held::Characters`] in register `r`, with the aux that a text has.
fn held_text(regs: &Regs, r: u32, mode: u32) -> Value {
    let mut text = regs.get(r);
    text.0.aux = mode;
    text
}

/// The private cursors that the compiler can continue.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Frame {
    items: bool,
    #[cfg(feature = "aot-buffer")]
    views: bool,
    entries: bool,
}

impl Frame {
    const SHARED: Self = Self {
        items: false,
        #[cfg(feature = "aot-buffer")]
        views: false,
        entries: false,
    };
    const ENTRIES: Self = Self { entries: true, ..Self::SHARED };

    fn asked(r: &Regs, scratch: u32) -> Self {
        let Some(at) = scratch.checked_sub(1) else { return Self::SHARED };
        let asks = |at: u32| match r.word(at) {
            Word { tag: abi::NIL | abi::INT, aux, .. } => aux,
            _ => 0,
        };
        let first = asks(at);
        #[cfg(feature = "aot-buffer")]
        let views = first == abi::FRAME_VIEWS;
        #[cfg(not(feature = "aot-buffer"))]
        let views = false;
        let items = views || first == abi::FRAME_ITEMS;
        Self {
            items,
            #[cfg(feature = "aot-buffer")]
            views,
            entries: items && asks(at + 1) == abi::FRAME_ENTRIES,
        }
    }
}

/// The same positioning and hole rules for boxed and register cursors.
fn item_from(source: &Value, from: usize, mode: Mode) -> Option<(usize, Value)> {
    source.read_table(|t| {
        let skip = mode != Mode::Values || t.kind != abi::LIST;
        let mut i = from;
        loop {
            let v = t.items.get(i)?;
            // A hole in a list is a value too: see `t_present`.
            if v.tag() != abi::HOLE || !skip { return Some((i, v.clone())); }
            i += 1;
        }
    })?
}

/// The next entry of the array part from `from` on, else of the hashed part from `cursor` on, and where
/// the array part goes on.
fn entry_from(t: &Table, from: usize, cursor: &mut u64, base: i64) -> Option<(usize, Value, Prop)> {
    let mut i = from;
    while let Some(v) = t.items.get(i) {
        if v.tag() != abi::HOLE { return Some((i + 1, Value::int(i as i64 + base), Prop::Plain(v.clone()))); }
        i += 1;
    }
    t.entry_at(cursor).map(|(k, p)| (i, k, p))
}

/// The element at a position, which can be a hole.
fn indexed_from(source: &Value, at: usize) -> Option<Value> { source.read_table(|t| t.items.get(at).cloned())? }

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
        self.try_storage(|| items.try_reserve_exact(values.len()).ok())?;
        items.extend(values.iter().cloned());
        self.new_list(abi::TUPLE, items)
    }

    /// A pair that reaches the program whole. A language whose iterators answer with records has no
    /// tuples: its pairs are ordinary lists.
    pub(in crate::managed::dynamic) fn t_whole_pair(&self, key: Value, value: Value) -> Res<Value> {
        let pair = if self.rules().has(Rules::ITERATOR_RECORDS) { abi::LIST } else { abi::TUPLE };
        self.new_list_of(pair, [key, value].into_iter())
    }

    fn t_mode(&self, kind: u32, mode: u32) -> Mode {
        match mode {
            0 => Mode::Values,
            1 => Mode::Keys,
            2 => Mode::Pairs,
            _ => {
                let rules = self.rules();
                match kind {
                    abi::LIST | abi::TUPLE | abi::VALUE if !rules.item_values(mode) => Mode::Pairs,
                    abi::LIST | abi::TUPLE | abi::VALUE | abi::SET => Mode::Values,
                    _ if rules.has(Rules::ITERATES_KEYS) => Mode::Keys,
                    _ => Mode::Pairs,
                }
            }
        }
    }

    /// An iterator over a value. `mode` is 0 values, 1 keys, 2 pairs, 3 the language default.
    pub fn iterate(&self, v: &Value, mode: u32) -> Res<Value> {
        self.t_iterate(v, mode, 0, Frame::SHARED)
    }

    /// The compiler reserves three scratch words when only Next and
    /// result-free CloseIterator can observe this iterator. Older callers
    /// request just the range optimization, with zero aux in all three.
    pub(super) fn t_iterate_reg(&self, r: &Regs, dst: u32, src: u32, scratch: u32, mode: u32) -> Res<()> {
        let frame = Frame::asked(r, scratch);
        // The register that held the only reference to an iterator is where its cursor goes.
        if frame.entries && dst == src && (mode != 3 || self.steps_as_declared()) {
            if let Some((held, places)) = r.peek(src, Self::t_take_held) {
                r.set(dst, held);
                for (i, n) in places.into_iter().enumerate() { r.set(scratch - 1 + i as u32, Value::int(n)); }
                return Ok(());
            }
        }
        let iterator = self.t_iterate(&r.get(src), mode, 0, frame)?;
        r.set(dst, iterator);
        if scratch != 0 {
            if frame != Frame::SHARED {
                r.set(scratch - 1, Value::int(0));
                match Held::of(r.word(dst)) {
                    Some(Held::Items) => return Ok(()),
                    Some(Held::Characters(mode)) => {
                        let (at, len) = self.text_bytes(&held_text(r, dst, mode)).unwrap_or((0, 0));
                        r.set(scratch, Value::int(at as i64));
                        r.set(scratch + 1, Value::int(len as i64));
                        return Ok(());
                    }
                    Some(_) => {
                        let size = r.peek(dst, |v| self.t_watched(v));
                        r.set(scratch, Value::int(0));
                        r.set(scratch + 1, Value::int(size as i64));
                        return Ok(());
                    }
                    None => {}
                }
            }
            if let Some(range) = r.peek(dst, |it| self.t_take_range(it)) {
                for (i, n) in range.into_iter().enumerate() { r.set(scratch - 1 + i as u32, Value::int(n)); }
                r.set(dst, Value::HOLE);
            }
        }
        Ok(())
    }

    /// What a walk over the entries of `v` remembers of it. See [`Table::walked`].
    fn t_watched(&self, v: &Value) -> usize {
        v.read_table(|t| t.walked(self.rules().has(Rules::MUTATION_CHECK))).unwrap_or(usize::MAX)
    }

    /// The cursor of an iterator that only `it` refers to, as an owner and its scratch words, when it steps
    /// without a function of the program.
    fn t_take_held(it: &Value) -> Option<(Value, [i64; 3])> {
        if it.payload()?.strong() != 1 { return None; }
        on_cursor(it, |c| Some(match c {
            Cursor::Items { source, next, mode: Mode::Values } if matches!(source.table_kind(), Some(abi::LIST | abi::TUPLE)) =>
                (Held::Items.owner(source), [*next as i64, 0, 0]),
            Cursor::Entries { source, array, cursor, mode, size } if matches!(source.table_kind(), Some(abi::MAP | abi::SET)) =>
                (Held::Entries(*mode).owner(source), [*array as i64, *cursor as i64, *size as i64]),
            Cursor::Indexed { source, next, pairs } => (Held::Indexed(*pairs).owner(source), [*next as i64, 0, 0]),
            _ => return None,
        }))?
    }

    fn t_iterate(&self, v: &Value, mode: u32, depth: u32, frame: Frame) -> Res<Value> {
        if depth > 16 { return self.raise(abi::STACK_LIMIT); }
        // Only what a program asks for with the way of its language. The library asks for something certain.
        if mode == 3 && !self.steps_as_declared() {
            if let Some(it) = self.t_iterate_replaced(v, depth)? { return Ok(it); }
        }
        // Nothing but the library goes over a map or set that has entries alone.
        if let Some(kind) = v.read_table(|t| t.entries_alone().then_some(t.kind)).flatten() {
            return if frame.entries { Ok(Held::Entries(self.t_mode(kind, mode)).owner(v)) } else { self.t_iterate_table(v, kind, mode) };
        }
        if on_cursor(v, |_| ()).is_some() { return Ok(v.clone()); }
        #[cfg(feature = "aot-fiber")]
        if fiber_receiver(v).is_some() { return Ok(v.clone()); }
        let rules = self.rules();
        if let Some((kind, _)) = self.t_shape(v) {
            if let Some(h) = self.hook(v, Hook::Iterate) {
                let made = self.call_value(&h, vec![v.clone()])?;
                if made.same(v) { return self.t_new_hooked(v, false); }
                return self.t_iterate(&made, 3, depth + 1, Frame::SHARED);
            }
            if self.hook(v, Hook::Next).is_some() { return self.t_new_hooked(v, false); }
            if kind == abi::OBJECT && rules.has(Rules::FIELD_ROLES) && self.hook(v, Hook::GetIndex).is_some() {
                if let Some(made) = self.t_sequence_iterator(v)? { return self.t_iterate(&made, 3, depth + 1, Frame::SHARED); }
            }
            if let Some(inner) = self.unboxed(v) { return self.t_iterate(&inner, mode, depth + 1, Frame::SHARED); }
            // Only a new, ordinary cursor. An existing cursor or one
            // supplied by a hook can have aliases and keeps its identity.
            if frame.items && matches!(kind, abi::LIST | abi::TUPLE) && self.t_mode(kind, mode) == Mode::Values {
                return Ok(Held::Items.owner(v));
            }
            if frame.entries && matches!(kind, abi::MAP | abi::SET) {
                return Ok(Held::Entries(self.t_mode(kind, mode)).owner(v));
            }
            if mode == 3 && matches!(kind, abi::OBJECT | abi::CLASS) && rules.has(Rules::ITERABLES_ONLY) { return self.t_not_iterable(v); }
            return self.t_iterate_table(v, kind, mode);
        }
        #[cfg(feature = "aot-buffer")]
        if let Some(info) = self.typed_info(v) {
            if info.lenient() && rules.has(Rules::ITERATOR_RECORDS) && self.t_mode(abi::LIST, mode) == Mode::Values {
                self.typed_iterator_len(&info)?;
                if frame.views { return Ok(Held::Items.owner(v)); }
                return self.t_new_cursor(Cursor::TypedValues { source: v.clone(), next: 0 });
            }
            return self.t_iterate(&self.typed_list(&info)?, mode, depth + 1, frame);
        }
        #[cfg(feature = "aot-buffer")]
        if let Some(items) = self.frozen_items(v) { return self.iterate(&items?, mode); }
        if v.is_text() {
            let mode = self.t_mode(abi::SET, mode);
            if frame.entries && mode == Mode::Values && self.text_bytes(v).is_some() { return Ok(Held::Characters(rules.units()).owner(v)); }
            let total = if mode == Mode::Values { self.text_walk_end(v) } else { self.text_units(v) };
            return self.t_new_cursor(Cursor::Units { source: v.clone(), next: 0, total, mode });
        }
        if !rules.has(Rules::ITERABLES_ONLY) && self.t_is_function(v) {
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
        self.t_not_iterable(v)
    }

    /// An iterator over `v` where a program changed how the library goes over values. None when `v` is iterated as ever.
    #[cold]
    fn t_iterate_replaced(&self, v: &Value, depth: u32) -> Res<Option<Value>> {
        if let Some(kind) = self.t_steps_over(v) { return self.t_stepped(v, kind); }
        let Some(kind) = declared::gone_over(v) else { return Ok(None) };
        if self.hook(v, Hook::Iterate).is_some() { return Ok(None); }
        match self.t_replaced(v, kind, Hook::Iterate)? {
            None => {}
            Some(make) if make.is_nil() => return self.t_not_iterable(v),
            Some(make) => {
                let made = self.call_value(&make, vec![v.clone()])?;
                if made.same(v) { return self.t_new_hooked(v, false).map(Some); }
                return self.t_iterate(&made, 3, depth + 1, Frame::SHARED).map(Some);
            }
        }
        if self.t_kept(declared::steps_of(kind), Hook::Next) { return Ok(None); }
        let made = self.t_iterate(v, self.t_own_mode(v), depth + 1, Frame::SHARED)?;
        self.t_stepped(&made, kind)
    }

    /// An iterator that steps `it`, one of the library's over a value of the kind, by the function that the program
    /// put in the place of how these step. The loop keeps the function that it began with.
    fn t_stepped(&self, it: &Value, kind: u8) -> Res<Option<Value>> {
        match self.t_replaced(it, declared::steps_of(kind), Hook::Next)? {
            None => Ok(None),
            Some(next) if next.is_nil() => self.t_not_iterable(it),
            Some(next) => self.t_new_stepped(it, next, false).map(Some),
        }
    }

    /// The mode that the default one is for a value that the library goes over.
    fn t_own_mode(&self, v: &Value) -> u32 {
        match self.t_mode(v.table_kind().unwrap_or(abi::SET), 3) { Mode::Values => 0, Mode::Keys => 1, Mode::Pairs => 2 }
    }

    /// The kind of value that an iterator of the library goes over, while it is not at its end.
    pub(in crate::managed::dynamic) fn t_steps_over(&self, it: &Value) -> Option<u8> {
        on_cursor(it, |c| match c {
            Cursor::Items { source, .. } | Cursor::Indexed { source, .. } | Cursor::Entries { source, .. } | Cursor::Units { source, .. } =>
                declared::gone_over(source),
            #[cfg(feature = "aot-buffer")]
            Cursor::TypedValues { .. } => Some(abi::ON_TYPED),
            _ => None,
        }).flatten()
    }

    /// Whether an iterator goes over the matches of a pattern.
    pub(in crate::managed::dynamic) fn t_steps_over_matches(&self, it: &Value) -> bool {
        on_cursor(it, |c| match c {
            #[cfg(feature = "aot-regex")]
            Cursor::Matches(_) => true,
            _ => false,
        }) == Some(true)
    }

    #[cold]
    fn t_not_iterable<T>(&self, v: &Value) -> Res<T> {
        let mut shown = self.kind_name(v);
        if v.tag() == abi::BOOL || v.as_num().is_some() {
            shown.push(' ');
            shown.push_str(&self.display_plain(v, false).unwrap_or_default());
        }
        self.raise_with(abi::NOT_ITERABLE, abi::MSG_ITERATE, vec![shown])
    }

    /// Whether [`Context::iterate_own`] goes over the fields that `v` itself has, each of them once.
    pub(in crate::managed::dynamic) fn t_iterates_fields(&self, v: &Value) -> bool {
        matches!(self.t_shape(v), Some((abi::OBJECT | abi::CLASS, _))) && self.unboxed(v).is_none()
    }

    /// An iterator over the own elements of a value. An object's own way to iterate plays no part.
    pub(in crate::managed::dynamic) fn iterate_own(&self, v: &Value, mode: u32) -> Res<Value> {
        #[cfg(feature = "aot-buffer")]
        if let Some(info) = self.typed_info(v).filter(|i| i.text_indices(self.rules())) {
            let items = self.t_view_properties(v, &info, self.t_mode(abi::LIST, mode), false)?;
            return self.t_new_cursor(Cursor::Buffer { items, next: 0 });
        }
        match self.t_shape(v) {
            Some((kind, _)) if self.t_iterates_fields(v) => self.t_iterate_table(v, kind, mode),
            Some((abi::MAP | abi::SET, _)) if v.collection_fields().is_some() => {
                let shown = self.t_field_keys(v, false)?;
                let keys = self.t_ordered_keys(&shown)?.unwrap_or(shown);
                self.t_new_cursor(Cursor::Ordered { source: v.clone(), keys, next: 0, mode: self.t_mode(abi::OBJECT, mode) })
            }
            _ => self.iterate(v, mode),
        }
    }

    /// An iterator over a list, map or set, however the program iterates it. A member of a set is its own key.
    pub(in crate::managed::dynamic) fn iterate_entries(&self, v: &Value, mode: u32) -> Res<Option<Value>> {
        match v.table_kind() {
            Some(kind @ (abi::LIST | abi::MAP | abi::SET)) => self.t_iterate_table(v, kind, mode).map(Some),
            _ => Ok(None),
        }
    }

    /// Small integral doubles and both signs of zero share integer hash
    /// keys. Reconstruct the public Number only in hosts that requested
    /// that representation. A wide integer must still look itself up.
    fn collection_key(&self, key: Value) -> Value {
        let rules = self.rules();
        if key.tag() == abi::INT && rules.has(Rules::NUMERIC_KEYS_UNIFY) && rules.has(Rules::DOUBLE_NUMBERS) {
            let n = key.word().bits as i64;
            let number = crate::managed::dynamic::library::int_out(self, n);
            if number.as_index() == Some(n) { return number; }
        }
        key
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
            Some(Some(Some((k, Prop::Plain(v) | Prop::Locked(_, v))))) => Some(Some((self.collection_key(k), v))),
            Some(Some(Some((_, Prop::Getset(_))))) => None,
        })
    }

    /// Snapshot names only. Release the table borrow before sorting keys or invoking a getter.
    pub(in crate::managed::dynamic) fn t_field_keys(&self, v: &Value, all: bool) -> Res<Vec<Value>> {
        self.t_field_snapshot(v, all).map(|(keys, _)| keys)
    }

    /// The names of the fields that a list has beside its elements, in the order enumeration shows them: `all`, or
    /// those that it does show. None for another value, and where fields are no keys.
    pub(in crate::managed::dynamic) fn t_list_names(&self, v: &Value, all: bool) -> Res<Option<Vec<Value>>> {
        let rules = self.rules();
        if v.table_kind() != Some(abi::LIST) || !rules.has(Rules::TEXT_KEYS) || !rules.has(Rules::FIELDS_ARE_KEYS) { return Ok(None); }
        let names = self.t_field_keys(v, all)?;
        Ok(Some(self.t_ordered_keys(&names)?.unwrap_or(names)))
    }

    fn t_field_snapshot(&self, v: &Value, all: bool) -> Res<(Vec<Value>, Option<Value>)> {
        let fields = v.collection_fields();
        let keys = fields.as_ref().unwrap_or(v).read_table(|t| {
            let mut keys = Vec::new();
            keys.try_reserve_exact(t.entries()).ok()?;
            if all { keys.extend(t.every_key().cloned()); } else { keys.extend(t.first_keys().cloned()); }
            Some((keys, t.text_elements().cloned()))
        });
        match keys {
            Some(Some(keys)) => Ok(keys),
            Some(None) => self.exhausted(),
            None => Ok((Vec::new(), None)),
        }
    }

    /// Indexed properties precede the view's own string names. Element
    /// iteration is independent of these fields, even when they have getters.
    #[cfg(feature = "aot-buffer")]
    fn t_view_properties(&self, v: &Value, info: &super::super::typed::Info, mode: Mode, all: bool) -> Res<Vec<Value>> {
        let mut out = Vec::new();
        let count = self.typed_count(info);
        reserve_keys(self, &mut out, count)?;
        for i in 0..count {
            out.push(match mode {
                Mode::Keys => self.t_key(i, 0)?,
                Mode::Values => self.typed_read(info, i)?,
                Mode::Pairs => self.t_tuple(&[self.t_key(i, 0)?, self.typed_read(info, i)?])?,
            });
        }
        if let Some(fields) = self.typed_fields(v) {
            let names = self.t_field_keys(&fields, all)?;
            let keys = self.t_ordered_keys(&names)?.unwrap_or(names);
            reserve_keys(self, &mut out, keys.len())?;
            for key in keys {
                if mode == Mode::Keys {
                    out.push(key);
                    continue;
                }
                // A previous getter may have deleted a later property. Never
                // substitute a value from the prototype for a missing own key.
                if fields.read_table(|t| t.is_hidden(&key)) == Some(true) { continue; }
                if let Some(value) = self.t_view_own(v, &key, true)? {
                    out.push(if mode == Mode::Pairs { self.t_tuple(&[key, value])? } else { value });
                }
            }
        }
        Ok(out)
    }

    /// Reuse a complete, ordinary source layout on an empty spread target.
    /// The fields are data, their insertion order is already the language's
    /// order, and neither getters nor target setters run. Clone each value
    /// into new storage. Only the immutable shape is shared.
    pub(in crate::managed::dynamic) fn t_spread_slots(&self, target: &Value, source: &Value) -> bool {
        if source.same(target) || self.rules().has(Rules::NIL_REMOVES) { return false; }
        let copied = source.read_table(|t| {
            if t.kind != abi::OBJECT || t.flags & BOXED != 0 || !t.map.is_empty() || !t.hidden.is_empty() || t.weak != 0
                || !t.keys.is_nil() || !t.items.is_empty() { return None; }
            let f = t.fixed.as_ref()?;
            if !f.shape.grows() || f.slots.is_empty() || f.slots.iter().any(|v| v.tag() == abi::HOLE) { return None; }
            if !f.shape.ordinary_names() { return None; }
            Some((f.shape.clone(), f.slots.len()))
        }).flatten();
        let Some((shape, count)) = copied else { return false };
        let address = shape.address();
        let mut first = self.t_root(abi::OBJECT).and_then(|root| target.first_fields(root));
        let done = target.add_to_table(None, |t| {
            if t.kind != abi::OBJECT || !t.bare() || t.frozen() || !t.items.is_empty()
                || t.flags & (READONLY | CLOSED | SEALED | BOXED) != 0 || !t.hidden.is_empty()
                || !t.keys.is_nil() || t.weak != 0
                || t.fixed.as_ref().is_some_and(|f| !f.shape.grows() || !f.shape.names.is_empty()) { return None; }
            t.unnamed = false;
            if t.fixed.is_none() { t.fixed = first.take(); }
            let own = t.fixed.get_or_insert_with(|| Fixed { shape: shape.clone(), slots: Items::new() });
            // The room in the object is mostly enough. A copy mostly gets another field right after.
            if own.slots.capacity() < count { own.slots.try_reserve_exact((count + 2) & !1).ok()?; }
            source.read_table(|from| if let Some(f) = &from.fixed { for v in f.slots.iter() { own.slots.push(v.clone()); } });
            own.shape = shape;
            Some(())
        }).is_some();
        if let Some(root) = self.t_root(abi::OBJECT).filter(|_| done) { self.t_keep_copies(address, count, root); }
        done
    }

    /// Snapshot own keys first. Recheck each descriptor and read its value
    /// immediately before writing it. Both getters and assignment setters
    /// can mutate later properties. With exclusions, define data properties
    /// instead, even when the target inherits a setter.
    pub(in crate::managed::dynamic) fn t_copy_properties(
        &self, target: &Value, source: &Value, exclusions: Option<&[Value]>,
    ) -> Res<()> {
        if source.is_empty() { return Ok(()); }
        if exclusions.is_none() && self.t_join(target, source, true) { return Ok(()); }
        let whole = match exclusions {
            Some(keys) => keys.is_empty(),
            None => self.t_listed(source).is_some_and(|shape| self.t_adds_plainly(target, &shape)),
        };
        if whole && (self.t_spread_slots(target, source) || exclusions.is_some() && self.t_join(target, source, false)) { return Ok(()); }
        let mut excluded = Vec::new();
        if let Some(keys) = exclusions {
            reserve_keys(self, &mut excluded, keys.len())?;
            for key in keys { excluded.push(self.t_normal(abi::OBJECT, key)?); }
        }
        let skip = |key: &Value| excluded.iter().any(|k| self.identical(k, key));
        let write = |key: Value, value| match exclusions {
            Some(_) => self.t_define(target, &key, value, true),
            // The library refuses what an assignment of the program may ignore.
            None if self.rules().has(Rules::IGNORED_WRITES) && self.write_refused(target, &key)? => self.raise(abi::TYPE),
            None => self.set(target, key, value),
        };
        let copy_units = |text: &Value| -> Res<()> {
            for i in 0..self.text_units(text) {
                let key = self.t_key(i, 0)?;
                if !skip(&key) { write(key, self.text_at(text, i)?)?; }
            }
            Ok(())
        };
        let copy_field = |fields: &Value, key: &Value| -> Res<()> {
            if fields.read_table(|t| t.is_hidden(key)) == Some(true) { return Ok(()); }
            let value = match self.t_own_prop(fields, key, self.hash(key)?) {
                Some(Prop::Plain(v) | Prop::Locked(_, v)) => v,
                Some(Prop::Getset(g)) if g.get.is_nil() => Value::NIL,
                Some(Prop::Getset(g)) => self.t_call_getter(source, &g.get)?,
                None => return Ok(()),
            };
            write(key.clone(), value)
        };
        if let Some(shape) = self.t_listed(source).filter(|_| !source.same(target)) {
            for (at, name) in shape.names.iter().enumerate().filter(|(_, name)| !skip(name)) {
                // A setter of the target can change the source.
                match self.t_listed_at(source, &shape, at) {
                    Some(value) => match self.t_put_known(target, name, value) {
                        Ok(done) => done?,
                        Err(value) => write(name.clone(), value)?,
                    },
                    None => copy_field(source, name)?,
                }
            }
            return Ok(());
        }
        if super::super::library::is_plain_text(source) { return copy_units(source); }
        let kind = source.table_kind();
        let fields = match kind {
            Some(abi::OBJECT | abi::CLASS | abi::LIST) => Some(source.clone()),
            _ => source.collection_fields(),
        };
        #[cfg(feature = "aot-buffer")]
        let view = self.typed_info(source).filter(|i| i.text_indices(self.rules()));
        #[cfg(feature = "aot-buffer")]
        let fields = if view.is_some() { self.typed_fields(source) } else { fields };
        let (names, text) = match &fields {
            Some(table) => self.t_field_snapshot(table, true)?,
            None => (Vec::new(), None),
        };
        let ordered = self.t_ordered_keys(&names)?;
        if let Some(text) = text { copy_units(&text)?; }
        #[cfg(feature = "aot-buffer")]
        if let Some(info) = view {
            for i in 0..self.typed_count(&info) {
                let key = self.t_key(i, 0)?;
                if skip(&key) { continue; }
                let Some(current) = self.typed_info(source) else { return self.raise(abi::TYPE) };
                if i < self.typed_count(&current) { write(key, self.typed_read(&current, i)?)?; }
            }
        }
        if kind == Some(abi::LIST) {
            let positions = source.read_table(|t| {
                let mut out = Vec::new();
                out.try_reserve_exact(t.items.len()).ok()?;
                out.extend(t.items.iter().enumerate().filter_map(|(i, v)| (v.tag() != abi::HOLE).then_some(i)));
                Some(out)
            });
            let Some(Some(positions)) = positions else { return self.exhausted() };
            for i in positions {
                let key = self.t_key(i, 0)?;
                if skip(&key) { continue; }
                let v = source.read_table(|t| t.items.get(i).filter(|v| v.tag() != abi::HOLE).cloned()).flatten();
                if let Some(v) = v { write(key, v)?; }
            }
        }
        let Some(fields) = fields else { return Ok(()) };
        let strings = ordered.as_deref().unwrap_or(&names);
        let symbols = names.iter().filter(|k| super::super::text::is_symbol(k));
        for key in strings.iter().chain(symbols) {
            if !skip(key) { copy_field(&fields, key)?; }
        }
        Ok(())
    }

    fn t_iterate_table(&self, v: &Value, kind: u32, mode: u32) -> Res<Value> {
        let rules = self.rules();
        let mode = self.t_mode(kind, mode);
        if (kind == abi::OBJECT || kind == abi::CLASS) && rules.has(Rules::TEXT_KEYS) {
            let (shown, text) = self.t_field_snapshot(v, false)?;
            let ordered = self.t_ordered_keys(&shown)?;
            let fields = |keys| self.t_new_cursor(Cursor::Ordered { source: v.clone(), keys, next: 0, mode });
            if let Some(text) = text {
                let keys = ordered.unwrap_or(shown);
                let fields = if keys.is_empty() { Value::NIL } else { fields(keys)? };
                let units = self.text_units(&text);
                return self.t_new_cursor(Cursor::TextFields { text, next: 0, units, mode, fields });
            }
            if let Some(keys) = ordered { return fields(keys); }
        }
        self.t_new_cursor(match kind {
            abi::LIST | abi::TUPLE => Cursor::Items { source: v.clone(), next: 0, mode },
            _ => {
                Cursor::Entries { source: v.clone(), array: 0, cursor: 0, mode, size: self.t_watched(v) }
            }
        })
    }

    /// The own keys of a value, also those that enumeration skips, in the order of the language.
    pub(in crate::managed::dynamic) fn every_key(&self, v: &Value) -> Res<Vec<Value>> {
        #[cfg(feature = "aot-buffer")]
        if let Some(info) = self.typed_info(v).filter(|i| i.text_indices(self.rules())) {
            return self.t_view_properties(v, &info, Mode::Keys, true);
        }
        if !matches!(self.t_shape(v), Some((abi::OBJECT | abi::CLASS, _))) && v.collection_fields().is_none() {
            let mut keys = super::super::library::drain(self, &self.iterate(v, 1)?)?;
            if let Some(names) = self.t_list_names(v, true)? {
                reserve_keys(self, &mut keys, names.len() + 1)?;
                keys.push(self.new_text("length")?);
                keys.extend(names);
            }
            return Ok(keys);
        }
        let (mut all, text) = self.t_field_snapshot(v, true)?;
        let Some(text) = text else { return Ok(self.t_ordered_keys(&all)?.unwrap_or(all)) };
        // Length precedes any added string name, but follows all index names.
        reserve_keys(self, &mut all, 1)?;
        all.insert(0, self.new_text("length")?);
        let names = self.t_ordered_keys(&all)?.unwrap_or(all);
        let units = self.text_units(&text);
        let mut keys = Vec::new();
        reserve_keys(self, &mut keys, units.saturating_add(names.len()))?;
        for i in 0..units { keys.push(self.t_key(i, 0)?); }
        keys.extend(names);
        Ok(keys)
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
        // Most tables are already in order. Even converting a short key to
        // Text just to inspect its bytes would allocate a buffer.
        let Some(first) = all.iter().position(|k| !keys::ordinary_name(k)) else { return Ok(None) };
        let mut indexed: Vec<(u32, Value)> = Vec::new();
        let mut rest = Vec::new();
        reserve_keys(self, &mut rest, first)?;
        rest.extend(all[..first].iter().cloned());
        let mut changed = false;
        for key in all[first..].iter().cloned() {
            match keys::shown(&key) {
                Some(Shown::Never) => changed = true,
                Some(Shown::Number(n)) => {
                    changed = true;
                    self.push(&mut indexed, (n, key))?;
                }
                None if key.is_text() => return self.exhausted(),
                Some(Shown::InOrder) | None => self.push(&mut rest, key)?,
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
        let Some((object, true)) = self.t_hooked(it) else { return Ok(None) };
        let Some(next) = self.hook(&object, Hook::Next) else { return self.raise(abi::NOT_ITERABLE) };
        self.call_value(&next, vec![object]).map(Some)
    }

    /// The object whose hooks drive an iterator, and whether its answers are awaited.
    pub(in crate::managed::dynamic) fn t_hooked(&self, it: &Value) -> Option<(Value, bool)> {
        on_cursor(it, |c| match c { Cursor::Hooked { object, next, deferred, .. } if next.is_nil() => Some((object.clone(), *deferred)), _ => None }).flatten()
    }

    pub(in crate::managed::dynamic) fn t_new_hooked(&self, object: &Value, deferred: bool) -> Res<Value> {
        self.t_new_stepped(object, Value::NIL, deferred)
    }

    fn t_new_stepped(&self, object: &Value, next: Value, deferred: bool) -> Res<Value> {
        let (done, value) = if self.rules().has(Rules::ITERATOR_RECORDS) {
            (self.t_spelling(abi::NAME_DONE, "done")?, self.t_spelling(abi::NAME_VALUE, "value")?)
        } else {
            (Value::NIL, Value::NIL)
        };
        self.t_new_cursor(Cursor::Hooked { object: object.clone(), done, value, next, deferred })
    }

    /// Refuse what the `Next` role answered where it is no record and the language wants one.
    pub(in crate::managed::dynamic) fn t_check_step(&self, answer: &Value) -> Res<()> {
        if !super::super::library::is_primitive(self, answer) { return Ok(()); }
        if !self.words_error(abi::MSG_STEP) { return Ok(()); }
        self.raise_with(abi::TYPE, abi::MSG_STEP, vec![self.display_plain(answer, false).unwrap_or_default()])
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

    /// The next value, end and step of an integer range that only `it` refers to.
    pub(super) fn t_take_range(&self, it: &Value) -> Option<[i64; 3]> {
        if it.payload()?.strong() != 1 { return None; }
        on_cursor(it, |c| match *c {
            // Stepping past the end must not overflow.
            Cursor::Range { next, stop, step, float: false } if stop.checked_add(step).is_some() => Some([next, stop, step]),
            _ => None,
        })?
    }

    /// Advance a plain value without calling user code, allocating, or
    /// dropping the source. Safe while the iterator register is borrowed.
    /// Exhaustion and hooks are handled after the borrow ends.
    fn t_quick(&self, it: &Value) -> Option<Yield> {
        on_cursor(it, |c| match c {
            Cursor::Range { next, stop, step, float } => {
                let v = *next;
                if !((*step > 0 && v < *stop) || (*step < 0 && v > *stop)) { return None; }
                *next = v.saturating_add(*step);
                Some(Yield::One(if *float { Value::num(v as f64) } else { Value::int(v) }))
            }
            Cursor::Items { source, next, mode: Mode::Values } => {
                let (i, v) = item_from(source, *next, Mode::Values)?;
                if v.tag() == abi::HOLE { return None; }
                *next = i + 1;
                Some(Yield::One(v))
            }
            Cursor::Buffer { items, next } => {
                let v = items.get(*next)?;
                *next += 1;
                Some(Yield::One(if v.tag() == abi::HOLE { Value::NIL } else { v.clone() }))
            }
            Cursor::Pairs { items, next } => {
                let (key, value) = core::mem::take(items.get_mut(*next)?);
                *next += 1;
                Some(Yield::Pair(key, value))
            }
            Cursor::Units { source, next, total, mode: Mode::Values } if *next < *total => {
                let (v, after) = self.text_walk_quick(source, *next)?;
                *next = after;
                Some(Yield::One(v))
            }
            _ => None,
        })?
    }

    /// The caller tried t_quick first. An owned iterator keeps its source
    /// alive across callbacks and while replacing an exhausted cursor.
    fn t_step_other(&self, it: &Value) -> Res<Option<Yield>> {
        let Some(step) = on_cursor(it, |c| {
            if let Cursor::Ordered { source, next, mode, .. } = c {
                return Err((source.clone(), *next, *mode));
            }
            // Exhausted snapshots need no copy to release their contents.
            if matches!(c, Cursor::Pairs { .. } | Cursor::Buffer { .. }) { return Ok(core::mem::replace(c, Cursor::Done)); }
            // Matching cannot call the program. Move the prepared subject out
            // across allocations instead of copying it at every step.
            #[cfg(feature = "aot-regex")]
            if matches!(c, Cursor::Matches(_)) { return Ok(core::mem::replace(c, Cursor::Done)); }
            Ok(c.clone())
        }) else {
            return self.t_non_cursor(it).map(|v| v.map(Yield::One));
        };
        let mut cur = match step {
            Ok(cur) => cur,
            Err((source, next, mode)) => return self.t_step_ordered(it, source, next, mode),
        };
        let step = self.t_step_cursor(&mut cur);
        // The match cursor was moved out, not cloned. Put it back even
        // when there was no room for the result, before propagating failure.
        #[cfg(feature = "aot-regex")]
        if step.is_err() && matches!(cur, Cursor::Matches(_)) {
            drop(on_cursor(it, |c| core::mem::replace(c, cur)));
            return step;
        }
        if let (Cursor::Hooked { object, .. }, Err(_) | Ok(None)) = (&cur, &step) {
            // An iterator that ended or failed is not closed.
            if self.hook(object, Hook::Return).is_some() { drop(on_cursor(it, |c| core::mem::replace(c, Cursor::Done))); }
        }
        let out = step?;
        if !matches!(cur, Cursor::Mapped { .. } | Cursor::Filtered { .. } | Cursor::Zipped { .. } | Cursor::Hooked { .. }) {
            let old = on_cursor(it, |c| core::mem::replace(c, cur));
            drop(old);
        }
        Ok(out)
    }

    /// What reading the element at a position of a list gives, where `value` lies. In place of a hole that can be
    /// something the list inherits, in a language whose writes leave holes.
    fn t_present(&self, list: &Value, position: usize, value: Value) -> Res<Value> {
        if value.tag() != abi::HOLE { return Ok(value); }
        if !self.rules().has(Rules::SPARSE_LISTS) { return Ok(Value::NIL); }
        self.get(list, &super::super::library::index_out(self, position))
    }

    /// Keep the snapshot in its owner. Only a single key crosses a lookup
    /// or getter, with no outstanding borrow. Commit the position on success.
    fn t_step_ordered(&self, it: &Value, source: Value, mut next: usize, mode: Mode) -> Res<Option<Yield>> {
        loop {
            let key = on_cursor(it, |c| match c {
                Cursor::Ordered { keys, .. } => keys.get(next).cloned(),
                _ => None,
            }).flatten();
            let Some(key) = key else {
                drop(on_cursor(it, |c| core::mem::replace(c, Cursor::Done)));
                return Ok(None);
            };
            next += 1;
            if !self.has_own(&source, &key)? { continue; }
            let item = match mode {
                Mode::Keys => Yield::One(key),
                Mode::Values => Yield::One(self.field(&source, &key)?),
                Mode::Pairs => {
                    let value = self.field(&source, &key)?;
                    Yield::Pair(key, value)
                }
            };
            let _ = on_cursor(it, |c| if let Cursor::Ordered { next: at, .. } = c { *at = next; });
            return Ok(Some(item));
        }
    }

    fn t_step_cursor(&self, cur: &mut Cursor) -> Res<Option<Yield>> {
        let rules = self.rules();
        let base = i64::from(rules.index() == ONE_BASED);
        match cur {
            Cursor::Items { source, next, mode } => {
                let (from, mode) = (*next, *mode);
                let found = item_from(source, from, mode);
                let Some((i, value)) = found else {
                    *cur = Cursor::Done;
                    return Ok(None);
                };
                *next = i + 1;
                Ok(Some(match mode {
                    Mode::Values => Yield::One(self.t_present(source, i, value)?),
                    Mode::Keys => Yield::One(self.t_key(i, base)?),
                    Mode::Pairs => Yield::Pair(self.t_key(i, base)?, value),
                }))
            }
            #[cfg(feature = "aot-buffer")]
            Cursor::TypedValues { source, next } => {
                // typed_read can allocate a BigInt. The caller owns this
                // cursor copy and has released the iterator payload borrow.
                let Some(info) = self.typed_info(source) else { return self.raise(TYPE) };
                let Some(value) = self.t_view_step(&info, *next)? else {
                    *cur = Cursor::Done;
                    return Ok(None);
                };
                *next += 1;
                Ok(Some(Yield::One(value)))
            }
            Cursor::Entries { source, array, cursor, mode, size } => {
                if source.read_table(|t| t.goes_on(size, cursor)) == Some(false) {
                    return self.t_step_changed(source.table_kind() == Some(abi::SET));
                }
                let (from, mode) = (*array, *mode);
                let found = source.read_table(|t| (t.kind, entry_from(t, from, cursor, base)));
                let Some((kind, Some((next, key, prop)))) = found else {
                    *cur = Cursor::Done;
                    return Ok(None);
                };
                *array = next;
                let source = source.clone();
                self.t_step_entry(kind, mode, key, prop, || source).map(Some)
            }
            Cursor::Indexed { source, next, pairs } => {
                let Some(value) = indexed_from(source, *next) else {
                    *cur = Cursor::Done;
                    return Ok(None);
                };
                let at = *next;
                *next += 1;
                let value = if *pairs { self.t_present(source, at, value)? } else { value };
                let key = super::super::library::index_out(self, at);
                Ok(Some(if *pairs { Yield::Pair(key, value) } else { Yield::One(key) }))
            }
            Cursor::Units { source, next, total, mode } => {
                if *next >= *total {
                    *cur = Cursor::Done;
                    return Ok(None);
                }
                let i = *next;
                let item = match *mode {
                    Mode::Values => {
                        let (value, after) = self.text_walk_next(source, i, *total)?;
                        *next = after;
                        return Ok(Some(Yield::One(value)));
                    }
                    Mode::Keys => Yield::One(Value::int(i as i64 + base)),
                    Mode::Pairs => Yield::Pair(Value::int(i as i64 + base), self.text_at(source, i)?),
                };
                *next += 1;
                Ok(Some(item))
            }
            #[cfg(feature = "aot-regex")]
            Cursor::Matches(matches) => {
                let item = matches.advance(self)?;
                if item.is_none() { *cur = Cursor::Done; }
                Ok(item.map(Yield::One))
            }
            // These advance in place until the first exhausted step.
            Cursor::Range { .. } | Cursor::Buffer { .. } | Cursor::Pairs { .. } => {
                *cur = Cursor::Done;
                Ok(None)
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
            Cursor::Hooked { object, done, value, next, .. } => {
                let next = if next.is_nil() { self.hook(object, Hook::Next) } else { Some(next.clone()) };
                let Some(next) = next else { return self.raise(abi::NOT_ITERABLE) };
                let result = match self.call_value(&next, vec![object.clone()]) {
                    Ok(v) => v,
                    Err(status) => {
                        return if self.t_stopped(status)? { Ok(None) } else { Err(status) };
                    }
                };
                if !rules.has(Rules::ITERATOR_RECORDS) { return Ok(Some(Yield::One(result))); }
                self.t_check_step(&result)?;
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
            Cursor::TextFields { text, next, units, mode, fields } => {
                if *next == *units {
                    let item = if fields.is_nil() { None } else { self.t_step_any(fields)? };
                    if item.is_none() { *cur = Cursor::Done; }
                    return Ok(item);
                }
                let i = *next;
                *next += 1;
                Ok(Some(match *mode {
                    Mode::Keys => Yield::One(self.t_key(i, 0)?),
                    Mode::Values => Yield::One(self.text_at(text, i)?),
                    Mode::Pairs => Yield::Pair(self.t_key(i, 0)?, self.text_at(text, i)?),
                }))
            }
            Cursor::Ordered { .. } => unreachable!("ordered keys stay in the iterator"),
            Cursor::Done => Ok(None),
        }
    }

    /// The next value of an iterator: a generator, a cursor or an object with a Next hook.
    pub fn advance(&self, it: &Value) -> Res<Option<Value>> {
        self.t_value(self.t_step_any(it)?)
    }

    #[cfg(feature = "aot-buffer")]
    fn t_view_step(&self, info: &super::super::typed::Info, from: usize) -> Res<Option<Value>> {
        if from >= self.typed_iterator_len(info)? { return Ok(None); }
        self.typed_read(info, from).map(Some)
    }

    #[cold]
    fn t_step_changed<T>(&self, set: bool) -> Res<T> {
        self.raise_with(abi::CHANGED, if set { abi::MSG_CHANGED_UNIQUE } else { abi::MSG_CHANGED_KEYED }, Vec::new())
    }

    /// What a cursor in `mode` yields for an entry of a table of `kind`.
    fn t_step_entry(&self, kind: u32, mode: Mode, key: Value, prop: Prop, source: impl FnOnce() -> Value) -> Res<Yield> {
        let set = kind == abi::SET;
        let key = if set || kind == abi::MAP && mode != Mode::Values { self.collection_key(key) } else { key };
        if mode == Mode::Keys || set {
            return Ok(if mode == Mode::Pairs { Yield::Pair(key.clone(), key) } else { Yield::One(key) });
        }
        let value = match prop {
            Prop::Plain(v) | Prop::Locked(_, v) => v,
            Prop::Getset(g) => self.t_call_getter(&source(), &g.get)?,
        };
        Ok(if mode == Mode::Values { Yield::One(value) } else { Yield::Pair(key, value) })
    }

    /// A step of the private cursor in register `b`, whose scratch words start at `at`.
    fn t_step_held(&self, r: &Regs, b: u32, at: u32, held: Held) -> Res<Option<Yield>> {
        let from = r.word(at).bits as usize;
        let done = || {
            r.set(b, ITEMS_DONE);
            Ok(None)
        };
        match held {
            Held::Items => {
                #[cfg(feature = "aot-buffer")]
                if let Some(info) = r.peek(b, |v| self.typed_info(v)) {
                    let Some(value) = self.t_view_step(&info, from)? else { return done() };
                    r.set(at, Value::int((from + 1) as i64));
                    return Ok(Some(Yield::One(value)));
                }
                // Holes, an unavailable direct view and the first exhausted
                // step all continue at the saved position. Do not iterate again.
                let Some((i, value)) = r.peek(b, |v| item_from(v, from, Mode::Values)) else { return done() };
                r.set(at, Value::int((i + 1) as i64));
                if value.tag() != abi::HOLE { return Ok(Some(Yield::One(value))); }
                Ok(Some(Yield::One(self.t_present(&r.get(b), i, value)?)))
            }
            Held::Entries(mode) => {
                let base = i64::from(self.rules().index() == ONE_BASED);
                let (mut cursor, size) = (r.word(at + 1).bits, r.word(at + 2).bits as usize);
                let found = r.peek(b, |v| v.read_table(|t| {
                    let same = size == usize::MAX || size == t.items.len() + t.entries();
                    (t.kind, same.then(|| entry_from(t, from, &mut cursor, base)))
                }));
                let Some((kind, step)) = found else { return done() };
                let Some(step) = step else { return self.t_step_changed(kind == abi::SET) };
                let Some((next, key, prop)) = step else { return done() };
                r.set(at, Value::int(next as i64));
                r.set(at + 1, Value::int(cursor as i64));
                self.t_step_entry(kind, mode, key, prop, || r.get(b)).map(Some)
            }
            Held::Indexed(pairs) => {
                let Some(value) = r.peek(b, |v| indexed_from(v, from)) else { return done() };
                let key = super::super::library::index_out(self, from);
                r.set(at, Value::int((from + 1) as i64));
                let value = if pairs && value.tag() == abi::HOLE { self.t_present(&r.get(b), from, value)? } else { value };
                Ok(Some(if pairs { Yield::Pair(key, value) } else { Yield::One(key) }))
            }
            Held::Characters(mode) => {
                let text = held_text(r, b, mode);
                let total = r.word(at + 2).bits as usize;
                if from >= total { return done(); }
                let (value, next) = match self.text_walk_quick(&text, from) {
                    Some(step) => step,
                    None => self.text_walk_next(&text, from, total)?,
                };
                r.set(at, Value::int(next as i64));
                Ok(Some(Yield::One(value)))
            }
        }
    }

    /// The next entry for the cursor in `it` with the scratch words `at`: the first two of these after the step, and
    /// what it gives, a pair in two halves. None, with nothing changed, at the end and when the general step has to
    /// tell, as for a pair where one value is wanted.
    pub(in crate::managed::dynamic) fn entry_step(&self, it: &Value, at: [u64; 3], pair: bool) -> Option<([i64; 2], Value, Option<Value>)> {
        let Some(Held::Entries(mode)) = Held::of(it.word()) else { return None };
        if at[2] as i64 != -1 || pair != (mode == Mode::Pairs) { return None; }
        let base = i64::from(self.rules().index() == ONE_BASED);
        let mut cursor = at[1];
        let (set, next, key, prop) = it.read_table(|t| {
            entry_from(t, at[0] as usize, &mut cursor, base).map(|(next, key, prop)| (t.kind == abi::SET, next, key, prop))
        })??;
        let Prop::Plain(value) = prop else { return None };
        let key = if set || mode != Mode::Values { self.collection_key(key) } else { key };
        let (one, two) = match mode {
            Mode::Pairs => {
                let value = if set { key.clone() } else { value };
                (key, Some(value))
            }
            Mode::Values if !set => (value, None),
            _ => (key, None),
        };
        if one.tag() == abi::HOLE || two.as_ref().is_some_and(|v| v.tag() == abi::HOLE) { return None; }
        Some(([next as i64, cursor as i64], one, two))
    }

    fn t_step_reg(&self, r: &Regs, b: u32, scratch: u32) -> Res<Option<Yield>> {
        if let (Some(at), Some(held)) = (scratch.checked_sub(1), Held::of(r.word(b))) {
            return self.t_step_held(r, b, at, held);
        }
        if let Some(v) = r.peek(b, |it| self.t_quick(it)) { return Ok(Some(v)); }
        let it = r.get(b);
        self.t_step_other(&it)
    }

    pub(super) fn t_next_reg(&self, r: &Regs, b: u32, scratch: u32) -> Res<Option<Value>> {
        self.t_value(self.t_step_reg(r, b, scratch)?)
    }

    /// All that the cursor in register `b` still gives, whose words start at `scratch - 1`. It is at its end after. The
    /// elements of a list are for `direct` first, with the position of the next one, which tells whether it took them.
    /// None for an iterator that is an object.
    pub(super) fn t_held_rest(
        &self, r: &Regs, b: u32, scratch: u32, direct: impl FnOnce(&Value, usize) -> Res<bool>,
    ) -> Res<Option<Vec<Value>>> {
        let (Some(at), word) = (scratch.checked_sub(1), r.word(b)) else { return Ok(None) };
        if word.tag == abi::HOLE {
            let [next, stop, step] = [0, 1, 2].map(|i| r.word(at + i).bits as i64);
            r.set(at, Value::int(stop));
            return self.collect(&self.t_new_cursor(Cursor::range(next, stop, step))?).map(Some);
        }
        let Some(held) = Held::of(word) else { return Ok(None) };
        if held == Held::Items && r.peek(b, |source| direct(source, r.word(at).bits as usize))? {
            r.set(b, ITEMS_DONE);
            return Ok(Some(Vec::new()));
        }
        let mut out = Vec::new();
        while let Some(v) = self.t_next_reg(r, b, scratch)? { self.push(&mut out, v)?; }
        Ok(Some(out))
    }

    /// [`Context::t_next_reg`] with the value and flag in registers. A pair is not built: see
    /// [`abi::Service::NextPair`].
    pub(super) fn t_next_pair_reg(&self, r: &Regs, dst: u32, b: u32, has: u32, scratch: u32) -> Res<()> {
        let unhole = |v: Value| if v.tag() == abi::HOLE { Value::NIL } else { v };
        if scratch == 0 { return self.raise(abi::MALFORMED); }
        let step = self.t_step_reg(r, b, scratch)?;
        let more = step.is_some();
        let value = match step {
            // The program can have a say in how the pair is taken apart.
            Some(Yield::Pair(k, v)) if self.t_kept(abi::ON_LIST, Hook::Iterate) && self.t_kept(declared::steps_of(abi::ON_LIST), Hook::Next) => {
                let parts = scratch - 1 + abi::ITERATOR_WORDS;
                r.set(parts, unhole(k));
                r.set(parts + 1, unhole(v));
                Value::HOLE
            }
            step => unhole(self.t_value(step)?.unwrap_or(Value::NIL)),
        };
        r.set(dst, value);
        r.set(has, Value::bool(more));
        Ok(())
    }

    fn t_value(&self, step: Option<Yield>) -> Res<Option<Value>> {
        match step {
            None => Ok(None),
            Some(Yield::One(v)) => Ok(Some(v)),
            Some(Yield::Pair(k, v)) => self.t_whole_pair(k, v).map(Some),
            Some(Yield::Many(values)) => self.t_tuple(&values).map(Some),
        }
    }

    fn t_non_cursor(&self, it: &Value) -> Res<Option<Value>> {
        #[cfg(feature = "aot-fiber")]
        if fiber_receiver(it).is_some() { return self.advance_fiber(it); }
        if self.t_shape(it).is_some() && self.hook(it, Hook::Next).is_some() {
            let hooked = self.t_new_hooked(it, false)?;
            return self.advance(&hooked);
        }
        self.t_not_iterable(it)
    }

    /// Every value of an iterable.
    pub fn collect(&self, v: &Value) -> Res<Vec<Value>> { self.take(v, usize::MAX).map(|(values, _)| values) }

    /// Every value of an iterable for the library itself: how the program made all of its kind to be iterated plays no
    /// part.
    pub(in crate::managed::dynamic) fn elements(&self, v: &Value) -> Res<Vec<Value>> {
        if self.steps_as_declared() || declared::gone_over(v).is_none() || self.hook(v, Hook::Iterate).is_some() { return self.collect(v); }
        super::super::library::drain(self, &self.iterate(v, self.t_own_mode(v))?)
    }

    /// The first `most` values of an iterable, and its iterator when that has not ended. A list or tuple that is read
    /// without one gives all it has, and for a text there is nothing to close.
    pub(super) fn take(&self, v: &Value, most: usize) -> Res<(Vec<Value>, Option<Value>)> {
        if !self.rules().has(Rules::ITERATES_PAIRS) && self.steps_plainly(v) {
            let sparse = self.rules().has(Rules::SPARSE_LISTS);
            if let Some(items) = super::super::library::iterated_items(self, v, 0, sparse)? { return Ok((items, None)); }
            if let Some(values) = self.text_characters(v, most)? {
                let unfinished = (values.len() == most).then_some(Value::NIL);
                return Ok((values, unfinished));
            }
            if let Some(kind @ (abi::MAP | abi::SET)) = v.table_kind() {
                if let Some(values) = self.t_entries_from(v, (0, 0, self.t_watched(v)), self.t_mode(kind, 3), most)? {
                    let unfinished = (values.len() == most).then_some(Value::NIL);
                    return Ok((values, unfinished));
                }
            }
        }
        let mut it = self.t_iterate(v, 3, 0, Frame::ENTRIES)?;
        if let Some(held) = Held::of(it.word()) {
            if let Held::Entries(mode) = held {
                if let Some(values) = self.t_entries_from(v, (0, 0, self.t_watched(v)), mode, most)? {
                    let unfinished = (values.len() == most).then_some(Value::NIL);
                    return Ok((values, unfinished));
                }
            }
            it = self.iterate(v, 3)?;
        }
        #[cfg(feature = "aot-regex")]
        if most == usize::MAX {
            let matches = on_cursor(&it, |c| match c {
                Cursor::Matches(_) => Some(core::mem::replace(c, Cursor::Done)),
                _ => None,
            });
            if let Some(Some(Cursor::Matches(mut m))) = matches { return Ok((m.remaining(self)?, None)); }
        }
        if most == usize::MAX {
            let rest = on_cursor(&it, |c| match c {
                Cursor::Items { source, next, mode: Mode::Values } => Some((source.clone(), Err(*next))),
                Cursor::Entries { source, array, cursor, mode, size } => Some((source.clone(), Ok(((*array, *cursor, *size), *mode)))),
                _ => None,
            }).flatten();
            if let Some((source, from)) = rest {
                let values = match from {
                    Err(from) => super::super::library::iterated_items(self, &source, from, self.rules().has(Rules::SPARSE_LISTS))?,
                    Ok((from, mode)) => self.t_entries_from(&source, from, mode, usize::MAX)?,
                };
                if let Some(values) = values {
                    on_cursor(&it, |c| drop(core::mem::replace(c, Cursor::Done)));
                    return Ok((values, None));
                }
            }
        }
        let mut out = Vec::new();
        while out.len() < most {
            let Some(x) = self.advance(&it)? else { return Ok((out, None)) };
            self.push(&mut out, x)?;
        }
        Ok((out, Some(it)))
    }

    /// A list of what going over `v` gives, when that is every key or value of a map or set. None for anything else, and
    /// where that may run code.
    pub(in crate::managed::dynamic) fn t_listed_entries(&self, v: &Value) -> Option<Res<Value>> {
        if self.rules().has(Rules::ITERATES_PAIRS) { return None; }
        let (source, mode, mut size) = match v.table_kind() {
            Some(kind @ (abi::MAP | abi::SET)) if self.steps_plainly(v) => (v.clone(), self.t_mode(kind, 3), usize::MAX),
            None if self.steps_as_declared() => on_cursor(v, |c| match c {
                Cursor::Entries { source, array: 0, cursor: 0, mode, size } => Some((source.clone(), *mode, *size)),
                _ => None,
            }).flatten()?,
            _ => return None,
        };
        let count = source.read_table(|t| {
            let keys = mode == Mode::Keys || mode == Mode::Values && t.kind == abi::SET;
            let known = keys || mode == Mode::Values && t.separate;
            (known && t.goes_on(&mut size, &mut 0) && t.plain_entries().is_some()).then(|| (keys, t.entries()))
        }).flatten();
        let (keys, count) = count?;
        let list = self.new_list_by(abi::LIST, count, |out| {
            source.read_table(|t| for (key, prop) in t.plain_entries().into_iter().flatten() {
                match prop {
                    Prop::Plain(value) if !keys => out.push(value.clone()),
                    _ => out.push(self.collection_key(key.clone())),
                }
            });
        });
        if !source.same(v) { on_cursor(v, |c| drop(core::mem::replace(c, Cursor::Done))); }
        Some(list)
    }

    /// What a cursor over the map or set `source` gives from (array, cursor, size) on, at most `most` values. None
    /// when a step of it fails or runs the program.
    fn t_entries_from(
        &self, source: &Value, (mut array, mut cursor, mut size): (usize, u64, usize), mode: Mode, most: usize,
    ) -> Res<Option<Vec<Value>>> {
        let held = source.read_table(|t| matches!(t.kind, abi::MAP | abi::SET).then(|| t.items.len() + t.entries())).flatten();
        let Some(count) = held.map(|n| n.min(most)) else { return Ok(None) };
        let base = i64::from(self.rules().index() == ONE_BASED);
        let pairs = mode == Mode::Pairs;
        let (mut out, mut seconds) = (Vec::new(), Vec::new());
        super::super::library::reserve(self, &mut out, count)?;
        if pairs { super::super::library::reserve(self, &mut seconds, count)?; }
        let copied = source.read_table(|t| {
            if !t.goes_on(&mut size, &mut cursor) { return false; }
            let set = t.kind == abi::SET;
            if let Some(entries) = t.plain_entries().filter(|_| !pairs && cursor == 0 && array == 0) {
                for (key, prop) in entries.take(count) {
                    out.push(if set || mode == Mode::Keys { self.collection_key(key.clone()) } else {
                        let (Prop::Plain(value) | Prop::Locked(_, value)) = prop else { return false };
                        value.clone()
                    });
                }
                return true;
            }
            while out.len() < count {
                let Some((next, key, prop)) = entry_from(t, array, &mut cursor, base) else { break };
                array = next;
                let key = if set || mode != Mode::Values { self.collection_key(key) } else { key };
                if set || mode == Mode::Keys {
                    if pairs { seconds.push(key.clone()); }
                    out.push(key);
                    continue;
                }
                let (Prop::Plain(value) | Prop::Locked(_, value)) = prop else { return false };
                if pairs {
                    seconds.push(value);
                    out.push(key);
                } else {
                    out.push(value);
                }
            }
            true
        });
        if copied != Some(true) { return Ok(None); }
        for (key, value) in out.iter_mut().zip(seconds) { *key = self.t_whole_pair(core::mem::take(key), value)?; }
        Ok(Some(out))
    }

    /// Closing a private cursor has no user callback. Drop its source
    /// now, just as replacing a boxed cursor by Done would do.
    pub(super) fn t_close_reg(&self, r: &Regs, a: u32) -> Res<(Value, bool)> {
        if Held::of(r.word(a)).is_some() {
            r.set(a, ITEMS_DONE);
            return Ok((Value::NIL, false));
        }
        self.t_close_result(&r.get(a))
    }

    /// Abandon an unfinished iterator. One that goes over a value by itself can still be stepped after that.
    pub(in crate::managed::dynamic) fn t_close(&self, it: &Value) -> Res<()> { self.t_close_result(it).map(drop) }

    /// Abandon an iterator and return what its closing function returned, and whether it had one.
    pub(super) fn t_close_result(&self, it: &Value) -> Res<(Value, bool)> {
        if let Some(old) = on_cursor(it, |c| if c.asks_others() { core::mem::replace(c, Cursor::Done) } else { Cursor::Done }) {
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
        if let Some(v) = self.t_quick(it) { return Ok(Some(v)); }
        self.t_step_other(it)
    }

    pub(super) fn t_is_iterator(&self, v: &Value) -> bool {
        #[cfg(feature = "aot-fiber")]
        if fiber_receiver(v).is_some() { return true; }
        on_cursor(v, |_| ()).is_some()
    }
}

/// The value of a canonical array index spelled by `bytes`.
pub(super) fn index_of(bytes: &[u8]) -> Option<u32> {
    if bytes.is_empty() || bytes.len() > 10 || !bytes.iter().all(u8::is_ascii_digit) { return None; }
    if bytes.len() > 1 && bytes[0] == b'0' { return None; }
    let n: u64 = bytes.iter().fold(0, |n, d| n * 10 + u64::from(d - b'0'));
    u32::try_from(n).ok().filter(|n| *n != u32::MAX)
}

fn reserve_keys(ctx: &Context, out: &mut Vec<Value>, n: usize) -> Res<()> {
    ctx.try_storage(|| out.try_reserve_exact(n).ok())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::managed::dynamic::image::tests::{with_module, with_names};

    fn frame_items(word: Word) -> bool { Held::of(word) == Some(Held::Items) }

    fn frame(test: impl FnOnce(&Regs)) {
        let mut words: [Value; 7] = core::array::from_fn(|_| Value::NIL);
        // SAFETY: two operands followed by three private scratch registers and the parts of a pair.
        // The array outlives every access through the register view.
        let regs = unsafe { Regs::new(words.as_mut_ptr().cast()) };
        test(&regs);
    }

    fn request_items(r: &Regs) {
        let old = r.word(2);
        assert!(matches!(old.tag, abi::NIL | abi::INT));
        r.set(2, Value::plain(Word { aux: abi::FRAME_ITEMS, ..old }));
    }

    fn request_entries(r: &Regs) {
        request_items(r);
        r.set(3, Value::plain(Word { aux: abi::FRAME_ENTRIES, ..r.word(3) }));
    }

    fn map_of(ctx: &Context, kind: u32, keys: core::ops::Range<i64>) -> Value {
        let map = ctx.new_list(kind, Vec::new()).unwrap();
        for k in keys { ctx.raw_set(&map, Value::int(k * 7 + 1000), Value::int(k)).unwrap(); }
        map
    }

    #[test]
    fn whole_collections_are_taken_as_they_are_stepped() {
        for records in [false, true] {
            let mut rules = Rules::new(crate::aot_abi::ZERO_BASED, crate::aot_abi::UTF16, abi::NumberFormat::Shortest)
                .with(Rules::DOUBLE_NUMBERS).with(Rules::NUMERIC_KEYS_UNIFY).with(Rules::FIELDS_ARE_KEYS).with(Rules::COLLECTION_FIELDS);
            if records { rules = rules.with(Rules::ITERATOR_RECORDS); }
            with_names(rules, &[], |ctx| for kind in [abi::MAP, abi::SET] {
                let on = ctx.new_collection(kind).unwrap();
                for k in 0..6 { ctx.raw_set(&on, Value::int(k), Value::int(k + 10)).unwrap(); }
                let read = |items: &[Value]| items.iter().map(|v| match v.table_kind() {
                    Some(_) => v.read_elements(|_| true, |two| (two[0].as_num().unwrap(), two[1].as_num())).unwrap(),
                    None => (v.as_num().unwrap(), None),
                }).collect::<Vec<_>>();
                let stepped = |it: &Value| {
                    let mut out = Vec::new();
                    while let Some(v) = ctx.advance(it).unwrap() { out.push(v); }
                    read(&out)
                };
                for mode in 0..3 {
                    let all = stepped(&ctx.iterate_entries(&on, mode).unwrap().unwrap());
                    assert_eq!(all.len(), 6);
                    let it = ctx.iterate_entries(&on, mode).unwrap().unwrap();
                    let (first, unfinished) = ctx.take(&it, 2).unwrap();
                    assert_eq!(read(&first), all[..2]);
                    // Whoever left it finds the rest, and nothing after that.
                    ctx.t_close(&unfinished.unwrap()).unwrap();
                    assert_eq!(read(&ctx.collect(&it).unwrap()), all[2..]);
                    assert!(ctx.advance(&it).unwrap().is_none());
                    assert!(ctx.collect(&it).unwrap().is_empty());
                    // A list of them all is what the steps give, and ends the iterator.
                    let it = ctx.iterate_entries(&on, mode).unwrap().unwrap();
                    match ctx.t_listed_entries(&it) {
                        Some(list) => {
                            assert_ne!(mode, 2);
                            assert_eq!(list.unwrap().read_elements(|_| true, read).unwrap(), all);
                            assert!(ctx.advance(&it).unwrap().is_none());
                        }
                        None => assert_eq!(mode, 2),
                    }
                    let it = ctx.iterate_entries(&on, mode).unwrap().unwrap();
                    ctx.advance(&it).unwrap();
                    assert!(ctx.t_listed_entries(&it).is_none());
                    assert_eq!(stepped(&it), all[1..]);
                }
                let whole = ctx.collect(&on).unwrap();
                match ctx.t_listed_entries(&on) {
                    Some(list) => assert_eq!(list.unwrap().read_elements(|_| true, read).unwrap(), read(&whole)),
                    None => assert_eq!(kind, abi::MAP),
                }
            });
        }
    }

    #[test]
    fn text_values_walk_characters_while_keys_and_pairs_count_units() {
        use crate::aot_abi::{BYTES, CODE_POINTS, UTF16, ZERO_BASED};
        for mode in [BYTES, UTF16, CODE_POINTS] {
            let rules = Rules::new(ZERO_BASED, mode, abi::NumberFormat::Shortest);
            with_names(rules, &[], |ctx| {
                let text = |s: &str| ctx.new_text(s).unwrap();
                let check = |source: &Value, expected: &[Value]| {
                    let values = ctx.iterate(source, 0).unwrap();
                    for item in expected {
                        assert!(ctx.identical(&ctx.advance(&values).unwrap().unwrap(), item));
                    }
                    assert!(ctx.advance(&values).unwrap().is_none());
                    let keys = ctx.iterate(source, 1).unwrap();
                    let pairs = ctx.iterate(source, 2).unwrap();
                    for i in 0..ctx.text_units(source) {
                        assert_eq!(ctx.advance(&keys).unwrap().unwrap().as_index(), Some(i as i64));
                        let Some(Yield::Pair(key, value)) = ctx.t_step_any(&pairs).unwrap() else { panic!() };
                        assert_eq!(key.as_index(), Some(i as i64));
                        assert!(ctx.identical(&value, &ctx.text_slice(source, i, i + 1).unwrap()));
                    }
                    assert!(ctx.advance(&keys).unwrap().is_none());
                    assert!(ctx.t_step_any(&pairs).unwrap().is_none());
                };
                check(&text(""), &[]);
                check(&text("ab"), &[text("a"), text("b")]);
                if mode == BYTES {
                    let raw = [0xff, 0, 0x80, b'x'];
                    check(&ctx.new_bytes(&raw).unwrap(), &raw.map(|b| ctx.new_bytes(&[b]).unwrap()));
                    return;
                }
                let tail = "é\u{1f642}\u{10f000}\u{10ffff}z";
                let prefix = "a".repeat(300);
                let joined = ctx.concat(&[text(&prefix), text(tail)]).unwrap();
                let expected: Vec<_> = prefix.chars().chain(tail.chars()).map(|c| text(c.encode_utf8(&mut [0; 4]))).collect();
                check(&joined, &expected);
                if mode == UTF16 {
                    let high = ctx.text_slice(&text("\u{1f642}"), 0, 1).unwrap();
                    check(&ctx.concat(&[high.clone(), text("a")]).unwrap(), &[high, text("a")]);
                }
            });
        }
    }

    #[test]
    fn characters_in_registers_step_as_boxed_ones_do() {
        use crate::aot_abi::{BYTES, CODE_POINTS, UTF16, ZERO_BASED};
        for mode in [BYTES, UTF16, CODE_POINTS] {
            let rules = Rules::new(ZERO_BASED, mode, abi::NumberFormat::Shortest).with(Rules::ITERATOR_RECORDS);
            with_names(rules, &[], |ctx| frame(|r| {
                let text = |s: &str| ctx.new_text(s).unwrap();
                let mut sources = vec![text(""), text("ab"), text("a text that lies in a buffer")];
                if mode != BYTES {
                    sources.push(text("\u{e9}a\u{20ac}"));
                    sources.push(ctx.concat(&[text(&"a".repeat(300)), text("\u{e9}\u{1f642}\u{10f000}\u{10ffff}z")]).unwrap());
                }
                if mode == UTF16 {
                    let half = |unit| ctx.text_slice(&text("\u{1f642}"), unit, unit + 1).unwrap();
                    sources.extend([half(0), ctx.concat(&[half(1), half(0), text("abc")]).unwrap()]);
                }
                for source in &sources {
                    let boxed = ctx.iterate(source, 0).unwrap();
                    r.set(0, source.clone());
                    request_entries(r);
                    ctx.t_iterate_reg(r, 1, 0, 3, 3).unwrap();
                    assert_eq!(Held::of(r.word(1)), Some(Held::Characters(mode)));
                    let mut all = Vec::new();
                    while let Some(expected) = ctx.advance(&boxed).unwrap() {
                        let value = ctx.t_next_reg(r, 1, 3).unwrap().unwrap();
                        assert!(ctx.identical(&value, &expected) && value.word().aux == mode);
                        all.push(value);
                    }
                    assert!(ctx.t_next_reg(r, 1, 3).unwrap().is_none());
                    assert!(r.word(1).tag == abi::NIL && ctx.t_next_reg(r, 1, 3).unwrap().is_none());
                    // The first ones only, one more than there are, and all of them.
                    for most in [1, all.len() + 1, usize::MAX] {
                        let (some, unfinished) = ctx.take(source, most).unwrap();
                        assert_eq!((some.len(), unfinished.is_some()), (all.len().min(most), all.len() >= most));
                        assert!(some.iter().zip(&all).all(|(a, b)| ctx.identical(a, b)));
                    }
                    ctx.t_iterate_reg(r, 1, 0, 3, 3).unwrap();
                    r.set(1, source.clone());
                    assert!(!ctx.t_close_reg(r, 1).unwrap().1);
                }
                // Positions, and a request for elements only, have boxed cursors.
                r.set(0, text("ab"));
                request_entries(r);
                ctx.t_iterate_reg(r, 1, 0, 3, 1).unwrap();
                assert_eq!(Held::of(r.word(1)), None);
                r.set(3, Value::NIL);
                request_items(r);
                ctx.t_iterate_reg(r, 1, 0, 3, 0).unwrap();
                assert_eq!(Held::of(r.word(1)), None);
            }));
        }
    }

    #[test]
    fn entries_in_registers_step_as_boxed_ones_do_while_the_source_changes() {
        for (kind, mode) in [(abi::MAP, 0), (abi::MAP, 1), (abi::MAP, 2), (abi::SET, 0), (abi::SET, 2)] {
            with_names(Rules::ITERATOR_RECORDS, &[], |ctx| frame(|r| {
                let (map, twin) = (map_of(ctx, kind, 0..5), map_of(ctx, kind, 0..5));
                let boxed = ctx.iterate(&twin, mode).unwrap();
                let owners = map.payload().unwrap().strong();
                r.set(0, map.clone());
                request_entries(r);
                ctx.t_iterate_reg(r, 0, 0, 3, mode).unwrap();
                assert!(matches!(Held::of(r.word(0)), Some(Held::Entries(_))));
                assert_eq!(map.payload().unwrap().strong(), owners + 1);
                let mut steps = 0;
                loop {
                    for m in [&map, &twin] {
                        if steps == 1 { ctx.remove(m, &Value::int(1007)).unwrap(); }
                        if steps == 2 { ctx.remove(m, &Value::int(1021)).unwrap(); }
                        if steps == 3 { ctx.raw_set(m, Value::int(9000), Value::int(9)).unwrap(); }
                    }
                    let (a, b) = (ctx.t_step_reg(r, 0, 3).unwrap(), ctx.t_step_any(&boxed).unwrap());
                    match (a, b) {
                        (None, None) => break,
                        (Some(Yield::One(a)), Some(Yield::One(b))) => assert_eq!(a.as_index(), b.as_index()),
                        (Some(Yield::Pair(a, c)), Some(Yield::Pair(b, d))) => {
                            assert_eq!((a.as_index(), c.as_index()), (b.as_index(), d.as_index()));
                        }
                        _ => panic!("another kind of step"),
                    }
                    steps += 1;
                }
                assert_eq!(steps, 4);
                assert_eq!(map.payload().unwrap().strong(), owners);
                ctx.raw_set(&map, Value::int(9001), Value::int(1)).unwrap();
                assert!(ctx.t_next_reg(r, 0, 3).unwrap().is_none());
            }));
        }
    }

    #[test]
    fn a_list_takes_the_rest_of_an_iterator_in_registers() {
        let rules = Rules::ITERATOR_RECORDS.with(Rules::SPARSE_LISTS);
        for (count, steps) in [(0, 0), (1, 1), (5, 2), (5, 9), (100, 1), (100, 0)] {
            with_names(rules, &[], |ctx| frame(|r| {
                let held = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
                let own = |n: i64| if n == 3 { held.clone() } else { Value::int(n) };
                let list = ctx.new_list(abi::LIST, (0..count).map(own).collect()).unwrap();
                let range = ctx.t_new_cursor(Cursor::range(0, count, 1)).unwrap();
                let before = held.payload().unwrap().strong();
                for (source, taken) in [(&list, true), (&range, false), (&map_of(ctx, abi::SET, 0..count), false)] {
                    for shared in [false, true] {
                        let source = if source.same(&range) { ctx.t_new_cursor(Cursor::range(0, count, 1)).unwrap() } else { source.clone() };
                        r.set(0, source);
                        for i in 2..5 { r.set(i, Value::NIL); }
                        if !shared { request_entries(r); }
                        ctx.t_iterate_reg(r, 0, 0, if shared { 0 } else { 3 }, 0).unwrap();
                        // Compiled code itself steps over a range in the registers.
                        let steps = if r.word(0).tag == abi::HOLE { 0 } else { steps };
                        for _ in 0..steps { ctx.t_next_reg(r, 0, if shared { 0 } else { 3 }).unwrap(); }
                        r.set(1, ctx.new_list(abi::LIST, vec![]).unwrap());
                        let end = |ctx: &Context| ctx.t_extend_reg(r, 1, 0, if shared { 0 } else { 3 }).unwrap();
                        end(ctx);
                        let numbers = |v: &Value| read_items(v, |v| v.iter().map(|v| v.as_index()).collect::<Vec<_>>()).unwrap();
                        let wanted: Vec<_> = (steps..count).map(|n| if taken { own(n).as_index() } else { Some(n) }).collect();
                        let got: Vec<_> = numbers(&r.get(1)).into_iter().map(|n| n.map(|n| if n >= 1000 { (n - 1000) / 7 } else { n })).collect();
                        assert_eq!(got, wanted);
                        assert_eq!(r.get(1).exposed_items().map(|seen| seen.1), Some(wanted.len() as u32));
                        // Nothing is left for a second one.
                        end(ctx);
                        assert_eq!(numbers(&r.get(1)).len(), wanted.len());
                    }
                }
                for i in 0..2 { r.set(i, Value::NIL); }
                assert_eq!(held.payload().unwrap().strong(), before);
            }));
        }
    }

    #[test]
    fn a_step_over_entries_gives_what_the_service_does_and_leaves_the_end_to_it() {
        for (kind, mode) in [(abi::MAP, 0), (abi::MAP, 1), (abi::MAP, 2), (abi::SET, 0), (abi::SET, 2)] {
            with_names(Rules::ITERATOR_RECORDS, &[], |ctx| frame(|r| {
                let (map, twin) = (map_of(ctx, kind, 0..4), map_of(ctx, kind, 0..4));
                let boxed = ctx.iterate(&twin, mode).unwrap();
                r.set(0, map.clone());
                request_entries(r);
                ctx.t_iterate_reg(r, 0, 0, 3, mode).unwrap();
                let places = || [2, 3, 4].map(|i| r.word(i).bits);
                assert!(ctx.entry_step(&r.get(0), places(), mode != 2).is_none());
                let mut steps = 0;
                loop {
                    for m in [&map, &twin] {
                        if steps == 1 { ctx.remove(m, &Value::int(1007)).unwrap(); }
                        if steps == 2 { ctx.raw_set(m, Value::int(9000), Value::int(9)).unwrap(); }
                    }
                    let found = ctx.entry_step(&r.get(0), places(), mode == 2);
                    match (found, ctx.t_step_any(&boxed).unwrap()) {
                        (None, None) => break,
                        (Some((next, a, None)), Some(Yield::One(b))) => {
                            assert_eq!(a.as_index(), b.as_index());
                            for (i, n) in next.into_iter().enumerate() { r.set(2 + i as u32, Value::int(n)); }
                        }
                        (Some((next, a, Some(c))), Some(Yield::Pair(b, d))) => {
                            assert_eq!((a.as_index(), c.as_index()), (b.as_index(), d.as_index()));
                            for (i, n) in next.into_iter().enumerate() { r.set(2 + i as u32, Value::int(n)); }
                        }
                        _ => panic!("another kind of step"),
                    }
                    steps += 1;
                }
                assert_eq!(steps, 4);
                assert!(ctx.t_step_reg(r, 0, 3).unwrap().is_none());
                // An ended cursor, one that watches the size, and what is no cursor.
                assert!(ctx.entry_step(&r.get(0), places(), mode == 2).is_none());
                let held = Held::Entries(Mode::Keys).owner(&map);
                assert!(ctx.entry_step(&held, [0, 0, u64::MAX], false).is_some());
                assert!(ctx.entry_step(&held, [0, 0, 3], false).is_none());
                assert!(ctx.entry_step(&map, [0, 0, u64::MAX], false).is_none());
            }));
        }
    }

    #[test]
    fn a_pair_that_is_taken_apart_is_not_built() {
        with_names(Rules::ITERATOR_RECORDS, &[], |ctx| frame(|r| {
            r.set(0, map_of(ctx, abi::MAP, 0..1));
            request_entries(r);
            ctx.t_iterate_reg(r, 1, 0, 3, 2).unwrap();
            ctx.t_next_pair_reg(r, 0, 1, 0, 3).unwrap();
            assert_eq!(r.get(0).as_bool(), Some(true));
            assert_eq!((r.get(5).as_index(), r.get(6).as_index()), (Some(1000), Some(0)));
            // What is no pair stays whole.
            let inner = ctx.new_list(abi::LIST, vec![Value::int(1), Value::int(2)]).unwrap();
            let list = ctx.new_list(abi::LIST, vec![inner.clone(), Value::HOLE]).unwrap();
            r.set(0, list);
            request_entries(r);
            ctx.t_iterate_reg(r, 1, 0, 3, 0).unwrap();
            r.set(5, Value::NIL);
            ctx.t_next_pair_reg(r, 0, 1, 4, 3).unwrap();
            assert!(r.get(0).same(&inner) && r.get(5).is_nil());
            ctx.t_next_pair_reg(r, 0, 1, 4, 3).unwrap();
            assert!(r.get(0).is_nil());
            assert_eq!(r.get(4).as_bool(), Some(true));
            ctx.t_next_pair_reg(r, 0, 1, 4, 3).unwrap();
            assert_eq!(r.get(4).as_bool(), Some(false));
        }));
    }

    #[test]
    fn a_field_snapshot_hands_both_owners_to_the_unpack() {
        with_names(Rules::ITERATOR_RECORDS, &[], |ctx| frame(|r| {
            let key = ctx.new_text("a long field name").unwrap();
            let value = ctx.new_list(abi::LIST, vec![]).unwrap();
            let items = vec![(key.clone(), value.clone())];
            r.set(1, ctx.t_new_cursor(Cursor::Pairs { items, next: 0 }).unwrap());
            request_entries(r);
            ctx.t_iterate_reg(r, 1, 1, 3, 3).unwrap();
            ctx.t_next_pair_reg(r, 0, 1, 4, 3).unwrap();
            assert_eq!(r.get(0).tag(), abi::HOLE);
            assert!(r.get(5).same(&key) && r.get(6).same(&value));
            ctx.t_next_pair_reg(r, 0, 1, 4, 3).unwrap();
            assert_eq!(r.get(4).as_bool(), Some(false));
        }));
    }

    #[test]
    fn only_the_last_owner_of_an_iterator_gives_its_cursor_away() {
        with_names(Rules::ITERATOR_RECORDS, &[], |ctx| frame(|r| {
            let map = map_of(ctx, abi::MAP, 0..3);
            for shared in [false, true] {
                let it = ctx.iterate(&map, 1).unwrap();
                assert_eq!(ctx.advance(&it).unwrap().unwrap().as_index(), Some(1000));
                let other = shared.then(|| it.clone());
                r.set(0, it);
                request_entries(r);
                ctx.t_iterate_reg(r, 0, 0, 3, 3).unwrap();
                assert_eq!(Held::of(r.word(0)).is_some(), !shared);
                assert_eq!(ctx.t_next_reg(r, 0, 3).unwrap().unwrap().as_index(), Some(1007));
                if let Some(it) = other { assert_eq!(ctx.advance(&it).unwrap().unwrap().as_index(), Some(1014)); }
            }
        }));
    }

    #[test]
    fn a_watched_map_in_registers_reports_a_change() {
        with_names(Rules::MUTATION_CHECK, &[], |ctx| frame(|r| {
            let map = map_of(ctx, abi::MAP, 0..3);
            r.set(0, map.clone());
            request_entries(r);
            ctx.t_iterate_reg(r, 1, 0, 3, 1).unwrap();
            assert!(ctx.t_next_reg(r, 1, 3).unwrap().is_some());
            ctx.raw_set(&map, Value::int(5), Value::int(5)).unwrap();
            assert_eq!(ctx.t_next_reg(r, 1, 3).err(), Some(EXCEPTION));
            assert_eq!(ctx.pending.take(), abi::CHANGED);
        }));
    }

    #[test]
    fn positions_of_a_list_are_live_and_count_holes() {
        with_names(Rules::ITERATOR_RECORDS.with(Rules::DOUBLE_NUMBERS), &[], |ctx| frame(|r| {
            let list = ctx.new_list(abi::LIST, vec![Value::int(4), Value::HOLE]).unwrap();
            for held in [false, true] {
                let it = ctx.t_new_cursor(Cursor::Indexed { source: list.clone(), next: 0, pairs: true }).unwrap();
                r.set(1, it);
                r.set(0, Value::NIL);
                if held { request_entries(r); } else { r.set(2, Value::NIL); }
                ctx.t_iterate_reg(r, 1, 1, 3, 3).unwrap();
                assert_eq!(Held::of(r.word(1)) == Some(Held::Indexed(true)), held);
                let count = list.read_table(|t| t.items.len()).unwrap();
                for i in 0..count {
                    let Some(Yield::Pair(k, v)) = ctx.t_step_reg(r, 1, 3).unwrap() else { panic!("no pair") };
                    assert_eq!(k.word(), Value::num(i as f64).word());
                    assert_eq!(v.is_nil(), i == 1);
                    if i == 0 { list.with_table(|t| t.items.push(Value::int(5))).unwrap(); }
                }
                assert!(ctx.t_step_reg(r, 1, 3).unwrap().is_some());
                assert!(ctx.t_step_reg(r, 1, 3).unwrap().is_none());
            }
        }));
    }

    #[test]
    fn a_hole_is_read_as_the_language_reads_a_missing_element() {
        for sparse in [false, true] {
            let base = Rules::ITERATOR_RECORDS.with(Rules::DOUBLE_NUMBERS).with(Rules::PROTOTYPE_FIELD).with(Rules::FIELDS_ARE_KEYS)
                .with(Rules::TEXT_KEYS).with(Rules::NUMERIC_KEYS_UNIFY);
            with_names(if sparse { base.with(Rules::SPARSE_LISTS) } else { base }, &[], |ctx| frame(|r| {
                let list = ctx.new_list(abi::LIST, vec![Value::num(4.0), Value::HOLE, Value::num(6.0)]).unwrap();
                let base = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
                ctx.set(&base, Value::num(1.0), Value::num(17.0)).unwrap();
                ctx.t_set_prototype(&list, base).unwrap();
                let wanted = [Some(4), sparse.then_some(17), Some(6)];
                let same = |found: &[Value]| assert_eq!(found.iter().map(Value::as_index).collect::<Vec<_>>(), wanted);
                let by_hand = ctx.iterate(&list, 0).unwrap();
                same(&core::array::from_fn::<_, 3, _>(|_| ctx.advance(&by_hand).unwrap().unwrap()));
                assert!(ctx.advance(&by_hand).unwrap().is_none());
                r.set(0, list.clone());
                request_items(r);
                ctx.t_iterate_reg(r, 1, 0, 3, 0).unwrap();
                same(&core::array::from_fn::<_, 3, _>(|_| ctx.t_next_reg(r, 1, 3).unwrap().unwrap()));
                assert!(ctx.t_next_reg(r, 1, 3).unwrap().is_none());
                same(&ctx.collect(&list).unwrap());
                // Too few to reach the hole, and enough: the general way reads that.
                assert!(ctx.t_unpack_items(r, 1, 0, 1, false));
                assert_eq!(ctx.t_unpack_items(r, 1, 0, 2, false), !sparse);
            }));
        }
    }

    #[test]
    fn unified_hash_keys_round_trip_as_numbers_only_for_double_hosts() {
        let normalized = Rules::NUMERIC_KEYS_UNIFY;
        for rules in [normalized, normalized.with(Rules::DOUBLE_NUMBERS)] {
            with_names(rules, &[], |ctx| {
                let key = if rules.has(Rules::DOUBLE_NUMBERS) { Value::num(0.0) } else { Value::int(0) };
                let wide = 9_007_199_254_740_993_i64;
                assert_eq!(ctx.collection_key(Value::int(wide)).as_index(), Some(wide));
                for kind in [abi::MAP, abi::SET] {
                    let source = ctx.new_table(Table::new(kind)).unwrap();
                    ctx.set(&source, Value::num(-0.0), Value::int(3)).unwrap();
                    let it = ctx.iterate(&source, 1).unwrap();
                    assert_eq!(ctx.advance(&it).unwrap().unwrap().word(), key.word());
                    if kind == abi::MAP {
                        let (seen, _) = ctx.t_next_pair(&source, &Value::NIL).unwrap().unwrap().unwrap();
                        assert_eq!(seen.word(), key.word());
                        assert!(ctx.t_next_pair(&source, &seen).unwrap().unwrap().is_none());
                    }
                }
            });
        }
    }

    #[test]
    fn frame_items_require_opt_in_and_resolved_value_mode() {
        let rules = Rules(u128::from(ONE_BASED)).with(Rules::ITERATES_PAIRS);
        with_names(rules, &[], |ctx| frame(|r| {
            let input = ctx.new_list(abi::LIST, vec![Value::int(8)]).unwrap();
            r.set(0, input);
            // Old compilers use either no scratch, fresh NILs or a prior
            // integer range. All three must keep a normal boxed iterator.
            for scratch in [0, 3, 3] {
                ctx.t_iterate_reg(r, 1, 0, scratch, 0).unwrap();
                assert!(!frame_items(r.word(1)));
                assert_eq!(ctx.t_next_reg(r, 1, 0).unwrap().unwrap().as_index(), Some(8));
                if scratch != 0 { r.set(2, Value::int(11)); }
            }
            for mode in [1, 2, 3] {
                request_items(r);
                ctx.t_iterate_reg(r, 1, 0, 3, mode).unwrap();
                assert!(!frame_items(r.word(1)));
                let step = ctx.t_step_any(&r.get(1)).unwrap().unwrap();
                match step {
                    Yield::One(key) if mode == 1 => assert_eq!(key.as_index(), Some(1)),
                    Yield::Pair(key, value) if mode != 1 => {
                        assert_eq!(key.as_index(), Some(1));
                        assert_eq!(value.as_index(), Some(8));
                    }
                    _ => panic!("lost iteration mode"),
                }
            }
            request_items(r);
            ctx.t_iterate_reg(r, 1, 0, 3, 0).unwrap();
            assert!(frame_items(r.word(1)));
            assert_eq!(r.word(2).bits, 0);
            assert_eq!(ctx.t_next_reg(r, 1, 3).unwrap().unwrap().as_index(), Some(8));
        }));
    }

    #[test]
    fn frame_items_keep_the_source_until_exhaustion_and_observe_mutation() {
        with_module(|ctx| frame(|r| {
            let list = ctx.new_list(abi::LIST, vec![Value::int(2), Value::HOLE]).unwrap();
            let child = ctx.new_list(abi::LIST, vec![]).unwrap();
            let owners = || list.payload().unwrap().strong();
            let initial = owners();
            r.set(0, list.clone());
            request_items(r);
            // The input can be the destination. The marked word now owns it.
            ctx.t_iterate_reg(r, 0, 0, 3, 3).unwrap();
            assert!(frame_items(r.word(0)));
            assert_eq!(owners(), initial + 1);
            // Mimic the increment performed by LLVM for a present element.
            r.set(2, Value::int(1));
            assert!(ctx.t_next_reg(r, 0, 3).unwrap().unwrap().is_nil());
            list.with_table(|t| {
                t.items.try_reserve(64).unwrap();
                t.items.push(child.clone());
                t.items.push(Value::int(4));
                // Invalidating the view cannot change the active cursor.
                t.proto = child.clone();
            }).unwrap();
            assert_eq!(list.exposed_bounds(), Some((0, 0, false)));
            let value = ctx.t_next_reg(r, 0, 3).unwrap().unwrap();
            assert!(value.same(&child));
            list.with_table(|t| { drop(t.items.pop()); t.items.truncate(1); }).unwrap();
            assert!(ctx.t_next_reg(r, 0, 3).unwrap().is_none());
            assert_eq!(owners(), initial);
            assert!(value.same(&child));
            list.with_table(|t| t.items.resize(6, Value::int(5))).unwrap();
            assert!(ctx.t_next_reg(r, 0, 3).unwrap().is_none());
        }));
    }

    #[test]
    fn frame_tuple_skips_holes_and_close_drops_the_owner() {
        with_module(|ctx| frame(|r| {
            let tuple = ctx.new_list(abi::TUPLE, vec![Value::HOLE, Value::int(6), Value::int(7)]).unwrap();
            r.set(0, tuple.clone());
            let initial = tuple.payload().unwrap().strong();
            request_items(r);
            ctx.t_iterate_reg(r, 1, 0, 3, 0).unwrap();
            assert!(frame_items(r.word(1)));
            assert_eq!(ctx.t_next_reg(r, 1, 3).unwrap().unwrap().as_index(), Some(6));
            assert_eq!(r.word(2).bits, 2);
            assert!(!ctx.t_close_reg(r, 1).unwrap().1);
            assert_eq!(tuple.payload().unwrap().strong(), initial);
            assert!(ctx.t_next_reg(r, 1, 3).unwrap().is_none());
            assert!(!ctx.t_close_reg(r, 1).unwrap().1);
        }));
    }

    #[test]
    fn frame_request_leaves_an_existing_cursor_shared() {
        with_module(|ctx| frame(|r| {
            let list = ctx.new_list(abi::LIST, vec![Value::int(3), Value::int(7)]).unwrap();
            let it = ctx.iterate(&list, 0).unwrap();
            r.set(0, it.clone());
            request_items(r);
            ctx.t_iterate_reg(r, 1, 0, 3, 0).unwrap();
            assert!(!frame_items(r.word(1)));
            assert_eq!(ctx.t_next_reg(r, 1, 3).unwrap().unwrap().as_index(), Some(3));
            assert_eq!(ctx.advance(&it).unwrap().unwrap().as_index(), Some(7));
        }));
    }

    #[test]
    fn ordered_steps_keep_one_key_snapshot_and_read_the_current_values() {
        with_names(Rules::TEXT_KEYS.with(Rules::FIELDS_ARE_KEYS), &["name", "23", "7", "new", "\0hidden"], |ctx| {
            let object = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            for i in [0, 1, 2, 4] { ctx.set_field(&object, ctx.constant(i), Value::int(i as i64)).unwrap(); }
            let it = ctx.iterate_own(&object, 2).unwrap();
            let buffer = || on_cursor(&it, |c| match c {
                Cursor::Ordered { keys, .. } => keys.as_ptr(),
                _ => panic!(),
            }).unwrap();
            let original = buffer();
            let Some(Yield::Pair(first, _)) = ctx.t_step_any(&it).unwrap() else { panic!() };
            assert!(ctx.identical(&first, ctx.constant(2)));
            assert_eq!(buffer(), original);
            assert!(ctx.t_remove_own(&object, ctx.constant(1)).unwrap());
            ctx.set_field(&object, ctx.constant(0), Value::int(42)).unwrap();
            ctx.set_field(&object, ctx.constant(3), Value::int(1)).unwrap();
            let Some(Yield::Pair(second, value)) = ctx.t_step_any(&it).unwrap() else { panic!() };
            assert!(ctx.identical(&second, ctx.constant(0)));
            assert_eq!(value.as_index(), Some(42));
            assert_eq!(buffer(), original);
            assert!(ctx.t_step_any(&it).unwrap().is_none());
        });
    }

    #[test]
    fn cursor_reads_keep_cached_absence_and_observe_subsequent_writes() {
        with_module(|ctx| {
            let list = ctx.new_list(abi::LIST, vec![Value::int(2), Value::HOLE, Value::int(6)]).unwrap();
            let it = ctx.t_new_cursor(Cursor::Items { source: list.clone(), next: 0, mode: Mode::Values }).unwrap();
            list.with_table(|t| t.flags |= WATCHED).unwrap();
            list.read_table(|t| t.absent.set(0x24)).unwrap();
            let mut cells = [it];
            // SAFETY: cells owns a complete register for the scope of the test.
            let regs = unsafe { Regs::new(cells.as_mut_ptr().cast()) };
            assert_eq!(ctx.t_next_reg(&regs, 0, 0).unwrap().unwrap().as_index(), Some(2));
            assert!(ctx.t_next_reg(&regs, 0, 0).unwrap().unwrap().is_nil());
            assert_eq!(list.read_table(|t| t.absent.get()), Some(0x24));
            list.with_table(|t| t.items[2] = Value::int(9)).unwrap();
            assert_eq!(ctx.advance(&cells[0]).unwrap().unwrap().as_index(), Some(9));
            assert!(ctx.t_next_reg(&regs, 0, 0).unwrap().is_none());
            assert!(ctx.advance(&cells[0]).unwrap().is_none());
        });
    }

    #[cfg(feature = "aot-buffer")]
    mod typed_values {
        use super::*;
        use crate::managed::dynamic::typed::Info;
        use lumen_common::buffer::ElemKind;

        fn view(ctx: &Context, buffer: &Value, flags: u32) -> Value {
            ctx.typed_make(Info {
                buffer: buffer.clone(), offset: 1, len: 2, kind: ElemKind::U8, flags, proto: Value::NIL,
            }).unwrap()
        }

        #[test]
        fn frame_view_resumes_at_the_live_position_and_drops_the_owner() {
            with_names(Rules::ITERATOR_RECORDS.with(Rules::DOUBLE_NUMBERS), &[], |ctx| frame(|r| {
                let buffer = ctx.object(Object::Bytes(vec![9, 2, 3].into())).unwrap();
                let source = view(ctx, &buffer, abi::TYPED_LENIENT);
                let owners = || source.payload().unwrap().strong();
                let initial = owners();
                r.set(0, source.clone());
                r.set(2, Value::plain(Word { aux: abi::FRAME_VIEWS, ..r.word(2) }));
                ctx.t_iterate_reg(r, 0, 0, 3, 3).unwrap();
                assert!(frame_items(r.word(0)));
                assert_eq!(owners(), initial + 1);
                // The first step was emitted inline. A later miss must use
                // the same backing store and resume at the next element.
                r.set(2, Value::int(1));
                assert!(ctx.buffer_write(&buffer, 2, &[33]).unwrap());
                assert_eq!(ctx.t_next_reg(r, 0, 3).unwrap().unwrap().as_num(), Some(33.0));
                assert!(ctx.t_next_reg(r, 0, 3).unwrap().is_none());
                assert_eq!(owners(), initial);
                assert!(ctx.t_next_reg(r, 0, 3).unwrap().is_none());
            }));
        }

        #[test]
        fn shared_position_sees_alias_writes_and_releases_the_view() {
            with_names(Rules::ITERATOR_RECORDS.with(Rules::DOUBLE_NUMBERS), &[], |ctx| frame(|r| {
                let buffer = ctx.object(Object::Bytes(vec![9, 2, 3].into())).unwrap();
                let source = view(ctx, &buffer, abi::TYPED_LENIENT);
                let owners = || source.payload().unwrap().strong();
                let initial = owners();
                r.set(0, source.clone());
                request_items(r);
                ctx.t_iterate_reg(r, 1, 0, 3, 3).unwrap();
                r.set(0, Value::NIL);
                assert!(!frame_items(r.word(1)));
                let it = r.get(1);
                assert_eq!(owners(), initial + 1);
                let first = ctx.t_next_reg(r, 1, 3).unwrap().unwrap();
                assert_eq!(first.tag(), abi::NUM);
                assert_eq!(first.as_num(), Some(2.0));
                assert!(ctx.buffer_write(&buffer, 2, &[17]).unwrap());
                assert_eq!(ctx.advance(&it).unwrap().unwrap().as_num(), Some(17.0));
                assert!(ctx.t_next_reg(r, 1, 3).unwrap().is_none());
                assert_eq!(owners(), initial);
                let left = ctx.iterate(&source, 0).unwrap();
                ctx.t_close(&left).unwrap();
                assert_eq!(ctx.advance(&left).unwrap().unwrap().as_num(), Some(2.0));
                drop(left);
                assert_eq!(owners(), initial);
            }));
        }

        #[test]
        fn tracking_reads_the_new_extent_and_stays_done_after_regrowth() {
            with_names(Rules::ITERATOR_RECORDS, &[], |ctx| {
                let buffer = ctx.object(Object::Bytes(vec![0, 3].into())).unwrap();
                let source = view(ctx, &buffer, abi::TYPED_LENIENT | abi::TYPED_TRACKING);
                let it = ctx.iterate(&source, 0).unwrap();
                assert_eq!(ctx.advance(&it).unwrap().unwrap().as_index(), Some(3));
                ctx.edit_bytes(&buffer, |b| { b.extend_from_slice(&[4, 5]); Some(()) }).unwrap();
                assert_eq!(ctx.advance(&it).unwrap().unwrap().as_index(), Some(4));
                ctx.edit_bytes(&buffer, |b| { b.truncate(1); Some(()) }).unwrap();
                assert!(ctx.advance(&it).unwrap().is_none());
                ctx.edit_bytes(&buffer, |b| { b.resize(5, 6); Some(()) }).unwrap();
                assert!(ctx.advance(&it).unwrap().is_none());
            });
        }

        #[test]
        fn pairs_are_lists_where_iterators_answer_with_records() {
            for (rules, kind) in [(Rules::ITERATOR_RECORDS, abi::LIST), (Rules(0), abi::TUPLE)] {
                with_names(rules, &[], |ctx| {
                    let map = ctx.new_list(abi::MAP, Vec::new()).unwrap();
                    ctx.raw_set(&map, Value::int(1), Value::int(2)).unwrap();
                    let it = ctx.iterate(&map, 2).unwrap();
                    assert_eq!(ctx.advance(&it).unwrap().unwrap().table_kind(), Some(kind));
                    assert!(ctx.advance(&it).unwrap().is_none());
                });
            }
        }

        #[test]
        fn fixed_bounds_are_checked_on_creation_and_before_advancing() {
            with_names(Rules::ITERATOR_RECORDS, &[], |ctx| {
                let buffer = ctx.object(Object::Bytes(vec![0, 2, 3].into())).unwrap();
                let source = view(ctx, &buffer, abi::TYPED_LENIENT);
                let it = ctx.iterate(&source, 3).unwrap();
                ctx.edit_bytes(&buffer, |b| { b.truncate(2); Some(()) }).unwrap();
                assert_eq!(ctx.iterate(&source, 0).err(), Some(EXCEPTION));
                assert_eq!(ctx.pending.take(), TYPE);
                assert_eq!(ctx.advance(&it).err(), Some(EXCEPTION));
                assert_eq!(ctx.pending.take(), TYPE);
                ctx.edit_bytes(&buffer, |b| { b.push(4); Some(()) }).unwrap();
                assert_eq!(ctx.advance(&it).unwrap().unwrap().as_index(), Some(2));
                ctx.typed_update(&source, |t| t.release());
                assert_eq!(ctx.advance(&it).err(), Some(EXCEPTION));
                assert_eq!(ctx.pending.take(), TYPE);
            });
        }

        #[test]
        fn snapshots_remain_available_for_other_policies_and_pairs() {
            for (rules, flags, mode) in [
                (Rules::default(), abi::TYPED_LENIENT, 0),
                (Rules::ITERATOR_RECORDS, 0, 3),
                (Rules::ITERATOR_RECORDS, abi::TYPED_LENIENT, 2),
            ] {
                with_names(rules, &[], |ctx| {
                    let buffer = ctx.object(Object::Bytes(vec![0, 2, 3].into())).unwrap();
                    let source = view(ctx, &buffer, flags);
                    let it = ctx.iterate(&source, mode).unwrap();
                    assert!(ctx.buffer_write(&buffer, 1, &[9]).unwrap());
                    match ctx.t_step_any(&it).unwrap().unwrap() {
                        Yield::One(v) if mode != 2 => assert_eq!(v.as_index(), Some(2)),
                        Yield::Pair(_, v) if mode == 2 => assert_eq!(v.as_index(), Some(2)),
                        _ => panic!("unexpected typed iteration mode"),
                    }
                });
            }
        }
    }

    #[test]
    fn objects_and_functions_are_iterated_only_where_the_language_says_so() {
        for only in [false, true] {
            let rules = if only { Rules::ITERABLES_ONLY.with(Rules::ITERATOR_RECORDS) } else { Rules::ITERATOR_RECORDS };
            with_names(rules, &["a"], |ctx| {
                let object = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
                ctx.set_field(&object, &ctx.constant(0).clone(), Value::int(1)).unwrap();
                let function = Value::plain(Word::native(Intrinsic::Floor as u32));
                for v in [&object, &function] {
                    assert_eq!(ctx.iterate(v, 3).is_err(), only);
                    if only { assert_eq!(ctx.pending.take(), abi::NOT_ITERABLE); }
                }
                // Asking for the entries of an object is no iteration of the program.
                let entries = ctx.iterate_own(&object, 2).unwrap();
                assert!(ctx.advance(&entries).unwrap().is_some());
                assert!(ctx.advance(&entries).unwrap().is_none());
                let map = ctx.new_list(abi::MAP, Vec::new()).unwrap();
                assert!(ctx.iterate(&map, 3).is_ok());
            });
        }
    }

    #[test]
    fn buffered_values_ranges_and_pairs_keep_their_iteration_modes() {
        with_module(|ctx| {
            let item = ctx.new_list(abi::LIST, vec![Value::int(1)]).unwrap();
            let buffer = ctx.t_new_cursor(Cursor::reversed(vec![item.clone(), Value::HOLE, item.clone()])).unwrap();
            assert!(ctx.advance(&buffer).unwrap().unwrap().same(&item));
            assert!(ctx.advance(&buffer).unwrap().unwrap().is_nil());
            assert!(ctx.advance(&buffer).unwrap().unwrap().same(&item));
            assert!(ctx.advance(&buffer).unwrap().is_none());
            let range = ctx.t_new_cursor(Cursor::range(5, 0, -2)).unwrap();
            for expected in [5, 3, 1] {
                assert_eq!(ctx.advance(&range).unwrap().unwrap().as_index(), Some(expected));
            }
            assert!(ctx.advance(&range).unwrap().is_none());
            let it = ctx.t_new_cursor(Cursor::Items { source: item, next: 0, mode: Mode::Pairs }).unwrap();
            let Some(Yield::Pair(_, v)) = ctx.t_step_any(&it).unwrap() else { panic!("expected a pair") };
            assert_eq!(v.as_index(), Some(1));
            assert!(ctx.advance(&it).unwrap().is_none());
        });
    }
}
