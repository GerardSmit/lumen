//! Typed views: a window of a byte buffer read and written as numbers of one element kind.
//! The buffer is a separate object, so views over the same bytes see each other's writes.
use super::*;
use lumen_common::buffer::{
    load_f64, load_int, store_f64, store_float_checked, store_int_checked, store_int_wrapping, ByteOrder, ElemKind,
};

pub(super) const ORDER: ByteOrder = ByteOrder::NATIVE;

/// The state of a view.
pub(super) struct Typed {
    buffer: Value,
    offset: usize,
    len: usize,
    kind: ElemKind,
    flags: u32,
    proto: Value,
}

impl Typed {
    pub(super) fn release(&mut self) { self.flags |= abi::TYPED_RELEASED; }

    pub(super) fn edges(&self) -> impl Iterator<Item = &Value> {
        [&self.buffer, &self.proto].into_iter()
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
}

pub(super) fn elem_kind(code: i64) -> Option<ElemKind> {
    usize::try_from(code).ok().filter(|&c| c <= abi::ELEM_U64 as usize).and_then(|c| ElemKind::ALL.get(c).copied())
}

impl Context {
    pub(super) fn typed_info(&self, v: &Value) -> Option<Info> {
        let guard = v.payload()?.try_borrow().ok()?;
        match &guard.kind {
            Kind::Dynamic(Object::Typed(t)) => Some(Info {
                buffer: t.buffer.clone(), offset: t.offset, len: t.len, kind: t.kind, flags: t.flags, proto: t.proto.clone(),
            }),
            _ => None,
        }
    }

    pub(super) fn typed_make(&self, info: Info) -> Res<Value> {
        let state = Typed {
            buffer: info.buffer, offset: info.offset, len: info.len, kind: info.kind, flags: info.flags, proto: info.proto,
        };
        self.object(Object::Typed(self.boxed(state)?))
    }

    /// The number of elements the view currently covers.
    pub(super) fn typed_count(&self, info: &Info) -> usize {
        if info.flags & abi::TYPED_RELEASED != 0 { return 0; }
        let Some(total) = self.with_frozen(&info.buffer, <[u8]>::len) else { return 0 };
        let room = total.saturating_sub(info.offset) / info.size();
        if info.flags & abi::TYPED_TRACKING != 0 { room } else { info.len.min(room) }
    }

    pub(super) fn typed_len(&self, v: &Value) -> Option<usize> {
        self.typed_info(v).map(|info| self.typed_count(&info))
    }

    pub(super) fn element_out(&self, kind: ElemKind, bytes: &[u8], order: ByteOrder) -> Res<Value> {
        if kind.is_float() { return Ok(Value::num(load_f64(kind, bytes, order))); }
        let n = load_int(kind, bytes, order);
        #[cfg(feature = "aot-bigint")]
        if kind.is_64bit_int() && (self.distinct_bigints() || i64::try_from(n).is_err()) {
            return self.integer_value(lumen_common::bigint::BigInt::from_i128(n));
        }
        Ok(match i64::try_from(n) {
            Ok(n) => library::int_out(self, n),
            Err(_) => Value::num(n as f64),
        })
    }

    /// The bytes of a value stored as an element of a kind.
    pub(super) fn element_in(&self, kind: ElemKind, lenient: bool, v: &Value, order: ByteOrder) -> Res<[u8; 8]> {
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
                    _ => self.detail(abi::DOMAIN, "value out of range for the element format"),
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
            let Some(x) = v.as_index().map(|n| n as f64).or_else(|| v.as_num()) else { return self.raise(TYPE) };
            if store_float_checked(kind, x, &mut out, order).is_err() { return self.detail(abi::OVERFLOW, "float too large to pack"); }
        } else {
            let Some(n) = v.as_index() else { return self.raise(TYPE) };
            if store_int_checked(kind, i128::from(n), &mut out, order).is_err() {
                return self.detail(abi::DOMAIN, "value out of range for the element format");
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
        let outcome = buffer.payload().and_then(|p| match &mut p.try_borrow_mut().ok()?.kind {
            Kind::Dynamic(Object::Bytes(b)) => Some(Some(match at.checked_add(data.len()).and_then(|end| b.get_mut(at..end)) {
                Some(dest) => { dest.copy_from_slice(data); true }
                None => false,
            })),
            Kind::Dynamic(Object::Frozen(_)) => Some(None),
            _ => None,
        });
        match outcome {
            Some(Some(done)) => Ok(done),
            Some(None) => self.detail(TYPE, "cannot modify read-only memory"),
            None => self.raise(TYPE),
        }
    }

    pub(super) fn typed_write(&self, info: &Info, nth: usize, v: &Value) -> Res<()> {
        let word = self.element_in(info.kind, info.lenient(), v, ORDER)?;
        let size = info.size();
        let stored = self.buffer_write(&info.buffer, info.offset + nth * size, &word[..size])?;
        if stored || info.lenient() { Ok(()) } else { self.raise(abi::BOUNDS) }
    }

    pub(super) fn typed_values(&self, info: &Info) -> Res<Vec<Value>> {
        let (size, count) = (info.size(), self.typed_count(info));
        let bytes = self.with_frozen(&info.buffer, |b| b.get(info.offset..info.offset + count * size).map(<[u8]>::to_vec));
        let Some(bytes) = bytes.flatten() else { return Ok(Vec::new()) };
        let mut out = Vec::new();
        library::reserve(self, &mut out, count)?;
        for c in bytes.chunks_exact(size) { out.push(self.element_out(info.kind, c, ORDER)?); }
        Ok(out)
    }

    pub(super) fn typed_items(&self, v: &Value) -> Option<Res<Value>> {
        let info = self.typed_info(v)?;
        Some(self.typed_values(&info).and_then(|items| self.new_list(abi::LIST, items)))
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

    /// Change a changeable buffer's bytes. The closure answers None when it could not allocate.
    pub(super) fn edit_bytes<T>(&self, buffer: &Value, f: impl FnOnce(&mut Vec<u8>) -> Option<T>) -> Res<T> {
        let out = buffer.payload().and_then(|p| match &mut p.try_borrow_mut().ok()?.kind {
            Kind::Dynamic(Object::Bytes(b)) => Some(f(b)),
            Kind::Dynamic(Object::Frozen(_)) => None,
            _ => None,
        });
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
