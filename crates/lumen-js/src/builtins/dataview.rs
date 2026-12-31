//! `DataView`.

use super::declared::{ToBigInt, ToIndex};
use super::*;
use crate::embed_convert::{ArgCx, JsHost};
use lumen_bind::{FromArg, Slot, This};
use lumen_common::buffer::{self, ByteOrder, ElemKind, StoreSlot, span_len};
use std::ops::Range;

/// The view a method is called on.
#[derive(Clone, Copy)]
pub(super) struct Viewed {
    buffer: usize,
    offset: usize,
    /// `None` when its length follows that of the buffer.
    len: Option<usize>,
}

impl Viewed {
    /// Its buffer and its byte length now, or a TypeError when the buffer is detached or (over a resizable
    /// buffer) the view is out of bounds.
    #[inline]
    fn within<'i>(&self, i: &'i Interp) -> Result<(&'i StoreSlot, usize), Value> {
        let found = i.array_buffers.get(&self.buffer).and_then(|b| Some((b, span_len(b.len(), self.offset, 1, self.len.unwrap_or(0), self.len.is_none())?)));
        found.ok_or_else(|| i.make_error("TypeError", "DataView's buffer is detached or out of bounds"))
    }

    /// What `own`, or `shared` in an engine with shared buffers, makes of the element at `at`, found after the arguments converted, which may have detached or
    /// resized the buffer.
    #[inline]
    fn element<T>(
        &self, i: &Interp, at: usize, elem: ElemKind, own: impl FnOnce(&StoreSlot, Range<usize>) -> Option<T>,
        shared: impl FnOnce(Range<usize>) -> Option<Option<T>>,
    ) -> Result<T, Value> {
        let (bytes, len) = self.within(i)?;
        if at.checked_add(elem.size()).is_none_or(|end| end > len) {
            return Err(i.make_error("RangeError", "Offset is outside the bounds of the DataView"));
        }
        let start = self.offset + at;
        let span = start..start + elem.size();
        let done = if i.shared_buffers.is_empty() { own(bytes, span) } else { shared(span).flatten() };
        done.ok_or_else(|| i.make_error("TypeError", "detached buffer"))
    }

    #[inline]
    fn read<T>(&self, i: &Interp, at: usize, elem: ElemKind, load: impl Fn(&[u8]) -> T) -> Result<T, Value> {
        let shared = |span| i.with_buffer_bytes(self.buffer, |b| b.get::<Range<usize>>(span).map(&load));
        self.element(i, at, elem, |b, span| b.bytes().get(span).map(&load), shared)
    }

    #[inline]
    fn write(&self, i: &Interp, at: usize, elem: ElemKind, store: impl Fn(&mut [u8])) -> Result<(), Value> {
        let shared = |span| i.with_buffer_bytes_mut(self.buffer, |b| b.get_mut::<Range<usize>>(span).map(&store));
        self.element(i, at, elem, |b, span| b.bytes_mut().get_mut(span).map(&store), shared)
    }
}

impl<'a> FromArg<'a, JsHost> for Viewed {
    #[inline(always)]
    fn from_arg(cx: &'a ArgCx<'_>, v: &'a Value, _: Slot) -> Result<Self, Value> {
        let i = cx.interp();
        let found = map_ptr(v).and_then(|p| i.data_views.get(&p));
        let &(buffer, offset, len, tracks) = found.ok_or_else(|| i.make_error("TypeError", "receiver is not a DataView"))?;
        Ok(Viewed { buffer, offset, len: (!tracks).then_some(len) })
    }
}

/// A view that can be written, which is known before any argument converts.
pub(super) struct Writable(Viewed);

impl<'a> FromArg<'a, JsHost> for Writable {
    #[inline(always)]
    fn from_arg(cx: &'a ArgCx<'_>, v: &'a Value, at: Slot) -> Result<Self, Value> {
        let view = Viewed::from_arg(cx, v, at)?;
        if cx.interp().buffer_immutable(view.buffer) {
            return Err(cx.interp().make_error("TypeError", "Cannot write to an immutable ArrayBuffer"));
        }
        Ok(Writable(view))
    }
}

macro_rules! views {
    ($($elem:ident: $get:ident $get_name:literal, $set:ident $set_name:literal;)*
     ; $($big:ident: $big_get:ident $big_get_name:literal, $big_set:ident $big_set_name:literal;)*) => {
        #[lumen_bind::module(name = "DataView")]
        mod prototype {
            use super::*;

            #[op(name = "buffer", leaf, pure, hint(js(getter)))]
            pub fn buffer_of(i: &mut Interp, _view: This<Viewed>, this: This<Value>) -> Result<Value, Value> {
                ab(i.get_member(&this, "\u{0}dv_buffer"))
            }

            #[op(name = "byteLength", leaf, pure, hint(js(getter)))]
            pub fn byte_length(i: &mut Interp, view: This<Viewed>) -> Result<f64, Value> {
                Ok(view.within(i)?.1 as f64)
            }

            #[op(name = "byteOffset", leaf, pure, hint(js(getter)))]
            pub fn byte_offset(i: &mut Interp, view: This<Viewed>) -> Result<f64, Value> {
                view.within(i)?;
                Ok(view.offset as f64)
            }

            $(
                #[op(name = $get_name, coerce, leaf, pure, hint(js(builtin)))]
                pub fn $get(i: &mut Interp, view: This<Viewed>, at: ToIndex, #[default(false)] little: bool) -> Result<f64, Value> {
                    view.read(i, at.0, ElemKind::$elem, |b| buffer::load_f64(ElemKind::$elem, b, ByteOrder::little_if(little)))
                }

                #[op(name = $set_name, coerce, leaf, atomic, hint(js(builtin)))]
                pub fn $set(i: &mut Interp, view: This<Writable>, at: ToIndex, value: f64, #[default(false)] little: bool) -> Result<(), Value> {
                    view.0.0.write(i, at.0, ElemKind::$elem, |b| buffer::store_f64(ElemKind::$elem, value, b, ByteOrder::little_if(little)))
                }
            )*

            $(
                #[op(name = $big_get_name, coerce, leaf, pure, hint(js(builtin)))]
                pub fn $big_get(i: &mut Interp, view: This<Viewed>, at: ToIndex, #[default(false)] little: bool) -> Result<Value, Value> {
                    let n = view.read(i, at.0, ElemKind::$big, |b| buffer::load_int(ElemKind::$big, b, ByteOrder::little_if(little)))?;
                    Ok(Value::BigInt(crate::bigint::JsBigInt::from_i128(n)))
                }

                #[op(name = $big_set_name, coerce, leaf, atomic, hint(js(builtin)))]
                pub fn $big_set(i: &mut Interp, view: This<Writable>, at: ToIndex, value: ToBigInt, #[default(false)] little: bool) -> Result<(), Value> {
                    let n = value.0.to_i128_wrapping();
                    view.0.0.write(i, at.0, ElemKind::$big, |b| buffer::store_int_wrapping(ElemKind::$big, n, b, ByteOrder::little_if(little)))
                }
            )*
        }
    };
}
views! {
    I8: get_i8 "getInt8", set_i8 "setInt8";
    U8: get_u8 "getUint8", set_u8 "setUint8";
    I16: get_i16 "getInt16", set_i16 "setInt16";
    U16: get_u16 "getUint16", set_u16 "setUint16";
    I32: get_i32 "getInt32", set_i32 "setInt32";
    U32: get_u32 "getUint32", set_u32 "setUint32";
    F32: get_f32 "getFloat32", set_f32 "setFloat32";
    F64: get_f64 "getFloat64", set_f64 "setFloat64";
    F16: get_f16 "getFloat16", set_f16 "setFloat16";
    ;
    I64: get_i64 "getBigInt64", set_i64 "setBigInt64";
    U64: get_u64 "getBigUint64", set_u64 "setBigUint64";
}

pub(super) fn install_dataview(it: &mut Interp) {
    let proto = Object::new(Some(it.object_proto.clone()));
    it.extra_protos.insert("DataView", proto.clone());
    it.install_builtins::<prototype::Module>(&proto);
    // DataView.prototype[@@toStringTag] = "DataView" (non-writable, non-enumerable, configurable).
    set_to_string_tag(it, &proto, "DataView");

    let ctor = it.make_native("DataView", 1, |i, _t, a| {
        if !i.constructing {
            return Err(i.make_error("TypeError", "DataView constructor requires 'new'"));
        }
        // An ArrayBuffer object is identified by its [[ArrayBufferData]] slot (the internal
        // max-byte-length marker), which survives detachment — a detached buffer is still an
        // ArrayBuffer, so ToNumber(byteOffset) must run before the detached check throws.
        let (bv, bp) = match arg(a, 0) {
            Value::Obj(o) if o.borrow().props.contains("\u{0}ab_max_byte_length") => {
                (Value::Obj(o.clone()), Gc::as_ptr(&o) as usize)
            }
            _ => return Err(i.make_error("TypeError", "DataView requires an ArrayBuffer")),
        };
        // ToIndex(byteOffset) may run user code that detaches/resizes the buffer.
        let offset = match arg(a, 1) {
            Value::Undefined => 0,
            v => to_index(i, &v)?,
        };
        let has_len = !matches!(arg(a, 2), Value::Undefined);
        let len_arg = if has_len {
            Some(to_index(i, &arg(a, 2))?)
        } else {
            None
        };
        // Re-read the (possibly mutated) buffer state after all coercions.
        if !i.array_buffers.contains_key(&bp) {
            return Err(i.make_error("TypeError", "ArrayBuffer is detached"));
        }
        let buflen = i.array_buffers[&bp].len();
        if offset > buflen {
            return Err(i.make_error("RangeError", "DataView byteOffset is out of bounds"));
        }
        // ArrayBuffer and SharedArrayBuffer use different public names (`resizable` and
        // `growable`), but both carry the same engine-private resizable-backing marker. Read the
        // internal slot directly: the DataView constructor's tracking mode must not depend on
        // user-overridable accessors, and shared bytes remain behind `with_buffer_bytes` locks.
        let resizable = matches!(
            &bv,
            Value::Obj(o)
                if matches!(
                    o.borrow()
                        .props
                        .get("\u{0}ab_resizable")
                        .map(|property| property.value()),
                    Some(Value::Bool(true))
                )
        );
        if let Some(l) = len_arg {
            if l > buflen - offset {
                return Err(i.make_error("RangeError", "DataView byteLength is out of bounds"));
            }
        }
        // OrdinaryCreateFromConstructor does Get(newTarget, "prototype"), which can run a custom
        // proto getter that detaches or resizes the buffer — re-validate everything afterwards.
        let obj = new_from_ctor(i, "DataView")?;
        if !i.array_buffers.contains_key(&bp) {
            return Err(i.make_error("TypeError", "ArrayBuffer is detached"));
        }
        let buflen = i.array_buffers[&bp].len();
        if offset > buflen {
            return Err(i.make_error("RangeError", "DataView byteOffset is out of bounds"));
        }
        let len = match len_arg {
            Some(l) => {
                if l > buflen - offset {
                    return Err(i.make_error("RangeError", "DataView byteLength is out of bounds"));
                }
                l
            }
            None => buflen - offset,
        };
        // A length-tracking DataView (no explicit byteLength) over a resizable ArrayBuffer or
        // growable SharedArrayBuffer follows the buffer's current length; its stored `len` is
        // only the initial snapshot.
        let track = !has_len && resizable;
        let p = Gc::as_ptr(&obj) as usize;
        i.gc_track(&obj);
        i.data_views.insert(p, (bp, offset, len, track));
        // buffer/byteOffset/byteLength are accessor getters on the prototype, not own properties;
        // only the buffer object itself is kept (hidden) for the `buffer` getter.
        set_internal(&obj, "\u{0}dv_buffer", arg(a, 0));
        Ok(Value::Obj(obj))
    });
    ctor.borrow_mut().props.insert(
        "prototype",
        Property::data(Value::Obj(proto.clone()), false, false, false),
    );
    proto
        .borrow_mut()
        .props
        .insert("constructor", Property::builtin(Value::Obj(ctor.clone())));
    set_builtin(&it.global, "DataView", Value::Obj(ctor));
}
