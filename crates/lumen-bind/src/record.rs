//! Records (plain objects / dicts) and zero-copy typed views of byte buffers.
//!
//! Embedders that bind C-style APIs pass small structs (a `Vec3`, a transform) and bulk arrays of
//! them (vertex data, transform batches). [`RecordHost`] lets a declaration read a struct from a
//! script record field by field, without building an intermediate tree, and return one as a
//! record; [`View`] / [`ViewMut`] borrow a byte buffer as `&[T]` / `&mut [T]` of a [`Pod`] type
//! (a `Float32Array` as `&[f32]`, an `ArrayBuffer` as `&[MyStruct]`) without copying.
//!
//! JS reads camelCase properties and returns ordinary objects. Python reads
//! snake_case dict items or attributes and returns ordinary dictionaries.

use alloc::borrow::Cow;
use alloc::{format, string::ToString, vec::Vec};
#[cfg(test)]
use alloc::vec;

use crate::convert::FromArg;
use crate::desc::Slot;
use crate::host::Host;
use crate::types::RecordDesc;
use lumen_common::native::NativeError;

/// What a script value is, for declarations that accept several shapes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// `undefined` / `null` / `None`.
    None,
    Bool,
    Number,
    BigInt,
    Str,
    /// A byte buffer the host can lend as `&[u8]` (typed arrays, `ArrayBuffer`, `bytes`).
    Bytes,
    /// A sequence (`Array`, `list`, `tuple`).
    List,
    /// A record: a plain object / `dict`.
    Record,
    /// Anything else (functions, symbols, class instances the host does not read as records).
    Other,
}

/// A record field name in both spellings; each host uses its own convention.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Field {
    /// Python (`base_color`).
    pub snake: &'static str,
    /// JS (`baseColor`).
    pub camel: &'static str,
}

impl Field {
    pub const fn new(snake: &'static str, camel: &'static str) -> Field {
        Field { snake, camel }
    }

    /// Can each field have its own slot under the host's spelling? On a collision
    /// or scratch allocation failure the host must use ordinary insertion.
    pub fn distinct_names(fields: &[Self], spell: impl Fn(Self) -> &'static str) -> bool {
        // All layouts probed by the floating-point record macros fit on the stack.
        let mut inline = [""; 8];
        let mut extra = Vec::new();
        let names = match inline.get_mut(..fields.len()) {
            Some(names) => names,
            None => {
                if extra.try_reserve_exact(fields.len()).is_err() { return false; }
                extra.resize(fields.len(), "");
                extra.as_mut_slice()
            }
        };
        for (name, &field) in names.iter_mut().zip(fields) { *name = spell(field); }
        names.sort_unstable();
        !names.windows(2).any(|w| w[0] == w[1])
    }
}

/// Hosts that read and build records.
pub trait RecordHost: Host {
    /// Classifies `v` without running script code.
    fn kind(cx: &Self::Cx<'_>, v: &Self::Value) -> Kind;
    /// Field `name` of record `v`; `None` when absent (JS: `undefined`).
    fn field(cx: &Self::Cx<'_>, v: &Self::Value, name: Field, at: Slot) -> Result<Option<Self::Value>, Self::Error>;
    /// A new record with `names[i]` = `values[i]`.
    fn record(ctx: &mut Self::Ctx, names: &[Field], values: &[Self::Value]) -> Result<Self::Value, Self::Error>;
    /// Try a floating-point record in declaration order. Only succeed when each field
    /// is equivalent to an ordinary field read followed by `Host::to_f64`, or a proven
    /// absent field has a caller-supplied default. Without defaults require every field.
    /// Never run user code or retain a borrow. On a miss the caller restarts field-by-field, including
    /// any defaults, getters and conversions. The static field list identifies the layout,
    /// independently of the function which accepts it or the optional `types` feature.
    #[inline]
    fn try_read_floats<const N: usize>(
        _cx: &Self::Cx<'_>,
        _v: &Self::Value,
        _names: &'static [Field],
        _defaults: Option<[f64; N]>,
    ) -> Option<[f64; N]> {
        None
    }

    /// Build the same record as `record` with `Host::from_f64` fields, when the host can
    /// do so without boxing them individually. Hosts with nominal record types can decline
    /// and keep using `record_of`. A miss must have no observable effects.
    #[inline]
    fn try_write_floats<const N: usize>(
        _ctx: &mut Self::Ctx,
        _names: &'static [Field],
        _values: [f64; N],
    ) -> Option<Self::Value> {
        None
    }
    /// A floating-point result for hosts whose record construction can fail.
    /// Only `Ok(None)` permits the caller to restart with `record_of`. It must
    /// leave no observable effects. Return `Err` for terminal failures, including
    /// a failed managed allocation. The default preserves existing hosts' hooks.
    #[inline]
    fn try_write_floats_checked<const N: usize>(
        ctx: &mut Self::Ctx,
        names: &'static [Field],
        values: [f64; N],
    ) -> Result<Option<Self::Value>, Self::Error> {
        Ok(Self::try_write_floats(ctx, names, values))
    }
    /// Field `i` of `desc` (a `#[record]`) of record `v`; the default reads it by name.
    fn field_at(
        cx: &Self::Cx<'_>,
        v: &Self::Value,
        desc: &'static RecordDesc,
        i: usize,
        at: Slot,
    ) -> Result<Option<Self::Value>, Self::Error> {
        Self::field(cx, v, desc.fields[i].name, at)
    }
    /// A new record of `desc` (a `#[record]`) holding `values` in field order; the default
    /// builds it with [`RecordHost::record`].
    fn record_of(
        ctx: &mut Self::Ctx,
        desc: &'static RecordDesc,
        values: &[Self::Value],
    ) -> Result<Self::Value, Self::Error> {
        let names: Vec<Field> = desc.fields.iter().map(|f| f.name).collect();
        Self::record(ctx, &names, values)
    }
    /// A type error about the argument at `at`, worded like the host's own argument errors.
    fn arg_error(cx: &Self::Cx<'_>, at: Slot, what: &str) -> Self::Error {
        let message = match at.index() {
            Some(i) => format!("argument {}: {what}", i + 1),
            None => what.to_string(),
        };
        Self::with_ctx(cx, |ctx| Self::error(ctx, NativeError::type_error(message)))
    }
}

/// Plain data: every bit pattern of `size_of::<Self>()` bytes is a valid value, and the type has
/// no padding the host could observe.
///
/// # Safety
/// The type must be `Copy`, contain no references or pointers, and be valid for every bit
/// pattern (`#[repr(C)]` structs of such fields with no padding bytes qualify).
pub unsafe trait Pod: Copy + 'static {}

macro_rules! pod {
    ($($t:ty),*) => {$(
        // SAFETY: primitive numbers are valid for every bit pattern.
        unsafe impl Pod for $t {}
    )*};
}
pod!(u8, i8, u16, i16, u32, i32, u64, i64, f32, f64);

/// A read-only `[T]` view of a byte-buffer argument: borrowed in place when the buffer's address
/// suits `T`, copied once when it does not. The buffer's length must be a multiple of
/// `size_of::<T>()`.
pub struct View<'a, T: Pod>(Cow<'a, [T]>);

impl<T: Pod> core::ops::Deref for View<'_, T> {
    type Target = [T];
    fn deref(&self) -> &[T] {
        &self.0
    }
}

impl<T: Pod> View<'_, T> {
    /// Whether the view borrows the script's buffer (no copy was made).
    pub fn is_borrowed(&self) -> bool {
        matches!(self.0, Cow::Borrowed(_))
    }
}

/// `bytes` as `[T]`: borrowed when aligned, else copied. `None` when the length does not fit.
pub fn cast_slice<T: Pod>(bytes: &[u8]) -> Option<Cow<'_, [T]>> {
    let size = core::mem::size_of::<T>();
    if size == 0 || !bytes.len().is_multiple_of(size) {
        return None;
    }
    let n = bytes.len() / size;
    if (bytes.as_ptr() as usize).is_multiple_of(core::mem::align_of::<T>()) {
        // SAFETY: aligned, `n * size` bytes in bounds, and `T: Pod` is valid for any bits.
        return Some(Cow::Borrowed(unsafe { core::slice::from_raw_parts(bytes.as_ptr().cast::<T>(), n) }));
    }
    let owned = (0..n)
        // SAFETY: in bounds; `read_unaligned` allows any address; `T: Pod`.
        .map(|i| unsafe { bytes.as_ptr().add(i * size).cast::<T>().read_unaligned() })
        .collect();
    Some(Cow::Owned(owned))
}

/// `bytes` as `&mut [T]` in place. `None` when the length or the address does not fit `T`.
pub fn cast_slice_mut<T: Pod>(bytes: &mut [u8]) -> Option<&mut [T]> {
    let size = core::mem::size_of::<T>();
    if size == 0 || !bytes.len().is_multiple_of(size) || !(bytes.as_ptr() as usize).is_multiple_of(core::mem::align_of::<T>()) {
        return None;
    }
    // SAFETY: aligned, in bounds, exclusively borrowed, and `T: Pod` accepts any bits written.
    Some(unsafe { core::slice::from_raw_parts_mut(bytes.as_mut_ptr().cast::<T>(), bytes.len() / size) })
}

fn size_error<H: RecordHost, T>(cx: &H::Cx<'_>, at: Slot, len: usize) -> H::Error {
    H::arg_error(
        cx,
        at,
        &format!(
            "must be a buffer of {}-byte elements ({} is {len} bytes)",
            core::mem::size_of::<T>(),
            core::any::type_name::<T>().rsplit("::").next().unwrap_or("T")
        ),
    )
}

impl<'a, H: RecordHost, T: Pod> FromArg<'a, H> for View<'a, T> {
    fn from_arg(cx: &'a H::Cx<'_>, v: &'a H::Value, at: Slot) -> Result<Self, H::Error> {
        let bytes = H::to_bytes(cx, v, at)?;
        cast_slice(bytes).map(View).ok_or_else(|| size_error::<H, T>(cx, at, bytes.len()))
    }

    fn reserve(cx: &'a H::Cx<'_>, v: &'a H::Value, at: Slot) -> Result<(), H::Error> {
        H::reserve_bytes(cx, v, at)
    }
}

/// A writable `[T]` view of a byte-buffer argument, always in place: writes are visible to the
/// script after the call. The buffer must be aligned for `T` and a whole number of elements.
pub struct ViewMut<'a, T: Pod>(&'a mut [T]);

impl<T: Pod> core::ops::Deref for ViewMut<'_, T> {
    type Target = [T];
    fn deref(&self) -> &[T] {
        self.0
    }
}

impl<T: Pod> core::ops::DerefMut for ViewMut<'_, T> {
    fn deref_mut(&mut self) -> &mut [T] {
        self.0
    }
}

impl<'a, H: RecordHost, T: Pod> FromArg<'a, H> for ViewMut<'a, T> {
    fn from_arg(cx: &'a H::Cx<'_>, v: &'a H::Value, at: Slot) -> Result<Self, H::Error> {
        let bytes = H::to_bytes_mut(cx, v, at)?;
        let len = bytes.len();
        cast_slice_mut(bytes).map(ViewMut).ok_or_else(|| size_error::<H, T>(cx, at, len))
    }

    fn reserve(cx: &'a H::Cx<'_>, v: &'a H::Value, at: Slot) -> Result<(), H::Error> {
        H::reserve_bytes(cx, v, at)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_results_check_spelling_beyond_inline_width() {
        let fields = ["a", "b", "c", "d", "e", "f", "g", "h", "i"].map(|name| Field::new(name, name));
        assert!(Field::distinct_names(&fields, |f| f.camel));
        let mut aliases = fields;
        aliases[8] = Field::new("other", "a");
        assert!(Field::distinct_names(&aliases, |f| f.snake));
        assert!(!Field::distinct_names(&aliases, |f| f.camel));
    }

    #[test]
    fn aligned_bytes_are_borrowed_and_misaligned_ones_copied() {
        let words: Vec<u32> = vec![1, 2, 3, 0x0403_0201];
        // SAFETY: four `u32`s are 16 initialised bytes.
        let bytes = unsafe { core::slice::from_raw_parts(words.as_ptr().cast::<u8>(), 16) };
        let view = cast_slice::<f32>(bytes).unwrap();
        assert!(matches!(view, Cow::Borrowed(_)));
        assert_eq!(view.len(), 4);
        assert_eq!(view[0].to_bits(), 1);
        let odd = cast_slice::<u16>(&bytes[1..13]).unwrap();
        assert!(matches!(odd, Cow::Owned(_)), "address 1 is not u16-aligned");
        assert_eq!(odd[0], u16::from_le_bytes([bytes[1], bytes[2]]));
        assert!(cast_slice::<u32>(&bytes[..6]).is_none(), "6 bytes are not whole u32s");
    }

    #[test]
    fn mutable_views_write_in_place_or_refuse() {
        let mut words = [0u64; 2];
        // SAFETY: two `u64`s are 16 bytes, exclusively borrowed here.
        let bytes = unsafe { core::slice::from_raw_parts_mut(words.as_mut_ptr().cast::<u8>(), 16) };
        cast_slice_mut::<f32>(bytes).unwrap()[1] = 1.0;
        assert!(cast_slice_mut::<f32>(&mut bytes[1..9]).is_none(), "misaligned");
        assert!(cast_slice_mut::<f64>(&mut bytes[..12]).is_none(), "not whole f64s");
        assert_eq!(words[0] >> 32, u64::from(1f32.to_bits()));
    }
}
