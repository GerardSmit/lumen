//! Memory references: a byte position inside a backing store, read and written as numbers of
//! any element kind. The backing is a byte buffer, or a list of numbers of one known element
//! kind, whose elements are composed from and split into bytes on demand.
use super::*;
use super::typed::ORDER;
use core::cmp::Ordering;
use lumen_common::buffer::{load_f64, load_int, store_f64, store_int_wrapping, ElemKind};

const ADD: u32 = 0;
const SUB: u32 = 1;

/// A position in memory. `len` counts elements of `kind` from the position; `usize::MAX` has no bound.
pub(super) struct Memory {
    backing: Value,
    offset: i64,
    kind: ElemKind,
    len: usize,
    stored: Option<ElemKind>,
}

impl Memory {
    pub(super) fn edges(&self) -> impl Iterator<Item = &Value> {
        core::iter::once(&self.backing)
    }
}

/// A copy of a memory reference, to use without holding its payload.
#[derive(Clone)]
pub(super) struct Mem {
    pub backing: Value,
    pub offset: i64,
    pub kind: ElemKind,
    pub len: usize,
    /// The element kind of a backing that is a list.
    pub stored: Option<ElemKind>,
}

impl Mem {
    pub(super) fn bounded(&self) -> bool { self.len != usize::MAX }
}

impl Context {
    pub(super) fn memory_info(&self, v: &Value) -> Option<Mem> {
        let guard = v.payload()?.try_borrow().ok()?;
        match &guard.kind {
            Kind::Dynamic(Object::Memory(m)) => Some(Mem {
                backing: m.backing.clone(), offset: m.offset, kind: m.kind, len: m.len, stored: m.stored,
            }),
            _ => None,
        }
    }

    /// A reference to memory from a memory reference, a typed view or a buffer.
    pub(super) fn memory_of(&self, v: &Value) -> Option<Mem> {
        if let Some(m) = self.memory_info(v) { return Some(m); }
        if let Some(info) = self.typed_info(v) {
            let len = self.typed_count(&info);
            return Some(Mem { backing: info.buffer, offset: info.offset as i64, kind: info.kind, len, stored: None });
        }
        let total = self.with_frozen(v, <[u8]>::len)?;
        Some(Mem { backing: v.clone(), offset: 0, kind: ElemKind::U8, len: total, stored: None })
    }

    pub(super) fn memory_make(&self, m: Mem) -> Res<Value> {
        let state = Memory { backing: m.backing, offset: m.offset, kind: m.kind, len: m.len, stored: m.stored };
        self.object(Object::Memory(self.boxed(state)?))
    }

    fn place_in(&self, m: &Mem, at: i64, size: usize) -> Res<usize> {
        match m.offset.checked_add(at).and_then(|p| usize::try_from(p).ok()) {
            Some(p) if p.checked_add(size).is_some() => Ok(p),
            _ => self.raise(abi::BOUNDS),
        }
    }

    /// The value of an element of the CIL stack representation: small integers are 32 bit, floats
    /// keep their width.
    fn memory_value(&self, kind: ElemKind, bytes: &[u8]) -> Value {
        if kind == ElemKind::F32 { return Value::plain(Word::float32(load_f64(kind, bytes, ORDER) as f32)); }
        if kind.is_float() { return Value::num(load_f64(kind, bytes, ORDER)); }
        let n = load_int(kind, bytes, ORDER);
        if kind.size() <= 4 { Value::plain(Word::int32(n as i32)) } else { Value::int(n as i64) }
    }

    fn memory_bytes(&self, kind: ElemKind, v: &Value) -> Res<[u8; 8]> {
        let mut out = [0u8; 8];
        if let Some(n) = v.as_bool().map(i64::from).or_else(|| v.as_index()) {
            if kind.is_float() { store_f64(kind, n as f64, &mut out, ORDER); } else { store_int_wrapping(kind, i128::from(n), &mut out, ORDER); }
        } else {
            store_f64(kind, self.to_num(v)?, &mut out, ORDER);
        }
        Ok(out)
    }

    fn list_item(&self, m: &Mem, index: usize) -> Res<Value> {
        let item = self.get(&m.backing, &Value::int(index as i64))?;
        if item.is_nil() { return self.raise(abi::BOUNDS); }
        Ok(item)
    }

    pub(super) fn memory_read_bytes(&self, m: &Mem, at: i64, count: usize) -> Res<Vec<u8>> {
        let from = self.place_in(m, at, count)?;
        let mut out = Vec::new();
        library::reserve(self, &mut out, count)?;
        if count == 0 { return Ok(out); }
        let Some(stored) = m.stored else {
            let piece = self.with_frozen(&m.backing, |b| b.get(from..from + count).map(<[u8]>::to_vec)).flatten();
            return match piece {
                Some(piece) => Ok(piece),
                None => self.raise(abi::BOUNDS),
            };
        };
        let size = stored.size();
        let (first, last) = (from / size, (from + count - 1) / size);
        let mut raw = Vec::new();
        library::reserve(self, &mut raw, (last - first + 1) * size)?;
        for i in first..=last {
            let word = self.memory_bytes(stored, &self.list_item(m, i)?)?;
            raw.extend_from_slice(&word[..size]);
        }
        let skip = from - first * size;
        out.extend_from_slice(&raw[skip..skip + count]);
        Ok(out)
    }

    pub(super) fn memory_write_bytes(&self, m: &Mem, at: i64, data: &[u8]) -> Res<()> {
        let from = self.place_in(m, at, data.len())?;
        if data.is_empty() { return Ok(()); }
        let Some(stored) = m.stored else {
            return if self.buffer_write(&m.backing, from, data)? { Ok(()) } else { self.raise(abi::BOUNDS) };
        };
        let size = stored.size();
        let (first, last) = (from / size, (from + data.len() - 1) / size);
        if last >= self.length(&m.backing)? { return self.raise(abi::BOUNDS); }
        for i in first..=last {
            let start = i * size;
            let mut word = [0u8; 8];
            if start < from || start + size > from + data.len() {
                word = self.memory_bytes(stored, &self.list_item(m, i)?)?;
            }
            for k in 0..size {
                let p = start + k;
                if p >= from && p < from + data.len() { word[k] = data[p - from]; }
            }
            let v = self.memory_value(stored, &word[..size]);
            self.set(&m.backing, Value::int(i as i64), v)?;
        }
        Ok(())
    }

    pub(super) fn memory_load(&self, m: &Mem, at: i64, kind: ElemKind) -> Res<Value> {
        let size = kind.size();
        if m.stored == Some(kind) {
            let pos = self.place_in(m, at, size)?;
            if pos % size == 0 { return self.list_item(m, pos / size); }
        }
        let bytes = self.memory_read_bytes(m, at, size)?;
        Ok(self.memory_value(kind, &bytes))
    }

    pub(super) fn memory_store(&self, m: &Mem, at: i64, kind: ElemKind, v: &Value) -> Res<()> {
        let size = kind.size();
        if m.stored == Some(kind) {
            let pos = self.place_in(m, at, size)?;
            if pos % size == 0 {
                if pos / size >= self.length(&m.backing)? { return self.raise(abi::BOUNDS); }
                return self.set(&m.backing, Value::int((pos / size) as i64), v.clone());
            }
        }
        let word = self.memory_bytes(kind, v)?;
        self.memory_write_bytes(m, at, &word[..size])
    }

    /// Element `index` of the view.
    pub(super) fn memory_index(&self, m: &Mem, index: i64) -> Res<Value> {
        match usize::try_from(index) {
            Ok(i) if i < m.len => self.memory_load(m, i as i64 * m.kind.size() as i64, m.kind),
            _ => self.raise(abi::BOUNDS),
        }
    }

    pub(super) fn memory_set_index(&self, m: &Mem, index: i64, v: &Value) -> Res<()> {
        match usize::try_from(index) {
            Ok(i) if i < m.len => self.memory_store(m, i as i64 * m.kind.size() as i64, m.kind, v),
            _ => self.raise(abi::BOUNDS),
        }
    }

    pub(super) fn memory_length(&self, v: &Value) -> Option<Res<usize>> {
        let m = self.memory_info(v)?;
        Some(if m.bounded() { Ok(m.len) } else { self.detail(TYPE, "the length of a pointer is not known") })
    }

    pub(super) fn memory_cell_read(&self, cell: &Value) -> Option<Res<Value>> {
        let m = self.memory_info(cell)?;
        Some(self.memory_load(&m, 0, m.kind))
    }

    pub(super) fn memory_cell_write(&self, cell: &Value, v: &Value) -> Option<Res<()>> {
        let m = self.memory_info(cell)?;
        Some(self.memory_store(&m, 0, m.kind, v))
    }

    /// Pointer arithmetic in bytes. None when neither operand is a memory reference.
    pub(super) fn memory_binary(&self, op: u32, a: &Value, b: &Value) -> Res<Option<Value>> {
        if op != ADD && op != SUB { return Ok(None); }
        let (x, y) = (self.memory_info(a), self.memory_info(b));
        match (x, y) {
            (Some(mut m), None) => {
                let Some(n) = b.as_index() else { return Ok(None) };
                m.offset = if op == ADD { m.offset.wrapping_add(n) } else { m.offset.wrapping_sub(n) };
                self.memory_make(m).map(Some)
            }
            (None, Some(mut m)) if op == ADD => {
                let Some(n) = a.as_index() else { return Ok(None) };
                m.offset = m.offset.wrapping_add(n);
                self.memory_make(m).map(Some)
            }
            (Some(p), Some(q)) if op == SUB => {
                if !p.backing.same(&q.backing) { return self.detail(TYPE, "pointers into different memory cannot be subtracted"); }
                Ok(Some(Value::int(p.offset.wrapping_sub(q.offset))))
            }
            _ => Ok(None),
        }
    }

    /// Order of two memory references: by backing, then by position. None unless both are.
    pub(super) fn memory_cmp(&self, a: &Value, b: &Value) -> Option<Ordering> {
        let (x, y) = (self.memory_info(a)?, self.memory_info(b)?);
        let (px, py) = (x.backing.word().bits, y.backing.word().bits);
        Some(px.cmp(&py).then(x.offset.cmp(&y.offset)))
    }
}
