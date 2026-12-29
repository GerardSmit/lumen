//! Typed views: a window of a byte buffer read and written as numbers of one element kind.
//! The buffer is a separate object, so views over the same bytes see each other's writes.
use super::*;
use lumen_common::buffer::{
    convert_all, load_all, store_all,
    load_f64, load_int, store_f64, store_float_checked, store_int_checked, ByteOrder, ElemKind,
};
#[cfg(feature = "aot-bigint")]
use lumen_common::buffer::store_int_wrapping;

pub(super) const ORDER: ByteOrder = ByteOrder::NATIVE;

/// The bytes of a buffer with a limit up to which the program can resize it. Such buffers are rare, and what they hold
/// more than others would make every object larger.
pub(super) struct Resizable {
    data: table::Items<u8>,
    maximum: usize,
}

impl Object {
    /// The object of a new buffer that can change, with a limit when the program can resize it.
    pub(super) fn buffer(data: Vec<u8>, maximum: Option<usize>) -> Self {
        match maximum {
            Some(maximum) => Self::Resizable(Box::new(Resizable { data: data.into(), maximum })),
            None => Self::Bytes(data.into()),
        }
    }
}

impl Kind {
    /// The bytes of a buffer that can change. All views share the pointer and length cells of these, including across
    /// relocation.
    pub(super) fn bytes(&self) -> Option<&table::Items<u8>> {
        match self {
            Self::Dynamic(Object::Bytes(b)) => Some(b),
            Self::Dynamic(Object::Resizable(b)) => Some(&b.data),
            _ => None,
        }
    }

    pub(super) fn bytes_mut(&mut self) -> Option<&mut table::Items<u8>> {
        match self {
            Self::Dynamic(Object::Bytes(b)) => Some(b),
            Self::Dynamic(Object::Resizable(b)) => Some(&mut b.data),
            _ => None,
        }
    }
}

/// The state of a view.
pub(super) struct Typed {
    #[cfg(target_pointer_width = "64")]
    view: abi::PackedView,
    buffer: Value,
    offset: usize,
    len: usize,
    kind: ElemKind,
    flags: u32,
    proto: Value,
    /// Ordinary named properties belong to this view, never to the buffer
    /// or the prototype shared with other views.
    fields: Value,
}

impl Typed {
    pub(super) fn release(&mut self) {
        self.flags |= abi::TYPED_RELEASED;
        #[cfg(target_pointer_width = "64")]
        { self.view.direct.length = 0; }
    }

    #[cfg(target_pointer_width = "64")]
    pub(super) fn expose(&mut self) -> u64 {
        if self.flags & abi::TYPED_RELEASED != 0 { return no_view(); }
        let limit = if self.flags & abi::TYPED_TRACKING != 0 { u32::MAX } else {
            let Ok(n) = u32::try_from(self.len) else { return no_view() };
            n
        };
        let Some(p) = self.buffer.payload() else { return no_view() };
        let Ok(payload) = p.try_borrow() else { return no_view() };
        let Some(b) = payload.kind.bytes() else { return no_view() };
        // The view owns the backing object for its entire lifetime. During
        // a structural edit Items::vec temporarily publishes a zero length.
        (self.view.pointer, self.view.bytes) = b.addresses();
        self.view.offset = self.offset as u64;
        self.view.limit = limit;
        self.view.kind = self.kind as u32;
        self.view.flags = self.flags;
        if self.fields.is_nil() && self.flags & abi::TYPED_LENIENT != 0 {
            self.view.direct.shape = abi::PACKED_SHAPE;
            self.view.direct.proto = super::table::proto_key(&self.proto);
        }
        self.view.direct.length = abi::PACKED_VIEW;
        core::ptr::from_ref(&self.view) as usize as u64
    }

    pub(super) fn edges(&self) -> impl Iterator<Item = &Value> {
        [&self.buffer, &self.proto, &self.fields].into_iter()
    }
}

/// A copy of a view's state, to use without holding its payload.
#[derive(Clone)]
pub(super) struct Info {
    pub buffer: Value,
    pub offset: usize,
    pub len: usize,
    pub kind: ElemKind,
    pub flags: u32,
    pub proto: Value,
}

impl Info {
    pub(super) fn lenient(&self) -> bool { self.flags & abi::TYPED_LENIENT != 0 }
    pub(super) fn size(&self) -> usize { self.kind.size() }

    /// Integer-indexed objects distinguish canonical numeric names from
    /// ordinary properties. Other policies keep their own indexing rules.
    pub(super) fn text_indices(&self, rules: Rules) -> bool {
        self.lenient() && rules.has(Rules::TEXT_KEYS) && rules.index() == crate::aot_abi::ZERO_BASED
            && !rules.has(Rules::TRUNCATED_POSITIONS)
    }
}

pub(super) fn elem_kind(code: i64) -> Option<ElemKind> {
    usize::try_from(code).ok().filter(|&c| c <= abi::ELEM_U64 as usize).and_then(|c| ElemKind::ALL.get(c).copied())
}

/// The `ELEM_*` code of a kind of elements.
pub(super) fn elem_code(kind: ElemKind) -> u8 { ElemKind::ALL.iter().position(|k| *k == kind).unwrap_or_default() as u8 }

impl Context {
    pub(super) fn buffer_size(&self, v: &Value) -> Option<(usize, Option<usize>)> {
        let guard = v.payload()?.try_borrow().ok()?;
        match &guard.kind {
            Kind::Dynamic(Object::Bytes(b)) => Some((b.len(), None)),
            Kind::Dynamic(Object::Resizable(b)) => Some((b.data.len(), Some(b.maximum))),
            Kind::Dynamic(Object::Frozen(b)) => Some((b.len(), None)),
            _ => None,
        }
    }

    pub(super) fn typed_info(&self, v: &Value) -> Option<Info> {
        let guard = v.payload()?.try_borrow().ok()?;
        match &guard.kind {
            Kind::Dynamic(Object::Typed(t)) => Some(Info {
                buffer: t.buffer.clone(), offset: t.offset, len: t.len, kind: t.kind, flags: t.flags, proto: t.proto.clone(),
            }),
            _ => None,
        }
    }

    /// Where the live bytes of a writable buffer or of a view of one start, and how many they are.
    #[cfg(feature = "aot-bind")]
    pub(super) fn byte_window(&self, v: &Value) -> Option<(*mut u8, usize)> {
        let view = self.typed_info(v);
        let (buffer, range) = match &view {
            Some(info) => {
                let bytes = self.typed_count(info) * info.size();
                (&info.buffer, Some((if bytes == 0 { 0 } else { info.offset }, bytes)))
            }
            None => (v, None),
        };
        let mut payload = buffer.payload()?.try_borrow_mut().ok()?;
        let b = payload.kind.bytes_mut()?;
        let (offset, len) = range.unwrap_or((0, b.len()));
        let window = b.get_mut(offset..offset.checked_add(len)?)?;
        Some((window.as_mut_ptr(), len))
    }

    pub(super) fn typed_make(&self, info: Info) -> Res<Value> {
        let state = Typed {
            #[cfg(target_pointer_width = "64")]
            view: abi::PackedView::default(),
            buffer: info.buffer, offset: info.offset, len: info.len, kind: info.kind, flags: info.flags, proto: info.proto,
            fields: Value::NIL,
        };
        self.object(Object::Typed(self.boxed(state)?))
    }

    pub(super) fn typed_fields(&self, v: &Value) -> Option<Value> {
        let guard = v.payload()?.try_borrow().ok()?;
        match &guard.kind {
            Kind::Dynamic(Object::Typed(t)) if !t.fields.is_nil() => Some(t.fields.clone()),
            _ => None,
        }
    }

    /// Publish the table only after its first insertion succeeds. The view
    /// is unborrowed during allocation and during any key or value conversion.
    pub(super) fn with_typed_fields(&self, v: &Value, insert: impl FnOnce(&Value) -> Res<()>) -> Res<()> {
        if let Some(fields) = self.typed_fields(v) { return insert(&fields); }
        let fields = self.new_table(Table::new(abi::OBJECT))?;
        insert(&fields)?;
        let Some(mut guard) = v.payload().and_then(|p| p.try_borrow_mut().ok()) else { return self.raise(TYPE) };
        if let Kind::Dynamic(Object::Typed(t)) = &mut guard.kind {
            if t.fields.is_nil() {
                #[cfg(target_pointer_width = "64")]
                {
                    t.view.direct.shape = 0;
                    t.view.direct.proto = 0;
                }
                t.fields = fields;
                return Ok(());
            }
        }
        drop(guard);
        self.raise(TYPE)
    }

    /// A valid starting position and the elements still within the backing store.
    pub(super) fn typed_span(&self, info: &Info) -> Option<usize> {
        if info.flags & abi::TYPED_RELEASED != 0 { return None; }
        let total = self.with_frozen(&info.buffer, <[u8]>::len)?;
        let room = total.checked_sub(info.offset)? / info.size();
        if info.flags & abi::TYPED_TRACKING != 0 { return Some(room); }
        if room < info.len && info.text_indices(self.rules()) { return None; }
        Some(info.len.min(room))
    }

    /// The number of elements the view currently covers.
    pub(super) fn typed_count(&self, info: &Info) -> usize {
        self.typed_span(info).unwrap_or(0)
    }

    /// Live value iterators validate the entire fixed view at creation and on
    /// every step. A length-tracking view can grow or shrink at each step.
    pub(super) fn typed_iterator_len(&self, info: &Info) -> Res<usize> {
        match self.typed_span(info) {
            Some(n) if info.flags & abi::TYPED_TRACKING != 0 || n == info.len => Ok(n),
            _ => self.raise(TYPE),
        }
    }

    pub(super) fn typed_len(&self, v: &Value) -> Option<usize> {
        self.typed_info(v).map(|info| self.typed_count(&info))
    }

    pub(super) fn element_out(&self, kind: ElemKind, bytes: &[u8], order: ByteOrder) -> Res<Value> {
        if kind.is_float() { return Ok(Value::num(load_f64(kind, bytes, order))); }
        let n = load_int(kind, bytes, order);
        #[cfg(feature = "aot-bigint")]
        if kind.is_64bit_int() && (self.distinct_bigints() || i64::try_from(n).is_err()) {
            if let Ok(word) = u64::try_from(n) { return Ok(Value::plain(Word::big_uint(word))); }
            return self.integer_value(lumen_common::bigint::BigInt::from_i128(n));
        }
        Ok(match i64::try_from(n) {
            Ok(n) => library::int_out(self, n),
            Err(_) => Value::num(n as f64),
        })
    }

    /// The bytes of a value stored as an element of a kind.
    pub(super) fn element_in(&self, kind: ElemKind, flags: u32, v: &Value, order: ByteOrder) -> Res<[u8; 8]> {
        let lenient = flags & abi::TYPED_LENIENT != 0;
        let range = if flags & abi::TYPED_RANGE_OVERFLOW != 0 { abi::OVERFLOW } else { abi::DOMAIN };
        let mut out = [0u8; 8];
        #[cfg(feature = "aot-bigint")]
        if kind.is_64bit_int() {
            if let Some(big) = self.big_value(v) {
                if lenient {
                    store_int_wrapping(kind, big.to_i128_wrapping(), &mut out, order);
                    return Ok(out);
                }
                return match big.to_i128().map(|n| store_int_checked(kind, n, &mut out, order)) {
                    Some(Ok(())) => Ok(out),
                    _ => self.detail(range, "value out of range for the element format"),
                };
            }
            if lenient {
                if let Some(n) = v.as_index() {
                    store_int_wrapping(kind, i128::from(n), &mut out, order);
                    return Ok(out);
                }
            }
        }
        if lenient {
            let n = self.to_num(v)?;
            store_f64(kind, n, &mut out, order);
        } else if kind.is_float() {
            // A floating view must also preserve the sign of a floating zero.
            let Some(x) = v.as_num() else { return self.raise(TYPE) };
            if store_float_checked(kind, x, &mut out, order).is_err() { return self.detail(abi::OVERFLOW, "float too large to pack"); }
        } else {
            let Some(n) = v.as_index() else { return self.raise(TYPE) };
            if store_int_checked(kind, i128::from(n), &mut out, order).is_err() {
                return self.detail(range, "value out of range for the element format");
            }
        }
        Ok(out)
    }

    pub(super) fn typed_read(&self, info: &Info, nth: usize) -> Res<Value> {
        let size = info.size();
        let at = info.offset + nth * size;
        let raw = self.with_frozen(&info.buffer, |b| {
            let slice = b.get(at..at.checked_add(size)?)?;
            let mut word = [0u8; 8];
            word[..size].copy_from_slice(slice);
            Some(word)
        });
        match raw.flatten() {
            Some(word) => self.element_out(info.kind, &word[..size], ORDER),
            None => Ok(Value::NIL),
        }
    }

    /// Store `data` in a buffer at a byte position. False when it does not fit.
    pub(super) fn buffer_write(&self, buffer: &Value, at: usize, data: &[u8]) -> Res<bool> {
        self.buffer_patch(buffer, at, data.len(), |dest| dest.copy_from_slice(data))
    }

    /// Borrow a checked byte range after argument conversions have
    /// completed. Its writer must neither resize nor call guest code.
    pub(super) fn buffer_patch(
        &self, buffer: &Value, at: usize, size: usize, write: impl FnOnce(&mut [u8]),
    ) -> Res<bool> {
        let outcome = buffer.payload().and_then(|p| match &mut p.try_borrow_mut().ok()?.kind {
            Kind::Dynamic(Object::Frozen(_)) => Some(None),
            kind => kind.bytes_mut().map(|b| Some(match at.checked_add(size).and_then(|end| b.get_mut(at..end)) {
                Some(dest) => { write(dest); true }
                None => false,
            })),
        });
        match outcome {
            Some(Some(done)) => Ok(done),
            Some(None) => self.detail(TYPE, "cannot modify read-only memory"),
            None => self.raise(TYPE),
        }
    }

    fn typed_store(&self, info: &Info, nth: usize, word: &[u8; 8]) -> Res<()> {
        let size = info.size();
        let stored = self.buffer_write(&info.buffer, info.offset + nth * size, &word[..size])?;
        if stored || info.lenient() { Ok(()) } else { self.raise(abi::BOUNDS) }
    }

    pub(super) fn typed_write(&self, info: &Info, nth: usize, v: &Value) -> Res<()> {
        let word = self.element_in(info.kind, info.flags, v, ORDER)?;
        self.typed_store(info, nth, &word)
    }

    /// A BigInt view uses the numeric primitive of an object without a
    /// detour through f64. A nonprimitive valueOf result permits toString.
    #[cfg(feature = "aot-bigint")]
    fn typed_big_value(&self, value: &Value) -> Res<Value> {
        let primitive = if value.table_kind().is_some() {
            let first = match self.hook(value, Hook::ToFloat).filter(|f| self.is_callable(f)) {
                Some(f) => Some(self.call_value(&f, alloc::vec![value.clone()])?),
                None => self.unboxed(value),
            };
            match first {
                Some(v) if !matches!(v.tag(), abi::REF | abi::NATIVE) || v.is_text() || self.is_big(&v) => v,
                _ => match self.hook(value, Hook::ToText) {
                    Some(f) if self.is_callable(&f) => self.call_value(&f, alloc::vec![value.clone()])?,
                    Some(_) => return self.raise(TYPE),
                    None => self.display_text(value, false)?,
                },
            }
        } else { value.clone() };
        if self.is_big(&primitive) { return Ok(primitive); }
        if super::text::is_symbol(&primitive) || !primitive.is_text() && primitive.as_bool().is_none() {
            return self.raise(TYPE);
        }
        self.big_intrinsic(Intrinsic::ToBig, core::slice::from_ref(&primitive))
    }

    /// A canonical numeric property coerces the value once even if its key
    /// can never be valid. A conversion hook can resize or release the view.
    pub(super) fn typed_index_write(&self, on: &Value, info: &Info, index: Option<usize>, value: &Value) -> Res<()> {
        if super::text::is_symbol(value) { return self.raise(TYPE); }
        #[cfg(feature = "aot-bigint")]
        let converted;
        #[cfg(feature = "aot-bigint")]
        let value = if self.distinct_bigints() && info.kind.is_64bit_int() {
            converted = self.typed_big_value(value)?;
            &converted
        } else {
            if self.distinct_bigints() && self.is_big(value) { return self.raise(TYPE); }
            value
        };
        let word = self.element_in(info.kind, info.flags, value, ORDER)?;
        let Some(pos) = index else { return Ok(()) };
        let Some(current) = self.typed_info(on) else { return self.raise(TYPE) };
        if pos >= self.typed_count(&current) { return Ok(()); }
        self.typed_store(&current, pos, &word)
    }

    /// Store the first `count` elements of `from` in `to` from element `at` on, all at once. Both have them.
    /// False, with nothing done, where the elements need more than a conversion of numbers.
    pub(super) fn typed_convert(&self, from: &Info, to: &Info, at: usize, count: usize) -> Res<bool> {
        if !to.lenient() || from.kind.is_64bit_int() || to.kind.is_64bit_int() { return Ok(false); }
        let mut bytes = Vec::new();
        library::reserve(self, &mut bytes, count * from.size())?;
        // The two can share their memory.
        let read = self.with_frozen(&from.buffer, |b| b.get(from.offset..from.offset + count * from.size()).map(|b| bytes.extend_from_slice(b)));
        if read.flatten().is_none() { return self.raise(abi::BOUNDS); }
        self.buffer_patch(&to.buffer, to.offset + at * to.size(), count * to.size(), |out| convert_all(from.kind, &bytes, to.kind, out, ORDER))
    }

    /// Store `nums` in `to` from element `at` on. As [`Self::typed_convert`] otherwise.
    pub(super) fn typed_numbers(&self, nums: &[f64], to: &Info, at: usize) -> Res<bool> {
        if !to.lenient() || to.kind.is_64bit_int() { return Ok(false); }
        self.buffer_patch(&to.buffer, to.offset + at * to.size(), nums.len() * to.size(), |out| store_all(to.kind, nums, out, ORDER))
    }

    pub(super) fn typed_values(&self, info: &Info) -> Res<Vec<Value>> {
        let (size, count) = (info.size(), self.typed_count(info));
        if count == 0 { return Ok(Vec::new()); }
        let mut out = Vec::new();
        library::reserve(self, &mut out, count)?;
        let range = info.offset..info.offset + count * size;
        // Signed 64-bit reads may allocate an arbitrary-precision value.
        // End the buffer borrow before an allocation can collect the heap.
        #[cfg(feature = "aot-bigint")]
        if info.kind.is_64bit_int() {
            let mut bytes = Vec::new();
            library::reserve(self, &mut bytes, range.len())?;
            self.with_frozen(&info.buffer, |b| bytes.extend_from_slice(&b[range]));
            for c in bytes.chunks_exact(size) { out.push(self.element_out(info.kind, c, ORDER)?); }
            return Ok(out);
        }
        if self.rules().has(Rules::DOUBLE_NUMBERS) && !info.kind.is_64bit_int() {
            let mut nums = [0.0; 256];
            self.with_frozen(&info.buffer, |b| for run in b[range].chunks(nums.len() * size) {
                let n = run.len() / size;
                load_all(info.kind, run, &mut nums[..n], ORDER);
                out.extend(nums[..n].iter().map(|&x| Value::num(x)));
            });
            return Ok(out);
        }
        if let Some(result) = self.with_frozen(&info.buffer, |b| {
            for c in b[range].chunks_exact(size) { out.push(self.element_out(info.kind, c, ORDER)?); }
            Ok::<_, u32>(())
        }) { result?; }
        Ok(out)
    }

    pub(super) fn typed_list(&self, info: &Info) -> Res<Value> {
        self.new_list(abi::LIST, self.typed_values(info)?)
    }

    pub(super) fn typed_items(&self, v: &Value) -> Option<Res<Value>> {
        self.typed_info(v).map(|info| self.typed_list(&info))
    }

    /// `v[start:stop]` as a view of the same bytes. Steps other than 1 are not supported.
    pub(super) fn typed_slice(&self, v: &Value, from: i64, to: i64, step: i64) -> Option<Res<Value>> {
        let mut info = self.typed_info(v)?;
        if step != 1 { return Some(self.raise(UNSUPPORTED)); }
        let count = self.typed_count(&info) as i64;
        let from = from.clamp(0, count);
        let to = to.clamp(from, count);
        info.offset += from as usize * info.size();
        info.len = (to - from) as usize;
        info.flags &= !abi::TYPED_TRACKING;
        Some(self.typed_make(info))
    }

    pub(super) fn typed_update(&self, v: &Value, f: impl FnOnce(&mut Typed)) {
        if let Some(p) = v.payload() {
            if let Ok(mut guard) = p.try_borrow_mut() {
                if let Kind::Dynamic(Object::Typed(t)) = &mut guard.kind { f(t); }
            }
        }
    }

    /// Let `v` inherit from `proto`. False when it is no view.
    pub(super) fn typed_inherit(&self, v: &Value, proto: &Value) -> bool {
        let mut old = None;
        self.typed_update(v, |t| {
            old = Some(core::mem::replace(&mut t.proto, proto.clone()));
            #[cfg(target_pointer_width = "64")]
            if t.view.direct.shape == abi::PACKED_SHAPE { t.view.direct.proto = super::table::proto_key(proto); }
        });
        old.is_some()
    }

    /// Change a changeable buffer's bytes. The closure answers None when it could not allocate.
    pub(super) fn edit_bytes<T>(&self, buffer: &Value, f: impl FnOnce(&mut Vec<u8>) -> Option<T>) -> Res<T> {
        let out = buffer.payload().and_then(|p| Some(p.try_borrow_mut().ok()?.kind.bytes_mut()?.vec(f)));
        match out {
            Some(Some(t)) => Ok(t),
            Some(None) => self.exhausted(),
            None => self.detail(TYPE, "cannot modify read-only memory"),
        }
    }

    /// Element-wise equality where a view that raises on bad values (not a lenient one) takes
    /// part. None when no such view does.
    pub(super) fn typed_equal(&self, a: &Value, b: &Value) -> Option<Res<bool>> {
        let (x, y) = (self.typed_info(a), self.typed_info(b));
        if !x.iter().chain(y.iter()).any(|i| !i.lenient()) { return None; }
        let items = |v: &Value, info: Option<Info>| -> Option<Res<Vec<Value>>> {
            match info {
                Some(i) => Some(self.typed_values(&i)),
                None => self.with_frozen(v, |b| b.iter().map(|&n| Value::int(i64::from(n))).collect::<Vec<_>>()).map(Ok),
            }
        };
        let (Some(left), Some(right)) = (items(a, x), items(b, y)) else { return Some(Ok(false)) };
        Some((|| {
            let (left, right) = (left?, right?);
            if left.len() != right.len() { return Ok(false); }
            for (p, q) in left.iter().zip(&right) {
                if !self.equal(p, q)? { return Ok(false); }
            }
            Ok(true)
        })())
    }

    /// Whether a view's class chain contains `class`.
    pub(super) fn typed_instance(&self, info: &Info, class: &Value) -> Res<bool> {
        self.instance_in_chain(&info.proto, class)
    }
}
