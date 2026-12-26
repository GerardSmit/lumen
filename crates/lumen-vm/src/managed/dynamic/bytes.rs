//! Immutable bytes: a value that hashes, compares, concatenates, repeats,
//! slices, indexes, searches and iterates by its contents.
use super::*;
use core::cmp::Ordering;
use lumen_common::fasthash::{fnv1a64, FNV1A64_OFFSET};

const ADD: u32 = 0;
const MUL: u32 = 2;

impl Context {
    pub(super) fn with_frozen<T>(&self, v: &Value, f: impl FnOnce(&[u8]) -> T) -> Option<T> {
        let payload = v.payload()?;
        let guard = payload.try_borrow().ok()?;
        match &guard.kind {
            Kind::Dynamic(Object::Frozen(b)) => Some(f(b)),
            Kind::Dynamic(Object::Bytes(b)) => Some(f(b)),
            _ => None,
        }
    }

    pub(super) fn new_frozen(&self, bytes: Vec<u8>) -> Res<Value> { self.object(Object::Frozen(bytes)) }

    /// Whether the value is a byte string, and whether it can change.
    pub(super) fn bytes_mutable(&self, v: &Value) -> Option<bool> {
        let guard = v.payload()?.try_borrow().ok()?;
        match &guard.kind {
            Kind::Dynamic(Object::Frozen(_)) => Some(false),
            Kind::Dynamic(Object::Bytes(_)) => Some(true),
            _ => None,
        }
    }

    /// New bytes of the same kind (changeable or not) as `like`.
    pub(super) fn new_like(&self, like: &Value, bytes: Vec<u8>) -> Res<Value> {
        if self.bytes_mutable(like) == Some(true) { self.object(Object::Bytes(bytes.into())) } else { self.new_frozen(bytes) }
    }

    /// `on[key] = value` for changeable bytes. None when `on` is not such bytes.
    pub(super) fn bytes_assign(&self, on: &Value, key: &Value, value: &Value) -> Option<Res<()>> {
        if self.bytes_mutable(on) != Some(true) { return None; }
        let Some(i) = key.as_index() else { return Some(self.raise(TYPE)) };
        let Some(n) = value.as_index() else { return Some(self.raise(TYPE)) };
        let Ok(byte) = u8::try_from(n) else { return Some(self.detail(abi::DOMAIN, "byte must be in range(0, 256)")) };
        let done = on.payload().and_then(|p| match &mut p.try_borrow_mut().ok()?.kind {
            Kind::Dynamic(Object::Bytes(b)) => {
                let at = if i < 0 { i + b.len() as i64 } else { i };
                usize::try_from(at).ok().and_then(|at| b.get_mut(at)).map(|slot| *slot = byte)
            }
            _ => None,
        });
        Some(if done.is_some() { Ok(()) } else { self.raise(abi::BOUNDS) })
    }

    pub(super) fn frozen_len(&self, v: &Value) -> Option<usize> { self.with_frozen(v, <[u8]>::len) }

    pub(super) fn frozen_byte(&self, v: &Value, at: usize) -> Option<Value> {
        self.with_frozen(v, |b| b.get(at).map(|&x| Value::int(i64::from(x)))).flatten()
    }

    pub(super) fn frozen_hash(&self, v: &Value) -> Option<u64> {
        self.with_frozen(v, |b| fnv1a64(FNV1A64_OFFSET ^ 0x6279, b))
    }

    /// Order of two bytes values. The outer None means one is not bytes.
    pub(super) fn frozen_cmp(&self, a: &Value, b: &Value) -> Option<Ordering> {
        let x = self.with_frozen(a, <[u8]>::to_vec)?;
        self.with_frozen(b, |y| x.as_slice().cmp(y))
    }

    pub(super) fn frozen_items(&self, v: &Value) -> Option<Res<Value>> {
        let items: Vec<u8> = self.with_frozen(v, <[u8]>::to_vec)?;
        let mut values = Vec::new();
        if let Err(status) = self.try_storage(|| values.try_reserve_exact(items.len()).ok()) { return Some(Err(status)); }
        values.extend(items.iter().map(|&b| Value::int(i64::from(b))));
        Some(self.new_list(abi::TUPLE, values))
    }

    pub(super) fn frozen_contains(&self, on: &Value, key: &Value) -> Option<Res<bool>> {
        let haystack = self.with_frozen(on, <[u8]>::to_vec)?;
        if let Some(n) = key.as_index() {
            return Some(Ok(u8::try_from(n).is_ok_and(|b| haystack.contains(&b))));
        }
        let Some(needle) = self.with_frozen(key, <[u8]>::to_vec) else { return Some(self.raise(TYPE)) };
        Some(Ok(needle.is_empty() || haystack.windows(needle.len()).any(|w| w == needle.as_slice())))
    }

    /// Concatenation and repetition of bytes. None when neither operand is bytes.
    pub(super) fn frozen_binary(&self, op: u32, a: &Value, b: &Value) -> Res<Option<Value>> {
        if a.tag() != abi::REF && b.tag() != abi::REF { return Ok(None); }
        match op {
            ADD => {
                let (Some(x), Some(y)) = (self.with_frozen(a, <[u8]>::to_vec), self.with_frozen(b, <[u8]>::to_vec)) else {
                    return Ok(None);
                };
                let mut out = Vec::new();
                self.try_storage(|| out.try_reserve_exact(x.len() + y.len()).ok())?;
                out.extend_from_slice(&x);
                out.extend_from_slice(&y);
                self.new_like(a, out).map(Some)
            }
            MUL => {
                let (bytes, count) = match (self.with_frozen(a, <[u8]>::to_vec), self.with_frozen(b, <[u8]>::to_vec)) {
                    (Some(x), None) => (x, b),
                    (None, Some(y)) => (y, a),
                    _ => return Ok(None),
                };
                let Some(times) = count.as_index().and_then(|n| usize::try_from(n).ok()) else { return self.raise(TYPE) };
                let total = bytes.len().saturating_mul(times);
                if total > self.text_budget() { return self.exhausted(); }
                let mut out = Vec::new();
                self.try_storage(|| out.try_reserve_exact(total).ok())?;
                for _ in 0..times { out.extend_from_slice(&bytes); }
                self.new_like(if self.bytes_mutable(a).is_some() { a } else { b }, out).map(Some)
            }
            _ => Ok(None),
        }
    }
}

impl Context {
    /// The literal spelling `b'...'`, with the quote the text needs and `\xNN` for unprintable bytes;
    /// `bytearray(b'...')` for changeable bytes.
    pub(super) fn spell_bytes(&self, b: &[u8]) -> alloc::string::String {
        use alloc::string::String;
        let quote = if b.contains(&b'\'') && !b.contains(&b'"') { b'"' } else { b'\'' };
        let mut out = String::new();
        out.push('b');
        out.push(quote as char);
        for &c in b {
            match c {
                b'\\' => out.push_str("\\\\"),
                b'\t' => out.push_str("\\t"),
                b'\n' => out.push_str("\\n"),
                b'\r' => out.push_str("\\r"),
                c if c == quote => {
                    out.push('\\');
                    out.push(c as char);
                }
                0x20..=0x7e => out.push(c as char),
                c => out.push_str(&alloc::format!("\\x{c:02x}")),
            }
        }
        out.push(quote as char);
        out
    }
}
